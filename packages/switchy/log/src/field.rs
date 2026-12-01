//! Structured fields: named values events and spans carry, and the visitors that read them.
//!
//! A [`Value`] tells a [`Visit`] what kind of value it is (`record_str`, `record_u64`, ...),
//! so a writer can render strings quoted and numbers bare while a collector keeps them raw.

use std::fmt;
use std::num::{
    NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI128, NonZeroIsize, NonZeroU8,
    NonZeroU16, NonZeroU32, NonZeroU64, NonZeroU128, NonZeroUsize, Wrapping,
};

/// A field's name.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Field {
    name: &'static str,
}

impl Field {
    /// The field named `name`.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self { name }
    }

    /// The field's name, as written at the call site (`"a.b"`, `"r#type"`).
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl fmt::Debug for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl fmt::Display for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

/// Reads field values by kind. Every method falls back to [`record_debug`](Self::record_debug).
pub trait Visit {
    /// A value seen only through its `Debug` form.
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug);

    /// A floating-point value.
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.record_debug(field, &value);
    }

    /// A signed integer up to 64 bits.
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.record_debug(field, &value);
    }

    /// An unsigned integer up to 64 bits.
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.record_debug(field, &value);
    }

    /// A 128-bit signed integer.
    fn record_i128(&mut self, field: &Field, value: i128) {
        self.record_debug(field, &value);
    }

    /// A 128-bit unsigned integer.
    fn record_u128(&mut self, field: &Field, value: u128) {
        self.record_debug(field, &value);
    }

    /// A boolean.
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.record_debug(field, &value);
    }

    /// A string.
    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_debug(field, &value);
    }

    /// Bytes, shown as hex by default.
    fn record_bytes(&mut self, field: &Field, value: &[u8]) {
        self.record_debug(field, &HexBytes(value));
    }

    /// An error, shown through `Display` by default.
    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.record_debug(field, &DisplayValue(value));
    }
}

impl<F: FnMut(&Field, &dyn fmt::Debug)> Visit for F {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self(field, value);
    }
}

/// `[0a ff]`.
struct HexBytes<'a>(&'a [u8]);

impl fmt::Debug for HexBytes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[")?;
        for (index, byte) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{byte:02x}")?;
        }
        f.write_str("]")
    }
}

/// A value a field can hold.
pub trait Value {
    /// Tells `visitor` this value, under `field`.
    fn record(&self, field: &Field, visitor: &mut dyn Visit);
}

macro_rules! values {
    ($($record:ident($($ty:ty),+ as $as:ty)),+ $(,)?) => {
        $($(
            impl Value for $ty {
                fn record(&self, field: &Field, visitor: &mut dyn Visit) {
                    visitor.$record(field, <$as>::from(*self));
                }
            }
        )+)+
    };
}

values! {
    record_u64(u64, u32, u16, u8 as u64),
    record_i64(i64, i32, i16, i8 as i64),
    record_u128(u128 as u128),
    record_i128(i128 as i128),
    record_bool(bool as bool),
    record_f64(f64, f32 as f64),
}

macro_rules! nonzero_values {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Value for $ty {
                fn record(&self, field: &Field, visitor: &mut dyn Visit) {
                    self.get().record(field, visitor);
                }
            }
        )+
    };
}

nonzero_values!(
    NonZeroU8,
    NonZeroU16,
    NonZeroU32,
    NonZeroU64,
    NonZeroU128,
    NonZeroUsize,
    NonZeroI8,
    NonZeroI16,
    NonZeroI32,
    NonZeroI64,
    NonZeroI128,
    NonZeroIsize,
);

impl Value for usize {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        // Wider than 64 bits nowhere Rust runs.
        visitor.record_u64(field, *self as u64);
    }
}

impl Value for isize {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        visitor.record_i64(field, *self as i64);
    }
}

impl<T: Value> Value for Wrapping<T> {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        self.0.record(field, visitor);
    }
}

impl Value for str {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        visitor.record_str(field, self);
    }
}

impl Value for String {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        visitor.record_str(field, self);
    }
}

impl Value for [u8] {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        visitor.record_bytes(field, self);
    }
}

impl Value for fmt::Arguments<'_> {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        visitor.record_debug(field, self);
    }
}

impl Value for dyn std::error::Error + 'static {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        visitor.record_error(field, self);
    }
}

