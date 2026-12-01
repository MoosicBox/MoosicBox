//! libopus SILK LPC and NLSF analysis/quantization: `fixed/find_LPC_FIX.c`,
//! `fixed/burg_modified_FIX.c`, `A2NLSF.c`, `NLSF2A.c`, `interpolate.c`,
//! `LPC_fit.c`, `process_NLSFs.c`, `NLSF_encode.c`, `NLSF_VQ.c`,
//! `NLSF_del_dec_quant.c`, `NLSF_VQ_weights_laroia.c`, `NLSF_unpack.c`,
//! `NLSF_decode.c` and `NLSF_stabilize.c`.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::too_many_arguments
)]

use super::macros::{
    abs, clz32, clz64, div32_var_q, fix_const, fix_const_f32, limit, lin2log, lshift, mla, mul,
    rshift_round, rshift_round64, sat16, smlabb, smlawb, smlaww, smmul, smulbb, smull, sqrt_approx,
};
use super::sigproc::{
    MAX_ORDER_LPC, bwexpander_32, inner_prod, inner_prod16, insertion_sort_increasing,
    insertion_sort_increasing_all_values_int16, lpc_analysis_filter, lpc_inverse_pred_gain,
    pitch_xcorr, sum_sqr_shift,
};
use super::tables::{
    LSFCOS_TAB_FIX_Q12, NLSF_CB1_I_CDF_NB_MB, NLSF_CB1_I_CDF_WB, NLSF_CB1_NB_MB_Q8, NLSF_CB1_WB_Q8,
    NLSF_CB1_WB_WGHT_Q9, NLSF_CB1_WGHT_Q9, NLSF_CB2_BITS_NB_MB_Q5, NLSF_CB2_BITS_WB_Q5,
    NLSF_CB2_I_CDF_NB_MB, NLSF_CB2_I_CDF_WB, NLSF_CB2_SELECT_NB_MB, NLSF_CB2_SELECT_WB,
    NLSF_DELTA_MIN_NB_MB_Q15, NLSF_DELTA_MIN_WB_Q15, NLSF_PRED_NB_MB_Q8, NLSF_PRED_WB_Q8,
};
use super::{ChannelEncoder, MAX_LPC_ORDER, MAX_NB_SUBFR};

/// `silk_NLSF_CB_struct`.
pub(super) struct NlsfCodebook {
    pub n_vectors: usize,
    pub order: usize,
    pub quant_step_size_q16: i32,
    pub inv_quant_step_size_q6: i32,
    pub cb1_nlsf_q8: &'static [u8],
    pub cb1_wght_q9: &'static [i16],
    pub cb1_icdf: &'static [u8],
    pub pred_q8: &'static [u8],
    pub ec_sel: &'static [u8],
    pub ec_icdf: &'static [u8],
    pub ec_rates_q5: &'static [u8],
    pub delta_min_q15: &'static [i16],
}

pub(super) static NLSF_CB_NB_MB: NlsfCodebook = NlsfCodebook {
    n_vectors: 32,
    order: 10,
    quant_step_size_q16: fix_const(0.18, 16),
    inv_quant_step_size_q6: fix_const(1.0 / 0.18, 6),
    cb1_nlsf_q8: &NLSF_CB1_NB_MB_Q8,
    cb1_wght_q9: &NLSF_CB1_WGHT_Q9,
    cb1_icdf: &NLSF_CB1_I_CDF_NB_MB,
    pred_q8: &NLSF_PRED_NB_MB_Q8,
    ec_sel: &NLSF_CB2_SELECT_NB_MB,
    ec_icdf: &NLSF_CB2_I_CDF_NB_MB,
    ec_rates_q5: &NLSF_CB2_BITS_NB_MB_Q5,
    delta_min_q15: &NLSF_DELTA_MIN_NB_MB_Q15,
};

pub(super) static NLSF_CB_WB: NlsfCodebook = NlsfCodebook {
    n_vectors: 32,
    order: 16,
    quant_step_size_q16: fix_const(0.15, 16),
    inv_quant_step_size_q6: fix_const(1.0 / 0.15, 6),
    cb1_nlsf_q8: &NLSF_CB1_WB_Q8,
    cb1_wght_q9: &NLSF_CB1_WB_WGHT_Q9,
    cb1_icdf: &NLSF_CB1_I_CDF_WB,
    pred_q8: &NLSF_PRED_WB_Q8,
    ec_sel: &NLSF_CB2_SELECT_WB,
    ec_icdf: &NLSF_CB2_I_CDF_WB,
    ec_rates_q5: &NLSF_CB2_BITS_WB_Q5,
    delta_min_q15: &NLSF_DELTA_MIN_WB_Q15,
};

const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
const NLSF_QUANT_MAX_AMPLITUDE_EXT: i32 = 10;
const NLSF_QUANT_LEVEL_ADJ_Q10: i32 = fix_const(0.1, 10);
const DEL_DEC_STATES_LOG2: usize = 2;
const DEL_DEC_STATES: usize = 1 << DEL_DEC_STATES_LOG2;
const NLSF_W_Q: i32 = 2;

