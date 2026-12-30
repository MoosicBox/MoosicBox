#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Disc LPCM written by an independent encoder, decoded in a pipeline and compared bit by bit.
//!
//! The packets come from two scripts, and tests are skipped where theirs was not run:
//! `packages/video_pipeline/test_fixtures/generate.sh` and this crate's
//! `test_fixtures/generate.sh`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use moosicbox_audio_codec_lpcm::{BlurayLpcmHeader, DvdLpcmHeader, LpcmDecoderFactory};
use moosicbox_audio_pipeline::{
    Chain, Data, EncodedPacket, ErrorKind, FormatInfo, Item,
    models::{
        ChannelLayout, Codec, Epoch, Format, MediaPos, PacketFormat, PortKind, StreamSpec, TrackTag,
    },
    nodes::{AudioDecoderRegistry, CaptureSink, DecodeNode, MemoryPacketSource},
};

/// The packets of `path`, whose sizes are `sizes`.
fn packets(path: &Path, sizes: impl Iterator<Item = usize>) -> Vec<Vec<u8>> {
    let data = fs::read(path).unwrap();
    let mut rest = &data[..];
    let packets = sizes
        .map(|size| {
            let (packet, after) = rest.split_at(size);
            rest = after;
            packet.to_vec()
        })
        .collect();
    assert!(rest.is_empty(), "{}", path.display());
    packets
}

/// Decodes `packets` as a pipeline would, and returns the interleaved audio.
fn decode(codec: Codec, packets: &[Vec<u8>]) -> (StreamSpec, Vec<f32>) {
    let (header, spec) = if codec == Codec::DvdLpcm {
        let header = DvdLpcmHeader::parse(&packets[0]).unwrap();
        (DvdLpcmHeader::LEN, header.spec())
    } else {
        let header = BlurayLpcmHeader::parse(&packets[0]).unwrap();
        (BlurayLpcmHeader::LEN, header.spec())
    };
    let bytes = usize::from(spec.source_format.bits() / 8);
    // Blu-ray pads an odd number of channels.
    let channels = usize::from(spec.channels.count());
    let coded = if codec == Codec::BlurayLpcm {
        channels.next_multiple_of(2)
    } else {
        channels
    };
    let mut pts = 0;
    let packets: Vec<_> = packets
        .iter()
        .map(|packet| {
            let frames = (packet.len() - header) / bytes / coded;
            let rate = spec.sample_rate.try_into().unwrap();
            let encoded = EncodedPacket {
                data: packet.clone().into(),
                pts: MediaPos::new(pts, rate),
                duration: u32::try_from(frames).unwrap(),
                trim_start: 0,
                trim_end: 0,
                keyframe: true,
                epoch: Epoch::INITIAL,
                track: TrackTag::default(),
            };
            pts += frames as u64;
            encoded
        })
        .collect();
    let format = FormatInfo::new(Format::Packets(PacketFormat {
        codec,
        spec,
        frames_per_packet: None,
    }));
    let mut chain = Chain::new(MemoryPacketSource::new(format, packets).unwrap());
    chain.push(DecodeNode::new(
        AudioDecoderRegistry::new().with(LpcmDecoderFactory),
    ));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let mut decoded = vec![];
    for item in captured.take() {
        if let Item::Data(Data::Pcm(block)) = item {
            assert_eq!(*block.spec(), spec);
            assert_eq!(block.pts().frames(), (decoded.len() / channels) as u64);
            let planes: Vec<_> = block.planes().collect();
            for frame in 0..block.frames() {
                decoded.extend(planes.iter().map(|plane| plane[frame]));
            }
        }
    }
    assert_eq!(decoded.len() as u64, pts * channels as u64);
    (spec, decoded)
}

