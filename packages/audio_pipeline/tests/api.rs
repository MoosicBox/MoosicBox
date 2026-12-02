#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "api", not(feature = "simulator")))]
//! The live pipeline HTTP API (spec/audio-pipeline Phase 10): JSON shape of the session
//! list and detail, and the monitor websocket.

use std::time::Duration;

use actix_web::App;
use futures_util::StreamExt as _;
use moosicbox_audio_pipeline::{
    PipelineBuilder, PipelineHandle, PipelineOptions,
    models::{ChannelLayout, SampleFormat, StreamSpec},
    nodes::{ClockedSink, Signal, ToneSource},
};

fn playing(label: &str, seconds: u64) -> PipelineHandle {
    let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32);
    let tone = ToneSource::new(
        spec,
        Signal::Sine {
            frequency: 440.0,
            amplitude: 0.25,
        },
        48_000 * seconds,
    )
    .unwrap();
    PipelineBuilder::new(tone)
        .with_options(PipelineOptions {
            linger: true,
            ..PipelineOptions::default()
        })
        .with_label(label)
        .start(ClockedSink::new(
            spec,
            Duration::from_millis(50),
            Duration::from_millis(5),
        ))
        .unwrap()
}

fn app() -> App<
    impl actix_web::dev::ServiceFactory<
        actix_web::dev::ServiceRequest,
        Config = (),
        Response = actix_web::dev::ServiceResponse,
        Error = actix_web::Error,
        InitError = (),
    >,
> {
    App::new().service(moosicbox_audio_pipeline::api::bind_services(
        actix_web::web::scope("/audio-pipeline"),
    ))
}

#[actix_web::test]
async fn sessions_list_and_describe_live_pipelines() {
    let handle = playing("api test: list", 1);
    let id = handle.live_id().unwrap().0;
    let app = actix_web::test::init_service(app()).await;

    let request = actix_web::test::TestRequest::get()
        .uri("/audio-pipeline/sessions")
        .to_request();
    let list: serde_json::Value = actix_web::test::call_and_read_body_json(&app, request).await;
    let entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["ID"] == id)
        .unwrap_or_else(|| panic!("{list}"));
    assert_eq!(entry["LABEL"], "api test: list");
    assert!(entry["SNAPSHOT"]["NODES"].is_object(), "{entry}");
    assert!(entry["SNAPSHOT"]["QUEUES"].is_object(), "{entry}");

    let request = actix_web::test::TestRequest::get()
        .uri(&format!("/audio-pipeline/sessions/{id}"))
        .to_request();
    let detail: serde_json::Value = actix_web::test::call_and_read_body_json(&app, request).await;
    assert_eq!(detail["ID"], id);
    assert!(
        detail["DESCRIPTION"]["EDGES"]
            .as_array()
            .is_some_and(|edges| !edges.is_empty()),
        "{detail}"
    );

    drop(handle);
    let request = actix_web::test::TestRequest::get()
        .uri(&format!("/audio-pipeline/sessions/{id}"))
        .to_request();
    let response = actix_web::test::call_service(&app, request).await;
    assert_eq!(response.status(), actix_web::http::StatusCode::NOT_FOUND);
}

#[actix_web::test]
async fn the_websocket_streams_levels_events_and_snapshots() {
    let handle = playing("api test: ws", 2);
    let id = handle.live_id().unwrap().0;
    let mut server = actix_test::start(app);
    let mut socket = server
        .ws_at(&format!(
            "/audio-pipeline/sessions/{id}/ws?intervalMs=20&bands=16&snapshotMs=100"
        ))
        .await
        .unwrap();
    let mut kinds = std::collections::BTreeSet::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while kinds.len() < 3 && std::time::Instant::now() < deadline {
        let Some(Ok(frame)) = socket.next().await else {
            break;
        };
        if let actix_http::ws::Frame::Text(text) = frame {
            let message: serde_json::Value = serde_json::from_slice(&text).unwrap();
            let kind = message["type"].as_str().unwrap().to_string();
            if kind == "MONITOR" {
                let value = &message["value"];
                assert_eq!(value["SPECTRUM"].as_array().unwrap().len(), 16, "{message}");
                let peak = value["LEVELS"][0]["PEAK"].as_f64().unwrap();
                assert!(peak <= 0.26, "{message}");
            }
            kinds.insert(kind);
        }
    }
    assert!(kinds.contains("MONITOR"), "{kinds:?}");
    assert!(kinds.contains("SNAPSHOT"), "{kinds:?}");
    assert!(kinds.contains("EVENT"), "{kinds:?}");
    drop(handle);
}
