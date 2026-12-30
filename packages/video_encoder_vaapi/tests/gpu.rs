//! Encodes on the GPU of this machine, if it has one VA-API works on; skips otherwise.

use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
};

use moosicbox_video_codec_config::{avc, hevc, nal::length_prefixed_units};
use moosicbox_video_encoder::{EncodedPacket, Encoder as _, synthetic};
use moosicbox_video_encoder_vaapi::{DEFAULT_DEVICE, VaapiFactory};
use moosicbox_video_pipeline::EncoderFactory as _;
use moosicbox_video_pipeline_models::{
    CodecConfig, EncoderSettings, EncoderSpeed, FrameSpec, KeyframePolicy, PixelFormat,
    RateControl, Rational, Unsupported, VideoCodec,
};

/// The render node to encode on: `VAAPI_DEVICE` if set, otherwise the first one whose driver
/// encodes something (the first GPU may well have no VA-API driver), otherwise the default.
fn device() -> PathBuf {
    if let Some(device) = std::env::var_os("VAAPI_DEVICE") {
        return device.into();
    }
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    nodes
        .into_iter()
        .find(|node| {
            VaapiFactory::all(node)
                .iter()
                .any(|factory| factory.availability().is_ok())
        })
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DEVICE))
}

#[test]
fn a_missing_driver_is_a_reason_not_a_failure() {
    let factories = VaapiFactory::all(Path::new(DEFAULT_DEVICE));
    assert_eq!(factories.len(), 3);
    for factory in factories {
        if let Err(reason) = factory.availability() {
            assert!(matches!(reason, Unsupported::Unavailable(_)));
            assert!(factory.capabilities().codecs.is_empty());
        }
    }
}

/// Writes the stream as Annex B to `<VAAPI_DUMP_DIR>/<name>`, if that is set, for a decoder
/// to check: the parameter sets, then every sample's NAL units.
fn dump(name: &str, config: &CodecConfig, packets: &[EncodedPacket]) {
    let Some(directory) = std::env::var_os("VAAPI_DUMP_DIR") else {
        return;
    };
    let sets = match config.codec() {
        VideoCodec::H264 => {
            let config = avc::AvcConfig::parse(config.bytes()).unwrap();
            [config.sps, config.pps].concat()
        }
        VideoCodec::Hevc => {
            let config = hevc::HevcConfig::parse(config.bytes()).unwrap();
            [config.vps, config.sps, config.pps].concat()
        }
        _ => return,
    };
    let mut stream = Vec::new();
    let units = (packets.iter())
        .flat_map(|packet| length_prefixed_units(&packet.data).unwrap())
        .map(<[u8]>::to_vec);
    for unit in sets.into_iter().chain(units) {
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&unit);
    }
    let path = Path::new(&directory).join(name);
    std::fs::write(&path, stream).unwrap();
    eprintln!("wrote {}", path.display());
}

#[test]
fn every_codec_of_the_gpu_puts_keyframes_where_asked() {
    let device = device();
    eprintln!("encoding on {}", device.display());
    // What the pipeline gives a GPU most: HD in NV12, and DVD sizes in planar 4:2:0, whose
    // width is no multiple of 16.
    let frames = [
        FrameSpec::new(PixelFormat::Nv12, 1_280, 720).unwrap(),
        FrameSpec::new(PixelFormat::Yuv420p, 854, 480).unwrap(),
    ];
    for frame in frames {
        for (factory, codec) in VaapiFactory::all(&device).into_iter().zip([
            VideoCodec::H264,
            VideoCodec::Hevc,
            VideoCodec::Av1,
        ]) {
            if let Err(reason) = factory.availability() {
                eprintln!("skipped {codec}: {reason}");
                continue;
            }
            let frame_rate = Rational::new(24_000, 1_001).unwrap();
            let settings = EncoderSettings {
                codec,
                frame,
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
                    0,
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
            let bytes: usize = packets.iter().map(|packet| packet.data.len()).sum();
            let (width, height) = (frame.width, frame.height);
            eprintln!(
                "{codec} {width}x{height} {:?}: {} frames, {bytes} bytes, keyframes at {keys:?}",
                frame.format,
                packets.len(),
            );
            assert_eq!(keys, [0, 17, 31, 79], "{codec}");
            assert!(packets.windows(2).all(|pair| pair[0].dts < pair[1].dts));
            assert!(packets.iter().all(|packet| packet.dts <= packet.pts));
            dump(
                &format!("{codec}-{width}x{height}.{codec}").to_lowercase(),
                encoder.config(),
                &packets,
            );
        }
    }
}