/// `silk_burg_modified_c`: returns `(res_nrg, res_nrg_q)`.
pub(super) fn burg_modified(
    a_q16: &mut [i32],
    x: &[i16],
    min_inv_gain_q30: i32,
    subfr_length: usize,
    nb_subfr: usize,
    d: usize,
) -> (i32, i32) {
    const QA: i32 = 25;
    const N_BITS_HEAD_ROOM: i32 = 3;
    const MIN_RSHIFTS: i32 = -16;
    const MAX_RSHIFTS: i32 = 32 - QA;
    let cond_fac = fix_const_f32(1e-5, 32);
    let mut c_first_row = [0_i32; MAX_ORDER_LPC];
    let mut af_qa = [0_i32; MAX_ORDER_LPC];
    let mut caf = [0_i32; MAX_ORDER_LPC + 1];
    let mut cab = [0_i32; MAX_ORDER_LPC + 1];
    let mut xcorr = [0_i32; MAX_ORDER_LPC];

    let c0_64 = inner_prod16(x, x, subfr_length * nb_subfr);
    let lz = clz64(c0_64);
    let rshifts = (32 + 1 + N_BITS_HEAD_ROOM - lz).clamp(MIN_RSHIFTS, MAX_RSHIFTS);
    let mut c0 = if rshifts > 0 {
        (c0_64 >> rshifts) as i32
    } else {
        lshift(c0_64 as i32, -rshifts)
    };
    if rshifts > 0 {
        for s in 0..nb_subfr {
            let xs = &x[s * subfr_length..];
            for n in 1..=d {
                c_first_row[n - 1] = c_first_row[n - 1]
                    .wrapping_add((inner_prod16(xs, &xs[n..], subfr_length - n) >> rshifts) as i32);
            }
        }
    } else {
        for s in 0..nb_subfr {
            let xs = &x[s * subfr_length..];
            pitch_xcorr(xs, &xs[1..], &mut xcorr, subfr_length - d, d);
            for n in 1..=d {
                let mut dd = 0_i32;
                for i in n + subfr_length - d..subfr_length {
                    dd = dd.wrapping_add(i32::from(xs[i]) * i32::from(xs[i - n]));
                }
                xcorr[n - 1] = xcorr[n - 1].wrapping_add(dd);
            }
            for n in 1..=d {
                c_first_row[n - 1] =
                    c_first_row[n - 1].wrapping_add(lshift(xcorr[n - 1], -rshifts));
            }
        }
    }
    let mut c_last_row = c_first_row;
    caf[0] = c0.wrapping_add(smmul(cond_fac, c0)).wrapping_add(1);
    cab[0] = caf[0];

    let mut inv_gain_q30 = 1_i32 << 30;
    let mut reached_max_gain = false;
    let xv = |s: usize, i: usize| i32::from(x[s * subfr_length + i]);
    for n in 0..d {
        if rshifts > -2 {
            for s in 0..nb_subfr {
                let x1 = lshift(xv(s, n), 16 - rshifts).wrapping_neg();
                let x2 = lshift(xv(s, subfr_length - n - 1), 16 - rshifts).wrapping_neg();
                let mut tmp1 = lshift(xv(s, n), QA - 16);
                let mut tmp2 = lshift(xv(s, subfr_length - n - 1), QA - 16);
                for k in 0..n {
                    c_first_row[k] = smlawb(c_first_row[k], x1, xv(s, n - k - 1));
                    c_last_row[k] = smlawb(c_last_row[k], x2, xv(s, subfr_length - n + k));
                    let atmp_qa = af_qa[k];
                    tmp1 = smlawb(tmp1, atmp_qa, xv(s, n - k - 1));
                    tmp2 = smlawb(tmp2, atmp_qa, xv(s, subfr_length - n + k));
                }
                tmp1 = lshift(tmp1.wrapping_neg(), 32 - QA - rshifts);
                tmp2 = lshift(tmp2.wrapping_neg(), 32 - QA - rshifts);
                for k in 0..=n {
                    caf[k] = smlawb(caf[k], tmp1, xv(s, n - k));
                    cab[k] = smlawb(cab[k], tmp2, xv(s, subfr_length - n + k - 1));
                }
            }
        } else {
            for s in 0..nb_subfr {
                let x1 = lshift(xv(s, n), -rshifts).wrapping_neg();
                let x2 = lshift(xv(s, subfr_length - n - 1), -rshifts).wrapping_neg();
                let mut tmp1 = lshift(xv(s, n), 17);
                let mut tmp2 = lshift(xv(s, subfr_length - n - 1), 17);
                for k in 0..n {
                    c_first_row[k] = mla(c_first_row[k], x1, xv(s, n - k - 1));
                    c_last_row[k] = mla(c_last_row[k], x2, xv(s, subfr_length - n + k));
                    let atmp1 = rshift_round(af_qa[k], QA - 17);
                    tmp1 = mla(tmp1, xv(s, n - k - 1), atmp1);
                    tmp2 = mla(tmp2, xv(s, subfr_length - n + k), atmp1);
                }
                tmp1 = tmp1.wrapping_neg();
                tmp2 = tmp2.wrapping_neg();
                for k in 0..=n {
                    caf[k] = smlaww(caf[k], tmp1, lshift(xv(s, n - k), -rshifts - 1));
                    cab[k] = smlaww(
                        cab[k],
                        tmp2,
                        lshift(xv(s, subfr_length - n + k - 1), -rshifts - 1),
                    );
                }
            }
        }

        let mut tmp1 = c_first_row[n];
        let mut tmp2 = c_last_row[n];
        let mut num = 0_i32;
        let mut nrg = cab[0].wrapping_add(caf[0]);
        for k in 0..n {
            let atmp_qa = af_qa[k];
            let lz = (clz32(abs(atmp_qa)) - 1).min(32 - QA);
            let atmp1 = lshift(atmp_qa, lz);
            tmp1 = tmp1.wrapping_add(lshift(smmul(c_last_row[n - k - 1], atmp1), 32 - QA - lz));
            tmp2 = tmp2.wrapping_add(lshift(smmul(c_first_row[n - k - 1], atmp1), 32 - QA - lz));
            num = num.wrapping_add(lshift(smmul(cab[n - k], atmp1), 32 - QA - lz));
            nrg = nrg.wrapping_add(lshift(
                smmul(cab[k + 1].wrapping_add(caf[k + 1]), atmp1),
                32 - QA - lz,
            ));
        }
        caf[n + 1] = tmp1;
        cab[n + 1] = tmp2;
        num = num.wrapping_add(tmp2);
        num = lshift(num.wrapping_neg(), 1);

        let mut rc_q31 = if abs(num) < nrg {
            div32_var_q(num, nrg, 31)
        } else if num > 0 {
            i32::MAX
        } else {
            i32::MIN
        };
        let tmp1 = (1 << 30) - smmul(rc_q31, rc_q31);
        let tmp1 = lshift(smmul(inv_gain_q30, tmp1), 2);
        if tmp1 <= min_inv_gain_q30 {
            let tmp2 = (1 << 30) - div32_var_q(min_inv_gain_q30, inv_gain_q30, 30);
            rc_q31 = sqrt_approx(tmp2);
            if rc_q31 > 0 {
                rc_q31 = (rc_q31 + tmp2 / rc_q31) >> 1;
                rc_q31 = lshift(rc_q31, 16);
                if num < 0 {
                    rc_q31 = -rc_q31;
                }
            }
            inv_gain_q30 = min_inv_gain_q30;
            reached_max_gain = true;
        } else {
            inv_gain_q30 = tmp1;
        }

        for k in 0..(n + 1) >> 1 {
            let tmp1 = af_qa[k];
            let tmp2 = af_qa[n - k - 1];
            af_qa[k] = tmp1.wrapping_add(lshift(smmul(tmp2, rc_q31), 1));
            af_qa[n - k - 1] = tmp2.wrapping_add(lshift(smmul(tmp1, rc_q31), 1));
        }
        af_qa[n] = rc_q31 >> (31 - QA);
        if reached_max_gain {
            for value in &mut af_qa[n + 1..d] {
                *value = 0;
            }
            break;
        }
        for k in 0..=n + 1 {
            let tmp1 = caf[k];
            let tmp2 = cab[n + 1 - k];
            caf[k] = tmp1.wrapping_add(lshift(smmul(tmp2, rc_q31), 1));
            cab[n + 1 - k] = tmp2.wrapping_add(lshift(smmul(tmp1, rc_q31), 1));
        }
    }

    if reached_max_gain {
        for k in 0..d {
            a_q16[k] = -rshift_round(af_qa[k], QA - 16);
        }
        for s in 0..nb_subfr {
            let xs = &x[s * subfr_length..];
            if rshifts > 0 {
                c0 = c0.wrapping_sub((inner_prod16(xs, xs, d) >> rshifts) as i32);
            } else {
                c0 = c0.wrapping_sub(lshift(inner_prod(xs, xs, d), -rshifts));
            }
        }
        (lshift(smmul(inv_gain_q30, c0), 2), -rshifts)
    } else {
        let mut nrg = caf[0];
        let mut tmp1 = 1_i32 << 16;
        for k in 0..d {
            let atmp1 = rshift_round(af_qa[k], QA - 16);
            nrg = smlaww(nrg, caf[k + 1], atmp1);
            tmp1 = smlaww(tmp1, atmp1, atmp1);
            a_q16[k] = -atmp1;
        }
        (smlaww(nrg, smmul(cond_fac, c0), -tmp1), -rshifts)
    }
}

