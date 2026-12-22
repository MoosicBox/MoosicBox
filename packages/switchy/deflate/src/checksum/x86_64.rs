//! CRC-32 by PCLMULQDQ or VPCLMULQDQ folding with a Barrett reduction (see `folding.rs`), and
//! Adler-32 with AVX2.

use core::arch::x86_64::{
    __m128i, __m256i, __m512i, _mm_and_si128, _mm_clmulepi64_si128, _mm_cvtsi32_si128,
    _mm_extract_epi32, _mm_loadu_si128, _mm_set_epi64x, _mm_setr_epi32, _mm_srli_si128,
    _mm_xor_si128, _mm256_add_epi32, _mm256_castsi256_si128, _mm256_clmulepi64_epi128,
    _mm256_extracti128_si256, _mm256_loadu_si256, _mm256_madd_epi16, _mm256_maddubs_epi16,
    _mm256_sad_epu8, _mm256_set_m128i, _mm256_set1_epi16, _mm256_setzero_si256, _mm256_slli_epi32,
    _mm256_storeu_si256, _mm256_xor_si256, _mm256_zextsi128_si256, _mm512_broadcast_i32x4,
    _mm512_clmulepi64_epi128, _mm512_extracti32x4_epi32, _mm512_loadu_si512,
    _mm512_ternarylogic_epi64, _mm512_xor_si512, _mm512_zextsi128_si512,
};
use std::arch::is_x86_feature_detected;

use super::{
    ADLER_MOD,
    folding::{BARRETT, FOLD_96_TO_64, fold},
    portable,
};

/// The shortest input folding is faster for than table lookups.
pub(super) const CRC_MIN: usize = 64;

/// The shortest input the VPCLMULQDQ backends take.
pub(super) const CRC_WIDE_MIN: usize = 256;

/// The shortest input AVX2 is faster for than the portable sums.
pub(super) const ADLER_MIN: usize = 64;

/// Whether this CPU has the instructions [`crc32_pclmul`] uses (as below, a fixed property of
/// the machine).
pub(super) fn pclmul_supported() -> bool {
    is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1")
}

/// Whether this CPU has the instructions [`crc32_vpclmul256`] uses.
pub(super) fn vpclmul256_supported() -> bool {
    pclmul_supported() && is_x86_feature_detected!("avx2") && is_x86_feature_detected!("vpclmulqdq")
}

/// Whether this CPU has the instructions [`crc32_vpclmul512`] uses.
pub(super) fn vpclmul512_supported() -> bool {
    vpclmul256_supported() && is_x86_feature_detected!("avx512f")
}

/// Whether this CPU has the instructions [`adler32_avx2`] uses.
pub(super) fn avx2_supported() -> bool {
    is_x86_feature_detected!("avx2")
}

// The `loadu` and `storeu` intrinsics take unaligned pointers: the casts only name the vector
// type.
#[allow(clippy::cast_ptr_alignment)]
#[target_feature(enable = "sse2")]
#[inline]
fn load128(bytes: &[u8; 16]) -> __m128i {
    // SAFETY: `bytes` is sixteen initialized bytes.
    unsafe { _mm_loadu_si128(bytes.as_ptr().cast::<__m128i>()) }
}

#[allow(clippy::cast_ptr_alignment)]
#[target_feature(enable = "avx2")]
#[inline]
fn load256(bytes: &[u8; 32]) -> __m256i {
    // SAFETY: `bytes` is thirty-two initialized bytes.
    unsafe { _mm256_loadu_si256(bytes.as_ptr().cast::<__m256i>()) }
}

#[allow(clippy::cast_ptr_alignment)]
#[target_feature(enable = "avx512f")]
#[inline]
fn load512(bytes: &[u8; 64]) -> __m512i {
    // SAFETY: `bytes` is sixty-four initialized bytes.
    unsafe { _mm512_loadu_si512(bytes.as_ptr().cast::<__m512i>()) }
}

/// `[low, high]` as a vector.
#[target_feature(enable = "sse2")]
#[inline]
fn pair([low, high]: [u64; 2]) -> __m128i {
    _mm_set_epi64x(high.cast_signed(), low.cast_signed())
}

