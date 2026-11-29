#![cfg(all(feature = "aac", feature = "flac", feature = "mp3"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
//! Failing regression tests for known defects in the legacy encoders and output
//! (spec/audio-pipeline, "Known Defects"). Each test is `#[ignore]`d with its defect
//! id until the phase that fixes it un-ignores it.

use std::sync::{Arc, atomic::AtomicUsize};

use moosicbox_audio_output::{
    AudioHandle, AudioOutput, AudioOutputError, AudioWrite,
    encoder::{AudioEncoder, aac::AacEncoder, flac::FlacEncoder, mp3::Mp3Encoder},
};
use symphonia::core::audio::{AudioBuffer, AudioMut, AudioSpec, layouts};

fn tone(rate: u32, mono: bool, frames: usize) -> AudioBuffer<f32> {
    let channels = if mono {
        layouts::CHANNEL_LAYOUT_MONO
    } else {
        layouts::CHANNEL_LAYOUT_STEREO
    };
    let mut buffer = AudioBuffer::new(AudioSpec::new(rate, channels), frames);
    buffer.render_silence(Some(frames));
    for plane in buffer.iter_planes_mut() {
        for (i, sample) in plane.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let phase = i as f32 * 0.05;
            *sample = phase.sin() * 0.25;
        }
    }
    buffer
}

fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

/// K5: a FLAC encode fed in several batches must be one stream with one `fLaC` header.
#[test_log::test]
#[ignore = "K5: FlacEncoder emits a complete fLaC stream per input batch"]
fn k5_flac_multi_batch_encode_is_a_single_stream() {
    let mut encoder = FlacEncoder::new();
    let mut bytes = vec![];
    for _ in 0..3 {
        bytes.extend_from_slice(&encoder.encode(tone(44_100, false, 4096)).unwrap());
    }
    bytes.extend_from_slice(&encoder.finish().unwrap());
    assert_eq!(count_occurrences(&bytes, b"fLaC"), 1);
}

/// K6: encoders must accept mono input instead of failing with `UnsupportedChannels`.
#[test_log::test]
#[ignore = "K6: AAC/FLAC/MP3 encoders reject non-stereo input"]
fn k6_encoders_accept_mono_input() {
    let encoders: Vec<(&str, Box<dyn AudioEncoder>)> = vec![
        ("aac", Box::new(AacEncoder::new())),
        ("flac", Box::new(FlacEncoder::new())),
        ("mp3", Box::new(Mp3Encoder::new())),
    ];
    let mut failures = vec![];
    for (name, mut encoder) in encoders {
        if let Err(err) = encoder.encode(tone(44_100, true, 4096)) {
            failures.push(format!("{name}: {err:?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// K6: encoders must not resample a native 48 kHz input down to a hardcoded 44.1 kHz.
#[test_log::test]
#[ignore = "K6: AAC/FLAC/MP3 encoders hardcode a 44.1 kHz output rate"]
fn k6_encoders_keep_supported_input_rate() {
    let encoders: Vec<(&str, Box<dyn AudioEncoder>)> = vec![
        ("aac", Box::new(AacEncoder::new())),
        ("flac", Box::new(FlacEncoder::new())),
        ("mp3", Box::new(Mp3Encoder::new())),
    ];
    let mut failures = vec![];
    for (name, mut encoder) in encoders {
        let _ = encoder.encode(tone(48_000, false, 4096));
        let rate = encoder.spec().rate();
        if rate != 48_000 {
            failures.push(format!("{name}: output rate {rate}"));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

struct NullWriter;

impl AudioWrite for NullWriter {
    fn write(&mut self, decoded: AudioBuffer<f32>) -> Result<usize, AudioOutputError> {
        use symphonia::core::audio::Audio as _;
        Ok(decoded.frames())
    }

    fn flush(&mut self) -> Result<(), AudioOutputError> {
        Ok(())
    }

    fn set_consumed_samples(&mut self, _consumed_samples: Arc<AtomicUsize>) {}

    fn handle(&self) -> AudioHandle {
        unimplemented!("not used by this test")
    }
}

/// K13: a stereo output must accept mono input (upmix), not fail with `UnsupportedChannels`.
#[test_log::test]
#[ignore = "K13: AudioOutput rejects input whose channel count differs from the device"]
fn k13_stereo_output_accepts_mono_input() {
    let mut output = AudioOutput::new(
        "test".to_string(),
        "test".to_string(),
        AudioSpec::new(44_100, layouts::CHANNEL_LAYOUT_STEREO),
        Box::new(NullWriter),
    );
    let result = AudioWrite::write(&mut output, tone(44_100, true, 1024));
    assert!(result.is_ok(), "{result:?}");
}
