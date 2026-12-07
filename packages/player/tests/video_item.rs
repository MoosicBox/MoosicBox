#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(
    feature = "local",
    feature = "decoder-aac",
    feature = "decoder-opus",
    feature = "format-flac"
))]
//! A video in the queue plays through the server (spec/media Phase 6): `LocalPlayer`
//! streams it from a real `/files/media` server whose `FilesTube`-like source is a fake
//! `VideoApi`, and the device hears its audio, demuxed out of the video container. It
//! plays from the start and from a seek, passed through as the container it is or
//! transcoded by the server.
//!
//! The videos are the Phase 0 spike's fixtures (`audio_decoder/tests/fixtures`): 2 s of a
//! 48 kHz stereo sine after a 32x32 VP9 or H.264 track.

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
    time::Duration,
};

use atomic_float::AtomicF64;
use moosicbox_audio_pipeline::{
    SinkClock,
    models::{ChannelLayout, SampleFormat, SignalStageKind, StreamSpec},
    nodes::{ClockedSink, DeviceCapture},
};
use moosicbox_media_api::{MediaApis, test_utils::FakeVideoApi};
use moosicbox_media_models::MediaItem;
use moosicbox_music_api::models::{
    AudioCodec, AudioQualityTier, ContainerFormat, MediaQualityRequest, MediaRef,
    MediaStreamSource, StreamFormat, VideoCodec, VideoStreamInfo,
};
use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality, id::Id};
use moosicbox_player::{Playback, PlaybackHandler, PlaybackType, PlayerSource, local::LocalPlayer};
use moosicbox_video_models::{ChannelRef, Video, VideoSource};

const PROFILE: &str = "player_video_item";
/// The rate the simulated device plays at (the videos are 48 kHz: they're resampled).
const DEVICE_RATE: u32 = 44_100;

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_decoder/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn tube() -> ApiSource {
    ApiSource::register("PlayerVideoTube", "Player Video Tube")
}

fn video(id: &str) -> Video {
    Video {
        id: Id::String(id.to_string()),
        title: format!("Video {id}"),
        duration: 2.0,
        channel: Some(ChannelRef {
            id: Id::String("chan".to_string()),
            name: "The Channel".to_string(),
        }),
        source: VideoSource::Api(tube()),
        api_source: tube(),
        ..Video::default()
    }
}

fn local(id: &str, name: &str, format: StreamFormat) -> MediaStreamSource {
    MediaStreamSource::LocalFilePath {
        path: fixture(name),
        format,
        media: MediaRef::video(id, tube()),
    }
}

/// The video source's streams: what it was asked to resolve.
static STREAMS: std::sync::OnceLock<moosicbox_media_api::test_utils::FakeStreams> =
    std::sync::OnceLock::new();

/// The server: the files routes for the profile, whose video source has the fixtures.
/// Started once for every test.
static SERVER: LazyLock<String> = LazyLock::new(|| {
    let api = FakeVideoApi::new(tube())
        .with_videos(vec![video("webm"), video("mp4"), video("ahead")])
        .with_streams(
            "webm",
            vec![local(
                "webm",
                "vp9_opus.webm",
                StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus)
                    .with_video(VideoStreamInfo::new(VideoCodec::Vp9)),
            )],
        )
        .with_streams(
            "mp4",
            vec![local(
                "mp4",
                "h264_aac.mp4",
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
                    .with_video(VideoStreamInfo::new(VideoCodec::H264)),
            )],
        );
    STREAMS.get_or_init(|| api.streams.clone());
    let apis = MediaApis::from_apis([], [api.boxed()]);
    moosicbox_profiles::PROFILES.add(PROFILE.to_string());
    moosicbox_media_api::profiles::PROFILES.upsert(PROFILE.to_string(), apis);

    let (address_tx, address_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        actix_web::rt::System::new().block_on(async move {
            let server = actix_web::HttpServer::new(|| {
                actix_web::App::new().service(moosicbox_files::api::bind_services(
                    actix_web::web::scope("/files"),
                ))
            })
            .workers(2)
            .bind(("127.0.0.1", 0))
            .unwrap();
            address_tx.send(server.addrs()[0]).unwrap();
            server.run().await.unwrap();
        });
    });
    format!("http://{}", address_rx.recv().unwrap())
});

/// The server, as the player reaches it for the profile.
fn server_source() -> PlayerSource {
    PlayerSource::Remote {
        host: SERVER.clone(),
        query: None,
        headers: Some(BTreeMap::from([(
            "moosicbox-profile".to_string(),
            PROFILE.to_string(),
        )])),
    }
}

struct Rig {
    handler: PlaybackHandler,
    player: LocalPlayer,
    capture: Arc<std::sync::Mutex<Option<(DeviceCapture, SinkClock)>>>,
}

