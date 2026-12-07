//! The yt-dlp extractor against the captured `yt-dlp -J` fixtures
//! (`tests/fixtures/ytdlp/cases.json`): format mapping, the selection table,
//! error classification, runner failures, cookie files, the concurrency
//! bound, and the real process runner over a stand-in yt-dlp script.

#![allow(clippy::too_many_lines)]

use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};

use async_trait::async_trait;
use moosicbox_media_models::{
    AudioCodec, AudioQualityTier, ContainerFormat, MediaQualityRequest, VideoPreference,
};
use moosicbox_youtube::extract::{
    ExtractContext, ExtractError, StreamExtractor, UnavailableReason, select_format,
    ytdlp::{RunError, YtDlpExtractor, YtDlpOutput, YtDlpRunner},
};
use moosicbox_youtube_models::{
    auth::{BrowserCookies, CookieSource, PoTokenConfig},
    config::{ExtractionConfig, PreferredAudioFormat},
    extract::{ExtractedVideo, StreamProtocol},
    innertube::LiveStatus,
};
use pretty_assertions::assert_eq;
use serde_json::Value;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ytdlp")
}

fn cases() -> BTreeMap<String, Value> {
    serde_json::from_slice(&std::fs::read(fixtures().join("cases.json")).unwrap()).unwrap()
}

/// What yt-dlp did for a captured case.
fn case(name: &str) -> (String, YtDlpOutput) {
    let case = cases().remove(name).unwrap();
    let file = |key: &str| {
        case[key]
            .as_str()
            .map(|file| std::fs::read(fixtures().join(file)).unwrap())
            .unwrap_or_default()
    };
    (
        case["video_id"].as_str().unwrap().to_string(),
        YtDlpOutput {
            exit_code: Some(i32::try_from(case["exit_code"].as_i64().unwrap()).unwrap()),
            stdout: file("stdout"),
            stderr: String::from_utf8(file("stderr")).unwrap(),
        },
    )
}

/// One fake run: the args it got, and the cookie file's contents while it
/// ran.
#[derive(Debug, Clone)]
struct Call {
    args: Vec<String>,
    timeout: Duration,
    cookie_file: Option<(PathBuf, String)>,
}

/// Answers runs from a queue, recording them.
#[derive(Default)]
struct FakeRunner {
    answers: Mutex<VecDeque<Result<YtDlpOutput, RunError>>>,
    calls: Mutex<Vec<Call>>,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    delay: Option<Duration>,
}

