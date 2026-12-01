//! libopus SILK encoder input resampler (`resampler.c`,
//! `resampler_private_down_FIR.c`, `resampler_private_AR2.c`,
//! `resampler_private_IIR_FIR.c`, `resampler_private_up2_HQ.c` and
//! `resampler_rom.c`): `silk_resampler_init(.., forEnc = 1)` and
//! `silk_resampler`, bit for bit.
//!
//! The encoder converts the API rate (8, 12, 16, 24 or 48 kHz) to the
//! internal rate (8, 12 or 16 kHz): a copy (with the encoder's input delay)
//! for equal rates, the AR2-plus-FIR down-sampler for lower internal rates
//! and the 2x all-pass plus FIR interpolator for higher ones.

use super::macros::{rshift_round, sat16, smlabb, smlawb, smulbb, smulwb};

const MAX_BATCH_SIZE_MS: usize = 10;
const DOWN_ORDER_FIR0: usize = 18;
const DOWN_ORDER_FIR1: usize = 24;
const DOWN_ORDER_FIR2: usize = 36;
const ORDER_FIR_12: usize = 8;

/// `silk_Resampler_3_4_COEFS`.
const COEFS_3_4: [i16; 2 + 3 * DOWN_ORDER_FIR0 / 2] = [
    -20694, -13867, -49, 64, 17, -157, 353, -496, 163, 11047, 22205, -39, 6, 91, -170, 186, 23,
    -896, 6336, 19928, -19, -36, 102, -89, -24, 328, -951, 2568, 15909,
];
/// `silk_Resampler_2_3_COEFS`.
const COEFS_2_3: [i16; 2 + 2 * DOWN_ORDER_FIR0 / 2] = [
    -14457, -14019, 64, 128, -122, 36, 310, -768, 584, 9267, 17733, 12, 128, 18, -142, 288, -117,
    -865, 4123, 14459,
];
/// `silk_Resampler_1_2_COEFS`.
const COEFS_1_2: [i16; 2 + DOWN_ORDER_FIR1 / 2] = [
    616, -14323, -10, 39, 58, -46, -84, 120, 184, -315, -541, 1284, 5380, 9024,
];
/// `silk_Resampler_1_3_COEFS`.
const COEFS_1_3: [i16; 2 + DOWN_ORDER_FIR2 / 2] = [
    16102, -15162, -13, 0, 20, 26, 5, -31, -43, -4, 65, 90, 7, -157, -248, -44, 593, 1583, 2612,
    3271,
];
/// `silk_Resampler_1_4_COEFS`.
const COEFS_1_4: [i16; 2 + DOWN_ORDER_FIR2 / 2] = [
    22500, -15099, 3, -14, -20, -15, 2, 25, 37, 25, -16, -71, -107, -79, 50, 292, 623, 982, 1288,
    1464,
];
/// `silk_Resampler_1_6_COEFS`.
const COEFS_1_6: [i16; 2 + DOWN_ORDER_FIR2 / 2] = [
    27540, -15257, 17, 12, 8, 1, -10, -22, -30, -32, -22, 3, 44, 100, 168, 243, 317, 381, 429, 455,
];
/// `silk_resampler_frac_FIR_12`.
const FRAC_FIR_12: [[i16; ORDER_FIR_12 / 2]; 12] = [
    [189, -600, 617, 30567],
    [117, -159, -1070, 29704],
    [52, 221, -2392, 28276],
    [-4, 529, -3350, 26341],
    [-48, 758, -3956, 23973],
    [-80, 905, -4235, 21254],
    [-99, 972, -4222, 18278],
    [-107, 967, -3957, 15143],
    [-103, 896, -3487, 11950],
    [-91, 773, -2865, 8798],
    [-71, 611, -2143, 5784],
    [-46, 425, -1375, 2996],
];
/// `silk_resampler_up2_hq_0` / `_1`.
const UP2_HQ_0: [i16; 3] = [1746, 14986, -26453]; // 39083 - 65536
const UP2_HQ_1: [i16; 3] = [6854, 25769, -9994]; // 55542 - 65536

