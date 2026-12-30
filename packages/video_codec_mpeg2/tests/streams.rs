//! Whole streams built by hand: order, timing, field flags, cuts, and damage.

mod common;

use common::{Bits, Kind, Picture, Random, Sequence, Slice, Structure, flat_picture, group};
use moosicbox_video_codec_mpeg2::{
    DecodeError, DecodedFrame, DecoderOptions, ElementaryStreamParser, Mpeg2Decoder, PictureType,
    models::{CodecConfig, FieldInfo, FieldOrder, Rational, Timestamp, VideoCodec},
};
use pretty_assertions::assert_eq;

const SIZE: Sequence = Sequence::new(48, 32);

fn frame(kind: Kind, temporal_reference: u32, value: u8) -> Vec<u8> {
    let picture = Picture::new(kind, Structure::Frame, temporal_reference);
    flat_picture(picture, 3, 2, value)
}

fn ticks(ticks: i64) -> Timestamp {
    Timestamp::new(ticks, Rational::MPEG_CLOCK)
}

fn started() -> Mpeg2Decoder {
    let mut decoder = Mpeg2Decoder::new();
    decoder.send(&SIZE.bytes(), None).unwrap();
    decoder
}

fn finish(decoder: &mut Mpeg2Decoder) -> Vec<DecodedFrame> {
    decoder.flush();
    std::iter::from_fn(|| decoder.receive()).collect()
}

/// Each frame's luma, when it is one value throughout.
fn levels(frames: &[DecodedFrame]) -> Vec<Option<u8>> {
    frames
        .iter()
        .map(|frame| {
            let level = frame.buffer.plane(0)[0];
            frame
                .rows(0)
                .flatten()
                .all(|&v| v == level)
                .then_some(level)
        })
        .collect()
}

#[test]
fn b_frames_are_reordered_and_timestamps_extended() {
    let mut decoder = started();
    decoder
        .send(&frame(Kind::I, 0, 10), Some(ticks(900)))
        .unwrap();
    assert!(decoder.receive().is_none(), "held for B frames");
    decoder.send(&frame(Kind::P, 3, 40), None).unwrap();
    decoder
        .send(&frame(Kind::B, 1, 20), Some(ticks(3_903)))
        .unwrap();
    decoder.send(&frame(Kind::B, 2, 30), None).unwrap();
    decoder
        .send(&frame(Kind::P, 4, 50), Some(ticks(20_000)))
        .unwrap();
    let frames = finish(&mut decoder);
    assert_eq!(levels(&frames), [10, 20, 30, 40, 50].map(Some));
    let pts = frames.iter().map(|frame| frame.pts.unwrap().ticks());
    assert_eq!(pts.collect::<Vec<_>>(), [900, 3_903, 6_906, 9_909, 20_000]);
    let kinds = frames
        .iter()
        .map(|frame| frame.picture_type)
        .collect::<Vec<_>>();
    assert_eq!(kinds[..3], [PictureType::I, PictureType::B, PictureType::B]);
    assert_eq!(frames[1].temporal_reference, 1);
    // One frame at 30000/1001 Hz.
    assert_eq!(frames[0].duration, ticks(3_003));
    assert_eq!(decoder.stats().decoded_pictures, 5);
    assert_eq!(decoder.stats().damaged_macroblocks, 0);
}

#[test]
fn low_delay_frames_come_out_at_once() {
    let mut decoder = Mpeg2Decoder::new();
    let sequence = Sequence {
        low_delay: true,
        ..SIZE
    };
    decoder.send(&sequence.bytes(), None).unwrap();
    decoder.send(&frame(Kind::I, 0, 10), None).unwrap();
    let first = decoder.receive().unwrap();
    assert_eq!(first.pts, None, "no timestamp was given");
    assert_eq!(finish(&mut decoder).len(), 0);
}

