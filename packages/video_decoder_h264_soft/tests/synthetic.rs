//! Streams written by the tests themselves: raw (`I_PCM`) key pictures and skipped P-pictures,
//! whose decoded samples are known without another decoder.

use moosicbox_video_decoder_h264_soft::{
    DecodedPicture, DecoderOptions, H264Decoder, H264Error, Packet,
};
use moosicbox_video_pipeline_models::{
    CodecConfig, ColorRange, FieldInfo, FieldOrder, MatrixCoefficients, PixelFormat, Rational,
    Timestamp,
};
use pretty_assertions::assert_eq;

const WIDTH_MBS: u32 = 2;
const HEIGHT_MBS: u32 = 2;

#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn u(&mut self, value: u32, count: u32) -> &mut Self {
        self.0.extend((0..count).rev().map(|i| value >> i & 1 != 0));
        self
    }

    fn ue(&mut self, value: u32) -> &mut Self {
        let length = (value + 1).ilog2();
        self.u(0, length).u(value + 1, length + 1)
    }

    fn align(&mut self) -> &mut Self {
        while !self.0.len().is_multiple_of(8) {
            self.u(0, 1);
        }
        self
    }

    /// The NAL unit: `header`, these bits, the stop bit, and emulation prevention.
    fn nal(&mut self, header: u8) -> Vec<u8> {
        self.u(1, 1).align();
        let mut nal = vec![header];
        for bits in self.0.chunks(8) {
            let byte = bits.iter().fold(0, |byte, &bit| byte << 1 | u8::from(bit));
            if byte <= 3 && nal.ends_with(&[0, 0]) {
                nal.push(3);
            }
            nal.push(byte);
        }
        nal
    }
}

/// What a test stream looks like.
#[derive(Clone, Copy)]
struct Shape {
    interlaced: bool,
    monochrome: bool,
}

const PROGRESSIVE: Shape = Shape {
    interlaced: false,
    monochrome: false,
};

fn sps(shape: Shape) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.u(100, 8).u(0, 8).u(40, 8).ue(0);
    bits.ue(u32::from(!shape.monochrome));
    // 8 bits, no transform bypass, no scaling matrices.
    bits.ue(0).ue(0).u(0, 2);
    // 4-bit frame_num, pictures in decoding order, one reference, no gaps.
    bits.ue(0).ue(2).ue(1).u(0, 1);
    let rows = if shape.interlaced { 1 } else { HEIGHT_MBS };
    bits.ue(WIDTH_MBS - 1).ue(rows - 1);
    if shape.interlaced {
        bits.u(0, 1).u(0, 1);
    } else {
        bits.u(1, 1);
    }
    bits.u(1, 1);
    // Crop two columns at the right (and nothing else).
    bits.u(1, 1).ue(0).ue(if shape.monochrome { 2 } else { 1 });
    bits.ue(0).ue(0);
    // VUI: 10:11 pixels, BT.709 in full range, pic_struct present.
    bits.u(1, 1).u(1, 1).u(3, 8).u(0, 1);
    bits.u(1, 1).u(5, 3).u(1, 1).u(1, 1).u(1, 8).u(1, 8).u(1, 8);
    bits.u(0, 1).u(0, 1).u(0, 1).u(0, 1).u(1, 1).u(0, 1);
    bits.nal(0x67)
}

fn pps() -> Vec<u8> {
    let mut bits = Bits::default();
    bits.ue(0).ue(0).u(0, 1).u(0, 1).ue(0).ue(0).ue(0).u(0, 1);
    // QP 26, deblocking can be turned off per slice.
    bits.u(0, 2).ue(0).ue(0).ue(0).u(1, 1).u(0, 2);
    bits.nal(0x68)
}

fn pic_timing(structure: u32) -> Vec<u8> {
    let mut message = Bits::default();
    message.u(structure, 4).u(0, 3).u(1, 1);
    let mut bits = Bits::default();
    bits.u(1, 8).u(1, 8);
    bits.0.extend(message.0);
    bits.nal(0x06)
}