macro_rules! error_values {
    ($($bounds:tt)+) => {
        impl Value for dyn std::error::Error + $($bounds)+ {
            fn record(&self, field: &Field, visitor: &mut dyn Visit) {
                visitor.record_error(field, self);
            }
        }
    };
}

error_values!(Send + 'static);
error_values!(Sync + 'static);
error_values!(Send + Sync + 'static);

impl<T: Value + ?Sized> Value for &T {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        (**self).record(field, visitor);
    }
}

impl<T: Value + ?Sized> Value for &mut T {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        T::record(self, field, visitor);
    }
}

impl<T: Value + ?Sized> Value for Box<T> {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        (**self).record(field, visitor);
    }
}

/// `None` records nothing, as if the field were [`Empty`].
impl<T: Value> Value for Option<T> {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        if let Some(value) = self {
            value.record(field, visitor);
        }
    }
}

/// A field declared now and recorded later (`span.record(...)`), or never.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Empty;

impl Value for Empty {
    fn record(&self, _: &Field, _: &mut dyn Visit) {}
}

/// A value recorded through its `Display` form (`%value` in the macros).
#[derive(Clone)]
pub struct DisplayValue<T>(T);

/// Records `value` through its `Display` form.
pub const fn display<T: fmt::Display>(value: T) -> DisplayValue<T> {
    DisplayValue(value)
}

impl<T: fmt::Display> fmt::Debug for DisplayValue<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: fmt::Display> fmt::Display for DisplayValue<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: fmt::Display> Value for DisplayValue<T> {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        visitor.record_debug(field, self);
    }
}

/// A value recorded through its `Debug` form (`?value` in the macros).
#[derive(Clone)]
pub struct DebugValue<T>(T);

/// Records `value` through its `Debug` form.
pub const fn debug<T: fmt::Debug>(value: T) -> DebugValue<T> {
    DebugValue(value)
}

impl<T: fmt::Debug> fmt::Debug for DebugValue<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: fmt::Debug> Value for DebugValue<T> {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        visitor.record_debug(field, &self.0);
    }
}

/// Named values: an event's fields, a span's fields when it is created, or a later record.
pub trait Fields {
    /// Tells `visitor` every value present, in declaration order.
    fn record(&self, visitor: &mut dyn Visit);
}

/// Field names paired with their values, as the macros build them.
pub struct ValueSet<'a> {
    names: &'a [&'static str],
    values: &'a [&'a dyn Value],
}

impl<'a> ValueSet<'a> {
    /// `names[i]` holds `values[i]`; extra names hold nothing.
    #[must_use]
    pub const fn new(names: &'a [&'static str], values: &'a [&'a dyn Value]) -> Self {
        Self { names, values }
    }
}

impl Fields for ValueSet<'_> {
    fn record(&self, visitor: &mut dyn Visit) {
        for (name, value) in self.names.iter().zip(self.values) {
            value.record(&Field::new(name), visitor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Kinds(Vec<String>);

    impl Visit for Kinds {
        fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
            self.0.push(format!("{field}:debug:{value:?}"));
        }
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.push(format!("{field}:str:{value}"));
        }
        fn record_u64(&mut self, field: &Field, value: u64) {
            self.0.push(format!("{field}:u64:{value}"));
        }
        fn record_i64(&mut self, field: &Field, value: i64) {
            self.0.push(format!("{field}:i64:{value}"));
        }
    }

    #[test]
    fn values_report_their_kind() {
        let owned = String::from("s");
        let values: [&dyn Value; 7] = [
            &5_usize,
            &-2_i8,
            &owned,
            &display("d"),
            &debug("g"),
            &None::<u8>,
            &NonZeroU8::new(3).unwrap(),
        ];
        let mut kinds = Kinds::default();
        ValueSet::new(&["a", "b", "c", "d", "e", "f", "g"], &values).record(&mut kinds);
        assert_eq!(
            kinds.0,
            [
                "a:u64:5",
                "b:i64:-2",
                "c:str:s",
                "d:debug:d",
                "e:debug:\"g\"",
                "g:u64:3"
            ]
        );
        let mut bytes = Kinds::default();
        b"\x0a\xff"[..].record(&Field::new("b"), &mut bytes);
        assert_eq!(bytes.0, ["b:debug:[0a ff]"]);
    }
}