async fn rig(id: &str, quality: PlaybackQuality) -> Rig {
    let capture = Arc::new(std::sync::Mutex::new(None));
    let device = {
        let capture = Arc::clone(&capture);
        Arc::new(move |rate: Option<u32>| {
            let sink = ClockedSink::new(
                StreamSpec::new(
                    rate.unwrap_or(DEVICE_RATE),
                    ChannelLayout::Stereo,
                    SampleFormat::F32,
                ),
                Duration::from_millis(100),
                Duration::from_millis(5),
            );
            capture
                .lock()
                .unwrap()
                .replace((sink.capture(), sink.sink_clock()));
            Ok(Box::new(sink) as Box<dyn moosicbox_audio_pipeline::Sink>)
        })
    };
    let source = server_source();
    let player = LocalPlayer::new(source, Some(PlaybackType::Stream))
        .await
        .unwrap()
        .with_sink_factory(device);
    player.playback.write().unwrap().replace(
        Playback::new(
            vec![MediaItem::Video(video(id))],
            Some(0),
            AtomicF64::new(1.0),
            quality,
            1,
            PROFILE.to_string(),
            None,
        )
        .with_media_quality(MediaQualityRequest::audio_only(AudioQualityTier::Highest)),
    );
    let handler = PlaybackHandler::new(player.clone()).with_playback(player.playback.clone());
    player
        .playback_handler
        .write()
        .unwrap()
        .replace(handler.clone());
    Rig {
        handler,
        player,
        capture,
    }
}

impl Rig {
    fn playing(&self) -> bool {
        self.player
            .playback
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|playback| playback.playing)
    }

    async fn wait_until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..800 {
            if done(self) {
                return;
            }
            switchy_async::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting until {what}: playing={}", self.playing());
    }

    /// How long the device played sound for, in seconds (from its first audible sample to
    /// its last).
    fn audible_seconds(&self) -> f64 {
        let (capture, _) = self
            .capture
            .lock()
            .unwrap()
            .clone()
            .expect("the session opened its device");
        let left: Vec<f32> = capture.samples().into_iter().step_by(2).collect();
        let audible = |sample: &f32| sample.abs() > 0.01;
        let (Some(first), Some(last)) = (
            left.iter().position(audible),
            left.iter().rposition(audible),
        ) else {
            return 0.0;
        };
        #[allow(clippy::cast_precision_loss)]
        let seconds = (last - first) as f64 / f64::from(DEVICE_RATE);
        seconds
    }

    /// The server's stage of the signal path: how it served the item.
    fn server_stage(&self) -> Option<String> {
        self.player
            .signal_path("test")
            .stages
            .into_iter()
            .find(|stage| matches!(stage.kind, SignalStageKind::Server))
            .map(|stage| stage.subtitle)
    }

    async fn play(&mut self, seek: Option<f64>) {
        self.handler.play_playback(seek, None).await.unwrap();
        self.wait_until("playback started", Rig::playing).await;
        self.wait_until("the video finished", |rig| !rig.playing())
            .await;
    }

    async fn close(&self) {
        if let Some(session) = self.player.current_session() {
            session.close().await;
        }
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_video_plays_its_audio_through_the_server() {
    for id in ["webm", "mp4"] {
        let mut rig = rig(id, PlaybackQuality::new(AudioFormat::Source)).await;

        rig.play(None).await;

        let seconds = rig.audible_seconds();
        assert!((1.9..=2.1).contains(&seconds), "{id}: {seconds} s");
        let server = rig.server_stage().unwrap();
        assert!(server.contains("passthrough"), "{id}: {server}");
        // The origin is the video's source, described as a video
        let path = rig.player.signal_path("test");
        let origin = path
            .stages
            .iter()
            .find(|stage| matches!(stage.kind, SignalStageKind::Origin))
            .unwrap();
        assert_eq!(origin.title, "PlayerVideoTube Source", "{id}");
        assert_eq!(
            path.track_summary.as_deref(),
            Some(format!("Video {id} — The Channel").as_str())
        );
        rig.close().await;
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_video_seeks_through_the_server() {
    for id in ["webm", "mp4"] {
        let mut rig = rig(id, PlaybackQuality::new(AudioFormat::Source)).await;

        rig.play(Some(1.0)).await;

        // The second second only: the server time-seeked it
        let seconds = rig.audible_seconds();
        assert!((0.9..=1.1).contains(&seconds), "{id}: {seconds} s");
        let server = rig.server_stage().unwrap();
        assert!(server.contains("time-seek"), "{id}: {server}");
        rig.close().await;
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_video_is_transcoded_by_the_server() {
    for id in ["webm", "mp4"] {
        let mut rig = rig(id, PlaybackQuality::new(AudioFormat::Flac)).await;

        rig.play(None).await;

        let seconds = rig.audible_seconds();
        assert!((1.9..=2.1).contains(&seconds), "{id}: {seconds} s");
        let server = rig.server_stage().unwrap();
        assert!(
            server.starts_with("Transcoded") && server.contains("FLAC"),
            "{id}: {server}"
        );
        rig.close().await;
    }
}

/// The player asks the server to resolve the next item while the current one plays
/// (spec/youtube Phase 9): a `YouTube` stream takes yt-dlp seconds to resolve.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_next_item_is_resolved_ahead_through_the_server() {
    let source = server_source();
    let quality = MediaQualityRequest::audio_only(AudioQualityTier::Highest);
    let ahead = MediaRef::video("ahead", tube());
    let id = Id::String("ahead".to_string());
    let before = STREAMS.get().map_or(0, |streams| streams.resolutions(&id));

    moosicbox_player::prefetch_media(&ahead, &source, None, quality)
        .await
        .unwrap();

    assert_eq!(STREAMS.get().unwrap().resolutions(&id), before + 1);

    // An item the server doesn't have can't be resolved ahead.
    let error =
        moosicbox_player::prefetch_media(&MediaRef::video("gone", tube()), &source, None, quality)
            .await
            .unwrap_err();
    assert!(error.to_string().contains("404"), "{error}");
}
