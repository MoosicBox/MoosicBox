//! Encodes a synthetic clip and decodes it with `MoosicBox`'s own H.264 decoder backend.

use std::num::{NonZeroU32, NonZeroUsize};

use moosicbox_video_codec_config::avc::{AvcConfig, SpsInfo};
use moosicbox_video_decoder_h264_soft::{DecoderOptions, H264Decoder, Packet};
use moosicbox_video_encoder::{EncodeError, EncodedPacket, Encoder, synthetic};
use moosicbox_video_encoder_h264_soft::{EncoderOptions, H264Encoder, H264EncoderFactory};
use moosicbox_video_pipeline::{BackendPreference, CodecRegistry, FramePool};
use moosicbox_video_pipeline_models::{
    CodecConfig, CodecProfile, ColorInfo, EncoderSettings, EncoderSpeed, FrameSpec, KeyframePolicy,
    PixelFormat, RateControl, Rational, Timestamp, VideoCodec,
};
use pretty_assertions::assert_eq;

fn settings(b_frames: u8) -> EncoderSettings {
    EncoderSettings {
        codec: VideoCodec::H264,
        // Neither side is a multiple of 16, so the picture is cropped.
        frame: FrameSpec::new(PixelFormat::Yuv420p, 172, 90)
            .unwrap()
            .with_sample_aspect(Rational::new(32, 27).unwrap())
            .with_color(ColorInfo::NTSC),
        frame_rate: Rational::new(24_000, 1_001).unwrap(),
        time_base: Rational::MPEG_CLOCK,
        profile: None,
        level: None,
        rate_control: RateControl::ConstantQuality {
            level: 22,
            max_kbps: None,
        },
        buffer_kbits: None,
        keyframes: KeyframePolicy {
            max_interval: NonZeroU32::new(12).unwrap(),
            closed_gop: true,
            scene_cut: false,
            b_frames,
        },
        speed: EncoderSpeed::Fast,
    }
}

