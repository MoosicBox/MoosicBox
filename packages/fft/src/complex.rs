//! A double-precision complex number.

use core::{
    fmt,
    iter::Sum,
    ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign},
};

use crate::math;

/// A complex number `re + im·i` in double precision.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Complex {
    /// The real part.
    pub re: f64,
    /// The imaginary part.
    pub im: f64,
}

impl Complex {
    /// `0 + 0i`.
    pub const ZERO: Self = Self::new(0.0, 0.0);
    /// `1 + 0i`.
    pub const ONE: Self = Self::new(1.0, 0.0);
    /// `0 + 1i`.
    pub const I: Self = Self::new(0.0, 1.0);

    /// `re + im·i`.
    #[must_use]
    pub const fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    /// The point at `angle` radians on the unit circle: `cos(angle) + sin(angle)·i`.
    #[must_use]
    pub fn cis(angle: f64) -> Self {
        let (sin, cos) = math::sin_cos(angle);
        Self::new(cos, sin)
    }

    /// The number with magnitude `norm` and phase `angle` radians.
    #[must_use]
    pub fn from_polar(norm: f64, angle: f64) -> Self {
        Self::cis(angle).scale(norm)
    }

    /// The complex conjugate `re - im·i`.
    #[must_use]
    pub const fn conj(self) -> Self {
        Self::new(self.re, -self.im)
    }

    /// The magnitude (absolute value) `√(re² + im²)`, computed without undue overflow.
    #[must_use]
    pub fn norm(self) -> f64 {
        math::hypot(self.re, self.im)
    }

    /// The squared magnitude `re² + im²` (the power).
    #[must_use]
    pub fn norm_sqr(self) -> f64 {
        math::mul_add(self.re, self.re, self.im * self.im)
    }

    /// The phase angle in radians, in `(-π, π]`.
    #[must_use]
    pub fn arg(self) -> f64 {
        math::atan2(self.im, self.re)
    }

    /// Both parts multiplied by `factor`.
    #[must_use]
    pub fn scale(self, factor: f64) -> Self {
        Self::new(self.re * factor, self.im * factor)
    }

    /// Multiplied by `i` (a quarter turn counterclockwise).
    #[must_use]
    pub const fn mul_i(self) -> Self {
        Self::new(-self.im, self.re)
    }
}

impl fmt::Display for Complex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.im.is_sign_negative() {
            write!(f, "{}-{}i", self.re, -self.im)
        } else {
            write!(f, "{}+{}i", self.re, self.im)
        }
    }
}

impl From<f64> for Complex {
    fn from(re: f64) -> Self {
        Self::new(re, 0.0)
    }
}

impl From<(f64, f64)> for Complex {
    fn from((re, im): (f64, f64)) -> Self {
        Self::new(re, im)
    }
}

impl Add for Complex {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self::new(self.re + rhs.re, self.im + rhs.im)
    }
}

impl Sub for Complex {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self::new(self.re - rhs.re, self.im - rhs.im)
    }
}

impl Mul for Complex {
    type Output = Self;

    fn mul(self, rhs: Self) -> Self {
        // Plain products rather than `mul_add`: without a hardware FMA target feature,
        // `mul_add` is a slow software routine, and this is the transforms' inner loop.
        #[allow(clippy::suboptimal_flops)]
        Self::new(
            self.re * rhs.re - self.im * rhs.im,
            self.re * rhs.im + self.im * rhs.re,
        )
    }
}

impl Div for Complex {
    type Output = Self;

    fn div(self, rhs: Self) -> Self {
        let denominator = rhs.norm_sqr();
        #[allow(clippy::suboptimal_flops)]
        Self::new(
            (self.re * rhs.re + self.im * rhs.im) / denominator,
            (self.im * rhs.re - self.re * rhs.im) / denominator,
        )
    }
}

impl Mul<f64> for Complex {
    type Output = Self;

    fn mul(self, rhs: f64) -> Self {
        self.scale(rhs)
    }
}

impl Mul<Complex> for f64 {
    type Output = Complex;

    fn mul(self, rhs: Complex) -> Complex {
        rhs.scale(self)
    }
}

impl Div<f64> for Complex {
    type Output = Self;

    fn div(self, rhs: f64) -> Self {
        Self::new(self.re / rhs, self.im / rhs)
    }
}

impl Neg for Complex {
    type Output = Self;

    fn neg(self) -> Self {
        Self::new(-self.re, -self.im)
    }
}

macro_rules! assign_ops {
    ($($trait:ident $method:ident $op:tt $rhs:ty),* $(,)?) => {
        $(
            impl $trait<$rhs> for Complex {
                fn $method(&mut self, rhs: $rhs) {
                    *self = *self $op rhs;
                }
            }
        )*
    };
}

assign_ops!(
    AddAssign add_assign + Complex,
    SubAssign sub_assign - Complex,
    MulAssign mul_assign * Complex,
    DivAssign div_assign / Complex,
    MulAssign mul_assign * f64,
    DivAssign div_assign / f64,
);

impl Sum for Complex {
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, Add::add)
    }
}

impl<'a> Sum<&'a Self> for Complex {
    fn sum<I: Iterator<Item = &'a Self>>(iter: I) -> Self {
        iter.copied().sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic() {
        let a = Complex::new(1.0, 2.0);
        let b = Complex::new(3.0, -4.0);
        assert_eq!(a + b, Complex::new(4.0, -2.0));
        assert_eq!(a - b, Complex::new(-2.0, 6.0));
        assert_eq!(a * b, Complex::new(11.0, 2.0));
        let q = (a * b) / b;
        assert!((q - a).norm() < 1e-15);
        assert_eq!(-a, Complex::new(-1.0, -2.0));
        assert_eq!(a * 2.0, Complex::new(2.0, 4.0));
        assert_eq!(2.0 * a, Complex::new(2.0, 4.0));
        assert_eq!(a / 2.0, Complex::new(0.5, 1.0));
        assert_eq!(a.conj(), Complex::new(1.0, -2.0));
        assert_eq!(a.mul_i(), a * Complex::I);
        assert!((b.norm() - 5.0).abs() < f64::EPSILON);
        assert!((b.norm_sqr() - 25.0).abs() < f64::EPSILON);
        assert_eq!([a, b].iter().sum::<Complex>(), a + b);

        let mut c = a;
        c += b;
        c -= b;
        c *= b;
        c /= b;
        c *= 3.0;
        c /= 3.0;
        assert!((c - a).norm() < 1e-15);
    }

    #[test]
    fn polar() {
        let z = Complex::from_polar(2.0, std::f64::consts::FRAC_PI_2);
        assert!((z - Complex::new(0.0, 2.0)).norm() < 1e-15);
        assert!((z.arg() - std::f64::consts::FRAC_PI_2).abs() < 1e-15);
        assert_eq!(Complex::new(1.5, -2.0).to_string(), "1.5-2i");
        assert_eq!(Complex::from(3.0).to_string(), "3+0i");
    }
}
