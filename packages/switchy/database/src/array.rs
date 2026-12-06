//! Portable array values.
//!
//! [`DatabaseArray`] is a one-dimensional array of typed, non-NULL elements.
//! It is stored as a native array on `PostgreSQL` (`INTEGER[]`, `TEXT[]`, ...)
//! and as JSON text (for example `[1,2,3]` or `["a","b"]`) on every other
//! backend.
//!
//! The JSON form is opaque to those databases: only `PostgreSQL` can index
//! array columns or filter on their elements. Elsewhere the array is read
//! and written as a whole.
//!
//! Floating point arrays store `NaN` and the infinities, which JSON has no
//! numbers for, as the strings `"NaN"`, `"Infinity"` and `"-Infinity"`.

use std::fmt::Write as _;

use crate::{DatabaseValue, TryFromError};

/// A one-dimensional array of typed, non-NULL elements.
///
/// See the [module documentation](self) for how each backend stores it.
#[derive(Debug, Clone, PartialEq)]
pub enum DatabaseArray {
    /// Booleans (`BOOLEAN[]`)
    Bool(Vec<bool>),
    /// 16-bit integers (`SMALLINT[]`)
    Int16(Vec<i16>),
    /// 32-bit integers (`INTEGER[]`)
    Int32(Vec<i32>),
    /// 64-bit integers (`BIGINT[]`)
    Int64(Vec<i64>),
    /// 32-bit floating point numbers (`REAL[]`)
    Real32(Vec<f32>),
    /// 64-bit floating point numbers (`DOUBLE PRECISION[]`)
    Real64(Vec<f64>),
    /// Strings (`TEXT[]`)
    String(Vec<String>),
}

/// The element type of a [`DatabaseArray`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayElementType {
    /// `bool`
    Bool,
    /// `i16`
    Int16,
    /// `i32`
    Int32,
    /// `i64`
    Int64,
    /// `f32`
    Real32,
    /// `f64`
    Real64,
    /// `String`
    String,
}

impl ArrayElementType {
    /// The element type used to store arrays of the schema type `data_type`
    /// (the `T` of [`DataType::Array(T)`](crate::schema::DataType::Array)).
    ///
    /// Returns `None` for element types without a portable array form.
    #[cfg(feature = "schema")]
    #[must_use]
    pub const fn from_data_type(data_type: &crate::schema::DataType) -> Option<Self> {
        use crate::schema::DataType;

        Some(match data_type {
            DataType::Bool => Self::Bool,
            DataType::TinyInt | DataType::SmallInt | DataType::TinyIntUnsigned => Self::Int16,
            DataType::Int | DataType::SmallIntUnsigned | DataType::Serial => Self::Int32,
            DataType::BigInt
            | DataType::IntUnsigned
            | DataType::BigIntUnsigned
            | DataType::BigSerial => Self::Int64,
            DataType::Real => Self::Real32,
            DataType::Double => Self::Real64,
            DataType::Text | DataType::VarChar(_) | DataType::Char(_) => Self::String,
            _ => return None,
        })
    }
}

impl DatabaseArray {
    /// The type of this array's elements.
    #[must_use]
    pub const fn element_type(&self) -> ArrayElementType {
        match self {
            Self::Bool(_) => ArrayElementType::Bool,
            Self::Int16(_) => ArrayElementType::Int16,
            Self::Int32(_) => ArrayElementType::Int32,
            Self::Int64(_) => ArrayElementType::Int64,
            Self::Real32(_) => ArrayElementType::Real32,
            Self::Real64(_) => ArrayElementType::Real64,
            Self::String(_) => ArrayElementType::String,
        }
    }

