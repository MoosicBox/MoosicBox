//! Encodes a synthetic clip and checks the stream's structure.

use std::num::{NonZeroU32, NonZeroUsize};

use moosicbox_video_codec_config::av1::{
    Av1Config, OBU_SEQUENCE_HEADER, OBU_TEMPORAL_DELIMITER, obus,
};
use moosicbox_video_encoder::{EncodeError, EncodedPacket, Encoder, synthetic};
use moosicbox_video_encoder_rav1e::{Av1Encoder, Av1EncoderFactory, EncoderOptions};
use moosicbox_video_pipeline::{BackendPreference, CodecRegistry, FramePool};
use moosicbox_video_pipeline_models::{
    CodecConfig, ColorInfo, EncoderSettings, EncoderSpeed, FrameSpec, KeyframePolicy, PixelFormat,
    RateControl, Rational, Timestamp, VideoCodec,
};
use pretty_assertions::assert_eq;

fn settings(b_frames: u8) -> EncoderSettings {
    EncoderSettings {
        codec: VideoCodec::Av1,
        frame: FrameSpec::new(PixelFormat::Yuv420p, 172, 90)
            .unwrap()
            .with_color(ColorInfo::NTSC),
        frame_rate: Rational::new(24_000, 1_001).unwrap(),
        time_base: Rational::MPEG_CLOCK,
        profile: None,
        level: None,
        rate_control: RateControl::ConstantQuality {
            level: 20,
            max_kbps: None,
        },
        buffer_kbits: None,
        keyframes: KeyframePolicy {
            max_interval: NonZeroU32::new(12).unwrap(),
            closed_gop: true,
            scene_cut: false,
            b_frames,
        },
        speed: EncoderSpeed::Fastest,
    }
}

/// Encodes the frames `range` of the clip with key frames forced at `forced`.
fn encode(
    settings: &EncoderSettings,
    threads: usize,
    range: std::ops::Range<u32>,
    forced: &[u32],
) -> (CodecConfig, Vec<EncodedPacket>) {
    let options = EncoderOptions {
        threads: NonZeroUsize::new(threads),
    };
    let mut encoder = Av1Encoder::open(settings, options).unwrap();
    let mut packets = Vec::new();
    for index in range {
        let planes = synthetic::picture(&settings.frame, index);
        let frame = synthetic::frame(&settings.frame, &planes, index, settings.frame_rate).unwrap();
        encoder.send(&frame, forced.contains(&index)).unwrap();
        packets.extend(std::iter::from_fn(|| encoder.receive()));
    }
    encoder.flush().unwrap();
    packets.extend(std::iter::from_fn(|| encoder.receive()));
    (encoder.config().clone(), packets)
}

#[test]
fn keyframes_are_where_asked_and_at_the_interval_only() {
    for b_frames in [0, 3] {
        let settings = settings(b_frames);
        let (_, packets) = encode(&settings, 1, 0..40, &[0, 5, 6, 20]);
        assert_eq!(packets.len(), 40);
        let keys: Vec<_> = (0..40).filter(|&index| packets[index].key).collect();
        assert_eq!(keys, [0, 5, 6, 18, 20, 32], "{b_frames} B-frames");
    }
}

#[test]
fn the_record_is_that_of_every_key_frame() {
    for format in [
        PixelFormat::Yuv420p,
        PixelFormat::Nv12,
        PixelFormat::Yuv420p10,
        PixelFormat::P010,
    ] {
        let mut settings = settings(0);
        settings.frame.format = format;
        let (config, packets) = encode(&settings, 1, 0..14, &[0, 3]);
        let parsed = Av1Config::parse(config.bytes()).unwrap();
        let header = &parsed.sequence;
        assert_eq!((header.width, header.height), (172, 90));
        assert_eq!(header.bit_depth, format.bit_depth());
        assert_eq!((header.profile, header.level_idx), (0, 0));
        for packet in &packets {
            let units = obus(&packet.data).unwrap();
            assert!(units.iter().all(|obu| obu.kind != OBU_TEMPORAL_DELIMITER));
            let has_header = units.iter().any(|obu| obu.kind == OBU_SEQUENCE_HEADER);
            assert_eq!(has_header, packet.key);
            if packet.key {
                let own = Av1Config::from_temporal_unit(&packet.data).unwrap();
                assert_eq!(own.to_codec_config(), config);
            }
        }
    }
}

