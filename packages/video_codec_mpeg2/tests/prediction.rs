//! Every motion compensation mode, in pictures built by hand, against a model that computes the
//! standard's formulas one sample at a time.

mod common;

use common::{Bits, Kind, Picture, Random, Sequence, Slice, Structure};
use moosicbox_video_codec_mpeg2::{DecodedFrame, DecoderOptions, Mpeg2Decoder};
use pretty_assertions::assert_eq;

const MB_WIDTH: usize = 4;
/// Macroblock rows of a frame; fields have half.
const MB_HEIGHT: usize = 4;

#[derive(Clone, PartialEq, Eq)]
struct Image([Vec<u8>; 3]);

impl Image {
    fn of(frame: &DecodedFrame) -> Self {
        assert_eq!(frame.damaged_macroblocks, 0);
        Self([0, 1, 2].map(|plane| frame.rows(plane).flatten().copied().collect()))
    }

    /// The size of `plane`, by its chroma shift.
    const fn size(shift: usize) -> (i32, i32) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        (
            ((MB_WIDTH * 16) >> shift) as i32,
            ((MB_HEIGHT * 16) >> shift) as i32,
        )
    }

    /// The offset of a sample; `field` picks the lines of one parity.
    fn at(shift: usize, field: Option<i32>, x: i32, y: i32) -> usize {
        let (width, height) = Self::size(shift);
        let height = if field.is_some() { height / 2 } else { height };
        let (x, y) = (x.clamp(0, width - 1), y.clamp(0, height - 1));
        let line = field.map_or(y, |parity| y * 2 + parity);
        usize::try_from(line * width + x).unwrap()
    }

    /// The interpolated sample at `x`, `y` in half samples (7.6.4).
    fn interpolated(&self, plane: usize, field: Option<i32>, x: i32, y: i32) -> i32 {
        let sample = |x, y| i32::from(self.0[plane][Self::at(plane.min(1), field, x, y)]);
        let (left, top) = (x.div_euclid(2), y.div_euclid(2));
        let (right, below) = (left + (x & 1), top + (y & 1));
        (sample(left, top) + sample(right, top) + sample(left, below) + sample(right, below) + 2)
            / 4
    }
}

type Vector = (i32, i32);

/// One source of a prediction: the reference, its field, and the vector.
type Term<'a> = (&'a Image, Option<i32>, Vector);

