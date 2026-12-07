#![cfg(all(feature = "api", feature = "encoder-aac"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Real players against the segmented streaming endpoints: a headless
//! Chromium plays a generated track with hls.js, dash.js and its own HLS
//! support, and the test checks that each starts playing quickly, plays on
//! after a seek far ahead of the encode, and reaches the end. The players on
//! Media Source Extensions (hls.js and dash.js) also show the edit list at
//! work: the browser skips the encoder's priming, so the track ends exactly
//! as long as its audio, rather than the priming later.
//!
//! It needs a Chromium and the network (the page loads the pinned players
//! from a CDN), so it is ignored by default. Run it with:
//!
//! ```sh
//! CHROMIUM=/path/to/chrome cargo test -p moosicbox_files --test segmented_players -- --ignored
//! ```
//!
//! `CHROMIUM` can be left out when `PLAYWRIGHT_BROWSERS_PATH` is set (the
//! HyperChad development shell in the flake sets it): the test then uses
//! Playwright's Chromium from there.

mod common;

use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

use actix_web::{App, HttpRequest, HttpResponse, HttpServer, web};
use moosicbox_files::api::segmented::{Resource, SegmentedMediaQuery, serve};
use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
use moosicbox_music_models::{ApiSource, TrackApiSource};
use serde_json::Value;
use tokio::sync::mpsc;

/// The page that plays the track and posts back what happened.
const PAGE: &str = include_str!("segmented_players/index.html");

/// How long the track is, in seconds.
const TRACK_SECONDS: u32 = 300;

/// Where the players seek to, in seconds: far ahead of where the encode from
/// the start is when they get there.
const SEEK_TO: u32 = 240;

/// How long playback may take to start.
const START_WITHIN: Duration = Duration::from_secs(3);

struct Harness {
    source: MediaStreamSource,
    results: mpsc::UnboundedSender<Value>,
}

async fn page() -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(PAGE)
}

async fn results(body: web::Json<Value>, harness: web::Data<Harness>) -> HttpResponse {
    let _ = harness.results.send(body.into_inner());
    HttpResponse::NoContent().finish()
}

/// A segmented streaming request, answered as the server's endpoints answer
/// it, for the harness's track.
async fn segmented(
    req: HttpRequest,
    path: web::Path<(String, String)>,
    query: web::Query<SegmentedMediaQuery>,
    harness: web::Data<Harness>,
) -> actix_web::Result<HttpResponse> {
    let (protocol, file) = path.into_inner();
    let resource = match (protocol.as_str(), file.as_str()) {
        ("hls", "master.m3u8") => Resource::HlsMasterPlaylist,
        ("hls", "media.m3u8") => Resource::HlsMediaPlaylist,
        ("dash", "manifest.mpd") => Resource::DashManifest,
        (_, "init.mp4") => Resource::InitSegment,
        (_, file) => match file.strip_suffix(".m4s").and_then(|x| x.parse().ok()) {
            Some(number) => Resource::MediaSegment(number),
            None => return Ok(HttpResponse::NotFound().finish()),
        },
    };
    let source = harness.source.clone();
    serve(&req, &query, resource, async move { Ok(source) }).await
}

/// The Chromium to run: `CHROMIUM`, or Playwright's in
/// `PLAYWRIGHT_BROWSERS_PATH`.
fn chromium() -> PathBuf {
    if let Some(path) = std::env::var_os("CHROMIUM") {
        return PathBuf::from(path);
    }
    let browsers = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH")
        .expect("Set CHROMIUM or PLAYWRIGHT_BROWSERS_PATH to run the players");
    let mut found = std::fs::read_dir(&browsers)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("chromium-"))
        })
        .flat_map(|dir| {
            ["chrome-linux64/chrome", "chrome-linux/chrome"].map(|binary| dir.join(binary))
        })
        .filter(|path| path.exists())
        .collect::<Vec<_>>();
    found.sort();
    found
        .pop()
        .expect("No Chromium in PLAYWRIGHT_BROWSERS_PATH")
}

