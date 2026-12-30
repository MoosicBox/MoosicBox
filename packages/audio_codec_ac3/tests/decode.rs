#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Three small streams with a tone in every channel, decoded in a pipeline: levels, places,
//! timing, down-mixes, and damage.
//!
//! `data/` was made by ffmpeg's encoder from tones: 440 Hz at 0.5 and 3 kHz at 0.25
//! (`tones_2_0`, 44.1 kHz), and those of [`SURROUND`] (`tones_5_1`, 48 kHz, with levels of
//! -6 dB for the centre and -3 dB for the surrounds; and the same as E-AC-3).

use moosicbox_audio_codec_ac3::{
    Ac3Decoder, Ac3DecoderFactory, Ac3Header, Ac3Options, Downmix, FRAMES,
};
use moosicbox_audio_pipeline::{
    Chain, Data, EncodedPacket, ErrorKind, FormatInfo, Item, SeekTarget,
    models::{ChannelLayout, Codec, Epoch, Format, MediaPos, PacketFormat, PortKind, TrackTag},
    nodes::{
        AudioDecoderFactory, AudioDecoderRegistry, AudioPacketDecoder, CaptureSink, DecodeNode,
        DecodedAudio, MemoryPacketSource,
    },
};
use pretty_assertions::assert_eq;

const STEREO: &[u8] = include_bytes!("data/tones_2_0.ac3");
const SURROUND: &[u8] = include_bytes!("data/tones_5_1.ac3");
const ENHANCED: &[u8] = include_bytes!("data/tones_5_1.eac3");

/// The frequency and level in every channel of the 5.1 stream, in the order of the layout.
const TONES: [(f64, f64); 6] = [
    (440.0, 0.4),
    (660.0, 0.3),
    (1_000.0, 0.2),
    (60.0, 0.5),
    (2_500.0, 0.25),
    (1_500.0, 0.35),
];

/// An encoder's first block overlaps with silence before the audio.
const DELAY: usize = 256;

/// Cuts a stream into syncframes.
fn packets(mut stream: &[u8]) -> Vec<Vec<u8>> {
    let mut packets = vec![];
    while !stream.is_empty() {
        let size = Ac3Header::parse(stream).unwrap().frame_size;
        let (packet, rest) = stream.split_at(size);
        packets.push(packet.to_vec());
        stream = rest;
    }
    packets
}

/// A chain that decodes `packets`.
fn chain(packets: &[Vec<u8>], options: Ac3Options) -> (Chain, usize) {
    let header = Ac3Header::parse(&packets[0]).unwrap();
    let rate = header.sample_rate.try_into().unwrap();
    let packets: Vec<_> = (0..)
        .zip(packets)
        .map(|(index, packet)| EncodedPacket {
            data: packet.clone().into(),
            pts: MediaPos::new(index * u64::from(FRAMES), rate),
            duration: FRAMES,
            trim_start: 0,
            trim_end: 0,
            keyframe: true,
            epoch: Epoch::INITIAL,
            track: TrackTag::default(),
        })
        .collect();
    let count = packets.len();
    // The version, which is in the same place in both.
    let enhanced = packets[0].data[5] >> 3 > 10;
    let format = FormatInfo::new(Format::Packets(PacketFormat {
        codec: if enhanced { Codec::Eac3 } else { Codec::Ac3 },
        spec: header.spec(),
        frames_per_packet: Some(FRAMES),
    }));
    let mut chain = Chain::new(MemoryPacketSource::new(format, packets).unwrap());
    let registry = AudioDecoderRegistry::new().with(Ac3DecoderFactory::new(options));
    chain.push(DecodeNode::new(registry));
    (chain, count)
}

/// The audio among `items`, checked to be without gaps: its start, layout, and planes.
fn audio(items: Vec<Item>) -> (u64, ChannelLayout, Vec<Vec<f32>>) {
    let mut found: Option<(u64, ChannelLayout, Vec<Vec<f32>>)> = None;
    for item in items {
        let Item::Data(Data::Pcm(block)) = item else {
            continue;
        };
        let (start, layout, planes) = found.get_or_insert_with(|| {
            let planes = vec![vec![]; block.channels()];
            (block.pts().frames(), block.spec().channels, planes)
        });
        assert_eq!(block.spec().channels, *layout);
        assert_eq!(block.pts().frames(), *start + planes[0].len() as u64);
        for (plane, samples) in planes.iter_mut().zip(block.planes()) {
            plane.extend_from_slice(samples);
        }
    }
    found.unwrap()
}