#[test]
fn packets_leave_in_display_order_with_their_frames_times() {
    let settings = settings(3);
    let (_, packets) = encode(&settings, 1, 0..16, &[0, 8]);
    let times: Vec<_> = packets.iter().map(|packet| packet.pts.ticks()).collect();
    assert_eq!(times[..3], [0, 3_754, 7_508]);
    assert!(times.is_sorted());
    assert!(packets.iter().all(|packet| packet.dts == packet.pts));
}

#[test]
fn a_segment_encoded_alone_equals_the_same_segment_of_a_longer_run() {
    for rate_control in [
        settings(0).rate_control,
        RateControl::Vbr {
            target_kbps: NonZeroU32::new(150).unwrap(),
            max_kbps: NonZeroU32::new(300).unwrap(),
        },
    ] {
        let mut settings = settings(3);
        settings.rate_control = rate_control;
        let (_, whole) = encode(&settings, 1, 0..24, &[0, 12]);
        let (_, alone) = encode(&settings, 3, 12..24, &[12]);
        assert_eq!(alone, whole[12..]);
    }
}

#[test]
fn coarser_quality_and_lower_rates_give_smaller_streams() {
    let size = |rate_control| {
        let mut settings = settings(0);
        settings.rate_control = rate_control;
        settings.keyframes.max_interval = NonZeroU32::new(48).unwrap();
        let (_, packets) = encode(&settings, 2, 0..96, &[]);
        let bytes: usize = packets.iter().map(|packet| packet.data.len()).sum();
        bytes * 8 / 1_000 / 4
    };
    let quality = |level, cap| {
        size(RateControl::ConstantQuality {
            level,
            max_kbps: NonZeroU32::new(cap),
        })
    };
    let (fine, coarse, capped) = (quality(10, 0), quality(35, 0), quality(10, 40));
    assert!(fine > 2 * coarse, "{fine} and {coarse} kbit/s");
    assert!(capped <= 48, "capped at 40: {capped} kbit/s");
}

/// The picture quality needs a decoder; see the spec's phase 7 and 10.
#[test]
#[ignore = "MoosicBox has no AV1 decoder yet"]
fn every_picture_survives_the_round_trip() {
    unimplemented!("decode with MoosicBox's AV1 decoder and compare with the source")
}

#[test]
fn misuse_is_an_error() {
    let settings = settings(0);
    let mut encoder = Av1Encoder::open(&settings, EncoderOptions::default()).unwrap();
    let other = FrameSpec::new(PixelFormat::Yuv420p, 64, 64).unwrap();
    let planes = synthetic::picture(&other, 0);
    let wrong = synthetic::frame(&other, &planes, 0, settings.frame_rate).unwrap();
    assert!(matches!(
        encoder.send(&wrong, false),
        Err(EncodeError::Frame(_))
    ));
    encoder.flush().unwrap();
    encoder.flush().unwrap();
    assert_eq!(encoder.receive(), None);
    let planes = synthetic::picture(&settings.frame, 0);
    let frame = synthetic::frame(&settings.frame, &planes, 0, settings.frame_rate).unwrap();
    assert_eq!(encoder.send(&frame, false), Err(EncodeError::Flushed));

    let mut low = settings;
    low.frame = FrameSpec::new(PixelFormat::Yuv420p, 1_920, 1_080).unwrap();
    low.level = Some(0);
    assert!(matches!(
        Av1Encoder::open(&low, EncoderOptions::default()),
        Err(EncodeError::Backend(_))
    ));
}

#[test]
fn the_registry_opens_it_for_the_pipeline() {
    let settings = settings(0);
    let mut registry = CodecRegistry::new();
    registry.register_encoder(Av1EncoderFactory::default());
    let mut encoder = registry
        .open_encoder(&settings, &BackendPreference::any())
        .unwrap()
        .codec;
    let pool = FramePool::default();
    let mut keys = Vec::new();
    for index in 0..6 {
        let pts = Timestamp::new(index, settings.frame_rate.inverse());
        let frame = pool.black_frame(settings.frame, pts).unwrap();
        encoder.send(frame, index == 4).unwrap();
    }
    encoder.flush().unwrap();
    while let Some(packet) = encoder.receive().unwrap() {
        keys.push(packet.keyframe);
    }
    assert_eq!(keys, [true, false, false, false, true, false]);

    let mut other = settings;
    other.frame.format = PixelFormat::Yuv444p;
    assert!(
        registry
            .open_encoder(&other, &BackendPreference::any())
            .is_err()
    );
}