fn a2nlsf_trans_poly(p: &mut [i32], dd: usize) {
    for k in 2..=dd {
        for n in (k + 1..=dd).rev() {
            p[n - 2] = p[n - 2].wrapping_sub(p[n]);
        }
        p[k - 2] = p[k - 2].wrapping_sub(lshift(p[k], 1));
    }
}

fn a2nlsf_eval_poly(p: &[i32], x: i32, dd: usize) -> i32 {
    let mut y32 = p[dd];
    let x_q16 = lshift(x, 4);
    for n in (0..dd).rev() {
        y32 = smlaww(p[n], y32, x_q16);
    }
    y32
}

fn a2nlsf_init(a_q16: &[i32], p: &mut [i32], q: &mut [i32], dd: usize) {
    p[dd] = 1 << 16;
    q[dd] = 1 << 16;
    for k in 0..dd {
        p[k] = (-a_q16[dd - k - 1]).wrapping_sub(a_q16[dd + k]);
        q[k] = (-a_q16[dd - k - 1]).wrapping_add(a_q16[dd + k]);
    }
    for k in (1..=dd).rev() {
        p[k - 1] = p[k - 1].wrapping_sub(p[k]);
        q[k - 1] = q[k - 1].wrapping_add(q[k]);
    }
    a2nlsf_trans_poly(p, dd);
    a2nlsf_trans_poly(q, dd);
}

/// `silk_A2NLSF`: `a_q16` may be bandwidth-expanded in place.
pub(super) fn a2nlsf(nlsf: &mut [i16], a_q16: &mut [i32], d: usize) {
    const BIN_DIV_STEPS: i32 = 3;
    const MAX_ITERATIONS: i32 = 16;
    const COS_TAB_SZ: usize = 128;
    let dd = d >> 1;
    let mut pq = [[0_i32; MAX_ORDER_LPC / 2 + 1]; 2];
    {
        let [p, q] = &mut pq;
        a2nlsf_init(a_q16, p, q, dd);
    }
    let mut which = 0;
    let mut xlo = i32::from(LSFCOS_TAB_FIX_Q12[0]);
    let mut ylo = a2nlsf_eval_poly(&pq[which], xlo, dd);
    let mut root_ix = if ylo < 0 {
        nlsf[0] = 0;
        which = 1;
        ylo = a2nlsf_eval_poly(&pq[which], xlo, dd);
        1
    } else {
        0
    };
    let mut k = 1;
    let mut i = 0;
    let mut thr = 0;
    loop {
        let mut xhi = i32::from(LSFCOS_TAB_FIX_Q12[k]);
        let mut yhi = a2nlsf_eval_poly(&pq[which], xhi, dd);
        if (ylo <= 0 && yhi >= thr) || (ylo >= 0 && yhi <= -thr) {
            thr = i32::from(yhi == 0);
            let mut ffrac = -256;
            for m in 0..BIN_DIV_STEPS {
                let xmid = rshift_round(xlo + xhi, 1);
                let ymid = a2nlsf_eval_poly(&pq[which], xmid, dd);
                if (ylo <= 0 && ymid >= 0) || (ylo >= 0 && ymid <= 0) {
                    xhi = xmid;
                    yhi = ymid;
                } else {
                    xlo = xmid;
                    ylo = ymid;
                    ffrac += 128 >> m;
                }
            }
            if abs(ylo) < 65536 {
                let den = ylo - yhi;
                let nom = lshift(ylo, 8 - BIN_DIV_STEPS) + (den >> 1);
                if den != 0 {
                    ffrac += nom / den;
                }
            } else {
                ffrac += ylo / ((ylo - yhi) >> (8 - BIN_DIV_STEPS));
            }
            nlsf[root_ix] = (lshift(k as i32, 8) + ffrac).min(i32::from(i16::MAX)) as i16;
            root_ix += 1;
            if root_ix >= d {
                break;
            }
            which = root_ix & 1;
            xlo = i32::from(LSFCOS_TAB_FIX_Q12[k - 1]);
            ylo = lshift(1 - (root_ix as i32 & 2), 12);
        } else {
            k += 1;
            xlo = xhi;
            ylo = yhi;
            thr = 0;
            if k > COS_TAB_SZ {
                i += 1;
                if i > MAX_ITERATIONS {
                    nlsf[0] = ((1 << 15) / (d as i32 + 1)) as i16;
                    for k in 1..d {
                        nlsf[k] = nlsf[k - 1].wrapping_add(nlsf[0]);
                    }
                    return;
                }
                bwexpander_32(&mut a_q16[..d], 65536 - lshift(1, i));
                {
                    let [p, q] = &mut pq;
                    a2nlsf_init(a_q16, p, q, dd);
                }
                which = 0;
                xlo = i32::from(LSFCOS_TAB_FIX_Q12[0]);
                ylo = a2nlsf_eval_poly(&pq[which], xlo, dd);
                if ylo < 0 {
                    nlsf[0] = 0;
                    which = 1;
                    ylo = a2nlsf_eval_poly(&pq[which], xlo, dd);
                    root_ix = 1;
                } else {
                    root_ix = 0;
                }
                k = 1;
            }
        }
    }
}