fn decode(stream: &[u8], options: Ac3Options) -> (ChannelLayout, Vec<Vec<f32>>) {
    let packets = packets(stream);
    let (chain, count) = chain(&packets, options);
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let (start, layout, planes) = audio(captured.take());
    assert_eq!(start, 0);
    assert_eq!(planes[0].len(), count * FRAMES as usize);
    (layout, planes)
}

const fn mixed(downmix: Downmix) -> Ac3Options {
    Ac3Options {
        dynamic_range_control: 0.0,
        downmix: Some(downmix),
    }
}

/// How much of a sine of `frequency` that starts with the audio is in `plane`: negative when
/// it is upside down, and less than its level when it is early or late.
#[allow(clippy::cast_precision_loss)]
fn level(plane: &[f32], frequency: f64, rate: f64) -> f64 {
    // A tenth of a second holds whole periods of every tone.
    let start = DELAY + 1_000;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let length = (rate / 10.0) as usize;
    let sum: f64 = plane[start..start + length]
        .iter()
        .enumerate()
        .map(|(n, sample)| {
            let time = (n + start - DELAY) as f64 / rate;
            f64::from(*sample) * (std::f64::consts::TAU * frequency * time).sin()
        })
        .sum();
    2.0 * sum / length as f64
}

/// The encoder's quantization is all that changes a tone's level, by up to 1e-4.
#[track_caller]
fn assert_level(plane: &[f32], frequency: f64, rate: f64, expected: f64) {
    let level = level(plane, frequency, rate);
    assert!(
        (level - expected).abs() < 2e-4,
        "{level} at {frequency} Hz, not {expected}"
    );
}

#[test]
fn every_channel_is_in_its_place_at_its_level_and_time() {
    let (layout, planes) = decode(STEREO, Ac3Options::default());
    assert_eq!(layout, ChannelLayout::Stereo);
    assert_level(&planes[0], 440.0, 44_100.0, 0.5);
    assert_level(&planes[0], 3_000.0, 44_100.0, 0.0);
    assert_level(&planes[1], 440.0, 44_100.0, 0.0);
    assert_level(&planes[1], 3_000.0, 44_100.0, 0.25);

    for stream in [SURROUND, ENHANCED] {
        let (layout, planes) = decode(stream, Ac3Options::default());
        assert_eq!(layout, ChannelLayout::Surround5_1);
        for (channel, plane) in planes.iter().enumerate() {
            for (tone, (frequency, level)) in TONES.into_iter().enumerate() {
                let expected = if tone == channel { level } else { 0.0 };
                assert_level(plane, frequency, 48_000.0, expected);
            }
        }
    }
}

#[test]
fn down_mixes_have_the_streams_levels() {
    const CENTER: f64 = 0.5;
    const SURROUNDS: f64 = 0.707;
    let check = |planes: &[Vec<f32>], rows: &[[f64; 6]]| {
        assert_eq!(planes.len(), rows.len());
        let sum = |row: &[f64; 6]| row.iter().map(|level| level.abs()).sum::<f64>();
        let loudest = rows.iter().map(sum).fold(1.0, f64::max);
        for (plane, row) in planes.iter().zip(rows) {
            for ((frequency, level), mixed) in TONES.into_iter().zip(row) {
                assert_level(plane, frequency, 48_000.0, level * mixed / loudest);
            }
        }
    };

    for stream in [SURROUND, ENHANCED] {
        let (layout, planes) = decode(stream, mixed(Downmix::Stereo));
        assert_eq!(layout, ChannelLayout::Stereo);
        check(
            &planes,
            &[
                [1.0, 0.0, CENTER, 0.0, SURROUNDS, 0.0],
                [0.0, 1.0, CENTER, 0.0, 0.0, SURROUNDS],
            ],
        );
    }
    let (layout, planes) = decode(SURROUND, mixed(Downmix::MatrixStereo));
    assert_eq!(layout, ChannelLayout::Stereo);
    check(
        &planes,
        &[
            [1.0, 0.0, 0.707, 0.0, -0.707, -0.707],
            [0.0, 1.0, 0.707, 0.0, 0.707, 0.707],
        ],
    );
    let (layout, planes) = decode(SURROUND, mixed(Downmix::Mono));
    assert_eq!(layout, ChannelLayout::Mono);
    check(
        &planes,
        &[[1.0, 1.0, 2.0 * CENTER, 0.0, SURROUNDS, SURROUNDS]],
    );
}

