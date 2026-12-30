//! Streams written by the tests themselves, for what no conformance stream at hand has, and
//! for damage.

mod common;

use common::{
    ALL_SET, Bits, Coding, FIELD, FOUR, FRAME, MINUS_SEVEN, QUANTIZER, QUARTER, Stream, TEN, flat,
    shown,
};
use moosicbox_video_codec_vc1::{DecodedPicture, Packet, Vc1Decoder, Vc1Error};
use moosicbox_video_pipeline_models::{
    CodecConfig, ColorPrimaries, FieldOrder, Rational, Timestamp,
};
use pretty_assertions::assert_eq;

fn drain(decoder: &mut Vc1Decoder) -> Vec<DecodedPicture> {
    std::iter::from_fn(|| decoder.receive().unwrap()).collect()
}

fn decode(stream: Stream, pictures: &[Vec<u8>]) -> Vec<DecodedPicture> {
    let mut decoder = Vc1Decoder::new(None).unwrap();
    decoder.send(&Packet::new(&stream.headers())).unwrap();
    for picture in pictures {
        decoder.send(&Packet::new(picture)).unwrap();
    }
    decoder.flush();
    drain(&mut decoder)
}

/// The one level of even and of odd luma lines, after checking that chroma is grey.
fn levels(picture: &DecodedPicture) -> [u8; 2] {
    let planes = picture.to_planes();
    assert!(planes[1..].iter().flatten().all(|&sample| sample == 128));
    let width = picture.spec().width.get() as usize;
    let lines: Vec<&[u8]> = planes[0].chunks(width).collect();
    [0, 1].map(|parity| {
        let level = lines[parity][0];
        let mut lines = lines.iter().skip(parity).step_by(2);
        assert!(lines.all(|line| line.iter().all(|&sample| sample == level)));
        level
    })
}

fn luma(pictures: &[DecodedPicture]) -> Vec<u8> {
    pictures
        .iter()
        .map(|picture| {
            let [even, odd] = levels(picture);
            assert_eq!(even, odd);
            even
        })
        .collect()
}

#[test]
fn intra_pictures_have_the_levels_they_say() {
    let stream = Stream::PROGRESSIVE;
    let pictures = decode(
        stream,
        &[FOUR, TEN, MINUS_SEVEN].map(|level| stream.intra(level)),
    );
    assert_eq!(luma(&pictures), [FOUR, TEN, MINUS_SEVEN].map(shown));
    assert_eq!(pictures[0].field().order, FieldOrder::Progressive);
    assert_eq!(pictures[0].repeat_frame(), 0);
}

#[test]
fn skipped_macroblocks_and_pictures_repeat_the_reference() {
    let stream = Stream::PROGRESSIVE;
    let repeat = stream.picture(Coding::Progressive, "1111").unit(FRAME);
    let pictures = [stream.intra(TEN), stream.skipped(QUARTER), repeat];
    assert_eq!(luma(&decode(stream, &pictures)), [139; 3]);
}

#[test]
fn b_pictures_come_first_and_average() {
    let stream = Stream::PROGRESSIVE;
    let pictures = [stream.intra(FOUR), stream.intra(TEN), stream.between()];
    assert_eq!(luma(&decode(stream, &pictures)), [133, 136, 139]);
}

#[test]
fn intensity_compensation_changes_the_reference_for_good() {
    let stream = Stream::PROGRESSIVE;
    // Scale 32 (one) and shift 10, then vectors of quarter samples.
    let brighter = format!("0001 {QUARTER} 100000 001010");
    let pictures = [
        stream.intra(FOUR),
        stream.skipped(&brighter),
        // What was changed is still changed for a B picture between the two.
        stream.between(),
        // A repeated picture repeats the latest as it is.
        stream.skipped(QUARTER),
    ];
    assert_eq!(luma(&decode(stream, &pictures)), [133, 143, 143, 143]);
}

#[test]
fn half_sample_modes_predict_flat_areas_flat() {
    let stream = Stream::PROGRESSIVE;
    for mode in ["001", "0000"] {
        let pictures = [stream.intra(TEN), stream.skipped(mode)];
        assert_eq!(luma(&decode(stream, &pictures)), [139; 2]);
    }
}

