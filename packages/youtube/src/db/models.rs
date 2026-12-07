//! The `youtube_config` row model.

use std::str::FromStr;

use moosicbox_json_utils::{ParseError, ToValueType, database::ToValue as _};
use moosicbox_youtube_models::{auth::OAuthTokens, config::YoutubeConfigLayer};
use serde::de::DeserializeOwned;
use switchy_database::Row;

/// A profile's stored `YouTube` config (empty by default: nothing stored).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YoutubeConfigRow {
    /// The profile's settings layer: `NULL` columns are unset fields
    pub settings: YoutubeConfigLayer,
    /// OAuth tokens, when signed in with the device flow
    pub oauth: Option<OAuthTokens>,
    /// The `InnerTube` `visitorData` id anonymous requests carry
    pub visitor_data: Option<String>,
}

/// Parses an optional text column with `FromStr`. The error names the column,
/// never the value, which may be a secret.
fn parsed<T: FromStr>(row: &Row, column: &str) -> Result<Option<T>, ParseError> {
    row.to_value::<Option<String>>(column)?
        .map(|value| {
            value
                .parse()
                .map_err(|_| ParseError::Parse(format!("youtube_config.{column}")))
        })
        .transpose()
}

/// Parses an optional JSON text column. The error names the column, never the
/// value.
fn json<T: DeserializeOwned>(row: &Row, column: &str) -> Result<Option<T>, ParseError> {
    row.to_value::<Option<String>>(column)?
        .map(|value| {
            serde_json::from_str(&value)
                .map_err(|_| ParseError::Parse(format!("youtube_config.{column}")))
        })
        .transpose()
}

impl ToValueType<YoutubeConfigRow> for &Row {
    fn to_value_type(self) -> Result<YoutubeConfigRow, ParseError> {
        let settings = YoutubeConfigLayer {
            auth_mode: parsed(self, "auth_mode")?,
            cookies: json(self, "cookies")?,
            po_token: parsed(self, "po_token")?,
            preferred_audio_format: parsed(self, "preferred_audio_format")?,
            ytdlp: json(self, "ytdlp_provisioning")?,
            extract_timeout_secs: self.to_value("extract_timeout_secs")?,
            max_concurrent_extractions: self.to_value("max_concurrent_extractions")?,
            player_clients: json(self, "player_clients")?,
            min_request_interval_ms: self.to_value("min_request_interval_ms")?,
            max_retries: self.to_value("max_retries")?,
        };

        let oauth = self
            .to_value::<Option<String>>("oauth_access_token")?
            .map(|access_token| -> Result<_, ParseError> {
                Ok(OAuthTokens {
                    access_token,
                    refresh_token: self.to_value("oauth_refresh_token")?,
                    token_type: self
                        .to_value::<Option<String>>("oauth_token_type")?
                        .unwrap_or_else(|| "Bearer".to_string()),
                    expires_at: self.to_value("oauth_expires_at")?,
                })
            })
            .transpose()?;

        Ok(YoutubeConfigRow {
            settings,
            oauth,
            visitor_data: self.to_value("visitor_data")?,
        })
    }
}