/// Kills the browser when the test ends, however it ends.
struct Browser(Child);

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[ignore = "needs a Chromium and the network"]
#[test_log::test(actix_web::test)]
async fn hls_js_dash_js_and_native_hls_play_seek_and_reach_the_end() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("segmented-players");
    std::fs::create_dir_all(&dir).unwrap();
    let track = dir.join("track.wav");
    common::write_sweep_wav(&track, TRACK_SECONDS);
    let source = MediaStreamSource::LocalFilePath {
        path: track.to_string_lossy().to_string(),
        format: StreamFormat::unknown_audio(),
        media: MediaRef::track(0, TrackApiSource::Api(ApiSource::library())),
    };

    let (sender, mut received) = mpsc::unbounded_channel();
    let harness_source = source.clone();
    let harness = web::Data::new(Harness {
        source,
        results: sender,
    });
    let server = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::clone(&harness))
            .route("/", web::get().to(page))
            .route("/results", web::post().to(results))
            .route(
                "/files/media/{protocol}/{file}",
                web::route()
                    .method(actix_web::http::Method::GET)
                    .to(segmented),
            )
            .route(
                "/files/media/{protocol}/{file}",
                web::route()
                    .method(actix_web::http::Method::HEAD)
                    .to(segmented),
            )
    })
    .workers(2)
    .bind(("127.0.0.1", 0))
    .unwrap();
    let address = server.addrs()[0];
    let server = server.run();
    let handle = server.handle();
    actix_web::rt::spawn(server);

    let profile = dir.join("profile");
    let _browser = Browser(
        Command::new(chromium())
            .args([
                "--headless=new",
                "--no-sandbox",
                "--disable-gpu",
                "--mute-audio",
                "--autoplay-policy=no-user-gesture-required",
                "--no-first-run",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(format!(
                "http://{address}/?query=type%3DTRACK%26id%3D1%26segmentDuration%3D4&seekTo={SEEK_TO}"
            ))
            // A development shell's libraries can be too new for the browser's
            .env_remove("LD_LIBRARY_PATH")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Couldn't start Chromium"),
    );

    let report = tokio::time::timeout(Duration::from_secs(180), received.recv())
        .await
        .expect("The page didn't report within 3 minutes")
        .unwrap();
    handle.stop(false).await;

    log::info!("{report:#}");
    for bitrate in moosicbox_files::segmented::default_bitrates() {
        let encoding = moosicbox_files::segmented::encoding(&harness_source, bitrate);
        log::info!("{bitrate} kbps: {} encodes", encoding.encodes());
    }
    let results = report["results"].as_array().unwrap();
    let names: Vec<_> = results
        .iter()
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    assert!(
        names.starts_with(&["hls.js", "dash.js"]),
        "players run: {names:?}"
    );
    for result in results {
        let name = &result["name"];
        assert_eq!(result["ok"], Value::Bool(true), "{name}: {result}");
        let start = Duration::from_millis(result["startMs"].as_u64().unwrap());
        assert!(start < START_WITHIN, "{name} took {start:?} to start");
        let duration = result["duration"].as_f64().unwrap();
        assert!(
            (duration - f64::from(TRACK_SECONDS)).abs() < 0.2,
            "{name}: {duration} s long"
        );
        let seeked = result["seekedTo"].as_f64().unwrap();
        assert!(
            (seeked - f64::from(SEEK_TO)).abs() < 0.5,
            "{name} seeked to {seeked}"
        );
        if name != "native HLS" {
            // The last frame ends the priming (46 ms) after the audio, give or
            // take the padding of the last frame (up to 23 ms), but the edit
            // list moves the stream back by the priming
            let ended = result["endedAt"].as_f64().unwrap() - f64::from(TRACK_SECONDS);
            assert!(
                (-0.001..0.024).contains(&ended),
                "{name} ended {ended} s after the audio"
            );
        }
    }
}
