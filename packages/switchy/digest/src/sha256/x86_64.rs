//! Block compression with Intel's SHA extensions (SHA-NI), after Intel's reference
//! implementation ("Intel SHA Extensions", 2013).
//!
//! The hardware keeps the eight working variables as two vectors, `ABEF` and `CDGH`, and runs
//! two rounds per `sha256rnds2`.

use core::arch::x86_64::{
    __m128i, _mm_add_epi32, _mm_alignr_epi8, _mm_blend_epi16, _mm_loadu_si128, _mm_set_epi64x,
    _mm_sha256msg1_epu32, _mm_sha256msg2_epu32, _mm_sha256rnds2_epu32, _mm_shuffle_epi8,
    _mm_shuffle_epi32, _mm_storeu_si128,
};

use super::{BLOCK_LEN, ROUND_CONSTANTS};

/// Whether this CPU has the instructions [`compress`] uses (a fixed property of the machine).
#[cfg(feature = "std")]
pub(super) fn supported() -> bool {
    std::arch::is_x86_feature_detected!("sha")
        && std::arch::is_x86_feature_detected!("sse2")
        && std::arch::is_x86_feature_detected!("ssse3")
        && std::arch::is_x86_feature_detected!("sse4.1")
}

/// Whether this CPU has the instructions [`compress`] uses: without `std` this module is only
/// built when the target enables them (see `build.rs`).
#[cfg(not(feature = "std"))]
pub(super) const fn supported() -> bool {
    true
}

/// # Safety
///
/// The CPU must have the `sha`, `sse2`, `ssse3` and `sse4.1` features ([`supported`]).
// `_mm_loadu_si128`/`_mm_storeu_si128` take unaligned pointers: the casts only name the
// vector type.
#[allow(clippy::cast_ptr_alignment)]
#[target_feature(enable = "sha,sse2,ssse3,sse4.1")]
pub(super) unsafe fn compress(state: &mut [u32; 8], blocks: &[[u8; BLOCK_LEN]]) {
    // Reverses the bytes of each 32-bit lane: message words are big-endian.
    let byte_swap = _mm_set_epi64x(0x0c0d_0e0f_0809_0a0b, 0x0405_0607_0001_0203);

    let (abcd_words, efgh_words) = state.split_at_mut(4);
    // SAFETY: each half of the state is four initialized words (sixteen bytes).
    let (dcba, hgfe) = unsafe {
        (
            _mm_loadu_si128(abcd_words.as_ptr().cast::<__m128i>()),
            _mm_loadu_si128(efgh_words.as_ptr().cast::<__m128i>()),
        )
    };
    let cdab = _mm_shuffle_epi32(dcba, 0xb1);
    let efgh = _mm_shuffle_epi32(hgfe, 0x1b);
    let mut abef = _mm_alignr_epi8(cdab, efgh, 8);
    let mut cdgh = _mm_blend_epi16(efgh, cdab, 0xf0);

    let (first, rest) = ROUND_CONSTANTS
        .as_chunks::<4>()
        .0
        .split_first()
        .expect("sixteen groups of round constants");
    for block in blocks {
        let (initial_abef, initial_cdgh) = (abef, cdgh);
        let words = block.as_chunks::<16>().0;
        let mut schedule: [__m128i; 4] = core::array::from_fn(|at| {
            // SAFETY: `words[at]` is sixteen initialized bytes.
            let bytes = unsafe { _mm_loadu_si128(words[at].as_ptr().cast::<__m128i>()) };
            _mm_shuffle_epi8(bytes, byte_swap)
        });
        sixteen_rounds(&mut abef, &mut cdgh, first, schedule);
        for constants in rest {
            schedule = next_schedule(schedule);
            sixteen_rounds(&mut abef, &mut cdgh, constants, schedule);
        }
        abef = _mm_add_epi32(abef, initial_abef);
        cdgh = _mm_add_epi32(cdgh, initial_cdgh);
    }

    let feba = _mm_shuffle_epi32(abef, 0x1b);
    let dchg = _mm_shuffle_epi32(cdgh, 0xb1);
    let dcba = _mm_blend_epi16(feba, dchg, 0xf0);
    let hgfe = _mm_alignr_epi8(dchg, feba, 8);
    // SAFETY: each half of the state is four writable words (sixteen bytes).
    unsafe {
        _mm_storeu_si128(abcd_words.as_mut_ptr().cast::<__m128i>(), dcba);
        _mm_storeu_si128(efgh_words.as_mut_ptr().cast::<__m128i>(), hgfe);
    }
}

/// Sixteen rounds, four per vector of message words.
// `_mm_loadu_si128` takes an unaligned pointer: the cast only names the vector type.
#[allow(clippy::cast_ptr_alignment)]
#[target_feature(enable = "sha,sse2,ssse3,sse4.1")]
#[inline]
fn sixteen_rounds(
    abef: &mut __m128i,
    cdgh: &mut __m128i,
    constants: &[[u32; 4]; 4],
    schedule: [__m128i; 4],
) {
    for (constants, words) in constants.iter().zip(schedule) {
        // SAFETY: `constants` is four initialized words (sixteen bytes).
        let constants = unsafe { _mm_loadu_si128(constants.as_ptr().cast::<__m128i>()) };
        let input = _mm_add_epi32(words, constants);
        *cdgh = _mm_sha256rnds2_epu32(*cdgh, *abef, input);
        *abef = _mm_sha256rnds2_epu32(*abef, *cdgh, _mm_shuffle_epi32(input, 0x0e));
    }
}

/// The next sixteen message words W(t) from the previous sixteen.
#[target_feature(enable = "sha,sse2,ssse3,sse4.1")]
#[inline]
fn next_schedule([w0, w1, w2, w3]: [__m128i; 4]) -> [__m128i; 4] {
    let w4 = schedule_step(w0, w1, w2, w3);
    let w5 = schedule_step(w1, w2, w3, w4);
    let w6 = schedule_step(w2, w3, w4, w5);
    let w7 = schedule_step(w3, w4, w5, w6);
    [w4, w5, w6, w7]
}

/// Four message words from the sixteen before them.
#[target_feature(enable = "sha,sse2,ssse3,sse4.1")]
#[inline]
fn schedule_step(w0: __m128i, w1: __m128i, w2: __m128i, w3: __m128i) -> __m128i {
    _mm_sha256msg2_epu32(
        _mm_add_epi32(_mm_sha256msg1_epu32(w0, w1), _mm_alignr_epi8(w3, w2, 4)),
        w3,
    )
}