/// Checks that `decoded` starts with all of `expected`; encoders pad the last packet.
fn assert_same(name: &str, expected: &[f32], decoded: &[f32]) {
    assert!(
        !expected.is_empty() && decoded.len() >= expected.len(),
        "{name}"
    );
    let wrong = expected.iter().zip(decoded).position(|(a, b)| a != b);
    assert_eq!(wrong, None, "{name}: the first wrong sample");
    assert!(
        decoded[expected.len()..].iter().all(|x| *x == 0.0),
        "{name}"
    );
}

#[test]
fn every_layout_matches_an_independent_encoder() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/generated");
    let Ok(entries) = fs::read_dir(&directory) else {
        eprintln!("skipped: run test_fixtures/generate.sh");
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "lpcm"))
        .collect();
    files.sort();
    assert!(files.len() >= 50, "{} files", files.len());
    for path in files {
        let name = path.file_stem().unwrap().to_str().unwrap();
        let sizes = fs::read_to_string(path.with_extension("sizes")).unwrap();
        let packets = packets(&path, sizes.lines().map(|line| line.parse().unwrap()));
        let codec = if name.starts_with("dvd") {
            Codec::DvdLpcm
        } else {
            Codec::BlurayLpcm
        };
        let (spec, decoded) = decode(codec, &packets);
        assert!(name.contains(&spec.sample_rate.to_string()), "{name}");
        let expected: Vec<f32> = fs::read(path.with_extension("f32le"))
            .unwrap()
            .as_chunks()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect();
        assert_same(name, &expected, &decoded);
    }
}

#[test]
fn the_video_pipelines_fixtures_match() {
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../video_pipeline/test_fixtures/generated");
    if !directory.exists() {
        eprintln!("skipped: run packages/video_pipeline/test_fixtures/generate.sh");
        return;
    }
    for (name, codec, layout) in [
        ("lpcm_dvd_s16_2_0", Codec::DvdLpcm, ChannelLayout::Stereo),
        ("lpcm_dvd_s24_2_0", Codec::DvdLpcm, ChannelLayout::Stereo),
        (
            "lpcm_bluray_s16_2_0",
            Codec::BlurayLpcm,
            ChannelLayout::Stereo,
        ),
        (
            "lpcm_bluray_s24_5_1",
            Codec::BlurayLpcm,
            ChannelLayout::Surround5_1,
        ),
    ] {
        let list = fs::read_to_string(directory.join(name).with_extension("packets")).unwrap();
        // track pts duration keyframe bytes md5
        let sizes = list
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| line.split(' ').nth(4).unwrap().parse().unwrap());
        let packets = packets(&directory.join(name).with_extension("lpcm"), sizes);
        let (spec, decoded) = decode(codec, &packets);
        assert_eq!(spec.channels, layout);
        let bytes = usize::from(spec.source_format.bits() / 8);
        let reference = directory.join(format!("{name}.s{}le", bytes * 8));
        #[allow(clippy::cast_precision_loss)] // 24 bits fit
        let expected: Vec<f32> = fs::read(reference)
            .unwrap()
            .chunks_exact(bytes)
            .map(|sample| {
                let mut word = [0; 4];
                word[4 - bytes..].copy_from_slice(sample);
                (i32::from_le_bytes(word) >> 8) as f32 / 8_388_608.0
            })
            .collect();
        assert_same(name, &expected, &decoded);
    }
}

#[test]
fn only_disc_lpcm_is_supported() {
    let registry = AudioDecoderRegistry::new().with(LpcmDecoderFactory);
    for (codec, supported) in [
        (Codec::DvdLpcm, true),
        (Codec::BlurayLpcm, true),
        (Codec::Ac3, false),
        (Codec::Opus, false),
    ] {
        let format = PacketFormat {
            codec,
            spec: DvdLpcmHeader::parse(&[0, 1, 0]).unwrap().spec(),
            frames_per_packet: None,
        };
        assert_eq!(registry.supports(&format), supported);
        assert_eq!(registry.open(&format, None).is_ok(), supported);
        if !supported {
            let error = registry.open(&format, None).err().unwrap();
            assert_eq!(error.kind, ErrorKind::Unsupported);
        }
    }
}