#[test]
fn range_mapping_stretches_what_is_shown_only() {
    let stream = Stream {
        // Twice and nine eighths.
        range_map: [Some(7), Some(0)],
        ..Stream::PROGRESSIVE
    };
    let pictures = [
        stream.intra(TEN),
        stream.skipped(QUARTER),
        stream.intra(MINUS_SEVEN),
    ];
    assert_eq!(luma(&decode(stream, &pictures)), [150, 150, 112]);
}

/// A frame of two fields, the top one first: an intra field and a P field that copies the
/// field its header names.
fn fields(stream: &Stream, level: &str, reference: &str) -> Vec<u8> {
    let mut first = stream.picture(Coding::Fields, "001");
    flat(&mut first, level, false, 2);
    let mut second = Bits::default();
    second.put(QUANTIZER).put("0").put(reference).put(QUARTER);
    // Tables, no transform set, and two macroblocks with the predicted vector.
    second.put("000 00 000  0 0  1 1");
    [first.unit(FRAME), second.unit(FIELD)].concat()
}

#[test]
fn fields_refer_to_the_nearer_or_farther_field() {
    let stream = Stream::INTERLACED;
    let pictures = decode(
        stream,
        &[fields(&stream, FOUR, "0"), fields(&stream, TEN, "1")],
    );
    let levels: Vec<_> = pictures.iter().map(levels).collect();
    assert_eq!(levels, [[133, 133], [139, 133]]);
    assert_eq!(pictures[0].field().order, FieldOrder::TopFirst);
}

#[test]
fn interlaced_frames_decode_and_repeat() {
    let stream = Stream::INTERLACED;
    let mut intra = stream.picture(Coding::Interlaced, "110");
    flat(&mut intra, TEN, true, 4);
    let mut skipped = stream.picture(Coding::Interlaced, "0");
    // No four vectors, a change of brightness (inverted and lowered by nothing), all skipped,
    // tables, and the coding set.
    skipped.put(QUANTIZER).put("0 1 000000 000000");
    skipped.put(ALL_SET).put("00 00 000 00").put("0 0");
    let pictures = [intra.unit(FRAME), skipped.unit(FRAME)];
    assert_eq!(luma(&decode(stream, &pictures)[..1]), [139]);
    let inverted = decode(stream, &pictures)[1].to_planes();
    assert!(inverted[0].iter().all(|&sample| sample == 255 - 139));
}

#[test]
fn timing_and_display_properties_reach_the_pictures() {
    let stream = Stream {
        display: true,
        ..Stream::PROGRESSIVE
    };
    let mut decoder = Vc1Decoder::new(Some(&CodecConfig::Vc1(stream.headers()))).unwrap();
    assert_eq!(decoder.frame_rate(), Rational::new(24_000, 1_001));
    let at = |ticks| Timestamp::new(ticks, Rational::MPEG_CLOCK);
    let pictures = [stream.intra(FOUR), stream.intra(TEN), stream.between()];
    for (picture, pts) in pictures.iter().zip([0, 2, 1]) {
        let packet = Packet::new(picture).with_pts(at(pts)).with_duration(at(1));
        decoder.send(&packet).unwrap();
    }
    decoder.flush();
    let pictures = drain(&mut decoder);
    let times: Vec<_> = pictures
        .iter()
        .map(|picture| picture.pts().unwrap().ticks())
        .collect();
    assert_eq!(times, [0, 1, 2]);
    assert_eq!(pictures[1].duration(), Some(at(1)));
    let spec = pictures[0].spec();
    assert_eq!(Some(*spec), decoder.spec());
    assert_eq!(Some(spec.sample_aspect), Rational::new(40, 33));
    assert_eq!(spec.color.primaries, ColorPrimaries::Bt709);
}

#[test]
fn a_bare_frame_needs_no_start_code() {
    let stream = Stream::PROGRESSIVE;
    let mut decoder = Vc1Decoder::new(Some(&CodecConfig::Vc1(stream.headers()))).unwrap();
    decoder.send(&Packet::new(&stream.intra(TEN)[4..])).unwrap();
    decoder.flush();
    assert_eq!(luma(&drain(&mut decoder)), [139]);
}

