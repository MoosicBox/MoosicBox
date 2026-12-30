//! Spectral extension (clause E.2.6): the top of a channel's spectrum made from what is below
//! it, blended with noise and brought to the level the original had.

use moosicbox_audio_pipeline::Result;

use crate::{
    bits::BitReader,
    corrupt,
    mantissas::Dither,
    syncframe::{FULL, power_of_half},
    transform::BLOCK,
};

/// Sub-bands (table E.2.11), the first bin, and the width.
const SUB_BANDS: usize = 17;
const START: usize = 25;
const WIDTH: usize = 12;

/// Which sub-bands go with the one before them, unless the stream says so (table E.1.10).
const JOINED: [bool; SUB_BANDS] = {
    let mut joined = [false; SUB_BANDS];
    let mut sub_band = 8;
    while sub_band < SUB_BANDS {
        joined[sub_band] = true;
        sub_band += 2;
    }
    joined
};

/// The first bin of `sub_band`.
const fn bin(sub_band: usize) -> usize {
    START + sub_band * WIDTH
}

/// Which channels are extended, from where to where.
#[derive(Debug, Clone, Copy)]
pub struct Extension {
    pub channels: [bool; FULL],
    /// The first bin that is copied.
    source: usize,
    /// The first bin that is made, and the first one after that is not.
    pub start: usize,
    end: usize,
    /// The bins of every band.
    widths: [usize; SUB_BANDS],
    band_count: usize,
}

/// How one channel's bands are made.
#[derive(Debug, Clone, Copy)]
pub struct Coordinates {
    /// The parts of noise and of the copy, and the level, by band.
    noise: [f64; SUB_BANDS],
    copy: [f64; SUB_BANDS],
    level: [f64; SUB_BANDS],
}

/// The bands of the last strategy, which the next one can use again.
#[derive(Debug, Clone, Copy)]
pub struct Structure([bool; SUB_BANDS]);

impl Structure {
    pub const fn new() -> Self {
        Self(JOINED)
    }
}

impl Extension {
    /// Reads which of `count` channels are extended and how. `mono` is for a lone channel,
    /// which has no flag.
    pub fn read(
        bits: &mut BitReader<'_>,
        count: usize,
        mono: bool,
        structure: &mut Structure,
    ) -> Result<Self> {
        let mut channels = [mono, false, false, false, false];
        if !mono {
            for channel in &mut channels[..count] {
                *channel = bits.flag()?;
            }
        }
        let source = bits.index(2)?;
        let begin_code = bits.index(3)?;
        let end_code = bits.index(3)?;
        let first = if begin_code < 6 {
            begin_code + 2
        } else {
            begin_code * 2 - 3
        };
        let end = if end_code < 3 {
            end_code + 5
        } else {
            end_code * 2 + 3
        };
        if first >= end || source >= first {
            return Err(corrupt("spectral extension without bands"));
        }
        if bits.flag()? {
            for joined in &mut structure.0[first + 1..end] {
                *joined = bits.flag()?;
            }
        }
        let mut widths = [0; SUB_BANDS];
        let mut band = 0;
        for (index, joined) in structure.0[first..end].iter().enumerate() {
            band += usize::from(index > 0 && !joined);
            widths[band] += WIDTH;
        }
        Ok(Self {
            channels,
            source: bin(source),
            start: bin(first),
            end: bin(end),
            widths,
            band_count: band + 1,
        })
    }

    fn widths(&self) -> &[usize] {
        &self.widths[..self.band_count]
    }

    /// Reads one channel's coordinates.
    #[allow(clippy::cast_precision_loss)] // small numbers
    pub fn read_coordinates(&self, bits: &mut BitReader<'_>) -> Result<Coordinates> {
        let blend = bits.index(5)? as f64 / 32.0;
        let shared = 3 * bits.read(2)?;
        let mut coordinates = Coordinates {
            noise: [0.0; SUB_BANDS],
            copy: [0.0; SUB_BANDS],
            level: [0.0; SUB_BANDS],
        };
        let mut start = self.start;
        for (band, width) in self.widths().iter().enumerate() {
            // More noise towards the top.
            let middle = (*width as f64).mul_add(0.5, start as f64);
            let noise = (middle / self.end as f64 - blend).clamp(0.0, 1.0);
            coordinates.noise[band] = noise.sqrt();
            coordinates.copy[band] = (1.0 - noise).sqrt();
            let (exponent, mantissa) = (bits.read(4)?, bits.read(2)?);
            let mantissa = if exponent == 15 {
                f64::from(mantissa) / 4.0
            } else {
                f64::from(mantissa + 4) / 8.0
            };
            coordinates.level[band] = 32.0 * mantissa * power_of_half(exponent + shared);
            start += width;
        }
        Ok(coordinates)
    }