/// Encodes the frames `range` of the clip with keyframes forced at `forced`.
fn encode(
    settings: &EncoderSettings,
    range: std::ops::Range<u32>,
    forced: &[u32],
) -> (CodecConfig, Vec<EncodedPacket>) {
    let options = EncoderOptions {
        threads: NonZeroUsize::new(2),
    };
    let mut encoder = H264Encoder::open(settings, options).unwrap();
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

/// The frame numbers of the keyframes, from their timestamps.
fn keys(settings: &EncoderSettings, packets: &[EncodedPacket]) -> Vec<i64> {
    packets
        .iter()
        .filter(|packet| packet.key)
        .map(|packet| {
            let frame = packet.pts.rescale(settings.frame_rate.inverse());
            frame.unwrap().ticks()
        })
        .collect()
}

/// Decodes `packets` and returns each picture's worst plane PSNR against the clip.
fn quality(
    settings: &EncoderSettings,
    config: &CodecConfig,
    packets: &[EncodedPacket],
) -> Vec<f64> {
    let mut decoder = H264Decoder::new(Some(config), DecoderOptions::default()).unwrap();
    let mut quality = Vec::new();
    let planar = settings.frame.with_format(PixelFormat::Yuv420p);
    let mut take = |decoder: &mut H264Decoder| {
        while let Some(picture) = decoder.receive().unwrap() {
            assert_eq!(*picture.spec(), planar);
            let index = picture.pts().unwrap();
            let index = index
                .rescale(settings.frame_rate.inverse())
                .unwrap()
                .ticks();
            assert_eq!(index, i64::try_from(quality.len()).unwrap());
            let source = synthetic::picture(&planar, u32::try_from(index).unwrap());
            quality.push(
                (source.iter().zip(picture.to_planes()))
                    .map(|(source, decoded)| synthetic::psnr(source, &decoded))
                    .fold(f64::INFINITY, f64::min),
            );
        }
    };
    for packet in packets {
        decoder
            .send(&Packet::new(&packet.data).with_pts(packet.pts))
            .unwrap();
        take(&mut decoder);
    }
    decoder.flush().unwrap();
    take(&mut decoder);
    quality
}

#[test]
fn every_picture_survives_the_round_trip() {
    for (b_frames, profile, format) in [
        (
            0,
            Some(CodecProfile::H264ConstrainedBaseline),
            PixelFormat::Yuv420p,
        ),
        (0, Some(CodecProfile::H264Main), PixelFormat::Nv12),
        (2, None, PixelFormat::Yuv420p),
        (3, None, PixelFormat::Nv12),
    ] {
        let mut settings = settings(b_frames);
        settings.profile = profile;
        settings.frame.format = format;
        let (config, packets) = encode(&settings, 0..30, &[0, 7]);
        assert_eq!(packets.len(), 30);
        let quality = quality(&settings, &config, &packets);
        assert_eq!(quality.len(), 30);
        let worst = quality.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(
            worst > 36.0,
            "{profile:?} with {b_frames} B-frames: {worst} dB"
        );
    }
}

#[test]
fn keyframes_are_where_asked_and_at_the_interval_only() {
    for b_frames in [0, 2] {
        let settings = settings(b_frames);
        let (_, packets) = encode(&settings, 0..40, &[0, 5, 6, 7, 20]);
        assert_eq!(keys(&settings, &packets), [0, 5, 6, 7, 19, 20, 32]);
    }
}

#[test]
fn keyframes_in_a_row_decode_as_separate_pictures() {
    let mut settings = settings(0);
    settings.keyframes.max_interval = NonZeroU32::new(1).unwrap();
    let (config, packets) = encode(&settings, 0..8, &[1, 2, 5]);
    assert!(packets.iter().all(|packet| packet.key));
    assert!(packets.windows(2).all(|pair| pair[0].data != pair[1].data));
    assert_eq!(quality(&settings, &config, &packets).len(), 8);
}

#[test]
fn packets_are_timed_in_decoding_order() {
    let settings = settings(2);
    let (_, packets) = encode(&settings, 0..20, &[0, 10]);
    assert!(packets.windows(2).all(|pair| pair[0].dts < pair[1].dts));
    assert!(packets.iter().all(|packet| packet.dts <= packet.pts));
    let mut shown: Vec<_> = packets.iter().map(|packet| packet.pts.ticks()).collect();
    assert!(!shown.is_sorted());
    shown.sort_unstable();
    assert_eq!(shown[..3], [0, 3_754, 7_508]);
}

#[test]
fn a_segment_encoded_alone_equals_the_same_segment_of_a_longer_run() {
    for rate_control in [
        settings(0).rate_control,
        RateControl::Vbr {
            target_kbps: NonZeroU32::new(300).unwrap(),
            max_kbps: NonZeroU32::new(450).unwrap(),
        },
    ] {
        let mut settings = settings(2);
        settings.rate_control = rate_control;
        let (_, whole) = encode(&settings, 0..36, &[0, 12, 24]);
        let (_, alone) = encode(&settings, 12..24, &[12]);
        assert_eq!(alone, whole[12..24]);
    }
}

#[test]
fn the_record_carries_what_the_settings_say() {
    let settings = settings(2);
    let (config, _) = encode(&settings, 0..1, &[]);
    let config = AvcConfig::parse(config.bytes()).unwrap();
    let info = SpsInfo::parse(&config.sps[0]).unwrap();
    assert_eq!((info.width, info.height), (172, 90));
    assert_eq!((info.profile_idc, info.level_idc), (100, 11));
}

#[test]
fn the_bitrate_follows_the_rate_control() {
    // The average after the first two seconds, in which the controller finds its quantiser.
    let rate = |rate_control| {
        let mut settings = settings(0);
        settings.rate_control = rate_control;
        settings.keyframes.max_interval = NonZeroU32::new(48).unwrap();
        let (_, packets) = encode(&settings, 0..192, &[]);
        let bytes: usize = packets[48..].iter().map(|packet| packet.data.len()).sum();
        bytes * 8 / 1_000 / 6
    };
    let kbps = |kbps| NonZeroU32::new(kbps).unwrap();
    let cbr = rate(RateControl::Cbr { kbps: kbps(60) });
    assert!((51..=69).contains(&cbr), "CBR 60: {cbr} kbit/s");
    let vbr = rate(RateControl::Vbr {
        target_kbps: kbps(40),
        max_kbps: kbps(60),
    });
    assert!((34..=46).contains(&vbr), "VBR 40: {vbr} kbit/s");
    let quality = |max_kbps| {
        rate(RateControl::ConstantQuality {
            level: 14,
            max_kbps,
        })
    };
    let (free, capped) = (quality(None), quality(Some(kbps(40))));
    assert!(free > 50, "uncapped: {free} kbit/s");
    assert!(capped <= 44, "capped at 40: {capped} kbit/s");
}

#[test]
fn misuse_is_an_error() {
    let settings = settings(0);
    let mut encoder = H264Encoder::open(&settings, EncoderOptions::default()).unwrap();
    let other = FrameSpec::new(PixelFormat::Yuv420p, 64, 64).unwrap();
    let planes = synthetic::picture(&other, 0);
    let wrong = synthetic::frame(&other, &planes, 0, settings.frame_rate).unwrap();
    assert!(matches!(
        encoder.send(&wrong, false),
        Err(EncodeError::Frame(_))
    ));
    let planes = synthetic::picture(&settings.frame, 0);
    let frame = synthetic::frame(&settings.frame, &planes, 0, settings.frame_rate).unwrap();
    encoder.send(&frame, false).unwrap();
    assert!(matches!(
        encoder.send(&frame, false),
        Err(EncodeError::Frame(_))
    ));
    encoder.flush().unwrap();
    encoder.flush().unwrap();
    assert_eq!(encoder.send(&frame, false), Err(EncodeError::Flushed));
    assert!(encoder.receive().unwrap().key);
    assert_eq!(encoder.receive(), None);
}

#[test]
fn the_registry_opens_it_for_the_pipeline() {
    let settings = settings(0);
    let mut registry = CodecRegistry::new();
    registry.register_encoder(H264EncoderFactory::default());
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
