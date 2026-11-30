//! CELT energy and algebraic pulse quantization.
use super::entropy;
use crate::Result;
use crate::celt::constants::CELT_BINS_2_5MS;
use crate::celt::{CACHE_BITS50, CACHE_INDEX50};
use crate::range::RangeEncoder;

const ONE: i32 = 1 << 16;

/// Signal zero net TF change in every band. Transient packets need a leading
/// toggle to one followed by zeros and a zero selector; omitting these symbols
/// desynchronizes all later entropy stages, even for long-window packets.
pub(super) fn tf_neutral(
    enc: &mut RangeEncoder,
    start: usize,
    lm: usize,
    transient: bool,
    total_bits: usize,
) -> Result<()> {
    tf_neutral_end(enc, start, 21, lm, transient, total_bits)
}

/// Band-limited neutral TF signaling, including wideband redundancy.
pub(super) fn tf_neutral_end(
    enc: &mut RangeEncoder,
    start: usize,
    end: usize,
    lm: usize,
    transient: bool,
    total_bits: usize,
) -> Result<()> {
    let mut logp = if transient { 2 } else { 4 };
    let reserve = lm > 0 && enc.tell() as usize + logp < total_bits;
    let budget = total_bits - usize::from(reserve);
    let mut current = false;
    let mut changed = false;
    for _ in start..end {
        if enc.tell() as usize + logp <= budget {
            enc.ec_enc_bit_logp(current != transient, logp as u32)
                .map_err(entropy)?;
            current = transient;
            changed |= current;
        }
        logp = if transient { 4 } else { 5 };
    }
    // For transient flag=1, table entries [5] and [7] differ at all LM>0.
    // For long blocks with all flags zero they are identical: no selector.
    if reserve && transient && changed {
        enc.ec_enc_bit_logp(false, 1).map_err(entropy)?;
    }
    Ok(())
}

// Binary logarithm with a Q31 mantissa and repeated integer squaring.
fn log2_q16(value: u64) -> i32 {
    if value == 0 {
        return -80 * ONE;
    }
    let exponent = value.ilog2();
    let mut normalized = if exponent > 31 {
        value >> (exponent - 31)
    } else {
        value << (31 - exponent)
    };
    let mut fraction = 0;
    for bit in (0..16).rev() {
        normalized = ((u128::from(normalized) * u128::from(normalized)) >> 31) as u64;
        if normalized >= 1_u64 << 32 {
            normalized >>= 1;
            fraction |= 1 << bit;
        }
    }
    exponent as i32 * ONE + fraction
}

pub(super) fn energies(spectrum: &[Vec<i32>], lm: usize) -> (Vec<i32>, Vec<i32>) {
    let means = [
        103, 100, 92, 85, 81, 77, 72, 70, 78, 75, 73, 71, 78, 74, 69, 72, 70, 74, 76, 71, 60,
    ];
    let mut target = Vec::with_capacity(21 * spectrum.len());
    for channel in spectrum {
        let mut offset = 0;
        for (band, &width) in CELT_BINS_2_5MS.iter().enumerate() {
            let n = usize::from(width) << lm;
            let power = channel[offset..offset + n]
                .iter()
                .map(|&x| (i64::from(x) * i64::from(x)) as u64)
                .sum();
            target.push(
                ((log2_q16(power) - 24 * ONE) / 2 - means[band] * (ONE / 16))
                    .clamp(-28 * ONE, 28 * ONE),
            );
            offset += n;
        }
    }
    let energy = vec![0; target.len()];
    (target, energy)
}

/// Bound coarse-energy residuals when the packet cannot afford unconstrained
/// Laplace symbols. This is the encoder-only safety policy from pinned
/// `quant_coarse_energy_impl`; the decoder's entropy syntax is unchanged.
/// `remaining_bits` is measured before coding this channel/band.
pub(super) fn coarse_energy_budget(
    residual: i32,
    remaining_bits: usize,
    channels: usize,
    band: usize,
    start: usize,
    end: usize,
) -> i32 {
    let available = remaining_bits as i64 - (3 * channels * (end - band)) as i64;
    if band == start || available >= 30 {
        return residual;
    }
    let residual = if available < 24 {
        residual.min(1)
    } else {
        residual
    };
    if available < 16 {
        residual.max(-1)
    } else {
        residual
    }
}

/// Q24 log2-amplitude unit of the decoder's band energies.
const ONE_Q24: i32 = 1 << 24;

/// Decoder band-energy state an inter-predicting CELT encoder mirrors.
///
/// `old` is the decoder's previous final band energy (Q24, `oldBandE`),
/// exactly as the decoder reconstructs it, and `error` libopus's clamped
/// quantization error of that frame (`energyError`). Both start at zero, as in
/// a freshly initialized libopus encoder and decoder.
#[derive(Clone, Debug)]
pub(super) struct EnergyHistory {
    old: [i32; 42],
    error: [i32; 42],
    /// Spreading for frames below ten bytes per channel (libopus: normal).
    pub spread: u8,
}