/// `delay_matrix_enc`: rows 8/12/16/24/48 kHz in, columns 8/12/16 kHz out.
const DELAY_MATRIX_ENC: [[usize; 3]; 5] =
    [[6, 0, 3], [0, 7, 3], [0, 1, 10], [0, 2, 6], [18, 10, 12]];
/// `delay_matrix_dec`: rows 8/12/16 kHz in, columns 8/12/16/24/48 kHz out.
const DELAY_MATRIX_DEC: [[usize; 5]; 3] = [[4, 0, 2, 0, 0], [0, 9, 4, 7, 4], [0, 3, 12, 7, 7]];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Function {
    Copy,
    Up2Hq,
    IirFir,
    DownFir,
}

/// `silk_resampler_state_struct` (encoder side).
#[derive(Clone, Debug)]
pub struct Resampler {
    s_iir: [i32; 6],
    /// `sFIR`: the down-sampler keeps 32-bit samples, the interpolator
    /// 16-bit ones (the C union).
    s_fir: [i32; DOWN_ORDER_FIR2],
    delay_buf: [i16; 48],
    function: Function,
    batch_size: usize,
    inv_ratio_q16: i32,
    fir_order: usize,
    fir_fracs: i32,
    fs_in_khz: usize,
    fs_out_khz: usize,
    input_delay: usize,
    coefs: &'static [i16],
}

const fn rate_id(hz: usize) -> usize {
    match hz {
        8000 => 0,
        12000 => 1,
        16000 => 2,
        24000 => 3,
        _ => 4,
    }
}

impl Resampler {
    /// `silk_resampler_init(fs_hz_in, fs_hz_out, forEnc = 1)`: `fs_hz_in`
    /// 8, 12, 16, 24 or 48 kHz; `fs_hz_out` 8, 12 or 16 kHz.
    ///
    /// # Panics
    /// * Panics for any other rate pair (as libopus's `celt_assert`).
    #[must_use]
    pub fn new(fs_hz_in: usize, fs_hz_out: usize) -> Self {
        assert!(
            [8000, 12000, 16000, 24000, 48000].contains(&fs_hz_in)
                && [8000, 12000, 16000].contains(&fs_hz_out),
            "unsupported SILK encoder resampling {fs_hz_in} -> {fs_hz_out}"
        );
        Self::init(
            fs_hz_in,
            fs_hz_out,
            DELAY_MATRIX_ENC[rate_id(fs_hz_in)][rate_id(fs_hz_out)],
        )
    }

    /// `silk_resampler_init(fs_hz_in, fs_hz_out, forEnc = 0)`: `fs_hz_in`
    /// 8, 12 or 16 kHz; `fs_hz_out` 8, 12, 16, 24 or 48 kHz. The encoder
    /// uses it to bring its buffered input back to the API rate on an
    /// internal-rate switch (`silk_setup_resamplers`).
    ///
    /// # Panics
    /// * Panics for any other rate pair (as libopus's `celt_assert`).
    #[must_use]
    pub fn new_for_decoder(fs_hz_in: usize, fs_hz_out: usize) -> Self {
        assert!(
            [8000, 12000, 16000].contains(&fs_hz_in)
                && [8000, 12000, 16000, 24000, 48000].contains(&fs_hz_out),
            "unsupported SILK decoder resampling {fs_hz_in} -> {fs_hz_out}"
        );
        Self::init(
            fs_hz_in,
            fs_hz_out,
            DELAY_MATRIX_DEC[rate_id(fs_hz_in)][rate_id(fs_hz_out)],
        )
    }

