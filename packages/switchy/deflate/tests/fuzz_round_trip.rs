//! Fuzz-style compression round trips: many seeded inputs mixing literals, short and long
//! repeats (some right at the 32 KiB window edge), runs and noise, past several window
//! slides, written in random pieces at every level, then decoded by switchy_deflate and by
//! flate2 (miniz_oxide).
#![allow(clippy::unwrap_used)]

use std::io::Read as _;

use switchy_deflate::{Deflater, Format, Level, decompress};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> usize {
        (self.next() % n) as usize
    }
}

/// An input of about `len` bytes built from random pieces.
fn input(rng: &mut Rng, len: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(len + 300);
    while data.len() < len {
        match rng.below(6) {
            // Noise.
            0 => {
                for _ in 0..rng.below(200) {
                    data.push(rng.next() as u8);
                }
            }
            // A run of one byte.
            1 => {
                let byte = rng.next() as u8;
                data.extend(std::iter::repeat_n(byte, rng.below(600)));
            }
            // A repeat from nearby or from far back, possibly overlapping itself.
            2 | 3 if !data.is_empty() => {
                let distance = if rng.below(4) == 0 {
                    // Around the largest distance DEFLATE can express.
                    (32_768 - 4 + rng.below(9)).min(data.len())
                } else {
                    1 + rng.below(data.len().min(4096) as u64)
                };
                let start = data.len() - distance.max(1);
                for i in 0..3 + rng.below(300) {
                    data.push(data[start + i]);
                }
            }
            // Small values, as filtered image rows have.
            4 => {
                for _ in 0..rng.below(400) {
                    data.push((rng.below(7) as u8).wrapping_sub(3));
                }
            }
            // Text-like bytes.
            _ => {
                for _ in 0..rng.below(300) {
                    data.push(b"etaoin shrdlu"[rng.below(13)]);
                }
            }
        }
    }
    data.truncate(len);
    data
}

fn flate2_decode(format: Format, stream: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    match format {
        Format::Raw => flate2::read::DeflateDecoder::new(stream).read_to_end(&mut out),
        Format::Zlib | Format::ZlibOrRaw => {
            flate2::read::ZlibDecoder::new(stream).read_to_end(&mut out)
        }
        Format::Gzip => flate2::read::GzDecoder::new(stream).read_to_end(&mut out),
    }
    .unwrap();
    out
}

#[test]
fn seeded_inputs_round_trip_at_every_level_in_random_pieces() {
    let mut rng = Rng(0x5eed_1951_dead_beef);
    let levels = [
        Level::Store,
        Level::RunLength,
        Level::Fast,
        Level::Balanced,
        Level::Best,
    ];
    for case in 0..40 {
        // Mostly small inputs; some cross several 32 KiB window slides.
        let len = if case % 8 == 0 {
            100_000 + rng.below(150_000)
        } else {
            rng.below(5_000)
        };
        let data = input(&mut rng, len);
        let level = levels[case % levels.len()];
        let format = [Format::Raw, Format::Zlib, Format::Gzip][case % 3];
        let mut deflater = Deflater::new(format, level);
        let mut stream = Vec::new();
        let mut rest = data.as_slice();
        while !rest.is_empty() {
            let piece = (1 + rng.below(70_000)).min(rest.len());
            deflater.write(&rest[..piece], &mut stream);
            rest = &rest[piece..];
        }
        deflater.finish(&mut stream);
        let context = format!("case {case}: {level:?} {format:?} {} bytes", data.len());
        assert_eq!(
            decompress(format, &stream, data.len()).unwrap(),
            data,
            "{context}"
        );
        assert_eq!(flate2_decode(format, &stream), data, "{context}");
    }
}
