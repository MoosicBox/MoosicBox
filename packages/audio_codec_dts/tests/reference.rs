#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Public DTS streams, compared with what an independent decoder makes of them.
//!
//! The streams come from `test_fixtures/generate.sh`; without them the tests are skipped.

use std::{
    fs,
    path::{Path, PathBuf},
};

use moosicbox_audio_codec_dts::{Decoder, DtsDecoderFactory, Splitter};
use moosicbox_audio_pipeline::{
    Chain, Data, EncodedPacket, FormatInfo, Item, StreamEvent,
    models::{
        ChannelLayout, ChannelMask, Codec, Epoch, Format, MediaPos, PacketFormat, PortKind,
        SampleFormat, StreamSpec, TrackTag,
    },
    nodes::{AudioDecoderRegistry, CaptureSink, DecodeNode, MemoryPacketSource},
};

const LAYOUT_6_1: ChannelLayout = ChannelLayout::from_mask(ChannelMask::SURROUND_6_1);

/// `name` among the generated fixtures, if they are there.
fn fixture(name: &str) -> Option<PathBuf> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/generated");
    if directory.exists() {
        return Some(directory.join(name));
    }
    eprintln!("skipped: run test_fixtures/generate.sh");
    None
}

struct Decoded {
    rate: u32,
    layout: ChannelLayout,
    planes: Vec<Vec<i32>>,
    /// The samples that are not certainly lossless.
    lossy: usize,
}

fn split(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut splitter = Splitter::new();
    splitter.push(stream);
    let mut frames = vec![];
    while let Some(frame) = splitter.next_frame(true) {
        frames.push(frame.to_vec());
    }
    frames
}

fn decode(path: &Path) -> Decoded {
    let mut decoder = Decoder::new();
    let mut decoded: Option<Decoded> = None;
    for frame in split(&fs::read(path).unwrap()) {
        let frame = decoder.decode(&frame).unwrap().unwrap();
        let decoded = decoded.get_or_insert_with(|| Decoded {
            rate: frame.sample_rate,
            layout: frame.layout,
            planes: vec![vec![]; frame.planes.len()],
            lossy: 0,
        });
        assert_eq!(frame.sample_rate, decoded.rate, "{}", path.display());
        assert_eq!(frame.layout, decoded.layout, "{}", path.display());
        if !frame.lossless {
            decoded.lossy += frame.samples;
        }
        for (all, plane) in decoded.planes.iter_mut().zip(&frame.planes) {
            all.extend(plane.samples());
        }
    }
    decoded.unwrap()
}

/// The reference's samples of every channel, as raw words.
fn reference(path: &Path, extension: &str, channels: usize) -> Vec<Vec<[u8; 4]>> {
    let mut name = path.as_os_str().to_owned();
    name.push(extension);
    let data = fs::read(name).unwrap();
    let words = data.as_chunks().0;
    (0..channels)
        .map(|channel| {
            words
                .iter()
                .skip(channel)
                .step_by(channels)
                .copied()
                .collect()
        })
        .collect()
}

/// Checks that no sample from `start` on is further from the reference's than its channel's limit,
/// in 24-bit steps. Channels without a limit are not compared.
fn assert_fixed(
    name: &str,
    path: &Path,
    decoded: &Decoded,
    start: usize,
    limit: impl Fn(usize) -> Option<i64>,
) {
    let reference = reference(path, ".s32le", decoded.planes.len());
    for (channel, (plane, expected)) in decoded.planes.iter().zip(&reference).enumerate() {
        // The other decoder can drop frames at the end.
        assert!(
            expected.len() > start && plane.len() >= expected.len(),
            "{name}: {} samples, not {}",
            plane.len(),
            expected.len()
        );
        let Some(limit) = limit(channel) else {
            continue;
        };
        let wrong = plane
            .iter()
            .zip(expected)
            .skip(start)
            .position(|(&sample, expected)| {
                let difference =
                    (i64::from(sample) << 8) - i64::from(i32::from_le_bytes(*expected));
                difference.abs() > limit << 8
            });
        assert_eq!(
            wrong, None,
            "{name}: first wrong sample of channel {channel}"
        );
    }
}