    /// The number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        match self {
            Self::Bool(values) => values.len(),
            Self::Int16(values) => values.len(),
            Self::Int32(values) => values.len(),
            Self::Int64(values) => values.len(),
            Self::Real32(values) => values.len(),
            Self::Real64(values) => values.len(),
            Self::String(values) => values.len(),
        }
    }

    /// Whether the array has no elements.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The JSON text this array is stored as on backends without native
    /// arrays.
    #[must_use]
    pub fn to_json(&self) -> String {
        fn join<T>(values: &[T], mut write: impl FnMut(&mut String, &T)) -> String {
            let mut out = String::from("[");
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write(&mut out, value);
            }
            out.push(']');
            out
        }
        // `Debug` writes very large and small numbers with an exponent
        fn float(out: &mut String, value: f64, text: impl std::fmt::Debug) {
            if value.is_nan() {
                out.push_str("\"NaN\"");
            } else if value.is_infinite() {
                out.push_str(if value > 0.0 {
                    "\"Infinity\""
                } else {
                    "\"-Infinity\""
                });
            } else {
                write!(out, "{text:?}").unwrap();
            }
        }

        match self {
            Self::Bool(values) => join(values, |out, v| write!(out, "{v}").unwrap()),
            Self::Int16(values) => join(values, |out, v| write!(out, "{v}").unwrap()),
            Self::Int32(values) => join(values, |out, v| write!(out, "{v}").unwrap()),
            Self::Int64(values) => join(values, |out, v| write!(out, "{v}").unwrap()),
            Self::Real32(values) => join(values, |out, v| float(out, f64::from(*v), v)),
            Self::Real64(values) => join(values, |out, v| float(out, *v, v)),
            Self::String(values) => join(values, |out, v| write_json_string(out, v)),
        }
    }

    /// Parse the JSON text written by [`Self::to_json`] as an array of
    /// `element` values.
    ///
    /// # Errors
    ///
    /// * [`TryFromError::CouldNotConvert`] if `text` isn't a JSON array, or
    ///   an element isn't a valid `element` value (wrong JSON type, an
    ///   integer out of range, `null`, ...)
    pub fn from_json(text: &str, element: ArrayElementType) -> Result<Self, TryFromError> {
        fn collect<T>(
            tokens: Vec<JsonScalar>,
            convert: impl Fn(JsonScalar) -> Option<T>,
        ) -> Option<Vec<T>> {
            tokens.into_iter().map(convert).collect()
        }
        fn number<T: std::str::FromStr>(token: JsonScalar) -> Option<T> {
            match token {
                JsonScalar::Number(text) => text.parse().ok(),
                _ => None,
            }
        }
        fn float<T: std::str::FromStr>(token: JsonScalar, nan: T, inf: T, neg_inf: T) -> Option<T> {
            match token {
                JsonScalar::Number(text) => text.parse().ok(),
                JsonScalar::String(text) => match text.as_str() {
                    "NaN" => Some(nan),
                    "Infinity" => Some(inf),
                    "-Infinity" => Some(neg_inf),
                    _ => None,
                },
                JsonScalar::Bool(_) => None,
            }
        }

        let error = || TryFromError::CouldNotConvert(format!("JSON array of {element:?}"));
        let tokens = JsonArrayParser::new(text).parse().ok_or_else(error)?;

        let array = match element {
            ArrayElementType::Bool => collect(tokens, |token| match token {
                JsonScalar::Bool(value) => Some(value),
                _ => None,
            })
            .map(Self::Bool),
            ArrayElementType::Int16 => collect(tokens, number).map(Self::Int16),
            ArrayElementType::Int32 => collect(tokens, number).map(Self::Int32),
            ArrayElementType::Int64 => collect(tokens, number).map(Self::Int64),
            ArrayElementType::Real32 => collect(tokens, |token| {
                float(token, f32::NAN, f32::INFINITY, f32::NEG_INFINITY)
            })
            .map(Self::Real32),
            ArrayElementType::Real64 => collect(tokens, |token| {
                float(token, f64::NAN, f64::INFINITY, f64::NEG_INFINITY)
            })
            .map(Self::Real64),
            ArrayElementType::String => collect(tokens, |token| match token {
                JsonScalar::String(value) => Some(value),
                _ => None,
            })
            .map(Self::String),
        };
        array.ok_or_else(error)
    }

    /// Convert to an array of `element` values.
    ///
    /// Integers widen freely and narrow when every element fits, integers
    /// convert to floating point numbers, `f32` and `f64` convert to each
    /// other, and the other types must match.
    ///
    /// Integers convert to floats the same way the JSON text form parses
    /// them, so an integer array reads as `Vec<f64>` on every backend.
    ///
    /// # Errors
    ///
    /// * [`TryFromError::CouldNotConvert`] if the element types can't be
    ///   converted or an integer doesn't fit
    pub fn convert(self, element: ArrayElementType) -> Result<Self, TryFromError> {
        fn ints<T: TryFrom<i64>>(values: Vec<i64>) -> Option<Vec<T>> {
            values.into_iter().map(|v| T::try_from(v).ok()).collect()
        }

        if self.element_type() == element {
            return Ok(self);
        }
        let error = || TryFromError::CouldNotConvert(format!("array of {element:?}"));
        let integers: Option<Vec<i64>> = match self {
            Self::Int16(values) => Some(values.into_iter().map(i64::from).collect()),
            Self::Int32(values) => Some(values.into_iter().map(i64::from).collect()),
            Self::Int64(values) => Some(values),
            Self::Real32(values) => {
                return match element {
                    ArrayElementType::Real64 => {
                        Ok(Self::Real64(values.into_iter().map(f64::from).collect()))
                    }
                    _ => Err(error()),
                };
            }
            #[allow(clippy::cast_possible_truncation)]
            Self::Real64(values) => {
                return match element {
                    ArrayElementType::Real32 => {
                        Ok(Self::Real32(values.into_iter().map(|v| v as f32).collect()))
                    }
                    _ => Err(error()),
                };
            }
            Self::Bool(_) | Self::String(_) => None,
        };
        let integers = integers.ok_or_else(error)?;
        #[allow(clippy::cast_precision_loss)]
        let converted = match element {
            ArrayElementType::Int16 => ints(integers).map(Self::Int16),
            ArrayElementType::Int32 => ints(integers).map(Self::Int32),
            ArrayElementType::Int64 => Some(Self::Int64(integers)),
            ArrayElementType::Real32 => Some(Self::Real32(
                integers.into_iter().map(|v| v as f32).collect(),
            )),
            ArrayElementType::Real64 => Some(Self::Real64(
                integers.into_iter().map(|v| v as f64).collect(),
            )),
            ArrayElementType::Bool | ArrayElementType::String => None,
        };
        converted.ok_or_else(error)
    }
}

