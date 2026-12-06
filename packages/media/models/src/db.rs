//! Conversions from `switchy_database` values.
//!
//! Media kinds, origins, and quality tiers are stored by name (`TRACK`, `API:Tidal`,
//! `HI_RES`); stored items are [`ApiMediaItem`] JSON text.

use moosicbox_json_utils::{MissingValue, ParseError, ToValueType};
use switchy_database::{AsId, DatabaseValue, Row};

use crate::{ApiMediaItem, AudioQualityTier, MediaKind, MediaOrigin, ParseMediaOriginError};

fn string(value: &DatabaseValue, type_name: &str) -> Result<String, ParseError> {
    value
        .as_str()
        .map(ToString::to_string)
        .ok_or_else(|| ParseError::ConvertType(type_name.into()))
}

impl MissingValue<MediaKind> for &Row {}
impl ToValueType<MediaKind> for DatabaseValue {
    /// Reads `TRACK` or `VIDEO`.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a media kind
    fn to_value_type(self) -> Result<MediaKind, ParseError> {
        let value = string(&self, "MediaKind")?;
        value
            .parse()
            .map_err(|_| ParseError::ConvertType(format!("MediaKind: {value}")))
    }
}

impl From<MediaKind> for DatabaseValue {
    fn from(value: MediaKind) -> Self {
        Self::String(value.to_string())
    }
}

impl MissingValue<MediaOrigin> for &Row {}
impl ToValueType<MediaOrigin> for DatabaseValue {
    /// Reads `LOCAL` or `API:<source id>`.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a valid origin
    fn to_value_type(self) -> Result<MediaOrigin, ParseError> {
        string(&self, "MediaOrigin")?
            .parse()
            .map_err(|e: ParseMediaOriginError| ParseError::ConvertType(e.to_string()))
    }
}

impl From<&MediaOrigin> for DatabaseValue {
    fn from(value: &MediaOrigin) -> Self {
        Self::String(value.to_string())
    }
}

impl From<MediaOrigin> for DatabaseValue {
    fn from(value: MediaOrigin) -> Self {
        (&value).into()
    }
}

impl AsId for MediaOrigin {
    fn as_id(&self) -> DatabaseValue {
        self.into()
    }
}

impl MissingValue<AudioQualityTier> for &Row {}
impl ToValueType<AudioQualityTier> for DatabaseValue {
    /// Reads a tier name (`LOW`, `STANDARD`, `LOSSLESS`, `HI_RES`, `HIGHEST`).
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a tier's name
    fn to_value_type(self) -> Result<AudioQualityTier, ParseError> {
        let value = string(&self, "AudioQualityTier")?;
        value
            .parse()
            .map_err(|_| ParseError::ConvertType(format!("AudioQualityTier: {value}")))
    }
}

impl From<AudioQualityTier> for DatabaseValue {
    fn from(value: AudioQualityTier) -> Self {
        Self::String(value.to_string())
    }
}

impl MissingValue<ApiMediaItem> for &Row {}
impl ToValueType<ApiMediaItem> for DatabaseValue {
    /// Reads an item stored as JSON text.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not an [`ApiMediaItem`]'s JSON
    fn to_value_type(self) -> Result<ApiMediaItem, ParseError> {
        serde_json::from_str(&string(&self, "ApiMediaItem")?)
            .map_err(|e| ParseError::Parse(format!("ApiMediaItem: {e}")))
    }
}

impl TryFrom<&ApiMediaItem> for DatabaseValue {
    type Error = serde_json::Error;

    /// The item as JSON text.
    ///
    /// # Errors
    ///
    /// * If the item fails to serialize
    fn try_from(value: &ApiMediaItem) -> Result<Self, Self::Error> {
        Ok(Self::String(serde_json::to_string(value)?))
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_json_utils::database::ToValue as _;
    use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};
    use pretty_assertions::assert_eq;

    use super::*;