impl FakeRunner {
    fn new(answers: impl IntoIterator<Item = Result<YtDlpOutput, RunError>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
            ..Self::default()
        })
    }

    fn case(name: &str) -> Arc<Self> {
        Self::new([Ok(case(name).1)])
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl YtDlpRunner for FakeRunner {
    fn program(&self) -> String {
        "fake-yt-dlp".into()
    }

    async fn run(&self, args: &[OsString], timeout: Duration) -> Result<YtDlpOutput, RunError> {
        let args: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let cookie_file = args
            .iter()
            .position(|arg| arg == "--cookies")
            .map(|index| PathBuf::from(&args[index + 1]))
            .map(|path| {
                let contents = std::fs::read_to_string(&path).unwrap();
                (path, contents)
            });
        self.calls.lock().unwrap().push(Call {
            args,
            timeout,
            cookie_file,
        });

        let in_flight = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(in_flight, Ordering::SeqCst);
        if let Some(delay) = self.delay {
            switchy_async::time::sleep(delay).await;
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);

        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .expect("an unexpected yt-dlp run")
    }
}

async fn extract_case(name: &str) -> Result<ExtractedVideo, ExtractError> {
    let (video_id, output) = case(name);
    let runner = FakeRunner::new([Ok(output)]);
    YtDlpExtractor::new(runner)
        .extract(&video_id, &ExtractContext::default())
        .await
}

/// A compact row per format, for snapshots.
fn format_rows(video: &ExtractedVideo) -> Vec<String> {
    video
        .formats
        .iter()
        .map(|format| {
            let audio = format.format.audio.map_or_else(
                || "-".to_string(),
                |audio| {
                    format!(
                        "{} {}Hz {}ch {}bps",
                        audio.codec,
                        audio.sample_rate.unwrap_or(0),
                        audio.channels.unwrap_or(0),
                        audio.bitrate.unwrap_or(0)
                    )
                },
            );
            let video = format.format.video.map_or_else(
                || "-".to_string(),
                |video| {
                    format!(
                        "{} {}x{}@{} {}bps",
                        video.codec,
                        video.width.unwrap_or(0),
                        video.height.unwrap_or(0),
                        video.fps.unwrap_or(0.0),
                        video.bitrate.unwrap_or(0)
                    )
                },
            );
            format!(
                "{} itag={} {:?} {} | audio: {audio} | video: {video} | size={:?} chunk={:?} lang={:?}/{:?}{}{}",
                format.format_id,
                format.itag,
                format.protocol,
                format.format.container,
                format.filesize,
                format.http_chunk_size,
                format.language,
                format.language_preference,
                if format.is_drc { " DRC" } else { "" },
                if format.has_drm { " DRM" } else { "" },
            )
        })
        .collect()
}

#[test_log::test(switchy_async::test)]
async fn every_successful_case_maps_its_formats() {
    for name in [
        "normal",
        "short",
        "age_restricted_embeddable",
        "live",
        "audio_only_hls",
        "smpte_bars",
    ] {
        let video = extract_case(name).await.unwrap();
        insta::assert_json_snapshot!(format!("ytdlp_formats_{name}"), format_rows(&video));
        assert!(
            video
                .formats
                .iter()
                .all(|format| format.expires_at.is_some()),
            "{name}: every googlevideo URL carries its expiry"
        );
        assert!(video.expires_at.is_some(), "{name}");
    }
}

#[test_log::test(switchy_async::test)]
async fn a_normal_video_keeps_its_metadata_and_expiry() {
    let video = extract_case("normal").await.unwrap();
    let metadata = &video.metadata;
    assert_eq!(metadata.id, "SkVqJ1SGeL0");
    assert_eq!(metadata.title, "Caminandes 3: Llamigos");
    assert_eq!(metadata.duration, Some(150.0));
    assert_eq!(metadata.channel.as_deref(), Some("Blender"));
    assert_eq!(
        metadata.channel_id.as_deref(),
        Some("UCSMOQeBJ2RAnuFungnQOxLg")
    );
    assert_eq!(metadata.channel_handle.as_deref(), Some("@BlenderOfficial"));
    assert_eq!(metadata.timestamp, Some(1_454_112_327));
    assert_eq!(metadata.live_status, LiveStatus::None);
    assert_eq!(metadata.age_limit, 0);
    assert_eq!(metadata.availability.as_deref(), Some("public"));
    assert!(metadata.view_count.is_some());
    assert!(
        metadata
            .thumbnail
            .as_deref()
            .unwrap()
            .starts_with("https://i.ytimg.com/")
    );
    // URLs expire six hours after issue (spec/youtube Phase 0).
    assert_eq!(
        video.expires_at,
        Some(UNIX_EPOCH + Duration::from_secs(1_796_623_354))
    );

    let opus = video.format("251").unwrap();
    assert_eq!(opus.itag, 251);
    assert_eq!(opus.protocol, StreamProtocol::Https);
    assert_eq!(opus.format.container, ContainerFormat::WebM);
    assert_eq!(opus.format.audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(opus.format.content_type(), Some("audio/webm"));
    assert_eq!(opus.filesize, Some(2_469_546));
    assert_eq!(opus.http_chunk_size, Some(10_485_760));
    assert!(opus.url.contains("c=TVHTML5"));
    assert!(opus.headers.contains_key("User-Agent"));
    assert!(!opus.is_drc);
    assert!(video.format("251-drc").unwrap().is_drc);

    let aac = video.format("140").unwrap();
    assert_eq!(aac.format.container, ContainerFormat::Mp4);
    assert_eq!(aac.format.audio_codec(), Some(AudioCodec::Aac));
    assert_eq!(aac.format.content_type(), Some("audio/mp4"));

    let muxed = video.format("18").unwrap();
    assert!(muxed.is_muxed());
    assert_eq!(muxed.height(), Some(360));

    // Storyboards aren't formats.
    assert!(video.format("sb0").is_none());
    // HLS formats keep their manifest.
    let hls = video.format("233").unwrap();
    assert_eq!(hls.protocol, StreamProtocol::Hls);
    assert!(hls.is_audio_only());
    assert!(hls.manifest_url.is_some());
}

#[test_log::test(switchy_async::test)]
async fn special_cases_keep_what_explains_them() {
    let live = extract_case("live").await.unwrap();
    assert_eq!(live.metadata.live_status, LiveStatus::Live);
    assert_eq!(live.metadata.duration, None);

    let age = extract_case("age_restricted_embeddable").await.unwrap();
    assert_eq!(age.metadata.age_limit, 18);
    assert_eq!(age.metadata.availability.as_deref(), Some("needs_auth"));
}

#[test_log::test(switchy_async::test)]
async fn the_selection_table() {
    use PreferredAudioFormat::{Aac, Auto, Opus};

    let audio = MediaQualityRequest::audio_only;
    let video = |preference| MediaQualityRequest::default().with_video(preference);
    let highest = AudioQualityTier::Highest;
    let low = AudioQualityTier::Low;
    let cases = [
        // Opus/WebM by default, AAC/MP4 on request; DRC variants never
        ("normal", audio(highest), Auto, Some("251")),
        ("normal", audio(highest), Opus, Some("251")),
        ("normal", audio(highest), Aac, Some("140")),
        ("normal", audio(low), Auto, Some("251")),
        (
            "normal",
            audio(AudioQualityTier::Standard),
            Aac,
            Some("140"),
        ),
        ("short", audio(highest), Auto, Some("251")),
        ("short", audio(highest), Aac, Some("140")),
        ("audio_only_hls", audio(highest), Auto, Some("251")),
        ("audio_only_hls", audio(low), Aac, Some("140")),
        // No Opus: AAC whatever the preference
        ("smpte_bars", audio(highest), Opus, Some("140")),
        ("smpte_bars", audio(highest), Auto, Some("140")),
        // Only muxed formats: the lowest one, demuxed
        (
            "age_restricted_embeddable",
            audio(highest),
            Auto,
            Some("18"),
        ),
        ("age_restricted_embeddable", audio(low), Aac, Some("18")),
        // Live streams are HLS only: nothing to stream directly
        ("live", audio(highest), Auto, None),
        ("live", video(VideoPreference::Best), Auto, None),
        // Video: the tallest allowed muxed format
        ("normal", video(VideoPreference::Best), Auto, Some("18")),
        (
            "normal",
            video(VideoPreference::MaxHeight(360)),
            Auto,
            Some("18"),
        ),
        (
            "normal",
            video(VideoPreference::MaxHeight(144)),
            Auto,
            Some("18"),
        ),
        ("short", video(VideoPreference::Best), Auto, Some("18")),
    ];

    for (name, request, preferred, expected) in cases {
        let video = extract_case(name).await.unwrap();
        let selected = select_format(&video.formats, request, preferred);
        assert_eq!(
            selected.map(|format| format.format_id.as_str()),
            expected,
            "{name} {request:?} {preferred}"
        );
        if let Some(format) = selected {
            assert!(format.is_direct());
            assert!(format.format.audio.is_some());
        }
    }
}

#[test_log::test(switchy_async::test)]
async fn failed_cases_are_classified() {
    let message_of = |error: &ExtractError| match error {
        ExtractError::NotFound { message }
        | ExtractError::BotCheck { message }
        | ExtractError::AgeRestricted { message }
        | ExtractError::Unavailable { message, .. } => message.clone(),
        other => panic!("{other:?}"),
    };

    for (name, expected) in [
        ("age_restricted", "AGE_RESTRICTED"),
        ("bot_check", "BOT_CHECK"),
        ("members_only", "MEMBERS_ONLY"),
        ("region_locked", "REGION_LOCKED"),
        ("removed", "REMOVED"),
        ("upcoming", "UPCOMING"),
        ("not_found", "NOT_FOUND"),
    ] {
        let error = extract_case(name).await.unwrap_err();
        let kind = match &error {
            ExtractError::NotFound { .. } => "NOT_FOUND",
            ExtractError::BotCheck { .. } => "BOT_CHECK",
            ExtractError::AgeRestricted { .. } => "AGE_RESTRICTED",
            ExtractError::Unavailable { reason, .. } => match reason {
                UnavailableReason::MembersOnly => "MEMBERS_ONLY",
                UnavailableReason::RegionLocked => "REGION_LOCKED",
                UnavailableReason::Removed => "REMOVED",
                UnavailableReason::Upcoming => "UPCOMING",
                UnavailableReason::Private => "PRIVATE",
                UnavailableReason::Other => "OTHER",
            },
            other => panic!("{name}: {other:?}"),
        };
        assert_eq!(kind, expected, "{name}: {error}");
        let message = message_of(&error);
        assert!(!message.starts_with("ERROR"), "{name}: {message}");
        assert!(!message.contains("[youtube]"), "{name}: {message}");
    }

    // The region lock's message keeps every line.
    let error = extract_case("region_locked").await.unwrap_err();
    assert!(message_of(&error).contains("available in Japan"), "{error}");
    assert!(extract_case("bot_check").await.unwrap_err().needs_auth());
    assert!(
        extract_case("age_restricted")
            .await
            .unwrap_err()
            .needs_auth()
    );
    assert!(!extract_case("not_found").await.unwrap_err().needs_auth());
}

async fn extract_answer(
    answer: Result<YtDlpOutput, RunError>,
) -> Result<ExtractedVideo, ExtractError> {
    YtDlpExtractor::new(FakeRunner::new([answer]))
        .extract("SkVqJ1SGeL0", &ExtractContext::default())
        .await
}

#[test_log::test(switchy_async::test)]
async fn runner_failures_and_bad_output_are_errors() {
    assert_eq!(
        extract_answer(Err(RunError::NotInstalled {
            program: "yt-dlp".into()
        }))
        .await,
        Err(ExtractError::NotInstalled {
            program: "yt-dlp".into()
        })
    );
    assert_eq!(
        extract_answer(Err(RunError::Timeout {
            program: "yt-dlp".into(),
            timeout: Duration::from_secs(60)
        }))
        .await,
        Err(ExtractError::Timeout {
            after: Duration::from_secs(60)
        })
    );
    let io = extract_answer(Err(RunError::Io {
        program: "yt-dlp".into(),
        source: std::io::Error::other("broken pipe"),
    }))
    .await
    .unwrap_err();
    assert!(
        matches!(&io, ExtractError::Spawn(message) if message.contains("broken pipe")),
        "{io:?}"
    );

    // Malformed JSON
    let malformed = extract_answer(Ok(YtDlpOutput {
        exit_code: Some(0),
        stdout: b"{\"id\": \"SkVqJ1SGeL0\", \"formats\": [".to_vec(),
        stderr: String::new(),
    }))
    .await
    .unwrap_err();
    assert!(
        matches!(malformed, ExtractError::InvalidOutput(_)),
        "{malformed:?}"
    );

    // Another video's JSON
    let (_, short) = case("short");
    let mismatch = extract_answer(Ok(short)).await.unwrap_err();
    assert!(
        matches!(&mismatch, ExtractError::InvalidOutput(message) if message.contains("jNQXAC9IVRw")),
        "{mismatch:?}"
    );

    // A crash without a recognizable reason
    assert_eq!(
        extract_answer(Ok(YtDlpOutput {
            exit_code: None,
            stdout: vec![],
            stderr: "Traceback (most recent call last):\n  KeyError: 'x'\n".into(),
        }))
        .await,
        Err(ExtractError::Failed {
            exit_code: None,
            message: "Traceback (most recent call last): KeyError: 'x'".into()
        })
    );

    // An invalid id or setting never reaches the runner.
    let runner = FakeRunner::new([]);
    let extractor = YtDlpExtractor::new(runner.clone());
    assert_eq!(
        extractor
            .extract("https://example.com/watch", &ExtractContext::default())
            .await
            .unwrap_err(),
        ExtractError::InvalidVideoId("https://example.com/watch".into())
    );
    let bad_client = ExtractContext {
        player_clients: vec!["tv;x".into()],
        ..ExtractContext::default()
    };
    assert!(matches!(
        extractor.extract("SkVqJ1SGeL0", &bad_client).await,
        Err(ExtractError::InvalidSetting(_))
    ));
    assert!(runner.calls().is_empty());
}

#[test_log::test(switchy_async::test)]
async fn runs_carry_the_context_and_the_timeout() {
    let runner = FakeRunner::case("normal");
    let extractor = YtDlpExtractor::with_config(
        runner.clone(),
        &ExtractionConfig {
            timeout: Duration::from_secs(5),
            max_concurrent: 1,
            player_clients: vec![],
        },
    );
    assert_eq!(extractor.timeout(), Duration::from_secs(5));
    assert_eq!(extractor.max_concurrent(), 1);
    assert_eq!(extractor.name(), "yt-dlp");

    let context = ExtractContext {
        cookies: Some(CookieSource::Browser {
            browser: BrowserCookies::new("firefox"),
        }),
        po_token: PoTokenConfig::Static("web.gvs+TOKEN".into()),
        player_clients: vec!["tv".into()],
    };
    extractor.extract("SkVqJ1SGeL0", &context).await.unwrap();
    let calls = runner.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].timeout, Duration::from_secs(5));
    assert_eq!(
        calls[0].args,
        [
            "-J",
            "--no-playlist",
            "--no-warnings",
            "--ignore-config",
            "--cookies-from-browser",
            "firefox",
            "--extractor-args",
            "youtube:player_client=tv;po_token=web.gvs+TOKEN",
            "--",
            "https://www.youtube.com/watch?v=SkVqJ1SGeL0",
        ]
    );
}

