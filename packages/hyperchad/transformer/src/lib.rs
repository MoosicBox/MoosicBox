//! Core UI transformation system with container models, layout calculations, and HTML generation.
//!
//! This crate provides a comprehensive UI transformation system for building modern user interfaces.
//! It includes a flexible container model, layout calculation engine, HTML generation, and tree
//! traversal utilities.
//!
//! # Features
//!
//! * **Container System** - Comprehensive UI container model with styling and layout properties
//! * **Layout Engine** - Advanced layout calculation with flexbox and grid support (via `layout` feature)
//! * **HTML Generation** - Complete HTML rendering with CSS generation (via `html` feature)
//! * **Calculation System** - CSS `calc()` expressions with viewport units (vw, vh, dvw, dvh)
//! * **Element Types** - Full HTML element support including semantic elements, forms, and media
//! * **Responsive Design** - Conditional styling and responsive breakpoints via override system
//! * **Tree Traversal** - Efficient container tree navigation and manipulation
//!
//! # `no_std`
//!
//! With the default `std` feature turned off the crate is `no_std` and only needs
//! `alloc`. The container model, calculations, parsing and HTML output all work
//! there; `layout`, `html`, `format`, `syntax-highlighting`, `benchmark` and the
//! profiling features need `std`.
//!
//! # Example
//!
//! ```rust
//! use hyperchad_transformer::{Container, Element, Number};
//! use hyperchad_transformer::models::LayoutDirection;
//! use hyperchad_color::Color;
//!
//! // Create a basic container with styling
//! let container = Container {
//!     element: Element::Div,
//!     width: Some(Number::from(300)),
//!     height: Some(Number::from(200)),
//!     background: Some(Color::from_hex("#f0f0f0")),
//!     direction: LayoutDirection::Column,
//!     padding_left: Some(Number::from(20)),
//!     padding_right: Some(Number::from(20)),
//!     ..Default::default()
//! };
//!
//! // Generate HTML representation
//! let html = container.to_string();
//! ```
//!
//! # Main Entry Points
//!
//! * [`Container`] - The core UI container struct with styling and layout properties
//! * [`Element`] - Enum representing different HTML element types
//! * [`Number`] - Numeric values with unit support (px, %, vw, vh, calc expressions)
//! * [`Calculation`] - Arithmetic expressions for CSS `calc()` support
//!
//! # Re-exports
//!
//! * [`actions`] - Action system for interactive behaviors (re-exported from `hyperchad_actions`)
//! * [`models`] - Layout and styling model types (re-exported from `hyperchad_transformer_models`)

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
// Unit tests always link `std`, so they keep its prelude.
#![cfg_attr(not(any(test, feature = "std")), no_std)]

extern crate alloc;

use alloc::{
    borrow::ToOwned,
    boxed::Box,
    collections::BTreeMap,
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::{any::Any, fmt::Write};

use hyperchad_actions::Action;
use hyperchad_color::Color;
use hyperchad_transformer_models::{
    AlignItems, Cursor, FontWeight, ImageFit, ImageLoading, JustifyContent, LayoutDirection,
    LayoutOverflow, LinkTarget, OverflowWrap, Position, Route, TextAlign, TextDecorationLine,
    TextDecorationStyle, TextOverflow, UserSelect, Visibility, WhiteSpace,
};
use parse::parse_number;
use serde::{Deserialize, Serialize, de::Error};
use serde_json::Value;

pub use hyperchad_actions as actions;
pub use hyperchad_transformer_models as models;
use strum::{EnumDiscriminants, EnumIter};

/// Returns `$err` from the enclosing function when `$cond` is false.
///
/// With `std` this goes through `moosicbox_assert`, which aborts instead when
/// `ENABLE_ASSERT=1`. Without `std` there is no environment to read, so it
/// always returns the error.
macro_rules! assert_or_err {
    ($cond:expr, $err:expr $(,)?) => {
        #[cfg(feature = "std")]
        moosicbox_assert::assert_or_err!($cond, $err,);
        #[cfg(not(feature = "std"))]
        if !($cond) {
            return Err($err);
        }
    };
}

/// Panics with `$message` when `$cond` is false.
///
/// With `std` this goes through `moosicbox_assert`, which aborts instead when
/// `ENABLE_ASSERT=1`.
macro_rules! assert_or_panic {
    ($cond:expr, $message:literal $(,)?) => {
        #[cfg(feature = "std")]
        moosicbox_assert::assert_or_panic!($cond, $message);
        #[cfg(not(feature = "std"))]
        assert!($cond, $message);
    };
}

/// Whether the environment variable `name` is set to `1` or `true`.
///
/// Without `std` there is no environment, so it is never set.
#[cfg_attr(not(feature = "std"), allow(clippy::missing_const_for_fn))]
fn env_flag(name: &str) -> bool {
    #[cfg(feature = "std")]
    {
        matches!(switchy_env::var(name).as_deref(), Ok("1" | "true"))
    }
    #[cfg(not(feature = "std"))]
    {
        let _ = name;
        false
    }
}

#[cfg(test)]
/// Arbitrary value generation for property-based testing with proptest.
pub mod arb;
/// Default styles an app gives each kind of element.
pub mod element_defaults;
#[cfg(any(test, feature = "html"))]
/// HTML parsing and generation utilities (requires `html` feature).
pub mod html;
#[cfg(feature = "layout")]
/// Layout calculation engine for UI containers (requires `layout` feature).
pub mod layout;
/// Parsing utilities for numeric values and CSS calculation expressions.
pub mod parse;
/// The CSS selector subset native renderers resolve action targets with.
pub mod selector;

/// Represents a calculation expression that can be evaluated with context.
///
/// Supports arithmetic operations, grouping, and min/max functions. Calculations can
/// contain dynamic values that depend on container size or viewport dimensions.
#[derive(Clone, Debug, PartialEq, EnumDiscriminants, Serialize, Deserialize)]
#[strum_discriminants(derive(EnumIter))]
#[strum_discriminants(name(CalculationType))]
#[strum_discriminants(vis(pub(crate)))]
pub enum Calculation {
    /// A numeric value.
    Number(Box<Number>),
    /// Addition of two calculations.
    Add(Box<Self>, Box<Self>),
    /// Subtraction of two calculations.
    Subtract(Box<Self>, Box<Self>),
    /// Multiplication of two calculations.
    Multiply(Box<Self>, Box<Self>),
    /// Division of two calculations.
    Divide(Box<Self>, Box<Self>),
    /// Grouped calculation for precedence control.
    Grouping(Box<Self>),
    /// Minimum of two calculations.
    Min(Box<Self>, Box<Self>),
    /// Maximum of two calculations.
    Max(Box<Self>, Box<Self>),
}

impl Calculation {
    fn calc(&self, container: f32, view_width: f32, view_height: f32) -> f32 {
        match self {
            Self::Number(number) => number.calc(container, view_width, view_height),
            Self::Add(left, right) => {
                left.calc(container, view_width, view_height)
                    + right.calc(container, view_width, view_height)
            }
            Self::Subtract(left, right) => {
                left.calc(container, view_width, view_height)
                    - right.calc(container, view_width, view_height)
            }
            Self::Multiply(left, right) => {
                left.calc(container, view_width, view_height)
                    * right.calc(container, view_width, view_height)
            }
            Self::Divide(left, right) => {
                left.calc(container, view_width, view_height)
                    / right.calc(container, view_width, view_height)
            }
            Self::Grouping(value) => value.calc(container, view_width, view_height),
            Self::Min(left, right) => {
                let a = left.calc(container, view_width, view_height);
                let b = right.calc(container, view_width, view_height);
                if a > b { b } else { a }
            }
            Self::Max(left, right) => {
                let a = left.calc(container, view_width, view_height);
                let b = right.calc(container, view_width, view_height);
                if a > b { a } else { b }
            }
        }
    }

    /// Returns a reference to this calculation if it contains dynamic values.
    ///
    /// Dynamic values are those that depend on container size (percentages).
    #[must_use]
    pub fn as_dynamic(&self) -> Option<&Self> {
        match self {
            Self::Number(x) => {
                if x.is_dynamic() {
                    Some(self)
                } else {
                    None
                }
            }
            Self::Add(a, b)
            | Self::Subtract(a, b)
            | Self::Multiply(a, b)
            | Self::Divide(a, b)
            | Self::Min(a, b)
            | Self::Max(a, b) => {
                if a.is_dynamic() || b.is_dynamic() {
                    Some(self)
                } else {
                    None
                }
            }
            Self::Grouping(x) => {
                if x.is_dynamic() {
                    Some(self)
                } else {
                    None
                }
            }
        }
    }

    /// Checks if this calculation contains dynamic values.
    #[must_use]
    pub fn is_dynamic(&self) -> bool {
        self.as_dynamic().is_some()
    }

    /// Returns a reference to this calculation if it contains only fixed values.
    ///
    /// Fixed values are absolute values that don't depend on context.
    #[must_use]
    pub fn as_fixed(&self) -> Option<&Self> {
        match self {
            Self::Number(x) => {
                if x.is_fixed() {
                    Some(self)
                } else {
                    None
                }
            }
            Self::Add(a, b)
            | Self::Subtract(a, b)
            | Self::Multiply(a, b)
            | Self::Divide(a, b)
            | Self::Min(a, b)
            | Self::Max(a, b) => {
                if a.is_fixed() && b.is_fixed() {
                    Some(self)
                } else {
                    None
                }
            }
            Self::Grouping(x) => {
                if x.is_fixed() {
                    Some(self)
                } else {
                    None
                }
            }
        }
    }

    /// Checks if this calculation contains only fixed values.
    #[must_use]
    pub fn is_fixed(&self) -> bool {
        self.as_fixed().is_some()
    }
}

impl core::fmt::Display for Calculation {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Number(number) => f.write_str(&number.to_string()),
            Self::Add(left, right) => f.write_fmt(format_args!("{left} + {right}")),
            Self::Subtract(left, right) => f.write_fmt(format_args!("{left} - {right}")),
            Self::Multiply(left, right) => f.write_fmt(format_args!("{left} * {right}")),
            Self::Divide(left, right) => f.write_fmt(format_args!("{left} / {right}")),
            Self::Grouping(value) => f.write_fmt(format_args!("({value})")),
            Self::Min(left, right) => f.write_fmt(format_args!("min({left}, {right})")),
            Self::Max(left, right) => f.write_fmt(format_args!("max({left}, {right})")),
        }
    }
}

/// Represents a numeric value with optional unit or calculation.
///
/// Supports absolute values, percentages, viewport units, and calculated expressions.
/// Can be evaluated to a concrete value given container and viewport dimensions.
#[derive(Clone, Debug, EnumDiscriminants)]
#[strum_discriminants(derive(EnumIter))]
#[strum_discriminants(name(NumberType))]
#[strum_discriminants(vis(pub(crate)))]
pub enum Number {
    /// Floating-point absolute value.
    Real(f32),
    /// Integer absolute value.
    Integer(i64),
    /// Floating-point percentage of container.
    RealPercent(f32),
    /// Integer percentage of container.
    IntegerPercent(i64),
    /// Floating-point dynamic viewport width percentage.
    RealDvw(f32),
    /// Integer dynamic viewport width percentage.
    IntegerDvw(i64),
    /// Floating-point dynamic viewport height percentage.
    RealDvh(f32),
    /// Integer dynamic viewport height percentage.
    IntegerDvh(i64),
    /// Floating-point viewport width percentage.
    RealVw(f32),
    /// Integer viewport width percentage.
    IntegerVw(i64),
    /// Floating-point viewport height percentage.
    RealVh(f32),
    /// Integer viewport height percentage.
    IntegerVh(i64),
    /// Calculated expression.
    Calc(Calculation),
}

impl Serialize for Number {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Real(x) => x.serialize(serializer),
            Self::Integer(x) => x.serialize(serializer),
            Self::RealPercent(x) => format!("{x}%").serialize(serializer),
            Self::IntegerPercent(x) => format!("{x}%").serialize(serializer),
            Self::RealDvw(x) => format!("{x}dvw").serialize(serializer),
            Self::IntegerDvw(x) => format!("{x}dvw").serialize(serializer),
            Self::RealDvh(x) => format!("{x}dvh").serialize(serializer),
            Self::IntegerDvh(x) => format!("{x}dvh").serialize(serializer),
            Self::RealVw(x) => format!("{x}vw").serialize(serializer),
            Self::IntegerVw(x) => format!("{x}vw").serialize(serializer),
            Self::RealVh(x) => format!("{x}vh").serialize(serializer),
            Self::IntegerVh(x) => format!("{x}vh").serialize(serializer),
            Self::Calc(calculation) => format!("calc({calculation})").serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Number {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename = "Number")]
        enum NumberInner {
            Real(f32),
            Integer(i64),
            RealPercent(f32),
            IntegerPercent(i64),
            RealDvw(f32),
            IntegerDvw(i64),
            RealDvh(f32),
            IntegerDvh(i64),
            RealVw(f32),
            IntegerVw(i64),
            RealVh(f32),
            IntegerVh(i64),
            Calc(Calculation),
        }

        impl From<NumberInner> for Number {
            fn from(value: NumberInner) -> Self {
                match value {
                    NumberInner::Real(x) => Self::Real(x),
                    NumberInner::Integer(x) => Self::Integer(x),
                    NumberInner::RealPercent(x) => Self::RealPercent(x),
                    NumberInner::IntegerPercent(x) => Self::IntegerPercent(x),
                    NumberInner::RealDvw(x) => Self::RealDvw(x),
                    NumberInner::IntegerDvw(x) => Self::IntegerDvw(x),
                    NumberInner::RealDvh(x) => Self::RealDvh(x),
                    NumberInner::IntegerDvh(x) => Self::IntegerDvh(x),
                    NumberInner::RealVw(x) => Self::RealVw(x),
                    NumberInner::IntegerVw(x) => Self::IntegerVw(x),
                    NumberInner::RealVh(x) => Self::RealVh(x),
                    NumberInner::IntegerVh(x) => Self::IntegerVh(x),
                    NumberInner::Calc(calculation) => Self::Calc(calculation),
                }
            }
        }

        log::trace!("attempting to deserialize Number");
        let value: Value = Value::deserialize(deserializer)?;
        log::trace!("deserialized Number to {value:?}");

        Ok(if value.is_i64() {
            #[allow(clippy::cast_possible_wrap)]
            Self::Integer(value.as_i64().unwrap())
        } else if value.is_u64() {
            #[allow(clippy::cast_possible_wrap)]
            Self::Integer(value.as_u64().unwrap() as i64)
        } else if value.is_f64() {
            #[allow(clippy::cast_possible_truncation)]
            Self::Real(value.as_f64().unwrap() as f32)
        } else if value.is_string() {
            parse_number(value.as_str().unwrap()).map_err(D::Error::custom)?
        } else {
            serde_json::from_value::<NumberInner>(value)
                .map_err(D::Error::custom)?
                .into()
        })
    }
}

impl Number {
    /// Evaluates this number to a concrete pixel value.
    ///
    /// Percentages are calculated relative to `container`, viewport units relative to
    /// `view_width` and `view_height`.
    #[must_use]
    pub fn calc(&self, container: f32, view_width: f32, view_height: f32) -> f32 {
        match self {
            Self::Real(x) => *x,
            #[allow(clippy::cast_precision_loss)]
            Self::Integer(x) => *x as f32,
            Self::RealPercent(x) => container * (*x / 100.0),
            #[allow(clippy::cast_precision_loss)]
            Self::IntegerPercent(x) => container * (*x as f32 / 100.0),
            Self::RealVw(x) | Self::RealDvw(x) => view_width * (*x / 100.0),
            #[allow(clippy::cast_precision_loss)]
            Self::IntegerVw(x) | Self::IntegerDvw(x) => view_width * (*x as f32 / 100.0),
            Self::RealVh(x) | Self::RealDvh(x) => view_height * (*x / 100.0),
            #[allow(clippy::cast_precision_loss)]
            Self::IntegerVh(x) | Self::IntegerDvh(x) => view_height * (*x as f32 / 100.0),
            Self::Calc(x) => x.calc(container, view_width, view_height),
        }
    }

    /// Returns a reference to this number if it is dynamic.
    ///
    /// Dynamic numbers depend on container size (percentages).
    #[must_use]
    pub fn as_dynamic(&self) -> Option<&Self> {
        match self {
            Self::RealPercent(_) | Self::IntegerPercent(_) => Some(self),
            Self::Real(_)
            | Self::Integer(_)
            | Self::RealDvw(_)
            | Self::IntegerDvw(_)
            | Self::RealDvh(_)
            | Self::IntegerDvh(_)
            | Self::RealVw(_)
            | Self::IntegerVw(_)
            | Self::RealVh(_)
            | Self::IntegerVh(_) => None,
            Self::Calc(x) => {
                if x.is_dynamic() {
                    Some(self)
                } else {
                    None
                }
            }
        }
    }

    /// Checks if this number is dynamic.
    #[must_use]
    pub fn is_dynamic(&self) -> bool {
        self.as_dynamic().is_some()
    }

    /// Returns a reference to this number if it is fixed.
    ///
    /// Fixed numbers don't depend on container size.
    #[must_use]
    pub fn as_fixed(&self) -> Option<&Self> {
        match self {
            Self::RealPercent(_) | Self::IntegerPercent(_) => None,
            Self::Real(_)
            | Self::Integer(_)
            | Self::RealDvw(_)
            | Self::IntegerDvw(_)
            | Self::RealDvh(_)
            | Self::IntegerDvh(_)
            | Self::RealVw(_)
            | Self::IntegerVw(_)
            | Self::RealVh(_)
            | Self::IntegerVh(_) => Some(self),
            Self::Calc(x) => {
                if x.is_fixed() {
                    Some(self)
                } else {
                    None
                }
            }
        }
    }

    /// Checks if this number is fixed.
    #[must_use]
    pub fn is_fixed(&self) -> bool {
        self.as_fixed().is_some()
    }
}

#[cfg(test)]
mod test_number_deserialize {
    use pretty_assertions::assert_eq;
    use proptest::prelude::*;

    use crate::Number;

    proptest! {
        #[test]
        fn can_serialize_then_deserialize(number: Number) {
            log::trace!("number={number:?}");
            let serialized = serde_json::to_string(&number).unwrap();
            log::trace!("serialized={serialized}");
            let deserialized = serde_json::from_str(&serialized).unwrap();
            log::trace!("deserialized={deserialized:?}");

            assert_eq!(number, deserialized);
        }
    }
}

#[cfg(test)]
mod test_number_calc {
    use crate::{Calculation, Number};