fn nlsf2a_find_poly(out: &mut [i32], c_lsf: &[i32], dd: usize) {
    const QA: i32 = 16;
    out[0] = 1 << QA;
    out[1] = -c_lsf[0];
    for k in 1..dd {
        let ftmp = c_lsf[2 * k];
        out[k + 1] =
            lshift(out[k - 1], 1).wrapping_sub(rshift_round64(smull(ftmp, out[k]), QA) as i32);
        for n in (2..=k).rev() {
            out[n] = out[n].wrapping_add(
                out[n - 2].wrapping_sub(rshift_round64(smull(ftmp, out[n - 1]), QA) as i32),
            );
        }
        out[1] = out[1].wrapping_sub(ftmp);
    }
}

/// `silk_NLSF2A`.
pub(super) fn nlsf2a(a_q12: &mut [i16], nlsf: &[i16], d: usize) {
    const QA: i32 = 16;
    const ORDERING16: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
    const ORDERING10: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];
    let ordering: &[usize] = if d == 16 { &ORDERING16 } else { &ORDERING10 };
    let mut cos_lsf_qa = [0_i32; MAX_ORDER_LPC];
    for k in 0..d {
        let f_int = i32::from(nlsf[k]) >> (15 - 7);
        let f_frac = i32::from(nlsf[k]) - lshift(f_int, 15 - 7);
        let cos_val = i32::from(LSFCOS_TAB_FIX_Q12[f_int as usize]);
        let delta = i32::from(LSFCOS_TAB_FIX_Q12[f_int as usize + 1]) - cos_val;
        cos_lsf_qa[ordering[k]] = rshift_round(lshift(cos_val, 8) + mul(delta, f_frac), 20 - QA);
    }
    let dd = d >> 1;
    let mut p = [0_i32; MAX_ORDER_LPC / 2 + 1];
    let mut q = [0_i32; MAX_ORDER_LPC / 2 + 1];
    nlsf2a_find_poly(&mut p, &cos_lsf_qa, dd);
    nlsf2a_find_poly(&mut q, &cos_lsf_qa[1..], dd);
    let mut a32_qa1 = [0_i32; MAX_ORDER_LPC];
    for k in 0..dd {
        let ptmp = p[k + 1].wrapping_add(p[k]);
        let qtmp = q[k + 1].wrapping_sub(q[k]);
        a32_qa1[k] = (-qtmp).wrapping_sub(ptmp);
        a32_qa1[d - k - 1] = qtmp.wrapping_sub(ptmp);
    }
    lpc_fit(&mut a_q12[..d], &mut a32_qa1[..d], 12, QA + 1);
    let mut i = 0;
    while lpc_inverse_pred_gain(&a_q12[..d]) == 0 && i < 16 {
        bwexpander_32(&mut a32_qa1[..d], 65536 - lshift(2, i));
        for k in 0..d {
            a_q12[k] = rshift_round(a32_qa1[k], QA + 1 - 12) as i16;
        }
        i += 1;
    }
}

/// `silk_LPC_fit`.
pub(super) fn lpc_fit(a_qout: &mut [i16], a_qin: &mut [i32], qout: i32, qin: i32) {
    let d = a_qin.len();
    let mut idx = 0;
    let mut i = 0;
    while i < 10 {
        let mut maxabs = 0;
        for (k, &value) in a_qin.iter().enumerate() {
            let absval = abs(value);
            if absval > maxabs {
                maxabs = absval;
                idx = k;
            }
        }
        maxabs = rshift_round(maxabs, qin - qout);
        if maxabs > i32::from(i16::MAX) {
            maxabs = maxabs.min(163_838);
            let chirp_q16 = fix_const(0.999, 16)
                - lshift(maxabs - i32::from(i16::MAX), 14) / (mul(maxabs, idx as i32 + 1) >> 2);
            bwexpander_32(a_qin, chirp_q16);
        } else {
            break;
        }
        i += 1;
    }
    if i == 10 {
        for k in 0..d {
            a_qout[k] = sat16(rshift_round(a_qin[k], qin - qout)) as i16;
            a_qin[k] = lshift(i32::from(a_qout[k]), qin - qout);
        }
    } else {
        for k in 0..d {
            a_qout[k] = rshift_round(a_qin[k], qin - qout) as i16;
        }
    }
}

/// `silk_interpolate`.
pub(super) fn interpolate(xi: &mut [i16], x0: &[i16], x1: &[i16], ifact_q2: i32, d: usize) {
    for i in 0..d {
        xi[i] = (i32::from(x0[i]) + (smulbb(i32::from(x1[i]) - i32::from(x0[i]), ifact_q2) >> 2))
            as i16;
    }
}