    #[test_log::test]
    fn kinds_origins_and_tiers_are_stored_by_name() {
        let source = ApiSource::register("MediaDbSource", "Media Db Source");
        assert_eq!(
            DatabaseValue::from(MediaKind::Video),
            DatabaseValue::String("VIDEO".into())
        );
        assert_eq!(
            ToValueType::<MediaKind>::to_value_type(DatabaseValue::String("TRACK".into())),
            Ok(MediaKind::Track)
        );
        assert_eq!(
            ToValueType::<MediaKind>::to_value_type(DatabaseValue::String("track".into())),
            Err(ParseError::ConvertType("MediaKind: track".into()))
        );
        assert_eq!(
            ToValueType::<MediaKind>::to_value_type(DatabaseValue::Int64(1)),
            Err(ParseError::ConvertType("MediaKind".into()))
        );

        let origin = MediaOrigin::Api(source);
        assert_eq!(
            DatabaseValue::from(&origin),
            DatabaseValue::String("API:MediaDbSource".into())
        );
        assert_eq!(
            origin.as_id(),
            DatabaseValue::String("API:MediaDbSource".into())
        );
        assert_eq!(
            DatabaseValue::from(MediaOrigin::Local),
            DatabaseValue::String("LOCAL".into())
        );
        assert_eq!(
            ToValueType::<MediaOrigin>::to_value_type(DatabaseValue::String(
                "API:MediaDbSource".into()
            )),
            Ok(origin)
        );
        assert_eq!(
            ToValueType::<MediaOrigin>::to_value_type(DatabaseValue::String("API:Nope".into())),
            Err(ParseError::ConvertType(
                "Invalid media origin: 'API:Nope'".into()
            ))
        );
        assert!(ToValueType::<MediaOrigin>::to_value_type(DatabaseValue::Null).is_err());

        assert_eq!(
            DatabaseValue::from(AudioQualityTier::HiRes),
            DatabaseValue::String("HI_RES".into())
        );
        assert_eq!(
            ToValueType::<AudioQualityTier>::to_value_type(DatabaseValue::String("HI_RES".into())),
            Ok(AudioQualityTier::HiRes)
        );
        assert_eq!(
            ToValueType::<AudioQualityTier>::to_value_type(DatabaseValue::String(
                "FLAC_HIGHEST_RES".into()
            )),
            Err(ParseError::ConvertType(
                "AudioQualityTier: FLAC_HIGHEST_RES".into()
            ))
        );
        assert!(ToValueType::<AudioQualityTier>::to_value_type(DatabaseValue::Bool(true)).is_err());
    }

    #[test_log::test]
    fn items_are_stored_as_tagged_json() {
        let item = ApiMediaItem::Track(ApiTrack {
            track_id: Id::Number(3),
            title: "Song".into(),
            api_source: ApiSource::library(),
            ..ApiTrack::default()
        });
        let value = DatabaseValue::try_from(&item).unwrap();
        let DatabaseValue::String(json) = &value else {
            panic!("not text: {value:?}");
        };
        assert!(
            json.starts_with(r#"{"type":"TRACK","trackId":3,"#),
            "{json}"
        );
        assert_eq!(
            ToValueType::<ApiMediaItem>::to_value_type(value.clone()),
            Ok(item.clone())
        );

        // Read from a row column too.
        let row = Row {
            columns: vec![
                ("data".into(), value),
                ("kind".into(), MediaKind::Track.into()),
            ],
        };
        assert_eq!((&row).to_value::<ApiMediaItem>("data"), Ok(item));
        assert_eq!((&row).to_value::<MediaKind>("kind"), Ok(MediaKind::Track));
        assert!((&row).to_value::<MediaKind>("missing").is_err());
        assert_eq!((&row).to_value::<Option<MediaOrigin>>("missing"), Ok(None));

        // An untagged legacy track is not an item.
        let legacy = DatabaseValue::String(r#"{"trackId":3}"#.into());
        let error = ToValueType::<ApiMediaItem>::to_value_type(legacy).unwrap_err();
        assert!(
            matches!(&error, ParseError::Parse(e) if e.starts_with("ApiMediaItem:")),
            "{error}"
        );
        assert_eq!(
            ToValueType::<ApiMediaItem>::to_value_type(DatabaseValue::Null),
            Err(ParseError::ConvertType("ApiMediaItem".into()))
        );
    }
}