    #[test_log::test]
    fn number_calc_evaluates_real_value_unchanged() {
        let num = Number::Real(42.5);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 42.5).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_integer_value_unchanged() {
        let num = Number::Integer(100);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 100.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_real_percent_relative_to_container() {
        let num = Number::RealPercent(50.0);
        let result = num.calc(200.0, 1920.0, 1080.0);
        assert!((result - 100.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_integer_percent_relative_to_container() {
        let num = Number::IntegerPercent(25);
        let result = num.calc(400.0, 1920.0, 1080.0);
        assert!((result - 100.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_real_vw_relative_to_viewport_width() {
        let num = Number::RealVw(50.0);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 960.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_integer_vw_relative_to_viewport_width() {
        let num = Number::IntegerVw(10);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 192.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_real_vh_relative_to_viewport_height() {
        let num = Number::RealVh(50.0);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 540.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_integer_vh_relative_to_viewport_height() {
        let num = Number::IntegerVh(100);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 1080.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_real_dvw_same_as_vw() {
        let num = Number::RealDvw(50.0);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 960.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_integer_dvw_same_as_vw() {
        let num = Number::IntegerDvw(10);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 192.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_real_dvh_same_as_vh() {
        let num = Number::RealDvh(50.0);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 540.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_integer_dvh_same_as_vh() {
        let num = Number::IntegerDvh(100);
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 1080.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_calc_evaluates_calculation_expression() {
        let num = Number::Calc(Calculation::Add(
            Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(20)))),
        ));
        let result = num.calc(100.0, 1920.0, 1080.0);
        assert!((result - 30.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn number_is_dynamic_returns_true_for_percent_types() {
        assert!(Number::RealPercent(50.0).is_dynamic());
        assert!(Number::IntegerPercent(50).is_dynamic());
    }

    #[test_log::test]
    fn number_is_dynamic_returns_false_for_fixed_types() {
        assert!(!Number::Real(50.0).is_dynamic());
        assert!(!Number::Integer(50).is_dynamic());
        assert!(!Number::RealVw(50.0).is_dynamic());
        assert!(!Number::IntegerVw(50).is_dynamic());
        assert!(!Number::RealVh(50.0).is_dynamic());
        assert!(!Number::IntegerVh(50).is_dynamic());
        assert!(!Number::RealDvw(50.0).is_dynamic());
        assert!(!Number::IntegerDvw(50).is_dynamic());
        assert!(!Number::RealDvh(50.0).is_dynamic());
        assert!(!Number::IntegerDvh(50).is_dynamic());
    }

    #[test_log::test]
    fn number_is_fixed_returns_true_for_non_percent_types() {
        assert!(Number::Real(50.0).is_fixed());
        assert!(Number::Integer(50).is_fixed());
        assert!(Number::RealVw(50.0).is_fixed());
        assert!(Number::IntegerVw(50).is_fixed());
        assert!(Number::RealVh(50.0).is_fixed());
        assert!(Number::IntegerVh(50).is_fixed());
    }

    #[test_log::test]
    fn number_is_fixed_returns_false_for_percent_types() {
        assert!(!Number::RealPercent(50.0).is_fixed());
        assert!(!Number::IntegerPercent(50).is_fixed());
    }

    #[test_log::test]
    fn number_calc_with_dynamic_percentage_in_calculation() {
        let num = Number::Calc(Calculation::Add(
            Box::new(Calculation::Number(Box::new(Number::IntegerPercent(50)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
        ));
        let result = num.calc(100.0, 1920.0, 1080.0);
        // 50% of 100 = 50, plus 10 = 60
        assert!((result - 60.0).abs() < f32::EPSILON);
        assert!(num.is_dynamic());
    }
}

#[cfg(test)]
mod test_calculation_calc {
    use crate::{Calculation, Number};

    #[test_log::test]
    fn calculation_add_computes_sum() {
        let calc = Calculation::Add(
            Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(5)))),
        );
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 15.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_subtract_computes_difference() {
        let calc = Calculation::Subtract(
            Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(3)))),
        );
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 7.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_multiply_computes_product() {
        let calc = Calculation::Multiply(
            Box::new(Calculation::Number(Box::new(Number::Integer(7)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(6)))),
        );
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 42.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_divide_computes_quotient() {
        let calc = Calculation::Divide(
            Box::new(Calculation::Number(Box::new(Number::Integer(20)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(4)))),
        );
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 5.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_grouping_evaluates_inner_expression() {
        let calc = Calculation::Grouping(Box::new(Calculation::Add(
            Box::new(Calculation::Number(Box::new(Number::Integer(3)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(4)))),
        )));
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 7.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_min_returns_smaller_value() {
        let calc = Calculation::Min(
            Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(5)))),
        );
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 5.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_min_handles_equal_values() {
        let calc = Calculation::Min(
            Box::new(Calculation::Number(Box::new(Number::Integer(7)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(7)))),
        );
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 7.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_max_returns_larger_value() {
        let calc = Calculation::Max(
            Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(5)))),
        );
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 10.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_max_handles_equal_values() {
        let calc = Calculation::Max(
            Box::new(Calculation::Number(Box::new(Number::Integer(7)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(7)))),
        );
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 7.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_nested_operations() {
        // (10 + 5) * 2 = 30
        let calc = Calculation::Multiply(
            Box::new(Calculation::Grouping(Box::new(Calculation::Add(
                Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
                Box::new(Calculation::Number(Box::new(Number::Integer(5)))),
            )))),
            Box::new(Calculation::Number(Box::new(Number::Integer(2)))),
        );
        let result = calc.calc(100.0, 1920.0, 1080.0);
        assert!((result - 30.0).abs() < f32::EPSILON);
    }

    #[test_log::test]
    fn calculation_is_dynamic_with_percent_number() {
        let calc = Calculation::Number(Box::new(Number::IntegerPercent(50)));
        assert!(calc.is_dynamic());
    }

    #[test_log::test]
    fn calculation_is_dynamic_with_percent_in_nested_add() {
        let calc = Calculation::Add(
            Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
            Box::new(Calculation::Number(Box::new(Number::IntegerPercent(50)))),
        );
        assert!(calc.is_dynamic());
    }

    #[test_log::test]
    fn calculation_is_fixed_with_all_fixed_numbers() {
        let calc = Calculation::Add(
            Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(20)))),
        );
        assert!(calc.is_fixed());
    }

    #[test_log::test]
    fn calculation_is_fixed_returns_false_with_dynamic_operand() {
        let calc = Calculation::Add(
            Box::new(Calculation::Number(Box::new(Number::Integer(10)))),
            Box::new(Calculation::Number(Box::new(Number::IntegerPercent(50)))),
        );
        assert!(!calc.is_fixed());
    }

    #[test_log::test]
    fn calculation_min_is_dynamic_with_one_dynamic_operand() {
        let calc = Calculation::Min(
            Box::new(Calculation::Number(Box::new(Number::IntegerPercent(50)))),
            Box::new(Calculation::Number(Box::new(Number::Integer(100)))),
        );
        assert!(calc.is_dynamic());
    }

    #[test_log::test]
    fn calculation_max_is_dynamic_with_one_dynamic_operand() {
        let calc = Calculation::Max(
            Box::new(Calculation::Number(Box::new(Number::Integer(100)))),
            Box::new(Calculation::Number(Box::new(Number::IntegerPercent(50)))),
        );
        assert!(calc.is_dynamic());
    }

    #[test_log::test]
    fn calculation_grouping_is_dynamic_with_dynamic_inner() {
        let calc = Calculation::Grouping(Box::new(Calculation::Number(Box::new(
            Number::IntegerPercent(50),
        ))));
        assert!(calc.is_dynamic());
    }

    #[test_log::test]
    fn calculation_grouping_is_fixed_with_fixed_inner() {
        let calc =
            Calculation::Grouping(Box::new(Calculation::Number(Box::new(Number::Integer(50)))));
        assert!(calc.is_fixed());
    }
}

#[cfg(test)]
mod test_container_methods {
    use crate::{Container, Element, Flex, Number};
    use hyperchad_transformer_models::{AlignItems, JustifyContent, LayoutDirection, Position};

    mod overrides {
        use alloc::collections::BTreeMap;

        use crate::{
            ConfigOverride, Container, Number, OverrideCondition, OverrideEnv, OverrideItem,
            ResponsiveTrigger,
        };
        #[cfg(feature = "logic")]
        use hyperchad_actions::logic::{if_responsive_any, if_ui_state};

        fn state(key: &str, value: &str) -> OverrideCondition {
            OverrideCondition::UiState {
                key: key.to_owned(),
                value: value.to_owned(),
            }
        }

        fn width(condition: OverrideCondition, width: i64) -> ConfigOverride {
            ConfigOverride {
                condition,
                overrides: vec![OverrideItem::Width(Number::Integer(width))],
                default: None,
            }
        }

        #[test_log::test]
        fn ui_state_conditions_apply_after_breakpoints_and_combine_with_them() {
            let triggers = BTreeMap::from([(
                "narrow".to_owned(),
                ResponsiveTrigger::MaxWidth(Number::Integer(700)),
            )]);
            let ui_state = BTreeMap::from([("sidebar".to_owned(), "collapsed".to_owned())]);
            let resolved = |overrides: Vec<ConfigOverride>, viewport: f32| {
                let mut container = Container {
                    overrides,
                    ..Default::default()
                };
                container.apply_overrides(&OverrideEnv {
                    triggers: &triggers,
                    width: viewport,
                    height: 800.0,
                    ui_state: &ui_state,
                });
                container.width
            };

            // Declared first, the UI state still outranks the breakpoint
            let overrides = vec![
                width(state("sidebar", "collapsed"), 60),
                width("narrow".into(), 0),
            ];
            assert_eq!(resolved(overrides, 400.0), Some(Number::Integer(60)));

            let both = || {
                vec![width(
                    OverrideCondition::All(vec!["narrow".into(), state("sidebar", "collapsed")]),
                    10,
                )]
            };
            assert_eq!(resolved(both(), 400.0), Some(Number::Integer(10)));
            assert_eq!(resolved(both(), 1000.0), None, "not narrow");
            assert_eq!(
                resolved(vec![width(state("sidebar", "expanded"), 1)], 400.0),
                None,
                "a different value"
            );
        }

        #[cfg(feature = "logic")]
        #[test_log::test]
        fn a_template_condition_becomes_every_combination_of_its_alternatives() {
            let conditions = OverrideCondition::from_responsive(
                if_responsive_any(["phone", "tablet"]).and(if_ui_state("sidebar", "open")),
            );

            assert_eq!(
                conditions,
                vec![
                    OverrideCondition::All(vec!["phone".into(), state("sidebar", "open")]),
                    OverrideCondition::All(vec!["tablet".into(), state("sidebar", "open")]),
                ]
            );
            assert_eq!(
                OverrideCondition::from_responsive(conditions[0].to_responsive()),
                vec![conditions[0].clone()]
            );
        }
    }

    #[test_log::test]
    fn clone_without_children_keeps_every_other_property() {
        let container = Container {
            id: 3,
            str_id: Some("card".into()),
            classes: vec!["album".into()],
            width: Some(Number::Integer(160)),
            #[cfg(feature = "layout")]
            calculated_width: Some(160.0),
            children: vec![Container {
                id: 4,
                ..Container::default()
            }],
            ..Container::default()
        };
        let mut expected = container.clone();
        expected.children.clear();
        assert_eq!(container.clone_without_children(), expected);
    }

    #[test_log::test]
    fn container_is_fixed_returns_true_for_fixed_position() {
        let container = Container {
            position: Some(Position::Fixed),
            ..Default::default()
        };
        assert!(container.is_fixed());
    }

    #[test_log::test]
    fn container_is_fixed_returns_true_for_sticky_position() {
        let container = Container {
            position: Some(Position::Sticky),
            ..Default::default()
        };
        assert!(container.is_fixed());
    }

    #[test_log::test]
    fn container_is_fixed_returns_false_for_relative_position() {
        let container = Container {
            position: Some(Position::Relative),
            ..Default::default()
        };
        assert!(!container.is_fixed());
    }

    #[test_log::test]
    fn container_is_fixed_returns_false_for_absolute_position() {
        let container = Container {
            position: Some(Position::Absolute),
            ..Default::default()
        };
        assert!(!container.is_fixed());
    }

    #[test_log::test]
    fn container_is_fixed_returns_false_for_static_position() {
        let container = Container {
            position: Some(Position::Static),
            ..Default::default()
        };
        assert!(!container.is_fixed());
    }

    #[test_log::test]
    fn container_is_fixed_returns_false_for_no_position() {
        let container = Container::default();
        assert!(!container.is_fixed());
    }

    #[test_log::test]
    fn container_is_raw_returns_true_for_raw_element() {
        let container = Container {
            element: Element::Raw {
                value: "test".to_string(),
            },
            ..Default::default()
        };
        assert!(container.is_raw());
    }

    #[test_log::test]
    fn container_is_raw_returns_false_for_div_element() {
        let container = Container {
            element: Element::Div,
            ..Default::default()
        };
        assert!(!container.is_raw());
    }

    #[test_log::test]
    fn container_is_visible_returns_true_when_not_hidden() {
        let container = Container::default();
        assert!(container.is_visible());
    }

    #[test_log::test]
    fn container_is_visible_returns_true_when_hidden_is_false() {
        let container = Container {
            hidden: Some(false),
            ..Default::default()
        };
        assert!(container.is_visible());
    }

    #[test_log::test]
    fn container_is_visible_returns_false_when_hidden_is_true() {
        let container = Container {
            hidden: Some(true),
            ..Default::default()
        };
        assert!(!container.is_visible());
    }

    #[test_log::test]
    fn container_is_hidden_returns_true_only_when_hidden_is_true() {
        assert!(
            Container {
                hidden: Some(true),
                ..Default::default()
            }
            .is_hidden()
        );
        assert!(
            !Container {
                hidden: Some(false),
                ..Default::default()
            }
            .is_hidden()
        );
        assert!(!Container::default().is_hidden());
    }

    #[test_log::test]
    fn container_is_span_returns_true_for_raw_element() {
        let container = Container {
            element: Element::Raw {
                value: "test".to_string(),
            },
            ..Default::default()
        };
        assert!(container.is_span());
    }

    #[test_log::test]
    fn container_is_span_returns_true_for_span_element() {
        let container = Container {
            element: Element::Span,
            ..Default::default()
        };
        assert!(container.is_span());
    }

    #[test_log::test]
    fn container_is_span_returns_true_for_anchor_element() {
        let container = Container {
            element: Element::Anchor {
                target: None,
                href: None,
            },
            ..Default::default()
        };
        assert!(container.is_span());
    }

    #[test_log::test]
    fn container_is_span_returns_false_for_div_element() {
        let container = Container {
            element: Element::Div,
            ..Default::default()
        };
        assert!(!container.is_span());
    }

    #[test_log::test]
    fn container_is_flex_container_returns_true_for_row_direction() {
        let container = Container {
            direction: LayoutDirection::Row,
            ..Default::default()
        };
        assert!(container.is_flex_container());
    }

    #[test_log::test]
    fn container_is_flex_container_returns_false_for_column_direction_with_no_flex_props() {
        let container = Container {
            direction: LayoutDirection::Column,
            ..Default::default()
        };
        assert!(!container.is_flex_container());
    }

    #[test_log::test]
    fn find_element_by_id_finds_self() {
        let container = Container {
            id: 42,
            ..Default::default()
        };
        let found = container.find_element_by_id(42);
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, 42);
    }

    #[test_log::test]
    fn find_element_by_id_finds_nested_child() {
        let child = Container {
            id: 99,
            ..Default::default()
        };
        let container = Container {
            id: 1,
            children: vec![Container {
                id: 2,
                children: vec![child],
                ..Default::default()
            }],
            ..Default::default()
        };
        let found = container.find_element_by_id(99);
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, 99);
    }

    #[test_log::test]
    fn find_element_by_id_returns_none_for_missing_id() {
        let container = Container {
            id: 1,
            ..Default::default()
        };
        assert!(container.find_element_by_id(999).is_none());
    }

    #[test_log::test]
    fn find_element_by_str_id_finds_element() {
        let container = Container {
            str_id: Some("target".to_string()),
            ..Default::default()
        };
        let found = container.find_element_by_str_id("target");
        assert!(found.is_some());
    }

    #[test_log::test]
    fn find_element_by_str_id_finds_nested_element() {
        let container = Container {
            str_id: Some("parent".to_string()),
            children: vec![Container {
                str_id: Some("child".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let found = container.find_element_by_str_id("child");
        assert!(found.is_some());
    }

    #[test_log::test]
    fn find_element_by_class_finds_element() {
        let container = Container {
            classes: vec!["my-class".to_string()],
            ..Default::default()
        };
        let found = container.find_element_by_class("my-class");
        assert!(found.is_some());
    }

    #[test_log::test]
    fn find_element_by_class_returns_none_for_missing_class() {
        let container = Container {
            classes: vec!["other-class".to_string()],
            ..Default::default()
        };
        assert!(container.find_element_by_class("my-class").is_none());
    }

    #[test_log::test]
    fn find_parent_by_id_returns_parent_of_child() {
        let container = Container {
            id: 1,
            children: vec![Container {
                id: 2,
                ..Default::default()
            }],
            ..Default::default()
        };
        let parent = container.find_parent_by_id(2);
        assert!(parent.is_some());
        assert_eq!(parent.unwrap().id, 1);
    }

    #[test_log::test]
    fn find_parent_by_id_returns_none_for_root() {
        let container = Container {
            id: 1,
            ..Default::default()
        };
        assert!(container.find_parent_by_id(1).is_none());
    }

    #[test_log::test]
    fn find_parent_by_str_id_mut_returns_parent() {
        let mut container = Container {
            id: 1,
            children: vec![Container {
                id: 2,
                str_id: Some("child-element".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let parent = container.find_parent_by_str_id_mut("child-element");
        assert!(parent.is_some());
        assert_eq!(parent.unwrap().id, 1);
    }

    #[test_log::test]
    fn find_parent_by_str_id_mut_returns_none_for_root() {
        let mut container = Container {
            id: 1,
            str_id: Some("root".to_string()),
            ..Default::default()
        };
        assert!(container.find_parent_by_str_id_mut("root").is_none());
    }

    #[test_log::test]
    fn find_parent_by_str_id_mut_finds_nested_parent() {
        let mut container = Container {
            id: 1,
            children: vec![Container {
                id: 2,
                children: vec![Container {
                    id: 3,
                    str_id: Some("deeply-nested".to_string()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let parent = container.find_parent_by_str_id_mut("deeply-nested");
        assert!(parent.is_some());
        assert_eq!(parent.unwrap().id, 2);
    }

    #[test_log::test]
    fn is_span_returns_false_when_child_is_not_span() {
        let container = Container {
            element: Element::Span,
            children: vec![Container {
                element: Element::Div,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!container.is_span());
    }

    #[test_log::test]
    fn is_span_returns_true_when_all_children_are_spans() {
        let container = Container {
            element: Element::Span,
            children: vec![
                Container {
                    element: Element::Span,
                    ..Default::default()
                },
                Container {
                    element: Element::Raw {
                        value: "text".to_string(),
                    },
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!(container.is_span());
    }

    #[test_log::test]
    fn is_flex_container_returns_true_with_justify_content() {
        let container = Container {
            justify_content: Some(JustifyContent::Center),
            ..Default::default()
        };
        assert!(container.is_flex_container());
    }

    #[test_log::test]
    fn is_flex_container_returns_true_with_align_items() {
        let container = Container {
            align_items: Some(AlignItems::Center),
            ..Default::default()
        };
        assert!(container.is_flex_container());
    }

    #[test_log::test]
    fn is_flex_container_returns_true_with_column_gap() {
        let container = Container {
            column_gap: Some(Number::Integer(10)),
            ..Default::default()
        };
        assert!(container.is_flex_container());
    }

    #[test_log::test]
    fn is_flex_container_returns_true_when_child_has_flex() {
        let container = Container {
            children: vec![Container {
                flex: Some(Flex::default()),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(container.is_flex_container());
    }

    #[test_log::test]
    fn replace_id_children_with_elements_replaces_children() {
        let mut container = Container {
            id: 1,
            children: vec![Container {
                id: 2,
                children: vec![Container {
                    id: 10,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        let replacements = vec![
            Container {
                id: 100,
                ..Default::default()
            },
            Container {
                id: 101,
                ..Default::default()
            },
        ];

        let original = container.replace_id_children_with_elements(replacements, 2);

        assert!(original.is_some());
        let original_children = original.unwrap();
        assert_eq!(original_children.len(), 1);
        assert_eq!(original_children[0].id, 10);

        let target = container.find_element_by_id(2).unwrap();
        assert_eq!(target.children.len(), 2);
        assert_eq!(target.children[0].id, 100);
        assert_eq!(target.children[1].id, 101);
    }

    #[test_log::test]
    fn replace_id_children_with_elements_returns_none_for_missing_id() {
        let mut container = Container {
            id: 1,
            ..Default::default()
        };

        let result = container.replace_id_children_with_elements(vec![], 999);
        assert!(result.is_none());
    }

    #[test_log::test]
    fn replace_str_id_children_with_elements_replaces_children() {
        let mut container = Container {
            id: 1,
            children: vec![Container {
                id: 2,
                str_id: Some("target".to_string()),
                children: vec![Container {
                    id: 10,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        let replacements = vec![Container {
            id: 200,
            ..Default::default()
        }];

        let original = container.replace_str_id_children_with_elements(replacements, "target");

        assert!(original.is_some());
        let original_children = original.unwrap();
        assert_eq!(original_children.len(), 1);
        assert_eq!(original_children[0].id, 10);

        let target = container.find_element_by_str_id("target").unwrap();
        assert_eq!(target.children.len(), 1);
        assert_eq!(target.children[0].id, 200);
    }

    #[test_log::test]
    fn replace_str_id_children_with_elements_returns_none_for_missing_str_id() {
        let mut container = Container {
            id: 1,
            ..Default::default()
        };

        let result = container.replace_str_id_children_with_elements(vec![], "nonexistent");
        assert!(result.is_none());
    }

    #[test_log::test]
    fn replace_id_with_elements_replaces_element_and_returns_original() {
        let mut container = Container {
            id: 1,
            children: vec![
                Container {
                    id: 2,
                    ..Default::default()
                },
                Container {
                    id: 3,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let replacements = vec![
            Container {
                id: 100,
                ..Default::default()
            },
            Container {
                id: 101,
                ..Default::default()
            },
        ];

        let original = container.replace_id_with_elements(replacements, 2);

        assert!(original.is_some());
        assert_eq!(original.unwrap().id, 2);
        assert_eq!(container.children.len(), 3);
        assert_eq!(container.children[0].id, 100);
        assert_eq!(container.children[1].id, 101);
        assert_eq!(container.children[2].id, 3);
    }

    #[test_log::test]
    fn replace_id_with_elements_returns_none_for_missing_id() {
        let mut container = Container {
            id: 1,
            ..Default::default()
        };

        let result = container.replace_id_with_elements(vec![], 999);
        assert!(result.is_none());
    }

    #[test_log::test]
    fn replace_str_id_with_elements_replaces_element_and_returns_original() {
        let mut container = Container {
            id: 1,
            children: vec![
                Container {
                    id: 2,
                    str_id: Some("to-replace".to_string()),
                    ..Default::default()
                },
                Container {
                    id: 3,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let replacements = vec![Container {
            id: 200,
            str_id: Some("replacement".to_string()),
            ..Default::default()
        }];

        let original = container.replace_str_id_with_elements(replacements, "to-replace");

        assert!(original.is_some());
        assert_eq!(original.unwrap().id, 2);
        assert_eq!(container.children.len(), 2);
        assert_eq!(container.children[0].id, 200);
        assert_eq!(
            container.children[0].str_id,
            Some("replacement".to_string())
        );
        assert_eq!(container.children[1].id, 3);
    }

    #[test_log::test]
    fn replace_str_id_with_elements_returns_none_for_missing_str_id() {
        let mut container = Container {
            id: 1,
            ..Default::default()
        };

        let result = container.replace_str_id_with_elements(vec![], "nonexistent");
        assert!(result.is_none());
    }

    #[test_log::test]
    fn iter_overrides_returns_empty_for_no_overrides() {
        let container = Container::default();
        assert_eq!(container.iter_overrides(false).count(), 0);
    }

    #[test_log::test]
    fn visible_elements_filters_hidden() {
        let container = Container {
            children: vec![
                Container {
                    hidden: Some(true),
                    ..Default::default()
                },
                Container {
                    hidden: Some(false),
                    ..Default::default()
                },
                Container::default(),
            ],
            ..Default::default()
        };
        assert_eq!(container.visible_elements().count(), 2);
    }

    #[test_log::test]
    fn relative_positioned_elements_filters_absolute() {
        let container = Container {
            children: vec![
                Container {
                    position: Some(Position::Absolute),
                    ..Default::default()
                },
                Container {
                    position: Some(Position::Relative),
                    ..Default::default()
                },
                Container::default(),
            ],
            ..Default::default()
        };
        assert_eq!(container.relative_positioned_elements().count(), 2);
    }

    #[test_log::test]
    fn absolute_positioned_elements_only_returns_absolute() {
        let container = Container {
            children: vec![
                Container {
                    position: Some(Position::Absolute),
                    ..Default::default()
                },
                Container {
                    position: Some(Position::Relative),
                    ..Default::default()
                },
                Container::default(),
            ],
            ..Default::default()
        };
        assert_eq!(container.absolute_positioned_elements().count(), 1);
    }

    #[test_log::test]
    fn fixed_positioned_elements_only_returns_fixed() {
        let container = Container {
            children: vec![
                Container {
                    position: Some(Position::Fixed),
                    ..Default::default()
                },
                Container {
                    position: Some(Position::Sticky),
                    ..Default::default()
                },
                Container {
                    position: Some(Position::Absolute),
                    ..Default::default()
                },
                Container::default(),
            ],
            ..Default::default()
        };
        assert_eq!(container.fixed_positioned_elements().count(), 1);
        let mut container = container;
        for fixed in container.fixed_positioned_elements_mut() {
            assert_eq!(fixed.position, Some(Position::Fixed));
            fixed.hidden = Some(true);
        }
        assert_eq!(container.fixed_positioned_elements().count(), 0);
        assert_eq!(container.children[1].position, Some(Position::Sticky));
        assert!(!container.children[1].is_hidden());
    }
}

#[cfg(test)]
mod test_element_methods {
    use crate::{Element, HeaderSize};

    #[test_log::test]
    fn allows_children_returns_true_for_container_elements() {
        assert!(Element::Div.allows_children());
        assert!(Element::Aside.allows_children());
        assert!(Element::Main.allows_children());
        assert!(Element::Header.allows_children());
        assert!(Element::Footer.allows_children());
        assert!(Element::Section.allows_children());
        assert!(
            Element::Form {
                action: None,
                method: None,
                multipart: false,
            }
            .allows_children()
        );
        assert!(Element::Span.allows_children());
        assert!(Element::UnorderedList.allows_children());
        assert!(Element::OrderedList.allows_children());
        assert!(Element::ListItem.allows_children());
        assert!(Element::Table.allows_children());
        assert!(Element::THead.allows_children());
        assert!(Element::TBody.allows_children());
        assert!(Element::TR.allows_children());
        assert!(Element::Details { open: None }.allows_children());
        assert!(Element::Summary.allows_children());
    }

    #[test_log::test]
    fn allows_children_returns_true_for_elements_with_fields() {
        assert!(Element::Button { r#type: None }.allows_children());
        assert!(
            Element::Anchor {
                target: None,
                href: None
            }
            .allows_children()
        );
        assert!(
            Element::Heading {
                size: HeaderSize::H1
            }
            .allows_children()
        );
        assert!(
            Element::TH {
                rows: None,
                columns: None
            }
            .allows_children()
        );
        assert!(
            Element::TD {
                rows: None,
                columns: None
            }
            .allows_children()
        );
    }

    #[test_log::test]
    fn allows_children_returns_false_for_leaf_elements() {
        assert!(
            !Element::Raw {
                value: "test".to_string()
            }
            .allows_children()
        );
        assert!(
            !Element::Image {
                source: None,
                alt: None,
                fit: None,
                source_set: None,
                sizes: None,
                loading: None,
                placeholder: None
            }
            .allows_children()
        );
        assert!(
            !Element::Textarea {
                value: String::new(),
                placeholder: None,
                name: None,
                rows: None,
                cols: None
            }
            .allows_children()
        );
        assert!(
            !Element::Input {
                input: crate::Input::Text {
                    value: None,
                    placeholder: None
                },
                name: None,
                autofocus: None
            }
            .allows_children()
        );
    }

    #[test_log::test]
    fn tag_display_str_returns_expected_strings() {
        assert_eq!(Element::Div.tag_display_str(), "Div");
        assert_eq!(
            Element::Raw {
                value: String::new()
            }
            .tag_display_str(),
            "Raw"
        );
        assert_eq!(Element::Span.tag_display_str(), "Span");
        assert_eq!(
            Element::Heading {
                size: HeaderSize::H2
            }
            .tag_display_str(),
            "Heading"
        );
        assert_eq!(Element::Table.tag_display_str(), "Table");
        assert_eq!(Element::Button { r#type: None }.tag_display_str(), "Button");
    }
}

#[cfg(test)]
mod test_bfs_traversal {
    use crate::Container;

    #[test_log::test]
    fn bfs_visit_visits_all_nodes() {
        let container = Container {
            id: 1,
            children: vec![
                Container {
                    id: 2,
                    children: vec![Container {
                        id: 4,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Container {
                    id: 3,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mut visited_ids = Vec::new();
        let _ = container.bfs_visit(|c| visited_ids.push(c.id));

        // Should visit all nodes
        assert!(visited_ids.contains(&1));
        assert!(visited_ids.contains(&2));
        assert!(visited_ids.contains(&3));
        assert!(visited_ids.contains(&4));
    }

    #[test_log::test]
    fn bfs_traverse_visits_nodes_with_children() {
        let container = Container {
            id: 1,
            children: vec![
                Container {
                    id: 2,
                    children: vec![Container {
                        id: 4,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Container {
                    id: 3,
                    children: vec![Container {
                        id: 5,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let bfs = container.bfs();
        let mut visited_ids = Vec::new();
        bfs.traverse(&container, |c| visited_ids.push(c.id));

        // Traverse only visits nodes that have children (the paths to them)
        // So it visits the parents of the leaf nodes
        assert!(visited_ids.contains(&1) || visited_ids.contains(&2) || visited_ids.contains(&3));
    }

    #[test_log::test]
    fn bfs_paths_from_container_creates_structure() {
        let container = Container {
            id: 1,
            children: vec![Container {
                id: 2,
                children: vec![Container {
                    id: 3,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        let bfs = crate::BfsPaths::from(&container);
        let mut count = 0;
        bfs.traverse(&container, |_| count += 1);

        // Should have visited some nodes
        assert!(count >= 1);
    }

    #[test_log::test]
    fn container_from_vec_creates_div_with_children() {
        let children = vec![
            Container {
                id: 1,
                ..Default::default()
            },
            Container {
                id: 2,
                ..Default::default()
            },
        ];
        let container: Container = children.into();

        assert!(matches!(container.element, crate::Element::Div));
        assert_eq!(container.children.len(), 2);
    }
}

static EPSILON: f32 = 0.00001;

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            #[allow(clippy::cast_precision_loss)]
            (Self::Real(float), Self::Integer(int))
            | (Self::RealPercent(float), Self::IntegerPercent(int))
            | (Self::RealVw(float), Self::IntegerVw(int))
            | (Self::RealVh(float), Self::IntegerVh(int))
            | (Self::RealDvw(float), Self::IntegerDvw(int))
            | (Self::RealDvh(float), Self::IntegerDvh(int))
            | (Self::Integer(int), Self::Real(float))
            | (Self::IntegerPercent(int), Self::RealPercent(float))
            | (Self::IntegerVw(int), Self::RealVw(float))
            | (Self::IntegerVh(int), Self::RealVh(float))
            | (Self::IntegerDvw(int), Self::RealDvw(float))
            | (Self::IntegerDvh(int), Self::RealDvh(float)) => {
                (*int as f32 - *float).abs() < EPSILON
            }
            (Self::Real(l), Self::Real(r))
            | (Self::RealPercent(l), Self::RealPercent(r))
            | (Self::RealVw(l), Self::RealVw(r))
            | (Self::RealVh(l), Self::RealVh(r))
            | (Self::RealDvw(l), Self::RealDvw(r))
            | (Self::RealDvh(l), Self::RealDvh(r)) => {
                l.is_infinite() && r.is_infinite()
                    || l.is_nan() && r.is_nan()
                    || (l - r).abs() < EPSILON
            }
            (Self::Integer(l), Self::Integer(r))
            | (Self::IntegerPercent(l), Self::IntegerPercent(r))
            | (Self::IntegerVw(l), Self::IntegerVw(r))
            | (Self::IntegerVh(l), Self::IntegerVh(r))
            | (Self::IntegerDvw(l), Self::IntegerDvw(r))
            | (Self::IntegerDvh(l), Self::IntegerDvh(r)) => l == r,
            (Self::Calc(l), Self::Calc(r)) => l == r,
            _ => false,
        }
    }
}

impl core::fmt::Display for Number {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Real(x) => {
                if x.abs() < EPSILON {
                    return f.write_fmt(format_args!("0"));
                }
                f.write_fmt(format_args!("{x}"))
            }
            Self::Integer(x) => {
                if *x == 0 {
                    return f.write_fmt(format_args!("0"));
                }
                f.write_fmt(format_args!("{x}"))
            }
            Self::RealPercent(x) => {
                if x.abs() < EPSILON {
                    return f.write_fmt(format_args!("0%"));
                }
                f.write_fmt(format_args!("{x}%"))
            }
            Self::IntegerPercent(x) => {
                if *x == 0 {
                    return f.write_fmt(format_args!("0%"));
                }
                f.write_fmt(format_args!("{x}%"))
            }
            Self::RealVw(x) => {
                if x.abs() < EPSILON {
                    return f.write_fmt(format_args!("0vw"));
                }
                f.write_fmt(format_args!("{x}vw"))
            }
            Self::IntegerVw(x) => {
                if *x == 0 {
                    return f.write_fmt(format_args!("0vw"));
                }
                f.write_fmt(format_args!("{x}vw"))
            }
            Self::RealVh(x) => {
                if x.abs() < EPSILON {
                    return f.write_fmt(format_args!("0vh"));
                }
                f.write_fmt(format_args!("{x}vh"))
            }
            Self::IntegerVh(x) => {
                if *x == 0 {
                    return f.write_fmt(format_args!("0vh"));
                }
                f.write_fmt(format_args!("{x}vh"))
            }
            Self::RealDvw(x) => {
                if x.abs() < EPSILON {
                    return f.write_fmt(format_args!("0dvw"));
                }
                f.write_fmt(format_args!("{x}dvw"))
            }
            Self::IntegerDvw(x) => {
                if *x == 0 {
                    return f.write_fmt(format_args!("0dvw"));
                }
                f.write_fmt(format_args!("{x}dvw"))
            }
            Self::RealDvh(x) => {
                if x.abs() < EPSILON {
                    return f.write_fmt(format_args!("0dvh"));
                }
                f.write_fmt(format_args!("{x}dvh"))
            }
            Self::IntegerDvh(x) => {
                if *x == 0 {
                    return f.write_fmt(format_args!("0dvh"));
                }
                f.write_fmt(format_args!("{x}dvh"))
            }
            Self::Calc(x) => f.write_fmt(format_args!("calc({x})")),
        }
    }
}

impl From<f32> for Number {
    fn from(x: f32) -> Self {
        Self::Real(x)
    }
}

impl From<f64> for Number {
    fn from(x: f64) -> Self {
        #[allow(clippy::cast_possible_truncation)]
        Self::Real(x as f32)
    }
}

impl From<i8> for Number {
    fn from(x: i8) -> Self {
        Self::Integer(x.into())
    }
}

impl From<i16> for Number {
    fn from(x: i16) -> Self {
        Self::Integer(x.into())
    }
}

impl From<i32> for Number {
    fn from(x: i32) -> Self {
        Self::Integer(x.into())
    }
}

impl From<i64> for Number {
    fn from(x: i64) -> Self {
        Self::Integer(x)
    }
}

impl From<u8> for Number {
    fn from(x: u8) -> Self {
        Self::Integer(x.into())
    }
}

impl From<u16> for Number {
    fn from(x: u16) -> Self {
        Self::Integer(x.into())
    }
}

impl From<u32> for Number {
    fn from(x: u32) -> Self {
        Self::Integer(x.into())
    }
}

#[allow(clippy::fallible_impl_from)]
impl From<u64> for Number {
    fn from(x: u64) -> Self {
        Self::Integer(x.try_into().unwrap())
    }
}

impl Default for Number {
    fn default() -> Self {
        Self::Integer(0)
    }
}

impl From<String> for Number {
    fn from(x: String) -> Self {
        x.as_str().into()
    }
}

impl From<&String> for Number {
    fn from(x: &String) -> Self {
        x.as_str().into()
    }
}

#[allow(clippy::fallible_impl_from)]
impl From<&str> for Number {
    fn from(x: &str) -> Self {
        parse_number(x).unwrap()
    }
}

#[cfg(feature = "logic")]
impl From<hyperchad_actions::logic::IfExpression<i32, hyperchad_actions::logic::Responsive>>
    for Number
{
    fn from(
        if_expr: hyperchad_actions::logic::IfExpression<i32, hyperchad_actions::logic::Responsive>,
    ) -> Self {
        if let Some(default) = if_expr.default {
            Self::Integer(i64::from(default))
        } else if let Some(value) = if_expr.value {
            Self::Integer(i64::from(value))
        } else {
            Self::Integer(0)
        }
    }
}

#[cfg(feature = "logic")]
impl From<hyperchad_actions::logic::IfExpression<Self, hyperchad_actions::logic::Responsive>>
    for Number
{
    fn from(
        if_expr: hyperchad_actions::logic::IfExpression<Self, hyperchad_actions::logic::Responsive>,
    ) -> Self {
        if_expr
            .default
            .or(if_expr.value)
            .unwrap_or(Self::Integer(0))
    }
}

#[cfg(feature = "logic")]
impl From<hyperchad_actions::logic::IfExpression<i64, hyperchad_actions::logic::Responsive>>
    for Number
{
    fn from(
        if_expr: hyperchad_actions::logic::IfExpression<i64, hyperchad_actions::logic::Responsive>,
    ) -> Self {
        if let Some(default) = if_expr.default {
            Self::Integer(default)
        } else if let Some(value) = if_expr.value {
            Self::Integer(value)
        } else {
            Self::Integer(0)
        }
    }
}

#[cfg(feature = "logic")]
impl From<hyperchad_actions::logic::IfExpression<f32, hyperchad_actions::logic::Responsive>>
    for Number
{
    fn from(
        if_expr: hyperchad_actions::logic::IfExpression<f32, hyperchad_actions::logic::Responsive>,
    ) -> Self {
        if let Some(default) = if_expr.default {
            Self::Real(default)
        } else if let Some(value) = if_expr.value {
            Self::Real(value)
        } else {
            Self::Real(0.0)
        }
    }
}

/// Wrapper for boolean values with conditional logic support.
#[cfg(feature = "logic")]
pub struct BoolWrapper(pub bool);

#[cfg(feature = "logic")]
impl From<bool> for BoolWrapper {
    fn from(value: bool) -> Self {
        Self(value)
    }
}

#[cfg(feature = "logic")]
impl From<BoolWrapper> for bool {
    fn from(wrapper: BoolWrapper) -> Self {
        wrapper.0
    }
}

#[cfg(feature = "logic")]
impl From<hyperchad_actions::logic::IfExpression<bool, hyperchad_actions::logic::Responsive>>
    for BoolWrapper
{
    fn from(
        if_expr: hyperchad_actions::logic::IfExpression<bool, hyperchad_actions::logic::Responsive>,
    ) -> Self {
        // Without an `or_else`, the condition alone sets it
        Self(if_expr.default.unwrap_or(false))
    }
}

#[cfg(feature = "logic")]
impl<T> From<hyperchad_actions::logic::IfExpression<T, hyperchad_actions::logic::Responsive>>
    for Flex
where
    T: Into<Self>,
{
    fn from(
        if_expr: hyperchad_actions::logic::IfExpression<T, hyperchad_actions::logic::Responsive>,
    ) -> Self {
        // Without an `or_else`, the condition alone sets it
        if_expr.default.map_or_else(Self::default, Into::into)
    }
}

/// Text decoration configuration including underline, overline, and strikethrough.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct TextDecoration {
    /// Color of the decoration line.
    pub color: Option<Color>,
    /// Types of decoration lines to apply.
    pub line: Vec<TextDecorationLine>,
    /// Style of the decoration line.
    pub style: Option<TextDecorationStyle>,
    /// Thickness of the decoration line.
    pub thickness: Option<Number>,
}

/// Flexbox sizing configuration with grow, shrink, and basis values.
///
/// The default is the `flex: 1` shorthand (`1 1 0%`); [`Flex::initial`] is
/// what an item has before any is set (`0 1 auto`), which setting just one of
/// `flex-grow`, `flex-shrink` or `flex-basis` starts from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Flex {
    /// Flex grow factor.
    pub grow: Number,
    /// Flex shrink factor.
    pub shrink: Number,
    /// Flex basis size; `None` is `auto`, the item's own size.
    pub basis: Option<Number>,
}

impl Default for Flex {
    fn default() -> Self {
        Self {
            grow: Number::Integer(1),
            shrink: Number::Integer(1),
            basis: Some(Number::IntegerPercent(0)),
        }
    }
}

impl Flex {
    /// An item's flex before any is set: `0 1 auto`.
    #[must_use]
    pub const fn initial() -> Self {
        Self {
            grow: Number::Integer(0),
            shrink: Number::Integer(1),
            basis: None,
        }
    }
}

impl From<i32> for Flex {
    fn from(i: i32) -> Self {
        Self::from(i64::from(i))
    }
}

impl From<i64> for Flex {
    fn from(i: i64) -> Self {
        Self {
            grow: Number::Integer(i),
            ..Default::default()
        }
    }
}

/// Conditions that trigger responsive layout changes.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ResponsiveTrigger {
    /// Triggered when container width is at most the specified value.
    MaxWidth(Number),
    /// Triggered when container height is at most the specified value.
    MaxHeight(Number),
}

impl ResponsiveTrigger {
    /// Whether a viewport of `width`×`height` CSS pixels matches this trigger,
    /// like the `max-width`/`max-height` media query it becomes in HTML.
    #[must_use]
    pub fn matches(&self, width: f32, height: f32) -> bool {
        match self {
            Self::MaxWidth(number) => width <= number.calc(width, width, height),
            Self::MaxHeight(number) => height <= number.calc(height, width, height),
        }
    }
}

/// Configuration override applied when a condition is met.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ConfigOverride {
    /// Condition that must be satisfied for overrides to apply.
    pub condition: OverrideCondition,
    /// Style properties to override when condition is met.
    pub overrides: Vec<OverrideItem>,
    /// Default override if condition is not met.
    pub default: Option<OverrideItem>,
}

/// Condition type for configuration overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum OverrideCondition {
    /// Condition based on responsive target name.
    ResponsiveTarget {
        /// Name of the responsive target.
        name: String,
    },
    /// A UI state, which the renderer keeps across navigation, having a
    /// value (see `ActionType::UiState`).
    UiState {
        /// The state's name.
        key: String,
        /// The value it must have.
        value: String,
    },
    /// All of these conditions.
    All(Vec<Self>),
}

/// What override conditions are checked against.
#[derive(Clone, Copy, Debug)]
pub struct OverrideEnv<'a> {
    /// The registered breakpoints, by name.
    pub triggers: &'a BTreeMap<String, ResponsiveTrigger>,
    /// The viewport's width in CSS pixels.
    pub width: f32,
    /// The viewport's height in CSS pixels.
    pub height: f32,
    /// The UI states' current values, by name.
    pub ui_state: &'a BTreeMap<String, String>,
}

impl OverrideCondition {
    /// Whether this condition holds in `env`. A breakpoint that isn't
    /// registered never matches; nor does a UI state that isn't set.
    #[must_use]
    pub fn matches(&self, env: &OverrideEnv<'_>) -> bool {
        match self {
            Self::ResponsiveTarget { name } => env
                .triggers
                .get(name)
                .is_some_and(|trigger| trigger.matches(env.width, env.height)),
            Self::UiState { key, value } => env.ui_state.get(key) == Some(value),
            Self::All(conditions) => conditions.iter().all(|condition| condition.matches(env)),
        }
    }

    /// This condition as the template condition it's written with.
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn to_responsive(&self) -> hyperchad_actions::logic::Responsive {
        use hyperchad_actions::logic::Responsive;

        match self {
            Self::ResponsiveTarget { name } => Responsive::Target(name.clone()),
            Self::UiState { key, value } => Responsive::UiState {
                key: key.clone(),
                value: value.clone(),
            },
            Self::All(conditions) => {
                Responsive::All(conditions.iter().map(Self::to_responsive).collect())
            }
        }
    }

    /// The conditions a template condition stands for, any of which applies
    /// its overrides: `if_responsive_any` matches any of its breakpoints, so
    /// it's one condition each.
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn from_responsive(responsive: hyperchad_actions::logic::Responsive) -> Vec<Self> {
        use hyperchad_actions::logic::Responsive;

        match responsive {
            Responsive::Target(name) => vec![Self::ResponsiveTarget { name }],
            Responsive::Targets(names) => names
                .into_iter()
                .map(|name| Self::ResponsiveTarget { name })
                .collect(),
            Responsive::UiState { key, value } => vec![Self::UiState { key, value }],
            // Every combination of one alternative of each
            Responsive::All(all) => all
                .into_iter()
                .map(Self::from_responsive)
                .fold(vec![Vec::new()], |combinations, alternatives| {
                    combinations
                        .iter()
                        .flat_map(|combination| {
                            alternatives.iter().map(move |alternative| {
                                let mut combination = combination.clone();
                                combination.push(alternative.clone());
                                combination
                            })
                        })
                        .collect()
                })
                .into_iter()
                .map(Self::All)
                .collect(),
        }
    }

    /// Whether this condition depends on a UI state.
    #[must_use]
    pub fn uses_ui_state(&self) -> bool {
        match self {
            Self::ResponsiveTarget { .. } => false,
            Self::UiState { .. } => true,
            Self::All(conditions) => conditions.iter().any(Self::uses_ui_state),
        }
    }
}

impl From<String> for OverrideCondition {
    fn from(value: String) -> Self {
        Self::ResponsiveTarget { name: value }
    }
}

impl From<&str> for OverrideCondition {
    fn from(value: &str) -> Self {
        value.to_string().into()
    }
}

/// Style property that can be overridden based on conditions.
///
/// Represents individual style properties that can be dynamically changed
/// when responsive conditions are met.
#[derive(Clone, Debug, PartialEq, EnumDiscriminants)]
#[strum_discriminants(derive(EnumIter))]
#[strum_discriminants(name(OverrideItemType))]
#[strum_discriminants(vis(pub(crate)))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum OverrideItem {
    /// Element ID override.
    StrId(String),
    /// CSS class list override.
    Classes(Vec<String>),
    /// Layout direction override (row, column, etc.).
    Direction(LayoutDirection),
    /// Horizontal overflow behavior override.
    OverflowX(LayoutOverflow),
    /// Vertical overflow behavior override.
    OverflowY(LayoutOverflow),
    /// Grid cell size override for grid layouts.
    GridCellSize(Number),
    /// Main axis alignment override (flex-start, center, space-between, etc.).
    JustifyContent(JustifyContent),
    /// Cross axis alignment override (flex-start, center, stretch, etc.).
    AlignItems(AlignItems),
    /// Text alignment override (left, center, right, justify).
    TextAlign(TextAlign),
    /// White space handling override (normal, nowrap, pre, etc.).
    WhiteSpace(WhiteSpace),
    /// Text decoration styling override (underline, line-through, etc.).
    TextDecoration(TextDecoration),
    /// Font family list override.
    FontFamily(Vec<String>),
    /// Font weight override (normal, bold, numeric values).
    FontWeight(FontWeight),
    /// Width override.
    Width(Number),
    /// Minimum width override.
    MinWidth(Number),
    /// Maximum width override.
    MaxWidth(Number),
    /// Height override.
    Height(Number),
    /// Minimum height override.
    MinHeight(Number),
    /// Maximum height override.
    MaxHeight(Number),
    /// Flex sizing override (grow, shrink, basis).
    Flex(Flex),
    /// Column gap override for flex/grid layouts.
    ColumnGap(Number),
    /// Row gap override for flex/grid layouts.
    RowGap(Number),
    /// Opacity override (0.0 to 1.0).
    Opacity(Number),
    /// Left position override for positioned elements.
    Left(Number),
    /// Right position override for positioned elements.
    Right(Number),
    /// Top position override for positioned elements.
    Top(Number),
    /// Bottom position override for positioned elements.
    Bottom(Number),
    /// Horizontal translation transform override.
    TranslateX(Number),
    /// Vertical translation transform override.
    TranslateY(Number),
    /// Cursor style override (pointer, default, text, etc.).
    Cursor(Cursor),
    /// User selection behavior override (auto, none, text, all).
    UserSelect(UserSelect),
    /// Text wrapping behavior override (normal, break-word, anywhere).
    OverflowWrap(OverflowWrap),
    /// Text overflow handling override (clip, ellipsis).
    TextOverflow(TextOverflow),
    /// Position type override (static, relative, absolute, fixed).
    Position(Position),
    /// Background color override.
    Background(Color),
    /// Top border override (color and width).
    BorderTop((Color, Number)),
    /// Right border override (color and width).
    BorderRight((Color, Number)),
    /// Bottom border override (color and width).
    BorderBottom((Color, Number)),
    /// Left border override (color and width).
    BorderLeft((Color, Number)),
    /// Top-left border radius override.
    BorderTopLeftRadius(Number),
    /// Top-right border radius override.
    BorderTopRightRadius(Number),
    /// Bottom-left border radius override.
    BorderBottomLeftRadius(Number),
    /// Bottom-right border radius override.
    BorderBottomRightRadius(Number),
    /// Left margin override.
    MarginLeft(Number),
    /// Right margin override.
    MarginRight(Number),
    /// Top margin override.
    MarginTop(Number),
    /// Bottom margin override.
    MarginBottom(Number),
    /// Left padding override.
    PaddingLeft(Number),
    /// Right padding override.
    PaddingRight(Number),
    /// Top padding override.
    PaddingTop(Number),
    /// Bottom padding override.
    PaddingBottom(Number),
    /// Font size override.
    FontSize(Number),
    /// Text color override.
    Color(Color),
    /// Visibility toggle override (true = hidden, false = visible).
    Hidden(bool),
    /// CSS visibility property override (visible, hidden, collapse).
    Visibility(Visibility),
}

impl OverrideItem {
    /// Serializes this override item to a JSON string.
    ///
    /// # Errors
    ///
    /// * If the serialization fails
    pub fn serialize(&self) -> Result<String, serde_json::Error> {
        match self {
            Self::StrId(x) => serde_json::to_string(x),
            Self::Direction(x) => serde_json::to_string(x),
            Self::OverflowX(x) | Self::OverflowY(x) => serde_json::to_string(x),
            Self::JustifyContent(x) => serde_json::to_string(x),
            Self::AlignItems(x) => serde_json::to_string(x),
            Self::TextAlign(x) => serde_json::to_string(x),
            Self::WhiteSpace(x) => serde_json::to_string(x),
            Self::TextDecoration(x) => serde_json::to_string(x),
            Self::Classes(x) | Self::FontFamily(x) => serde_json::to_string(x),
            Self::FontWeight(x) => serde_json::to_string(x),
            Self::Flex(x) => serde_json::to_string(x),
            Self::Width(x)
            | Self::MinWidth(x)
            | Self::MaxWidth(x)
            | Self::Height(x)
            | Self::MinHeight(x)
            | Self::MaxHeight(x)
            | Self::ColumnGap(x)
            | Self::RowGap(x)
            | Self::Opacity(x)
            | Self::Left(x)
            | Self::Right(x)
            | Self::Top(x)
            | Self::Bottom(x)
            | Self::TranslateX(x)
            | Self::TranslateY(x)
            | Self::BorderTopLeftRadius(x)
            | Self::BorderTopRightRadius(x)
            | Self::BorderBottomLeftRadius(x)
            | Self::BorderBottomRightRadius(x)
            | Self::MarginLeft(x)
            | Self::MarginRight(x)
            | Self::MarginTop(x)
            | Self::MarginBottom(x)
            | Self::PaddingLeft(x)
            | Self::PaddingRight(x)
            | Self::PaddingTop(x)
            | Self::PaddingBottom(x)
            | Self::FontSize(x)
            | Self::GridCellSize(x) => serde_json::to_string(x),
            Self::Cursor(x) => serde_json::to_string(x),
            Self::UserSelect(x) => serde_json::to_string(x),
            Self::OverflowWrap(x) => serde_json::to_string(x),
            Self::TextOverflow(x) => serde_json::to_string(x),
            Self::Position(x) => serde_json::to_string(x),
            Self::BorderTop(x)
            | Self::BorderRight(x)
            | Self::BorderBottom(x)
            | Self::BorderLeft(x) => serde_json::to_string(x),
            Self::Background(x) | Self::Color(x) => serde_json::to_string(x),
            Self::Hidden(x) => serde_json::to_string(x),
            Self::Visibility(x) => serde_json::to_string(x),
        }
    }

    /// Converts this override item to a JSON value.
    ///
    /// # Errors
    ///
    /// * If the serialization fails
    pub fn as_value(&self) -> Result<Value, serde_json::Error> {
        match self {
            Self::StrId(x) => serde_json::to_value(x),
            Self::Direction(x) => serde_json::to_value(x),
            Self::OverflowX(x) | Self::OverflowY(x) => serde_json::to_value(x),
            Self::JustifyContent(x) => serde_json::to_value(x),
            Self::AlignItems(x) => serde_json::to_value(x),
            Self::TextAlign(x) => serde_json::to_value(x),
            Self::WhiteSpace(x) => serde_json::to_value(x),
            Self::TextDecoration(x) => serde_json::to_value(x),
            Self::Classes(x) | Self::FontFamily(x) => serde_json::to_value(x),
            Self::FontWeight(x) => serde_json::to_value(x),
            Self::Flex(x) => serde_json::to_value(x),
            Self::Width(x)
            | Self::MinWidth(x)
            | Self::MaxWidth(x)
            | Self::Height(x)
            | Self::MinHeight(x)
            | Self::MaxHeight(x)
            | Self::ColumnGap(x)
            | Self::RowGap(x)
            | Self::Opacity(x)
            | Self::Left(x)
            | Self::Right(x)
            | Self::Top(x)
            | Self::Bottom(x)
            | Self::TranslateX(x)
            | Self::TranslateY(x)
            | Self::BorderTopLeftRadius(x)
            | Self::BorderTopRightRadius(x)
            | Self::BorderBottomLeftRadius(x)
            | Self::BorderBottomRightRadius(x)
            | Self::MarginLeft(x)
            | Self::MarginRight(x)
            | Self::MarginTop(x)
            | Self::MarginBottom(x)
            | Self::PaddingLeft(x)
            | Self::PaddingRight(x)
            | Self::PaddingTop(x)
            | Self::PaddingBottom(x)
            | Self::FontSize(x)
            | Self::GridCellSize(x) => serde_json::to_value(x),
            Self::Cursor(x) => serde_json::to_value(x),
            Self::UserSelect(x) => serde_json::to_value(x),
            Self::OverflowWrap(x) => serde_json::to_value(x),
            Self::TextOverflow(x) => serde_json::to_value(x),
            Self::Position(x) => serde_json::to_value(x),
            Self::BorderTop(x)
            | Self::BorderRight(x)
            | Self::BorderBottom(x)
            | Self::BorderLeft(x) => serde_json::to_value(x),
            Self::Background(x) | Self::Color(x) => serde_json::to_value(x),
            Self::Hidden(x) => serde_json::to_value(x),
            Self::Visibility(x) => serde_json::to_value(x),
        }
    }

    /// Returns a type-erased reference to the inner value as a trait object.
    #[must_use]
    pub fn as_any<'a>(&'a self) -> Box<dyn Any + 'a> {
        match self {
            Self::StrId(x) => Box::new(x),
            Self::Direction(x) => Box::new(x),
            Self::OverflowX(x) | Self::OverflowY(x) => Box::new(x),
            Self::JustifyContent(x) => Box::new(x),
            Self::AlignItems(x) => Box::new(x),
            Self::TextAlign(x) => Box::new(x),
            Self::WhiteSpace(x) => Box::new(x),
            Self::TextDecoration(x) => Box::new(x),
            Self::Classes(x) | Self::FontFamily(x) => Box::new(x),
            Self::FontWeight(x) => Box::new(x),
            Self::Flex(x) => Box::new(x),
            Self::Width(x)
            | Self::MinWidth(x)
            | Self::MaxWidth(x)
            | Self::Height(x)
            | Self::MinHeight(x)
            | Self::MaxHeight(x)
            | Self::ColumnGap(x)
            | Self::RowGap(x)
            | Self::Opacity(x)
            | Self::Left(x)
            | Self::Right(x)
            | Self::Top(x)
            | Self::Bottom(x)
            | Self::TranslateX(x)
            | Self::TranslateY(x)
            | Self::BorderTopLeftRadius(x)
            | Self::BorderTopRightRadius(x)
            | Self::BorderBottomLeftRadius(x)
            | Self::BorderBottomRightRadius(x)
            | Self::MarginLeft(x)
            | Self::MarginRight(x)
            | Self::MarginTop(x)
            | Self::MarginBottom(x)
            | Self::PaddingLeft(x)
            | Self::PaddingRight(x)
            | Self::PaddingTop(x)
            | Self::PaddingBottom(x)
            | Self::FontSize(x)
            | Self::GridCellSize(x) => Box::new(x),
            Self::Cursor(x) => Box::new(x),
            Self::UserSelect(x) => Box::new(x),
            Self::OverflowWrap(x) => Box::new(x),
            Self::TextOverflow(x) => Box::new(x),
            Self::Position(x) => Box::new(x),
            Self::BorderTop(x)
            | Self::BorderRight(x)
            | Self::BorderBottom(x)
            | Self::BorderLeft(x) => Box::new(x),
            Self::Background(x) | Self::Color(x) => Box::new(x),
            Self::Hidden(x) => Box::new(x),
            Self::Visibility(x) => Box::new(x),
        }
    }

    /// # Errors
    ///
    /// * If the serialization fails
    #[cfg(feature = "logic")]
    #[allow(clippy::too_many_lines)]
    fn as_json_if_expression_string(
        &self,
        responsive: hyperchad_actions::logic::Responsive,
        default: Option<&Self>,
    ) -> Result<String, serde_json::Error> {
        match self {
            Self::StrId(x) => {
                let mut expr = responsive.then::<&String>(x);

                if let Some(Self::StrId(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::Direction(x) => {
                let mut expr = responsive.then::<&LayoutDirection>(x);

                if let Some(Self::Direction(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::OverflowX(x) | Self::OverflowY(x) => {
                let mut expr = responsive.then::<&LayoutOverflow>(x);

                if let Some(Self::OverflowX(default) | Self::OverflowY(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::JustifyContent(x) => {
                let mut expr = responsive.then::<&JustifyContent>(x);

                if let Some(Self::JustifyContent(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::AlignItems(x) => {
                let mut expr = responsive.then::<&AlignItems>(x);

                if let Some(Self::AlignItems(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::TextAlign(x) => {
                let mut expr = responsive.then::<&TextAlign>(x);

                if let Some(Self::TextAlign(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::WhiteSpace(x) => {
                let mut expr = responsive.then::<&WhiteSpace>(x);

                if let Some(Self::WhiteSpace(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::TextDecoration(x) => {
                let mut expr = responsive.then::<&TextDecoration>(x);

                if let Some(Self::TextDecoration(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::Classes(x) | Self::FontFamily(x) => {
                let mut expr = responsive.then::<&Vec<String>>(x);

                if let Some(Self::Classes(default) | Self::FontFamily(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::FontWeight(x) => {
                let mut expr = responsive.then::<&FontWeight>(x);

                if let Some(Self::FontWeight(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::Flex(x) => {
                let mut expr = responsive.then::<&Flex>(x);

                if let Some(Self::Flex(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::Width(x)
            | Self::MinWidth(x)
            | Self::MaxWidth(x)
            | Self::Height(x)
            | Self::MinHeight(x)
            | Self::MaxHeight(x)
            | Self::ColumnGap(x)
            | Self::RowGap(x)
            | Self::Opacity(x)
            | Self::Left(x)
            | Self::Right(x)
            | Self::Top(x)
            | Self::Bottom(x)
            | Self::TranslateX(x)
            | Self::TranslateY(x)
            | Self::BorderTopLeftRadius(x)
            | Self::BorderTopRightRadius(x)
            | Self::BorderBottomLeftRadius(x)
            | Self::BorderBottomRightRadius(x)
            | Self::MarginLeft(x)
            | Self::MarginRight(x)
            | Self::MarginTop(x)
            | Self::MarginBottom(x)
            | Self::PaddingLeft(x)
            | Self::PaddingRight(x)
            | Self::PaddingTop(x)
            | Self::PaddingBottom(x)
            | Self::FontSize(x)
            | Self::GridCellSize(x) => {
                let mut expr = responsive.then::<&Number>(x);

                if let Some(
                    Self::Width(default)
                    | Self::MinWidth(default)
                    | Self::MaxWidth(default)
                    | Self::Height(default)
                    | Self::MinHeight(default)
                    | Self::MaxHeight(default)
                    | Self::ColumnGap(default)
                    | Self::RowGap(default)
                    | Self::Opacity(default)
                    | Self::Left(default)
                    | Self::Right(default)
                    | Self::Top(default)
                    | Self::Bottom(default)
                    | Self::TranslateX(default)
                    | Self::TranslateY(default)
                    | Self::BorderTopLeftRadius(default)
                    | Self::BorderTopRightRadius(default)
                    | Self::BorderBottomLeftRadius(default)
                    | Self::BorderBottomRightRadius(default)
                    | Self::MarginLeft(default)
                    | Self::MarginRight(default)
                    | Self::MarginTop(default)
                    | Self::MarginBottom(default)
                    | Self::PaddingLeft(default)
                    | Self::PaddingRight(default)
                    | Self::PaddingTop(default)
                    | Self::PaddingBottom(default)
                    | Self::FontSize(default)
                    | Self::GridCellSize(default),
                ) = default
                {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::Cursor(x) => {
                let mut expr = responsive.then::<&Cursor>(x);

                if let Some(Self::Cursor(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::UserSelect(x) => {
                let mut expr = responsive.then::<&UserSelect>(x);

                if let Some(Self::UserSelect(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::OverflowWrap(x) => {
                let mut expr = responsive.then::<&OverflowWrap>(x);

                if let Some(Self::OverflowWrap(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::TextOverflow(x) => {
                let mut expr = responsive.then::<&TextOverflow>(x);

                if let Some(Self::TextOverflow(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::Position(x) => {
                let mut expr = responsive.then::<&Position>(x);

                if let Some(Self::Position(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::BorderTop(x)
            | Self::BorderRight(x)
            | Self::BorderBottom(x)
            | Self::BorderLeft(x) => {
                let mut expr = responsive.then::<&(Color, Number)>(x);

                if let Some(
                    Self::BorderTop(default)
                    | Self::BorderRight(default)
                    | Self::BorderBottom(default)
                    | Self::BorderLeft(default),
                ) = default
                {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::Background(x) | Self::Color(x) => {
                let mut expr = responsive.then::<&Color>(x);

                if let Some(Self::Background(default) | Self::Color(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::Hidden(x) => {
                let mut expr = responsive.then::<&bool>(x);

                if let Some(Self::Hidden(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
            Self::Visibility(x) => {
                let mut expr = responsive.then::<&Visibility>(x);

                if let Some(Self::Visibility(default)) = default {
                    expr = expr.or_else(default);
                }

                serde_json::to_string(&expr)
            }
        }
    }
}

/// Pattern matches on [`OverrideItem`] variants and executes an action with the inner value.
///
/// This macro simplifies handling of [`OverrideItem`] enums by matching all variants
/// and binding the inner value to a specified identifier for use in an action expression.
///
/// # Parameters
///
/// * `$val` - The [`OverrideItem`] value to match against
/// * `$name` - Identifier to bind the inner value to in each match arm
/// * `$action` - Expression to execute for each matched variant, using `$name`
///
/// # Examples
///
/// ```rust
/// use hyperchad_transformer::{OverrideItem, Number, override_item};
/// let item = OverrideItem::Width(Number::from(100));
/// let result: String = override_item!(&item, val, {
///     // Action to perform with the value
///     format!("Width: {:?}", val)
/// });
/// ```
#[macro_export]
macro_rules! override_item {
    ($val:expr, $name:ident, $action:expr) => {{
        match $val {
            OverrideItem::StrId($name) => $action,
            OverrideItem::Direction($name) => $action,
            OverrideItem::OverflowX($name) | OverrideItem::OverflowY($name) => $action,
            OverrideItem::JustifyContent($name) => $action,
            OverrideItem::AlignItems($name) => $action,
            OverrideItem::TextAlign($name) => $action,
            OverrideItem::WhiteSpace($name) => $action,
            OverrideItem::TextDecoration($name) => $action,
            OverrideItem::Classes($name) | OverrideItem::FontFamily($name) => $action,
            OverrideItem::FontWeight($name) => $action,
            OverrideItem::Flex($name) => $action,
            OverrideItem::Width($name)
            | OverrideItem::MinWidth($name)
            | OverrideItem::MaxWidth($name)
            | OverrideItem::Height($name)
            | OverrideItem::MinHeight($name)
            | OverrideItem::MaxHeight($name)
            | OverrideItem::ColumnGap($name)
            | OverrideItem::RowGap($name)
            | OverrideItem::Opacity($name)
            | OverrideItem::Left($name)
            | OverrideItem::Right($name)
            | OverrideItem::Top($name)
            | OverrideItem::Bottom($name)
            | OverrideItem::TranslateX($name)
            | OverrideItem::TranslateY($name)
            | OverrideItem::BorderTopLeftRadius($name)
            | OverrideItem::BorderTopRightRadius($name)
            | OverrideItem::BorderBottomLeftRadius($name)
            | OverrideItem::BorderBottomRightRadius($name)
            | OverrideItem::MarginLeft($name)
            | OverrideItem::MarginRight($name)
            | OverrideItem::MarginTop($name)
            | OverrideItem::MarginBottom($name)
            | OverrideItem::PaddingLeft($name)
            | OverrideItem::PaddingRight($name)
            | OverrideItem::PaddingTop($name)
            | OverrideItem::PaddingBottom($name)
            | OverrideItem::FontSize($name)
            | OverrideItem::GridCellSize($name) => $action,
            OverrideItem::Cursor($name) => $action,
            OverrideItem::UserSelect($name) => $action,
            OverrideItem::OverflowWrap($name) => $action,
            OverrideItem::TextOverflow($name) => $action,
            OverrideItem::Position($name) => $action,
            OverrideItem::BorderTop($name)
            | OverrideItem::BorderRight($name)
            | OverrideItem::BorderBottom($name)
            | OverrideItem::BorderLeft($name) => $action,
            OverrideItem::Background($name) | OverrideItem::Color($name) => $action,
            OverrideItem::Hidden($name) => $action,
            OverrideItem::Visibility($name) => $action,
        }
    }};
}

/// Represents a layout container with style properties and child elements.
///
/// The main building block for constructing UI layouts. Contains all layout and styling
/// properties needed for rendering, along with child containers forming a tree structure.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct Container {
    /// Unique numeric identifier.
    pub id: usize,
    /// Optional string identifier.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub str_id: Option<String>,
    /// CSS class names.
    pub classes: Vec<String>,
    /// Custom data attributes.
    pub data: BTreeMap<String, String>,
    /// Element type and content.
    pub element: Element,
    /// Child containers.
    pub children: Vec<Self>,
    /// Layout direction (row or column).
    pub direction: LayoutDirection,
    /// Horizontal overflow behavior.
    pub overflow_x: LayoutOverflow,
    /// Vertical overflow behavior.
    pub overflow_y: LayoutOverflow,
    /// Grid cell size for grid layouts.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub grid_cell_size: Option<Number>,
    /// Main axis alignment (flex-start, center, space-between, etc.).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub justify_content: Option<JustifyContent>,
    /// Cross axis alignment (flex-start, center, stretch, etc.).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub align_items: Option<AlignItems>,
    /// Text alignment (left, center, right, justify).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub text_align: Option<TextAlign>,
    /// White space handling (normal, nowrap, pre, etc.).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub white_space: Option<WhiteSpace>,
    /// Text decoration styling.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub text_decoration: Option<TextDecoration>,
    /// Font family list.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub font_family: Option<Vec<String>>,
    /// Font weight.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub font_weight: Option<FontWeight>,
    /// Width of the container.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub width: Option<Number>,
    /// Minimum width constraint.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub min_width: Option<Number>,
    /// Maximum width constraint.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub max_width: Option<Number>,
    /// Height of the container.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub height: Option<Number>,
    /// Minimum height constraint.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub min_height: Option<Number>,
    /// Maximum height constraint.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub max_height: Option<Number>,
    /// Flex sizing (grow, shrink, basis).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub flex: Option<Flex>,
    /// Gap between columns in flex/grid layouts.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub column_gap: Option<Number>,
    /// Gap between rows in flex/grid layouts.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub row_gap: Option<Number>,
    /// Opacity (0.0 to 1.0).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub opacity: Option<Number>,
    /// Left position for positioned elements.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub left: Option<Number>,
    /// Right position for positioned elements.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub right: Option<Number>,
    /// Top position for positioned elements.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub top: Option<Number>,
    /// Bottom position for positioned elements.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub bottom: Option<Number>,
    /// Horizontal translation transform.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub translate_x: Option<Number>,
    /// Vertical translation transform.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub translate_y: Option<Number>,
    /// Cursor style.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub cursor: Option<Cursor>,
    /// User selection behavior.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub user_select: Option<UserSelect>,
    /// Text wrapping behavior.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub overflow_wrap: Option<OverflowWrap>,
    /// Text overflow handling.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub text_overflow: Option<TextOverflow>,
    /// Position type (static, relative, absolute, fixed).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub position: Option<Position>,
    /// Background color.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub background: Option<Color>,
    /// Top border (color and width).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub border_top: Option<(Color, Number)>,
    /// Right border (color and width).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub border_right: Option<(Color, Number)>,
    /// Bottom border (color and width).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub border_bottom: Option<(Color, Number)>,
    /// Left border (color and width).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub border_left: Option<(Color, Number)>,
    /// Top-left border radius.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub border_top_left_radius: Option<Number>,
    /// Top-right border radius.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub border_top_right_radius: Option<Number>,
    /// Bottom-left border radius.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub border_bottom_left_radius: Option<Number>,
    /// Bottom-right border radius.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub border_bottom_right_radius: Option<Number>,
    /// Left margin.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub margin_left: Option<Number>,
    /// Right margin.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub margin_right: Option<Number>,
    /// Top margin.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub margin_top: Option<Number>,
    /// Bottom margin.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub margin_bottom: Option<Number>,
    /// Left padding.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub padding_left: Option<Number>,
    /// Right padding.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub padding_right: Option<Number>,
    /// Top padding.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub padding_top: Option<Number>,
    /// Bottom padding.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub padding_bottom: Option<Number>,
    /// Font size.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub font_size: Option<Number>,
    /// Text color.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub color: Option<Color>,
    /// Custom state data for dynamic behavior.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub state: Option<Value>,
    /// Whether the container is hidden.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub hidden: Option<bool>,
    /// Whether to render debug information.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub debug: Option<bool>,
    /// CSS visibility property.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub visibility: Option<Visibility>,
    /// Associated route for navigation.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub route: Option<Route>,
    /// Interactive actions bound to this container.
    pub actions: Vec<Action>,
    /// Conditional style overrides.
    pub overrides: Vec<ConfigOverride>,
    /// Calculated left margin in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_margin_left: Option<f32>,
    /// Calculated right margin in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_margin_right: Option<f32>,
    /// Calculated top margin in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_margin_top: Option<f32>,
    /// Calculated bottom margin in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_margin_bottom: Option<f32>,
    /// Calculated left padding in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_padding_left: Option<f32>,
    /// Calculated right padding in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_padding_right: Option<f32>,
    /// Calculated top padding in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_padding_top: Option<f32>,
    /// Calculated bottom padding in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_padding_bottom: Option<f32>,
    /// Calculated minimum width in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_min_width: Option<f32>,
    /// Calculated minimum width based on children (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_child_min_width: Option<f32>,
    /// Calculated maximum width in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_max_width: Option<f32>,
    /// Calculated preferred width in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_preferred_width: Option<f32>,
    /// Calculated final width in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_width: Option<f32>,
    /// Calculated minimum height in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_min_height: Option<f32>,
    /// Calculated minimum height based on children (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_child_min_height: Option<f32>,
    /// Calculated maximum height in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_max_height: Option<f32>,
    /// Calculated preferred height in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_preferred_height: Option<f32>,
    /// Calculated final height in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_height: Option<f32>,
    /// Calculated x-coordinate position in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_x: Option<f32>,
    /// Calculated y-coordinate position in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_y: Option<f32>,
    /// Calculated layout position (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_position: Option<hyperchad_transformer_models::LayoutPosition>,
    /// Calculated top border with resolved color and pixel width (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_border_top: Option<(Color, f32)>,
    /// Calculated right border with resolved color and pixel width (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_border_right: Option<(Color, f32)>,
    /// Calculated bottom border with resolved color and pixel width (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_border_bottom: Option<(Color, f32)>,
    /// Calculated left border with resolved color and pixel width (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_border_left: Option<(Color, f32)>,
    /// Calculated top-left border radius in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_border_top_left_radius: Option<f32>,
    /// Calculated top-right border radius in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_border_top_right_radius: Option<f32>,
    /// Calculated bottom-left border radius in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_border_bottom_left_radius: Option<f32>,
    /// Calculated bottom-right border radius in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_border_bottom_right_radius: Option<f32>,
    /// Calculated column gap in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_column_gap: Option<f32>,
    /// Calculated row gap in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_row_gap: Option<f32>,
    /// Calculated opacity value (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_opacity: Option<f32>,
    /// Resolved `translate_x` in pixels (requires `layout` feature).
    ///
    /// Like a CSS `translateX()` transform this is paint-only: layout,
    /// `calculated_x` and sibling positions ignore it. Renderers offset the
    /// painted border box, its descendants and hit testing by it.
    /// Percentages resolve against the element's own border-box width.
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_translate_x: Option<f32>,
    /// Resolved `translate_y` in pixels (requires `layout` feature).
    ///
    /// Paint-only, like `calculated_translate_x`; percentages resolve against
    /// the element's own border-box height.
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_translate_y: Option<f32>,
    /// Calculated font size in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_font_size: Option<f32>,
    /// Logical wrap width used for the text node's committed measured geometry.
    ///
    /// Positive infinity represents intrinsic, unbounded measurement. `None`
    /// means no authoritative text measurement is available. This is transient
    /// layout metadata, not an authored attribute.
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_text_wrap_width: Option<f32>,
    /// Natural size (width, height) of replaced content, such as a decoded
    /// image, in logical pixels.
    ///
    /// Supplied by a renderer before layout once it knows it; an image with
    /// one or no authored dimension takes the other from it, keeping the
    /// intrinsic aspect ratio, like an HTML `<img>`. This is transient layout
    /// input, not an authored attribute.
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub intrinsic_size: Option<(f32, f32)>,
    /// Whether the calculator lays out this block container's inline content
    /// in line boxes, as a wrapping row (see the calculator's inline
    /// formatting). The authored element is still a block container. This
    /// is transient layout metadata, not an authored attribute.
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_line_boxes: bool,
    /// Right scrollbar offset in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub scrollbar_right: Option<f32>,
    /// Bottom scrollbar offset in pixels (requires `layout` feature).
    #[cfg(feature = "layout")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub scrollbar_bottom: Option<f32>,
    /// Calculated x-axis offset for scrolling (requires `layout-offset` feature).
    #[cfg(feature = "layout-offset")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_offset_x: Option<f32>,
    /// Calculated y-axis offset for scrolling (requires `layout-offset` feature).
    #[cfg(feature = "layout-offset")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub calculated_offset_y: Option<f32>,
}

impl AsRef<Self> for Container {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl Container {
    /// Clones this container's own properties without its children, which
    /// are left empty: a constant-size copy instead of a subtree copy.
    #[must_use]
    #[allow(
        clippy::clone_on_copy,
        clippy::too_many_lines,
        reason = "one uniform line per field"
    )]
    pub fn clone_without_children(&self) -> Self {
        Self {
            id: self.id.clone(),
            str_id: self.str_id.clone(),
            classes: self.classes.clone(),
            data: self.data.clone(),
            element: self.element.clone(),
            children: Vec::new(),
            direction: self.direction.clone(),
            overflow_x: self.overflow_x.clone(),
            overflow_y: self.overflow_y.clone(),
            grid_cell_size: self.grid_cell_size.clone(),
            justify_content: self.justify_content.clone(),
            align_items: self.align_items.clone(),
            text_align: self.text_align.clone(),
            white_space: self.white_space.clone(),
            text_decoration: self.text_decoration.clone(),
            font_family: self.font_family.clone(),
            font_weight: self.font_weight.clone(),
            width: self.width.clone(),
            min_width: self.min_width.clone(),
            max_width: self.max_width.clone(),
            height: self.height.clone(),
            min_height: self.min_height.clone(),
            max_height: self.max_height.clone(),
            flex: self.flex.clone(),
            column_gap: self.column_gap.clone(),
            row_gap: self.row_gap.clone(),
            opacity: self.opacity.clone(),
            left: self.left.clone(),
            right: self.right.clone(),
            top: self.top.clone(),
            bottom: self.bottom.clone(),
            translate_x: self.translate_x.clone(),
            translate_y: self.translate_y.clone(),
            cursor: self.cursor.clone(),
            user_select: self.user_select.clone(),
            overflow_wrap: self.overflow_wrap.clone(),
            text_overflow: self.text_overflow.clone(),
            position: self.position.clone(),
            background: self.background.clone(),
            border_top: self.border_top.clone(),
            border_right: self.border_right.clone(),
            border_bottom: self.border_bottom.clone(),
            border_left: self.border_left.clone(),
            border_top_left_radius: self.border_top_left_radius.clone(),
            border_top_right_radius: self.border_top_right_radius.clone(),
            border_bottom_left_radius: self.border_bottom_left_radius.clone(),
            border_bottom_right_radius: self.border_bottom_right_radius.clone(),
            margin_left: self.margin_left.clone(),
            margin_right: self.margin_right.clone(),
            margin_top: self.margin_top.clone(),
            margin_bottom: self.margin_bottom.clone(),
            padding_left: self.padding_left.clone(),
            padding_right: self.padding_right.clone(),
            padding_top: self.padding_top.clone(),
            padding_bottom: self.padding_bottom.clone(),
            font_size: self.font_size.clone(),
            color: self.color.clone(),
            state: self.state.clone(),
            hidden: self.hidden.clone(),
            debug: self.debug.clone(),
            visibility: self.visibility.clone(),
            route: self.route.clone(),
            actions: self.actions.clone(),
            overrides: self.overrides.clone(),
            #[cfg(feature = "layout")]
            calculated_margin_left: self.calculated_margin_left.clone(),
            #[cfg(feature = "layout")]
            calculated_margin_right: self.calculated_margin_right.clone(),
            #[cfg(feature = "layout")]
            calculated_margin_top: self.calculated_margin_top.clone(),
            #[cfg(feature = "layout")]
            calculated_margin_bottom: self.calculated_margin_bottom.clone(),
            #[cfg(feature = "layout")]
            calculated_padding_left: self.calculated_padding_left.clone(),
            #[cfg(feature = "layout")]
            calculated_padding_right: self.calculated_padding_right.clone(),
            #[cfg(feature = "layout")]
            calculated_padding_top: self.calculated_padding_top.clone(),
            #[cfg(feature = "layout")]
            calculated_padding_bottom: self.calculated_padding_bottom.clone(),
            #[cfg(feature = "layout")]
            calculated_min_width: self.calculated_min_width.clone(),
            #[cfg(feature = "layout")]
            calculated_child_min_width: self.calculated_child_min_width.clone(),
            #[cfg(feature = "layout")]
            calculated_max_width: self.calculated_max_width.clone(),
            #[cfg(feature = "layout")]
            calculated_preferred_width: self.calculated_preferred_width.clone(),
            #[cfg(feature = "layout")]
            calculated_width: self.calculated_width.clone(),
            #[cfg(feature = "layout")]
            calculated_min_height: self.calculated_min_height.clone(),
            #[cfg(feature = "layout")]
            calculated_child_min_height: self.calculated_child_min_height.clone(),
            #[cfg(feature = "layout")]
            calculated_max_height: self.calculated_max_height.clone(),
            #[cfg(feature = "layout")]
            calculated_preferred_height: self.calculated_preferred_height.clone(),
            #[cfg(feature = "layout")]
            calculated_height: self.calculated_height.clone(),
            #[cfg(feature = "layout")]
            calculated_x: self.calculated_x.clone(),
            #[cfg(feature = "layout")]
            calculated_y: self.calculated_y.clone(),
            #[cfg(feature = "layout")]
            calculated_position: self.calculated_position.clone(),
            #[cfg(feature = "layout")]
            calculated_border_top: self.calculated_border_top.clone(),
            #[cfg(feature = "layout")]
            calculated_border_right: self.calculated_border_right.clone(),
            #[cfg(feature = "layout")]
            calculated_border_bottom: self.calculated_border_bottom.clone(),
            #[cfg(feature = "layout")]
            calculated_border_left: self.calculated_border_left.clone(),
            #[cfg(feature = "layout")]
            calculated_border_top_left_radius: self.calculated_border_top_left_radius.clone(),
            #[cfg(feature = "layout")]
            calculated_border_top_right_radius: self.calculated_border_top_right_radius.clone(),
            #[cfg(feature = "layout")]
            calculated_border_bottom_left_radius: self.calculated_border_bottom_left_radius.clone(),
            #[cfg(feature = "layout")]
            calculated_border_bottom_right_radius: self
                .calculated_border_bottom_right_radius
                .clone(),
            #[cfg(feature = "layout")]
            calculated_column_gap: self.calculated_column_gap.clone(),
            #[cfg(feature = "layout")]
            calculated_row_gap: self.calculated_row_gap.clone(),
            #[cfg(feature = "layout")]
            calculated_opacity: self.calculated_opacity.clone(),
            #[cfg(feature = "layout")]
            calculated_font_size: self.calculated_font_size.clone(),
            #[cfg(feature = "layout")]
            calculated_text_wrap_width: self.calculated_text_wrap_width.clone(),
            #[cfg(feature = "layout")]
            scrollbar_right: self.scrollbar_right.clone(),
            #[cfg(feature = "layout")]
            scrollbar_bottom: self.scrollbar_bottom.clone(),
            #[cfg(feature = "layout-offset")]
            calculated_offset_x: self.calculated_offset_x.clone(),
            #[cfg(feature = "layout-offset")]
            calculated_offset_y: self.calculated_offset_y.clone(),
            #[cfg(feature = "layout")]
            calculated_translate_x: self.calculated_translate_x.clone(),
            #[cfg(feature = "layout")]
            calculated_translate_y: self.calculated_translate_y.clone(),
            #[cfg(feature = "layout")]
            intrinsic_size: self.intrinsic_size.clone(),
            #[cfg(feature = "layout")]
            calculated_line_boxes: self.calculated_line_boxes,
        }
    }

    /// Sets the style property one override item carries.
    ///
    /// Identity items (`StrId`, `Classes`) are ignored: presentation may not
    /// rewrite the identities that documents and selectors key on.
    pub fn apply_override(&mut self, item: OverrideItem) {
        macro_rules! set {
            ($($variant:ident => $field:ident),* $(,)?) => {
                match item {
                    OverrideItem::StrId(_) | OverrideItem::Classes(_) => {}
                    OverrideItem::Direction(value) => self.direction = value,
                    OverrideItem::OverflowX(value) => self.overflow_x = value,
                    OverrideItem::OverflowY(value) => self.overflow_y = value,
                    $(OverrideItem::$variant(value) => self.$field = Some(value),)*
                }
            };
        }
        set! {
            GridCellSize => grid_cell_size, JustifyContent => justify_content,
            AlignItems => align_items, TextAlign => text_align, WhiteSpace => white_space,
            TextDecoration => text_decoration, FontFamily => font_family,
            FontWeight => font_weight, Width => width, MinWidth => min_width,
            MaxWidth => max_width, Height => height, MinHeight => min_height,
            MaxHeight => max_height, Flex => flex, ColumnGap => column_gap, RowGap => row_gap,
            Opacity => opacity, Left => left, Right => right, Top => top, Bottom => bottom,
            TranslateX => translate_x, TranslateY => translate_y, Cursor => cursor,
            UserSelect => user_select, OverflowWrap => overflow_wrap,
            TextOverflow => text_overflow, Position => position, Background => background,
            BorderTop => border_top, BorderRight => border_right,
            BorderBottom => border_bottom, BorderLeft => border_left,
            BorderTopLeftRadius => border_top_left_radius,
            BorderTopRightRadius => border_top_right_radius,
            BorderBottomLeftRadius => border_bottom_left_radius,
            BorderBottomRightRadius => border_bottom_right_radius,
            MarginLeft => margin_left, MarginRight => margin_right, MarginTop => margin_top,
            MarginBottom => margin_bottom, PaddingLeft => padding_left,
            PaddingRight => padding_right, PaddingTop => padding_top,
            PaddingBottom => padding_bottom, FontSize => font_size, Color => color,
            Hidden => hidden, Visibility => visibility,
        }
    }

    /// Copies each style `style` authors that this container leaves unset,
    /// as an app's element defaults do (see [`element_defaults`]).
    pub fn fill_unset_style(&mut self, style: &Self) {
        macro_rules! fill {
            ($($field:ident),* $(,)?) => {
                $(if self.$field.is_none() {
                    self.$field.clone_from(&style.$field);
                })*
            };
        }
        fill! {
            grid_cell_size, justify_content, align_items, text_align, white_space,
            text_decoration, font_family, font_weight, width, min_width, max_width, height,
            min_height, max_height, flex, column_gap, row_gap, opacity, left, right, top,
            bottom, translate_x, translate_y, cursor, user_select, overflow_wrap,
            text_overflow, position, background, border_top, border_right, border_bottom,
            border_left, border_top_left_radius, border_top_right_radius,
            border_bottom_left_radius, border_bottom_right_radius, margin_left, margin_right,
            margin_top, margin_bottom, padding_left, padding_right, padding_top,
            padding_bottom, font_size, color, hidden, visibility,
        }
    }

    /// Applies this container's responsive overrides (not its children's) for a
    /// viewport of `width`×`height` CSS pixels: a matching trigger applies its
    /// overrides, otherwise its default, like the HTML renderer's media queries.
    /// A trigger name that is not registered never matches.
    pub fn apply_responsive(
        &mut self,
        triggers: &BTreeMap<String, ResponsiveTrigger>,
        width: f32,
        height: f32,
    ) {
        self.apply_overrides(&OverrideEnv {
            triggers,
            width,
            height,
            ui_state: &BTreeMap::new(),
        });
    }

    /// [`Self::apply_responsive`] for this container and all its descendants.
    pub fn resolve_responsive(
        &mut self,
        triggers: &BTreeMap<String, ResponsiveTrigger>,
        width: f32,
        height: f32,
    ) {
        self.resolve_overrides(&OverrideEnv {
            triggers,
            width,
            height,
            ui_state: &BTreeMap::new(),
        });
    }

    /// Applies this container's overrides (not its children's) in `env`: a
    /// matching condition applies its overrides, otherwise its default. Those
    /// that depend on a UI state apply after the breakpoints' ones, so a UI
    /// state outranks a breakpoint.
    pub fn apply_overrides(&mut self, env: &OverrideEnv<'_>) {
        if self.overrides.is_empty() {
            return;
        }
        let items = [false, true]
            .into_iter()
            .flat_map(|ui_state| {
                self.overrides
                    .iter()
                    .filter(move |config| config.condition.uses_ui_state() == ui_state)
            })
            .flat_map(|config| {
                if config.condition.matches(env) {
                    config.overrides.clone()
                } else {
                    config.default.iter().cloned().collect()
                }
            })
            .collect::<Vec<_>>();
        for item in items {
            self.apply_override(item);
        }
    }

    /// [`Self::apply_overrides`] for this container and all its descendants.
    pub fn resolve_overrides(&mut self, env: &OverrideEnv<'_>) {
        self.apply_overrides(env);
        for child in &mut self.children {
            child.resolve_overrides(env);
        }
    }

    /// Returns an iterator over config overrides for this container and optionally its children.
    ///
    /// # Parameters
    ///
    /// * `recurse` - If true, includes overrides from all descendant containers
    pub fn iter_overrides(&self, recurse: bool) -> impl Iterator<Item = (&Self, &ConfigOverride)> {
        let mut iter: Box<dyn Iterator<Item = (&Self, &ConfigOverride)>> =
            if self.overrides.is_empty() {
                Box::new(core::iter::empty())
            } else {
                Box::new(self.overrides.iter().map(move |x| (self, x)))
            };

        if recurse {
            for child in &self.children {
                iter = Box::new(iter.chain(child.iter_overrides(true)));
            }
        }

        iter
    }

    /// Creates a breadth-first search iterator for traversing the container tree.
    ///
    /// Returns a `BfsPaths` structure that can be used to traverse containers level by level.
    #[must_use]
    pub fn bfs(&self) -> BfsPaths {
        // Collect nodes in pre-order, recording their path
        fn collect_paths(
            node: &Container,
            path: &[usize],
            paths: &mut Vec<Vec<usize>>,
            levels: &mut Vec<Vec<usize>>,
        ) {
            if !node.children.is_empty() {
                // Store the path to this node
                paths.push(path.to_owned());

                // Add this node's index to the appropriate level
                let level = path.len(); // Path length = level + 1 (root is at index 0)
                if levels.len() <= level {
                    levels.resize(level + 1, Vec::new());
                }
                levels[level].push(paths.len() - 1);
                // Process children
                for (i, child) in node.children.iter().enumerate() {
                    let mut child_path = path.to_owned();
                    child_path.push(i);
                    collect_paths(child, &child_path, paths, levels);
                }
            }
        }

        // Collect nodes by level
        let mut levels: Vec<Vec<usize>> = Vec::new();

        // Start by collecting all paths to nodes
        let mut paths: Vec<Vec<usize>> = Vec::new();
        collect_paths(self, &[], &mut paths, &mut levels);

        BfsPaths { levels, paths }
    }

    /// Performs a breadth-first search traversal with a visitor function.
    ///
    /// Calls the visitor function for each container in breadth-first order.
    #[must_use]
    pub fn bfs_visit(&self, mut visitor: impl FnMut(&Self)) -> BfsPaths {
        // Collect nodes in pre-order, recording their path
        fn collect_paths(
            node: &Container,
            path: &[usize],
            paths: &mut Vec<Vec<usize>>,
            levels: &mut Vec<Vec<usize>>,
            visitor: &mut impl FnMut(&Container),
        ) {
            if !node.children.is_empty() {
                // Store the path to this node
                paths.push(path.to_owned());

                // Add this node's index to the appropriate level
                let level = path.len(); // Path length = level + 1 (root is at index 0)
                if levels.len() <= level {
                    levels.resize(level + 1, Vec::new());
                }
                levels[level].push(paths.len() - 1);
                // Process children
                for (i, child) in node.children.iter().enumerate() {
                    visitor(child);
                    let mut child_path = path.to_owned();
                    child_path.push(i);
                    collect_paths(child, &child_path, paths, levels, visitor);
                }
            }
        }

        // Collect nodes by level
        let mut levels: Vec<Vec<usize>> = Vec::new();

        // Start by collecting all paths to nodes
        let mut paths: Vec<Vec<usize>> = Vec::new();

        visitor(self);
        collect_paths(self, &[], &mut paths, &mut levels, &mut visitor);

        BfsPaths { levels, paths }
    }

    /// Performs a breadth-first search traversal with a mutable visitor function.
    ///
    /// Calls the visitor function for each container in breadth-first order, allowing mutation.
    #[must_use]
    pub fn bfs_visit_mut(&mut self, mut visitor: impl FnMut(&mut Self)) -> BfsPaths {
        // Collect nodes in pre-order, recording their path
        fn collect_paths(
            node: &mut Container,
            path: &[usize],
            paths: &mut Vec<Vec<usize>>,
            levels: &mut Vec<Vec<usize>>,
            visitor: &mut impl FnMut(&mut Container),
        ) {
            if !node.children.is_empty() {
                // Store the path to this node
                paths.push(path.to_owned());

                // Add this node's index to the appropriate level
                let level = path.len(); // Path length = level + 1 (root is at index 0)
                if levels.len() <= level {
                    levels.resize(level + 1, Vec::new());
                }
                levels[level].push(paths.len() - 1);
                // Process children
                for (i, child) in node.children.iter_mut().enumerate() {
                    visitor(child);
                    let mut child_path = path.to_owned();
                    child_path.push(i);
                    collect_paths(child, &child_path, paths, levels, visitor);
                }
            }
        }

        // Collect nodes by level
        let mut levels: Vec<Vec<usize>> = Vec::new();

        // Start by collecting all paths to nodes
        let mut paths: Vec<Vec<usize>> = Vec::new();

        visitor(self);
        collect_paths(self, &[], &mut paths, &mut levels, &mut visitor);

        BfsPaths { levels, paths }
    }
}

impl From<&Container> for BfsPaths {
    fn from(root: &Container) -> Self {
        root.bfs()
    }
}

/// Breadth-first search traversal paths for container trees.
///
/// Stores level-ordered paths for efficient tree traversal.
pub struct BfsPaths {
    levels: Vec<Vec<usize>>,
    paths: Vec<Vec<usize>>,
}

impl BfsPaths {
    /// Traverses containers in breadth-first order using the visitor function.
    pub fn traverse(&self, root: &Container, mut visitor: impl FnMut(&Container)) {
        // Follow paths to apply visitor to each node
        for level_nodes in &self.levels {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = root;

                for &child_idx in path {
                    current = &current.children[child_idx];
                }

                visitor(current);
            }
        }
    }

    /// Traverses containers in breadth-first order using the mutable visitor function.
    pub fn traverse_mut(&self, root: &mut Container, mut visitor: impl FnMut(&mut Container)) {
        // Follow paths to apply visitor to each node
        for level_nodes in &self.levels {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = &mut *root;

                for &child_idx in path {
                    current = &mut current.children[child_idx];
                }

                visitor(current);
            }
        }
    }

    /// Traverses containers in breadth-first order, propagating parent data.
    ///
    /// The visitor function receives references to both the current container and accumulated parent data.
    pub fn traverse_with_parents<R: Clone>(
        &self,
        inclusive: bool,
        initial: R,
        root: &Container,
        mut parent: impl FnMut(&Container, R) -> R,
        mut visitor: impl FnMut(&Container, R),
    ) {
        // Follow paths to apply visitor to each node
        for level_nodes in &self.levels {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = root;
                let mut data = initial.clone();

                for &child_idx in path {
                    data = parent(current, data);
                    current = &current.children[child_idx];
                }

                if inclusive {
                    data = parent(current, data);
                }

                visitor(current, data);
            }
        }
    }

    /// Traverses containers in breadth-first order, propagating parent data with mutable access.
    ///
    /// The visitor function receives mutable references to both the current container and accumulated parent data.
    pub fn traverse_with_parents_mut<R: Clone>(
        &self,
        inclusive: bool,
        initial: R,
        root: &mut Container,
        mut parent: impl FnMut(&mut Container, R) -> R,
        mut visitor: impl FnMut(&mut Container, R),
    ) {
        // Follow paths to apply visitor to each node
        for level_nodes in &self.levels {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = &mut *root;
                let mut data = initial.clone();

                for &child_idx in path {
                    data = parent(current, data);
                    current = &mut current.children[child_idx];
                }

                if inclusive {
                    data = parent(current, data);
                }

                visitor(current, data);
            }
        }
    }

    /// Traverses containers in breadth-first order, propagating parent data by reference.
    ///
    /// Similar to `traverse_with_parents` but doesn't require `Clone`.
    pub fn traverse_with_parents_ref<R>(
        &self,
        inclusive: bool,
        data: &mut R,
        root: &Container,
        mut parent: impl FnMut(&Container, &mut R),
        mut visitor: impl FnMut(&Container, &mut R),
    ) {
        // Follow paths to apply visitor to each node
        for level_nodes in &self.levels {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = root;

                for &child_idx in path {
                    parent(current, data);
                    current = &current.children[child_idx];
                }

                if inclusive {
                    parent(current, data);
                }

                visitor(current, data);
            }
        }
    }

    /// Traverses containers in breadth-first order, propagating parent data by reference with mutable container access.
    pub fn traverse_with_parents_ref_mut<R>(
        &self,
        inclusive: bool,
        data: &mut R,
        root: &mut Container,
        mut parent: impl FnMut(&mut Container, &mut R),
        mut visitor: impl FnMut(&mut Container, &mut R),
    ) {
        // Follow paths to apply visitor to each node
        for level_nodes in &self.levels {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = &mut *root;

                for &child_idx in path {
                    parent(current, data);
                    current = &mut current.children[child_idx];
                }

                if inclusive {
                    parent(current, data);
                }

                visitor(current, data);
            }
        }
    }

    /// Traverses containers in reverse breadth-first order (bottom-up).
    pub fn traverse_rev(&self, root: &Container, mut visitor: impl FnMut(&Container)) {
        // Follow paths to apply visitor to each node
        for level_nodes in self.levels.iter().rev() {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = root;

                for &child_idx in path {
                    current = &current.children[child_idx];
                }

                visitor(current);
            }
        }
    }

    /// Traverses containers in reverse breadth-first order with mutable access.
    pub fn traverse_rev_mut(&self, root: &mut Container, mut visitor: impl FnMut(&mut Container)) {
        // Follow paths to apply visitor to each node
        for level_nodes in self.levels.iter().rev() {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = &mut *root;

                for &child_idx in path {
                    current = &mut current.children[child_idx];
                }

                visitor(current);
            }
        }
    }

    /// Traverses containers in reverse breadth-first order, propagating parent data.
    pub fn traverse_rev_with_parents<R: Clone>(
        &self,
        inclusive: bool,
        initial: R,
        root: &Container,
        mut parent: impl FnMut(&Container, R) -> R,
        mut visitor: impl FnMut(&Container, R),
    ) {
        // Follow paths to apply visitor to each node
        for level_nodes in self.levels.iter().rev() {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = root;
                let mut data = initial.clone();

                for &child_idx in path {
                    data = parent(current, data);
                    current = &current.children[child_idx];
                }

                if inclusive {
                    data = parent(current, data);
                }

                visitor(current, data);
            }
        }
    }

    /// Traverses containers in reverse breadth-first order, propagating parent data with mutable access.
    pub fn traverse_rev_with_parents_mut<R: Clone>(
        &self,
        inclusive: bool,
        initial: R,
        root: &mut Container,
        mut parent: impl FnMut(&mut Container, R) -> R,
        mut visitor: impl FnMut(&mut Container, R),
    ) {
        // Follow paths to apply visitor to each node
        for level_nodes in self.levels.iter().rev() {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = &mut *root;
                let mut data = initial.clone();

                for &child_idx in path {
                    data = parent(current, data);
                    current = &mut current.children[child_idx];
                }

                if inclusive {
                    data = parent(current, data);
                }

                visitor(current, data);
            }
        }
    }

    /// Traverses containers in reverse breadth-first order, propagating parent data by reference.
    pub fn traverse_rev_with_parents_ref<R>(
        &self,
        inclusive: bool,
        initial: R,
        root: &Container,
        mut parent: impl FnMut(&Container, R) -> R,
        mut visitor: impl FnMut(&Container, &R),
    ) {
        let mut data = initial;

        // Follow paths to apply visitor to each node
        for level_nodes in self.levels.iter().rev() {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = root;

                for &child_idx in path {
                    data = parent(current, data);
                    current = &current.children[child_idx];
                }

                if inclusive {
                    data = parent(current, data);
                }

                visitor(current, &data);
            }
        }
    }

    /// Traverses containers in reverse breadth-first order, propagating parent data by reference with mutable container access.
    pub fn traverse_rev_with_parents_ref_mut<R>(
        &self,
        inclusive: bool,
        initial: R,
        root: &mut Container,
        mut parent: impl FnMut(&mut Container, R) -> R,
        mut visitor: impl FnMut(&mut Container, &R),
    ) {
        let mut data = initial;

        // Follow paths to apply visitor to each node
        for level_nodes in self.levels.iter().rev() {
            for &node_idx in level_nodes {
                let path = &self.paths[node_idx];

                // Follow the path to find the node
                let mut current = &mut *root;

                for &child_idx in path {
                    data = parent(current, data);
                    current = &mut current.children[child_idx];
                }

                if inclusive {
                    data = parent(current, data);
                }

                visitor(current, &data);
            }
        }
    }
}

impl From<Vec<Self>> for Container {
    fn from(value: Vec<Self>) -> Self {
        Self {
            element: Element::Div,
            children: value,
            ..Default::default()
        }
    }
}

fn visible_elements(elements: &[Container]) -> impl Iterator<Item = &Container> {
    elements.iter().filter(|x| x.hidden != Some(true))
}

fn visible_elements_mut(elements: &mut [Container]) -> impl Iterator<Item = &mut Container> {
    elements.iter_mut().filter(|x| x.hidden != Some(true))
}

fn relative_positioned_elements(elements: &[Container]) -> impl Iterator<Item = &Container> {
    visible_elements(elements).filter(|x| x.position.is_none_or(Position::is_relative))
}

fn relative_positioned_elements_mut(
    elements: &mut [Container],
) -> impl Iterator<Item = &mut Container> {
    visible_elements_mut(elements).filter(|x| x.position.is_none_or(Position::is_relative))
}

fn absolute_positioned_elements(elements: &[Container]) -> impl Iterator<Item = &Container> {
    visible_elements(elements).filter(|x| x.position == Some(Position::Absolute))
}

fn absolute_positioned_elements_mut(
    elements: &mut [Container],
) -> impl Iterator<Item = &mut Container> {
    visible_elements_mut(elements).filter(|x| x.position == Some(Position::Absolute))
}

fn fixed_positioned_elements(elements: &[Container]) -> impl Iterator<Item = &Container> {
    visible_elements(elements).filter(|x| x.position == Some(Position::Fixed))
}

fn fixed_positioned_elements_mut(
    elements: &mut [Container],
) -> impl Iterator<Item = &mut Container> {
    visible_elements_mut(elements).filter(|x| x.position == Some(Position::Fixed))
}

impl Container {
    /// Checks if this container has fixed or sticky positioning.
    ///
    /// Returns `true` if the container's position is set to [`Position::Fixed`] or [`Position::Sticky`],
    /// which removes it from the normal document flow and positions it relative to the viewport or
    /// scroll container.
    #[must_use]
    pub const fn is_fixed(&self) -> bool {
        matches!(self.position, Some(Position::Fixed | Position::Sticky))
    }

    /// Checks if this container contains raw HTML content.
    ///
    /// Returns `true` if the element is [`Element::Raw`], which means it contains unescaped HTML
    /// that will be rendered directly without further processing.
    ///
    /// For escaped text content, see [`Self::is_text`].
    #[must_use]
    pub const fn is_raw(&self) -> bool {
        matches!(self.element, Element::Raw { .. })
    }

    /// Checks if this container contains escaped text content.
    ///
    /// Returns `true` if the element is [`Element::Text`], which means it contains text
    /// that will be HTML-escaped when rendered to prevent XSS attacks.
    ///
    /// For raw unescaped HTML content, see [`Self::is_raw`].
    #[must_use]
    pub const fn is_text(&self) -> bool {
        matches!(self.element, Element::Text { .. })
    }
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl Container {
    /// Checks if this container is visible (not hidden).
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.hidden != Some(true)
    }

    /// Checks if this container is hidden.
    #[must_use]
    pub fn is_hidden(&self) -> bool {
        self.hidden == Some(true)
    }

    /// Checks if this container is a span element.
    #[must_use]
    pub fn is_span(&self) -> bool {
        matches!(
            self.element,
            Element::Raw { .. }
                | Element::Text { .. }
                | Element::Span
                | Element::Anchor { .. }
                | Element::Input { .. }
                | Element::Button { .. }
                | Element::Image { .. }
        ) && self.children.iter().all(Self::is_span)
    }

    /// Checks if this container uses flexbox layout.
    #[must_use]
    pub fn is_flex_container(&self) -> bool {
        self.direction == LayoutDirection::Row
            || self.justify_content.is_some()
            || self.align_items.is_some()
            || self.children.iter().any(|x| x.flex.is_some())
            || self.column_gap.is_some()
    }

    /// Returns an iterator over visible child elements.
    pub fn visible_elements(&self) -> impl Iterator<Item = &Self> {
        visible_elements(&self.children)
    }

    /// Returns a mutable iterator over visible child elements.
    pub fn visible_elements_mut(&mut self) -> impl Iterator<Item = &mut Self> {
        visible_elements_mut(&mut self.children)
    }

    /// Returns an iterator over relatively positioned child elements.
    pub fn relative_positioned_elements(&self) -> impl Iterator<Item = &Self> {
        relative_positioned_elements(&self.children)
    }

    /// Returns a mutable iterator over relatively positioned child elements.
    pub fn relative_positioned_elements_mut(&mut self) -> impl Iterator<Item = &mut Self> {
        relative_positioned_elements_mut(&mut self.children)
    }

    /// Returns an iterator over absolutely positioned child elements.
    pub fn absolute_positioned_elements(&self) -> impl Iterator<Item = &Self> {
        absolute_positioned_elements(&self.children)
    }

    /// Returns a mutable iterator over absolutely positioned child elements.
    pub fn absolute_positioned_elements_mut(&mut self) -> impl Iterator<Item = &mut Self> {
        absolute_positioned_elements_mut(&mut self.children)
    }

    /// Returns an iterator over viewport-fixed child elements, excluding sticky children.
    pub fn fixed_positioned_elements(&self) -> impl Iterator<Item = &Self> {
        fixed_positioned_elements(&self.children)
    }

    /// Returns a mutable iterator over viewport-fixed children, excluding sticky children.
    pub fn fixed_positioned_elements_mut(&mut self) -> impl Iterator<Item = &mut Self> {
        fixed_positioned_elements_mut(&mut self.children)
    }

    /// Finds a descendant container by its numeric ID.
    #[must_use]
    pub fn find_element_by_id(&self, id: usize) -> Option<&Self> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().find_map(|x| x.find_element_by_id(id))
    }

    /// Finds a descendant container by its numeric ID (mutable).
    #[must_use]
    pub fn find_element_by_id_mut(&mut self, id: usize) -> Option<&mut Self> {
        if self.id == id {
            return Some(self);
        }
        self.children
            .iter_mut()
            .find_map(|x| x.find_element_by_id_mut(id))
    }

    /// Finds a descendant container by its string ID.
    #[must_use]
    pub fn find_element_by_str_id(&self, str_id: &str) -> Option<&Self> {
        if self.str_id.as_ref().is_some_and(|x| x == str_id) {
            return Some(self);
        }
        self.children
            .iter()
            .find_map(|x| x.find_element_by_str_id(str_id))
    }

    /// Finds a descendant container by CSS class name.
    #[must_use]
    pub fn find_element_by_class(&self, class: &str) -> Option<&Self> {
        if self.classes.iter().any(|x| x == class) {
            return Some(self);
        }
        self.children
            .iter()
            .find_map(|x| x.find_element_by_class(class))
    }

    /// Finds a descendant container by its string ID (mutable).
    #[must_use]
    pub fn find_element_by_str_id_mut(&mut self, str_id: &str) -> Option<&mut Self> {
        if self.str_id.as_ref().is_some_and(|x| x == str_id) {
            return Some(self);
        }
        self.children
            .iter_mut()
            .find_map(|x| x.find_element_by_str_id_mut(str_id))
    }

    /// Finds the parent container of this container within the root tree.
    #[must_use]
    pub fn find_parent<'a>(&self, root: &'a mut Self) -> Option<&'a Self> {
        if root.children.iter().any(|x| x.id == self.id) {
            Some(root)
        } else {
            root.children
                .iter()
                .find(|x| x.children.iter().any(|x| x.id == self.id))
        }
    }

    /// Finds the parent container of a child with the given numeric ID.
    #[must_use]
    pub fn find_parent_by_id(&self, id: usize) -> Option<&Self> {
        if self.children.iter().any(|x| x.id == id) {
            Some(self)
        } else {
            self.children.iter().find_map(|x| x.find_parent_by_id(id))
        }
    }

    /// Finds the parent container of a child with the given numeric ID (mutable).
    #[must_use]
    pub fn find_parent_by_id_mut(&mut self, id: usize) -> Option<&mut Self> {
        if self.children.iter().any(|x| x.id == id) {
            Some(self)
        } else {
            self.children
                .iter_mut()
                .find_map(|x| x.find_parent_by_id_mut(id))
        }
    }

    /// Finds the parent container of a child with the given string ID (mutable).
    #[must_use]
    pub fn find_parent_by_str_id_mut(&mut self, id: &str) -> Option<&mut Self> {
        if self
            .children
            .iter()
            .filter_map(|x| x.str_id.as_ref())
            .map(String::as_str)
            .any(|x| x == id)
        {
            Some(self)
        } else {
            self.children
                .iter_mut()
                .find_map(|x| x.find_parent_by_str_id_mut(id))
        }
    }

    /// Replaces this container with multiple elements in the tree.
    ///
    /// Finds this container's parent in the tree and replaces this container with the provided
    /// replacement elements. Returns the original container that was replaced.
    ///
    /// # Panics
    ///
    /// * If the `Container` is the root node
    /// * If the `Container` is not properly attached to the tree
    #[must_use]
    pub fn replace_with_elements(&mut self, replacement: Vec<Self>, root: &mut Self) -> Self {
        let Some(parent) = root.find_parent_by_id_mut(self.id) else {
            panic!("Cannot replace the root node with multiple elements");
        };

        let index = parent
            .children
            .iter()
            .enumerate()
            .find_map(|(i, x)| if x.id == self.id { Some(i) } else { None })
            .unwrap_or_else(|| panic!("Container is not attached properly to tree"));

        let original = parent.children.remove(index);

        for (i, element) in replacement.into_iter().enumerate() {
            parent.children.insert(index + i, element);
        }

        original
    }

    /// Replaces all children of a container identified by numeric ID.
    ///
    /// Finds the container with the given ID and replaces all of its children with the provided
    /// replacement elements. Returns the original children that were replaced, or `None` if
    /// no container with the given ID exists.
    ///
    /// # Panics
    ///
    /// * If the `Container` is not properly attached to the tree
    pub fn replace_id_children_with_elements(
        &mut self,
        replacement: Vec<Self>,
        id: usize,
    ) -> Option<Vec<Self>> {
        let parent = self.find_element_by_id_mut(id)?;

        let original = core::mem::take(&mut parent.children);

        parent.children = replacement;

        Some(original)
    }

    /// Replaces all children of a container identified by string ID.
    ///
    /// Finds the container with the given string ID and replaces all of its children with the
    /// provided replacement elements. Returns the original children that were replaced, or
    /// `None` if no container with the given string ID exists.
    ///
    /// # Panics
    ///
    /// * If the `Container` is not properly attached to the tree
    pub fn replace_str_id_children_with_elements(
        &mut self,
        replacement: Vec<Self>,
        id: &str,
    ) -> Option<Vec<Self>> {
        let parent = self.find_element_by_str_id_mut(id)?;

        let original = core::mem::take(&mut parent.children);

        parent.children = replacement;

        Some(original)
    }

    /// Replaces all children of a container by numeric ID and recalculates layout (requires `layout` feature).
    ///
    /// Finds the container with the given ID, replaces all of its children with the provided
    /// replacement elements, and then performs a partial layout recalculation. Returns `true`
    /// if the container was found and replaced, `false` otherwise.
    ///
    /// # Panics
    ///
    /// * If the `Container` is not properly attached to the tree
    #[cfg(feature = "layout")]
    pub fn replace_id_children_with_elements_calc(
        &mut self,
        calculator: &impl layout::Calc,
        replacement: Vec<Self>,
        id: usize,
    ) -> bool {
        let Some(parent_id) = self.find_element_by_id(id).map(|x| x.id) else {
            return false;
        };

        self.replace_id_children_with_elements(replacement, id);

        self.partial_calc(calculator, parent_id);

        true
    }

    /// Replaces all children of a container by string ID and recalculates layout (requires `layout` feature).
    ///
    /// Finds the container with the given string ID, replaces all of its children with the
    /// provided replacement elements, and then performs a partial layout recalculation. Returns
    /// `true` if the container was found and replaced, `false` otherwise.
    ///
    /// # Panics
    ///
    /// * If the `Container` is not properly attached to the tree
    #[cfg(feature = "layout")]
    pub fn replace_str_id_children_with_elements_calc(
        &mut self,
        calculator: &impl layout::Calc,
        replacement: Vec<Self>,
        id: &str,
    ) -> bool {
        let Some(parent_id) = self.find_element_by_str_id(id).map(|x| x.id) else {
            return false;
        };

        self.replace_str_id_children_with_elements(replacement, id);

        self.partial_calc(calculator, parent_id);

        true
    }

    /// Replaces a container identified by numeric ID with multiple elements.
    ///
    /// Finds the container with the given ID and replaces it with the provided replacement
    /// elements. Returns the original container that was replaced, or `None` if no container
    /// with the given ID exists.
    ///
    /// # Panics
    ///
    /// * If the `Container` is not properly attached to the tree
    pub fn replace_id_with_elements(&mut self, replacement: Vec<Self>, id: usize) -> Option<Self> {
        let parent = self.find_parent_by_id_mut(id)?;

        let index = parent
            .children
            .iter()
            .enumerate()
            .find_map(|(i, x)| if x.id == id { Some(i) } else { None })?;

        let original = parent.children.remove(index);

        for (i, element) in replacement.into_iter().enumerate() {
            parent.children.insert(index + i, element);
        }

        Some(original)
    }

    /// Replaces a container by numeric ID with multiple elements and recalculates layout (requires `layout` feature).
    ///
    /// Finds the container with the given ID, replaces it with the provided replacement elements,
    /// and then performs a partial layout recalculation. Returns `true` if the container was
    /// found and replaced, `false` otherwise.
    ///
    /// # Panics
    ///
    /// * If the `Container` is not properly attached to the tree
    #[cfg(feature = "layout")]
    pub fn replace_id_with_elements_calc(
        &mut self,
        calculator: &impl layout::Calc,
        replacement: Vec<Self>,
        id: usize,
    ) -> bool {
        let Some(parent_id) = self.find_parent_by_id_mut(id).map(|x| x.id) else {
            return false;
        };

        self.replace_id_with_elements(replacement, id);

        self.partial_calc(calculator, parent_id);

        true
    }

    /// Replaces a container identified by string ID with multiple elements.
    ///
    /// Finds the container with the given string ID and replaces it with the provided replacement
    /// elements. Returns the original container that was replaced, or `None` if no container
    /// with the given string ID exists.
    ///
    /// # Panics
    ///
    /// * If the `Container` is not properly attached to the tree
    pub fn replace_str_id_with_elements(
        &mut self,
        replacement: Vec<Self>,
        id: &str,
    ) -> Option<Self> {
        let parent = self.find_parent_by_str_id_mut(id)?;

        let index = parent
            .children
            .iter()
            .enumerate()
            .find_map(|(i, x)| {
                if x.str_id.as_ref().is_some_and(|x| x.as_str() == id) {
                    Some(i)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| panic!("Container is not attached properly to tree"));

        let original = parent.children.remove(index);

        for (i, element) in replacement.into_iter().enumerate() {
            parent.children.insert(index + i, element);
        }

        Some(original)
    }

    /// Replaces a container by string ID with multiple elements and recalculates layout (requires `layout` feature).
    ///
    /// Finds the container with the given string ID, replaces it with the provided replacement
    /// elements, and then performs a partial layout recalculation. Returns the replaced container
    /// if found, or `None` otherwise.
    ///
    /// # Panics
    ///
    /// * If the `Container` is not properly attached to the tree
    #[cfg(feature = "layout")]
    pub fn replace_str_id_with_elements_calc(
        &mut self,
        calculator: &impl layout::Calc,
        replacement: Vec<Self>,
        id: &str,
    ) -> Option<Self> {
        let parent_id = self.find_parent_by_str_id_mut(id)?.id;

        let element = self.replace_str_id_with_elements(replacement, id);

        self.partial_calc(calculator, parent_id);

        element
    }

    /// Performs a partial layout calculation starting from the specified container (requires `layout` feature).
    #[cfg(feature = "layout")]
    pub fn partial_calc(&mut self, calculator: &impl layout::Calc, id: usize) {
        let Some(parent) = self.find_parent_by_id_mut(id) else {
            return;
        };

        if calculator.calc(parent) {
            calculator.calc(self);
        }
    }
}

#[derive(Default, Clone, Debug, PartialEq)]
/// HTML element type with associated properties.
///
/// Represents different HTML elements that can be used in a container,
/// with element-specific properties like image sources, anchor hrefs, etc.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Element {
    /// Generic div container (default).
    #[default]
    Div,
    /// Raw HTML content (will NOT be escaped when rendered).
    ///
    /// Use this for intentionally injecting HTML markup. For regular text content
    /// that should be safely escaped, use [`Element::Text`] instead.
    Raw {
        /// The raw HTML value (rendered without escaping).
        value: String,
    },
    /// Escaped text content (HTML entities will be escaped when rendered).
    ///
    /// This is the safe default for displaying user-provided or dynamic text content.
    /// Characters like `<`, `>`, and `&` will be escaped to prevent XSS attacks.
    Text {
        /// The text value (will be HTML-escaped in HTML renderer).
        value: String,
    },
    /// Aside element for sidebar content.
    Aside,
    /// Main content element.
    Main,
    /// Header element for page or section headers.
    Header,
    /// Footer element for page or section footers.
    Footer,
    /// Section element for thematic grouping of content.
    Section,
    /// Form element for user input.
    Form {
        /// Form submission URL.
        action: Option<String>,
        /// HTTP method for form submission (GET, POST, etc.).
        method: Option<String>,
        /// Whether the form submits file data using multipart encoding.
        multipart: bool,
    },
    /// Inline span element for text styling.
    Span,
    /// Input element for form fields.
    Input {
        /// The input type and configuration.
        input: Input,
        /// Form field name for submission.
        name: Option<String>,
        /// Whether the input should automatically receive focus.
        autofocus: Option<bool>,
    },
    /// Button element for user interaction.
    Button {
        /// Button type (submit, reset, button).
        r#type: Option<String>,
    },
    /// Image element with responsive loading support.
    Image {
        /// Image source URL.
        source: Option<String>,
        /// Alternative text for accessibility.
        alt: Option<String>,
        /// How the image should fit its container.
        fit: Option<ImageFit>,
        /// Responsive image source set.
        source_set: Option<String>,
        /// Sizes attribute for responsive images.
        sizes: Option<Number>,
        /// Loading strategy (lazy, eager).
        loading: Option<ImageLoading>,
        /// Image shown in the element's box until `source` loads, and in its
        /// place if it fails to load, such as default album artwork.
        ///
        /// Renderers that can't show one keep their usual loading state.
        placeholder: Option<String>,
    },
    /// Anchor element for hyperlinks.
    Anchor {
        /// Link target behavior (_blank, _self, etc.).
        target: Option<LinkTarget>,
        /// Link destination URL.
        href: Option<String>,
    },
    /// Heading element (h1-h6).
    Heading {
        /// Heading level (1-6).
        size: HeaderSize,
    },
    /// Unordered list element (ul).
    UnorderedList,
    /// Ordered list element (ol).
    OrderedList,
    /// List item element (li).
    ListItem,
    /// Table element for tabular data.
    Table,
    /// Table head element (thead).
    THead,
    /// Table header cell element (th).
    TH {
        /// Row span for multi-row headers.
        rows: Option<Number>,
        /// Column span for multi-column headers.
        columns: Option<Number>,
    },
    /// Table body element (tbody).
    TBody,
    /// Table row element (tr).
    TR,
    /// Table data cell element (td).
    TD {
        /// Row span for multi-row cells.
        rows: Option<Number>,
        /// Column span for multi-column cells.
        columns: Option<Number>,
    },
    /// Canvas element for drawing graphics (requires `canvas` feature).
    #[cfg(feature = "canvas")]
    Canvas,
    /// Textarea element for multi-line text input.
    Textarea {
        /// Current text value.
        value: String,
        /// Placeholder text when empty.
        placeholder: Option<String>,
        /// Form field name for submission.
        name: Option<String>,
        /// Visible number of text rows.
        rows: Option<Number>,
        /// Visible number of text columns.
        cols: Option<Number>,
    },
    /// Details disclosure element for expandable content.
    Details {
        /// Whether the details are initially open.
        open: Option<bool>,
    },
    /// Summary element for details disclosure heading.
    Summary,
    /// Select element for dropdown menus.
    Select {
        /// Form field name for submission.
        name: Option<String>,
        /// The value of the currently selected option.
        selected: Option<String>,
        /// Whether multiple options can be selected.
        multiple: Option<bool>,
        /// Whether the select is disabled.
        disabled: Option<bool>,
        /// Whether the select should automatically receive focus.
        autofocus: Option<bool>,
    },
    /// Option element for select menus.
    Option {
        /// Option value for form submission.
        value: Option<String>,
        /// Whether this option is disabled.
        disabled: Option<bool>,
    },
}

#[derive(Default)]
struct Attrs {
    values: Vec<(String, String)>,
}

#[derive(Debug)]
/// Represents a value that may have been replaced with a string.
///
/// Used for tracking template substitutions and variable replacements.
pub enum MaybeReplaced<T: core::fmt::Display> {
    /// Original unreplaced value.
    NotReplaced(T),
    /// Value replaced with a string.
    Replaced(String),
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl Attrs {
    fn new() -> Self {
        Self::default()
    }

    #[allow(unused)]
    fn with_attr<K: Into<String>, V: core::fmt::Display + 'static>(
        mut self,
        name: K,
        value: V,
    ) -> Self {
        self.add(name, value);
        self
    }

    fn with_attr_opt<K: Into<String>, V: core::fmt::Display + 'static>(
        mut self,
        name: K,
        value: Option<V>,
    ) -> Self {
        self.add_opt(name, value);
        self
    }

    fn to_string_pad_left(&self) -> String {
        if self.values.is_empty() {
            String::new()
        } else {
            format!(
                " {}",
                self.values
                    .iter()
                    .map(|(name, value)| format!("{name}=\"{value}\""))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }
    }

    #[allow(unused)]
    fn replace_or_add<V: core::fmt::Display>(
        &mut self,
        name: &str,
        new_value: V,
    ) -> Option<String> {
        match self.replace(name, new_value) {
            MaybeReplaced::NotReplaced(x) => {
                self.add(name, x);
                None
            }
            MaybeReplaced::Replaced(x) => Some(x),
        }
    }

    #[allow(unused)]
    fn replace<V: core::fmt::Display>(&mut self, name: &str, new_value: V) -> MaybeReplaced<V> {
        for (key, value) in &mut self.values {
            if key == name {
                let mut encoded =
                    html_escape::encode_double_quoted_attribute(new_value.to_string().as_str())
                        .to_string()
                        .replace('\n', "&#10;");

                core::mem::swap(value, &mut encoded);

                let old_value = encoded;

                return MaybeReplaced::Replaced(old_value);
            }
        }

        MaybeReplaced::NotReplaced(new_value)
    }

    fn add<K: Into<String>, V: core::fmt::Display>(&mut self, name: K, value: V) {
        self.values.push((
            name.into(),
            html_escape::encode_double_quoted_attribute(value.to_string().as_str())
                .to_string()
                .replace('\n', "&#10;"),
        ));
    }

    fn add_opt<K: Into<String>, V: core::fmt::Display>(&mut self, name: K, value: Option<V>) {
        if let Some(value) = value {
            self.values.push((
                name.into(),
                html_escape::encode_double_quoted_attribute(value.to_string().as_str())
                    .to_string()
                    .replace('\n', "&#10;"),
            ));
        }
    }

    #[cfg(feature = "layout")]
    fn add_opt_skip_default<K: Into<String>, V: Default + PartialEq + core::fmt::Display>(
        &mut self,
        name: K,
        value: Option<V>,
        skip_default: bool,
    ) {
        if let Some(value) = value {
            if skip_default && value == Default::default() {
                return;
            }
            self.values.push((
                name.into(),
                html_escape::encode_double_quoted_attribute(value.to_string().as_str())
                    .to_string()
                    .replace('\n', "&#10;"),
            ));
        }
    }
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl Container {
    /// Gets the base value for an override item type from the container's fields.
    ///
    /// This is used during serialization to preserve the container's base value
    /// as the default when an override is present.
    #[must_use]
    #[cfg(any(test, feature = "logic"))]
    fn get_base_value_for_override(&self, item: &OverrideItem) -> Option<OverrideItem> {
        match item {
            OverrideItem::StrId(_) => self.str_id.clone().map(OverrideItem::StrId),
            OverrideItem::Classes(_) => Some(OverrideItem::Classes(self.classes.clone())),
            OverrideItem::Direction(_) => Some(OverrideItem::Direction(self.direction)),
            OverrideItem::OverflowX(_) => Some(OverrideItem::OverflowX(self.overflow_x)),
            OverrideItem::OverflowY(_) => Some(OverrideItem::OverflowY(self.overflow_y)),
            OverrideItem::GridCellSize(_) => {
                self.grid_cell_size.clone().map(OverrideItem::GridCellSize)
            }
            OverrideItem::JustifyContent(_) => {
                self.justify_content.map(OverrideItem::JustifyContent)
            }
            OverrideItem::AlignItems(_) => self.align_items.map(OverrideItem::AlignItems),
            OverrideItem::TextAlign(_) => self.text_align.map(OverrideItem::TextAlign),
            OverrideItem::WhiteSpace(_) => self.white_space.map(OverrideItem::WhiteSpace),
            OverrideItem::TextDecoration(_) => self
                .text_decoration
                .clone()
                .map(OverrideItem::TextDecoration),
            OverrideItem::FontFamily(_) => self.font_family.clone().map(OverrideItem::FontFamily),
            OverrideItem::FontWeight(_) => self.font_weight.map(OverrideItem::FontWeight),
            OverrideItem::Width(_) => self.width.clone().map(OverrideItem::Width),
            OverrideItem::MinWidth(_) => self.min_width.clone().map(OverrideItem::MinWidth),
            OverrideItem::MaxWidth(_) => self.max_width.clone().map(OverrideItem::MaxWidth),
            OverrideItem::Height(_) => self.height.clone().map(OverrideItem::Height),
            OverrideItem::MinHeight(_) => self.min_height.clone().map(OverrideItem::MinHeight),
            OverrideItem::MaxHeight(_) => self.max_height.clone().map(OverrideItem::MaxHeight),
            OverrideItem::Flex(_) => self.flex.clone().map(OverrideItem::Flex),
            OverrideItem::ColumnGap(_) => self.column_gap.clone().map(OverrideItem::ColumnGap),
            OverrideItem::RowGap(_) => self.row_gap.clone().map(OverrideItem::RowGap),
            OverrideItem::Opacity(_) => self.opacity.clone().map(OverrideItem::Opacity),
            OverrideItem::Left(_) => self.left.clone().map(OverrideItem::Left),
            OverrideItem::Right(_) => self.right.clone().map(OverrideItem::Right),
            OverrideItem::Top(_) => self.top.clone().map(OverrideItem::Top),
            OverrideItem::Bottom(_) => self.bottom.clone().map(OverrideItem::Bottom),
            OverrideItem::TranslateX(_) => self.translate_x.clone().map(OverrideItem::TranslateX),
            OverrideItem::TranslateY(_) => self.translate_y.clone().map(OverrideItem::TranslateY),
            OverrideItem::Cursor(_) => self.cursor.map(OverrideItem::Cursor),
            OverrideItem::UserSelect(_) => self.user_select.map(OverrideItem::UserSelect),
            OverrideItem::OverflowWrap(_) => self.overflow_wrap.map(OverrideItem::OverflowWrap),
            OverrideItem::TextOverflow(_) => self.text_overflow.map(OverrideItem::TextOverflow),
            OverrideItem::Position(_) => self.position.map(OverrideItem::Position),
            OverrideItem::Background(_) => self.background.map(OverrideItem::Background),
            OverrideItem::BorderTop(_) => self.border_top.clone().map(OverrideItem::BorderTop),
            OverrideItem::BorderRight(_) => {
                self.border_right.clone().map(OverrideItem::BorderRight)
            }
            OverrideItem::BorderBottom(_) => {
                self.border_bottom.clone().map(OverrideItem::BorderBottom)
            }
            OverrideItem::BorderLeft(_) => self.border_left.clone().map(OverrideItem::BorderLeft),
            OverrideItem::BorderTopLeftRadius(_) => self
                .border_top_left_radius
                .clone()
                .map(OverrideItem::BorderTopLeftRadius),
            OverrideItem::BorderTopRightRadius(_) => self
                .border_top_right_radius
                .clone()
                .map(OverrideItem::BorderTopRightRadius),
            OverrideItem::BorderBottomLeftRadius(_) => self
                .border_bottom_left_radius
                .clone()
                .map(OverrideItem::BorderBottomLeftRadius),
            OverrideItem::BorderBottomRightRadius(_) => self
                .border_bottom_right_radius
                .clone()
                .map(OverrideItem::BorderBottomRightRadius),
            OverrideItem::MarginLeft(_) => self.margin_left.clone().map(OverrideItem::MarginLeft),
            OverrideItem::MarginRight(_) => {
                self.margin_right.clone().map(OverrideItem::MarginRight)
            }
            OverrideItem::MarginTop(_) => self.margin_top.clone().map(OverrideItem::MarginTop),
            OverrideItem::MarginBottom(_) => {
                self.margin_bottom.clone().map(OverrideItem::MarginBottom)
            }
            OverrideItem::PaddingLeft(_) => {
                self.padding_left.clone().map(OverrideItem::PaddingLeft)
            }
            OverrideItem::PaddingRight(_) => {
                self.padding_right.clone().map(OverrideItem::PaddingRight)
            }
            OverrideItem::PaddingTop(_) => self.padding_top.clone().map(OverrideItem::PaddingTop),
            OverrideItem::PaddingBottom(_) => {
                self.padding_bottom.clone().map(OverrideItem::PaddingBottom)
            }
            OverrideItem::FontSize(_) => self.font_size.clone().map(OverrideItem::FontSize),
            OverrideItem::Color(_) => self.color.map(OverrideItem::Color),
            OverrideItem::Hidden(_) => self.hidden.map(OverrideItem::Hidden),
            OverrideItem::Visibility(_) => self.visibility.map(OverrideItem::Visibility),
        }
    }

    #[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
    fn attrs(&self, #[allow(unused)] with_debug_attrs: bool) -> Attrs {
        let mut attrs = Attrs { values: vec![] };

        if with_debug_attrs {
            attrs.add("dbg-id", self.id);
        }

        attrs.add_opt("id", self.str_id.as_ref());

        match &self.element {
            Element::Image {
                fit,
                source_set,
                sizes,
                alt,
                loading,
                placeholder,
                ..
            } => {
                attrs.add_opt("sx-fit", *fit);
                attrs.add_opt("loading", *loading);
                attrs.add_opt("srcset", source_set.as_ref());
                attrs.add_opt("sizes", sizes.as_ref());
                attrs.add_opt("alt", alt.as_ref());
                attrs.add_opt("sx-placeholder", placeholder.as_ref());
            }
            Element::Anchor { target, .. } => {
                attrs.add_opt("target", target.as_ref());
            }
            Element::Input {
                name, autofocus, ..
            } => {
                attrs.add_opt("name", name.as_ref());
                attrs.add_opt("autofocus", autofocus.as_ref());
            }
            Element::Textarea {
                name,
                placeholder,
                rows,
                cols,
                ..
            } => {
                attrs.add_opt("name", name.as_ref());
                attrs.add_opt("placeholder", placeholder.as_ref());
                attrs.add_opt("rows", rows.as_ref());
                attrs.add_opt("cols", cols.as_ref());
            }
            Element::TH { rows, columns } => {
                attrs.add_opt("rows", rows.as_ref());
                attrs.add_opt("columns", columns.as_ref());
            }
            Element::TD { rows, columns } => {
                attrs.add_opt("rows", rows.as_ref());
                attrs.add_opt("columns", columns.as_ref());
            }
            Element::Button { r#type } => {
                attrs.add_opt("type", r#type.as_ref());
            }
            Element::Select {
                name,
                selected,
                multiple,
                disabled,
                autofocus,
            } => {
                attrs.add_opt("name", name.as_ref());
                attrs.add_opt("sx-selected", selected.as_ref());
                if *multiple == Some(true) {
                    attrs.add("multiple", "multiple");
                }
                if *disabled == Some(true) {
                    attrs.add("disabled", "disabled");
                }
                if *autofocus == Some(true) {
                    attrs.add("autofocus", "autofocus");
                }
            }
            Element::Option { value, disabled } => {
                attrs.add_opt("value", value.as_ref());
                if *disabled == Some(true) {
                    attrs.add("disabled", "disabled");
                }
            }
            Element::Div
            | Element::Raw { .. }
            | Element::Text { .. }
            | Element::Aside
            | Element::Main
            | Element::Header
            | Element::Footer
            | Element::Section
            | Element::Form { .. }
            | Element::Span
            | Element::Heading { .. }
            | Element::UnorderedList
            | Element::OrderedList
            | Element::ListItem
            | Element::Table
            | Element::THead
            | Element::TBody
            | Element::TR
            | Element::Details { .. }
            | Element::Summary => {}
            #[cfg(feature = "canvas")]
            Element::Canvas => {}
        }

        let mut data = self.data.iter().collect::<Vec<_>>();
        data.sort_by(|(a, _), (b, _)| (*a).cmp(b));

        if !self.classes.is_empty() {
            attrs.add("class", self.classes.join(" "));
        }

        for (name, value) in data {
            attrs.add(format!("data-{name}"), value);
        }

        if let Some(route) = &self.route {
            match route {
                Route::Get {
                    route,
                    trigger,
                    target,
                    strategy,
                } => {
                    attrs.add("hx-get", route);
                    attrs.add_opt("hx-trigger", trigger.clone());
                    if !matches!(target, hyperchad_transformer_models::Selector::SelfTarget) {
                        attrs.add("hx-target", target);
                    }
                    attrs.add("hx-swap", strategy);
                }
                Route::Post {
                    route,
                    trigger,
                    target,
                    strategy,
                } => {
                    attrs.add("hx-post", route);
                    attrs.add_opt("hx-trigger", trigger.clone());
                    if !matches!(target, hyperchad_transformer_models::Selector::SelfTarget) {
                        attrs.add("hx-target", target);
                    }
                    attrs.add("hx-swap", strategy);
                }
                Route::Put {
                    route,
                    trigger,
                    target,
                    strategy,
                } => {
                    attrs.add("hx-put", route);
                    attrs.add_opt("hx-trigger", trigger.clone());
                    if !matches!(target, hyperchad_transformer_models::Selector::SelfTarget) {
                        attrs.add("hx-target", target);
                    }
                    attrs.add("hx-swap", strategy);
                }
                Route::Delete {
                    route,
                    trigger,
                    target,
                    strategy,
                } => {
                    attrs.add("hx-delete", route);
                    attrs.add_opt("hx-trigger", trigger.clone());
                    if !matches!(target, hyperchad_transformer_models::Selector::SelfTarget) {
                        attrs.add("hx-target", target);
                    }
                    attrs.add("hx-swap", strategy);
                }
                Route::Patch {
                    route,
                    trigger,
                    target,
                    strategy,
                } => {
                    attrs.add("hx-patch", route);
                    attrs.add_opt("hx-trigger", trigger.clone());
                    if !matches!(target, hyperchad_transformer_models::Selector::SelfTarget) {
                        attrs.add("hx-target", target);
                    }
                    attrs.add("hx-swap", strategy);
                }
            }
        }

        attrs.add_opt("sx-justify-content", self.justify_content.as_ref());
        attrs.add_opt("sx-align-items", self.align_items.as_ref());

        attrs.add_opt("sx-text-align", self.text_align.as_ref());
        attrs.add_opt("sx-white-space", self.white_space.as_ref());

        if let Some(text_decoration) = &self.text_decoration {
            attrs.add_opt("sx-text-decoration-color", text_decoration.color);
            attrs.add(
                "sx-text-decoration-line",
                text_decoration
                    .line
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            attrs.add_opt("sx-text-decoration-style", text_decoration.style);
            attrs.add_opt(
                "sx-text-decoration-thickness",
                text_decoration.thickness.as_ref(),
            );
        }

        if let Some(font_family) = &self.font_family {
            attrs.add("sx-font-family", font_family.join(","));
        }

        attrs.add_opt("sx-font-weight", self.font_weight);

        match self.element {
            Element::TR => {
                if self.direction != LayoutDirection::Row {
                    attrs.add("sx-dir", self.direction);
                }
            }
            _ => {
                if self.direction != LayoutDirection::default() {
                    attrs.add("sx-dir", self.direction);
                }
            }
        }

        attrs.add_opt("sx-position", self.position);

        attrs.add_opt("sx-background", self.background);

        attrs.add_opt("sx-width", self.width.as_ref());
        attrs.add_opt("sx-min-width", self.min_width.as_ref());
        attrs.add_opt("sx-max-width", self.max_width.as_ref());
        attrs.add_opt("sx-height", self.height.as_ref());
        attrs.add_opt("sx-min-height", self.min_height.as_ref());
        attrs.add_opt("sx-max-height", self.max_height.as_ref());

        if let Some(flex) = &self.flex {
            attrs.add("sx-flex-grow", &flex.grow);
            attrs.add("sx-flex-shrink", &flex.shrink);
            attrs.add_opt("sx-flex-basis", flex.basis.as_ref());
        }

        attrs.add_opt("sx-col-gap", self.column_gap.as_ref());
        attrs.add_opt("sx-row-gap", self.row_gap.as_ref());
        attrs.add_opt("sx-grid-cell-size", self.grid_cell_size.as_ref());

        attrs.add_opt("sx-opacity", self.opacity.as_ref());

        attrs.add_opt("sx-left", self.left.as_ref());
        attrs.add_opt("sx-right", self.right.as_ref());
        attrs.add_opt("sx-top", self.top.as_ref());
        attrs.add_opt("sx-bottom", self.bottom.as_ref());

        attrs.add_opt("sx-translate-x", self.translate_x.as_ref());
        attrs.add_opt("sx-translate-y", self.translate_y.as_ref());

        attrs.add_opt("sx-cursor", self.cursor.as_ref());
        attrs.add_opt("sx-user-select", self.user_select.as_ref());
        attrs.add_opt("sx-overflow-wrap", self.overflow_wrap.as_ref());
        attrs.add_opt("sx-text-overflow", self.text_overflow.as_ref());

        attrs.add_opt("sx-padding-left", self.padding_left.as_ref());
        attrs.add_opt("sx-padding-right", self.padding_right.as_ref());
        attrs.add_opt("sx-padding-top", self.padding_top.as_ref());
        attrs.add_opt("sx-padding-bottom", self.padding_bottom.as_ref());

        attrs.add_opt("sx-margin-left", self.margin_left.as_ref());
        attrs.add_opt("sx-margin-right", self.margin_right.as_ref());
        attrs.add_opt("sx-margin-top", self.margin_top.as_ref());
        attrs.add_opt("sx-margin-bottom", self.margin_bottom.as_ref());

        attrs.add_opt("sx-hidden", self.hidden.as_ref());
        attrs.add_opt("sx-visibility", self.visibility.as_ref());

        attrs.add_opt("sx-font-size", self.font_size.as_ref());
        attrs.add_opt("sx-color", self.color.as_ref());

        attrs.add_opt("debug", self.debug.as_ref());

        attrs.add_opt(
            "sx-border-left",
            self.border_left
                .as_ref()
                .map(|(color, size)| format!("{size}, {color}")),
        );
        attrs.add_opt(
            "sx-border-right",
            self.border_right
                .as_ref()
                .map(|(color, size)| format!("{size}, {color}")),
        );
        attrs.add_opt(
            "sx-border-top",
            self.border_top
                .as_ref()
                .map(|(color, size)| format!("{size}, {color}")),
        );
        attrs.add_opt(
            "sx-border-bottom",
            self.border_bottom
                .as_ref()
                .map(|(color, size)| format!("{size}, {color}")),
        );
        attrs.add_opt(
            "sx-border-top-left-radius",
            self.border_top_left_radius.as_ref(),
        );
        attrs.add_opt(
            "sx-border-top-right-radius",
            self.border_top_right_radius.as_ref(),
        );
        attrs.add_opt(
            "sx-border-bottom-left-radius",
            self.border_bottom_left_radius.as_ref(),
        );
        attrs.add_opt(
            "sx-border-bottom-right-radius",
            self.border_bottom_right_radius.as_ref(),
        );

        attrs.add_opt("state", self.state.as_ref());

        for action in &self.actions {
            match &action.trigger {
                hyperchad_actions::ActionTrigger::Click => {
                    attrs.add("fx-click", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::ClickOutside => {
                    attrs.add("fx-click-outside", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::MouseDown => {
                    attrs.add("fx-mouse-down", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::ContextMenu => {
                    attrs.add("fx-context-menu", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::Drop => {
                    attrs.add("fx-drop", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::KeyDown => {
                    attrs.add("fx-key-down", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::Hover => {
                    attrs.add("fx-hover", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::Change => {
                    attrs.add("fx-change", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::Resize => {
                    attrs.add("fx-resize", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::Immediate => {
                    attrs.add("fx-immediate", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::HttpBeforeRequest => {
                    attrs.add("fx-http-before-request", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::HttpAfterRequest => {
                    attrs.add("fx-http-after-request", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::HttpRequestSuccess => {
                    attrs.add("fx-http-success", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::HttpRequestError => {
                    attrs.add("fx-http-error", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::HttpRequestAbort => {
                    attrs.add("fx-http-abort", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::HttpRequestTimeout => {
                    attrs.add("fx-http-timeout", action.effect.to_string());
                }
                hyperchad_actions::ActionTrigger::Event(..) => {
                    attrs.add("fx-event", action.effect.to_string());
                }
            }
        }

        match self.overflow_x {
            LayoutOverflow::Auto => {
                attrs.add("sx-overflow-x", "auto");
            }
            LayoutOverflow::Scroll => {
                attrs.add("sx-overflow-x", "scroll");
            }
            LayoutOverflow::Expand => {}
            LayoutOverflow::Squash => {
                attrs.add("sx-overflow-x", "squash");
            }
            LayoutOverflow::Wrap { grid } => {
                attrs.add("sx-overflow-x", if grid { "wrap-grid" } else { "wrap" });
            }
            LayoutOverflow::Hidden => {
                attrs.add("sx-overflow-x", "hidden");
            }
        }
        match self.overflow_y {
            LayoutOverflow::Auto => {
                attrs.add("sx-overflow-y", "auto");
            }
            LayoutOverflow::Scroll => {
                attrs.add("sx-overflow-y", "scroll");
            }
            LayoutOverflow::Expand => {}
            LayoutOverflow::Squash => {
                attrs.add("sx-overflow-y", "squash");
            }
            LayoutOverflow::Wrap { grid } => {
                attrs.add("sx-overflow-y", if grid { "wrap-grid" } else { "wrap" });
            }
            LayoutOverflow::Hidden => {
                attrs.add("sx-overflow-y", "hidden");
            }
        }

        #[cfg(feature = "layout")]
        if with_debug_attrs {
            let skip_default = env_flag("SKIP_DEFAULT_DEBUG_ATTRS");

            attrs.add_opt_skip_default("calc-x", self.calculated_x, skip_default);
            attrs.add_opt_skip_default("calc-y", self.calculated_y, skip_default);
            attrs.add_opt_skip_default("calc-min-width", self.calculated_min_width, skip_default);
            attrs.add_opt_skip_default(
                "calc-child-min-width",
                self.calculated_child_min_width,
                skip_default,
            );
            attrs.add_opt_skip_default("calc-max-width", self.calculated_max_width, skip_default);
            attrs.add_opt_skip_default(
                "calc-preferred-width",
                self.calculated_preferred_width,
                skip_default,
            );
            attrs.add_opt_skip_default("calc-width", self.calculated_width, skip_default);
            attrs.add_opt_skip_default("calc-min-height", self.calculated_min_height, skip_default);
            attrs.add_opt_skip_default(
                "calc-child-min-height",
                self.calculated_child_min_height,
                skip_default,
            );
            attrs.add_opt_skip_default("calc-max-height", self.calculated_max_height, skip_default);
            attrs.add_opt_skip_default(
                "calc-preferred-height",
                self.calculated_preferred_height,
                skip_default,
            );
            attrs.add_opt_skip_default("calc-height", self.calculated_height, skip_default);
            attrs.add_opt_skip_default(
                "calc-margin-left",
                self.calculated_margin_left,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-margin-right",
                self.calculated_margin_right,
                skip_default,
            );
            attrs.add_opt_skip_default("calc-margin-top", self.calculated_margin_top, skip_default);
            attrs.add_opt_skip_default(
                "calc-margin-bottom",
                self.calculated_margin_bottom,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-padding-left",
                self.calculated_padding_left,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-padding-right",
                self.calculated_padding_right,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-padding-top",
                self.calculated_padding_top,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-padding-bottom",
                self.calculated_padding_bottom,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-border-left",
                self.calculated_border_left
                    .map(|(color, size)| format!("{size}, {color}")),
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-border-right",
                self.calculated_border_right
                    .map(|(color, size)| format!("{size}, {color}")),
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-border-top",
                self.calculated_border_top
                    .map(|(color, size)| format!("{size}, {color}")),
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-border-bottom",
                self.calculated_border_bottom
                    .map(|(color, size)| format!("{size}, {color}")),
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-border-top-left-radius",
                self.calculated_border_top_left_radius,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-border-top-right-radius",
                self.calculated_border_top_right_radius,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-border-bottom-left-radius",
                self.calculated_border_bottom_left_radius,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-border-bottom-right-radius",
                self.calculated_border_bottom_right_radius,
                skip_default,
            );
            attrs.add_opt_skip_default("calc-col-gap", self.calculated_column_gap, skip_default);
            attrs.add_opt_skip_default("calc-row-gap", self.calculated_row_gap, skip_default);
            attrs.add_opt_skip_default("calc-opacity", self.calculated_opacity, skip_default);
            attrs.add_opt_skip_default(
                "calc-translate-x",
                self.calculated_translate_x,
                skip_default,
            );
            attrs.add_opt_skip_default(
                "calc-translate-y",
                self.calculated_translate_y,
                skip_default,
            );
            attrs.add_opt_skip_default("calc-font-size", self.calculated_font_size, skip_default);
            attrs.add_opt_skip_default("calc-scrollbar-right", self.scrollbar_right, skip_default);
            attrs.add_opt_skip_default(
                "calc-scrollbar-bottom",
                self.scrollbar_bottom,
                skip_default,
            );

            if let Some(hyperchad_transformer_models::LayoutPosition::Wrap { row, col }) =
                &self.calculated_position
            {
                attrs.add("calc-row", *row);
                attrs.add("calc-col", *col);
            }
            #[cfg(feature = "layout-offset")]
            {
                attrs.add_opt_skip_default("calc-offset-x", self.calculated_offset_x, skip_default);
                attrs.add_opt_skip_default("calc-offset-y", self.calculated_offset_y, skip_default);
            }
        }

        #[cfg(feature = "logic")]
        for config in &self.overrides {
            for item in &config.overrides {
                let name = override_item_to_attr_name(item);

                match item {
                    OverrideItem::Flex(..) => {
                        attrs.values.retain(|(x, _)| {
                            !matches!(
                                x.as_str(),
                                "sx-flex-grow" | "sx-flex-basis" | "sx-flex-shrink",
                            )
                        });
                    }
                    OverrideItem::TextDecoration(..) => {
                        attrs.values.retain(|(x, _)| {
                            !matches!(
                                x.as_str(),
                                "sx-text-decoration-line"
                                    | "sx-text-decoration-style"
                                    | "sx-text-decoration-color"
                                    | "sx-text-decoration-thickness",
                            )
                        });
                    }
                    _ => {}
                }

                // Use config.default if set, otherwise fall back to the
                // container's base value for this field. This preserves
                // the base value during round-trip serialization.
                let default_value = config
                    .default
                    .clone()
                    .or_else(|| self.get_base_value_for_override(item));

                attrs.replace_or_add(
                    name,
                    item.as_json_if_expression_string(
                        config.condition.to_responsive(),
                        default_value.as_ref(),
                    )
                    .unwrap(),
                );
            }
        }

        attrs.values.sort_by(|(a, _), (b, _)| a.cmp(b));

        attrs
    }

    fn attrs_to_string_pad_left(&self, with_debug_attrs: bool) -> String {
        self.attrs(with_debug_attrs).to_string_pad_left()
    }

    #[cfg_attr(feature = "profiling", profiling::function)]
    #[allow(clippy::too_many_lines)]
    fn display(
        &self,
        f: &mut dyn Write,
        with_debug_attrs: bool,
        wrap_raw_in_element: bool,
    ) -> Result<(), core::fmt::Error> {
        match &self.element {
            Element::Raw { value } => {
                if wrap_raw_in_element {
                    f.write_fmt(format_args!(
                        "<raw{attrs}>",
                        attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                    ))?;
                    f.write_fmt(format_args!("{value}</raw>"))?;
                } else {
                    f.write_fmt(format_args!("{value}"))?;
                }
            }
            Element::Text { value } => {
                if wrap_raw_in_element {
                    f.write_fmt(format_args!(
                        "<text{attrs}>",
                        attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                    ))?;
                    f.write_fmt(format_args!("{value}</text>"))?;
                } else {
                    f.write_fmt(format_args!("{value}"))?;
                }
            }
            Element::Div => {
                f.write_fmt(format_args!(
                    "<div{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</div>"))?;
            }
            Element::Aside => {
                f.write_fmt(format_args!(
                    "<aside{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</aside>"))?;
            }

            Element::Main => {
                f.write_fmt(format_args!(
                    "<main{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</main>"))?;
            }
            Element::Header => {
                f.write_fmt(format_args!(
                    "<header{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</header>"))?;
            }
            Element::Footer => {
                f.write_fmt(format_args!(
                    "<footer{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</footer>"))?;
            }
            Element::Section => {
                f.write_fmt(format_args!(
                    "<section{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</section>"))?;
            }
            Element::Form {
                action,
                method,
                multipart,
            } => {
                let action_attr = action
                    .as_ref()
                    .map_or_else(String::new, |a| format!(r#" action="{a}""#));
                let method_attr = method
                    .as_ref()
                    .map_or_else(String::new, |m| format!(r#" method="{m}""#));
                let enctype_attr = if *multipart {
                    r#" enctype="multipart/form-data""#
                } else {
                    ""
                };
                f.write_fmt(format_args!(
                    "<form{action}{method}{enctype}{attrs}>",
                    action = action_attr,
                    method = method_attr,
                    enctype = enctype_attr,
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</form>"))?;
            }
            Element::Span => {
                f.write_fmt(format_args!(
                    "<span{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</span>"))?;
            }
            Element::Input { input, .. } => {
                input.display(f, self.attrs(with_debug_attrs))?;
            }
            Element::Textarea { value, .. } => {
                f.write_fmt(format_args!(
                    "<textarea{attrs}>{value}</textarea>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs),
                    value = html_escape::encode_text(value)
                ))?;
            }
            Element::Button { .. } => {
                f.write_fmt(format_args!(
                    "<button{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</button>"))?;
            }
            Element::Image { source, .. } => {
                f.write_fmt(format_args!(
                    "<img{src_attr}{attrs} />",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs),
                    src_attr = Attrs::new()
                        .with_attr_opt("src", source.to_owned())
                        .to_string_pad_left()
                ))?;
            }
            Element::Anchor { href, .. } => {
                f.write_fmt(format_args!(
                    "<a{href_attr}{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs),
                    href_attr = Attrs::new()
                        .with_attr_opt("href", href.to_owned())
                        .to_string_pad_left(),
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</a>"))?;
            }
            Element::Heading { size } => {
                f.write_fmt(format_args!(
                    "<{size}{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</{size}>"))?;
            }
            Element::UnorderedList => {
                f.write_fmt(format_args!(
                    "<ul{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</ul>"))?;
            }
            Element::OrderedList => {
                f.write_fmt(format_args!(
                    "<ol{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</ol>"))?;
            }
            Element::ListItem => {
                f.write_fmt(format_args!(
                    "<li{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</li>"))?;
            }
            Element::Table => {
                f.write_fmt(format_args!(
                    "<table{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</table>"))?;
            }
            Element::THead => {
                f.write_fmt(format_args!(
                    "<thead{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</thead>"))?;
            }
            Element::TH { .. } => {
                f.write_fmt(format_args!(
                    "<th{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</th>"))?;
            }
            Element::TBody => {
                f.write_fmt(format_args!(
                    "<tbody{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</tbody>"))?;
            }
            Element::TR => {
                f.write_fmt(format_args!(
                    "<tr{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</tr>"))?;
            }
            Element::TD { .. } => {
                f.write_fmt(format_args!(
                    "<td{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</td>"))?;
            }
            #[cfg(feature = "canvas")]
            Element::Canvas => {
                f.write_fmt(format_args!(
                    "<canvas{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</canvas>"))?;
            }
            Element::Details { open } => {
                f.write_fmt(format_args!("<details"))?;
                f.write_fmt(format_args!(
                    "{attrs}",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                if matches!(open, Some(true)) {
                    f.write_fmt(format_args!(" open"))?;
                }
                f.write_fmt(format_args!(">"))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</details>"))?;
            }
            Element::Summary => {
                f.write_fmt(format_args!(
                    "<summary{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</summary>"))?;
            }
            Element::Select { .. } => {
                f.write_fmt(format_args!(
                    "<select{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</select>"))?;
            }
            Element::Option { .. } => {
                f.write_fmt(format_args!(
                    "<option{attrs}>",
                    attrs = self.attrs_to_string_pad_left(with_debug_attrs)
                ))?;
                display_elements(&self.children, f, with_debug_attrs, wrap_raw_in_element)?;
                f.write_fmt(format_args!("</option>"))?;
            }
        }

        Ok(())
    }

    /// Converts this container to an HTML string with default formatting.
    ///
    /// Generates HTML representation of the container and its children with basic options.
    /// For more control over formatting and syntax highlighting, use [`display_to_string`](Self::display_to_string).
    ///
    /// # Errors
    ///
    /// * If fails to write to the writer
    /// * If invalid UTF-8 characters
    #[cfg_attr(feature = "profiling", profiling::function)]
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn display_to_string_default(
        &self,
        with_debug_attrs: bool,
        wrap_raw_in_element: bool,
    ) -> Result<String, Box<dyn core::error::Error>> {
        self.display_to_string(
            with_debug_attrs,
            wrap_raw_in_element,
            #[cfg(feature = "format")]
            false,
            #[cfg(feature = "syntax-highlighting")]
            false,
        )
    }

    /// Converts this container to a formatted HTML string with syntax highlighting.
    ///
    /// Generates HTML representation of the container and its children with pretty formatting
    /// and syntax highlighting enabled (if the respective features are enabled).
    ///
    /// # Errors
    ///
    /// * If fails to write to the writer
    /// * If invalid UTF-8 characters
    #[cfg_attr(feature = "profiling", profiling::function)]
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn display_to_string_default_pretty(
        &self,
        with_debug_attrs: bool,
        wrap_raw_in_element: bool,
    ) -> Result<String, Box<dyn core::error::Error>> {
        self.display_to_string(
            with_debug_attrs,
            wrap_raw_in_element,
            #[cfg(feature = "format")]
            true,
            #[cfg(feature = "syntax-highlighting")]
            true,
        )
    }

    /// Converts this container to an HTML string with full formatting control.
    ///
    /// Generates HTML representation of the container and its children with options for
    /// debug attributes, raw element wrapping, formatting, and syntax highlighting.
    ///
    /// # Errors
    ///
    /// * If fails to write to the writer
    /// * If invalid UTF-8 characters
    ///
    /// # Panics
    ///
    /// * If syntax highlighting fails
    #[cfg_attr(feature = "profiling", profiling::function)]
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn display_to_string(
        &self,
        with_debug_attrs: bool,
        wrap_raw_in_element: bool,
        #[cfg(feature = "format")] format: bool,
        #[cfg(feature = "syntax-highlighting")] highlight: bool,
    ) -> Result<String, Box<dyn core::error::Error>> {
        let mut xml = String::new();

        let _ = self.display(&mut xml, with_debug_attrs, wrap_raw_in_element);

        #[cfg(feature = "format")]
        let xml = if format {
            if xml.starts_with('<') {
                use xml::{reader::ParserConfig, writer::EmitterConfig};
                let data: &[u8] = xml.as_bytes();

                let reader = ParserConfig::new()
                    .trim_whitespace(true)
                    .ignore_comments(false)
                    .create_reader(data);

                let mut dest = Vec::new();

                let mut writer = EmitterConfig::new()
                    .perform_indent(true)
                    .normalize_empty_elements(false)
                    .autopad_comments(false)
                    .write_document_declaration(false)
                    .create_writer(&mut dest);

                for event in reader {
                    if let Some(event) = event?.as_writer_event() {
                        writer.write(event)?;
                    }
                }

                String::from_utf8(dest)?
            } else {
                xml
            }
        } else {
            xml
        };

        // Remove doctype header thing
        let xml = if let Some((_, xml)) = xml.split_once('\n') {
            xml.to_string()
        } else {
            xml
        };

        #[cfg(feature = "syntax-highlighting")]
        if highlight {
            use std::sync::LazyLock;

            use syntect::highlighting::ThemeSet;
            use syntect::parsing::{SyntaxReference, SyntaxSet};

            static PS: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
            static TS: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
            static SYNTAX: LazyLock<SyntaxReference> =
                LazyLock::new(|| PS.find_syntax_by_extension("xml").unwrap().clone());

            let mut h =
                syntect::easy::HighlightLines::new(&SYNTAX, &TS.themes["base16-ocean.dark"]);
            let highlighted = syntect::util::LinesWithEndings::from(&xml)
                .map(|line| {
                    let ranges: Vec<(syntect::highlighting::Style, &str)> =
                        h.highlight_line(line, &PS).unwrap();
                    syntect::util::as_24_bit_terminal_escaped(&ranges[..], false)
                })
                .collect::<String>();

            return Ok(highlighted);
        }

        Ok(xml)
    }
}

#[cfg(feature = "logic")]
const fn override_item_to_attr_name(item: &OverrideItem) -> &'static str {
    match item {
        OverrideItem::StrId(..) => "id",
        OverrideItem::Classes(..) => "class",
        OverrideItem::Direction(..) => "sx-dir",
        OverrideItem::OverflowX(..) => "sx-overflow-x",
        OverrideItem::OverflowY(..) => "sx-overflow-y",
        OverrideItem::GridCellSize(..) => "sx-grid-cell-size",
        OverrideItem::JustifyContent(..) => "sx-justify-content",
        OverrideItem::AlignItems(..) => "sx-align-items",
        OverrideItem::TextAlign(..) => "sx-text-align",
        OverrideItem::WhiteSpace(..) => "sx-white-space",
        OverrideItem::TextDecoration(..) => "sx-text-decoration",
        OverrideItem::FontFamily(..) => "sx-font-family",
        OverrideItem::FontWeight(..) => "sx-font-weight",
        OverrideItem::Width(..) => "sx-width",
        OverrideItem::MinWidth(..) => "sx-min-width",
        OverrideItem::MaxWidth(..) => "sx-max-width",
        OverrideItem::Height(..) => "sx-height",
        OverrideItem::MinHeight(..) => "sx-min-height",
        OverrideItem::MaxHeight(..) => "sx-max-height",
        OverrideItem::Flex(..) => "sx-flex",
        OverrideItem::ColumnGap(..) => "sx-column-gap",
        OverrideItem::RowGap(..) => "sx-row-gap",
        OverrideItem::Opacity(..) => "sx-opacity",
        OverrideItem::Left(..) => "sx-left",
        OverrideItem::Right(..) => "sx-right",
        OverrideItem::Top(..) => "sx-top",
        OverrideItem::Bottom(..) => "sx-bottom",
        OverrideItem::TranslateX(..) => "sx-translate-x",
        OverrideItem::TranslateY(..) => "sx-translate-y",
        OverrideItem::Cursor(..) => "sx-cursor",
        OverrideItem::UserSelect(..) => "sx-user-select",
        OverrideItem::OverflowWrap(..) => "sx-overflow-wrap",
        OverrideItem::TextOverflow(..) => "sx-text-overflow",
        OverrideItem::Position(..) => "sx-position",
        OverrideItem::Background(..) => "sx-background",
        OverrideItem::BorderTop(..) => "sx-border-top",
        OverrideItem::BorderRight(..) => "sx-border-right",
        OverrideItem::BorderBottom(..) => "sx-border-bottom",
        OverrideItem::BorderLeft(..) => "sx-border-left",
        OverrideItem::BorderTopLeftRadius(..) => "sx-border-top-left-radius",
        OverrideItem::BorderTopRightRadius(..) => "sx-border-top-right-radius",
        OverrideItem::BorderBottomLeftRadius(..) => "sx-border-bottom-left-radius",
        OverrideItem::BorderBottomRightRadius(..) => "sx-border-bottom-right-radius",
        OverrideItem::MarginLeft(..) => "sx-margin-left",
        OverrideItem::MarginRight(..) => "sx-margin-right",
        OverrideItem::MarginTop(..) => "sx-margin-top",
        OverrideItem::MarginBottom(..) => "sx-margin-bottom",
        OverrideItem::PaddingLeft(..) => "sx-padding-left",
        OverrideItem::PaddingRight(..) => "sx-padding-right",
        OverrideItem::PaddingTop(..) => "sx-padding-top",
        OverrideItem::PaddingBottom(..) => "sx-padding-bottom",
        OverrideItem::FontSize(..) => "sx-font-size",
        OverrideItem::Color(..) => "sx-color",
        OverrideItem::Hidden(..) => "sx-hidden",
        OverrideItem::Visibility(..) => "sx-visibility",
    }
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl core::fmt::Display for Container {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(
            &self
                .display_to_string(
                    if cfg!(test) {
                        true
                    } else {
                        env_flag("DEBUG_ATTRS")
                    },
                    if cfg!(test) {
                        true
                    } else {
                        env_flag("DEBUG_RAW_ATTRS")
                    },
                    #[cfg(feature = "format")]
                    true,
                    #[cfg(feature = "syntax-highlighting")]
                    true,
                )
                .unwrap_or_else(|e| panic!("Failed to display container: {e:?} ({self:?})")),
        )?;

        Ok(())
    }
}

fn display_elements(
    elements: &[Container],
    f: &mut dyn Write,
    with_debug_attrs: bool,
    wrap_raw_in_element: bool,
) -> Result<(), core::fmt::Error> {
    for element in elements {
        element.display(f, with_debug_attrs, wrap_raw_in_element)?;
    }

    Ok(())
}

impl Element {
    /// Checks if this element type can contain child containers.
    ///
    /// Returns `true` for container elements (div, section, button, etc.) and `false` for
    /// self-closing or content elements (input, img, textarea, raw HTML).
    ///
    /// Container elements that allow children:
    /// * Structural: `Div`, `Aside`, `Main`, `Header`, `Footer`, `Section`
    /// * Interactive: `Form`, `Button`, `Anchor`, `Details`, `Summary`
    /// * Text: `Span`, `Heading`
    /// * Lists: `UnorderedList`, `OrderedList`, `ListItem`
    /// * Tables: `Table`, `THead`, `TH`, `TBody`, `TR`, `TD`
    ///
    /// Elements that do not allow children:
    /// * Input elements
    /// * Images
    /// * Textarea elements
    /// * Raw HTML content
    /// * Canvas elements (when feature enabled)
    #[must_use]
    pub const fn allows_children(&self) -> bool {
        match self {
            Self::Div
            | Self::Aside
            | Self::Main
            | Self::Header
            | Self::Footer
            | Self::Section
            | Self::Form { .. }
            | Self::Span
            | Self::Button { .. }
            | Self::Anchor { .. }
            | Self::Heading { .. }
            | Self::UnorderedList
            | Self::OrderedList
            | Self::ListItem
            | Self::Table
            | Self::THead
            | Self::TH { .. }
            | Self::TBody
            | Self::TR
            | Self::TD { .. }
            | Self::Details { .. }
            | Self::Summary
            | Self::Select { .. }
            | Self::Option { .. } => true,
            Self::Input { .. }
            | Self::Raw { .. }
            | Self::Text { .. }
            | Self::Image { .. }
            | Self::Textarea { .. } => false,
            #[cfg(feature = "canvas")]
            Self::Canvas => false,
        }
    }

    /// Returns the display name of this element type as a static string.
    ///
    /// This is primarily used for debugging and error messages. The returned string matches
    /// the variant name (e.g., "Div", "Button", "Heading").
    #[must_use]
    pub const fn tag_display_str(&self) -> &'static str {
        match self {
            Self::Raw { .. } => "Raw",
            Self::Text { .. } => "Text",
            Self::Div { .. } => "Div",
            Self::Aside { .. } => "Aside",
            Self::Main { .. } => "Main",
            Self::Header { .. } => "Header",
            Self::Footer { .. } => "Footer",
            Self::Section { .. } => "Section",
            Self::Form { .. } => "Form",
            Self::Span { .. } => "Span",
            Self::Input { .. } => "Input",
            Self::Button { .. } => "Button",
            Self::Image { .. } => "Image",
            Self::Anchor { .. } => "Anchor",
            Self::Heading { .. } => "Heading",
            Self::UnorderedList { .. } => "UnorderedList",
            Self::OrderedList { .. } => "OrderedList",
            Self::ListItem { .. } => "ListItem",
            Self::Table { .. } => "Table",
            Self::THead { .. } => "THead",
            Self::TH { .. } => "TH",
            Self::TBody { .. } => "TBody",
            Self::TR { .. } => "TR",
            Self::TD { .. } => "TD",
            #[cfg(feature = "canvas")]
            Self::Canvas { .. } => "Canvas",
            Self::Textarea { .. } => "Textarea",
            Self::Details { .. } => "Details",
            Self::Summary { .. } => "Summary",
            Self::Select { .. } => "Select",
            Self::Option { .. } => "Option",
        }
    }
}

/// Iterator over table rows and headings with immutable references.
pub struct TableIter<'a> {
    /// Iterator over heading row cells, if present.
    pub headings:
        Option<Box<dyn Iterator<Item = Box<dyn Iterator<Item = &'a Container> + 'a>> + 'a>>,
    /// Iterator over table body row cells.
    pub rows: Box<dyn Iterator<Item = Box<dyn Iterator<Item = &'a Container> + 'a>> + 'a>,
}

/// Iterator over table rows and headings with mutable references.
pub struct TableIterMut<'a> {
    /// Iterator over heading row cells, if present.
    pub headings:
        Option<Box<dyn Iterator<Item = Box<dyn Iterator<Item = &'a mut Container> + 'a>> + 'a>>,
    /// Iterator over table body row cells.
    pub rows: Box<dyn Iterator<Item = Box<dyn Iterator<Item = &'a mut Container> + 'a>> + 'a>,
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl Container {
    /// Creates an iterator over table rows and heading cells.
    ///
    /// Returns a [`TableIter`] that provides iterators over the table's heading row (if present)
    /// and body rows. Each row iterator yields individual cell containers.
    ///
    /// Body groups and direct rows are accumulated in source order; heading
    /// groups are accumulated separately without replacing earlier groups.
    ///
    /// # Panics
    ///
    /// Will panic if `Element` is not a table
    #[must_use]
    pub fn table_iter<'a, 'b>(&'a self) -> TableIter<'b>
    where
        'a: 'b,
    {
        assert_or_panic!(self.element == Element::Table, "Not a table");

        let mut headings_builder: Vec<Box<dyn Iterator<Item = &'b Self>>> = Vec::new();
        let mut rows_builder: Vec<Box<dyn Iterator<Item = &'b Self>>> = Vec::new();
        let mut has_head = false;
        for element in &self.children {
            match element.element {
                Element::THead | Element::TBody => {
                    let builder = if element.element == Element::THead {
                        has_head = true;
                        &mut headings_builder
                    } else {
                        &mut rows_builder
                    };
                    for row in &element.children {
                        builder.push(Box::new(row.children.iter()));
                    }
                }
                Element::TR => rows_builder.push(Box::new(element.children.iter())),
                _ => panic!("Invalid table element: {element}"),
            }
        }
        TableIter {
            headings: has_head.then(|| Box::new(headings_builder.into_iter()) as _),
            rows: Box::new(rows_builder.into_iter()),
        }
    }

    /// Creates a mutable iterator over table rows and heading cells.
    ///
    /// Returns a [`TableIterMut`] that provides mutable iterators over the table's heading row
    /// (if present) and body rows. Each row iterator yields mutable references to cell containers.
    ///
    /// # Panics
    ///
    /// Will panic if `Element` is not a table
    #[must_use]
    pub fn table_iter_mut<'a, 'b>(&'a mut self) -> TableIterMut<'b>
    where
        'a: 'b,
    {
        self.table_iter_mut_with_observer(None::<fn(&mut Self)>)
    }

    /// Creates a mutable iterator over table rows with an observer callback.
    ///
    /// Returns a [`TableIterMut`] that provides mutable iterators over the table's heading row
    /// (if present) and body rows. The optional observer function is called for each row element
    /// during iteration, allowing for side effects or validation.
    ///
    /// # Panics
    ///
    /// Will panic if `Element` is not a table
    #[must_use]
    pub fn table_iter_mut_with_observer<'a, 'b>(
        &'a mut self,
        mut observer: Option<impl FnMut(&mut Self)>,
    ) -> TableIterMut<'b>
    where
        'a: 'b,
    {
        assert_or_panic!(self.element == Element::Table, "Not a table");

        let mut headings_builder: Vec<Box<dyn Iterator<Item = &'b mut Self>>> = Vec::new();
        let mut rows_builder: Vec<Box<dyn Iterator<Item = &'b mut Self>>> = Vec::new();
        let mut has_head = false;
        for container in &mut self.children {
            if matches!(
                container.element,
                Element::THead | Element::TBody | Element::TR
            ) && let Some(observer) = &mut observer
            {
                observer(container);
            }
            match container.element {
                Element::THead | Element::TBody => {
                    let builder = if container.element == Element::THead {
                        has_head = true;
                        &mut headings_builder
                    } else {
                        &mut rows_builder
                    };
                    for row in &mut container.children {
                        builder.push(Box::new(row.children.iter_mut()));
                    }
                }
                Element::TR => rows_builder.push(Box::new(container.children.iter_mut())),
                _ => panic!("Invalid table container: {container}"),
            }
        }
        TableIterMut {
            headings: has_head.then(|| Box::new(headings_builder.into_iter()) as _),
            rows: Box::new(rows_builder.into_iter()),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
/// HTML heading level sizes.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum HeaderSize {
    /// Level 1 heading.
    H1,
    /// Level 2 heading.
    H2,
    /// Level 3 heading.
    H3,
    /// Level 4 heading.
    H4,
    /// Level 5 heading.
    H5,
    /// Level 6 heading.
    H6,
}

impl core::fmt::Display for HeaderSize {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::H1 => f.write_str("h1"),
            Self::H2 => f.write_str("h2"),
            Self::H3 => f.write_str("h3"),
            Self::H4 => f.write_str("h4"),
            Self::H5 => f.write_str("h5"),
            Self::H6 => f.write_str("h6"),
        }
    }
}

impl From<HeaderSize> for u8 {
    fn from(value: HeaderSize) -> Self {
        match value {
            HeaderSize::H1 => 1,
            HeaderSize::H2 => 2,
            HeaderSize::H3 => 3,
            HeaderSize::H4 => 4,
            HeaderSize::H5 => 5,
            HeaderSize::H6 => 6,
        }
    }
}

impl From<HeaderSize> for Number {
    fn from(value: HeaderSize) -> Self {
        Self::Integer(match value {
            HeaderSize::H1 => 1,
            HeaderSize::H2 => 2,
            HeaderSize::H3 => 3,
            HeaderSize::H4 => 4,
            HeaderSize::H5 => 5,
            HeaderSize::H6 => 6,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// HTML input element types with associated properties.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Input {
    /// Checkbox input.
    Checkbox {
        /// Whether the checkbox is checked.
        checked: Option<bool>,
    },
    /// Text input field.
    Text {
        /// Current input value.
        value: Option<String>,
        /// Placeholder text.
        placeholder: Option<String>,
    },
    /// Password input field.
    Password {
        /// Current password value.
        value: Option<String>,
        /// Placeholder text.
        placeholder: Option<String>,
    },
    /// File upload input.
    File,
    /// Hidden input field.
    Hidden {
        /// Hidden value.
        value: Option<String>,
    },
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl Input {
    fn display(&self, f: &mut dyn Write, attrs: Attrs) -> Result<(), core::fmt::Error> {
        match self {
            Self::Checkbox { checked } => {
                let attrs = attrs.with_attr_opt("checked", checked.map(|x| x.to_string()));
                f.write_fmt(format_args!(
                    "<input type=\"checkbox\"{attrs} />",
                    attrs = attrs.to_string_pad_left(),
                ))?;
            }
            Self::Text { value, placeholder } => {
                let attrs = attrs
                    .with_attr_opt("value", value.to_owned())
                    .with_attr_opt("placeholder", placeholder.to_owned());
                f.write_fmt(format_args!(
                    "<input type=\"text\"{attrs} />",
                    attrs = attrs.to_string_pad_left(),
                ))?;
            }
            Self::Password { value, placeholder } => {
                let attrs = attrs
                    .with_attr_opt("value", value.to_owned())
                    .with_attr_opt("placeholder", placeholder.to_owned());
                f.write_fmt(format_args!(
                    "<input type=\"password\"{attrs} />",
                    attrs = attrs.to_string_pad_left(),
                ))?;
            }
            Self::File => f.write_str("<input type=\"file\" />")?,
            Self::Hidden { value } => {
                let attrs = attrs.with_attr_opt("value", value.to_owned());
                f.write_fmt(format_args!(
                    "<input type=\"hidden\"{attrs} />",
                    attrs = attrs.to_string_pad_left(),
                ))?;
            }
        }

        Ok(())
    }
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl core::fmt::Display for Input {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Checkbox { checked } => {
                let attrs = Attrs::new().with_attr_opt("checked", checked.map(|x| x.to_string()));
                f.write_fmt(format_args!(
                    "<input type=\"checkbox\"{attrs} />",
                    attrs = attrs.to_string_pad_left(),
                ))
            }
            Self::Text { value, placeholder } => {
                let attrs = Attrs::new()
                    .with_attr_opt("value", value.to_owned())
                    .with_attr_opt("placeholder", placeholder.to_owned());
                f.write_fmt(format_args!(
                    "<input type=\"text\"{attrs} />",
                    attrs = attrs.to_string_pad_left(),
                ))
            }
            Self::Password { value, placeholder } => {
                let attrs = Attrs::new()
                    .with_attr_opt("value", value.to_owned())
                    .with_attr_opt("placeholder", placeholder.to_owned());
                f.write_fmt(format_args!(
                    "<input type=\"password\"{attrs} />",
                    attrs = attrs.to_string_pad_left(),
                ))
            }
            Self::File => f.write_str("<input type=\"file\" />"),
            Self::Hidden { value } => {
                let attrs = Attrs::new().with_attr_opt("value", value.to_owned());
                f.write_fmt(format_args!(
                    "<input type=\"hidden\"{attrs} />",
                    attrs = attrs.to_string_pad_left(),
                ))
            }
        }
    }
}
