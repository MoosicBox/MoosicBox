//! Energy quantization, encoder side (`celt/quant_bands.c`), with
//! `celt/laplace.c`'s `ec_laplace_encode`.

use super::macros::{
    DB_SHIFT, gconst, mac16_16, mult16_16_q15, mult16_32_q15, pshr32, shl32, vshr32,
};
use super::mathops::celt_log2_db;
use super::tables::{
    BETA_COEF, BETA_INTRA, E_PROB_MODEL, EMEANS, NB_EBANDS, PRED_COEF, SMALL_ENERGY_ICDF,
};
use crate::range::RangeEncoder;

const MAX_FINE_BITS: i32 = 8;
const LAPLACE_MINP: u32 = 1;
const LAPLACE_NMIN: u32 = 16;

fn ec_laplace_get_freq1(fs0: u32, decay: i32) -> u32 {
    let ft = 32768 - LAPLACE_MINP * (2 * LAPLACE_NMIN) - fs0;
    ((ft as i32 * (16384 - decay)) >> 15) as u32
}

/// `ec_laplace_encode`.
fn ec_laplace_encode(enc: &mut RangeEncoder, value: &mut i32, fs: u32, decay: i32) {
    let mut fl = 0_u32;
    let mut fs = fs;
    let mut val = *value;
    if val != 0 {
        let s = -i32::from(val < 0);
        val = (val + s) ^ s;
        fl = fs;
        fs = ec_laplace_get_freq1(fs, decay);
        let mut i = 1;
        while fs > 0 && i < val {
            fs *= 2;
            fl += fs + 2 * LAPLACE_MINP;
            fs = ((fs as i32 * decay) >> 15) as u32;
            i += 1;
        }
        if fs == 0 {
            let mut ndi_max = (32768 - fl + LAPLACE_MINP - 1) as i32;
            ndi_max = (ndi_max - s) >> 1;
            let di = (val - i).min(ndi_max - 1);
            fl = (fl as i32 + (2 * di + 1 + s) * LAPLACE_MINP as i32) as u32;
            fs = LAPLACE_MINP.min(32768 - fl);
            *value = (i + di + s) ^ s;
        } else {
            fs += LAPLACE_MINP;
            fl += fs & !(s as u32);
        }
    }
    let _ = enc.ec_encode_bin(fl, fl + fs, 15);
}

/// `amp2Log2`.
pub(super) fn amp2log2(
    eff_end: usize,
    end: usize,
    band_e: &[i32],
    band_log_e: &mut [i32],
    c: usize,
) {
    for ch in 0..c {
        for i in 0..eff_end {
            band_log_e[i + ch * NB_EBANDS] = celt_log2_db(band_e[i + ch * NB_EBANDS])
                - shl32(i32::from(EMEANS[i]), DB_SHIFT - 4)
                + gconst(2.0);
        }
        for i in eff_end..end {
            band_log_e[ch * NB_EBANDS + i] = -gconst(14.0);
        }
    }
}

fn loss_distortion(
    e_bands: &[i32],
    old_e_bands: &[i32],
    start: usize,
    end: usize,
    c: usize,
) -> i32 {
    let mut dist = 0_i32;
    for ch in 0..c {
        for i in start..end {
            let d = pshr32(
                e_bands[i + ch * NB_EBANDS].wrapping_sub(old_e_bands[i + ch * NB_EBANDS]),
                DB_SHIFT - 7,
            );
            dist = mac16_16(dist, d, d);
        }
    }
    200.min(dist >> 14)
}