#[test_log::test(switchy_async::test)]
async fn cookie_files_exist_only_while_yt_dlp_runs() {
    let jar = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tsecret\n";
    let context = ExtractContext {
        cookies: Some(CookieSource::Netscape {
            contents: jar.into(),
        }),
        ..ExtractContext::default()
    };

    // A successful run, a failed run, and a run that timed out all clean up.
    let runner = FakeRunner::new([
        Ok(case("normal").1),
        Ok(case("bot_check").1),
        Err(RunError::Timeout {
            program: "yt-dlp".into(),
            timeout: Duration::from_secs(1),
        }),
    ]);
    let extractor = YtDlpExtractor::new(runner.clone());
    assert!(extractor.extract("SkVqJ1SGeL0", &context).await.is_ok());
    assert!(matches!(
        extractor.extract("SkVqJ1SGeL0", &context).await,
        Err(ExtractError::BotCheck { .. })
    ));
    assert!(matches!(
        extractor.extract("SkVqJ1SGeL0", &context).await,
        Err(ExtractError::Timeout { .. })
    ));

    let calls = runner.calls();
    assert_eq!(calls.len(), 3);
    for call in calls {
        let (path, contents) = call.cookie_file.unwrap();
        assert_eq!(contents, jar);
        assert!(!path.exists(), "{} was left behind", path.display());
    }

    // An unreadable cookie file fails before yt-dlp runs.
    let runner = FakeRunner::new([]);
    let missing = ExtractContext {
        cookies: Some(CookieSource::File {
            path: "/nonexistent/moosicbox/cookies.txt".into(),
        }),
        ..ExtractContext::default()
    };
    let error = YtDlpExtractor::new(runner.clone())
        .extract("SkVqJ1SGeL0", &missing)
        .await
        .unwrap_err();
    assert!(matches!(error, ExtractError::Cookies(_)), "{error:?}");
    assert!(runner.calls().is_empty());
}