impl EnergyHistory {
    pub(super) const fn new() -> Self {
        Self {
            old: [0; 42],
            error: [0; 42],
            spread: 2,
        }
    }

    /// libopus's error-feedback bias (`celt_encode_with_ec`): where the
    /// energy is stable (within 2 log2 units of the previous frame), move the
    /// target a quarter of the previous error back, trading fluctuations for a
    /// constant offset. Applied to the Q16 targets of bands `start..end`.
    pub(super) fn bias_targets(
        &self,
        target: &mut [i32],
        channels: usize,
        start: usize,
        end: usize,
    ) {
        for channel in 0..channels {
            for band in start..end {
                let index = channel * 21 + band;
                let x = target[index] << 8;
                if (x - self.old[index]).abs() < 2 * ONE_Q24 {
                    target[index] = (x - mult_q15(8192, self.error[index])) >> 8;
                }
            }
        }
    }

    /// A silence frame: like the decoder, floor the coded bands' energies
    /// (-28 log2 units) and reset the rest, with no error feedback.
    pub(super) fn silence(&mut self, channels: usize, start: usize, end: usize) {
        self.old = [0; 42];
        self.error = [0; 42];
        for channel in 0..channels {
            for band in start..end {
                self.old[channel * 21 + band] = -28 * ONE_Q24;
            }
        }
    }

    /// Adopt the decoder's final energies after the frame: the coarse Q24
    /// values plus the fine/final refinements (exact multiples of 2^-16), with
    /// bands outside `start..end` reset as libopus resets them.
    pub(super) fn commit(
        &mut self,
        coarse: &CoarseEnergy,
        target: &[i32],
        energy: &[i32],
        channels: usize,
        start: usize,
        end: usize,
    ) {
        self.old = [0; 42];
        self.error = [0; 42];
        for channel in 0..channels {
            for band in start..end {
                let index = channel * 21 + band;
                let refined = coarse.q24[index] + ((energy[index] - coarse.q16[index]) << 8);
                self.old[index] = refined;
                self.error[index] =
                    ((target[index] << 8) - refined).clamp(-ONE_Q24 / 2, ONE_Q24 / 2);
            }
        }
    }
}

const fn mult_q15(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 15) as i32
}

/// Coarse band energies as coded: the decoder's Q24 values and the Q16
/// values the encoder's later stages refine.
pub(super) struct CoarseEnergy {
    q24: Vec<i32>,
    q16: Vec<i32>,
}

/// libopus `quant_coarse_energy` for an encoder at complexity 10 without
/// packet loss: code the band energies both intra and inter-predicted from
/// `history`, keeping the pass with fewer clamped residuals (ties: fewer
/// bits). Decays are limited to `max_decay` per frame (an eighth of a log2
/// unit per available byte when more than ten bands are coded). Returns the
/// coarse energies; `energy` receives their Q16 values.
#[allow(clippy::too_many_arguments)] // Entropy stage with band range and budgets.
pub(super) fn coarse_energy(
    enc: &mut RangeEncoder,
    target: &[i32],
    energy: &mut [i32],
    history: &EnergyHistory,
    channels: usize,
    lm: usize,
    start: usize,
    end: usize,
    budget: usize,
) -> Result<CoarseEnergy> {
    let available_bytes = budget / 8;
    let two_pass = enc.tell() as usize + 3 <= budget;
    let max_decay = if end - start > 10 {
        (available_bytes.min(128) as i32) << 21
    } else {
        16 * ONE_Q24
    };
    let intra = if two_pass {
        let mut intra_enc = enc.clone();
        let intra = coarse_pass(
            &mut intra_enc,
            target,
            history,
            (channels, lm, start, end),
            true,
            max_decay,
            budget,
        )?;
        Some((intra_enc, intra))
    } else {
        None
    };
    let inter = coarse_pass(
        enc,
        target,
        history,
        (channels, lm, start, end),
        false,
        max_decay,
        budget,
    )?;
    let chosen = match intra {
        Some((intra_enc, intra))
            if intra.1 < inter.1
                || (intra.1 == inter.1 && enc.tell_frac() > intra_enc.tell_frac()) =>
        {
            *enc = intra_enc;
            intra.0
        }
        _ => inter.0,
    };
    let q16: Vec<i32> = chosen.iter().map(|&value| value >> 8).collect();
    energy.copy_from_slice(&q16);
    Ok(CoarseEnergy { q24: chosen, q16 })
}