/// The CRC-32 state after `bytes`, from the state `crc`.
///
/// # Safety
///
/// The CPU must have the features of [`pclmul_supported`].
#[target_feature(enable = "pclmulqdq,sse4.1")]
pub(super) unsafe fn crc32_pclmul(crc: u32, bytes: &[u8]) -> u32 {
    let (steps, rest) = bytes.as_chunks::<64>();
    let Some((first, steps)) = steps.split_first() else {
        return portable::crc32(crc, bytes);
    };
    let mut x = lanes128(first);
    x[0] = _mm_xor_si128(x[0], _mm_cvtsi32_si128(crc.cast_signed()));
    let by_512 = pair(const { fold(512) });
    for step in steps {
        for (x, data) in x.iter_mut().zip(lanes128(step)) {
            *x = fold128(*x, by_512, data);
        }
    }
    finish128(x, rest)
}

/// Sixty-four bytes as four vectors.
#[target_feature(enable = "sse2")]
#[inline]
fn lanes128(bytes: &[u8; 64]) -> [__m128i; 4] {
    let lanes = bytes.as_chunks::<16>().0;
    [
        load128(&lanes[0]),
        load128(&lanes[1]),
        load128(&lanes[2]),
        load128(&lanes[3]),
    ]
}

/// `x` folded onto `data` by the multipliers in `by`.
#[target_feature(enable = "pclmulqdq,sse4.1")]
#[inline]
fn fold128(x: __m128i, by: __m128i, data: __m128i) -> __m128i {
    _mm_xor_si128(
        data,
        _mm_xor_si128(
            _mm_clmulepi64_si128::<0x00>(x, by),
            _mm_clmulepi64_si128::<0x11>(x, by),
        ),
    )
}

/// The state after four consecutive accumulators and then the `rest` of the input.
#[target_feature(enable = "pclmulqdq,sse4.1")]
#[inline]
fn finish128(x: [__m128i; 4], rest: &[u8]) -> u32 {
    let by_128 = pair(const { fold(128) });
    let [mut folded, following @ ..] = x;
    for data in following {
        folded = fold128(folded, by_128, data);
    }
    let (blocks, rest) = rest.as_chunks::<16>();
    for block in blocks {
        folded = fold128(folded, by_128, load128(block));
    }

    // 128 bits to 96 to 64, then Barrett's reduction to the 32-bit remainder.
    let low_words = _mm_setr_epi32(!0, 0, !0, 0);
    let folded = _mm_xor_si128(
        _mm_srli_si128::<8>(folded),
        _mm_clmulepi64_si128::<0x10>(folded, by_128),
    );
    let folded = _mm_xor_si128(
        _mm_srli_si128::<4>(folded),
        _mm_clmulepi64_si128::<0x00>(_mm_and_si128(folded, low_words), pair([FOLD_96_TO_64, 0])),
    );
    let barrett = pair(BARRETT);
    let quotient = _mm_clmulepi64_si128::<0x10>(_mm_and_si128(folded, low_words), barrett);
    let multiple = _mm_clmulepi64_si128::<0x00>(_mm_and_si128(quotient, low_words), barrett);
    let crc = _mm_extract_epi32::<1>(_mm_xor_si128(folded, multiple)).cast_unsigned();
    portable::crc32(crc, rest)
}