#[test_log::test(switchy_async::test(real_time))]
async fn concurrent_extractions_are_bounded() {
    let answers = (0..6).map(|_| Ok(case("normal").1));
    let runner = Arc::new(FakeRunner {
        answers: Mutex::new(answers.collect()),
        delay: Some(Duration::from_millis(20)),
        ..FakeRunner::default()
    });
    let extractor = Arc::new(YtDlpExtractor::with_config(
        runner.clone(),
        &ExtractionConfig {
            timeout: Duration::from_secs(60),
            max_concurrent: 2,
            player_clients: vec![],
        },
    ));

    let extractions = (0..6).map(|_| {
        let extractor = extractor.clone();
        async move {
            extractor
                .extract("SkVqJ1SGeL0", &ExtractContext::default())
                .await
        }
    });
    let results = switchy_async::futures::future::join_all(extractions).await;
    assert!(results.iter().all(Result::is_ok));
    assert_eq!(runner.max_in_flight.load(Ordering::SeqCst), 2);

    // Zero means one at a time.
    let zero = YtDlpExtractor::with_config(
        runner,
        &ExtractionConfig {
            timeout: Duration::from_secs(60),
            max_concurrent: 0,
            player_clients: vec![],
        },
    );
    assert_eq!(zero.max_concurrent(), 1);
}