/// One `quant_coarse_energy_impl` pass; returns the Q24 energies and the
/// pass's badness (total residual clamping).
fn coarse_pass(
    enc: &mut RangeEncoder,
    target: &[i32],
    history: &EnergyHistory,
    (channels, lm, start, end): (usize, usize, usize, usize),
    intra: bool,
    max_decay: i32,
    budget: usize,
) -> Result<(Vec<i32>, u32)> {
    use crate::celt::constants::{
        ENERGY_ALPHA_INTER, ENERGY_BETA_INTER, ENERGY_BETA_INTRA, ENERGY_PROB_MODEL,
    };
    if enc.tell() as usize + 3 <= budget {
        enc.ec_enc_bit_logp(intra, 3).map_err(entropy)?;
    }
    let (coef, beta) = if intra {
        (0, i32::from(ENERGY_BETA_INTRA))
    } else {
        (
            i32::from(ENERGY_ALPHA_INTER[lm]),
            i32::from(ENERGY_BETA_INTER[lm]),
        )
    };
    let model = &ENERGY_PROB_MODEL[lm][usize::from(intra)];
    let mut energy = vec![0; target.len()];
    let mut prev = [0_i32; 2];
    let mut badness = 0;
    for band in start..end {
        for (channel, prev) in prev.iter_mut().enumerate().take(channels) {
            let index = channel * 21 + band;
            let x = target[index] << 8;
            let previous = history.old[index];
            let old = previous.max(-9 * ONE_Q24);
            let f = x - mult_q15(coef, old) - *prev;
            let mut qi = (f + ONE_Q24 / 2) >> 24;
            let decay_bound = (previous - max_decay).max(-28 * ONE_Q24);
            if qi < 0 && x < decay_bound {
                qi = (qi + ((decay_bound - x) >> 24)).min(0);
            }
            let wanted = qi;
            let remaining = budget.saturating_sub(enc.tell() as usize);
            qi = coarse_energy_budget(qi, remaining, channels, band, start, end);
            if remaining >= 15 {
                laplace(
                    enc,
                    &mut qi,
                    u32::from(model[2 * band]) << 7,
                    u32::from(model[2 * band + 1]) << 6,
                )?;
            } else if remaining >= 2 {
                qi = qi.clamp(-1, 1);
                enc.ec_enc_icdf(((2 * qi) ^ -i32::from(qi < 0)) as usize, &[2, 1, 0], 2)
                    .map_err(entropy)?;
            } else if remaining >= 1 {
                qi = qi.clamp(-1, 0);
                enc.ec_enc_bit_logp(qi != 0, 1).map_err(entropy)?;
            } else {
                qi = -1;
            }
            badness += wanted.abs_diff(qi);
            let q = qi * ONE_Q24;
            energy[index] = (mult_q15(coef, old) + *prev + q).clamp(-28 * ONE_Q24, 28 * ONE_Q24);
            *prev += q - mult_q15(beta, q);
        }
    }
    Ok((energy, badness))
}

pub(super) fn laplace(
    enc: &mut RangeEncoder,
    value: &mut i32,
    mut fs: u32,
    decay: u32,
) -> Result<()> {
    let mut low = 0;
    if *value != 0 {
        let negative = *value < 0;
        let val = value.unsigned_abs();
        low = fs;
        fs = ((32768 - 32 - fs) * (16384 - decay)) >> 15;
        let mut i = 1;
        while fs > 0 && i < val {
            fs *= 2;
            low += fs + 2;
            fs = (fs * decay) >> 15;
            i += 1;
        }
        if fs == 0 {
            let max = (32768 - low).midpoint(u32::from(negative));
            let delta = (val - i).min(max - 1);
            low += 2 * delta + u32::from(!negative);
            fs = 1.min(32768 - low);
            *value = (i + delta) as i32 * if negative { -1 } else { 1 };
        } else {
            fs += 1;
            if !negative {
                low += fs;
            }
        }
    }
    enc.ec_encode_bin(low, low + fs, 15).map_err(entropy)
}