/// `silk_NLSF_VQ_weights_laroia`.
fn nlsf_vq_weights_laroia(w: &mut [i16], nlsf: &[i16], d: usize) {
    let inv = |v: i32| (1_i32 << (15 + NLSF_W_Q)) / v.max(1);
    let mut tmp1 = inv(i32::from(nlsf[0]));
    let mut tmp2 = inv(i32::from(nlsf[1]) - i32::from(nlsf[0]));
    w[0] = (tmp1 + tmp2).min(i32::from(i16::MAX)) as i16;
    let mut k = 1;
    while k < d - 1 {
        tmp1 = inv(i32::from(nlsf[k + 1]) - i32::from(nlsf[k]));
        w[k] = (tmp1 + tmp2).min(i32::from(i16::MAX)) as i16;
        tmp2 = inv(i32::from(nlsf[k + 2]) - i32::from(nlsf[k + 1]));
        w[k + 1] = (tmp1 + tmp2).min(i32::from(i16::MAX)) as i16;
        k += 2;
    }
    tmp1 = inv((1 << 15) - i32::from(nlsf[d - 1]));
    w[d - 1] = (tmp1 + tmp2).min(i32::from(i16::MAX)) as i16;
}

/// `silk_NLSF_VQ`.
fn nlsf_vq(err_q24: &mut [i32], in_q15: &[i16], cb: &NlsfCodebook) {
    let order = cb.order;
    for i in 0..cb.n_vectors {
        let cb_q8 = &cb.cb1_nlsf_q8[i * order..];
        let w_q9 = &cb.cb1_wght_q9[i * order..];
        let mut sum_error_q24 = 0_i32;
        let mut pred_q24 = 0_i32;
        let mut m = order as isize - 2;
        while m >= 0 {
            let mu = m as usize;
            let diff = i32::from(in_q15[mu + 1]) - lshift(i32::from(cb_q8[mu + 1]), 7);
            let diffw = smulbb(diff, i32::from(w_q9[mu + 1]));
            sum_error_q24 = sum_error_q24.wrapping_add(abs(diffw - (pred_q24 >> 1)));
            pred_q24 = diffw;
            let diff = i32::from(in_q15[mu]) - lshift(i32::from(cb_q8[mu]), 7);
            let diffw = smulbb(diff, i32::from(w_q9[mu]));
            sum_error_q24 = sum_error_q24.wrapping_add(abs(diffw - (pred_q24 >> 1)));
            pred_q24 = diffw;
            m -= 2;
        }
        err_q24[i] = sum_error_q24;
    }
}

/// `silk_NLSF_unpack`.
pub(super) fn nlsf_unpack(
    ec_ix: &mut [i16],
    pred_q8: &mut [u8],
    cb: &NlsfCodebook,
    cb1_index: usize,
) {
    let order = cb.order;
    let sel = &cb.ec_sel[cb1_index * order / 2..];
    let mut i = 0;
    while i < order {
        let entry = sel[i / 2];
        ec_ix[i] = smulbb(i32::from(entry >> 1) & 7, 2 * NLSF_QUANT_MAX_AMPLITUDE + 1) as i16;
        pred_q8[i] = cb.pred_q8[i + usize::from(entry & 1) * (order - 1)];
        ec_ix[i + 1] = smulbb(i32::from(entry >> 5) & 7, 2 * NLSF_QUANT_MAX_AMPLITUDE + 1) as i16;
        pred_q8[i + 1] = cb.pred_q8[i + usize::from((entry >> 4) & 1) * (order - 1) + 1];
        i += 2;
    }
}