#[test_log::test(switchy_async::test)]
async fn status_reports_the_version_or_why_it_cant_run() {
    let version = || {
        Ok(YtDlpOutput {
            exit_code: Some(0),
            stdout: b"2026.11.23\n".to_vec(),
            stderr: String::new(),
        })
    };
    let verbose = |runtimes: &str| {
        Ok(YtDlpOutput {
            exit_code: Some(2),
            stdout: vec![],
            stderr: format!(
                "[debug] yt-dlp version stable@2026.11.23\n[debug] JS runtimes: {runtimes}\n\
                 yt-dlp: error: You must provide at least one URL.\n"
            ),
        })
    };
    let ok = FakeRunner::new([version(), verbose("deno-2.9.8")]);
    let status = YtDlpExtractor::new(ok.clone()).status().await;
    assert!(status.available);
    assert_eq!(status.name, "yt-dlp");
    assert_eq!(status.version.as_deref(), Some("2026.11.23"));
    assert_eq!(status.js_runtimes, Some(vec!["deno-2.9.8".to_string()]));
    assert!(!status.outdated);
    assert_eq!(status.error, None);
    assert_eq!(ok.calls()[0].args, ["--version"]);
    assert_eq!(ok.calls()[1].args, ["--ignore-config", "--verbose"]);

    // Available, but without a JavaScript runtime.
    let no_runtime = FakeRunner::new([version(), verbose("none")]);
    let status = YtDlpExtractor::new(no_runtime).status().await;
    assert!(status.available);
    assert_eq!(status.js_runtimes, Some(vec![]));
    assert!(
        status
            .error
            .as_deref()
            .unwrap()
            .contains("no JavaScript runtime"),
        "{status:?}"
    );

    // An older yt-dlp doesn't say, and a failed probe can't tell.
    let silent = FakeRunner::new([
        version(),
        Ok(YtDlpOutput {
            exit_code: Some(2),
            stdout: vec![],
            stderr: "[debug] yt-dlp version stable@2024.01.01\n".into(),
        }),
    ]);
    let status = YtDlpExtractor::new(silent).status().await;
    assert!(status.available);
    assert_eq!(status.js_runtimes, None);
    assert_eq!(status.error, None);
    let timed_out = FakeRunner::new([
        version(),
        Err(RunError::Timeout {
            program: "yt-dlp".into(),
            timeout: Duration::from_secs(15),
        }),
    ]);
    let status = YtDlpExtractor::new(timed_out).status().await;
    assert!(status.available);
    assert_eq!(status.js_runtimes, None);

    let missing = FakeRunner::new([Err(RunError::NotInstalled {
        program: "yt-dlp".into(),
    })]);
    let status = YtDlpExtractor::new(missing).status().await;
    assert!(!status.available);
    assert_eq!(status.version, None);
    assert!(status.error.unwrap().contains("not installed"));

    let broken = FakeRunner::new([Ok(YtDlpOutput {
        exit_code: Some(1),
        stdout: vec![],
        stderr: "ModuleNotFoundError: yt_dlp\n".into(),
    })]);
    let status = YtDlpExtractor::new(broken).status().await;
    assert!(!status.available);
    assert_eq!(
        status.error.as_deref(),
        Some("'fake-yt-dlp --version' failed (exit code 1): ModuleNotFoundError: yt_dlp")
    );
}