    fn init(fs_hz_in: usize, fs_hz_out: usize, input_delay: usize) -> Self {
        let mut function = Function::Copy;
        let mut fir_fracs = 0;
        let mut fir_order = 0;
        let mut coefs: &'static [i16] = &[];
        let mut up2x = 0;
        if fs_hz_out > fs_hz_in {
            if fs_hz_out == 2 * fs_hz_in {
                function = Function::Up2Hq;
            } else {
                function = Function::IirFir;
                up2x = 1;
            }
        } else if fs_hz_out < fs_hz_in {
            function = Function::DownFir;
            (fir_fracs, fir_order, coefs) = if fs_hz_out * 4 == fs_hz_in * 3 {
                (3, DOWN_ORDER_FIR0, &COEFS_3_4[..])
            } else if fs_hz_out * 3 == fs_hz_in * 2 {
                (2, DOWN_ORDER_FIR0, &COEFS_2_3[..])
            } else if fs_hz_out * 2 == fs_hz_in {
                (1, DOWN_ORDER_FIR1, &COEFS_1_2[..])
            } else if fs_hz_out * 3 == fs_hz_in {
                (1, DOWN_ORDER_FIR2, &COEFS_1_3[..])
            } else if fs_hz_out * 4 == fs_hz_in {
                (1, DOWN_ORDER_FIR2, &COEFS_1_4[..])
            } else {
                (1, DOWN_ORDER_FIR2, &COEFS_1_6[..])
            };
        }
        let fs_in = fs_hz_in as i32;
        let fs_out = fs_hz_out as i32;
        let mut inv_ratio_q16 = ((fs_in << (14 + up2x)) / fs_out) << 2;
        while smulww(inv_ratio_q16, fs_out) < fs_in << up2x {
            inv_ratio_q16 += 1;
        }
        let fs_in_khz = fs_hz_in / 1000;
        Self {
            s_iir: [0; 6],
            s_fir: [0; DOWN_ORDER_FIR2],
            delay_buf: [0; 48],
            function,
            batch_size: fs_in_khz * MAX_BATCH_SIZE_MS,
            inv_ratio_q16,
            fir_order,
            fir_fracs,
            fs_in_khz,
            fs_out_khz: fs_hz_out / 1000,
            input_delay,
            coefs,
        }
    }

    /// `silk_resampler`: resamples `input` (at least 1 ms) into `out`
    /// (`input.len() * fs_out / fs_in` samples).
    pub fn process(&mut self, out: &mut [i16], input: &[i16]) {
        let in_khz = self.fs_in_khz;
        let out_khz = self.fs_out_khz;
        let in_len = input.len();
        assert!(
            in_len >= in_khz,
            "SILK resampler needs at least 1 ms of input"
        );
        let n_samples = in_khz - self.input_delay;
        let delay = self.input_delay;
        self.delay_buf[delay..delay + n_samples].copy_from_slice(&input[..n_samples]);
        let head: Vec<i16> = self.delay_buf[..in_khz].to_vec();
        let (first, rest) = out.split_at_mut(out_khz);
        let tail = &input[n_samples..in_len - in_khz + n_samples];
        match self.function {
            Function::Up2Hq => {
                up2_hq(&mut self.s_iir, first, &head);
                up2_hq(&mut self.s_iir, rest, tail);
            }
            Function::IirFir => {
                self.iir_fir(first, &head);
                self.iir_fir(rest, tail);
            }
            Function::DownFir => {
                self.down_fir(first, &head);
                self.down_fir(rest, tail);
            }
            Function::Copy => {
                first.copy_from_slice(&head);
                rest[..tail.len()].copy_from_slice(tail);
            }
        }
        self.delay_buf[..delay].copy_from_slice(&input[in_len - delay..]);
    }

    /// `silk_resampler_private_down_FIR`.
    fn down_fir(&mut self, mut out: &mut [i16], mut input: &[i16]) {
        let order = self.fir_order;
        let mut buf = vec![0_i32; self.batch_size + order];
        buf[..order].copy_from_slice(&self.s_fir[..order]);
        let fir_coefs = &self.coefs[2..];
        let index_increment_q16 = self.inv_ratio_q16;
        let mut in_len = input.len();
        let mut n_samples_in;
        loop {
            n_samples_in = in_len.min(self.batch_size);
            ar2(
                &mut self.s_iir,
                &mut buf[order..order + n_samples_in],
                &input[..n_samples_in],
                self.coefs,
            );
            let max_index_q16 = (n_samples_in as i32) << 16;
            let written = down_fir_interpol(
                out,
                &buf,
                fir_coefs,
                order,
                self.fir_fracs,
                max_index_q16,
                index_increment_q16,
            );
            out = &mut out[written..];
            input = &input[n_samples_in..];
            in_len -= n_samples_in;
            if in_len > 1 {
                buf.copy_within(n_samples_in..n_samples_in + order, 0);
            } else {
                break;
            }
        }
        self.s_fir[..order].copy_from_slice(&buf[n_samples_in..n_samples_in + order]);
    }

