//! An optional [`Duration`] (de)serialized as whole milliseconds, for
//! configuration types (`#[serde(with = "crate::serde_millis")]`).

use std::time::Duration;

use serde::{Deserialize as _, Deserializer, Serializer};

/// `value` as milliseconds (saturating at `u64::MAX`), or none.
#[allow(clippy::ref_option)] // serde's `with` passes the field by reference.
pub fn serialize<S: Serializer>(
    value: &Option<Duration>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(duration) => {
            serializer.serialize_some(&u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        }
        None => serializer.serialize_none(),
    }
}

/// Milliseconds, or none, as a [`Duration`].
pub fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Duration>, D::Error> {
    Ok(Option::<u64>::deserialize(deserializer)?.map(Duration::from_millis))
}