/// Write `value` as a JSON string literal.
fn write_json_string(out: &mut String, value: &str) {
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => write!(out, "\\u{:04x}", u32::from(c)).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A scalar element of a JSON array.
enum JsonScalar {
    Bool(bool),
    /// The number's text, parsed later as the element type
    Number(String),
    String(String),
}

/// Parser for a flat JSON array of scalars (no nested arrays, objects or
/// `null`s).
struct JsonArrayParser<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> JsonArrayParser<'a> {
    const fn new(text: &'a str) -> Self {
        Self { text, at: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn skip_whitespace(&mut self) {
        let rest = self.rest();
        self.at += rest.len() - rest.trim_start_matches([' ', '\t', '\n', '\r']).len();
    }

    fn eat(&mut self, c: char) -> bool {
        self.skip_whitespace();
        if self.rest().starts_with(c) {
            self.at += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn parse(mut self) -> Option<Vec<JsonScalar>> {
        let mut values = Vec::new();
        if !self.eat('[') {
            return None;
        }
        if !self.eat(']') {
            loop {
                values.push(self.scalar()?);
                if self.eat(']') {
                    break;
                }
                if !self.eat(',') {
                    return None;
                }
            }
        }
        self.skip_whitespace();
        self.rest().is_empty().then_some(values)
    }

    fn scalar(&mut self) -> Option<JsonScalar> {
        self.skip_whitespace();
        let rest = self.rest();
        if let Some(after) = rest.strip_prefix("true") {
            self.at = self.text.len() - after.len();
            return Some(JsonScalar::Bool(true));
        }
        if let Some(after) = rest.strip_prefix("false") {
            self.at = self.text.len() - after.len();
            return Some(JsonScalar::Bool(false));
        }
        if rest.starts_with('"') {
            self.at += 1;
            return self.string().map(JsonScalar::String);
        }
        let len = rest
            .find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E'))
            .unwrap_or(rest.len());
        if len == 0 {
            return None;
        }
        self.at += len;
        Some(JsonScalar::Number(rest[..len].to_string()))
    }

    /// The rest of a string literal whose opening quote was consumed.
    fn string(&mut self) -> Option<String> {
        let mut out = String::new();
        let mut chars = self.rest().char_indices();
        loop {
            let (index, c) = chars.next()?;
            match c {
                '"' => {
                    self.at += index + 1;
                    return Some(out);
                }
                '\\' => {
                    let (_, escape) = chars.next()?;
                    out.push(match escape {
                        '"' => '"',
                        '\\' => '\\',
                        '/' => '/',
                        'b' => '\u{8}',
                        'f' => '\u{c}',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'u' => {
                            let high = hex4(&mut chars)?;
                            if (0xD800..0xDC00).contains(&high) {
                                if chars.next()?.1 != '\\' || chars.next()?.1 != 'u' {
                                    return None;
                                }
                                let low = hex4(&mut chars)?;
                                if !(0xDC00..0xE000).contains(&low) {
                                    return None;
                                }
                                char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00))?
                            } else {
                                char::from_u32(high)?
                            }
                        }
                        _ => return None,
                    });
                }
                c if u32::from(c) < 0x20 => return None,
                c => out.push(c),
            }
        }
    }
}

/// Four hex digits of a `\u` escape.
fn hex4(chars: &mut std::str::CharIndices<'_>) -> Option<u32> {
    (0..4).try_fold(0, |acc, _| Some(acc * 16 + chars.next()?.1.to_digit(16)?))
}

impl From<DatabaseArray> for DatabaseValue {
    fn from(value: DatabaseArray) -> Self {
        Self::Array(value)
    }
}

macro_rules! array_conversions {
    ($($element:ty => $variant:ident),* $(,)?) => {
        $(
            impl From<Vec<$element>> for DatabaseArray {
                fn from(values: Vec<$element>) -> Self {
                    Self::$variant(values)
                }
            }

            impl From<Vec<$element>> for DatabaseValue {
                fn from(values: Vec<$element>) -> Self {
                    Self::Array(DatabaseArray::$variant(values))
                }
            }

            impl TryFrom<DatabaseArray> for Vec<$element> {
                type Error = TryFromError;

                /// See [`DatabaseArray::convert`] for the conversions between
                /// element types.
                fn try_from(array: DatabaseArray) -> Result<Self, Self::Error> {
                    match array.convert(ArrayElementType::$variant)? {
                        DatabaseArray::$variant(values) => Ok(values),
                        _ => unreachable!("convert returns the requested element type"),
                    }
                }
            }

            impl TryFrom<DatabaseValue> for Vec<$element> {
                type Error = TryFromError;

                /// Accepts a native array value and the JSON text that
                /// backends without native arrays store.
                fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
                    DatabaseArray::try_from_value(value, ArrayElementType::$variant)?.try_into()
                }
            }
        )*
    };
}

array_conversions! {
    bool => Bool,
    i16 => Int16,
    i32 => Int32,
    i64 => Int64,
    f32 => Real32,
    f64 => Real64,
    String => String,
}

impl From<Vec<&str>> for DatabaseValue {
    fn from(values: Vec<&str>) -> Self {
        Self::Array(DatabaseArray::String(
            values.into_iter().map(ToString::to_string).collect(),
        ))
    }
}

impl DatabaseArray {
    /// Read an array of `element` values from a column value: a native
    /// array, or the JSON text backends without native arrays store.
    ///
    /// # Errors
    ///
    /// * [`TryFromError::CouldNotConvert`] if `value` is neither, or its
    ///   elements can't be converted to `element`
    pub fn try_from_value(
        value: DatabaseValue,
        element: ArrayElementType,
    ) -> Result<Self, TryFromError> {
        match value {
            DatabaseValue::Array(array) | DatabaseValue::ArrayOpt(Some(array)) => {
                array.convert(element)
            }
            DatabaseValue::String(text) | DatabaseValue::StringOpt(Some(text)) => {
                Self::from_json(&text, element)
            }
            #[cfg(feature = "json")]
            DatabaseValue::Json(json) | DatabaseValue::JsonOpt(Some(json)) => {
                Self::from_json(&json.to_string(), element)
            }
            _ => Err(TryFromError::CouldNotConvert(format!(
                "array of {element:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trips() {
        let arrays = [
            DatabaseArray::Bool(vec![true, false]),
            DatabaseArray::Int16(vec![i16::MIN, 0, i16::MAX]),
            DatabaseArray::Int32(vec![i32::MIN, -1, i32::MAX]),
            DatabaseArray::Int64(vec![i64::MIN, i64::MAX]),
            DatabaseArray::Real32(vec![0.1, -2.5, f32::MAX, f32::MIN_POSITIVE]),
            DatabaseArray::Real64(vec![0.1, 1e300, -0.0, f64::INFINITY, f64::NEG_INFINITY]),
            DatabaseArray::String(vec![
                String::new(),
                "plain".to_string(),
                "quote \" backslash \\ comma , brace { } bracket [ ]".to_string(),
                "line\nbreak\ttab\r\u{1}".to_string(),
                "NULL".to_string(),
                "unicode é 漢字 🎵".to_string(),
            ]),
            DatabaseArray::Int32(vec![]),
            DatabaseArray::String(vec![]),
        ];
        for array in arrays {
            let json = array.to_json();
            let parsed = DatabaseArray::from_json(&json, array.element_type()).unwrap();
            assert_eq!(parsed, array, "{json}");
        }
    }

    #[test]
    fn nan_round_trips_as_a_string() {
        let json = DatabaseArray::Real64(vec![f64::NAN]).to_json();
        assert_eq!(json, r#"["NaN"]"#);
        let DatabaseArray::Real64(values) =
            DatabaseArray::from_json(&json, ArrayElementType::Real64).unwrap()
        else {
            panic!("wrong element type");
        };
        assert!(values[0].is_nan());
    }

    #[test]
    fn json_output_is_standard() {
        assert_eq!(DatabaseArray::Int32(vec![1, 2, 3]).to_json(), "[1,2,3]");
        assert_eq!(DatabaseArray::Bool(vec![]).to_json(), "[]");
        assert_eq!(
            DatabaseArray::Real64(vec![1e300, 3.0, -0.5]).to_json(),
            "[1e300,3.0,-0.5]"
        );
        assert_eq!(
            DatabaseArray::String(vec!["a\"b".to_string(), "\u{1f}".to_string()]).to_json(),
            r#"["a\"b","\u001f"]"#
        );
    }

    #[test]
    fn parses_whitespace_and_escapes_written_by_others() {
        let parsed = DatabaseArray::from_json(
            " [ \"\\u00e9\\/\\ud83c\\udfb5\" , \"x\" ] ",
            ArrayElementType::String,
        )
        .unwrap();
        assert_eq!(
            parsed,
            DatabaseArray::String(vec!["é/🎵".to_string(), "x".to_string()])
        );
    }

    #[test]
    fn rejects_malformed_or_mistyped_json() {
        for (text, element) in [
            ("", ArrayElementType::Int32),
            ("[1,2", ArrayElementType::Int32),
            ("[1,]", ArrayElementType::Int32),
            ("[1] x", ArrayElementType::Int32),
            ("[null]", ArrayElementType::Int32),
            ("[1.5]", ArrayElementType::Int32),
            ("[70000]", ArrayElementType::Int16),
            ("[\"1\"]", ArrayElementType::Int64),
            ("[1]", ArrayElementType::String),
            ("[1]", ArrayElementType::Bool),
            ("[\"unterminated]", ArrayElementType::String),
            ("[\"\\ud83c\"]", ArrayElementType::String),
            ("[[1]]", ArrayElementType::Int32),
        ] {
            assert!(
                DatabaseArray::from_json(text, element).is_err(),
                "{text} as {element:?}"
            );
        }
    }

    #[test]
    fn vec_conversions_accept_native_and_json_values() {
        assert_eq!(
            Vec::<i64>::try_from(DatabaseValue::from(vec![1i32, 2])).unwrap(),
            vec![1, 2]
        );
        assert_eq!(
            Vec::<i16>::try_from(DatabaseValue::Array(DatabaseArray::Int64(vec![7]))).unwrap(),
            vec![7]
        );
        assert!(
            Vec::<i16>::try_from(DatabaseValue::Array(DatabaseArray::Int64(vec![1 << 20])))
                .is_err()
        );
        assert_eq!(
            Vec::<String>::try_from(DatabaseValue::String(r#"["a","b"]"#.to_string())).unwrap(),
            vec!["a", "b"]
        );
        assert_eq!(
            Vec::<f64>::try_from(DatabaseValue::ArrayOpt(Some(DatabaseArray::Real32(vec![
                0.5
            ]))))
            .unwrap(),
            vec![0.5]
        );
        // The native form converts like the JSON text form parses
        assert_eq!(
            Vec::<f64>::try_from(DatabaseValue::from(vec![1i32, -2])).unwrap(),
            vec![1.0, -2.0]
        );
        assert_eq!(
            Vec::<f64>::try_from(DatabaseValue::String("[1,-2]".to_string())).unwrap(),
            vec![1.0, -2.0]
        );
        assert!(Vec::<i32>::try_from(DatabaseValue::from(vec![1.0f64])).is_err());
        assert!(Vec::<bool>::try_from(DatabaseValue::Null).is_err());
        assert!(Vec::<String>::try_from(DatabaseValue::from(vec![1i32])).is_err());
    }
}
