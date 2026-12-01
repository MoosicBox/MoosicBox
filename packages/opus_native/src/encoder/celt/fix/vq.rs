//! Fixed-point PVQ (`celt/vq.c` encoder side) and `celt/cwrs.c`'s
//! `encode_pulses`.

use std::sync::OnceLock;

use super::macros::{
    EPSILON, Q15ONE, celt_ilog2, celt_inner_prod, extract16, mac16_16, mult16_16, mult16_16_q15,
    mult16_32_q16, mult32_32_q31, pshr32, qconst16, vshr32,
};
use super::mathops::{celt_atan2p, celt_cos_norm, celt_div, celt_rcp, celt_rsqrt_norm, celt_sqrt};
use super::tables::SPREAD_NONE;
use crate::range::RangeEncoder;

fn exp_rotation1(x: &mut [i16], len: usize, stride: usize, c: i32, s: i32) {
    let ms = -s;
    for i in 0..len - stride {
        let x1 = i32::from(x[i]);
        let x2 = i32::from(x[i + stride]);
        x[i + stride] = extract16(pshr32(mac16_16(mult16_16(c, x2), s, x1), 15)) as i16;
        x[i] = extract16(pshr32(mac16_16(mult16_16(c, x1), ms, x2), 15)) as i16;
    }
    if len >= 2 * stride + 1 {
        let mut i = len - 2 * stride - 1;
        loop {
            let x1 = i32::from(x[i]);
            let x2 = i32::from(x[i + stride]);
            x[i + stride] = extract16(pshr32(mac16_16(mult16_16(c, x2), s, x1), 15)) as i16;
            x[i] = extract16(pshr32(mac16_16(mult16_16(c, x1), ms, x2), 15)) as i16;
            if i == 0 {
                break;
            }
            i -= 1;
        }
    }
}

/// `exp_rotation`.
pub(super) fn exp_rotation(
    x: &mut [i16],
    len: usize,
    dir: i32,
    stride: usize,
    k: i32,
    spread: i32,
) {
    const SPREAD_FACTOR: [i32; 3] = [15, 10, 5];
    if 2 * k >= len as i32 || spread == SPREAD_NONE {
        return;
    }
    let factor = SPREAD_FACTOR[(spread - 1) as usize];
    let gain = extract16(celt_div(
        mult16_16(Q15ONE, len as i32),
        len as i32 + factor * k,
    ));
    let theta = extract16(mult16_16_q15(gain, gain)) >> 1;
    let c = celt_cos_norm(theta);
    let s = celt_cos_norm(extract16(Q15ONE - theta));
    let mut stride2 = 0;
    if len >= 8 * stride {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * stride + (stride >> 2) < len {
            stride2 += 1;
        }
    }
    let len = len / stride;
    for i in 0..stride {
        let band = &mut x[i * len..(i + 1) * len];
        if dir < 0 {
            if stride2 != 0 {
                exp_rotation1(band, len, stride2, s, c);
            }
            exp_rotation1(band, len, 1, c, s);
        } else {
            exp_rotation1(band, len, 1, c, -s);
            if stride2 != 0 {
                exp_rotation1(band, len, stride2, s, -c);
            }
        }
    }
}

fn normalise_residual(iy: &[i32], x: &mut [i16], n: usize, ryy: i32, gain: i32) {
    let k = celt_ilog2(ryy) >> 1;
    let t = vshr32(ryy, 2 * (k - 7));
    let g = extract16(mult32_32_q31(celt_rsqrt_norm(t), gain));
    for i in 0..n {
        x[i] = extract16(pshr32(mult16_16(g, iy[i]), k + 1)) as i16;
    }
}

fn extract_collapse_mask(iy: &[i32], n: usize, b: usize) -> u32 {
    if b <= 1 {
        return 1;
    }
    let n0 = n / b;
    let mut collapse_mask = 0_u32;
    for i in 0..b {
        let mut tmp = 0_i32;
        for j in 0..n0 {
            tmp |= iy[i * n0 + j];
        }
        collapse_mask |= u32::from(tmp != 0) << i;
    }
    collapse_mask
}

