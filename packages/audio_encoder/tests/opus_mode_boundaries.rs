#![cfg(feature = "opus-native")]
//! Explicit native modes accept libopus's bitrate range, clamping instead of
//! rejecting; only invalid arguments reject, and they do so before touching
//! the Ogg sink.
use moosicbox_audio_encoder::opus_stream::{
    OpusEncodeBackend, OpusEncodeConfig, OpusEncodeMode, OpusStreamEncoder,
};
use std::io::{self, Write};

#[derive(Default)]
struct Sink(usize);
impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn hybrid_accepts_libopus_bitrates_for_all_supported_layouts() {
    for sample_rate in [24_000, 48_000] {
        for channels in [1, 2] {
            for divisor in [100, 50] {
                let base = OpusEncodeConfig {
                    backend: OpusEncodeBackend::Native,
                    mode: OpusEncodeMode::Hybrid,
                    sample_rate,
                    channels,
                    frame_size: sample_rate as usize / divisor,
                    ..Default::default()
                };
                let mut sink = Sink::default();
                assert!(
                    OpusStreamEncoder::new(&mut sink, OpusEncodeConfig { bitrate: 0, ..base })
                        .is_err(),
                    "{base:?}"
                );
                assert_eq!(sink.0, 0, "invalid configuration wrote headers");
                for bitrate in [500, 15_999, 31_999, 32_000, 128_000, 256_000, 256_001] {
                    assert!(
                        OpusStreamEncoder::new(
                            Sink::default(),
                            OpusEncodeConfig { bitrate, ..base }
                        )
                        .is_ok(),
                        "{base:?} bitrate={bitrate}"
                    );
                }
            }
        }
    }
}

#[test]
fn native_modes_clamp_bitrates_and_reject_only_invalid_arguments_before_headers() {
    for (mode, channels, frame_size) in [
        (OpusEncodeMode::Celt, 1, 120),
        (OpusEncodeMode::Celt, 2, 120),
        (OpusEncodeMode::Celt, 1, 240),
        (OpusEncodeMode::Celt, 2, 240),
        (OpusEncodeMode::Celt, 1, 480),
        (OpusEncodeMode::Celt, 2, 960),
        (OpusEncodeMode::Silk, 1, 160),
        (OpusEncodeMode::Silk, 2, 320),
        (OpusEncodeMode::Hybrid, 1, 480),
        (OpusEncodeMode::Hybrid, 2, 480),
        (OpusEncodeMode::Hybrid, 2, 960),
        (OpusEncodeMode::Auto, 1, 160),
        (OpusEncodeMode::Auto, 2, 960),
    ] {
        let base = OpusEncodeConfig {
            backend: OpusEncodeBackend::Native,
            mode,
            channels,
            frame_size,
            sample_rate: match (mode, frame_size) {
                (OpusEncodeMode::Silk, _) => 16000,
                (OpusEncodeMode::Auto, 160) => 8000,
                _ => 48000,
            },
            ..Default::default()
        };
        let mut sink = Sink::default();
        assert!(
            OpusStreamEncoder::new(&mut sink, OpusEncodeConfig { bitrate: 0, ..base }).is_err(),
            "{base:?}"
        );
        assert_eq!(sink.0, 0, "invalid configuration wrote headers");
        for bitrate in [1, 500, 16_000, 128_001, 256_001, 1_000_000] {
            assert!(
                OpusStreamEncoder::new(Sink::default(), OpusEncodeConfig { bitrate, ..base })
                    .is_ok(),
                "{base:?} bitrate={bitrate}"
            );
        }
    }
}
