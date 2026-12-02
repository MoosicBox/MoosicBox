#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(not(feature = "simulator"))]
//! The process-wide registry of live pipelines and the session monitor (spec/audio-pipeline
//! Phase 10).

use std::time::Duration;

use moosicbox_audio_pipeline::{
    Monitor, MonitorOptions, PipelineBuilder, PipelineRegistry,
    models::{
        ChannelLayout, MonitorMessage, NodeKind, PipelineEvent, PipelineState, SampleFormat,
        StreamSpec,
    },
    nodes::{ClockedSink, Signal, ToneSource},
};

fn runtime() -> switchy_async::runtime::Runtime {
    switchy_async::runtime::Builder::new()
        .flavor(switchy_async::RuntimeFlavor::MultiThread)
        .build()
        .unwrap()
}

#[test]
fn a_labelled_pipeline_is_listed_while_alive_and_monitored() {
    let tone = ToneSource::new(
        StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32),
        Signal::Sine {
            frequency: 1_000.0,
            amplitude: 0.5,
        },
        24_000,
    )
    .unwrap();
    let sink = ClockedSink::new(
        StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32),
        Duration::from_millis(50),
        Duration::from_millis(5),
    );
    let handle = PipelineBuilder::new(tone)
        .with_options(moosicbox_audio_pipeline::PipelineOptions {
            start_paused: true,
            ..Default::default()
        })
        .with_label("test: tone")
        .start(sink)
        .unwrap();
    let id = handle.live_id().expect("a labelled pipeline is registered");
    let registry = PipelineRegistry::global();
    let listed = registry
        .list()
        .into_iter()
        .find(|pipeline| pipeline.id == id)
        .expect("listed");
    assert_eq!(listed.label, "test: tone");
    let detail = registry.detail(id).unwrap();
    assert!(
        detail
            .description
            .nodes
            .values()
            .any(|node| node.kind == NodeKind::Sink),
        "{detail:?}"
    );

    let mut monitor = Monitor::new(&handle, MonitorOptions::default());
    assert!(monitor.measures_audio());
    handle.resume();
    let (frames, ended) = runtime().block_on(async {
        let mut frames = vec![];
        let mut ended = false;
        while let Some(message) = monitor.next().await {
            match message {
                MonitorMessage::Monitor(frame) => frames.push(frame),
                MonitorMessage::Event(record) => {
                    if matches!(
                        record.event,
                        PipelineEvent::StateChanged {
                            to: PipelineState::Finished,
                            ..
                        }
                    ) {
                        ended = true;
                        break;
                    }
                }
                MonitorMessage::Snapshot(_) | MonitorMessage::Closed => break,
            }
        }
        (frames, ended)
    });
    assert!(ended, "the monitor saw the pipeline finish");
    // 0.5 s in 50 ms windows (a few may be lost to the tap's lossy queue).
    assert!(frames.len() >= 8, "{} frames", frames.len());
    let steady = &frames[1..frames.len() - 1];
    for frame in steady {
        assert_eq!(frame.levels.len(), 2);
        assert!((frame.levels[0].peak - 0.5).abs() < 0.01, "{frame:?}");
        assert!(
            (frame.levels[0].rms - 0.5 / 2f32.sqrt()).abs() < 0.01,
            "{frame:?}"
        );
        assert_eq!(frame.spectrum.len(), 32);
    }

    // The registry holds no strong reference: the pipeline goes when its handle does.
    drop(handle);
    assert!(registry.list().iter().all(|pipeline| pipeline.id != id));
    assert!(registry.detail(id).is_none());
    // A pipeline without a label is not listed.
    let unlisted = PipelineBuilder::new(
        ToneSource::silence(
            StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32),
            480,
        )
        .unwrap(),
    )
    .start(moosicbox_audio_pipeline::nodes::NullSink::new(
        moosicbox_audio_pipeline::models::PortKind::Pcm,
    ))
    .unwrap();
    assert!(unlisted.live_id().is_none());
}