#[test]
fn lossless_streams_are_bit_exact() {
    // The reference starts with the lossy core, once more where the core takes over.
    for (name, rate, layout, start) in [
        (
            "master_audio_7.1_24bit.dts",
            48_000,
            ChannelLayout::Surround7_1,
            512,
        ),
        (
            "xll_51_16_192_768_0.dtshd",
            192_000,
            ChannelLayout::Surround5_1,
            0,
        ),
        (
            "xll_51_16_192_768_1.dtshd",
            192_000,
            ChannelLayout::Surround5_1,
            0,
        ),
        (
            "xll_51_24_48_768.dtshd",
            48_000,
            ChannelLayout::Surround5_1,
            0,
        ),
        (
            "xll_51_24_48_none.dtshd",
            48_000,
            ChannelLayout::Surround5_1,
            0,
        ),
        (
            "xll_71_24_48_768_0.dtshd",
            48_000,
            ChannelLayout::Surround7_1,
            512,
        ),
        (
            "xll_71_24_48_768_1.dtshd",
            48_000,
            ChannelLayout::Surround7_1,
            512,
        ),
        (
            "xll_71_24_96_768.dtshd",
            96_000,
            ChannelLayout::Surround7_1,
            1024,
        ),
        (
            "xll_x96_51_24_96_1509.dtshd",
            96_000,
            ChannelLayout::Surround5_1,
            0,
        ),
        ("xll_xch_61_24_48_768.dtshd", 48_000, LAYOUT_6_1, 2048),
    ] {
        let Some(path) = fixture(name) else { return };
        let decoded = decode(&path);
        assert_eq!((decoded.rate, decoded.layout), (rate, layout), "{name}");
        // At most the first frame needs a core that nothing came before.
        assert!(decoded.lossy <= 2048, "{name}: {}", decoded.lossy);
        assert_fixed(name, &path, &decoded, start, |_| Some(0));
    }
}

#[test]
fn lossy_streams_match_within_the_tolerance() {
    // These hold against a floating-point decoder, in 24-bit steps. A limit is what its cause
    // amounts to, measured against the exact result; see the README. Widen none without a cause.

    /// This decoder's filter bank rounds to 24 bits between its stages, as lossless streams need
    /// it, and some stages amplify that: up to 173 steps. The other decoder is off by up to 3.
    const TOLERANCE: f64 = 176.0;
    /// The LFE channel: this decoder's last rounding, 0.5, and the other's single precision, 0.7.
    const LFE_TOLERANCE: f64 = 1.25;
    /// The LFE channel of XXCH streams, which undoing the down-mix raises by √2, errors included:
    /// 1.2 and 0.8.
    const RAISED_LFE_TOLERANCE: f64 = 2.0;
    /// The LFE channel at 96 kHz. The other decoder doubles the rate with 1/4 and 3/4 instead of
    /// the factors of table 6-11, for up to 2.5 steps; this one rounds twice, for up to 1.
    const WIDE_LFE_TOLERANCE: f64 = 3.5;
    /// Both of these.
    const RAISED_WIDE_LFE_TOLERANCE: f64 = 4.0;

    /// The surround channels of one stream against the fixed-point decoder, which are otherwise
    /// exact: its joint scale factor 70 is 185145, where the standard's 1.41254 is 185144. That
    /// is up to 64 steps in every joint subband at full scale; 44 are measured.
    const JOINT_SCALE_TOLERANCE: i64 = 44;

    const LFE: usize = 3;
    for (name, rate, layout) in [
        ("dts_es.dts", 48_000, LAYOUT_6_1),
        (
            "core_51_24_48_768_0.dtshd",
            48_000,
            ChannelLayout::Surround5_1,
        ),
        (
            "core_51_24_48_768_1.dtshd",
            48_000,
            ChannelLayout::Surround5_1,
        ),
        (
            "x96_51_24_96_1509.dtshd",
            96_000,
            ChannelLayout::Surround5_1,
        ),
        ("x96_xch_61_24_96_3840.dtshd", 96_000, LAYOUT_6_1),
        (
            "x96_xxch_71_24_96_3840.dtshd",
            96_000,
            ChannelLayout::Surround7_1,
        ),
        (
            "xbr_51_24_48_3840.dtshd",
            48_000,
            ChannelLayout::Surround5_1,
        ),
        ("xbr_xch_61_24_48_3840.dtshd", 48_000, LAYOUT_6_1),
        (
            "xbr_xxch_71_24_48_3840.dtshd",
            48_000,
            ChannelLayout::Surround7_1,
        ),
        ("xch_61_24_48_768.dtshd", 48_000, LAYOUT_6_1),
        (
            "xxch_71_24_48_2046.dtshd",
            48_000,
            ChannelLayout::Surround7_1,
        ),
    ] {
        let Some(path) = fixture(name) else { return };
        let decoded = decode(&path);
        assert_eq!((decoded.rate, decoded.layout), (rate, layout), "{name}");
        // The other fixed-point decoder interpolates the LFE channel of lossy streams with the
        // filter for lossless ones.
        assert_fixed(name, &path, &decoded, 0, |channel| match channel {
            LFE => None,
            4.. if name == "xch_61_24_48_768.dtshd" => Some(JOINT_SCALE_TOLERANCE),
            _ => Some(0),
        });
        let reference = reference(&path, ".f32le", decoded.planes.len());
        for (channel, (plane, expected)) in decoded.planes.iter().zip(&reference).enumerate() {
            // The other streams are test tones beyond full scale, which only a decoder without
            // floating-point numbers clips before it takes channels apart.
            if channel != LFE && name != "dts_es.dts" {
                continue;
            }
            let worst = plane
                .iter()
                .zip(expected)
                .map(|(&sample, expected)| {
                    let expected = f64::from(f32::from_le_bytes(*expected)) * 8_388_608.0;
                    (f64::from(sample) - expected.clamp(-8_388_608.0, 8_388_607.0)).abs()
                })
                .fold(0.0, f64::max);
            let raised = name.contains("_xxch_") || name.starts_with("xxch_");
            let limit = match (channel, rate, raised) {
                (LFE, 96_000, true) => RAISED_WIDE_LFE_TOLERANCE,
                (LFE, 96_000, false) => WIDE_LFE_TOLERANCE,
                (LFE, _, true) => RAISED_LFE_TOLERANCE,
                (LFE, _, false) => LFE_TOLERANCE,
                _ => TOLERANCE,
            };
            assert!(
                worst <= limit,
                "{name}: channel {channel} is off by {worst}"
            );
        }
    }
}