/// The CRC-32 state after `bytes`, from the state `crc`.
///
/// # Safety
///
/// The CPU must have the features of [`vpclmul256_supported`].
#[target_feature(enable = "avx2,vpclmulqdq,pclmulqdq,sse4.1")]
pub(super) unsafe fn crc32_vpclmul256(crc: u32, bytes: &[u8]) -> u32 {
    let (steps, rest) = bytes.as_chunks::<128>();
    let Some((first, steps)) = steps.split_first() else {
        // SAFETY: the caller promises PCLMULQDQ and SSE4.1 too.
        return unsafe { crc32_pclmul(crc, bytes) };
    };
    let mut x = lanes256(first);
    x[0] = _mm256_xor_si256(
        x[0],
        _mm256_zextsi128_si256(_mm_cvtsi32_si128(crc.cast_signed())),
    );
    let by_1024 = pair(const { fold(1024) });
    let by_1024 = _mm256_set_m128i(by_1024, by_1024);
    for step in steps {
        for (x, data) in x.iter_mut().zip(lanes256(step)) {
            *x = fold256(*x, by_1024, data);
        }
    }
    let by_512 = pair(const { fold(512) });
    let by_512 = _mm256_set_m128i(by_512, by_512);
    let [x0, x1, x2, x3] = x;
    let mut x = [fold256(x0, by_512, x2), fold256(x1, by_512, x3)];
    let (steps, rest) = rest.as_chunks::<64>();
    for step in steps {
        let halves = step.as_chunks::<32>().0;
        x = [
            fold256(x[0], by_512, load256(&halves[0])),
            fold256(x[1], by_512, load256(&halves[1])),
        ];
    }
    finish128(
        [
            _mm256_castsi256_si128(x[0]),
            _mm256_extracti128_si256::<1>(x[0]),
            _mm256_castsi256_si128(x[1]),
            _mm256_extracti128_si256::<1>(x[1]),
        ],
        rest,
    )
}

/// 128 bytes as four vectors.
#[target_feature(enable = "avx2")]
#[inline]
fn lanes256(bytes: &[u8; 128]) -> [__m256i; 4] {
    let lanes = bytes.as_chunks::<32>().0;
    [
        load256(&lanes[0]),
        load256(&lanes[1]),
        load256(&lanes[2]),
        load256(&lanes[3]),
    ]
}

/// Each 128-bit lane of `x` folded onto `data`'s by the multipliers in `by`.
#[target_feature(enable = "avx2,vpclmulqdq")]
#[inline]
fn fold256(x: __m256i, by: __m256i, data: __m256i) -> __m256i {
    _mm256_xor_si256(
        data,
        _mm256_xor_si256(
            _mm256_clmulepi64_epi128::<0x00>(x, by),
            _mm256_clmulepi64_epi128::<0x11>(x, by),
        ),
    )
}

/// The CRC-32 state after `bytes`, from the state `crc`.
///
/// # Safety
///
/// The CPU must have the features of [`vpclmul512_supported`].
#[target_feature(enable = "avx512f,avx2,vpclmulqdq,pclmulqdq,sse4.1")]
pub(super) unsafe fn crc32_vpclmul512(crc: u32, bytes: &[u8]) -> u32 {
    let (steps, rest) = bytes.as_chunks::<256>();
    let Some((first, steps)) = steps.split_first() else {
        // SAFETY: the caller promises PCLMULQDQ and SSE4.1 too.
        return unsafe { crc32_pclmul(crc, bytes) };
    };
    let mut x = lanes512(first);
    x[0] = _mm512_xor_si512(
        x[0],
        _mm512_zextsi128_si512(_mm_cvtsi32_si128(crc.cast_signed())),
    );
    let by_2048 = _mm512_broadcast_i32x4(pair(const { fold(2048) }));
    for step in steps {
        for (x, data) in x.iter_mut().zip(lanes512(step)) {
            *x = fold512(*x, by_2048, data);
        }
    }
    let by_512 = _mm512_broadcast_i32x4(pair(const { fold(512) }));
    let [mut folded, following @ ..] = x;
    for data in following {
        folded = fold512(folded, by_512, data);
    }
    let (steps, rest) = rest.as_chunks::<64>();
    for step in steps {
        folded = fold512(folded, by_512, load512(step));
    }
    finish128(
        [
            _mm512_extracti32x4_epi32::<0>(folded),
            _mm512_extracti32x4_epi32::<1>(folded),
            _mm512_extracti32x4_epi32::<2>(folded),
            _mm512_extracti32x4_epi32::<3>(folded),
        ],
        rest,
    )
}

/// 256 bytes as four vectors.
#[target_feature(enable = "avx512f")]
#[inline]
fn lanes512(bytes: &[u8; 256]) -> [__m512i; 4] {
    let lanes = bytes.as_chunks::<64>().0;
    [
        load512(&lanes[0]),
        load512(&lanes[1]),
        load512(&lanes[2]),
        load512(&lanes[3]),
    ]
}

