#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "mp3")]
//! Range-addressable encodes (spec/audio-pipeline D8, Tier 2): the exact length is known up
//! front, and a range encode restarted at any byte produces exactly that slice of the full
//! encode.

use std::io::Cursor;

use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_encoder::pipeline::range::RangeProfile;
use moosicbox_audio_pipeline::{
    Chain, Data, Item, SeekTarget,
    models::{ChannelLayout, Codec, Epoch, OutputFormat, PortKind, SampleFormat, StreamSpec},
    nodes::{CaptureSink, MemorySource},
};
use symphonia::core::formats::probe::Hint;

/// Audio that exercises encoder adaptation: loud noise, digital silence, near-silence, and
/// a mix, switching every 0.4 s, on two different channels.
fn hostile(rate: u32, frames: usize) -> Vec<Vec<f32>> {
    let mut seed = 0x1234_5678u32;
    let mut planes = vec![Vec::with_capacity(frames), Vec::with_capacity(frames)];
    for i in 0..frames {
        let t = i as f64 / f64::from(rate);
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let noise = f64::from(seed) / f64::from(u32::MAX) * 2.0 - 1.0;
        let tone = (2.0 * std::f64::consts::PI * 440.0 * t).sin();
        let (left, right) = match (t * 2.5) as u32 % 4 {
            0 => (0.9 * noise, 0.9 * tone),
            1 => (0.0, 0.0),
            2 => (0.01 * tone, 0.02 * noise),
            _ => (0.7 * tone + 0.2 * noise, -0.7 * tone),
        };
        planes[0].push(left as f32);
        planes[1].push(right as f32);
    }
    planes
}

struct Encoded {
    bytes: Vec<u8>,
    first_offset: Option<u64>,
}

/// Runs a range encode from `byte` of `profile` over `planes` (audio at `spec`).
fn range_encode(
    profile: &RangeProfile,
    spec: StreamSpec,
    planes: &[Vec<f32>],
    byte: u64,
) -> Result<Encoded, moosicbox_audio_pipeline::PipelineError> {
    let start = profile.start(byte).unwrap();
    let source = MemorySource::new(spec, planes.to_vec())
        .unwrap()
        .with_block_frames(1_000);
    let mut chain = Chain::new(source);
    chain.push_boxed(profile.encoder(&start)?);
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    let mut segment = chain.into_segment(sink)?;
    if start.position.frames() > 0 {
        segment.seek(SeekTarget::Time(start.position.as_duration()), Epoch(1))?;
    }
    segment.run_to_end()?;
    let mut bytes = vec![];
    let mut first_offset = None;
    for item in captured.take() {
        if let Item::Data(Data::Bytes(chunk)) = item {
            assert_eq!(
                chunk.offset,
                byte + bytes.len() as u64,
                "chunk offsets are positions in the full encoding"
            );
            first_offset.get_or_insert(chunk.offset);
            bytes.extend_from_slice(&chunk.data);
        }
    }
    Ok(Encoded {
        bytes,
        first_offset,
    })
}

/// Byte offsets to restart at: header bytes, frame boundaries, frame middles, the last byte.
fn offsets(len: u64, frame: u64) -> Vec<u64> {
    let mut offsets = vec![0, 1, 43, 44, 45];
    let mut offset = frame / 2;
    while offset < len {
        offsets.extend([offset, offset - offset % frame, offset - offset % frame + 1]);
        offset += frame * 7 + 13;
    }
    offsets.push(len - 1);
    offsets.retain(|offset| *offset < len);
    offsets.sort_unstable();
    offsets.dedup();
    offsets
}

fn assert_ranges_match_full(format: &OutputFormat, spec: StreamSpec, frame_len: u64) {
    let frames = spec.sample_rate as usize * 3;
    let planes = hostile(spec.sample_rate, frames);
    let profile = RangeProfile::new(format, &spec, frames as u64).unwrap();
    let full = range_encode(&profile, spec, &planes, 0).unwrap();
    assert_eq!(
        full.bytes.len() as u64,
        profile.len(),
        "the promised length"
    );
    assert_eq!(full.first_offset, Some(0));
    for byte in offsets(profile.len(), frame_len) {
        let range = range_encode(&profile, spec, &planes, byte).unwrap();
        let expected = &full.bytes[usize::try_from(byte).unwrap()..];
        assert!(
            range.bytes == expected,
            "{format:?}: the range from byte {byte} differs from the full encode ({} vs {} bytes)",
            range.bytes.len(),
            expected.len()
        );
    }
}