/// `silk_NLSF_del_dec_quant`: returns the RD value (Q25).
fn nlsf_del_dec_quant(
    indices: &mut [i8],
    x_q10: &[i16],
    w_q5: &[i16],
    pred_coef_q8: &[u8],
    ec_ix: &[i16],
    ec_rates_q5: &[u8],
    quant_step_size_q16: i32,
    inv_quant_step_size_q6: i32,
    mu_q20: i32,
    order: usize,
) -> i32 {
    let mut ind_sort = [0_usize; DEL_DEC_STATES];
    let mut ind = [[0_i8; MAX_LPC_ORDER]; DEL_DEC_STATES];
    let mut prev_out_q10 = [0_i16; 2 * DEL_DEC_STATES];
    let mut rd_q25 = [0_i32; 2 * DEL_DEC_STATES];
    let mut rd_min_q25 = [0_i32; DEL_DEC_STATES];
    let mut rd_max_q25 = [0_i32; DEL_DEC_STATES];
    let mut out0_table = [0_i32; 2 * NLSF_QUANT_MAX_AMPLITUDE_EXT as usize];
    let mut out1_table = [0_i32; 2 * NLSF_QUANT_MAX_AMPLITUDE_EXT as usize];
    for i in -NLSF_QUANT_MAX_AMPLITUDE_EXT..NLSF_QUANT_MAX_AMPLITUDE_EXT {
        let mut out0 = i32::from(lshift(i, 10) as i16);
        let mut out1 = i32::from((out0 + 1024) as i16);
        if i > 0 {
            out0 = i32::from((out0 - NLSF_QUANT_LEVEL_ADJ_Q10) as i16);
            out1 = i32::from((out1 - NLSF_QUANT_LEVEL_ADJ_Q10) as i16);
        } else if i == 0 {
            out1 = i32::from((out1 - NLSF_QUANT_LEVEL_ADJ_Q10) as i16);
        } else if i == -1 {
            out0 = i32::from((out0 + NLSF_QUANT_LEVEL_ADJ_Q10) as i16);
        } else {
            out0 = i32::from((out0 + NLSF_QUANT_LEVEL_ADJ_Q10) as i16);
            out1 = i32::from((out1 + NLSF_QUANT_LEVEL_ADJ_Q10) as i16);
        }
        let index = (i + NLSF_QUANT_MAX_AMPLITUDE_EXT) as usize;
        out0_table[index] = smulbb(out0, quant_step_size_q16) >> 16;
        out1_table[index] = smulbb(out1, quant_step_size_q16) >> 16;
    }

    let mut n_states = 1;
    for i in (0..order).rev() {
        let rates_q5 = &ec_rates_q5[ec_ix[i] as usize..];
        let in_q10 = i32::from(x_q10[i]);
        for j in 0..n_states {
            let pred_q10 = smulbb(i32::from(pred_coef_q8[i]), i32::from(prev_out_q10[j])) >> 8;
            let res_q10 = in_q10 - pred_q10;
            let ind_tmp = limit(
                smulbb(inv_quant_step_size_q6, res_q10) >> 16,
                -NLSF_QUANT_MAX_AMPLITUDE_EXT,
                NLSF_QUANT_MAX_AMPLITUDE_EXT - 1,
            );
            ind[j][i] = ind_tmp as i8;
            let index = (ind_tmp + NLSF_QUANT_MAX_AMPLITUDE_EXT) as usize;
            let out0_q10 = (out0_table[index] + pred_q10) as i16;
            let out1_q10 = (out1_table[index] + pred_q10) as i16;
            prev_out_q10[j] = out0_q10;
            prev_out_q10[j + n_states] = out1_q10;
            let (rate0_q5, rate1_q5) = if ind_tmp + 1 >= NLSF_QUANT_MAX_AMPLITUDE {
                if ind_tmp + 1 == NLSF_QUANT_MAX_AMPLITUDE {
                    (
                        i32::from(rates_q5[(ind_tmp + NLSF_QUANT_MAX_AMPLITUDE) as usize]),
                        280,
                    )
                } else {
                    let rate0 = smlabb(280 - 43 * NLSF_QUANT_MAX_AMPLITUDE, 43, ind_tmp);
                    (rate0, rate0 + 43)
                }
            } else if ind_tmp <= -NLSF_QUANT_MAX_AMPLITUDE {
                if ind_tmp == -NLSF_QUANT_MAX_AMPLITUDE {
                    (
                        280,
                        i32::from(rates_q5[(ind_tmp + 1 + NLSF_QUANT_MAX_AMPLITUDE) as usize]),
                    )
                } else {
                    let rate0 = smlabb(280 - 43 * NLSF_QUANT_MAX_AMPLITUDE, -43, ind_tmp);
                    (rate0, rate0 - 43)
                }
            } else {
                (
                    i32::from(rates_q5[(ind_tmp + NLSF_QUANT_MAX_AMPLITUDE) as usize]),
                    i32::from(rates_q5[(ind_tmp + 1 + NLSF_QUANT_MAX_AMPLITUDE) as usize]),
                )
            };
            let rd_tmp_q25 = rd_q25[j];
            let diff_q10 = in_q10 - i32::from(out0_q10);
            rd_q25[j] = smlabb(
                mla(rd_tmp_q25, smulbb(diff_q10, diff_q10), i32::from(w_q5[i])),
                mu_q20,
                rate0_q5,
            );
            let diff_q10 = in_q10 - i32::from(out1_q10);
            rd_q25[j + n_states] = smlabb(
                mla(rd_tmp_q25, smulbb(diff_q10, diff_q10), i32::from(w_q5[i])),
                mu_q20,
                rate1_q5,
            );
        }

        if n_states <= DEL_DEC_STATES / 2 {
            for j in 0..n_states {
                ind[j + n_states][i] = ind[j][i].wrapping_add(1);
            }
            n_states <<= 1;
            for j in n_states..DEL_DEC_STATES {
                ind[j][i] = ind[j - n_states][i];
            }
        } else {
            for j in 0..DEL_DEC_STATES {
                if rd_q25[j] > rd_q25[j + DEL_DEC_STATES] {
                    rd_max_q25[j] = rd_q25[j];
                    rd_min_q25[j] = rd_q25[j + DEL_DEC_STATES];
                    rd_q25[j] = rd_min_q25[j];
                    rd_q25[j + DEL_DEC_STATES] = rd_max_q25[j];
                    prev_out_q10.swap(j, j + DEL_DEC_STATES);
                    ind_sort[j] = j + DEL_DEC_STATES;
                } else {
                    rd_min_q25[j] = rd_q25[j];
                    rd_max_q25[j] = rd_q25[j + DEL_DEC_STATES];
                    ind_sort[j] = j;
                }
            }
            loop {
                let mut min_max_q25 = i32::MAX;
                let mut max_min_q25 = 0;
                let mut ind_min_max = 0;
                let mut ind_max_min = 0;
                for j in 0..DEL_DEC_STATES {
                    if min_max_q25 > rd_max_q25[j] {
                        min_max_q25 = rd_max_q25[j];
                        ind_min_max = j;
                    }
                    if max_min_q25 < rd_min_q25[j] {
                        max_min_q25 = rd_min_q25[j];
                        ind_max_min = j;
                    }
                }
                if min_max_q25 >= max_min_q25 {
                    break;
                }
                ind_sort[ind_max_min] = ind_sort[ind_min_max] ^ DEL_DEC_STATES;
                rd_q25[ind_max_min] = rd_q25[ind_min_max + DEL_DEC_STATES];
                prev_out_q10[ind_max_min] = prev_out_q10[ind_min_max + DEL_DEC_STATES];
                rd_min_q25[ind_max_min] = 0;
                rd_max_q25[ind_min_max] = i32::MAX;
                ind[ind_max_min] = ind[ind_min_max];
            }
            for j in 0..DEL_DEC_STATES {
                ind[j][i] = ind[j][i].wrapping_add((ind_sort[j] >> DEL_DEC_STATES_LOG2) as i8);
            }
        }
    }

    let mut ind_tmp = 0;
    let mut min_q25 = i32::MAX;
    for (j, &value) in rd_q25.iter().enumerate() {
        if min_q25 > value {
            min_q25 = value;
            ind_tmp = j;
        }
    }
    indices[..order].copy_from_slice(&ind[ind_tmp & (DEL_DEC_STATES - 1)][..order]);
    indices[0] = indices[0].wrapping_add((ind_tmp >> DEL_DEC_STATES_LOG2) as i8);
    min_q25
}

