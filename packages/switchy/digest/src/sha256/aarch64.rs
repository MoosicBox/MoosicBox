//! Block compression with the `ARMv8` cryptography extension's SHA-256 instructions.

use core::arch::aarch64::{
    uint32x4_t, vaddq_u32, vld1q_u8, vld1q_u32, vreinterpretq_u32_u8, vrev32q_u8, vsha256h2q_u32,
    vsha256hq_u32, vsha256su0q_u32, vsha256su1q_u32, vst1q_u32,
};

use super::{BLOCK_LEN, ROUND_CONSTANTS};

/// Whether this CPU has the instructions [`compress`] uses (a fixed property of the machine).
#[cfg(feature = "std")]
pub(super) fn supported() -> bool {
    std::arch::is_aarch64_feature_detected!("sha2")
}

/// Whether this CPU has the instructions [`compress`] uses: without `std` this module is only
/// built when the target enables them (see `build.rs`).
#[cfg(not(feature = "std"))]
pub(super) const fn supported() -> bool {
    true
}

/// # Safety
///
/// The CPU must have the `sha2` feature ([`supported`]).
#[target_feature(enable = "sha2")]
pub(super) unsafe fn compress(state: &mut [u32; 8], blocks: &[[u8; BLOCK_LEN]]) {
    let (abcd_words, efgh_words) = state.split_at_mut(4);
    // SAFETY: each half of the state is four initialized words.
    let (mut abcd, mut efgh) = unsafe {
        (
            vld1q_u32(abcd_words.as_ptr()),
            vld1q_u32(efgh_words.as_ptr()),
        )
    };

    let (first, rest) = ROUND_CONSTANTS
        .as_chunks::<4>()
        .0
        .split_first()
        .expect("sixteen groups of round constants");
    for block in blocks {
        let (initial_abcd, initial_efgh) = (abcd, efgh);
        let words = block.as_chunks::<16>().0;
        let mut schedule: [uint32x4_t; 4] = core::array::from_fn(|at| {
            // SAFETY: `words[at]` is sixteen initialized bytes.
            let bytes = unsafe { vld1q_u8(words[at].as_ptr()) };
            vreinterpretq_u32_u8(vrev32q_u8(bytes))
        });
        sixteen_rounds(&mut abcd, &mut efgh, first, schedule);
        for constants in rest {
            schedule = next_schedule(schedule);
            sixteen_rounds(&mut abcd, &mut efgh, constants, schedule);
        }
        abcd = vaddq_u32(abcd, initial_abcd);
        efgh = vaddq_u32(efgh, initial_efgh);
    }

    // SAFETY: each half of the state is four writable words.
    unsafe {
        vst1q_u32(abcd_words.as_mut_ptr(), abcd);
        vst1q_u32(efgh_words.as_mut_ptr(), efgh);
    }
}

/// Sixteen rounds, four per vector of message words.
#[target_feature(enable = "sha2")]
#[inline]
fn sixteen_rounds(
    abcd: &mut uint32x4_t,
    efgh: &mut uint32x4_t,
    constants: &[[u32; 4]; 4],
    schedule: [uint32x4_t; 4],
) {
    for (constants, words) in constants.iter().zip(schedule) {
        // SAFETY: `constants` is four initialized words.
        let input = vaddq_u32(words, unsafe { vld1q_u32(constants.as_ptr()) });
        let previous_abcd = *abcd;
        *abcd = vsha256hq_u32(*abcd, *efgh, input);
        *efgh = vsha256h2q_u32(*efgh, previous_abcd, input);
    }
}

/// The next sixteen message words W(t) from the previous sixteen.
#[target_feature(enable = "sha2")]
#[inline]
fn next_schedule([w0, w1, w2, w3]: [uint32x4_t; 4]) -> [uint32x4_t; 4] {
    let w4 = vsha256su1q_u32(vsha256su0q_u32(w0, w1), w2, w3);
    let w5 = vsha256su1q_u32(vsha256su0q_u32(w1, w2), w3, w4);
    let w6 = vsha256su1q_u32(vsha256su0q_u32(w2, w3), w4, w5);
    let w7 = vsha256su1q_u32(vsha256su0q_u32(w3, w4), w5, w6);
    [w4, w5, w6, w7]
}