#[test]
fn a_damaged_packet_is_silence_of_its_length() {
    let (_, whole) = decode(STEREO, Ac3Options::default());
    let mut damaged = packets(STEREO);
    damaged[2][100] ^= 1;
    damaged[4].truncate(300);
    let (chain, count) = chain(&damaged, Ac3Options::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let (_, _, planes) = audio(captured.take());
    let frames = FRAMES as usize;
    assert_eq!(planes[0].len(), count * frames);
    for (packet, (heard, whole)) in planes[0]
        .chunks(frames)
        .zip(whole[0].chunks(frames))
        .enumerate()
    {
        match packet {
            2 | 4 => assert!(heard.iter().all(|sample| *sample == 0.0)),
            // The first block after damage fades in.
            3 | 5 => assert_close(&heard[DELAY..], &whole[DELAY..]),
            _ => assert_close(heard, whole),
        }
    }
}

/// Noise in place of missing mantissas depends on what was decoded before. In these streams it
/// makes up to 0.001.
#[track_caller]
fn assert_close(a: &[f32], b: &[f32]) {
    let error = a.iter().zip(b).map(|(a, b)| (a - b).abs());
    assert!(error.fold(0.0, f32::max) < 0.002);
}

#[test]
fn a_seek_lands_on_its_frame() {
    let (chain, _) = chain(&packets(SURROUND), Ac3Options::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    segment.step().unwrap();
    assert_eq!(captured.take().len(), 2);
    let target = MediaPos::new(2_000, 48_000.try_into().unwrap());
    segment
        .seek(SeekTarget::Position(target), Epoch(1))
        .unwrap();
    segment.run_to_end().unwrap();
    let (start, _, planes) = audio(captured.take());
    assert_eq!(start, 2_000);
    let (_, whole) = decode(SURROUND, Ac3Options::default());
    assert_eq!(planes[0].len(), whole[0].len() - 2_000);
    for (plane, whole) in planes.iter().zip(&whole) {
        assert_close(plane, &whole[2_000..]);
    }
}

#[test]
fn a_packet_may_hold_several_syncframes_and_padding() {
    let decode = |decoder: &mut Ac3Decoder, packet: &[u8]| {
        let mut output = DecodedAudio::new();
        decoder.decode(packet, &mut output).map(|()| output)
    };
    let mut decoder = Ac3Decoder::new(Ac3Options::default());
    let mut one_by_one = vec![vec![]; 2];
    for packet in packets(STEREO) {
        let audio = decode(&mut decoder, &packet).unwrap();
        assert_eq!(audio.frames(), FRAMES as usize);
        for (plane, samples) in one_by_one.iter_mut().zip(audio.planes()) {
            plane.extend_from_slice(samples);
        }
    }
    decoder.reset();
    let padded = [STEREO, &[0; 40]].concat();
    assert_eq!(decode(&mut decoder, &padded).unwrap().planes(), one_by_one);

    // A second syncframe that is not whole.
    let error = decode(&mut decoder, &STEREO[..1_000]).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Decode);
    // Both kinds of layout in one packet can't be.
    let mixed = [STEREO, SURROUND].concat();
    assert!(decode(&mut decoder, &mixed).is_err());
    // In packets of their own they can.
    let audio = decode(&mut decoder, SURROUND).unwrap();
    assert_eq!(audio.spec().unwrap().channels, ChannelLayout::Surround5_1);
}

#[test]
fn other_versions_are_refused_at_the_start_only() {
    let mut later = packets(STEREO)[0].clone();
    later[5] = 17 << 3;
    let mut output = DecodedAudio::new();
    let mut decoder = Ac3Decoder::new(Ac3Options::default());
    let error = decoder.decode(&later, &mut output).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    decoder.decode(STEREO, &mut output).unwrap();
    output.clear();
    let error = decoder.decode(&later, &mut output).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Decode);

    let factory = Ac3DecoderFactory::default();
    let format = |codec| PacketFormat {
        codec,
        spec: Ac3Header::parse(STEREO).unwrap().spec(),
        frames_per_packet: Some(FRAMES),
    };
    assert!(factory.supports(&format(Codec::Ac3)));
    assert!(factory.supports(&format(Codec::Eac3)));
    assert!(!factory.supports(&format(Codec::DvdLpcm)));
    let error = factory.open(&format(Codec::Aac), None).err().unwrap();
    assert_eq!(error.kind, ErrorKind::Unsupported);
}