    /// Makes the top of the spectrum `bins`. `attenuation` is the code of a notch where the
    /// copied pieces meet.
    #[allow(clippy::cast_precision_loss)] // small numbers
    pub fn extend(
        &self,
        bins: &mut [f64; BLOCK],
        coordinates: &Coordinates,
        attenuation: Option<usize>,
        dither: &mut Dither,
    ) {
        let mut source = self.source;
        let mut target = self.start;
        let mut wrapped = [false; SUB_BANDS];
        wrapped[0] = true;
        for (band, width) in self.widths().iter().enumerate() {
            if source + width > self.start {
                source = self.source;
                wrapped[band] = true;
            }
            for _ in 0..*width {
                if source == self.start {
                    source = self.source;
                }
                bins[target] = bins[source];
                source += 1;
                target += 1;
            }
        }

        // The levels are measured before the notches.
        let mut levels = [0.0; SUB_BANDS];
        let mut start = self.start;
        for (level, width) in levels.iter_mut().zip(self.widths()) {
            let power: f64 = bins[start..start + width].iter().map(|x| x * x).sum();
            *level = (power / *width as f64).sqrt();
            start += width;
        }
        if let Some(code) = attenuation {
            let mut start = self.start;
            for (wrapped, width) in wrapped.iter().zip(self.widths()) {
                if *wrapped {
                    for (bin, step) in bins[start - 2..].iter_mut().zip([1, 2, 3, 2, 1]) {
                        *bin *= attenuated(code, step);
                    }
                }
                start += width;
            }
        }

        let mut start = self.start;
        for (band, width) in self.widths().iter().enumerate() {
            let noise = levels[band] * coordinates.noise[band];
            for bin in &mut bins[start..start + width] {
                let blend = bin.mul_add(coordinates.copy[band], dither.unit() * noise);
                *bin = blend * coordinates.level[band];
            }
            start += width;
        }
    }
}

/// Table E.2.12: every step of a notch is 1/15 of an octave times the code and one.
#[allow(clippy::cast_precision_loss)] // small numbers
fn attenuated(code: usize, step: usize) -> f64 {
    ((step * (code + 1)) as f64 / -15.0).exp2()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sub-bands 3 to 6 as two bands, copied from sub-bands 1 and 2.
    fn extension() -> Extension {
        let mut structure = Structure::new();
        // One channel's flag, spxstrtf 1, spxbegf 1, spxendf 2, a structure: 1 0 1
        let data = [0b1010_0101, 0b0110_1000];
        let mut bits = BitReader::new(&data);
        Extension::read(&mut bits, 1, false, &mut structure).unwrap()
    }

    #[test]
    fn the_table_of_notches_is_the_standards() {
        for (code, values) in [
            (0, [0.954_841_604, 0.911_722_489, 0.870_550_563]),
            (9, [0.629_960_525, 0.396_850_263, 0.25]),
            (31, [0.227_930_622, 0.051_952_369, 0.011_841_536]),
        ] {
            for (step, value) in (1..).zip(values) {
                assert!((attenuated(code, step) - value).abs() < 1e-9);
            }
        }
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn copies_wrap_and_have_notches_where_they_do() {
        let extension = extension();
        assert_eq!(
            (extension.source, extension.start, extension.end),
            (37, 61, 109)
        );
        assert_eq!(extension.widths(), [24, 24]);
        let coordinates = Coordinates {
            noise: [0.0; SUB_BANDS],
            copy: [1.0; SUB_BANDS],
            level: [2.0; SUB_BANDS],
        };
        let source: [f64; BLOCK] = std::array::from_fn(|bin| (bin + 1) as f64);
        for attenuation in [None, Some(14)] {
            let mut bins = source;
            extension.extend(&mut bins, &coordinates, attenuation, &mut Dither::new());
            for bin in 0..BLOCK {
                let mut expected = match bin {
                    61..109 => 2.0 * source[37 + (bin - 61) % 24],
                    _ => source[bin],
                };
                if attenuation.is_some() {
                    let near = [61_usize, 85]
                        .map(|start| start.abs_diff(bin))
                        .into_iter()
                        .min();
                    expected *= [0.125, 0.25, 0.5].get(near.unwrap()).unwrap_or(&1.0);
                }
                assert!((bins[bin] - expected).abs() < 1e-9, "{bin}: {}", bins[bin]);
            }
        }
    }

    #[test]
    fn noise_has_the_level_of_what_it_stands_for() {
        let extension = extension();
        // No copy at all, and half of each.
        for copy in [0.0, 0.5_f64] {
            let coordinates = Coordinates {
                noise: [(1.0 - copy).sqrt(); SUB_BANDS],
                copy: [copy.sqrt(); SUB_BANDS],
                level: [1.0; SUB_BANDS],
            };
            let mut dither = Dither::new();
            let mut power = 0.0;
            for _ in 0..200 {
                let mut bins = [0.1; BLOCK];
                extension.extend(&mut bins, &coordinates, None, &mut dither);
                power += bins[61..109].iter().map(|x| x * x).sum::<f64>();
            }
            let level = (power / 200.0 / 48.0).sqrt();
            assert!((level - 0.1).abs() < 0.003, "{level}");
        }
    }

    #[test]
    fn extensions_without_bands_or_a_source_are_corrupt() {
        let read = |source: u8, begin: u8, end: u8| {
            let data = [source << 6 | begin << 3 | end, 0];
            let mut structure = Structure::new();
            Extension::read(&mut BitReader::new(&data), 1, true, &mut structure).is_ok()
        };
        assert!(read(0, 0, 0));
        assert!(!read(2, 0, 0));
        assert!(!read(0, 3, 0));
        assert!(read(3, 7, 7));
        assert!(!read(3, 7, 3));
    }
}
