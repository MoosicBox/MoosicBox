#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(not(feature = "simulator"))]
//! Device sinks in real time (spec/audio-pipeline Phase 8): any input layout plays on any
//! device layout, and nothing caps output at two channels (K13).

use std::time::Duration;

use moosicbox_audio_pipeline::{
    PipelineBuilder,
    models::{ChannelLayout, SampleFormat, StreamSpec},
    nodes::{ClockedSink, Signal, ToneSource},
};

fn play(source: ChannelLayout, device: ChannelLayout) -> (Vec<f32>, u64) {
    let tone = ToneSource::new(
        StreamSpec::new(48_000, source, SampleFormat::F32),
        Signal::Sine {
            frequency: 440.0,
            amplitude: 0.5,
        },
        9_600,
    )
    .unwrap();
    let sink = ClockedSink::new(
        StreamSpec::new(48_000, device, SampleFormat::F32),
        Duration::from_millis(50),
        Duration::from_millis(5),
    );
    let capture = sink.capture();
    let clock = sink.sink_clock();
    let handle = PipelineBuilder::new(tone).start(sink).unwrap();
    handle.blocking().finished().unwrap();
    handle.blocking().stop();
    (capture.samples(), clock.consumed_frames())
}

#[test]
fn mono_plays_on_a_stereo_device() {
    let (samples, frames) = play(ChannelLayout::Mono, ChannelLayout::Stereo);
    assert_eq!(frames, 9_600);
    // Both channels carry the tone.
    let left = samples
        .iter()
        .step_by(2)
        .fold(0.0f32, |peak, s| peak.max(s.abs()));
    let right = samples
        .iter()
        .skip(1)
        .step_by(2)
        .fold(0.0f32, |peak, s| peak.max(s.abs()));
    assert!(left > 0.2 && right > 0.2, "left {left} right {right}");
}

#[test]
fn surround_plays_on_a_surround_device_with_every_channel() {
    let (samples, frames) = play(ChannelLayout::Surround5_1, ChannelLayout::Surround5_1);
    assert_eq!(frames, 9_600);
    for channel in 0..6 {
        let peak = samples
            .iter()
            .skip(channel)
            .step_by(6)
            .fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert!(peak > 0.2, "channel {channel} peak {peak}");
    }
}