    /// `silk_resampler_private_IIR_FIR`.
    fn iir_fir(&mut self, mut out: &mut [i16], mut input: &[i16]) {
        let mut buf = vec![0_i16; 2 * self.batch_size + ORDER_FIR_12];
        for (dst, &src) in buf[..ORDER_FIR_12].iter_mut().zip(&self.s_fir) {
            *dst = src as i16;
        }
        let index_increment_q16 = self.inv_ratio_q16;
        let mut in_len = input.len();
        let mut n_samples_in;
        loop {
            n_samples_in = in_len.min(self.batch_size);
            up2_hq(
                &mut self.s_iir,
                &mut buf[ORDER_FIR_12..ORDER_FIR_12 + 2 * n_samples_in],
                &input[..n_samples_in],
            );
            let max_index_q16 = (n_samples_in as i32) << (16 + 1);
            let written = iir_fir_interpol(out, &buf, max_index_q16, index_increment_q16);
            out = &mut out[written..];
            input = &input[n_samples_in..];
            in_len -= n_samples_in;
            if in_len > 0 {
                buf.copy_within(n_samples_in << 1..(n_samples_in << 1) + ORDER_FIR_12, 0);
            } else {
                break;
            }
        }
        for (dst, &src) in self.s_fir[..ORDER_FIR_12]
            .iter_mut()
            .zip(&buf[n_samples_in << 1..(n_samples_in << 1) + ORDER_FIR_12])
        {
            *dst = i32::from(src);
        }
    }
}

const fn smulww(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 16) as i32
}

/// `silk_resampler_private_AR2`: second-order AR filter, output in Q8.
fn ar2(s: &mut [i32; 6], out_q8: &mut [i32], input: &[i16], a_q14: &[i16]) {
    for (out, &x) in out_q8.iter_mut().zip(input) {
        let mut out32 = s[0].wrapping_add(i32::from(x) << 8);
        *out = out32;
        out32 <<= 2;
        s[0] = smlawb(s[1], out32, i32::from(a_q14[0]));
        s[1] = smulwb(out32, i32::from(a_q14[1]));
    }
}

/// `silk_resampler_private_down_FIR_INTERPOL`; returns the samples written.
fn down_fir_interpol(
    out: &mut [i16],
    buf: &[i32],
    fir_coefs: &[i16],
    fir_order: usize,
    fir_fracs: i32,
    max_index_q16: i32,
    index_increment_q16: i32,
) -> usize {
    let mut written = 0;
    let mut index_q16 = 0;
    while index_q16 < max_index_q16 {
        let p = &buf[(index_q16 >> 16) as usize..];
        let c = |k: usize| i32::from(fir_coefs[k]);
        let res_q6 = match fir_order {
            DOWN_ORDER_FIR0 => {
                let interpol_ind = smulwb(index_q16 & 0xFFFF, fir_fracs);
                let a = DOWN_ORDER_FIR0 / 2 * interpol_ind as usize;
                let b = DOWN_ORDER_FIR0 / 2 * (fir_fracs - 1 - interpol_ind) as usize;
                let mut r = smulwb(p[0], c(a));
                for k in 1..9 {
                    r = smlawb(r, p[k], c(a + k));
                }
                for k in 0..9 {
                    r = smlawb(r, p[17 - k], c(b + k));
                }
                r
            }
            DOWN_ORDER_FIR1 => {
                let mut r = smulwb(p[0].wrapping_add(p[23]), c(0));
                for k in 1..12 {
                    r = smlawb(r, p[k].wrapping_add(p[23 - k]), c(k));
                }
                r
            }
            _ => {
                let mut r = smulwb(p[0].wrapping_add(p[35]), c(0));
                for k in 1..18 {
                    r = smlawb(r, p[k].wrapping_add(p[35 - k]), c(k));
                }
                r
            }
        };
        out[written] = sat16(rshift_round(res_q6, 6)) as i16;
        written += 1;
        index_q16 += index_increment_q16;
    }
    written
}