#[test]
fn a_reset_waits_for_the_next_intra_picture() {
    let stream = Stream::PROGRESSIVE;
    let mut decoder = Vc1Decoder::new(None).unwrap();
    decoder.send(&Packet::new(&stream.headers())).unwrap();
    decoder.send(&Packet::new(&stream.intra(FOUR))).unwrap();
    decoder.reset();
    for picture in [stream.skipped(QUARTER), stream.between(), stream.intra(TEN)] {
        decoder.send(&Packet::new(&picture)).unwrap();
    }
    decoder.flush();
    assert_eq!(luma(&drain(&mut decoder)), [139]);
}

#[test]
fn planes_are_copied_with_a_stride_or_refused() {
    let stream = Stream::PROGRESSIVE;
    let picture = &decode(stream, &[stream.intra(TEN)])[0];
    let mut out = vec![0; 40 * 31 + 32];
    picture.copy_plane(0, &mut out, 40).unwrap();
    assert_eq!((out[31], out[32], out[40]), (139, 0, 139));
    let refused = |plane, len, stride| picture.copy_plane(plane, &mut vec![0; len], stride);
    let error = |plane, row_bytes, rows| {
        Err(Vc1Error::Buffer {
            plane,
            row_bytes,
            rows,
        })
    };
    assert_eq!(refused(0, 40 * 31 + 31, 40), error(0, 32, 32));
    assert_eq!(refused(1, 1_000, 15), error(1, 16, 16));
    assert_eq!(refused(3, 1_000, 32), error(3, 0, 0));
    assert_eq!(refused(0, 1_000, usize::MAX), error(0, 32, 32));
}

#[test]
fn other_streams_are_refused() {
    let new = |config: CodecConfig| Vc1Decoder::new(Some(&config)).err();
    assert!(matches!(
        new(CodecConfig::Avc(vec![1])),
        Some(Vc1Error::Config(_))
    ));
    assert!(matches!(
        new(CodecConfig::Vc1(vec![])),
        Some(Vc1Error::Config(_))
    ));
    let mut main = Stream::PROGRESSIVE.headers();
    main[4] = 0x40;
    assert!(matches!(
        new(CodecConfig::Vc1(main)),
        Some(Vc1Error::Unsupported(_))
    ));
    let huge = Stream {
        width: 8_192,
        ..Stream::PROGRESSIVE
    };
    assert!(matches!(
        new(CodecConfig::Vc1(huge.headers())),
        Some(Vc1Error::Unsupported(_))
    ));
    let mut decoder = Vc1Decoder::new(None).unwrap();
    let error = decoder.send(&Packet::new(&Stream::PROGRESSIVE.intra(TEN)));
    assert!(matches!(error, Err(Vc1Error::Damaged(_))));
}

#[test]
fn damage_is_an_error_and_later_pictures_still_decode() {
    let stream = Stream::PROGRESSIVE;
    let mut decoder = Vc1Decoder::new(None).unwrap();
    decoder.send(&Packet::new(&stream.headers())).unwrap();
    let cut = &stream.intra(TEN)[..8];
    let error = decoder.send(&Packet::new(cut));
    assert!(matches!(error, Err(Vc1Error::Damaged(_))), "{error:?}");
    decoder.send(&Packet::new(&stream.intra(FOUR))).unwrap();
    decoder.flush();
    let last = drain(&mut decoder).pop().unwrap();
    assert_eq!(luma(&[last]), [133]);
}

#[test]
fn nothing_panics_on_random_damage() {
    let progressive = Stream::PROGRESSIVE;
    let interlaced = Stream::INTERLACED;
    let streams = [
        [
            progressive.headers(),
            progressive.intra(TEN),
            progressive.skipped(QUARTER),
            progressive.between(),
        ]
        .concat(),
        [
            interlaced.headers(),
            fields(&interlaced, FOUR, "0"),
            fields(&interlaced, TEN, "1"),
            interlaced.intra(TEN),
        ]
        .concat(),
    ];
    let mut state = 1_u32;
    let mut random = |below: usize| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as usize % below
    };
    for round in 0..3_000 {
        let mut stream = streams[round % 2].clone();
        for _ in 0..=random(4) {
            let at = random(stream.len());
            stream[at] ^= 1 << random(8);
        }
        // Whatever follows is read as coefficients and vectors.
        stream.extend((0..random(64)).map(|_| random(256) as u8));
        let mut decoder = Vc1Decoder::new(None).unwrap();
        let _ = decoder.send(&Packet::new(&stream));
        decoder.flush();
        while let Ok(Some(picture)) = decoder.receive() {
            picture.to_planes();
        }
    }
}