#[allow(clippy::too_many_arguments)]
fn quant_coarse_energy_impl(
    start: usize,
    end: usize,
    e_bands: &[i32],
    old_e_bands: &mut [i32],
    budget: i32,
    tell: i32,
    prob_model: &[u8; 42],
    error: &mut [i32],
    enc: &mut RangeEncoder,
    c: usize,
    lm: usize,
    intra: bool,
    max_decay: i32,
    lfe: bool,
) -> i32 {
    let mut badness = 0;
    let mut prev = [0_i32; 2];
    if tell + 3 <= budget {
        let _ = enc.ec_enc_bit_logp(intra, 3);
    }
    let (coef, beta) = if intra {
        (0, BETA_INTRA)
    } else {
        (PRED_COEF[lm], BETA_COEF[lm])
    };
    for i in start..end {
        for ch in 0..c {
            let idx = i + ch * NB_EBANDS;
            let x = e_bands[idx];
            let old_e = (-gconst(9.0)).max(old_e_bands[idx]);
            let f = x
                .wrapping_sub(mult16_32_q15(coef, old_e))
                .wrapping_sub(prev[ch]);
            let mut qi = f.wrapping_add(super::macros::qconst32(0.5, DB_SHIFT)) >> DB_SHIFT;
            let decay_bound = (-gconst(28.0)).max(old_e_bands[idx].wrapping_sub(max_decay));
            if qi < 0 && x < decay_bound {
                qi += decay_bound.wrapping_sub(x) >> DB_SHIFT;
                if qi > 0 {
                    qi = 0;
                }
            }
            let qi0 = qi;
            let tell = enc.tell() as i32;
            let bits_left = budget - tell - 3 * c as i32 * (end as i32 - i as i32);
            if i != start && bits_left < 30 {
                if bits_left < 24 {
                    qi = qi.min(1);
                }
                if bits_left < 16 {
                    qi = qi.max(-1);
                }
            }
            if lfe && i >= 2 {
                qi = qi.min(0);
            }
            if budget - tell >= 15 {
                let pi = 2 * i.min(20);
                ec_laplace_encode(
                    enc,
                    &mut qi,
                    u32::from(prob_model[pi]) << 7,
                    i32::from(prob_model[pi + 1]) << 6,
                );
            } else if budget - tell >= 2 {
                qi = (-1).max(qi.min(1));
                let _ = enc.ec_enc_icdf(
                    ((2 * qi) ^ -i32::from(qi < 0)) as usize,
                    &SMALL_ENERGY_ICDF,
                    2,
                );
            } else if budget - tell >= 1 {
                qi = qi.min(0);
                let _ = enc.ec_enc_bit_logp(qi != 0, 1);
            } else {
                qi = -1;
            }
            error[idx] = f.wrapping_sub(shl32(qi, DB_SHIFT));
            badness += (qi0 - qi).abs();
            let q = shl32(qi, DB_SHIFT);
            let mut tmp = mult16_32_q15(coef, old_e)
                .wrapping_add(prev[ch])
                .wrapping_add(q);
            tmp = (-gconst(28.0)).max(tmp);
            old_e_bands[idx] = tmp;
            prev[ch] = prev[ch]
                .wrapping_add(q)
                .wrapping_sub(mult16_32_q15(beta, q));
        }
    }
    if lfe { 0 } else { badness }
}