/// `silk_resampler_private_IIR_FIR_INTERPOL`; returns the samples written.
fn iir_fir_interpol(
    out: &mut [i16],
    buf: &[i16],
    max_index_q16: i32,
    index_increment_q16: i32,
) -> usize {
    let mut written = 0;
    let mut index_q16 = 0;
    while index_q16 < max_index_q16 {
        let table_index = smulwb(index_q16 & 0xFFFF, 12) as usize;
        let p = &buf[(index_q16 >> 16) as usize..];
        let f = &FRAC_FIR_12[table_index];
        let g = &FRAC_FIR_12[11 - table_index];
        let x = |k: usize| i32::from(p[k]);
        let mut r = smulbb(x(0), i32::from(f[0]));
        r = smlabb(r, x(1), i32::from(f[1]));
        r = smlabb(r, x(2), i32::from(f[2]));
        r = smlabb(r, x(3), i32::from(f[3]));
        r = smlabb(r, x(4), i32::from(g[3]));
        r = smlabb(r, x(5), i32::from(g[2]));
        r = smlabb(r, x(6), i32::from(g[1]));
        r = smlabb(r, x(7), i32::from(g[0]));
        out[written] = sat16(rshift_round(r, 15)) as i16;
        written += 1;
        index_q16 += index_increment_q16;
    }
    written
}

/// `silk_resampler_private_up2_HQ`.
fn up2_hq(s: &mut [i32; 6], out: &mut [i16], input: &[i16]) {
    for (k, &x) in input.iter().enumerate() {
        let in32 = i32::from(x) << 10;
        for (phase, coefs) in [UP2_HQ_0, UP2_HQ_1].into_iter().enumerate() {
            let state = &mut s[3 * phase..3 * phase + 3];
            let y = in32.wrapping_sub(state[0]);
            let xx = smulwb(y, i32::from(coefs[0]));
            let out1 = state[0].wrapping_add(xx);
            state[0] = in32.wrapping_add(xx);
            let y = out1.wrapping_sub(state[1]);
            let xx = smulwb(y, i32::from(coefs[1]));
            let out2 = state[1].wrapping_add(xx);
            state[1] = out1.wrapping_add(xx);
            let y = out2.wrapping_sub(state[2]);
            let xx = smlawb(y, y, i32::from(coefs[2]));
            let out1 = state[2].wrapping_add(xx);
            state[2] = out2.wrapping_add(xx);
            out[2 * k + phase] = sat16(rshift_round(out1, 10)) as i16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Resampler;

    /// Every encoder rate pair against pinned C (`resampler_oracle.c`):
    /// persistent calls of 20, 20, 20, 10, 10 and 10 ms of full-scale noise.
    #[test]
    fn encoder_rate_pairs_match_pinned_c() {
        let bytes = include_bytes!("reference/resampler.pcm");
        let mut cursor = 0;
        for input_hz in [8000_usize, 12000, 16000, 24000, 48000] {
            for output_hz in [8000_usize, 12000, 16000] {
                let mut state = Resampler::new(input_hz, output_hz);
                let mut position = 0_u32;
                for (call, ms) in [20, 20, 20, 10, 10, 10].into_iter().enumerate() {
                    let input: Vec<i16> = (0..input_hz / 1000 * ms)
                        .map(|_| {
                            let v = position.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                            position += 1;
                            ((v >> 16).cast_signed() - 32768) as i16
                        })
                        .collect();
                    let mut actual = vec![0_i16; output_hz / 1000 * ms];
                    state.process(&mut actual, &input);
                    let expected: Vec<i16> = bytes[cursor..cursor + actual.len() * 2]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| i16::from_le_bytes(*b))
                        .collect();
                    cursor += actual.len() * 2;
                    let first = actual.iter().zip(&expected).position(|(a, b)| a != b);
                    assert!(
                        first.is_none(),
                        "{input_hz}->{output_hz} call {call}: first difference at {first:?}"
                    );
                }
            }
        }
        assert_eq!(cursor, bytes.len());
    }
}
