//! CRC-32 with the `ARMv8` CRC-32 instructions or by PMULL folding (see `folding.rs`), and
//! Adler-32 with NEON, which every aarch64 CPU has.

use core::arch::aarch64::{
    __crc32b, __crc32d, uint8x16_t, uint32x4_t, vaddq_u32, vaddvq_u32, vaddw_high_u8, vaddw_u8,
    vdupq_n_u16, vdupq_n_u32, veorq_u8, vget_low_u8, vget_low_u16, vgetq_lane_u64, vld1q_u8,
    vld1q_u16, vmlal_high_u16, vmlal_u16, vmull_p64, vpadalq_u8, vpadalq_u16, vpaddlq_u8,
    vreinterpretq_u8_p128, vreinterpretq_u8_u32, vreinterpretq_u64_u8, vsetq_lane_u32, vshlq_n_u32,
};
use std::arch::is_aarch64_feature_detected;

use super::{ADLER_MOD, folding::fold, portable};

/// The shortest input the CRC-32 instructions take.
pub(super) const CRC_MIN: usize = 8;

/// The shortest input PMULL folding takes.
pub(super) const CRC_FOLD_MIN: usize = 128;

/// The shortest input NEON takes for Adler-32.
pub(super) const ADLER_MIN: usize = 64;

/// Whether this CPU has the instructions [`crc32`] uses (as below, a fixed property of the
/// machine).
pub(super) fn crc_supported() -> bool {
    is_aarch64_feature_detected!("crc")
}

/// Whether this CPU has the instructions [`crc32_pmull`] uses.
pub(super) fn pmull_supported() -> bool {
    // Rust's `aes` feature is both FEAT_AES and FEAT_PMULL.
    crc_supported() && is_aarch64_feature_detected!("aes")
}

/// The CRC-32 state after `bytes`, from the state `crc`.
///
/// # Safety
///
/// The CPU must have the `crc` feature ([`crc_supported`]).
#[target_feature(enable = "crc")]
pub(super) unsafe fn crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    let (words, rest) = bytes.as_chunks::<8>();
    for word in words {
        crc = __crc32d(crc, u64::from_le_bytes(*word));
    }
    for &byte in rest {
        crc = __crc32b(crc, byte);
    }
    crc
}

/// The CRC-32 state after `bytes`, from the state `crc`.
///
/// # Safety
///
/// The CPU must have the features of [`pmull_supported`].
#[target_feature(enable = "neon,aes,crc")]
pub(super) unsafe fn crc32_pmull(crc: u32, bytes: &[u8]) -> u32 {
    let (steps, rest) = bytes.as_chunks::<64>();
    let Some((first, steps)) = steps.split_first() else {
        // SAFETY: the caller promises the CRC-32 instructions too.
        return unsafe { crc32(crc, bytes) };
    };
    let mut x = lanes(first);
    let crc = vreinterpretq_u8_u32(vsetq_lane_u32::<0>(crc, vdupq_n_u32(0)));
    x[0] = veorq_u8(x[0], crc);
    let by_512 = const { fold(512) };
    for step in steps {
        for (x, data) in x.iter_mut().zip(lanes(step)) {
            *x = fold_onto(*x, by_512, data);
        }
    }
    let by_128 = const { fold(128) };
    let [mut folded, following @ ..] = x;
    for data in following {
        folded = fold_onto(folded, by_128, data);
    }
    let (blocks, rest) = rest.as_chunks::<16>();
    for block in blocks {
        folded = fold_onto(folded, by_128, load(block));
    }
    // The accumulator is sixteen bytes with the same remainder as everything before them.
    let folded = vreinterpretq_u64_u8(folded);
    let crc = __crc32d(0, vgetq_lane_u64::<0>(folded));
    let crc = __crc32d(crc, vgetq_lane_u64::<1>(folded));
    // SAFETY: the caller promises the CRC-32 instructions too.
    unsafe { crc32(crc, rest) }
}

#[target_feature(enable = "neon")]
#[inline]
fn load(bytes: &[u8; 16]) -> uint8x16_t {
    // SAFETY: `bytes` is sixteen initialized bytes.
    unsafe { vld1q_u8(bytes.as_ptr()) }
}

