//! The floating-point functions the transforms need.
//!
//! With the `std` feature they are the standard library's `f64` methods. Without it they come
//! from `libm`, since `core` has no transcendental functions.

#[cfg(feature = "std")]
mod imp {
    pub fn sin_cos(x: f64) -> (f64, f64) {
        x.sin_cos()
    }

    pub fn cos(x: f64) -> f64 {
        x.cos()
    }

    pub fn hypot(x: f64, y: f64) -> f64 {
        x.hypot(y)
    }

    pub fn atan2(y: f64, x: f64) -> f64 {
        y.atan2(x)
    }

    pub const fn mul_add(x: f64, a: f64, b: f64) -> f64 {
        x.mul_add(a, b)
    }

    pub fn log10(x: f64) -> f64 {
        x.log10()
    }
}

#[cfg(not(feature = "std"))]
mod imp {
    pub fn sin_cos(x: f64) -> (f64, f64) {
        libm::sincos(x)
    }

    pub fn cos(x: f64) -> f64 {
        libm::cos(x)
    }

    pub fn hypot(x: f64, y: f64) -> f64 {
        libm::hypot(x, y)
    }

    pub fn atan2(y: f64, x: f64) -> f64 {
        libm::atan2(y, x)
    }

    pub fn mul_add(x: f64, a: f64, b: f64) -> f64 {
        libm::fma(x, a, b)
    }

    pub fn log10(x: f64) -> f64 {
        libm::log10(x)
    }
}

pub use imp::{atan2, cos, hypot, log10, mul_add, sin_cos};
