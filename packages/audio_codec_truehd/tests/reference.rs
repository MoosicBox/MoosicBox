#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Public and encoded streams, compared with what an independent decoder makes of them.
//!
//! The streams come from `test_fixtures/generate.sh`; without them the tests are skipped.

use std::{
    fs,
    path::{Path, PathBuf},
};

use moosicbox_audio_codec_truehd::{Decoder, Splitter, TrueHdDecoderFactory};
use moosicbox_audio_pipeline::{
    Chain, Data, EncodedPacket, FormatInfo, Item, StreamEvent,
    models::{
        ChannelLayout, ChannelMask, Codec, Epoch, Format, MediaPos, PacketFormat, PortKind,
        SampleFormat, StreamSpec, TrackTag,
    },
    nodes::{AudioDecoderRegistry, CaptureSink, DecodeNode, MemoryPacketSource},
};
use pretty_assertions::assert_eq;

const fn layout(mask: ChannelMask) -> ChannelLayout {
    ChannelLayout::from_mask(mask)
}

/// The directory of the generated fixtures, if it is there.
fn fixtures() -> Option<PathBuf> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/generated");
    if directory.exists() {
        return Some(directory);
    }
    eprintln!("skipped: run test_fixtures/generate.sh");
    None
}

fn split(path: &Path) -> Vec<Vec<u8>> {
    let mut splitter = Splitter::new();
    splitter.push(&fs::read(path).unwrap());
    let mut units = vec![];
    while let Some(unit) = splitter.next_unit() {
        units.push(unit.to_vec());
    }
    units
}

/// The other decoder's samples, interleaved.
fn reference(path: &Path) -> Vec<i32> {
    let mut path = path.as_os_str().to_owned();
    path.push(".s32le");
    let (samples, rest) = fs::read(path)
        .unwrap()
        .as_chunks()
        .0
        .iter()
        .map(|sample| i32::from_le_bytes(*sample))
        .partition::<Vec<_>, _>(|sample| sample & 0xff == 0);
    assert_eq!(rest, [], "more than 24 bits");
    samples.into_iter().map(|sample| sample >> 8).collect()
}

fn assert_exact(directory: &Path, name: &str, rate: u32, layout: ChannelLayout) {
    let path = directory.join(name);
    let expected = reference(&path);
    let mut decoder = Decoder::new();
    let mut actual = Vec::with_capacity(expected.len());
    for unit in split(&path) {
        let frame = decoder.decode(&unit).unwrap().unwrap();
        assert_eq!((frame.sample_rate, frame.layout), (rate, layout), "{name}");
        for sample in 0..frame.samples {
            actual.extend(frame.planes().iter().map(|plane| plane[sample]));
        }
    }
    assert_eq!(actual.len(), expected.len(), "{name}");
    let wrong = actual.iter().zip(&expected).position(|(a, b)| a != b);
    assert_eq!(wrong, None, "{name}: first wrong sample");
    assert_eq!(decoder.checks().failed, 0, "{name}");
}

#[test]
fn public_streams_are_bit_exact() {
    let Some(directory) = fixtures() else { return };
    for (name, rate, layout) in [
        ("atmos.thd", 48_000, ChannelLayout::Surround7_1),
        ("surround.thd", 48_000, ChannelLayout::Surround5_1),
        ("mono.thd", 48_000, ChannelLayout::Mono),
        ("luckynight.mlp", 44_100, ChannelLayout::Stereo),
    ] {
        assert_exact(&directory, name, rate, layout);
    }
}

#[test]
fn every_layout_is_bit_exact() {
    const LFE: ChannelMask = ChannelMask::LFE;

    let Some(directory) = fixtures() else { return };
    for (name, layout) in [
        ("mono", ChannelLayout::Mono),
        ("stereo", ChannelLayout::Stereo),
        ("2.1", layout(ChannelMask::STEREO.with(LFE))),
        ("3.0", layout(ChannelMask::SURROUND_3_0)),
        ("3.1", layout(ChannelMask::SURROUND_3_0.with(LFE))),
        ("4.0", layout(ChannelMask::SURROUND_4_0)),
        ("4.1", layout(ChannelMask::SURROUND_4_0.with(LFE))),
    ] {
        for codec in ["mlp", "thd"] {
            assert_exact(
                &directory,
                &format!("encoded_{name}.{codec}"),
                48_000,
                layout,
            );
        }
    }
    for (name, layout) in [
        ("3.0_back_.mlp", layout(ChannelMask::SURROUND_2_1)),
        ("quad.mlp", layout(ChannelMask::QUAD)),
        ("5.0.mlp", layout(ChannelMask::SURROUND_5_0)),
        ("5.0_side_.thd", layout(ChannelMask::SURROUND_5_0)),
        ("5.1.mlp", ChannelLayout::Surround5_1),
        ("5.1_side_.thd", ChannelLayout::Surround5_1),
    ] {
        assert_exact(&directory, &format!("encoded_{name}"), 48_000, layout);
    }
}

#[test]
fn every_rate_is_bit_exact() {
    let Some(directory) = fixtures() else { return };
    for rate in [44_100, 88_200, 96_000, 176_400, 192_000] {
        for (codec, layout) in [
            ("mlp", ChannelLayout::Stereo),
            ("thd", ChannelLayout::Surround5_1),
        ] {
            assert_exact(&directory, &format!("encoded_{rate}.{codec}"), rate, layout);
        }
    }
}

#[test]
fn a_pipeline_follows_the_streams_format() {
    let Some(directory) = fixtures() else { return };
    let path = directory.join("atmos.thd");
    let expected = reference(&path);
    // A container can announce the presentation for fewer channels.
    let announced = StreamSpec::new(48_000, ChannelLayout::Surround5_1, SampleFormat::S24);
    let packets = split(&path)
        .into_iter()
        .zip(0..)
        .map(|(data, n)| EncodedPacket {
            data: data.into(),
            pts: MediaPos::new(n * 40, 48_000.try_into().unwrap()),
            duration: 40,
            trim_start: 0,
            trim_end: 0,
            keyframe: n == 0,
            epoch: Epoch::INITIAL,
            track: TrackTag::default(),
        })
        .collect::<Vec<_>>();
    let format = FormatInfo::new(Format::Packets(PacketFormat {
        codec: Codec::TrueHd,
        spec: announced,
        frames_per_packet: None,
    }));
    let mut chain = Chain::new(MemoryPacketSource::new(format, packets).unwrap());
    chain.push(DecodeNode::new(
        AudioDecoderRegistry::new().with(TrueHdDecoderFactory),
    ));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();

    let actual = StreamSpec::new(48_000, ChannelLayout::Surround7_1, SampleFormat::S24);
    let mut formats = vec![];
    let mut position = 0;
    for item in captured.take() {
        match item {
            Item::Data(Data::Pcm(block)) => {
                assert_eq!(*block.spec(), actual);
                assert_eq!(block.pts().frames(), position as u64);
                for (channel, samples) in block.planes().enumerate() {
                    for (n, sample) in samples.iter().enumerate() {
                        #[allow(clippy::cast_precision_loss)] // 24 bits fit
                        let expected = expected[(position + n) * 8 + channel] as f32 / 8_388_608.0;
                        assert!(sample.to_bits() == expected.to_bits());
                    }
                }
                position += block.frames();
            }
            Item::Event(StreamEvent::Format(format)) => formats.push(format.format),
            _ => {}
        }
    }
    assert_eq!(position * 8, expected.len());
    assert_eq!(formats, [Format::Pcm(announced), Format::Pcm(actual)]);
}
