#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "cpal")]
//! The CPAL device sink on real hardware (spec/audio-pipeline Phase 8). Ignored by default:
//! it needs an audio device. Run: `cargo test -p moosicbox_audio_output --test device --
//! --ignored --nocapture`.

use std::time::Duration;

use moosicbox_audio_output::device::{default_device, scan_devices};
use moosicbox_audio_pipeline::{
    PipelineBuilder,
    models::{ChannelLayout, SampleFormat, StreamSpec},
    nodes::{Signal, ToneSource},
};

#[test]
#[ignore = "needs an audio output device"]
fn plays_silence_on_the_default_device() {
    for device in scan_devices() {
        println!(
            "{}: default {:?}, {} formats",
            device.info.name,
            device.info.default_spec,
            device.info.supported.len()
        );
    }
    let device = default_device().expect("a default output device");
    let sink = device.open().unwrap();
    let clock = sink.clock().expect("a device sink has a clock");
    // Half a second of digital silence at 44.1 kHz: the pipeline converts it to the
    // device's format.
    let source = ToneSource::new(
        StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::F32),
        Signal::Silence,
        22_050,
    )
    .unwrap();
    let handle = PipelineBuilder::new(source).start_boxed(sink).unwrap();
    handle.blocking().finished().unwrap();
    let stats = clock.stats();
    println!("consumed {} frames, {stats:?}", clock.consumed_frames());
    assert!(clock.consumed_frames() > 0);
    assert!(stats.played.is_some());
    handle.blocking().stop();
    std::thread::sleep(Duration::from_millis(100));
}
