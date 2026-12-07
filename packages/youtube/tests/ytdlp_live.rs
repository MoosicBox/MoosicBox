//! The yt-dlp extractor running the real yt-dlp against the real `YouTube`.
//!
//! Ignored by default (they need the network, `YouTube`, and a current yt-dlp
//! with a JavaScript runtime on the `PATH`, spec/youtube Phase 0): run with
//! `cargo test -p moosicbox_youtube --test ytdlp_live -- --ignored`.

use std::{sync::Arc, time::Duration};

use moosicbox_media_models::{AudioCodec, MediaQualityRequest};
use moosicbox_youtube::extract::{
    ExtractContext, ExtractError, StreamExtractor, select_format,
    ytdlp::{ProcessYtDlpRunner, YtDlpExtractor},
};
use moosicbox_youtube_models::config::{ExtractionConfig, PreferredAudioFormat};

/// Caminandes 3, the Phase 0 fixtures' subject.
const VIDEO: &str = "SkVqJ1SGeL0";

fn extractor() -> YtDlpExtractor {
    YtDlpExtractor::with_config(
        Arc::new(ProcessYtDlpRunner::system()),
        &ExtractionConfig {
            timeout: Duration::from_secs(120),
            max_concurrent: 1,
            player_clients: vec![],
        },
    )
}

#[ignore = "live: needs the network, YouTube, and yt-dlp"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_extraction_selects_a_stream_googlevideo_serves() {
    let extractor = extractor();
    let status = extractor.status().await;
    assert!(status.available, "{status:?}");
    assert!(status.version.is_some());
    assert!(
        status
            .js_runtimes
            .as_ref()
            .is_some_and(|runtimes| !runtimes.is_empty()),
        "{status:?}"
    );

    let video = extractor
        .extract(VIDEO, &ExtractContext::default())
        .await
        .unwrap();
    assert_eq!(video.metadata.id, VIDEO);
    assert!(video.expires_at.is_some());

    for (preferred, codec) in [
        (PreferredAudioFormat::Opus, AudioCodec::Opus),
        (PreferredAudioFormat::Aac, AudioCodec::Aac),
    ] {
        let format =
            select_format(&video.formats, MediaQualityRequest::default(), preferred).unwrap();
        assert_eq!(format.format.audio_codec(), Some(codec));

        // A bounded range arrives in full (spec/youtube Phase 0).
        let response = switchy_http::Client::new()
            .get(&format.url)
            .header("Range", "bytes=0-65535")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 206, "{}", format.format_id);
        assert_eq!(response.bytes().await.unwrap().len(), 65_536);
    }
}

#[ignore = "live: needs the network, YouTube, and yt-dlp"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_errors_are_classified() {
    let extractor = extractor();
    let error = extractor
        .extract("xxxxxxxxxxx", &ExtractContext::default())
        .await
        .unwrap_err();
    assert!(matches!(error, ExtractError::NotFound { .. }), "{error:?}");
}

/// A managed install from the real GitHub release: the platform's asset,
/// its `SHA2-256SUMS` entry, the version probe, and an up-to-date recheck.
#[ignore = "live: downloads the yt-dlp release from GitHub"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_managed_install_verifies_the_github_release() {
    use moosicbox_youtube::extract::ytdlp::provision::{
        HttpReleaseFetcher, ManagedInstaller, Platform, YtDlpProvisioner, checksum::file_sha256,
    };
    use moosicbox_youtube_models::ytdlp::{ReleaseChannel, UpdateOutcome, YtDlpProvisioning};

    let dir = tempfile::tempdir().unwrap();
    let fetcher = HttpReleaseFetcher::new(HttpReleaseFetcher::DEFAULT_TIMEOUT).unwrap();
    let mut installer = ManagedInstaller::new(dir.path(), Arc::new(fetcher));
    if std::path::Path::new("/etc/NIXOS").exists() {
        // NixOS can't run the generic Linux build (no FHS loader); the
        // zipapp asset, which other Unix platforms get, runs on python3.
        installer = installer.with_platform(Platform {
            os: "freebsd",
            ..Platform::current()
        });
    }
    let provisioner = YtDlpProvisioner::with_installer(installer);
    let managed = YtDlpProvisioning::Managed {
        channel: ReleaseChannel::Stable,
        auto_update: false,
        update_interval: Duration::from_hours(24),
    };

    let outcome = provisioner.apply(&managed).await.unwrap().unwrap();
    let UpdateOutcome::Installed { install } = &outcome else {
        panic!("{outcome:?}");
    };
    let binary = provisioner.program(&managed);
    assert_eq!(file_sha256(&binary).unwrap(), install.sha256);
    let version = install.version.clone().unwrap();
    assert!(version.starts_with("20"), "{version}");

    let output = provisioner
        .runner(&managed)
        .run(&["--version".into()], Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), version);

    let recheck = provisioner.update(ReleaseChannel::Stable).await.unwrap();
    assert!(
        matches!(recheck, UpdateOutcome::UpToDate { .. }),
        "{recheck:?}"
    );
}