pub(super) fn fine_energy(
    enc: &mut RangeEncoder,
    target: &[i32],
    energy: &mut [i32],
    fine: &[u8; 21],
    channels: usize,
) -> Result<()> {
    for (band, &bits) in fine.iter().enumerate() {
        if bits == 0 {
            continue;
        }
        let scale = 1_u32 << bits;
        for channel in 0..channels {
            let i = channel * 21 + band;
            let q = ((i64::from(target[i] - energy[i] + ONE / 2) * i64::from(scale)) >> 16)
                .clamp(0, i64::from(scale - 1)) as u32;
            enc.ec_enc_bits(q, u32::from(bits)).map_err(entropy)?;
            energy[i] += ((2 * q + 1) as i32 * ONE) / (2 * scale as i32) - ONE / 2;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // Entropy stage with explicit band range and packet budget.
pub(super) fn final_energy(
    enc: &mut RangeEncoder,
    target: &[i32],
    energy: &mut [i32],
    fine: &[u8; 21],
    priority: &[u8; 21],
    channels: usize,
    total: usize,
    start: usize,
) -> Result<()> {
    final_energy_end(
        enc, target, energy, fine, priority, channels, total, start, 21,
    )
}

/// Band-limited final-energy refinement; excluded bands consume no raw bits.
#[allow(clippy::too_many_arguments)]
pub(super) fn final_energy_end(
    enc: &mut RangeEncoder,
    target: &[i32],
    energy: &mut [i32],
    fine: &[u8; 21],
    priority: &[u8; 21],
    channels: usize,
    total: usize,
    start: usize,
    end: usize,
) -> Result<()> {
    for pass in 0..2 {
        for band in start..end {
            if fine[band] >= 8
                || priority[band] != pass
                || total.saturating_sub(enc.tell() as usize) < channels
            {
                continue;
            }
            for channel in 0..channels {
                let i = channel * 21 + band;
                let q = u32::from(target[i] >= energy[i]);
                enc.ec_enc_bits(q, 1).map_err(entropy)?;
                energy[i] += (2 * q as i32 - 1) * (ONE >> (fine[band] + 2));
            }
        }
    }
    Ok(())
}

const fn frac(a: i32, b: i32) -> i32 {
    (16384 + a * b) >> 15
}
fn cos(x: i32) -> i32 {
    let x2 = ((4096 + x * x) >> 13) as i16;
    let x = i32::from(x2);
    i32::from((32767 - x + frac(x, -7651 + frac(x, 8277 + frac(x, -626)))) as i16).wrapping_add(1)
}
#[allow(clippy::many_single_char_names)] // Q15 trigonometric notation.
const fn logtan(s: i32, c: i32) -> i32 {
    let ls = 32 - s.leading_zeros();
    let lc = 32 - c.leading_zeros();
    let s = s << (15 - ls);
    let c = c << (15 - lc);
    (ls as i32 - lc as i32) * 2048 + frac(s, frac(s, -2597) + 7932) - frac(c, frac(c, -2597) + 7932)
}

/// Joint mid/side stereo shape coding, matching `quant_band_stereo` in the
/// pinned reference. Input channels are normalized independently before the
/// orthogonal split; energy is carried separately by CELT energy quantization.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn stereo_band(
    enc: &mut RangeEncoder,
    left: &[i32],
    right: &[i32],
    mut bits: i32,
    band_index: usize,
    lm: i32,
    remaining: &mut i32,
    blocks: usize,
    spread: u8,
) -> Result<()> {
    let n = left.len();
    if n == 1 {
        partition(enc, left, bits, band_index, lm, remaining, spread)?;
        return partition(enc, right, bits, band_index, lm, remaining, spread);
    }
    let normalize = |input: &[i32]| {
        let power = input
            .iter()
            .map(|&x| (i128::from(x) * i128::from(x)) as u128)
            .sum::<u128>();
        let norm = power.isqrt().max(1) as i128;
        input
            .iter()
            .map(|&x| (i128::from(x) * (1 << 20) / norm) as i32)
            .collect::<Vec<_>>()
    };
    let left = normalize(left);
    let right = normalize(right);
    let mid: Vec<_> = left.iter().zip(&right).map(|(&l, &r)| l + r).collect();
    let side: Vec<_> = left.iter().zip(&right).map(|(&l, &r)| r - l).collect();
    let logn = [
        0, 0, 0, 0, 0, 0, 0, 0, 8, 8, 8, 8, 16, 16, 16, 21, 21, 24, 29, 34, 36,
    ];
    let pulse_cap = logn[band_index] + lm * 8;
    let offset = (pulse_cap >> 1) - if n == 2 { 16 } else { 4 };
    let dimension = 2 * n as i32 - 1 - i32::from(n == 2);
    let qb = ((bits + dimension * offset) / dimension)
        .min(bits - pulse_cap - 32)
        .min(64);
    let qn = if qb < 4 {
        1
    } else {
        let exp = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
        ((exp[(qb & 7) as usize] >> (14 - (qb >> 3))) + 1) >> 1 << 1
    };
    let power = |x: &[i32]| {
        x.iter()
            .map(|&v| i128::from(v) * i128::from(v))
            .sum::<i128>()
    };
    let mid_power = power(&mid);
    let side_power = power(&side);
    let before = enc.tell_frac() as i32;
    let theta = if qn == 1 {
        // The qn=1 stereo syntax is intensity plus optional inversion.
        return intensity_band(
            enc, &left, &right, bits, band_index, lm, remaining, blocks, spread,
        );
    } else {
        let symbol = (0..=qn)
            .min_by_key(|&q| {
                let phase = q * 32768 / qn;
                let c = i128::from(crate::celt::fixed_point::celt_cos_norm(phase));
                let s = i128::from(crate::celt::fixed_point::celt_cos_norm(32768 - phase));
                (side_power * c * c - mid_power * s * s).abs()
            })
            .unwrap_or(0);
        if n > 2 {
            let halfway = qn / 2;
            let total = 3 * (halfway + 1) + halfway;
            let low = if symbol <= halfway {
                3 * symbol
            } else {
                symbol - 1 - halfway + 3 * (halfway + 1)
            };
            let width = if symbol <= halfway { 3 } else { 1 };
            enc.ec_encode(low as u32, (low + width) as u32, total as u32)
                .map_err(entropy)?;
        } else {
            enc.ec_enc_uint(symbol as u32, (qn + 1) as u32)
                .map_err(entropy)?;
        }
        symbol * 16384 / qn
    };
    let cost = enc.tell_frac() as i32 - before;
    bits -= cost;
    *remaining -= cost;
    if n == 2 {
        let side_bits = i32::from(theta != 0 && theta != 16384) * 8;
        if side_bits != 0 {
            let primary = if theta > 8192 { &side } else { &mid };
            let other = if theta > 8192 { &mid } else { &side };
            let inverse = i64::from(primary[0]) * i64::from(other[1])
                - i64::from(primary[1]) * i64::from(other[0])
                < 0;
            enc.ec_enc_bits(u32::from(inverse), 1).map_err(entropy)?;
            *remaining -= 8;
        }
        return band(
            enc,
            if theta > 8192 { &side } else { &mid },
            bits - side_bits,
            band_index,
            lm,
            remaining,
            blocks,
            spread,
        );
    }
    let delta = if theta == 0 {
        -16384
    } else if theta == 16384 {
        16384
    } else {
        frac((n as i32 - 1) << 7, logtan(cos(16384 - theta), cos(theta)))
    };
    let mut mid_bits = ((bits - delta) / 2).clamp(0, bits);
    let mut side_bits = bits - mid_bits;
    let prior = *remaining;
    if mid_bits >= side_bits {
        band(
            enc, &mid, mid_bits, band_index, lm, remaining, blocks, spread,
        )?;
        let rebalance = mid_bits - (prior - *remaining);
        if rebalance > 24 && theta != 0 {
            side_bits += rebalance - 24;
        }
        band(
            enc, &side, side_bits, band_index, lm, remaining, blocks, spread,
        )
    } else {
        band(
            enc, &side, side_bits, band_index, lm, remaining, blocks, spread,
        )?;
        let rebalance = side_bits - (prior - *remaining);
        if rebalance > 24 && theta != 16384 {
            mid_bits += rebalance - 24;
        }
        band(
            enc, &mid, mid_bits, band_index, lm, remaining, blocks, spread,
        )
    }
}

/// Encode a shared high-band stereo shape, retaining an inversion flag for
/// anti-correlated stereo. Call only at/above the signaled intensity boundary.
#[allow(clippy::too_many_arguments)]
pub(super) fn intensity_band(
    enc: &mut RangeEncoder,
    left: &[i32],
    right: &[i32],
    mut bits: i32,
    band_index: usize,
    lm: i32,
    remaining: &mut i32,
    blocks: usize,
    spread: u8,
) -> Result<()> {
    // The one-dimensional stereo case has two independent sign bits, even
    // above the intensity boundary (quant_band_n1 in the pinned reference).
    if left.len() == 1 {
        partition(enc, left, bits, band_index, lm, remaining, spread)?;
        return partition(enc, right, bits, band_index, lm, remaining, spread);
    }
    let dot: i128 = left
        .iter()
        .zip(right)
        .map(|(&l, &r)| i128::from(l) * i128::from(r))
        .sum();
    let mut inverse = dot < 0;
    if bits > 16 && *remaining > 16 {
        let before = enc.tell_frac() as i32;
        enc.ec_enc_bit_logp(inverse, 2).map_err(entropy)?;
        let cost = enc.tell_frac() as i32 - before;
        bits -= cost;
        *remaining -= cost;
    } else {
        inverse = false;
    }
    let shape: Vec<_> = left
        .iter()
        .zip(right)
        .map(|(&l, &r)| {
            i64::from(l).midpoint(if inverse { -i64::from(r) } else { i64::from(r) }) as i32
        })
        .collect();
    band(enc, &shape, bits, band_index, lm, remaining, blocks, spread)
}

/// Recursively split overlarge pulse codebooks, quantize their angle, and emit
/// a signed integer pyramid index for each leaf.
#[allow(clippy::too_many_lines, clippy::many_single_char_names)] // Recursive RFC N/K/theta notation.
pub(super) fn partition(
    enc: &mut RangeEncoder,
    x: &[i32],
    bits: i32,
    band: usize,
    lm: i32,
    remaining: &mut i32,
    spread: u8,
) -> Result<()> {
    partition_blocks(enc, x, bits, band, lm, remaining, 1, spread)
}

/// Quantize a band in frequency-major short-block order. TF changes must be
/// zero, `spread` must be the signaled spreading (pulses are searched in the
/// rotated domain the decoder reconstructs), and `blocks` must match the
/// transient LM.
#[allow(clippy::too_many_arguments)]
pub(super) fn band(
    enc: &mut RangeEncoder,
    x: &[i32],
    bits: i32,
    band: usize,
    lm: i32,
    remaining: &mut i32,
    blocks: usize,
    spread: u8,
) -> Result<()> {
    if blocks == 1 {
        return partition(enc, x, bits, band, lm, remaining, spread);
    }
    let width = x.len() / blocks;
    let ordered: Vec<_> = (0..blocks)
        .flat_map(|block| (0..width).map(move |bin| x[bin * blocks + block]))
        .collect();
    partition_blocks(enc, &ordered, bits, band, lm, remaining, blocks, spread)
}

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::many_single_char_names
)]
fn partition_blocks(
    enc: &mut RangeEncoder,
    x: &[i32],
    mut bits: i32,
    band: usize,
    mut lm: i32,
    remaining: &mut i32,
    blocks: usize,
    spread: u8,
) -> Result<()> {
    let n = x.len();
    if n == 1 {
        if *remaining >= 8 {
            enc.ec_enc_bits(u32::from(x[0] < 0), 1).map_err(entropy)?;
            *remaining -= 8;
        }
        return Ok(());
    }
    let index = CACHE_INDEX50[((lm + 1) * 21) as usize + band] as usize;
    let cache = &CACHE_BITS50[index..];
    if lm != -1 && bits > i32::from(cache[usize::from(cache[0])]) + 12 && n > 2 {
        let half = n / 2;
        lm -= 1;
        let logn = [
            0, 0, 0, 0, 0, 0, 0, 0, 8, 8, 8, 8, 16, 16, 16, 21, 21, 24, 29, 34, 36,
        ];
        let pulse_cap = logn[band] + lm * 8;
        let offset = (pulse_cap >> 1) - 4;
        let dim = 2 * half as i32 - 1;
        let qb = ((bits + dim * offset) / dim)
            .min(bits - pulse_cap - 32)
            .min(64);
        let qn = if qb < 4 {
            1
        } else {
            let exp = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
            ((exp[(qb & 7) as usize] >> (14 - (qb >> 3))) + 1) >> 1 << 1
        };
        let a = x[..half]
            .iter()
            .map(|&v| i128::from(v) * i128::from(v))
            .sum::<i128>();
        let b = x[half..]
            .iter()
            .map(|&v| i128::from(v) * i128::from(v))
            .sum::<i128>();
        let mut symbol = if qn == 1 {
            0
        } else {
            // Compare squared tan(theta) against the power ratio. All angle
            // decisions use integer cosine coefficients, including endpoints.
            (0..=qn)
                .min_by_key(|&q| {
                    let phase = q * 32768 / qn;
                    let c = i128::from(crate::celt::fixed_point::celt_cos_norm(phase));
                    let s = i128::from(crate::celt::fixed_point::celt_cos_norm(32768 - phase));
                    (b * c * c - a * s * s).abs()
                })
                .unwrap_or(0)
        };
        if blocks > 1 && symbol > 0 && symbol < qn {
            // Pinned compute_theta's avoid_split_noise: a temporal half with
            // less than one shape's worth of allocation must not receive
            // nonzero theta energy only to be synthesized as folding noise.
            let theta = symbol * 16384 / qn;
            let delta = frac(
                (half as i32 - 1) << 7,
                logtan(cos(16384 - theta), cos(theta)),
            );
            if delta > bits {
                symbol = qn;
            } else if delta < -bits {
                symbol = 0;
            }
        }
        let before = enc.tell_frac() as i32;
        if qn > 1 && blocks > 1 {
            enc.ec_enc_uint(symbol as u32, (qn + 1) as u32)
                .map_err(entropy)?;
        } else if qn > 1 {
            let total = ((qn >> 1) + 1) * ((qn >> 1) + 1);
            let mut cumulative = 0;
            for candidate in 0..=qn {
                let weight = if candidate <= qn / 2 {
                    candidate + 1
                } else {
                    qn + 1 - candidate
                };
                if candidate == symbol {
                    enc.ec_encode(
                        cumulative as u32,
                        (cumulative + weight) as u32,
                        total as u32,
                    )
                    .map_err(entropy)?;
                    break;
                }
                cumulative += weight;
            }
        }
        let theta = symbol * 16384 / qn;
        let cost = enc.tell_frac() as i32 - before;
        bits -= cost;
        let mut delta = if theta == 0 {
            -16384
        } else if theta == 16384 {
            16384
        } else {
            frac(
                (half as i32 - 1) << 7,
                logtan(cos(16384 - theta), cos(theta)),
            )
        };
        if blocks > 1 && theta != 0 && theta != 16384 {
            if theta > 8192 {
                delta -= delta >> (4 - lm);
            } else {
                delta = 0.min(delta + ((half as i32 * 8) >> (5 - lm)));
            }
        }
        let next_blocks = blocks.div_ceil(2);
        let mut mbits = (bits - delta) / 2;
        mbits = mbits.clamp(0, bits);
        let mut sbits = bits - mbits;
        *remaining -= cost;
        let prior = *remaining;
        if mbits >= sbits {
            partition_blocks(
                enc,
                &x[..half],
                mbits,
                band,
                lm,
                remaining,
                next_blocks,
                spread,
            )?;
            let rebalance = mbits - (prior - *remaining);
            if rebalance > 24 && theta != 0 {
                sbits += rebalance - 24;
            }
            partition_blocks(
                enc,
                &x[half..],
                sbits,
                band,
                lm,
                remaining,
                next_blocks,
                spread,
            )?;
        } else {
            partition_blocks(
                enc,
                &x[half..],
                sbits,
                band,
                lm,
                remaining,
                next_blocks,
                spread,
            )?;
            let rebalance = sbits - (prior - *remaining);
            if rebalance > 24 && theta != 16384 {
                mbits += rebalance - 24;
            }
            partition_blocks(
                enc,
                &x[..half],
                mbits,
                band,
                lm,
                remaining,
                next_blocks,
                spread,
            )?;
        }
        return Ok(());
    }
    let target = bits - 1;
    let mut lo = 0;
    let mut hi = usize::from(cache[0]);
    for _ in 0..6 {
        let mid = (lo + hi).div_ceil(2);
        if i32::from(cache[mid]) >= target {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let mut q = if target - if lo == 0 { -1 } else { i32::from(cache[lo]) }
        <= i32::from(cache[hi]) - target
    {
        lo
    } else {
        hi
    };
    let cost = |q: usize| if q == 0 { 0 } else { i32::from(cache[q]) + 1 };
    *remaining -= cost(q);
    while *remaining < 0 && q > 0 {
        *remaining += cost(q);
        q -= 1;
        *remaining -= cost(q);
    }
    if q == 0 {
        return Ok(());
    }
    let k = if q < 8 {
        q
    } else {
        (8 + (q & 7)) << ((q >> 3) - 1)
    };
    let rotated = crate::celt::spread_rotation(n, k, blocks, spread)
        .map(|rotation| rotate(x, blocks, rotation));
    let pulses = search(rotated.as_deref().unwrap_or(x), k);
    let (index, total) = rank(&pulses, k);
    enc.ec_enc_uint(index, total).map_err(|error| {
        crate::Error::Unsupported(format!(
            "PVQ n={n} k={k} index={index} total={total}: {error}"
        ))
    })
}

/// libopus `exp_rotation` in the forward (encoder) direction, inverse to the
/// decoder's spreading, so the pulse search sees the shape the decoder's
/// rotated codebook reconstructs.
#[allow(clippy::many_single_char_names)]
fn rotate(x: &[i32], blocks: usize, (c, s, stride2): (i16, i16, usize)) -> Vec<i32> {
    fn once(x: &mut [f64], stride: usize, c: f64, s: f64) {
        let len = x.len();
        let mut step = |i: usize| {
            let (a, b) = (x[i], x[i + stride]);
            x[i + stride] = c.mul_add(b, s * a);
            x[i] = c.mul_add(a, -s * b);
        };
        for i in 0..len - stride {
            step(i);
        }
        if len > 2 * stride {
            for i in (0..len - 2 * stride).rev() {
                step(i);
            }
        }
    }
    let (c, s) = (f64::from(c) / 32768.0, f64::from(s) / 32768.0);
    let mut y: Vec<f64> = x.iter().map(|&v| f64::from(v)).collect();
    let len = y.len() / blocks;
    for block in y.chunks_exact_mut(len) {
        once(block, 1, c, -s);
        if stride2 != 0 {
            once(block, stride2, s, -c);
        }
    }
    y.into_iter()
        .map(|v| v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32)
        .collect()
}

#[allow(clippy::many_single_char_names)] // Integer normalized-correlation pulse search.
fn search(x: &[i32], k: usize) -> Vec<i32> {
    let mut y = vec![0_i32; x.len()];
    let mut dot = 0_i128;
    let mut norm = 0_i128;
    for _ in 0..k {
        let mut best = 0;
        let mut best_num = -1;
        let mut best_den = 1;
        for (j, &value) in x.iter().enumerate() {
            let d = dot + i128::from(value.abs());
            let e = norm + 2 * i128::from(y[j].abs()) + 1;
            if d * d * best_den > best_num * e {
                best = j;
                best_num = d * d;
                best_den = e;
            }
        }
        norm += 2 * i128::from(y[best].abs()) + 1;
        dot += i128::from(x[best].abs());
        y[best] += if x[best] < 0 { -1 } else { 1 };
    }
    y
}

// Reverse the RFC signed-pyramid unranking recurrence. The complete V table is
// bounded by the pulse cache to fit the 32-bit entropy coder at each leaf.
#[allow(clippy::many_single_char_names)] // RFC pyramid dimensions N and pulse count K.
fn rank(pulses: &[i32], k: usize) -> (u32, u32) {
    let n = pulses.len();
    let mut v = vec![vec![0_u32; k + 1]; n + 1];
    v[0][0] = 1;
    for i in 1..=n {
        v[i][0] = 1;
        for j in 1..=k {
            v[i][j] = v[i - 1][j]
                .saturating_add(v[i][j - 1])
                .saturating_add(v[i - 1][j - 1]);
        }
    }
    let mut remaining = k;
    let mut offsets = Vec::with_capacity(n);
    for (j, &pulse) in pulses.iter().enumerate() {
        let dims = n - j;
        let mut p = if dims > 1 {
            v[dims - 1][remaining].midpoint(v[dims][remaining])
        } else {
            v[dims][remaining] / 2
        };
        let sign = if pulse < 0 { p } else { 0 };
        if dims > 1 {
            p = p.saturating_sub(v[dims - 1][remaining]);
        }
        for _ in 0..pulse.unsigned_abs() {
            remaining -= 1;
            if dims > 1 {
                p = p.saturating_sub(v[dims - 1][remaining]);
            }
        }
        offsets.push(sign + if dims == 1 { 0 } else { p });
    }
    (offsets.iter().sum(), v[n][k])
}

#[cfg(test)]
mod tests {
    use super::{coarse_energy_budget, stereo_band, tf_neutral};
    use crate::range::{RangeDecoder, RangeEncoder};

    #[test]
    fn joint_identical_and_antiphase_choose_theta_endpoints() {
        for inverse in [false, true] {
            let left = [10000, -5000, 8000, 3000, -9000, 7000, 4000, -1000];
            let right = left.map(|x| if inverse { -x } else { x });
            let mut encoder = RangeEncoder::new(128).unwrap();
            let mut remaining = 8000;
            stereo_band(
                &mut encoder,
                &left,
                &right,
                1024,
                0,
                3,
                &mut remaining,
                1,
                0,
            )
            .unwrap();
            // qn=256 at this budget and dimension. Its stereo step PDF has
            // mass 3 on symbols 0..128 and mass 1 on 129..256.
            let packet = encoder.finish().unwrap();
            let mut decoder = RangeDecoder::new(&packet).unwrap();
            let total = 3 * 129 + 128;
            let cumulative = decoder.ec_decode(total).unwrap();
            if inverse {
                assert_eq!(cumulative, total - 1);
            } else {
                assert!(cumulative < 3);
            }
        }
    }

    #[test]
    fn coarse_energy_low_budget_policy_matches_pinned_thresholds() {
        assert_eq!(coarse_energy_budget(8, 0, 1, 0, 0, 21), 8);
        assert_eq!(coarse_energy_budget(8, 40, 1, 20, 0, 21), 8);
        assert_eq!(coarse_energy_budget(8, 26, 1, 20, 0, 21), 1);
        assert_eq!(coarse_energy_budget(-8, 26, 1, 20, 0, 21), -8);
        assert_eq!(coarse_energy_budget(-8, 18, 1, 20, 0, 21), -1);
        assert_eq!(coarse_energy_budget(8, 0, 2, 20, 0, 21), 1);
        assert_eq!(coarse_energy_budget(-8, 0, 2, 20, 0, 21), -1);
    }

    #[test]
    fn neutral_tf_symbols_match_reference_state_machine() {
        for lm in 0..=3 {
            for transient in [false, true] {
                if lm == 0 && transient {
                    continue;
                }
                for start in [0, 17] {
                    let mut encoder = RangeEncoder::new(64).unwrap();
                    tf_neutral(&mut encoder, start, lm, transient, 512).unwrap();
                    encoder.ec_enc_uint(13, 19).unwrap();
                    let packet = encoder.finish().unwrap();
                    let mut decoder = RangeDecoder::new(&packet).unwrap();
                    let mut current = false;
                    for band in start..21 {
                        let logp = if band == start {
                            if transient { 2 } else { 4 }
                        } else if transient {
                            4
                        } else {
                            5
                        };
                        current ^= decoder.ec_dec_bit_logp(logp).unwrap();
                        assert_eq!(current, transient);
                    }
                    if transient {
                        assert!(!decoder.ec_dec_bit_logp(1).unwrap());
                    }
                    assert_eq!(decoder.ec_dec_uint(19).unwrap(), 13);
                }
            }
        }
    }
}
