//! Turning a generator's words into values: uniform ranges, whole-type values and booleans.
//!
//! Every algorithm here consumes the generator exactly as `rand` 0.8 did (same words, same
//! rejection loops, same float construction), so a seed recorded before this crate owned its
//! sampling draws the same values. `tests/replay.rs` freezes that.

use std::{
    cmp::Ordering,
    ops::{Range, RangeInclusive},
};

use crate::RandomSource;

/// A value drawn uniformly from all of its type's values ([`RngExt::random`]).
///
/// Integers take every value with equal probability; floats are uniform in `[0, 1)` with the
/// type's full precision; `bool` is a fair coin.
///
/// [`RngExt::random`]: crate::RngExt::random
pub trait Random: Sized {
    /// Draws one value.
    fn random<R: RandomSource + ?Sized>(rng: &mut R) -> Self;
}

macro_rules! random_via {
    ($($ty:ty => |$rng:ident| $body:expr),* $(,)?) => {
        $(
            impl Random for $ty {
                #[inline]
                #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                fn random<R: RandomSource + ?Sized>($rng: &mut R) -> Self {
                    $body
                }
            }
        )*
    };
}

random_via! {
    u8 => |rng| rng.next_u32() as u8,
    u16 => |rng| rng.next_u32() as u16,
    u32 => |rng| rng.next_u32(),
    u64 => |rng| rng.next_u64(),
    i8 => |rng| rng.next_u32() as i8,
    i16 => |rng| rng.next_u32() as i16,
    i32 => |rng| rng.next_u32() as i32,
    i64 => |rng| rng.next_u64() as i64,
    u128 => |rng| {
        let low = u128::from(rng.next_u64());
        (u128::from(rng.next_u64()) << 64) | low
    },
    i128 => |rng| u128::random(rng) as i128,
    // The most significant bit: the strongest bit of a weak generator.
    bool => |rng| (rng.next_u32() as i32) < 0,
    // 53 random bits scaled into [0, 1).
    f64 => |rng| {
        #[allow(clippy::cast_precision_loss)] // 53 bits: exact
        let fraction = (rng.next_u64() >> 11) as f64;
        fraction * (1.0 / 9_007_199_254_740_992.0) // 2^-53
    },
    // 24 random bits scaled into [0, 1).
    f32 => |rng| {
        #[allow(clippy::cast_precision_loss)] // 24 bits: exact
        let fraction = (rng.next_u32() >> 8) as f32;
        fraction * (1.0 / 16_777_216.0) // 2^-24
    },
}

#[cfg(target_pointer_width = "64")]
random_via!(usize => |rng| rng.next_u64() as usize, isize => |rng| rng.next_u64() as isize);
#[cfg(not(target_pointer_width = "64"))]
random_via!(usize => |rng| rng.next_u32() as usize, isize => |rng| rng.next_u32() as isize);

/// A type [`RngExt::gen_range`] can draw from a range of.
///
/// [`RngExt::gen_range`]: crate::RngExt::gen_range
pub trait SampleUniform: Sized + PartialOrd {
    /// Draws from `low..high`.
    ///
    /// # Panics
    ///
    /// * If `low >= high`
    fn sample_single<R: RandomSource + ?Sized>(low: Self, high: Self, rng: &mut R) -> Self;

    /// Draws from `low..=high`.
    ///
    /// # Panics
    ///
    /// * If `low > high`
    fn sample_single_inclusive<R: RandomSource + ?Sized>(
        low: Self,
        high: Self,
        rng: &mut R,
    ) -> Self;
}

/// A range [`RngExt::gen_range`] draws from: `a..b` or `a..=b`.
///
/// [`RngExt::gen_range`]: crate::RngExt::gen_range
pub trait SampleRange<T> {
    /// Draws one value from the range.
    fn sample_single<R: RandomSource + ?Sized>(self, rng: &mut R) -> T;

    /// Whether the range holds no value.
    fn is_empty(&self) -> bool;
}

impl<T: SampleUniform> SampleRange<T> for Range<T> {
    #[inline]
    fn sample_single<R: RandomSource + ?Sized>(self, rng: &mut R) -> T {
        T::sample_single(self.start, self.end, rng)
    }

    #[inline]
    fn is_empty(&self) -> bool {
        !matches!(self.start.partial_cmp(&self.end), Some(Ordering::Less))
    }
}

impl<T: SampleUniform> SampleRange<T> for RangeInclusive<T> {
    #[inline]
    fn sample_single<R: RandomSource + ?Sized>(self, rng: &mut R) -> T {
        let (low, high) = self.into_inner();
        T::sample_single_inclusive(low, high, rng)
    }

    #[inline]
    fn is_empty(&self) -> bool {
        !matches!(
            self.start().partial_cmp(self.end()),
            Some(Ordering::Less | Ordering::Equal)
        )
    }
}

/// Widening multiplication: `(high, low)` halves of the double-width product.
trait WideningMul: Sized {
    fn wmul(self, other: Self) -> (Self, Self);
}