/// The real process runner, over a shell script standing in for yt-dlp.
#[cfg(unix)]
mod process {
    use std::{os::unix::fs::PermissionsExt as _, path::Path};

    use moosicbox_youtube::extract::ytdlp::ProcessYtDlpRunner;
    use pretty_assertions::assert_eq;

    use super::{
        Arc, CookieSource, Duration, ExtractContext, ExtractError, ExtractionConfig, OsString,
        PathBuf, RunError, StreamExtractor as _, UnavailableReason, YtDlpExtractor,
        YtDlpRunner as _, extract_case, fixtures,
    };

    /// Writes an executable script into `dir`.
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn the_real_runner_captures_output_and_exit_codes() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = fixtures().join("normal.json");
        let args_file = dir.path().join("args");
        let program = script(
            dir.path(),
            "yt-dlp",
            &format!(
                r#"if [ "$1" = "--version" ]; then echo 2026.11.23; exit 0; fi
if [ "$2" = "--verbose" ]; then echo '[debug] JS runtimes: deno-2.9.8' >&2; exit 2; fi
for arg in "$@"; do echo "$arg" >> '{args}'; done
while [ $# -gt 0 ]; do
  if [ "$1" = "--cookies" ]; then cp "$2" '{args}.cookies'; fi
  shift
done
cat '{fixture}'"#,
                args = args_file.display(),
                fixture = fixture.display(),
            ),
        );

        let runner = Arc::new(ProcessYtDlpRunner::new(&program));
        assert_eq!(runner.program(), program.display().to_string());
        let extractor = YtDlpExtractor::new(runner);
        let status = extractor.status().await;
        assert!(status.available, "{status:?}");
        assert_eq!(status.version.as_deref(), Some("2026.11.23"));
        assert_eq!(status.js_runtimes, Some(vec!["deno-2.9.8".to_string()]));
        assert_eq!(status.error, None);

        let jar = "# Netscape HTTP Cookie File\n";
        let context = ExtractContext {
            cookies: Some(CookieSource::Netscape {
                contents: jar.into(),
            }),
            ..ExtractContext::default()
        };
        let video = extractor.extract("SkVqJ1SGeL0", &context).await.unwrap();
        assert_eq!(video.metadata.title, "Caminandes 3: Llamigos");
        assert_eq!(
            video.formats.len(),
            extract_case("normal").await.unwrap().formats.len()
        );

        let args = std::fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(
            args[..4],
            ["-J", "--no-playlist", "--no-warnings", "--ignore-config"]
        );
        assert_eq!(args[4], "--cookies");
        assert!(
            !Path::new(args[5]).exists(),
            "the cookie file outlived the run"
        );
        assert_eq!(
            std::fs::read_to_string(format!("{}.cookies", args_file.display())).unwrap(),
            jar
        );
        assert_eq!(
            args[args.len() - 1],
            "https://www.youtube.com/watch?v=SkVqJ1SGeL0"
        );

        let failing = script(
            dir.path(),
            "failing",
            &format!(
                "cat '{}' >&2; exit 1",
                fixtures().join("region_locked.stderr").display()
            ),
        );
        let error = YtDlpExtractor::new(Arc::new(ProcessYtDlpRunner::new(failing)))
            .extract("sJL6WA-aGkQ", &ExtractContext::default())
            .await
            .unwrap_err();
        assert!(
            matches!(
                error,
                ExtractError::Unavailable {
                    reason: UnavailableReason::RegionLocked,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test_log::test(switchy_async::test(real_time))]
    async fn the_real_runner_waits_out_a_program_still_open_for_writing() {
        let dir = tempfile::tempdir().unwrap();
        let program = script(dir.path(), "fresh", "echo ran");

        // Open for writing (as a process forked while it was being written
        // holds it), executing it fails with "Text file busy" until it closes
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&program)
            .unwrap();
        let released = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            drop(writer);
        });

        let output = ProcessYtDlpRunner::new(&program)
            .run(&[], Duration::from_secs(10))
            .await
            .unwrap();
        released.join().unwrap();
        assert_eq!(output.exit_code, Some(0));
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ran");

        // Busy for good, it gives up with the error
        let _writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&program)
            .unwrap();
        let error = ProcessYtDlpRunner::new(&program)
            .run(&[], Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                RunError::Io { source, .. }
                    if source.kind() == std::io::ErrorKind::ExecutableFileBusy
            ),
            "{error:?}"
        );
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn the_real_runner_kills_runs_that_time_out() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let program = script(
            dir.path(),
            "slow",
            &format!("echo $$ > '{}'; exec sleep 30", pid_file.display()),
        );

        let runner = ProcessYtDlpRunner::new(&program);
        let started = std::time::Instant::now();
        let error = runner
            .run(&[OsString::from("-J")], Duration::from_millis(500))
            .await
            .unwrap_err();
        assert!(
            matches!(&error, RunError::Timeout { timeout, .. } if *timeout == Duration::from_millis(500)),
            "{error:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));

        #[cfg(target_os = "linux")]
        {
            let pid = std::fs::read_to_string(&pid_file).unwrap();
            let status = PathBuf::from(format!("/proc/{}/status", pid.trim()));
            let alive =
                std::fs::read_to_string(&status).is_ok_and(|status| !status.contains("State:\tZ"));
            assert!(!alive, "the timed-out process is still running");
        }

        let extractor = YtDlpExtractor::with_config(
            Arc::new(runner),
            &ExtractionConfig {
                timeout: Duration::from_millis(300),
                max_concurrent: 1,
                player_clients: vec![],
            },
        );
        assert_eq!(
            extractor
                .extract("SkVqJ1SGeL0", &ExtractContext::default())
                .await,
            Err(ExtractError::Timeout {
                after: Duration::from_millis(300)
            })
        );
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn a_missing_program_is_not_installed() {
        let runner = Arc::new(ProcessYtDlpRunner::new(
            "/nonexistent/moosicbox/yt-dlp-missing",
        ));
        let extractor = YtDlpExtractor::new(runner);
        assert_eq!(
            extractor
                .extract("SkVqJ1SGeL0", &ExtractContext::default())
                .await,
            Err(ExtractError::NotInstalled {
                program: "/nonexistent/moosicbox/yt-dlp-missing".into()
            })
        );
        let status = extractor.status().await;
        assert!(!status.available);
        assert!(
            status
                .error
                .unwrap()
                .contains("'/nonexistent/moosicbox/yt-dlp-missing' is not installed")
        );

        let system = ProcessYtDlpRunner::system();
        assert_eq!(system.program(), "yt-dlp");
    }
}