/// `silk_NLSF_stabilize`.
pub(super) fn nlsf_stabilize(nlsf: &mut [i16], delta_min: &[i16], l: usize) {
    const MAX_LOOPS: usize = 20;
    let mut loops = 0;
    while loops < MAX_LOOPS {
        let mut min_diff = i32::from(nlsf[0]) - i32::from(delta_min[0]);
        let mut ii = 0;
        for i in 1..l {
            let diff = i32::from(nlsf[i]) - (i32::from(nlsf[i - 1]) + i32::from(delta_min[i]));
            if diff < min_diff {
                min_diff = diff;
                ii = i;
            }
        }
        let diff = (1 << 15) - (i32::from(nlsf[l - 1]) + i32::from(delta_min[l]));
        if diff < min_diff {
            min_diff = diff;
            ii = l;
        }
        if min_diff >= 0 {
            return;
        }
        if ii == 0 {
            nlsf[0] = delta_min[0];
        } else if ii == l {
            nlsf[l - 1] = ((1 << 15) - i32::from(delta_min[l])) as i16;
        } else {
            let mut min_center = 0_i32;
            for &value in &delta_min[..ii] {
                min_center += i32::from(value);
            }
            min_center += i32::from(delta_min[ii]) >> 1;
            let mut max_center = 1_i32 << 15;
            for k in (ii + 1..=l).rev() {
                max_center -= i32::from(delta_min[k]);
            }
            max_center -= i32::from(delta_min[ii]) >> 1;
            let center = limit(
                rshift_round(i32::from(nlsf[ii - 1]) + i32::from(nlsf[ii]), 1),
                min_center,
                max_center,
            ) as i16;
            nlsf[ii - 1] = (i32::from(center) - (i32::from(delta_min[ii]) >> 1)) as i16;
            nlsf[ii] = (i32::from(nlsf[ii - 1]) + i32::from(delta_min[ii])) as i16;
        }
        loops += 1;
    }
    insertion_sort_increasing_all_values_int16(&mut nlsf[..l]);
    nlsf[0] = nlsf[0].max(delta_min[0]);
    for i in 1..l {
        nlsf[i] = nlsf[i].max(sat16(i32::from(nlsf[i - 1]) + i32::from(delta_min[i])) as i16);
    }
    nlsf[l - 1] = nlsf[l - 1].min(((1 << 15) - i32::from(delta_min[l])) as i16);
    for i in (0..l - 1).rev() {
        nlsf[i] = nlsf[i].min((i32::from(nlsf[i + 1]) - i32::from(delta_min[i + 1])) as i16);
    }
}

fn nlsf_residual_dequant(
    x_q10: &mut [i16],
    indices: &[i8],
    pred_coef_q8: &[u8],
    step_q16: i32,
    order: usize,
) {
    let mut out_q10 = 0_i32;
    for i in (0..order).rev() {
        let pred_q10 = smulbb(out_q10, i32::from(pred_coef_q8[i])) >> 8;
        out_q10 = lshift(i32::from(indices[i]), 10);
        if out_q10 > 0 {
            out_q10 -= NLSF_QUANT_LEVEL_ADJ_Q10;
        } else if out_q10 < 0 {
            out_q10 += NLSF_QUANT_LEVEL_ADJ_Q10;
        }
        out_q10 = smlawb(pred_q10, out_q10, step_q16);
        x_q10[i] = out_q10 as i16;
    }
}

/// `silk_NLSF_decode`.
pub(super) fn nlsf_decode(nlsf: &mut [i16], indices: &[i8], cb: &NlsfCodebook) {
    let order = cb.order;
    let mut pred_q8 = [0_u8; MAX_LPC_ORDER];
    let mut ec_ix = [0_i16; MAX_LPC_ORDER];
    let mut res_q10 = [0_i16; MAX_LPC_ORDER];
    let cb1 = indices[0] as usize;
    nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, cb1);
    nlsf_residual_dequant(
        &mut res_q10,
        &indices[1..],
        &pred_q8,
        cb.quant_step_size_q16,
        order,
    );
    for i in 0..order {
        let value = lshift(i32::from(res_q10[i]), 14) / i32::from(cb.cb1_wght_q9[cb1 * order + i])
            + lshift(i32::from(cb.cb1_nlsf_q8[cb1 * order + i]), 7);
        nlsf[i] = limit(value, 0, 32767) as i16;
    }
    nlsf_stabilize(nlsf, cb.delta_min_q15, order);
}

/// `silk_NLSF_encode`: returns the RD value (Q25).
fn nlsf_encode(
    indices: &mut [i8],
    nlsf: &mut [i16],
    cb: &NlsfCodebook,
    w_q2: &[i16],
    mu_q20: i32,
    n_survivors: usize,
    signal_type: i32,
) -> i32 {
    let order = cb.order;
    nlsf_stabilize(nlsf, cb.delta_min_q15, order);
    let mut err_q24 = vec![0_i32; cb.n_vectors];
    nlsf_vq(&mut err_q24, nlsf, cb);
    let mut temp_indices1 = vec![0_usize; n_survivors];
    insertion_sort_increasing(&mut err_q24, &mut temp_indices1, n_survivors);
    let mut rd_q25 = vec![0_i32; n_survivors];
    let mut temp_indices2 = vec![0_i8; n_survivors * MAX_LPC_ORDER];
    let mut res_q10 = [0_i16; MAX_LPC_ORDER];
    let mut w_adj_q5 = [0_i16; MAX_LPC_ORDER];
    let mut pred_q8 = [0_u8; MAX_LPC_ORDER];
    let mut ec_ix = [0_i16; MAX_LPC_ORDER];
    for s in 0..n_survivors {
        let ind1 = temp_indices1[s];
        for i in 0..order {
            let nlsf_tmp_q15 = i32::from((i32::from(cb.cb1_nlsf_q8[ind1 * order + i]) << 7) as i16);
            let w_tmp_q9 = i32::from(cb.cb1_wght_q9[ind1 * order + i]);
            res_q10[i] = (smulbb(i32::from(nlsf[i]) - nlsf_tmp_q15, w_tmp_q9) >> 14) as i16;
            w_adj_q5[i] = div32_var_q(i32::from(w_q2[i]), smulbb(w_tmp_q9, w_tmp_q9), 21) as i16;
        }
        nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, ind1);
        rd_q25[s] = nlsf_del_dec_quant(
            &mut temp_indices2[s * MAX_LPC_ORDER..(s + 1) * MAX_LPC_ORDER],
            &res_q10,
            &w_adj_q5,
            &pred_q8,
            &ec_ix,
            cb.ec_rates_q5,
            cb.quant_step_size_q16,
            cb.inv_quant_step_size_q6,
            mu_q20,
            order,
        );
        let icdf = &cb.cb1_icdf[(signal_type >> 1) as usize * cb.n_vectors..];
        let prob_q8 = if ind1 == 0 {
            256 - i32::from(icdf[ind1])
        } else {
            i32::from(icdf[ind1 - 1]) - i32::from(icdf[ind1])
        };
        let bits_q7 = (8 << 7) - lin2log(prob_q8);
        rd_q25[s] = smlabb(rd_q25[s], bits_q7, mu_q20 >> 2);
    }
    let mut best_index = [0_usize; 1];
    insertion_sort_increasing(&mut rd_q25, &mut best_index, 1);
    let best = best_index[0];
    indices[0] = temp_indices1[best] as i8;
    indices[1..=order]
        .copy_from_slice(&temp_indices2[best * MAX_LPC_ORDER..best * MAX_LPC_ORDER + order]);
    nlsf_decode(nlsf, indices, cb);
    rd_q25[0]
}