#[test]
fn pulldown_flags_reach_the_frames() {
    let mut decoder = started();
    let flags = [(true, true), (false, false), (false, true), (true, false)];
    let pictures = flags.map(|(top_field_first, repeat_first_field)| Picture {
        top_field_first,
        repeat_first_field,
        progressive_frame: true,
        frame_pred_frame_dct: true,
        ..Picture::new(Kind::I, Structure::Frame, 0)
    });
    for (i, picture) in pictures.into_iter().enumerate() {
        let pts = (i == 0).then(|| ticks(0));
        decoder.send(&flat_picture(picture, 3, 2, 99), pts).unwrap();
    }
    let frames = finish(&mut decoder);
    for (frame, (top_field_first, repeat_first_field)) in frames.iter().zip(flags) {
        let want = FieldInfo {
            order: FieldOrder::Progressive,
            repeat_first_field,
        };
        assert_eq!(frame.field, want);
        assert_eq!(frame.top_field_first, top_field_first);
        assert!(frame.progressive_frame);
        assert_eq!(frame.duration.ticks(), i64::from(want.field_periods()));
    }
    // 3:2 pulldown: four film frames last five video frames, without drift.
    let pts = frames.iter().map(|frame| frame.pts.unwrap().ticks());
    assert_eq!(pts.collect::<Vec<_>>(), [0, 4_505, 7_508, 12_012]);
}

#[test]
fn progressive_sequences_repeat_whole_frames() {
    let mut decoder = Mpeg2Decoder::new();
    let sequence = Sequence {
        progressive: true,
        ..Sequence::new(48, 16)
    };
    decoder.send(&sequence.bytes(), None).unwrap();
    for (top_field_first, repeat_first_field) in [(false, false), (false, true), (true, true)] {
        let picture = Picture {
            top_field_first,
            repeat_first_field,
            progressive_frame: true,
            frame_pred_frame_dct: true,
            ..Picture::new(Kind::I, Structure::Frame, 0)
        };
        decoder.send(&flat_picture(picture, 3, 1, 7), None).unwrap();
    }
    let frames = finish(&mut decoder);
    let periods = frames.iter().map(|frame| frame.duration.ticks());
    assert_eq!(periods.collect::<Vec<_>>(), [2, 4, 6]);
    assert!(
        frames
            .iter()
            .all(|frame| frame.field == FieldInfo::PROGRESSIVE)
    );

    let field = Picture::new(Kind::I, Structure::Top, 0);
    assert!(matches!(
        decoder.send(&flat_picture(field, 3, 1, 7), None),
        Err(DecodeError::InvalidPicture(_))
    ));
}

fn field(kind: Kind, structure: Structure, temporal_reference: u32, value: u8) -> Vec<u8> {
    let picture = Picture::new(kind, structure, temporal_reference);
    flat_picture(picture, 3, 1, value)
}

#[test]
fn field_pictures_pair_up() {
    let mut decoder = started();
    // Both fields in one packet, bottom field first, then one field per packet.
    let both = [
        field(Kind::I, Structure::Bottom, 0, 10),
        field(Kind::P, Structure::Top, 0, 20),
    ];
    decoder.send(&both.concat(), Some(ticks(5))).unwrap();
    decoder
        .send(&field(Kind::I, Structure::Top, 1, 30), None)
        .unwrap();
    decoder
        .send(&field(Kind::I, Structure::Bottom, 1, 40), None)
        .unwrap();
    let frames = finish(&mut decoder);
    assert_eq!(frames.len(), 2);
    let lines = |frame: &DecodedFrame| frame.rows(0).map(|row| row[0]).take(4).collect::<Vec<_>>();
    assert_eq!(lines(&frames[0]), [20, 10, 20, 10]);
    assert_eq!(lines(&frames[1]), [30, 40, 30, 40]);
    assert_eq!(frames[0].field.order, FieldOrder::BottomFirst);
    assert_eq!(frames[1].field.order, FieldOrder::TopFirst);
    assert!(!frames[0].top_field_first && frames[1].top_field_first);
    assert_eq!(frames[0].pts, Some(ticks(5)));
    assert_eq!(decoder.stats().decoded_pictures, 4);
}