#[test]
fn wav_ranges_are_slices_of_the_full_encode() {
    for (sample_format, channels) in [
        (SampleFormat::S16, ChannelLayout::Stereo),
        (SampleFormat::S24, ChannelLayout::Stereo),
    ] {
        let spec = StreamSpec::new(44_100, channels, SampleFormat::F32);
        let format = OutputFormat::new(Codec::Pcm(sample_format));
        let block_align = u64::from(channels.count())
            * if sample_format == SampleFormat::S16 {
                2
            } else {
                3
            };
        assert_ranges_match_full(&format, spec, block_align * 1_000);
    }
}

#[test]
fn range_encode_matches_a_full_encode() {
    // MP3 at 48 kHz: no resampling, so a restart (with pre-roll) is byte-identical.
    let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::S16);
    assert_ranges_match_full(&OutputFormat::new(Codec::Mp3), spec, 960);

    let mut format = OutputFormat::new(Codec::Mp3);
    format.params.rate_control = Some(
        moosicbox_audio_pipeline::models::RateControl::ConstantBitrate {
            bits_per_second: 128_000,
        },
    );
    assert_ranges_match_full(&format, spec, 384);
}

#[test]
fn resampled_mp3_ranges_keep_the_exact_layout() {
    // A 44.1 kHz source is resampled to the profile's 48 kHz: the length is still exact and
    // every frame is where the full encode has it.
    let spec = StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::S16);
    let frames = 44_100 * 3;
    let planes = hostile(44_100, frames);
    let profile = RangeProfile::new(&OutputFormat::new(Codec::Mp3), &spec, frames as u64).unwrap();
    let full = range_encode(&profile, spec, &planes, 0).unwrap();
    assert_eq!(full.bytes.len() as u64, profile.len());
    for byte in offsets(profile.len(), 960) {
        let range = range_encode(&profile, spec, &planes, byte).unwrap();
        assert_eq!(
            range.bytes.len() as u64,
            profile.len() - byte,
            "from byte {byte}"
        );
        // Every frame header lands where the full encode has one.
        let first_frame = byte.div_ceil(960) * 960;
        for frame_start in (first_frame..profile.len()).step_by(960) {
            let at = usize::try_from(frame_start - byte).unwrap();
            let full_at = usize::try_from(frame_start).unwrap();
            assert_eq!(range.bytes[at..at + 4], full.bytes[full_at..full_at + 4]);
        }
    }

    // And the whole encoding decodes to the promised length (at 48 kHz).
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let mut chain = Chain::new(SymphoniaDemuxer::new(
        Box::new(Cursor::new(full.bytes)),
        hint,
    ));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let decoded = captured.take_interleaved().len() / 2;
    assert!(
        decoded as u64 >= profile.total_frames(),
        "{decoded} frames decoded"
    );
}

#[test]
fn a_source_of_the_wrong_length_is_an_error_not_a_wrong_length() {
    let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::S16);
    let planes = hostile(48_000, 48_000);
    for format in [
        OutputFormat::new(Codec::Mp3),
        OutputFormat::new(Codec::Pcm(SampleFormat::S16)),
    ] {
        for claimed in [24_000, 96_000] {
            let profile = RangeProfile::new(&format, &spec, claimed).unwrap();
            let error = range_encode(&profile, spec, &planes, 0).err().unwrap();
            assert_eq!(
                error.kind,
                moosicbox_audio_pipeline::ErrorKind::Encode,
                "{format:?} claiming {claimed}: {error}"
            );
        }
    }
}

#[test]
fn a_source_a_few_frames_off_still_gets_exactly_the_promised_length() {
    // A resampled restart can land a frame or two away from the exact count: the encoder
    // trims or pads with silence so the Content-Length sent up front stays true.
    let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::S16);
    let planes = hostile(48_000, 48_000);
    for format in [
        OutputFormat::new(Codec::Mp3),
        OutputFormat::new(Codec::Pcm(SampleFormat::S16)),
    ] {
        for claimed in [48_000 - 3_000, 48_000 - 1, 48_000 + 1, 48_000 + 3_000] {
            let profile = RangeProfile::new(&format, &spec, claimed).unwrap();
            for byte in [0, profile.len() / 2] {
                let encoded = range_encode(&profile, spec, &planes, byte).unwrap();
                assert_eq!(
                    encoded.bytes.len() as u64,
                    profile.len() - byte,
                    "{format:?} claiming {claimed} from byte {byte}"
                );
            }
        }
    }
}
