//! Which bits the mantissas get: the parametric bit allocation of clause 6.2, in the
//! integers it is defined in.

use moosicbox_audio_pipeline::Result;

use crate::{
    corrupt,
    tables::{
        BAND_EDGES, BAND_OF_BIN, BANDS, BINS, HEARING_THRESHOLD, HYBRID_POINTERS, LOG_ADDITION,
        POINTERS,
    },
};

/// The parameters all channels share.
#[derive(Debug, Clone, Copy, Default)]
pub struct Parameters {
    pub slow_decay: i32,
    pub fast_decay: i32,
    pub slow_gain: i32,
    pub db_per_bit: i32,
    pub floor: i32,
}

/// The encoder's corrections of a channel's masking curve: the first band, the number of
/// bands, and what is added to them.
#[derive(Debug, Clone, Copy)]
pub struct Delta {
    segments: [(usize, usize, i32); 8],
    count: usize,
}

impl Delta {
    /// No corrections.
    pub const NONE: Self = Self {
        segments: [(0, 0, 0); 8],
        count: 0,
    };

    /// Adds a segment that starts `offset` bands after the last one's end, from its codes.
    pub fn push(&mut self, offset: usize, length: usize, code: i32) -> Result<()> {
        let start = self.end() + offset;
        if start + length > BANDS || self.count == self.segments.len() {
            return Err(corrupt("a delta bit allocation beyond the last band"));
        }
        let change = if code >= 4 { code - 3 } else { code - 4 };
        self.segments[self.count] = (start, length, change << 7);
        self.count += 1;
        Ok(())
    }

    fn end(&self) -> usize {
        let last = self.segments[..self.count].last();
        last.map_or(0, |(start, length, _)| start + length)
    }
}

/// One channel's spectrum and parameters.
#[derive(Debug, Clone, Copy)]
pub struct Channel<'a> {
    pub parameters: Parameters,
    /// `fscod`.
    pub rate_code: usize,
    pub exponents: &'a [u8; BINS],
    /// The first bin coded.
    pub start: usize,
    /// The first bin not coded.
    pub end: usize,
    pub fast_gain: i32,
    pub snr_offset: i32,
    /// The fast and the slow leak of the coupling channel, `None` for the others.
    pub leaks: Option<(i32, i32)>,
    pub delta: &'a Delta,
    /// Whether the pointers are those of the adaptive hybrid transform.
    pub hybrid: bool,
}

impl Channel<'_> {
    /// Computes the bit allocation pointers of bins `start..end`; the others are not touched.
    pub fn allocate(&self, pointers: &mut [u8; BINS]) {
        if self.start >= self.end {
            return;
        }
        let first = BAND_OF_BIN[self.start];
        let last = BAND_OF_BIN[self.end - 1];
        let mut density = [0; BINS];
        for (density, exponent) in density.iter_mut().zip(self.exponents) {
            *density = 3_072 - (i32::from(*exponent) << 7);
        }

        // The density of every band.
        let bins =
            |band: usize| self.start.max(BAND_EDGES[band])..self.end.min(BAND_EDGES[band + 1]);
        let mut bands = [0; BANDS];
        for band in first..=last {
            let (loudest, others) = density[bins(band)].split_first().unwrap_or((&0, &[]));
            bands[band] = others.iter().fold(*loudest, |a, b| log_add(a, *b));
        }

        let mut mask = self.excitation(&bands, first, last);
        for band in first..=last {
            let below = self.parameters.db_per_bit - bands[band];
            if below > 0 {
                mask[band] += below >> 2;
            }
            mask[band] = mask[band].max(HEARING_THRESHOLD[self.rate_code][band]);
        }
        for (start, length, change) in &self.delta.segments[..self.delta.count] {
            for mask in &mut mask[*start..start + length] {
                *mask += change;
            }
        }

        let table = if self.hybrid {
            &HYBRID_POINTERS
        } else {
            &POINTERS
        };
        let floor = self.parameters.floor;
        for band in first..=last {
            let mask = ((mask[band] - self.snr_offset - floor).max(0) & 0x1fe0) + floor;
            for bin in bins(band) {
                let distance = ((density[bin] - mask) >> 5).clamp(0, 63);
                pointers[bin] = table[usize::try_from(distance).unwrap_or(0)];
            }
        }
    }

    /// The excitation of bands `first..=last` (clause 6.2.2.4).
    fn excitation(&self, bands: &[i32; BANDS], first: usize, last: usize) -> [i32; BANDS] {
        let Parameters {
            slow_decay,
            fast_decay,
            slow_gain,
            ..
        } = self.parameters;
        let mut excitation = [0; BANDS];
        let (mut fast, mut slow) = self.leaks.unwrap_or_default();
        let mut band = first;
        if self.leaks.is_none() {
            // The LFE channel ends in band 6, which has no next band to compare with.
            let next = |band: usize| (last != 6 || band != 6).then(|| bands[band + 1]);
            let mut low = 0;
            let compensate = |low: i32, band: usize| {
                next(band).map_or(low, |next| low_compensation(low, bands[band], next, band))
            };
            // Up to the first band that is no louder than the next, nothing leaks.
            loop {
                low = compensate(low, band);
                fast = bands[band] - self.fast_gain;
                slow = bands[band] - slow_gain;
                excitation[band] = fast - low;
                band += 1;
                let rises = band > 2 && next(band - 1).is_some_and(|next| bands[band - 1] <= next);
                if band == 7 || rises {
                    break;
                }
            }
            while band <= last.min(21) {
                low = compensate(low, band);
                fast = (fast - fast_decay).max(bands[band] - self.fast_gain);
                slow = (slow - slow_decay).max(bands[band] - slow_gain);
                excitation[band] = (fast - low).max(slow);
                band += 1;
            }
        }
        for band in band..=last {
            fast = (fast - fast_decay).max(bands[band] - self.fast_gain);
            slow = (slow - slow_decay).max(bands[band] - slow_gain);
            excitation[band] = fast.max(slow);
        }
        excitation
    }
}