#[test]
fn a_lost_second_field_is_doubled() {
    let mut decoder = started();
    decoder
        .send(&field(Kind::I, Structure::Bottom, 0, 10), None)
        .unwrap();
    decoder.send(&frame(Kind::I, 1, 50), None).unwrap();
    decoder
        .send(&field(Kind::I, Structure::Top, 2, 60), None)
        .unwrap();
    let frames = finish(&mut decoder);
    assert_eq!(levels(&frames), [10, 50, 60].map(Some));
    let damaged = frames.iter().map(|frame| frame.damaged_macroblocks);
    assert_eq!(damaged.collect::<Vec<_>>(), [3, 0, 3]);
}

#[test]
fn field_dct_puts_blocks_on_alternate_lines() {
    let mut bytes = Picture::new(Kind::I, Structure::Frame, 0).bytes();
    for row in 0..2 {
        let mut slice = Slice::new(row);
        for _ in 0..3 {
            slice.intra(Kind::I, Some(true), [50, 60, 70, 80, 90, 100]);
        }
        bytes.extend(slice.bytes());
    }
    let mut decoder = started();
    decoder.send(&bytes, None).unwrap();
    let frames = finish(&mut decoder);
    for (y, row) in frames[0].rows(0).enumerate() {
        let want = if y % 2 == 0 { [50, 60] } else { [70, 80] };
        assert_eq!([row[0], row[8]], want);
    }
    assert!(frames[0].rows(1).flatten().all(|&v| v == 90));
    assert!(frames[0].rows(2).flatten().all(|&v| v == 100));
}

#[test]
fn coefficients_are_dequantised_and_transformed() {
    // One coefficient at zigzag position 1 (first horizontal frequency), level 5, with the
    // default matrix (16) and scale 8: 2·5·16·8/32 = 40.
    let write = |first: &dyn Fn(&mut Bits)| {
        let mut bytes = Picture::new(Kind::I, Structure::Frame, 0).bytes();
        for row in 0..2 {
            let mut slice = Slice::new(row);
            for _ in 0..3 {
                slice.bits.code("1").code("1").code("0");
                for block in 0..6_usize {
                    slice.flat_block(block.saturating_sub(3), 128);
                    if block == 0 {
                        first(&mut slice.bits);
                    }
                    slice.bits.code("10");
                }
            }
            bytes.extend(slice.bytes());
        }
        let mut decoder = started();
        decoder.send(&bytes, None).unwrap();
        finish(&mut decoder).remove(0)
    };
    let coded = write(&|bits| {
        bits.code("0010 0110 0"); // run 0, level 5, positive
    });
    let escaped = write(&|bits| {
        bits.code("0000 01").put(0, 6).put(5, 12);
    });
    // The coefficients' sum, 1024 + 40, is even, so mismatch control sets the last one to 1.
    let cosine = |frequency: i32, at: i32| {
        (f64::from((2 * at + 1) * frequency) * std::f64::consts::PI / 16.0).cos()
    };
    let want = (0..8)
        .map(|x| {
            let coded = 40.0 * 0.125_f64.sqrt() / 2.0 * cosine(1, x);
            let mismatch = 0.25 * cosine(7, x) * cosine(7, 3);
            #[allow(clippy::cast_possible_truncation)]
            let value = (128.0 + coded + mismatch).round() as i64;
            value
        })
        .collect::<Vec<_>>();
    for frame in [coded, escaped] {
        assert_eq!(frame.damaged_macroblocks, 0);
        let row = frame.rows(0).nth(3).unwrap();
        let got = row[..8].iter().map(|&v| i64::from(v)).collect::<Vec<_>>();
        assert_eq!(got, want);
        assert_eq!(row[8], 128);
    }
}

#[test]
fn after_a_seek_pictures_without_references_are_skipped() {
    let mut decoder = started();
    decoder.send(&frame(Kind::I, 0, 10), None).unwrap();
    decoder.send(&frame(Kind::P, 1, 20), None).unwrap();
    decoder.reset();
    assert!(decoder.receive().is_none());
    // P without an intra picture, then an open group's leading B frames.
    decoder.send(&frame(Kind::P, 2, 30), None).unwrap();
    decoder.send(&group(false, false), None).unwrap();
    decoder
        .send(&frame(Kind::I, 2, 40), Some(ticks(100)))
        .unwrap();
    decoder.send(&frame(Kind::B, 0, 50), None).unwrap();
    // A skipped B field takes its second one along.
    for structure in [Structure::Top, Structure::Bottom] {
        decoder
            .send(&field(Kind::B, structure, 1, 60), None)
            .unwrap();
    }
    decoder.send(&frame(Kind::P, 4, 70), None).unwrap();
    decoder.send(&frame(Kind::B, 3, 80), None).unwrap();
    let frames = finish(&mut decoder);
    assert_eq!(levels(&frames), [40, 80, 70].map(Some));
    assert_eq!(frames[0].pts, Some(ticks(100)));
    assert_eq!(decoder.stats().skipped_pictures, 4);
}