/// `quant_coarse_energy`.
#[allow(clippy::too_many_arguments)]
pub(super) fn quant_coarse_energy(
    start: usize,
    end: usize,
    eff_end: usize,
    e_bands: &[i32],
    old_e_bands: &mut [i32],
    budget: u32,
    error: &mut [i32],
    enc: &mut RangeEncoder,
    c: usize,
    lm: usize,
    nb_available_bytes: i32,
    force_intra: bool,
    delayed_intra: &mut i32,
    mut two_pass: bool,
    loss_rate: i32,
    lfe: bool,
) {
    let mut intra = force_intra
        || (!two_pass
            && *delayed_intra > 2 * c as i32 * (end as i32 - start as i32)
            && nb_available_bytes > (end as i32 - start as i32) * c as i32);
    let intra_bias = (budget
        .wrapping_mul(*delayed_intra as u32)
        .wrapping_mul(loss_rate as u32)
        / (c as u32 * 512)) as i32;
    let new_distortion = loss_distortion(e_bands, old_e_bands, start, eff_end, c);
    let tell = enc.tell() as u32;
    if tell + 3 > budget {
        two_pass = false;
        intra = false;
    }
    let mut max_decay = gconst(16.0);
    if end - start > 10 {
        max_decay = shl32(
            (max_decay >> (DB_SHIFT - 3)).min(nb_available_bytes),
            DB_SHIFT - 3,
        );
    }
    if lfe {
        max_decay = gconst(3.0);
    }
    let enc_start_state = enc.clone();
    let mut old_e_bands_intra = old_e_bands[..c * NB_EBANDS].to_vec();
    let mut error_intra = vec![0_i32; c * NB_EBANDS];
    let mut badness1 = 0;
    let budget_i = budget as i32;
    let tell_i = tell as i32;
    if two_pass || intra {
        badness1 = quant_coarse_energy_impl(
            start,
            end,
            e_bands,
            &mut old_e_bands_intra,
            budget_i,
            tell_i,
            &E_PROB_MODEL[lm][1],
            &mut error_intra,
            enc,
            c,
            lm,
            true,
            max_decay,
            lfe,
        );
    }
    if intra {
        old_e_bands[..c * NB_EBANDS].copy_from_slice(&old_e_bands_intra);
        error[..c * NB_EBANDS].copy_from_slice(&error_intra);
    } else {
        let tell_intra = enc.tell_frac() as i32;
        let enc_intra_state = enc.clone();
        *enc = enc_start_state;
        let badness2 = quant_coarse_energy_impl(
            start,
            end,
            e_bands,
            old_e_bands,
            budget_i,
            tell_i,
            &E_PROB_MODEL[lm][0],
            error,
            enc,
            c,
            lm,
            false,
            max_decay,
            lfe,
        );
        if two_pass
            && (badness1 < badness2
                || (badness1 == badness2 && enc.tell_frac() as i32 + intra_bias > tell_intra))
        {
            *enc = enc_intra_state;
            old_e_bands[..c * NB_EBANDS].copy_from_slice(&old_e_bands_intra);
            error[..c * NB_EBANDS].copy_from_slice(&error_intra);
            intra = true;
        }
    }
    if intra {
        *delayed_intra = new_distortion;
    } else {
        *delayed_intra = mult16_32_q15(mult16_16_q15(PRED_COEF[lm], PRED_COEF[lm]), *delayed_intra)
            .wrapping_add(new_distortion);
    }
}

/// `quant_fine_energy`.
pub(super) fn quant_fine_energy(
    start: usize,
    end: usize,
    old_e_bands: &mut [i32],
    error: &mut [i32],
    fine_quant: &[i32],
    enc: &mut RangeEncoder,
    c: usize,
) {
    for i in start..end {
        let frac = 1_i32 << fine_quant[i];
        if fine_quant[i] <= 0 {
            continue;
        }
        for ch in 0..c {
            let idx = i + ch * NB_EBANDS;
            let mut q2 = error[idx].wrapping_add(gconst(0.5)) >> (DB_SHIFT - fine_quant[i]);
            if q2 > frac - 1 {
                q2 = frac - 1;
            }
            if q2 < 0 {
                q2 = 0;
            }
            let _ = enc.ec_enc_bits(q2 as u32, fine_quant[i] as u32);
            let offset = vshr32(2 * q2 + 1, fine_quant[i] - DB_SHIFT + 1) - gconst(0.5);
            old_e_bands[idx] = old_e_bands[idx].wrapping_add(offset);
            error[idx] = error[idx].wrapping_sub(offset);
        }
    }
}

/// `quant_energy_finalise`.
#[allow(clippy::too_many_arguments)]
pub(super) fn quant_energy_finalise(
    start: usize,
    end: usize,
    old_e_bands: &mut [i32],
    error: &mut [i32],
    fine_quant: &[i32],
    fine_priority: &[i32],
    mut bits_left: i32,
    enc: &mut RangeEncoder,
    c: usize,
) {
    for prio in 0..2 {
        let mut i = start;
        while i < end && bits_left >= c as i32 {
            if fine_quant[i] >= MAX_FINE_BITS || fine_priority[i] != prio {
                i += 1;
                continue;
            }
            for ch in 0..c {
                let idx = i + ch * NB_EBANDS;
                let q2 = i32::from(error[idx] >= 0);
                let _ = enc.ec_enc_bits(q2 as u32, 1);
                let offset = (shl32(q2, DB_SHIFT) - gconst(0.5)) >> (fine_quant[i] + 1);
                old_e_bands[idx] = old_e_bands[idx].wrapping_add(offset);
                error[idx] = error[idx].wrapping_sub(offset);
                bits_left -= 1;
            }
            i += 1;
        }
    }
}