/// `op_pvq_search_c`; returns `yy`.
fn op_pvq_search(x: &mut [i16], iy: &mut [i32], k: i32, n: usize) -> i32 {
    let mut y = vec![0_i16; n];
    let mut signx = vec![0_i32; n];
    let mut sum = 0_i32;
    for j in 0..n {
        signx[j] = i32::from(x[j] < 0);
        x[j] = x[j].wrapping_abs();
        iy[j] = 0;
    }
    let mut xy = 0_i32;
    let mut yy = 0_i32;
    let mut pulses_left = k;
    if k > (n as i32 >> 1) {
        for &v in x.iter().take(n) {
            sum += i32::from(v);
        }
        if sum <= k {
            x[0] = qconst16(1.0, 14) as i16;
            for v in x.iter_mut().take(n).skip(1) {
                *v = 0;
            }
            sum = qconst16(1.0, 14);
        }
        let rcp = extract16(mult16_32_q16(k, celt_rcp(sum)));
        for j in 0..n {
            iy[j] = mult16_16_q15(i32::from(x[j]), rcp);
            y[j] = iy[j] as i16;
            yy = extract16(mac16_16(yy, i32::from(y[j]), i32::from(y[j])));
            xy = mac16_16(xy, i32::from(x[j]), i32::from(y[j]));
            y[j] = y[j].wrapping_mul(2);
            pulses_left -= iy[j];
        }
    }
    if pulses_left > n as i32 + 3 {
        let tmp = pulses_left;
        yy = extract16(mac16_16(yy, tmp, tmp));
        yy = extract16(mac16_16(yy, tmp, i32::from(y[0])));
        iy[0] += pulses_left;
        pulses_left = 0;
    }
    for i in 0..pulses_left {
        let rshift = 1 + celt_ilog2(k - pulses_left + i + 1);
        let mut best_id = 0;
        yy = extract16(yy + 1);
        let mut rxy = extract16(xy.wrapping_add(i32::from(x[0])) >> rshift);
        let mut ryy = extract16(yy + i32::from(y[0]));
        rxy = extract16(mult16_16_q15(rxy, rxy));
        let mut best_den = ryy;
        let mut best_num = rxy;
        for j in 1..n {
            rxy = extract16(xy.wrapping_add(i32::from(x[j])) >> rshift);
            ryy = extract16(yy + i32::from(y[j]));
            rxy = extract16(mult16_16_q15(rxy, rxy));
            if mult16_16(best_den, rxy) > mult16_16(ryy, best_num) {
                best_den = ryy;
                best_num = rxy;
                best_id = j;
            }
        }
        xy = xy.wrapping_add(i32::from(x[best_id]));
        yy = extract16(yy + i32::from(y[best_id]));
        y[best_id] = y[best_id].wrapping_add(2);
        iy[best_id] += 1;
    }
    for j in 0..n {
        iy[j] = (iy[j] ^ -signx[j]) + signx[j];
    }
    yy
}

/// `CELT_PVQ_U(n, k)` for the ranges PVQ uses (saturating beyond 32 bits,
/// which valid codebooks never reach).
fn pvq_u(n: usize, k: usize) -> u32 {
    const MAX_N: usize = 177;
    const MAX_K: usize = 131;
    static TABLE: OnceLock<Vec<u64>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut u = vec![0_u64; MAX_N * MAX_K];
        u[0] = 1;
        for n in 1..MAX_N {
            for k in 1..MAX_K {
                let v = u[(n - 1) * MAX_K + k]
                    .saturating_add(u[n * MAX_K + k - 1])
                    .saturating_add(u[(n - 1) * MAX_K + k - 1]);
                u[n * MAX_K + k] = v.min(u64::from(u32::MAX) + 1);
            }
        }
        u
    });
    table[n * MAX_K + k] as u32
}

fn icwrs(n: usize, y: &[i32]) -> u32 {
    let mut j = n - 1;
    let mut i = u32::from(y[j] < 0);
    let mut k = y[j].unsigned_abs() as usize;
    loop {
        j -= 1;
        i = i.wrapping_add(pvq_u(n - j, k));
        k += y[j].unsigned_abs() as usize;
        if y[j] < 0 {
            i = i.wrapping_add(pvq_u(n - j, k + 1));
        }
        if j == 0 {
            break;
        }
    }
    i
}

/// `encode_pulses`.
pub(super) fn encode_pulses(y: &[i32], n: usize, k: usize, enc: &mut RangeEncoder) {
    let v = pvq_u(n, k).wrapping_add(pvq_u(n, k + 1));
    let _ = enc.ec_enc_uint(icwrs(n, y), v);
}

/// `alg_quant`.
#[allow(clippy::too_many_arguments)]
pub(super) fn alg_quant(
    x: &mut [i16],
    n: usize,
    k: i32,
    spread: i32,
    b: usize,
    enc: &mut RangeEncoder,
    gain: i32,
    resynth: bool,
) -> u32 {
    let mut iy = vec![0_i32; n + 3];
    exp_rotation(x, n, 1, b, k, spread);
    let yy = op_pvq_search(x, &mut iy, k, n);
    encode_pulses(&iy, n, k as usize, enc);
    if resynth {
        normalise_residual(&iy, x, n, yy, gain);
        exp_rotation(x, n, -1, b, k, spread);
    }
    extract_collapse_mask(&iy, n, b)
}

/// `renormalise_vector`.
pub(super) fn renormalise_vector(x: &mut [i16], n: usize, gain: i32) {
    let e = EPSILON.wrapping_add(celt_inner_prod(x, x, n));
    let k = celt_ilog2(e) >> 1;
    let t = vshr32(e, 2 * (k - 7));
    let g = extract16(mult32_32_q31(celt_rsqrt_norm(t), gain));
    for v in x.iter_mut().take(n) {
        *v = extract16(pshr32(mult16_16(g, i32::from(*v)), k + 1)) as i16;
    }
}

/// `stereo_itheta`.
pub(super) fn stereo_itheta(x: &[i16], y: &[i16], stereo: bool, n: usize) -> i32 {
    let mut emid = EPSILON;
    let mut eside = EPSILON;
    if stereo {
        for i in 0..n {
            let xi = i32::from(x[i] >> 1);
            let yi = i32::from(y[i] >> 1);
            let m = extract16(xi + yi);
            let s = extract16(xi - yi);
            emid = mac16_16(emid, m, m);
            eside = mac16_16(eside, s, s);
        }
    } else {
        emid = emid.wrapping_add(celt_inner_prod(x, x, n));
        eside = eside.wrapping_add(celt_inner_prod(y, y, n));
    }
    let mid = extract16(celt_sqrt(emid));
    let side = extract16(celt_sqrt(eside));
    mult16_16_q15(qconst16(0.63662, 15), celt_atan2p(side, mid))
}