#[test]
fn closed_and_broken_groups() {
    // A closed group's leading B frames need no earlier reference.
    let mut decoder = started();
    decoder.send(&group(true, false), None).unwrap();
    decoder.send(&frame(Kind::I, 1, 20), None).unwrap();
    decoder.send(&frame(Kind::B, 0, 10), None).unwrap();
    assert_eq!(levels(&finish(&mut decoder)), [10, 20].map(Some));

    // A broken link means the reference before the group is another one than the encoder's.
    decoder.send(&group(false, true), None).unwrap();
    decoder.send(&frame(Kind::I, 1, 40), None).unwrap();
    decoder.send(&frame(Kind::B, 0, 30), None).unwrap();
    decoder.send(&frame(Kind::P, 3, 60), None).unwrap();
    decoder.send(&frame(Kind::B, 2, 50), None).unwrap();
    assert_eq!(levels(&finish(&mut decoder)), [40, 50, 60].map(Some));
    assert_eq!(decoder.stats().skipped_pictures, 1);
}

#[test]
fn the_size_may_change_and_a_sequence_may_end() {
    let mut decoder = started();
    decoder.send(&frame(Kind::I, 0, 10), None).unwrap();
    // A repeated header changes nothing.
    decoder.send(&SIZE.bytes(), None).unwrap();
    decoder.send(&frame(Kind::P, 1, 20), None).unwrap();
    // The end code releases the held frame, as DVD still pictures need.
    decoder.send(&[0, 0, 1, 0xb7], None).unwrap();
    assert_eq!(std::iter::from_fn(|| decoder.receive()).count(), 2);
    let larger = Picture::new(Kind::I, Structure::Frame, 0);
    let stream = [
        Sequence::new(64, 64).bytes(),
        flat_picture(larger, 4, 4, 30),
    ];
    decoder.send(&stream.concat(), None).unwrap();
    let frames = finish(&mut decoder);
    assert_eq!(levels(&frames), [Some(30)]);
    assert_eq!(frames[0].spec.width.get(), 64);
}

#[test]
fn mpeg1_streams_with_stuffing_and_slices_over_several_rows() {
    let mut bytes = Sequence::new(48, 32).mpeg1();
    bytes.extend(Picture::new(Kind::I, Structure::Frame, 0).mpeg1());
    // One slice for all six macroblocks, stuffed before the first.
    let mut slice = Slice::new(0);
    slice.bits.code("0000 0001 111").code("0000 0001 111");
    for value in 1..=6 {
        slice.intra(Kind::I, None, [value * 10; 6]);
    }
    bytes.extend(slice.bytes());
    // A P picture that skips from its first macroblock to its last.
    bytes.extend(Picture::new(Kind::P, Structure::Frame, 1).mpeg1());
    let mut slice = Slice::new(0);
    for increment in ["1", "0010"] {
        slice.bits.code(increment).code("001");
        slice.motion(0);
        slice.motion(0);
    }
    bytes.extend(slice.bytes());
    // MPEG-1 has DC-only pictures, too.
    bytes.extend(Picture::new(Kind::D, Structure::Frame, 2).mpeg1());
    let mut slice = Slice::new(0);
    for _ in 0..6 {
        slice.intra(Kind::D, None, [77; 6]);
    }
    bytes.extend(slice.bytes());

    let mut decoder = Mpeg2Decoder::new();
    decoder.send(&bytes, None).unwrap();
    assert!(decoder.sequence().unwrap().mpeg1);
    let d_picture = decoder.receive().unwrap();
    assert_eq!(
        d_picture.picture_type,
        PictureType::I,
        "shown before the D picture"
    );
    let frames = finish(&mut decoder);
    assert_eq!(levels(&frames[..1]), [Some(77)]);
    for frame in [&d_picture, &frames[1]] {
        assert_eq!(frame.damaged_macroblocks, 0);
        let corners = [(0, 0), (0, 16), (0, 32), (16, 0), (16, 16), (16, 32)];
        let got = corners.map(|(y, x)| frame.rows(0).nth(y).unwrap()[x]);
        assert_eq!(got, [10, 20, 30, 40, 50, 60]);
    }
}

