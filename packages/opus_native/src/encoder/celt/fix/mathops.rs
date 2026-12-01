//! Fixed-point `celt/mathops.{c,h}`.

use super::macros::{
    DB_SHIFT, add16, celt_ilog2, ec_ilog, extract16, mult16_16_p15, mult16_16_q15, mult16_32_q15,
    mult32_32_q31, pshr32, round16, shl16, shl32, sub16, vshr32,
};

/// `isqrt32`: `floor(sqrt(val))` for `val > 0`.
pub(super) const fn isqrt32(mut val: u32) -> u32 {
    let mut g = 0_u32;
    let mut bshift = (ec_ilog(val) - 1) >> 1;
    let mut b = 1_u32 << bshift;
    loop {
        let t = ((g << 1) + b) << bshift;
        if t <= val {
            g += b;
            val -= t;
        }
        b >>= 1;
        bshift -= 1;
        if bshift < 0 {
            break;
        }
    }
    g
}

/// `celt_rcp`: reciprocal (Q15 input, Q16 output), `x > 0`.
pub(super) const fn celt_rcp(x: i32) -> i32 {
    let i = celt_ilog2(x);
    let n = extract16(vshr32(x, i - 15) - 32768);
    let mut r = add16(30840, mult16_16_q15(-15420, n));
    r = extract16(sub16(
        r,
        mult16_16_q15(r, add16(mult16_16_q15(r, n), add16(r, -32768))),
    ));
    r = extract16(sub16(
        r,
        add16(
            1,
            mult16_16_q15(r, add16(mult16_16_q15(r, n), add16(r, -32768))),
        ),
    ));
    vshr32(r, i - 16)
}

/// `celt_div(a, b)`.
pub(super) const fn celt_div(a: i32, b: i32) -> i32 {
    mult32_32_q31(a, celt_rcp(b))
}

/// `frac_div32_q29`.
pub(super) const fn frac_div32_q29(a: i32, b: i32) -> i32 {
    let shift = celt_ilog2(b) - 29;
    let a = vshr32(a, shift);
    let b = vshr32(b, shift);
    let rcp = round16(celt_rcp(round16(b, 16)), 3);
    let result = mult16_32_q15(rcp, a);
    let rem = pshr32(a, 2).wrapping_sub(mult32_32_q31(result, b));
    result.wrapping_add(shl32(mult16_32_q15(rcp, rem), 2))
}

/// `frac_div32`.
pub(super) const fn frac_div32(a: i32, b: i32) -> i32 {
    let result = frac_div32_q29(a, b);
    if result >= 536_870_912 {
        2_147_483_647
    } else if result <= -536_870_912 {
        -2_147_483_647
    } else {
        shl32(result, 2)
    }
}

/// `celt_rsqrt_norm`: reciprocal sqrt in [0.25, 1) (Q16 in, Q14 out).
pub(super) const fn celt_rsqrt_norm(x: i32) -> i32 {
    let n = extract16(x - 32768);
    let r = add16(
        23557,
        mult16_16_q15(n, add16(-13490, mult16_16_q15(n, 6713))),
    );
    let r2 = mult16_16_q15(r, r);
    let y = shl16(sub16(add16(mult16_16_q15(r2, n), r2), 16384), 1);
    add16(
        r,
        mult16_16_q15(r, mult16_16_q15(y, sub16(mult16_16_q15(y, 12288), 16384))),
    )
}

/// `celt_sqrt` (QX input, QX/2 output).
pub(super) const fn celt_sqrt(x: i32) -> i32 {
    const C: [i32; 6] = [23171, 11574, -2901, 1592, -1002, 336];
    if x == 0 {
        return 0;
    } else if x >= 1_073_741_824 {
        return 32767;
    }
    let k = (celt_ilog2(x) >> 1) - 7;
    let x = vshr32(x, 2 * k);
    let n = extract16(x - 32768);
    let rt = C[0]
        + mult16_16_q15(
            n,
            add16(
                C[1],
                mult16_16_q15(
                    n,
                    add16(
                        C[2],
                        mult16_16_q15(
                            n,
                            add16(C[3], mult16_16_q15(n, add16(C[4], mult16_16_q15(n, C[5])))),
                        ),
                    ),
                ),
            ),
        );
    vshr32(rt, 7 - k)
}