/// The sample at `x`, `y` of `plane` in key picture `seed`.
fn sample(seed: u32, plane: u32, x: u32, y: u32) -> u8 {
    u8::try_from((seed * 31 + plane * 67 + x * 5 + y * 3) % 200 + 20).unwrap()
}

/// A key picture of raw macroblocks, or its top (`Some(false)`) or bottom field.
fn key_slice(shape: Shape, seed: u32, field: Option<bool>) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.ue(0).ue(7).ue(0).u(0, 4);
    if shape.interlaced {
        bits.u(u32::from(field.is_some()), 1);
        if let Some(bottom) = field {
            bits.u(u32::from(bottom), 1);
        }
    }
    // idr_pic_id, then no long-term reference, QP delta 0, no deblocking.
    bits.ue(seed % 2).u(0, 2).ue(0).ue(1);
    let line = |y: u32| field.map_or(y, |bottom| y * 2 + u32::from(bottom));
    let rows = if field.is_some() { 1 } else { HEIGHT_MBS };
    for mb in 0..WIDTH_MBS * rows {
        let (mb_x, mb_y) = (mb % WIDTH_MBS, mb / WIDTH_MBS);
        bits.ue(25).align();
        let planes = if shape.monochrome { 1 } else { 3 };
        for plane in 0..planes {
            let size = if plane == 0 { 16 } else { 8 };
            for y in 0..size {
                for x in 0..size {
                    let y = line(mb_y * size + y);
                    bits.u(sample(seed, plane, mb_x * size + x, y).into(), 8);
                }
            }
        }
    }
    bits.nal(0x65)
}

/// A P-picture that repeats the one before.
fn skipped_slice(frame_num: u32) -> Vec<u8> {
    let mut bits = Bits::default();
    // One reference, no reordering, sliding window, no deblocking, all macroblocks skipped.
    bits.ue(0).ue(5).ue(0).u(frame_num, 4).u(0, 1).u(0, 1);
    bits.u(0, 1).ue(0).ue(1).ue(WIDTH_MBS * HEIGHT_MBS);
    bits.nal(0x61)
}

fn annex_b(nals: &[Vec<u8>]) -> Vec<u8> {
    nals.iter()
        .flat_map(|nal| [&[0, 0, 0, 1], &nal[..]].concat())
        .collect()
}

fn length_prefixed(nals: &[Vec<u8>]) -> Vec<u8> {
    nals.iter()
        .flat_map(|nal| [&u32::try_from(nal.len()).unwrap().to_be_bytes(), &nal[..]].concat())
        .collect()
}

fn expected_planes(shape: Shape, seed: u32) -> Vec<Vec<u8>> {
    (0..3)
        .map(|plane| {
            let (width, height) = if plane == 0 { (30, 32) } else { (15, 16) };
            (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .map(|(x, y)| {
                    if shape.monochrome && plane > 0 {
                        128
                    } else {
                        sample(seed, plane, x, y)
                    }
                })
                .collect()
        })
        .collect()
}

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

/// [`key_slice`] as an I field that is not an IDR picture.
fn non_idr_field(shape: Shape, seed: u32, bottom: bool) -> Vec<u8> {
    assert!(shape.interlaced);
    let mut bits = Bits::default();
    bits.ue(0)
        .ue(7)
        .ue(0)
        .u(0, 4)
        .u(1, 1)
        .u(u32::from(bottom), 1);
    bits.u(0, 1).ue(0).ue(1);
    for mb_x in 0..WIDTH_MBS {
        bits.ue(25).align();
        for plane in 0..3 {
            let size = if plane == 0 { 16 } else { 8 };
            for y in 0..size {
                for x in 0..size {
                    let y = y * 2 + u32::from(bottom);
                    bits.u(sample(seed, plane, mb_x * size + x, y).into(), 8);
                }
            }
        }
    }
    bits.nal(0x61)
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