#[test]
fn damaged_and_missing_slices_are_concealed() {
    let mut decoder = started();
    decoder.send(&frame(Kind::I, 0, 10), None).unwrap();
    // The first row breaks off after its first macroblock; the second is missing.
    let mut bytes = Picture::new(Kind::P, Structure::Frame, 1).bytes();
    let mut slice = Slice::new(0);
    slice.intra(Kind::P, Some(false), [90; 6]);
    slice.bits.code("0000 0000 0001"); // no such address increment
    bytes.extend(slice.bytes());
    decoder.send(&bytes, None).unwrap();
    let frames = finish(&mut decoder);
    assert_eq!(frames[1].damaged_macroblocks, 5);
    let row = frames[1].rows(0).next().unwrap();
    assert_eq!((row[0], row[15], row[16], row[47]), (90, 90, 10, 10));
    assert!(frames[1].rows(0).skip(16).flatten().all(|&v| v == 10));
    assert_eq!(decoder.stats().damaged_macroblocks, 5);

    // Without anything to conceal from, it is black.
    let mut decoder = started();
    let bytes = Picture::new(Kind::I, Structure::Frame, 0).bytes();
    decoder.send(&bytes, None).unwrap();
    let frames = finish(&mut decoder);
    assert_eq!(levels(&frames), [Some(16)]);
    assert_eq!(frames[0].damaged_macroblocks, 6);
}

#[test]
fn malformed_headers_are_errors_and_decoding_goes_on() {
    let mut decoder = Mpeg2Decoder::new();
    // Nothing to decode without a sequence header.
    decoder.send(&frame(Kind::I, 0, 10), None).unwrap();
    assert_eq!(decoder.stats().skipped_pictures, 1);

    decoder.send(&SIZE.bytes(), None).unwrap();
    let mpeg1_picture = Picture::new(Kind::I, Structure::Frame, 0).mpeg1();
    assert_eq!(
        decoder.send(&mpeg1_picture, None),
        Err(DecodeError::InvalidPicture("missing coding extension"))
    );
    // The error does not hide the good picture after it.
    let mixed = [vec![0, 0, 1, 0x00, 0xff, 0xff], frame(Kind::I, 0, 33)].concat();
    assert!(decoder.send(&mixed, None).is_err());
    assert_eq!(levels(&finish(&mut decoder)), [Some(33)]);

    let scalable = [SIZE.bytes(), vec![0, 0, 1, 0xb5, 0x50, 0, 0]].concat();
    assert!(matches!(
        decoder.send(&scalable, None),
        Err(DecodeError::Unsupported(_))
    ));

    let mut decoder = Mpeg2Decoder::with_options(DecoderOptions {
        threads: 1,
        max_pixels: 48 * 32 - 1,
    });
    let stream = [SIZE.bytes(), frame(Kind::I, 0, 10)].concat();
    assert!(matches!(
        decoder.send(&stream, None),
        Err(DecodeError::TooLarge {
            width: 48,
            height: 32,
            ..
        })
    ));
    assert_eq!(finish(&mut decoder).len(), 0);
}

