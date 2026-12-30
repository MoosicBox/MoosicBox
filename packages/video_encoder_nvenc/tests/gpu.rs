//! Encodes on the GPU of this machine, if it has one NVENC works on; skips otherwise.

use std::num::NonZeroU32;

use moosicbox_video_encoder::{Encoder as _, synthetic};
use moosicbox_video_encoder_nvenc::NvencFactory;
use moosicbox_video_pipeline::EncoderFactory as _;
use moosicbox_video_pipeline_models::{
    EncoderSettings, EncoderSpeed, FrameSpec, KeyframePolicy, PixelFormat, RateControl, Rational,
    Unsupported, VideoCodec,
};

#[test]
fn a_missing_driver_is_a_reason_not_a_failure() {
    let factories = NvencFactory::all(0);
    assert_eq!(factories.len(), 3);
    for factory in factories {
        if let Err(reason) = factory.availability() {
            assert!(matches!(reason, Unsupported::Unavailable(_)));
            assert!(factory.capabilities().codecs.is_empty());
        }
    }
}

#[test]
fn every_codec_of_the_gpu_puts_keyframes_where_asked() {
    for (factory, codec) in
        NvencFactory::all(0)
            .into_iter()
            .zip([VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1])
    {
        if let Err(reason) = factory.availability() {
            eprintln!("skipped {codec}: {reason}");
            continue;
        }
        let frame_rate = Rational::new(24_000, 1_001).unwrap();
        for b_frames in [0, factory.capabilities().max_b_frames.min(2)] {
            let settings = EncoderSettings {
                codec,
                frame: FrameSpec::new(PixelFormat::Nv12, 1_280, 720).unwrap(),
                frame_rate,
                time_base: Rational::MPEG_CLOCK,
                profile: None,
                level: None,
                rate_control: RateControl::ConstantQuality {
                    level: 24,
                    max_kbps: NonZeroU32::new(8_000),
                },
                buffer_kbits: None,
                keyframes: KeyframePolicy::for_segments(
                    Rational::new(2, 1).unwrap(),
                    frame_rate,
                    b_frames,
                ),
                speed: EncoderSpeed::Balanced,
            };
            let mut encoder = factory.open_native(&settings).unwrap();
            assert_eq!(encoder.config().codec(), codec);
            let mut packets = Vec::new();
            for index in 0..100 {
                let planes = synthetic::picture(&settings.frame, index);
                let frame = synthetic::frame(&settings.frame, &planes, index, frame_rate).unwrap();
                encoder.send(&frame, matches!(index, 0 | 17 | 31)).unwrap();
                packets.extend(std::iter::from_fn(|| encoder.receive()));
            }
            encoder.flush().unwrap();
            packets.extend(std::iter::from_fn(|| encoder.receive()));
            assert_eq!(packets.len(), 100);
            let keys: Vec<_> = (packets.iter())
                .filter(|packet| packet.key)
                .map(|packet| packet.pts.rescale(frame_rate.inverse()).unwrap().ticks())
                .collect();
            assert_eq!(keys, [0, 17, 31, 79], "{codec} with {b_frames} B-frames");
            assert!(packets.windows(2).all(|pair| pair[0].dts < pair[1].dts));
            assert!(packets.iter().all(|packet| packet.dts <= packet.pts));
        }
    }
}