impl ChannelEncoder {
    /// `silk_find_LPC_FIX`.
    pub(super) fn find_lpc(&mut self, nlsf_q15: &mut [i16], x: &[i16], min_inv_gain_q30: i32) {
        let order = self.predict_lpc_order;
        let subfr_length = self.subfr_length + order;
        let mut a_q16 = [0_i32; MAX_LPC_ORDER];
        self.indices.nlsf_interp_coef_q2 = 4;
        let (mut res_nrg, mut res_nrg_q) = burg_modified(
            &mut a_q16,
            x,
            min_inv_gain_q30,
            subfr_length,
            self.nb_subfr,
            order,
        );
        if self.use_interpolated_nlsfs
            && !self.first_frame_after_reset
            && self.nb_subfr == MAX_NB_SUBFR
        {
            let mut a_tmp_q16 = [0_i32; MAX_LPC_ORDER];
            let (res_tmp_nrg, res_tmp_nrg_q) = burg_modified(
                &mut a_tmp_q16,
                &x[2 * subfr_length..],
                min_inv_gain_q30,
                subfr_length,
                2,
                order,
            );
            let shift = res_tmp_nrg_q - res_nrg_q;
            if shift >= 0 {
                if shift < 32 {
                    res_nrg -= res_tmp_nrg >> shift;
                }
            } else {
                res_nrg = (res_nrg >> -shift) - res_tmp_nrg;
                res_nrg_q = res_tmp_nrg_q;
            }
            a2nlsf(nlsf_q15, &mut a_tmp_q16, order);
            let mut lpc_res = vec![0_i16; 2 * subfr_length];
            let mut nlsf0_q15 = [0_i16; MAX_LPC_ORDER];
            let mut a_tmp_q12 = [0_i16; MAX_LPC_ORDER];
            for k in (0..=3).rev() {
                interpolate(&mut nlsf0_q15, &self.prev_nlsfq_q15, nlsf_q15, k, order);
                nlsf2a(&mut a_tmp_q12, &nlsf0_q15, order);
                lpc_analysis_filter(&mut lpc_res, x, &a_tmp_q12, 2 * subfr_length, order);
                let (mut res_nrg0, rshift0) = sum_sqr_shift(&lpc_res[order..subfr_length]);
                let (mut res_nrg1, rshift1) =
                    sum_sqr_shift(&lpc_res[order + subfr_length..2 * subfr_length]);
                let shift = rshift0 - rshift1;
                let res_nrg_interp_q = if shift >= 0 {
                    res_nrg1 >>= shift;
                    -rshift0
                } else {
                    res_nrg0 >>= -shift;
                    -rshift1
                };
                let res_nrg_interp = res_nrg0.wrapping_add(res_nrg1);
                let shift = res_nrg_interp_q - res_nrg_q;
                let is_interp_lower = if shift >= 0 {
                    (res_nrg_interp >> shift) < res_nrg
                } else if -shift < 32 {
                    res_nrg_interp < (res_nrg >> -shift)
                } else {
                    false
                };
                if is_interp_lower {
                    res_nrg = res_nrg_interp;
                    res_nrg_q = res_nrg_interp_q;
                    self.indices.nlsf_interp_coef_q2 = k as i8;
                }
            }
        }
        if self.indices.nlsf_interp_coef_q2 == 4 {
            a2nlsf(nlsf_q15, &mut a_q16, order);
        }
    }

    /// `silk_process_NLSFs`.
    pub(super) fn process_nlsfs(
        &mut self,
        pred_coef_q12: &mut [[i16; MAX_LPC_ORDER]; 2],
        nlsf_q15: &mut [i16],
    ) {
        let order = self.predict_lpc_order;
        let prev = self.prev_nlsfq_q15;
        let mut nlsf_mu_q20 = smlawb(
            fix_const(0.003, 20),
            fix_const(-0.001, 28),
            self.speech_activity_q8,
        );
        if self.nb_subfr == 2 {
            nlsf_mu_q20 += nlsf_mu_q20 >> 1;
        }
        if self.cheap_nlsf {
            nlsf_mu_q20 *= 2;
        }
        let mut w_qw = [0_i16; MAX_LPC_ORDER];
        nlsf_vq_weights_laroia(&mut w_qw, nlsf_q15, order);
        let interp = i32::from(self.indices.nlsf_interp_coef_q2);
        let do_interpolate = self.use_interpolated_nlsfs && interp < 4;
        let mut nlsf0_temp_q15 = [0_i16; MAX_LPC_ORDER];
        if do_interpolate {
            interpolate(&mut nlsf0_temp_q15, &prev, nlsf_q15, interp, order);
            let mut w0_temp_qw = [0_i16; MAX_LPC_ORDER];
            nlsf_vq_weights_laroia(&mut w0_temp_qw, &nlsf0_temp_q15, order);
            let i_sqr_q15 = i32::from(lshift(smulbb(interp, interp), 11) as i16);
            for i in 0..order {
                w_qw[i] = ((i32::from(w_qw[i]) >> 1)
                    + (smulbb(i32::from(w0_temp_qw[i]), i_sqr_q15) >> 16))
                    as i16;
            }
        }
        let cb = self.nlsf_codebook();
        nlsf_encode(
            &mut self.indices.nlsf_indices,
            nlsf_q15,
            cb,
            &w_qw,
            nlsf_mu_q20,
            self.nlsf_msvq_survivors,
            i32::from(self.indices.signal_type),
        );
        nlsf2a(&mut pred_coef_q12[1], nlsf_q15, order);
        if do_interpolate {
            interpolate(&mut nlsf0_temp_q15, &prev, nlsf_q15, interp, order);
            nlsf2a(&mut pred_coef_q12[0], &nlsf0_temp_q15, order);
        } else {
            let copy = pred_coef_q12[1];
            pred_coef_q12[0][..order].copy_from_slice(&copy[..order]);
        }
    }
}
