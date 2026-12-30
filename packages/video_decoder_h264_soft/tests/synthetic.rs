//! Streams written by the tests themselves: raw (`I_PCM`) key pictures and skipped P-pictures,
//! whose decoded samples are known without another decoder.

mod common;

use common::{
    PROGRESSIVE, Shape, annex_b, expected_planes, key_slice, length_prefixed, non_idr_field,
    pic_timing, pps, skipped_slice, sps,
};
use moosicbox_video_decoder_h264_soft::{
    DecodedPicture, DecoderOptions, H264Decoder, H264Error, Packet,
};
use moosicbox_video_pipeline_models::{
    CodecConfig, ColorRange, FieldInfo, FieldOrder, MatrixCoefficients, PixelFormat, Rational,
    Timestamp,
};
use pretty_assertions::assert_eq;

fn drain(decoder: &mut H264Decoder) -> Vec<DecodedPicture> {
    std::iter::from_fn(|| decoder.receive().unwrap()).collect()
}

fn ms(ticks: i64) -> Timestamp {
    Timestamp::new(ticks, Rational::MILLISECONDS)
}

#[test]
fn raw_pictures_come_back_with_their_shape_and_time() {
    let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
    let first = annex_b(&[sps(PROGRESSIVE), pps(), key_slice(PROGRESSIVE, 1, None)]);
    let packet = Packet::new(&first).with_pts(ms(40)).with_duration(ms(33));
    decoder.send(&packet).unwrap();
    let second = annex_b(&[skipped_slice(1)]);
    decoder
        .send(&Packet::new(&second).with_pts(ms(73)))
        .unwrap();
    decoder.flush().unwrap();
    let pictures = drain(&mut decoder);
    assert_eq!(pictures.len(), 2);
    let spec = pictures[0].spec();
    assert_eq!((spec.width.get(), spec.height.get()), (30, 32));
    assert_eq!(spec.format, PixelFormat::Yuv420p);
    assert_eq!(spec.sample_aspect, Rational::new(10, 11).unwrap());
    assert_eq!(spec.color.matrix, MatrixCoefficients::from_h273(1));
    assert_eq!(spec.color.range, ColorRange::Full);
    assert_eq!(pictures[0].pts(), Some(ms(40)));
    assert_eq!(pictures[0].duration(), Some(ms(33)));
    assert_eq!(pictures[0].field(), FieldInfo::PROGRESSIVE);
    assert_eq!(pictures[1].pts(), Some(ms(73)));
    assert_eq!(pictures[1].duration(), None);
    for picture in &pictures {
        assert_eq!(picture.to_planes(), expected_planes(PROGRESSIVE, 1));
    }
}

#[test]
fn containers_give_the_parameter_sets_apart() {
    let (sps, pps) = (sps(PROGRESSIVE), pps());
    let mut record = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    record.extend(u16::try_from(sps.len()).unwrap().to_be_bytes());
    record.extend(&sps);
    record.push(1);
    record.extend(u16::try_from(pps.len()).unwrap().to_be_bytes());
    record.extend(&pps);
    let config = CodecConfig::Avc(record);
    let mut decoder = H264Decoder::new(Some(&config), DecoderOptions::default()).unwrap();
    let data = length_prefixed(&[key_slice(PROGRESSIVE, 2, None)]);
    decoder.send(&Packet::new(&data)).unwrap();
    decoder.flush().unwrap();
    let pictures = drain(&mut decoder);
    assert_eq!(pictures.len(), 1);
    assert_eq!(pictures[0].to_planes(), expected_planes(PROGRESSIVE, 2));

    let error = decoder.send(&Packet::new(&data[..data.len() - 1]));
    assert!(matches!(error, Err(H264Error::Damaged(_))), "{error:?}");
}