#[test]
fn a_pipeline_follows_the_streams_format() {
    let Some(path) = fixture("xll_71_24_96_768.dtshd") else {
        return;
    };
    let expected = decode(&path);
    // What the container says is the core's format.
    let announced = StreamSpec::new(48_000, ChannelLayout::Surround5_1, SampleFormat::S24);
    let packets = split(&fs::read(&path).unwrap())
        .into_iter()
        .zip(0..)
        .map(|(data, n)| EncodedPacket {
            data: data.into(),
            pts: MediaPos::new(n * 512, 48_000.try_into().unwrap()),
            duration: 512,
            trim_start: 0,
            trim_end: 0,
            keyframe: true,
            epoch: Epoch::INITIAL,
            track: TrackTag::default(),
        })
        .collect::<Vec<_>>();
    let format = FormatInfo::new(Format::Packets(PacketFormat {
        codec: Codec::Dts,
        spec: announced,
        frames_per_packet: None,
    }));
    let mut chain = Chain::new(MemoryPacketSource::new(format, packets).unwrap());
    chain.push(DecodeNode::new(
        AudioDecoderRegistry::new().with(DtsDecoderFactory),
    ));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();

    let actual = StreamSpec::new(96_000, ChannelLayout::Surround7_1, SampleFormat::S24);
    let mut formats = vec![];
    let mut position = 0;
    for item in captured.take() {
        match item {
            Item::Data(Data::Pcm(block)) => {
                assert_eq!(*block.spec(), actual);
                assert_eq!(block.pts().frames(), position as u64);
                for (samples, expected) in block.planes().zip(&expected.planes) {
                    for (&sample, &expected) in samples.iter().zip(&expected[position..]) {
                        #[allow(clippy::cast_precision_loss)] // 24 bits fit
                        let expected = expected as f32 / 8_388_608.0;
                        assert!(sample.to_bits() == expected.to_bits());
                    }
                }
                position += block.frames();
            }
            Item::Event(StreamEvent::Format(format)) => formats.push(format.format),
            _ => {}
        }
    }
    assert_eq!(position, expected.planes[0].len());
    assert_eq!(formats, [Format::Pcm(announced), Format::Pcm(actual)]);
}

/// Damage must cost no more than the damaged frames, and never a panic.
#[test]
fn damaged_streams_are_survived() {
    let mut state = 1_u32;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as usize
    };
    for name in [
        "core_51_24_48_768_0.dtshd",
        "x96_xxch_71_24_96_3840.dtshd",
        "xbr_xch_61_24_48_3840.dtshd",
        "xll_51_16_192_768_1.dtshd",
        "xll_71_24_48_768_1.dtshd",
        "xll_xch_61_24_48_768.dtshd",
    ] {
        let Some(path) = fixture(name) else { return };
        let frames = split(&fs::read(&path).unwrap());
        for _ in 0..40 {
            let mut decoder = Decoder::new();
            for frame in &frames {
                let mut damaged = frame.clone();
                for _ in 0..random() % 4 {
                    let position = random() % damaged.len();
                    damaged[position] ^= 1 << (random() % 8);
                }
                if random() % 8 == 0 {
                    damaged.truncate(random() % damaged.len());
                }
                let _ = decoder.decode(&damaged);
            }
            // The next intact frame plays again.
            assert!(decoder.decode(&frames[3]).unwrap().is_some());
        }
    }
}