fn log_add(a: i32, b: i32) -> i32 {
    let half = usize::try_from(a.abs_diff(b) >> 1).unwrap_or(255);
    a.max(b) + LOG_ADDITION[half.min(255)]
}

/// How much less the low bands mask where the spectrum rises steeply.
fn low_compensation(low: i32, density: i32, next: i32, band: usize) -> i32 {
    if band >= 20 {
        (low - 128).max(0)
    } else if density + 256 == next {
        if band < 7 { 384 } else { 320 }
    } else if density > next {
        (low - 64).max(0)
    } else {
        low
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const PARAMETERS: Parameters = Parameters {
        slow_decay: 0x13,
        fast_decay: 0x53,
        slow_gain: 0x4d8,
        db_per_bit: 0x900,
        floor: 0x1f0,
    };

    fn allocate(exponents: &[u8; BINS], end: usize, snr_offset: i32, delta: &Delta) -> Vec<u8> {
        let mut pointers = [0; BINS];
        Channel {
            parameters: PARAMETERS,
            rate_code: 0,
            exponents,
            start: 0,
            end,
            fast_gain: 0x280,
            snr_offset,
            leaks: None,
            delta,
            hybrid: false,
        }
        .allocate(&mut pointers);
        pointers.to_vec()
    }

    #[test]
    fn louder_bins_and_higher_offsets_get_more_bits() {
        let mut exponents = [12; BINS];
        exponents[40] = 2;
        let base = allocate(&exponents, BINS, 0, &Delta::NONE);
        assert!(base[40] > base[90]);
        let more = allocate(&exponents, BINS, 240, &Delta::NONE);
        assert!(more.iter().zip(&base).all(|(more, base)| more >= base));
        assert!(more.iter().zip(&base).any(|(more, base)| more > base));
        // Nothing past the end.
        let short = allocate(&exponents, 73, 240, &Delta::NONE);
        assert!(short[73..].iter().all(|pointer| *pointer == 0));
    }

    #[test]
    fn deltas_change_only_their_bands() {
        let exponents = [6; BINS];
        let base = allocate(&exponents, BINS, 100, &Delta::NONE);
        let mut delta = Delta::NONE;
        // 12 dB down in bands 30 and 31, 24 dB up in band 34.
        delta.push(30, 2, 2).unwrap();
        delta.push(2, 1, 7).unwrap();
        let changed = allocate(&exponents, BINS, 100, &delta);
        for (bin, (changed, base)) in changed.iter().zip(&base).enumerate() {
            match BAND_OF_BIN[bin] {
                30 | 31 => assert!(changed > base, "{bin}"),
                34 => assert!(changed < base, "{bin}"),
                _ => assert_eq!(changed, base, "{bin}"),
            }
        }
        assert!(delta.push(10, 6, 0).is_err());
        delta.push(0, 15, 0).unwrap();
        assert!(delta.push(0, 1, 0).is_err());
    }

    #[test]
    fn a_silent_channel_gets_nothing() {
        let pointers = allocate(&[24; BINS], BINS, 0, &Delta::NONE);
        assert!(pointers.iter().all(|pointer| *pointer == 0));
    }
}