#[test]
fn two_fields_make_one_frame_with_one_time() {
    let shape = Shape {
        interlaced: true,
        ..PROGRESSIVE
    };
    for (bottom_first, order) in [
        (false, FieldOrder::TopFirst),
        (true, FieldOrder::BottomFirst),
    ] {
        let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
        // Two packets, as a transport stream has them; the second field is not an IDR picture.
        let second = non_idr_field(shape, 3, !bottom_first);
        let first = annex_b(&[sps(shape), pps(), key_slice(shape, 3, Some(bottom_first))]);
        decoder
            .send(&Packet::new(&first).with_pts(ms(100)))
            .unwrap();
        let second = annex_b(&[second]);
        decoder
            .send(&Packet::new(&second).with_pts(ms(120)))
            .unwrap();
        decoder.flush().unwrap();
        let pictures = drain(&mut decoder);
        assert_eq!(pictures.len(), 1);
        assert_eq!(pictures[0].field().order, order);
        assert_eq!(pictures[0].pts(), Some(ms(100)));
        assert_eq!(pictures[0].to_planes(), expected_planes(shape, 3));
    }
}

#[test]
fn picture_timing_marks_pulldown() {
    let shape = Shape {
        interlaced: true,
        ..PROGRESSIVE
    };
    let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
    let data = annex_b(&[sps(shape), pps(), pic_timing(5), key_slice(shape, 4, None)]);
    decoder.send(&Packet::new(&data)).unwrap();
    decoder.flush().unwrap();
    let pictures = drain(&mut decoder);
    assert_eq!(pictures.len(), 1);
    assert_eq!(
        pictures[0].field(),
        FieldInfo {
            order: FieldOrder::TopFirst,
            repeat_first_field: true
        }
    );
}

#[test]
fn monochrome_gets_neutral_chroma() {
    let shape = Shape {
        monochrome: true,
        ..PROGRESSIVE
    };
    let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
    let data = annex_b(&[sps(shape), pps(), key_slice(shape, 5, None)]);
    decoder.send(&Packet::new(&data)).unwrap();
    decoder.flush().unwrap();
    let pictures = drain(&mut decoder);
    assert_eq!(pictures[0].spec().format, PixelFormat::Yuv420p);
    assert_eq!(pictures[0].to_planes(), expected_planes(shape, 5));
}

#[test]
fn a_seek_drops_what_was_sent_and_keeps_the_parameter_sets() {
    let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
    let data = annex_b(&[sps(PROGRESSIVE), pps(), key_slice(PROGRESSIVE, 6, None)]);
    decoder.send(&Packet::new(&data).with_pts(ms(1))).unwrap();
    decoder.reset();
    assert!(drain(&mut decoder).is_empty());
    let data = annex_b(&[key_slice(PROGRESSIVE, 7, None)]);
    decoder.send(&Packet::new(&data).with_pts(ms(2))).unwrap();
    decoder.flush().unwrap();
    let pictures = drain(&mut decoder);
    assert_eq!(pictures.len(), 1);
    assert_eq!(pictures[0].pts(), Some(ms(2)));
    assert_eq!(pictures[0].to_planes(), expected_planes(PROGRESSIVE, 7));
}

#[test]
fn slices_without_parameter_sets_are_errors() {
    let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
    let data = annex_b(&[key_slice(PROGRESSIVE, 8, None)]);
    let error = decoder.send(&Packet::new(&data));
    assert!(matches!(error, Err(H264Error::Damaged(_))), "{error:?}");
    // The stream is usable once they arrive.
    let data = annex_b(&[sps(PROGRESSIVE), pps(), key_slice(PROGRESSIVE, 8, None)]);
    decoder.send(&Packet::new(&data)).unwrap();
    decoder.flush().unwrap();
    assert_eq!(drain(&mut decoder).len(), 1);
}

#[test]
fn plane_copies_respect_the_stride_and_check_the_buffer() {
    let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
    let data = annex_b(&[sps(PROGRESSIVE), pps(), key_slice(PROGRESSIVE, 9, None)]);
    decoder.send(&Packet::new(&data)).unwrap();
    decoder.flush().unwrap();
    let picture = drain(&mut decoder).remove(0);
    let mut out = vec![0xaa; 64 * 32];
    picture.copy_plane(0, &mut out, 64).unwrap();
    assert_eq!(out[64..94], expected_planes(PROGRESSIVE, 9)[0][30..60]);
    assert!(out[94..128].iter().all(|&byte| byte == 0xaa));
    for (plane, length, stride) in [(3, 4_096, 64), (0, 4_096, 29), (0, 64 * 31 + 29, 64)] {
        let error = picture.copy_plane(plane, &mut vec![0; length], stride);
        assert!(matches!(error, Err(H264Error::Buffer { .. })), "{error:?}");
    }
}