#[test]
fn the_container_may_carry_the_sequence_header() {
    let mut decoder = Mpeg2Decoder::new();
    let wrong = CodecConfig::new(VideoCodec::H264, SIZE.bytes());
    assert_eq!(decoder.configure(&wrong), Err(DecodeError::WrongCodec));
    assert!(decoder.stream_spec(Rational::MILLISECONDS).is_none());
    decoder
        .configure(&CodecConfig::new(VideoCodec::Mpeg2, SIZE.bytes()))
        .unwrap();
    let spec = decoder.stream_spec(Rational::MILLISECONDS).unwrap();
    assert_eq!(spec.codec, VideoCodec::Mpeg2);
    assert_eq!(spec.frame_rate, Rational::new(30_000, 1_001));
    assert_eq!((spec.frame.width.get(), spec.frame.height.get()), (48, 32));
    decoder.send(&frame(Kind::I, 0, 10), None).unwrap();
    assert_eq!(finish(&mut decoder).len(), 1);
}

#[test]
fn frames_may_be_kept_while_decoding_goes_on() {
    let mut decoder = started();
    let mut kept = Vec::new();
    for i in 0..40 {
        decoder.send(&frame(Kind::I, 0, i + 20), None).unwrap();
        kept.extend(decoder.receive());
    }
    kept.extend(finish(&mut decoder));
    let want = (20..60).map(Some).collect::<Vec<_>>();
    assert_eq!(levels(&kept), want);
}

/// A short stream using every picture type and structure.
fn mixed_stream() -> Vec<u8> {
    [
        SIZE.bytes(),
        group(true, false),
        frame(Kind::I, 0, 10),
        field(Kind::P, Structure::Top, 3, 40),
        field(Kind::P, Structure::Bottom, 3, 45),
        frame(Kind::B, 1, 20),
        field(Kind::B, Structure::Top, 2, 30),
        field(Kind::B, Structure::Bottom, 2, 35),
        SIZE.bytes(),
        frame(Kind::I, 4, 60),
        vec![0, 0, 1, 0xb7],
    ]
    .concat()
}

#[test]
fn random_damage_never_panics() {
    let stream = mixed_stream();
    let mut random = Random(0x2545_f491);
    for round in 0..3_000 {
        let mut damaged = stream.clone();
        for _ in 0..=random.below(8) {
            let at = random.below(u32::try_from(damaged.len()).unwrap()) as usize;
            match random.below(4) {
                0 => damaged[at] = u8::try_from(random.below(256)).unwrap(),
                1 => damaged[at] ^= 1 << random.below(8),
                2 => damaged.truncate(at.max(1)),
                _ => {
                    let to = random.below(u32::try_from(damaged.len()).unwrap()) as usize;
                    damaged[at.min(to)..at.max(to)].rotate_left(at.abs_diff(to) / 2);
                }
            }
        }
        let mut parser = ElementaryStreamParser::new();
        parser.push(&damaged, None);
        parser.finish();
        // A damaged header may announce a huge picture; the limit bounds the work.
        let mut decoder = Mpeg2Decoder::with_options(DecoderOptions {
            threads: if round % 100 == 0 { 2 } else { 1 },
            max_pixels: 128 * 128,
        });
        while let Some(unit) = parser.next_unit() {
            let _ = decoder.send(&unit.data, None);
        }
        for frame in finish(&mut decoder) {
            assert_eq!(frame.rows(0).count(), frame.spec.height.get() as usize);
        }
    }
}

#[test]
fn random_slice_data_never_panics() {
    let mut random = Random(0x1234_5678);
    for round in 0..2_000_u32 {
        let mut stream = SIZE.bytes();
        stream.extend(frame(Kind::I, 0, 100));
        for kind in [Kind::I, Kind::P, Kind::B] {
            let structures: &[Structure] = if round % 2 == 0 {
                &[Structure::Frame]
            } else {
                &[Structure::Top, Structure::Bottom]
            };
            for &structure in structures {
                stream.extend(Picture::new(kind, structure, 1).bytes());
                for row in 1..=2 {
                    stream.extend([0, 0, 1, row]);
                    stream.extend((0..40).map(|_| random.next().to_le_bytes()[1].max(2)));
                }
            }
        }
        let mut decoder = Mpeg2Decoder::with_options(DecoderOptions {
            threads: 1,
            ..DecoderOptions::default()
        });
        decoder.send(&stream, None).unwrap();
        assert_eq!(finish(&mut decoder).len(), 4);
    }
}