macro_rules! widening_mul {
    ($($ty:ty => $wide:ty),*) => {
        $(
            impl WideningMul for $ty {
                #[inline]
                #[allow(clippy::cast_possible_truncation)] // splitting the product in halves
                fn wmul(self, other: Self) -> (Self, Self) {
                    let product = <$wide>::from(self) * <$wide>::from(other);
                    ((product >> <$ty>::BITS) as Self, product as Self)
                }
            }
        )*
    };
}

widening_mul!(u32 => u64, u64 => u128);

#[cfg(target_pointer_width = "64")]
impl WideningMul for usize {
    #[inline]
    #[allow(clippy::cast_possible_truncation)]
    fn wmul(self, other: Self) -> (Self, Self) {
        let (high, low) = (self as u64).wmul(other as u64);
        (high as Self, low as Self)
    }
}

#[cfg(not(target_pointer_width = "64"))]
impl WideningMul for usize {
    #[inline]
    #[allow(clippy::cast_possible_truncation)]
    fn wmul(self, other: Self) -> (Self, Self) {
        let (high, low) = (self as u32).wmul(other as u32);
        (high as Self, low as Self)
    }
}

/// Integers: a widening multiply of a full-width draw, rejecting draws from the biased zone
/// (Lemire's method, with `rand` 0.8's zone choice).
macro_rules! uniform_int {
    ($($ty:ty, $unsigned:ty, $large:ty);* $(;)?) => {
        $(
            impl SampleUniform for $ty {
                #[inline]
                fn sample_single<R: RandomSource + ?Sized>(low: Self, high: Self, rng: &mut R) -> Self {
                    assert!(low < high, "cannot sample empty range");
                    Self::sample_single_inclusive(low, high - 1, rng)
                }

                #[inline]
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    clippy::cast_sign_loss,
                    clippy::cast_lossless,
                    trivial_numeric_casts,
                )]
                fn sample_single_inclusive<R: RandomSource + ?Sized>(
                    low: Self,
                    high: Self,
                    rng: &mut R,
                ) -> Self {
                    assert!(low <= high, "cannot sample empty range");
                    let range = high.wrapping_sub(low).wrapping_add(1) as $unsigned as $large;
                    // The whole type: any value will do.
                    if range == 0 {
                        return <$large as Random>::random(rng) as Self;
                    }
                    let zone = if <$unsigned>::BITS <= 16 {
                        // Small types widen to u32: an exact zone costs one modulo.
                        let ints_to_reject = (<$large>::MAX - range + 1) % range;
                        <$large>::MAX - ints_to_reject
                    } else {
                        // A conservative zone that needs no modulo.
                        (range << range.leading_zeros()).wrapping_sub(1)
                    };
                    loop {
                        let value = <$large as Random>::random(rng);
                        let (high_word, low_word) = value.wmul(range);
                        if low_word <= zone {
                            return low.wrapping_add(high_word as Self);
                        }
                    }
                }
            }
        )*
    };
}

uniform_int! {
    i8, u8, u32;
    i16, u16, u32;
    i32, u32, u32;
    i64, u64, u64;
    isize, usize, usize;
    u8, u8, u32;
    u16, u16, u32;
    u32, u32, u32;
    u64, u64, u64;
    usize, usize, usize;
}

/// Floats: `[1, 2)` from the draw's top mantissa bits, shifted and scaled into the range.
macro_rules! uniform_float {
    ($($ty:ty, $bits:ty, $discard:expr, $exponent_bias:expr, $fraction_bits:expr);* $(;)?) => {
        $(
            // Separate multiply and add, never fused: a fused multiply-add rounds differently,
            // and recorded seeds must draw the same floats.
            #[allow(clippy::suboptimal_flops)]
            impl SampleUniform for $ty {
                #[inline]
                fn sample_single<R: RandomSource + ?Sized>(low: Self, high: Self, rng: &mut R) -> Self {
                    assert!(low < high, "cannot sample empty range");
                    let mut scale = high - low;
                    assert!(scale.is_finite(), "range overflow");
                    loop {
                        let value0_1 = one_to_two(<$bits as Random>::random(rng) >> $discard) - 1.0;
                        let res = value0_1 * scale + low;
                        if res < high {
                            return res;
                        }
                        // Rounding produced `high`: narrow the scale by one ulp and retry.
                        if !scale.is_finite() {
                            assert!(
                                low.is_finite() && high.is_finite(),
                                "low and high must be finite"
                            );
                            scale = <$ty>::from_bits(scale.to_bits() - 1);
                        }
                    }
                }

                #[inline]
                fn sample_single_inclusive<R: RandomSource + ?Sized>(
                    low: Self,
                    high: Self,
                    rng: &mut R,
                ) -> Self {
                    assert!(low <= high, "cannot sample empty range");
                    let max_rand = one_to_two(<$bits>::MAX >> $discard) - 1.0;
                    let mut scale = (high - low) / max_rand;
                    assert!(scale.is_finite(), "range overflow");
                    while scale * max_rand + low > high {
                        scale = <$ty>::from_bits(scale.to_bits() - 1);
                    }
                    let value0_1 = one_to_two(<$bits as Random>::random(rng) >> $discard) - 1.0;
                    value0_1 * scale + low
                }
            }

            impl FromMantissa for $bits {
                type Float = $ty;

                #[inline]
                fn one_to_two(self) -> $ty {
                    <$ty>::from_bits(self | (($exponent_bias as $bits) << $fraction_bits))
                }
            }
        )*
    };
}

