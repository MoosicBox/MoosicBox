//! The `youtube_config` row model.

use std::str::FromStr;

use moosicbox_json_utils::{ParseError, database::ToValue as _};
use moosicbox_youtube_models::{
    auth::{AccountClient, OAuthTokens},
    config::YoutubeConfigLayer,
    health::AuthHealth,
};
use serde::de::DeserializeOwned;
use switchy_database::Row;

use super::GetYoutubeConfigError;
use crate::secrets::{SecretKey, open};

/// A profile's stored `YouTube` config (empty by default: nothing stored).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YoutubeConfigRow {
    /// The profile's settings layer: `NULL` columns are unset fields
    pub settings: YoutubeConfigLayer,
    /// OAuth tokens, when signed in with the device flow
    pub oauth: Option<OAuthTokens>,
    /// The `InnerTube` `visitorData` id anonymous requests carry
    pub visitor_data: Option<String>,
    /// When the account's library was last synced, in seconds since the
    /// Unix epoch
    pub last_synced_at: Option<u64>,
    /// Whether the sign-in still works
    pub auth_health: AuthHealth,
    /// The `InnerTube` client an OAuth sign-in's account requests work
    /// through, once one has
    pub account_client: Option<AccountClient>,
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
        .map(|value| parse_json(&value, column))
        .transpose()
}

fn parse_json<T: DeserializeOwned>(value: &str, column: &str) -> Result<T, ParseError> {
    serde_json::from_str(value).map_err(|_| ParseError::Parse(format!("youtube_config.{column}")))
}

/// Reads an optional credential column, opening it if it is sealed.
fn credential(
    row: &Row,
    column: &'static str,
    key: Option<&SecretKey>,
) -> Result<Option<String>, GetYoutubeConfigError> {
    Ok(row
        .to_value::<Option<String>>(column)?
        .map(|stored| open(key, column, &stored))
        .transpose()?)
}

impl YoutubeConfigRow {
    /// Reads a `youtube_config` row, opening sealed credentials with `key`.
    ///
    /// # Errors
    ///
    /// * [`GetYoutubeConfigError::Parse`] if a value doesn't parse (the error
    ///   names the column, never the value)
    /// * [`GetYoutubeConfigError::Sealed`] if a sealed credential can't be
    ///   opened: no key, or another key
    pub fn from_row(row: &Row, key: Option<&SecretKey>) -> Result<Self, GetYoutubeConfigError> {
        let settings = YoutubeConfigLayer {
            auth_mode: parsed(row, "auth_mode")?,
            cookies: credential(row, "cookies", key)?
                .map(|cookies| parse_json(&cookies, "cookies"))
                .transpose()?,
            po_token: parsed(row, "po_token")?,
            preferred_audio_format: parsed(row, "preferred_audio_format")?,
            ytdlp: json(row, "ytdlp_provisioning")?,
            extract_timeout_secs: row.to_value("extract_timeout_secs")?,
            max_concurrent_extractions: row.to_value("max_concurrent_extractions")?,
            player_clients: json(row, "player_clients")?,
            min_request_interval_ms: row.to_value("min_request_interval_ms")?,
            max_retries: row.to_value("max_retries")?,
            sync_interval_secs: row.to_value("sync_interval_secs")?,
        };

        let oauth = credential(row, "oauth_access_token", key)?
            .map(|access_token| -> Result<_, GetYoutubeConfigError> {
                Ok(OAuthTokens {
                    access_token,
                    refresh_token: credential(row, "oauth_refresh_token", key)?,
                    token_type: row
                        .to_value::<Option<String>>("oauth_token_type")?
                        .unwrap_or_else(|| "Bearer".to_string()),
                    expires_at: row.to_value("oauth_expires_at")?,
                })
            })
            .transpose()?;

        Ok(Self {
            settings,
            oauth,
            visitor_data: row.to_value("visitor_data")?,
            last_synced_at: row.to_value("last_synced_at")?,
            auth_health: json(row, "auth_health")?.unwrap_or_default(),
            account_client: parsed(row, "account_client")?,
        })
    }
}