/// Each 128-bit lane of `x` folded onto `data`'s by the multipliers in `by`.
#[target_feature(enable = "avx512f,vpclmulqdq")]
#[inline]
fn fold512(x: __m512i, by: __m512i, data: __m512i) -> __m512i {
    /// The truth table of `a ^ b ^ c`.
    const XOR3: i32 = 0x96;
    _mm512_ternarylogic_epi64::<XOR3>(
        data,
        _mm512_clmulepi64_epi128::<0x00>(x, by),
        _mm512_clmulepi64_epi128::<0x11>(x, by),
    )
}

/// The bytes of one Adler-32 step.
const ADLER_STEP: usize = 64;

/// The most steps whose sums cannot overflow 32 bits before reduction (zlib's `NMAX` bytes).
const ADLER_STEPS: usize = 5552 / ADLER_STEP;

/// How often each byte of a step counts in `b`: its distance from the end of the step.
const ADLER_WEIGHTS: [u8; ADLER_STEP] = {
    let mut weights = [0; ADLER_STEP];
    let mut at = 0;
    while at < ADLER_STEP {
        weights[at] = (ADLER_STEP - at) as u8;
        at += 1;
    }
    weights
};

/// The Adler-32 sums after `bytes`, from the sums `a` and `b` (each below the modulus).
///
/// # Safety
///
/// The CPU must have the `avx2` feature ([`avx2_supported`]).
#[target_feature(enable = "avx2")]
pub(super) unsafe fn adler32_avx2(mut a: u32, mut b: u32, bytes: &[u8]) -> (u32, u32) {
    let weights = ADLER_WEIGHTS.as_chunks::<32>().0;
    let weights = [load256(&weights[0]), load256(&weights[1])];
    let (zero, ones) = (_mm256_setzero_si256(), _mm256_set1_epi16(1));
    let (steps, rest) = bytes.as_chunks::<ADLER_STEP>();
    for run in steps.chunks(ADLER_STEPS) {
        // `sum` is the bytes so far, `before` adds up `sum` as it was before each step, and
        // `weighted` weighs each step's bytes: a' = a + sum, and
        // b' = b + 64 (steps a + before) + weighted. The totals are b's true value before
        // reduction, below 2^32 for a run of at most `NMAX` bytes, so no lane wraps either.
        let (mut sum, mut before, mut weighted) = (zero, zero, zero);
        for step in run {
            let halves = step.as_chunks::<32>().0;
            let (first, second) = (load256(&halves[0]), load256(&halves[1]));
            before = _mm256_add_epi32(before, sum);
            sum = _mm256_add_epi32(
                sum,
                _mm256_add_epi32(_mm256_sad_epu8(first, zero), _mm256_sad_epu8(second, zero)),
            );
            // Pairs of products are at most 255 * (64 + 63), within a signed 16-bit lane.
            weighted = _mm256_add_epi32(
                weighted,
                _mm256_add_epi32(
                    _mm256_madd_epi16(_mm256_maddubs_epi16(first, weights[0]), ones),
                    _mm256_madd_epi16(_mm256_maddubs_epi16(second, weights[1]), ones),
                ),
            );
        }
        let len = (run.len() * ADLER_STEP) as u32;
        let weighted = _mm256_add_epi32(weighted, _mm256_slli_epi32::<6>(before));
        b = (b + len * a + total(weighted)) % ADLER_MOD;
        a = (a + total(sum)) % ADLER_MOD;
    }
    portable::adler32(a, b, rest)
}

/// The sum of the eight 32-bit lanes.
#[allow(clippy::cast_ptr_alignment)]
#[target_feature(enable = "avx2")]
#[inline]
fn total(lanes: __m256i) -> u32 {
    let mut words = [0_u32; 8];
    // SAFETY: `words` is thirty-two writable bytes.
    unsafe { _mm256_storeu_si256(words.as_mut_ptr().cast::<__m256i>(), lanes) };
    words.iter().sum()
}