/// Predicts the 16 luma columns of macroblock column `column` and `height` lines from `line` on
/// (lines of field `to`, if set) as the mean of `terms`.
fn model(
    image: &mut Image,
    to: Option<i32>,
    column: i32,
    line: i32,
    height: i32,
    terms: &[Term<'_>],
) {
    for (plane, samples) in image.0.iter_mut().enumerate() {
        let shift = plane.min(1);
        for y in line >> shift..(line + height) >> shift {
            for x in (column * 16) >> shift..((column + 1) * 16) >> shift {
                let sum: i32 = terms
                    .iter()
                    .map(|(reference, from, (dx, dy))| {
                        // `/` rounds toward zero, as the standard halves chroma vectors.
                        let (dx, dy) = if plane == 0 {
                            (*dx, *dy)
                        } else {
                            (dx / 2, dy / 2)
                        };
                        reference.interpolated(plane, *from, x * 2 + dx, y * 2 + dy)
                    })
                    .sum();
                let count = i32::try_from(terms.len()).unwrap();
                samples[Image::at(shift, to, x, y)] =
                    u8::try_from((sum + count - 1) / count).unwrap();
            }
        }
    }
}

/// An intra frame as two field pictures of random flat blocks.
fn textured(random: &mut Random, temporal_reference: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    for structure in [Structure::Top, Structure::Bottom] {
        bytes.extend(Picture::new(Kind::I, structure, temporal_reference).bytes());
        for row in 0..2 {
            let mut slice = Slice::new(row);
            for _ in 0..MB_WIDTH {
                let blocks = [0; 6].map(|_| u8::try_from(16 + random.below(220)).unwrap());
                slice.intra(Kind::I, None, blocks);
            }
            bytes.extend(slice.bytes());
        }
    }
    bytes
}

/// A picture whose every slice holds the same four macroblocks, written by `macroblock` from
/// their index. The third is skipped.
fn moving(picture: Picture, rows: u8, macroblock: &dyn Fn(&mut Slice, usize)) -> Vec<u8> {
    let mut bytes = picture.bytes();
    for row in 0..rows {
        let mut slice = Slice::new(row);
        for (index, increment) in [(0, "1"), (1, "1"), (3, "011")] {
            slice.bits.code(increment);
            macroblock(&mut slice, index);
        }
        bytes.extend(slice.bytes());
    }
    bytes
}

fn decode(stream: &[Vec<u8>]) -> Vec<Image> {
    let mut outputs = [1, 3].map(|threads| {
        let mut decoder = Mpeg2Decoder::with_options(DecoderOptions {
            threads,
            ..DecoderOptions::default()
        });
        decoder.send(&Sequence::new(64, 64).bytes(), None).unwrap();
        for unit in stream {
            decoder.send(unit, None).unwrap();
        }
        decoder.flush();
        std::iter::from_fn(|| decoder.receive())
            .map(|frame| Image::of(&frame))
            .collect::<Vec<_>>()
    });
    assert!(outputs[0] == outputs[1], "threads change the output");
    std::mem::take(&mut outputs[0])
}

#[track_caller]
fn assert_same(got: &Image, want: &Image) {
    for plane in 0..3 {
        let width = 64 >> plane.min(1);
        let wrong = got.0[plane]
            .iter()
            .zip(&want.0[plane])
            .position(|(got, want)| got != want);
        assert_eq!(
            wrong.map(|at| (plane, at % width, at / width)),
            None,
            "first wrong sample (plane, x, y)"
        );
    }
}

const VECTORS: [Vector; 6] = [(0, 0), (3, -5), (-7, 6), (10, 15), (-1, -1), (-16, 13)];

/// The vector macroblock `index` uses: the first codes `vector`, the second a zero difference
/// from it, and after the skipped one predictors are back at zero.
const fn vector_of(index: i32, vector: Vector) -> Vector {
    if index < 2 { vector } else { (0, 0) }
}

/// Writes a vector's differences for macroblock `index`.
fn put_vector(slice: &mut Slice, index: usize, vector: Vector, differential: Option<Vector>) {
    let difference = if index == 0 { vector } else { (0, 0) };
    let dual = |bits: &mut Bits, value: i32| {
        bits.code(match value {
            0 => "0",
            1 => "10",
            _ => "11",
        });
    };
    slice.motion(difference.0);
    if let Some(differential) = differential {
        dual(&mut slice.bits, differential.0);
    }
    slice.motion(difference.1);
    if let Some(differential) = differential {
        dual(&mut slice.bits, differential.1);
    }
}

#[test]
fn frame_vectors_in_frame_pictures() {
    for vector in VECTORS {
        let mut random = Random(7);
        let output = decode(&[
            textured(&mut random, 0),
            moving(
                Picture::new(Kind::P, Structure::Frame, 1),
                4,
                &|slice, index| {
                    slice.bits.code("001").code("10");
                    put_vector(slice, index, vector, None);
                },
            ),
        ]);
        let reference = &output[0];
        let mut want = reference.clone();
        for (row, column) in grid(4) {
            let vector = vector_of(column, vector);
            model(
                &mut want,
                None,
                column,
                row * 16,
                16,
                &[(reference, None, vector)],
            );
        }
        assert_same(&output[1], &want);
    }
}

fn grid(rows: i32) -> impl Iterator<Item = (i32, i32)> {
    (0..rows).flat_map(|row| (0..4).map(move |column| (row, column)))
}

#[test]
fn field_vectors_in_frame_pictures() {
    for (i, first) in VECTORS.into_iter().enumerate() {
        let second = VECTORS[(i + 2) % VECTORS.len()];
        for (from_top, from_bottom) in [(0, 1), (1, 0), (1, 1)] {
            let mut random = Random(9);
            let output = decode(&[
                textured(&mut random, 0),
                moving(
                    Picture::new(Kind::P, Structure::Frame, 1),
                    4,
                    &|slice, index| {
                        slice.bits.code("001").code("01");
                        slice.bits.put(from_top, 1);
                        put_vector(slice, index, first, None);
                        slice.bits.put(from_bottom, 1);
                        put_vector(slice, index, second, None);
                    },
                ),
            ]);
            let reference = &output[0];
            let mut want = reference.clone();
            for (row, column) in grid(4).filter(|&(_, column)| column != 2) {
                for (to, from, vector) in [(0, from_top, first), (1, from_bottom, second)] {
                    let from = Some(from.cast_signed());
                    let terms = [(reference, from, vector_of(column, vector))];
                    model(&mut want, Some(to), column, row * 8, 8, &terms);
                }
            }
            assert_same(&output[1], &want);
        }
    }
}

/// The dual-prime vector to the opposite field, `distance` periods away (7.6.3.6).
fn dual_prime(vector: Vector, distance: i32, to: i32, differential: Vector) -> Vector {
    // `//` divides to the nearest integer, halves away from zero.
    let half = |v: i32| (v * distance + v.signum()) / 2;
    let offset = if to == 0 { -1 } else { 1 };
    (
        half(vector.0) + differential.0,
        half(vector.1) + offset + differential.1,
    )
}

#[test]
fn dual_prime_in_frame_pictures() {
    for vector in VECTORS {
        for (differential, top_field_first) in [
            ((0, 0), true),
            ((1, -1), false),
            ((-1, 1), true),
            ((1, 1), false),
        ] {
            let mut random = Random(11);
            let picture = Picture {
                top_field_first,
                ..Picture::new(Kind::P, Structure::Frame, 1)
            };
            let output = decode(&[
                textured(&mut random, 0),
                moving(picture, 4, &|slice, index| {
                    slice.bits.code("001").code("11");
                    put_vector(slice, index, vector, Some(differential));
                }),
            ]);
            let reference = &output[0];
            let mut want = reference.clone();
            for (row, column) in grid(4).filter(|&(_, column)| column != 2) {
                let vector = vector_of(column, vector);
                for to in 0..2 {
                    let distance = if (to == 0) == top_field_first { 1 } else { 3 };
                    let other = dual_prime(vector, distance, to, differential);
                    let terms = [
                        (reference, Some(to), vector),
                        (reference, Some(1 - to), other),
                    ];
                    model(&mut want, Some(to), column, row * 8, 8, &terms);
                }
            }
            assert_same(&output[1], &want);
        }
    }
}

/// How a macroblock of a field picture is predicted.
#[derive(Clone, Copy, Debug)]
enum FieldMotion {
    /// One vector from the field of this parity.
    Whole(i32, Vector),
    /// Upper and lower half.
    Split([(i32, Vector); 2]),
    DualPrime(Vector, Vector),
}

/// Decodes a P frame of two fields, the first of parity `first`, and checks both.
fn check_field_pictures(first: i32, motion: FieldMotion) {
    let write = |slice: &mut Slice, index: usize| {
        slice.bits.code("001");
        match motion {
            FieldMotion::Whole(from, vector) => {
                slice.bits.code("01").put(from.cast_unsigned(), 1);
                put_vector(slice, index, vector, None);
            }
            FieldMotion::Split(halves) => {
                slice.bits.code("10");
                for (from, vector) in halves {
                    slice.bits.put(from.cast_unsigned(), 1);
                    put_vector(slice, index, vector, None);
                }
            }
            FieldMotion::DualPrime(vector, differential) => {
                slice.bits.code("11");
                put_vector(slice, index, vector, Some(differential));
            }
        }
    };
    let structure = |parity| {
        if parity == 0 {
            Structure::Top
        } else {
            Structure::Bottom
        }
    };
    let mut random = Random(13);
    let output = decode(&[
        textured(&mut random, 0),
        moving(Picture::new(Kind::P, structure(first), 1), 2, &write),
        moving(Picture::new(Kind::P, structure(1 - first), 1), 2, &write),
    ]);

    let before = &output[0];
    let mut want = before.clone();
    for to in [first, 1 - first] {
        // The second field sees the first one of its own frame, and its own parity of the
        // frame before.
        let after_first = want.clone();
        let reference = |from: i32| {
            if to != first && from == first {
                &after_first
            } else {
                before
            }
        };
        for (row, column) in grid(2) {
            let line = row * 16;
            if column == 2 {
                let terms = [(reference(to), Some(to), (0, 0))];
                model(&mut want, Some(to), column, line, 16, &terms);
                continue;
            }
            match motion {
                FieldMotion::Whole(from, vector) => {
                    let terms = [(reference(from), Some(from), vector_of(column, vector))];
                    model(&mut want, Some(to), column, line, 16, &terms);
                }
                FieldMotion::Split(halves) => {
                    for ((from, vector), line) in halves.into_iter().zip([line, line + 8]) {
                        let terms = [(reference(from), Some(from), vector_of(column, vector))];
                        model(&mut want, Some(to), column, line, 8, &terms);
                    }
                }
                FieldMotion::DualPrime(vector, differential) => {
                    let vector = vector_of(column, vector);
                    let other = dual_prime(vector, 1, to, differential);
                    let terms = [
                        (reference(to), Some(to), vector),
                        (reference(1 - to), Some(1 - to), other),
                    ];
                    model(&mut want, Some(to), column, line, 16, &terms);
                }
            }
        }
    }
    assert_same(&output[1], &want);
}

#[test]
fn field_pictures() {
    for first in 0..2 {
        for (i, vector) in VECTORS.into_iter().enumerate() {
            let other = VECTORS[(i + 1) % VECTORS.len()];
            for from in 0..2 {
                check_field_pictures(first, FieldMotion::Whole(from, vector));
                let halves = [(from, vector), (1 - from, other)];
                check_field_pictures(first, FieldMotion::Split(halves));
            }
            for differential in [(0, 0), (1, -1), (-1, 1)] {
                check_field_pictures(first, FieldMotion::DualPrime(vector, differential));
            }
        }
    }
}

#[test]
fn bidirectional_frame_pictures_and_their_skipped_macroblocks() {
    for (i, forward) in VECTORS.into_iter().enumerate() {
        let backward = VECTORS[(i + 3) % VECTORS.len()];
        // Bidirectional, backward, forward.
        for (kind, has_forward, has_backward) in [
            ("10", true, true),
            ("010", false, true),
            ("0010", true, false),
        ] {
            let mut random = Random(17);
            let output = decode(&[
                textured(&mut random, 0),
                textured(&mut random, 2),
                moving(
                    Picture::new(Kind::B, Structure::Frame, 1),
                    4,
                    &|slice, index| {
                        slice.bits.code(kind).code("10");
                        if has_forward {
                            put_vector(slice, index, forward, None);
                        }
                        if has_backward {
                            put_vector(slice, index, backward, None);
                        }
                    },
                ),
            ]);
            // Display order puts the B picture between its references.
            let (before, after) = (&output[0], &output[2]);
            let mut terms = Vec::new();
            if has_forward {
                terms.push((before, None, forward));
            }
            if has_backward {
                terms.push((after, None, backward));
            }
            let mut want = before.clone();
            for (row, column) in grid(4) {
                // The skipped macroblock and the one after repeat the vectors.
                model(&mut want, None, column, row * 16, 16, &terms);
            }
            assert_same(&output[1], &want);
        }
    }
}
