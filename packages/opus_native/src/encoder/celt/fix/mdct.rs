//! Forward MDCT (`clt_mdct_forward_c`, fixed point, non-QEXT) on the
//! decoder's `opus_fft_impl` and mode tables.

use super::macros::{celt_ilog2, mult16_32_q15, mult16_32_q16, pshr32};
use crate::celt::transform_tables::{
    FFT_BITREV60, FFT_BITREV120, FFT_BITREV240, FFT_BITREV480, MDCT_TWIDDLES960, WINDOW120,
};

/// `S_MUL(a, b)` = `MULT16_32_Q15(b, a)`.
#[inline]
fn s_mul(a: i32, b: i16) -> i32 {
    mult16_32_q15(i32::from(b), a)
}

/// One forward MDCT of `N = 1920 >> shift` points. `input` holds
/// `N/2 + 120` windowed-overlap samples; the `N/2` outputs are written to
/// `out[k * stride]`.
pub(super) fn clt_mdct_forward(input: &[i32], out: &mut [i32], shift: usize, stride: usize) {
    const OVERLAP: usize = 120;
    const SCALE: i32 = 17476;
    let n = 1920 >> shift;
    let n2 = n >> 1;
    let n4 = n >> 2;
    let trig_start = [0, 960, 1440, 1680][shift];
    let trig = &MDCT_TWIDDLES960[trig_start..];
    let bitrev: &[usize] = match shift {
        0 => &FFT_BITREV480,
        1 => &FFT_BITREV240,
        2 => &FFT_BITREV120,
        _ => &FFT_BITREV60,
    };
    let scale_shift = 8 - shift as i32 - 1;
    let window = &WINDOW120;
    let mut f = vec![0_i32; n2];
    {
        let mut xp1 = OVERLAP >> 1;
        let mut xp2 = n2 - 1 + (OVERLAP >> 1);
        let mut wp1 = OVERLAP >> 1;
        let mut wp2 = (OVERLAP >> 1) - 1;
        let mut yp = 0;
        let head = (OVERLAP + 3) >> 2;
        let mut i = 0;
        while i < head {
            f[yp] =
                s_mul(input[xp1 + n2], window[wp2]).wrapping_add(s_mul(input[xp2], window[wp1]));
            f[yp + 1] =
                s_mul(input[xp1], window[wp1]).wrapping_sub(s_mul(input[xp2 - n2], window[wp2]));
            yp += 2;
            xp1 += 2;
            xp2 -= 2;
            wp1 += 2;
            wp2 = wp2.wrapping_sub(2);
            i += 1;
        }
        wp1 = 0;
        wp2 = OVERLAP - 1;
        while i < n4 - head {
            f[yp] = input[xp2];
            f[yp + 1] = input[xp1];
            yp += 2;
            xp1 += 2;
            xp2 -= 2;
            i += 1;
        }
        while i < n4 {
            f[yp] =
                s_mul(input[xp2], window[wp2]).wrapping_sub(s_mul(input[xp1 - n2], window[wp1]));
            f[yp + 1] =
                s_mul(input[xp1], window[wp2]).wrapping_add(s_mul(input[xp2 + n2], window[wp1]));
            yp += 2;
            xp1 += 2;
            xp2 = xp2.wrapping_sub(2);
            wp1 += 2;
            wp2 = wp2.wrapping_sub(2);
            i += 1;
        }
    }
    let mut f2 = vec![(0_i32, 0_i32); n4];
    let mut maxval = 1_i32;
    for i in 0..n4 {
        let t0 = trig[i];
        let t1 = trig[n4 + i];
        let re = f[2 * i];
        let im = f[2 * i + 1];
        let yr = s_mul(re, t0).wrapping_sub(s_mul(im, t1));
        let yi = s_mul(im, t0).wrapping_add(s_mul(re, t1));
        let yc = (mult16_32_q16(SCALE, yr), mult16_32_q16(SCALE, yi));
        maxval = maxval.max(yc.0.wrapping_abs().max(yc.1.wrapping_abs()));
        f2[bitrev[i]] = yc;
    }
    let headroom = 0.max(scale_shift.min(28 - celt_ilog2(maxval)));
    crate::celt::kiss_fft(&mut f2, shift, (scale_shift - headroom) as u32);
    let mut yp1 = 0;
    let mut yp2 = stride * (n2 - 1);
    for (i, fp) in f2.iter().enumerate() {
        let t0 = trig[i];
        let t1 = trig[n4 + i];
        let yr = pshr32(s_mul(fp.1, t1).wrapping_sub(s_mul(fp.0, t0)), headroom);
        let yi = pshr32(s_mul(fp.0, t1).wrapping_add(s_mul(fp.1, t0)), headroom);
        out[yp1] = yr;
        out[yp2] = yi;
        yp1 += 2 * stride;
        yp2 = yp2.wrapping_sub(2 * stride);
    }
}