/// A float in `[1, 2)` whose mantissa is the given bits.
trait FromMantissa {
    type Float;
    fn one_to_two(self) -> Self::Float;
}

#[inline]
fn one_to_two<B: FromMantissa>(bits: B) -> B::Float {
    bits.one_to_two()
}

uniform_float! {
    f32, u32, 32 - 23, 127, 23;
    f64, u64, 64 - 52, 1023, 52;
}

/// The `p` of [`RngExt::gen_bool`], as a threshold on a 64-bit draw (`u64::MAX`: always).
///
/// [`RngExt::gen_bool`]: crate::RngExt::gen_bool
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bernoulli {
    threshold: u64,
}

impl Bernoulli {
    /// `2^64` as a float.
    const SCALE: f64 = 18_446_744_073_709_551_616.0;
    const ALWAYS: u64 = u64::MAX;

    /// A coin landing `true` with probability `p`.
    ///
    /// Returns `None` unless `0.0 <= p <= 1.0`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // p in [0, 1)
    pub fn new(p: f64) -> Option<Self> {
        if !(0.0..1.0).contains(&p) {
            #[allow(clippy::float_cmp)] // exactly one
            return (p == 1.0).then_some(Self {
                threshold: Self::ALWAYS,
            });
        }
        Some(Self {
            threshold: (p * Self::SCALE) as u64,
        })
    }

    /// A coin landing `true` with probability `numerator / denominator`.
    ///
    /// Returns `None` if `denominator == 0` or `numerator > denominator`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // ratio in [0, 1)
    pub fn from_ratio(numerator: u32, denominator: u32) -> Option<Self> {
        if numerator > denominator || denominator == 0 {
            return None;
        }
        if numerator == denominator {
            return Some(Self {
                threshold: Self::ALWAYS,
            });
        }
        let p = f64::from(numerator) / f64::from(denominator);
        Some(Self {
            threshold: (p * Self::SCALE) as u64,
        })
    }

    /// Tosses the coin.
    #[inline]
    pub fn sample<R: RandomSource + ?Sized>(self, rng: &mut R) -> bool {
        if self.threshold == Self::ALWAYS {
            return true;
        }
        rng.next_u64() < self.threshold
    }
}

/// A buffer [`RngExt::fill`] fills with random data.
///
/// [`RngExt::fill`]: crate::RngExt::fill
pub trait Fill {
    /// Fills `self` from `rng`.
    fn fill_from<R: RandomSource + ?Sized>(&mut self, rng: &mut R);
}

impl Fill for [u8] {
    #[inline]
    fn fill_from<R: RandomSource + ?Sized>(&mut self, rng: &mut R) {
        rng.fill_bytes(self);
    }
}

impl Fill for [i8] {
    #[inline]
    fn fill_from<R: RandomSource + ?Sized>(&mut self, rng: &mut R) {
        let mut bytes = vec![0; self.len()];
        rng.fill_bytes(&mut bytes);
        for (value, byte) in self.iter_mut().zip(bytes) {
            *value = i8::from_le_bytes([byte]);
        }
    }
}

/// Wider integers: the slice's bytes filled as one buffer, each element read little-endian
/// (so every system draws the same values).
macro_rules! fill_integers {
    ($($ty:ty),*) => {
        $(
            impl Fill for [$ty] {
                fn fill_from<R: RandomSource + ?Sized>(&mut self, rng: &mut R) {
                    const SIZE: usize = std::mem::size_of::<$ty>();
                    let mut bytes = vec![0; self.len() * SIZE];
                    rng.fill_bytes(&mut bytes);
                    for (value, chunk) in self.iter_mut().zip(bytes.chunks_exact(SIZE)) {
                        let mut word = [0; SIZE];
                        word.copy_from_slice(chunk);
                        *value = <$ty>::from_le_bytes(word);
                    }
                }
            }
        )*
    };
}

fill_integers!(u16, u32, u64, u128, i16, i32, i64, i128);

impl<T, const N: usize> Fill for [T; N]
where
    [T]: Fill,
{
    #[inline]
    fn fill_from<R: RandomSource + ?Sized>(&mut self, rng: &mut R) {
        self.as_mut_slice().fill_from(rng);
    }
}

/// An index in `0..bound`, drawn as `rand` 0.8 did (32-bit when the bound fits).
#[inline]
#[allow(clippy::cast_possible_truncation)] // checked: the bound fits in u32
pub(crate) fn index<R: RandomSource + ?Sized>(rng: &mut R, bound: usize) -> usize {
    if u32::try_from(bound).is_ok() {
        u32::sample_single(0, bound as u32, rng) as usize
    } else {
        usize::sample_single(0, bound, rng)
    }
}