/// Sixty-four bytes as four vectors.
#[target_feature(enable = "neon")]
#[inline]
fn lanes(bytes: &[u8; 64]) -> [uint8x16_t; 4] {
    let lanes = bytes.as_chunks::<16>().0;
    [
        load(&lanes[0]),
        load(&lanes[1]),
        load(&lanes[2]),
        load(&lanes[3]),
    ]
}

/// `x` folded onto `data` by the multipliers for its low and high halves.
#[target_feature(enable = "neon,aes")]
#[inline]
fn fold_onto(x: uint8x16_t, [low, high]: [u64; 2], data: uint8x16_t) -> uint8x16_t {
    let x = vreinterpretq_u64_u8(x);
    veorq_u8(
        data,
        veorq_u8(
            vreinterpretq_u8_p128(vmull_p64(vgetq_lane_u64::<0>(x), low)),
            vreinterpretq_u8_p128(vmull_p64(vgetq_lane_u64::<1>(x), high)),
        ),
    )
}

/// The bytes of one Adler-32 step.
const ADLER_STEP: usize = 32;

/// The most steps whose sums cannot overflow 32 bits before reduction (zlib's `NMAX` bytes), nor
/// a column of bytes its 16 bits (173 * 255).
const ADLER_STEPS: usize = 5552 / ADLER_STEP;

/// How often each byte of a step counts in `b`: its distance from the end of the step.
const ADLER_WEIGHTS: [u16; ADLER_STEP] = {
    let mut weights = [0; ADLER_STEP];
    let mut at = 0;
    while at < ADLER_STEP {
        weights[at] = (ADLER_STEP - at) as u16;
        at += 1;
    }
    weights
};

/// The Adler-32 sums after `bytes`, from the sums `a` and `b` (each below the modulus).
pub(super) fn adler32_neon(mut a: u32, mut b: u32, bytes: &[u8]) -> (u32, u32) {
    let (steps, rest) = bytes.as_chunks::<ADLER_STEP>();
    for run in steps.chunks(ADLER_STEPS) {
        // SAFETY: NEON is part of every aarch64 target this module is built for.
        let (sum, weighted) = unsafe { adler_run(run) };
        let len = (run.len() * ADLER_STEP) as u32;
        b = (b + len * a + weighted) % ADLER_MOD;
        a = (a + sum) % ADLER_MOD;
    }
    portable::adler32(a, b, rest)
}

/// The sum of a run's bytes, and their sum weighted by distance from the end of the run.
#[target_feature(enable = "neon")]
fn adler_run(run: &[[u8; ADLER_STEP]]) -> (u32, u32) {
    // `sum` is the bytes so far and `before` adds up `sum` as it was before each step, so a
    // byte's weight is 32 for each later step plus its weight in its own, which the sums of
    // the 32 columns take at the end. Weighted totals stay below 2^32 for `NMAX` bytes.
    let (mut sum, mut before) = (vdupq_n_u32(0), vdupq_n_u32(0));
    let mut columns = [vdupq_n_u16(0); 4];
    for step in run {
        let halves = step.as_chunks::<16>().0;
        let (first, second) = (load(&halves[0]), load(&halves[1]));
        before = vaddq_u32(before, sum);
        sum = vpadalq_u16(sum, vpadalq_u8(vpaddlq_u8(first), second));
        columns = [
            vaddw_u8(columns[0], vget_low_u8(first)),
            vaddw_high_u8(columns[1], first),
            vaddw_u8(columns[2], vget_low_u8(second)),
            vaddw_high_u8(columns[3], second),
        ];
    }
    let mut weighted: uint32x4_t = vshlq_n_u32::<5>(before);
    for (column, weights) in columns.into_iter().zip(ADLER_WEIGHTS.as_chunks::<8>().0) {
        // SAFETY: `weights` is eight initialized 16-bit words.
        let weights = unsafe { vld1q_u16(weights.as_ptr()) };
        weighted = vmlal_u16(weighted, vget_low_u16(column), vget_low_u16(weights));
        weighted = vmlal_high_u16(weighted, column, weights);
    }
    (vaddvq_u32(sum), vaddvq_u32(weighted))
}