const fn celt_cos_pi_2(x: i32) -> i32 {
    const L1: i32 = 32767;
    const L2: i32 = -7651;
    const L3: i32 = 8277;
    const L4: i32 = -626;
    let x2 = mult16_16_p15(x, x);
    let inner =
        sub16(L1, x2) + mult16_16_p15(x2, L2 + mult16_16_p15(x2, L3 + mult16_16_p15(L4, x2)));
    add16(1, if inner < 32766 { inner } else { 32766 })
}

/// `celt_cos_norm`.
pub(super) const fn celt_cos_norm(x: i32) -> i32 {
    let mut x = x & 0x0001_ffff;
    if x > shl32(1, 16) {
        x = shl32(1, 17) - x;
    }
    if x & 0x0000_7fff != 0 {
        if x < shl32(1, 15) {
            celt_cos_pi_2(extract16(x))
        } else {
            -celt_cos_pi_2(extract16(65536 - x))
        }
    } else if x & 0x0000_ffff != 0 {
        0
    } else if x & 0x0001_ffff != 0 {
        -32767
    } else {
        32767
    }
}

/// `celt_log2`: base-2 log (Q14 input, Q10 output).
pub(super) const fn celt_log2(x: i32) -> i32 {
    const C: [i32; 5] = [-6801 + (1 << (13 - 10)), 15746, -5217, 2545, -1401];
    if x == 0 {
        return -32767;
    }
    let i = celt_ilog2(x);
    let n = extract16(vshr32(x, i - 15) - 32768 - 16384);
    let frac = add16(
        C[0],
        mult16_16_q15(
            n,
            add16(
                C[1],
                mult16_16_q15(
                    n,
                    add16(C[2], mult16_16_q15(n, add16(C[3], mult16_16_q15(n, C[4])))),
                ),
            ),
        ),
    );
    extract16(shl32(i - 13, 10) + (frac >> (14 - 10)))
}

/// `celt_log2_db` (non-QEXT): Q14 input, Q`DB_SHIFT` output.
pub(super) const fn celt_log2_db(x: i32) -> i32 {
    shl32(celt_log2(x), DB_SHIFT - 10)
}

const fn celt_exp2_frac(x: i32) -> i32 {
    const D0: i32 = 16383;
    const D1: i32 = 22804;
    const D2: i32 = 14819;
    const D3: i32 = 10204;
    let frac = shl16(x, 4);
    add16(
        D0,
        mult16_16_q15(
            frac,
            add16(D1, mult16_16_q15(frac, add16(D2, mult16_16_q15(D3, frac)))),
        ),
    )
}

/// `celt_exp2`: 2^x (Q10 input as `opus_val16`, Q16 output).
pub(super) const fn celt_exp2(x: i32) -> i32 {
    let x = extract16(x);
    let integer = x >> 10;
    if integer > 14 {
        return 0x7f00_0000;
    } else if integer < -15 {
        return 0;
    }
    let frac = extract16(celt_exp2_frac(extract16(x - shl16(integer, 10))));
    vshr32(frac, -integer - 2)
}

/// `celt_exp2_db` (non-QEXT).
pub(super) const fn celt_exp2_db(x: i32) -> i32 {
    celt_exp2(pshr32(x, DB_SHIFT - 10))
}

const fn celt_atan01(x: i32) -> i32 {
    const M1: i32 = 32767;
    const M2: i32 = -21;
    const M3: i32 = -11943;
    const M4: i32 = 4936;
    mult16_16_p15(
        x,
        M1 + mult16_16_p15(x, M2 + mult16_16_p15(x, M3 + mult16_16_p15(M4, x))),
    )
}

/// `celt_atan2p`: atan2 for positive inputs.
pub(super) const fn celt_atan2p(y: i32, x: i32) -> i32 {
    if y < x {
        let mut arg = celt_div(shl32(y, 15), x);
        if arg >= 32767 {
            arg = 32767;
        }
        extract16(celt_atan01(extract16(arg))) >> 1
    } else {
        let mut arg = celt_div(shl32(x, 15), y);
        if arg >= 32767 {
            arg = 32767;
        }
        25736 - (extract16(celt_atan01(extract16(arg))) >> 1)
    }
}
