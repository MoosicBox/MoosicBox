//! The `youtube_config` table: a profile's `YouTube` settings (the database
//! [`YoutubeConfigLayer`]), OAuth tokens, and `InnerTube` `visitorData`.
//!
//! The table holds at most one row. Each settings column is `NULL` when the
//! profile doesn't set that field, so lower layers (environment, config file,
//! defaults) show through.
//!
//! Cookie jars are stored as written in this phase; spec/youtube Phase 6
//! encrypts them at rest.

use moosicbox_json_utils::ToValueType;
use moosicbox_youtube_models::{
    auth::{AuthMode, OAuthTokens},
    config::{PreferredAudioFormat, YoutubeConfigLayer},
};
use switchy_database::{
    DatabaseError, DatabaseValue, profiles::LibraryDatabase, query::FilterableQuery as _,
};
use thiserror::Error;

/// The `youtube_config` row model and its conversions.
pub mod models;

pub use models::YoutubeConfigRow;

/// The table's name.
pub const TABLE: &str = "youtube_config";

/// The id of the table's only row.
const ROW_ID: i64 = 1;

/// Why the stored `YouTube` config couldn't be read.
#[derive(Debug, Error)]
pub enum GetYoutubeConfigError {
    /// The database query failed
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// A stored value doesn't parse
    #[error(transparent)]
    Parse(#[from] moosicbox_json_utils::ParseError),
}

/// Why the `YouTube` config couldn't be saved.
#[derive(Debug, Error)]
pub enum SaveYoutubeConfigError {
    /// The database query failed
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// A setting couldn't be serialized for its JSON column
    #[error(transparent)]
    Serialize(#[from] serde_json::Error),
    /// A number is too large for its `BIGINT` column
    #[error("youtube_config.{column} is too large to store: {value}")]
    OutOfRange {
        /// The column
        column: &'static str,
        /// The value
        value: u64,
    },
}

/// Converts an optional unsigned setting for its signed `BIGINT` column.
fn bigint(column: &'static str, value: Option<u64>) -> Result<Option<i64>, SaveYoutubeConfigError> {
    value
        .map(|value| {
            i64::try_from(value).map_err(|_| SaveYoutubeConfigError::OutOfRange { column, value })
        })
        .transpose()
}

/// Reads the profile's stored `YouTube` config, or `None` when nothing has been
/// saved.
///
/// # Errors
///
/// * If the database query fails
/// * If a stored value doesn't parse
pub async fn get_youtube_config(
    db: &LibraryDatabase,
) -> Result<Option<YoutubeConfigRow>, GetYoutubeConfigError> {
    let rows = db
        .select(TABLE)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(rows.first().map(ToValueType::to_value_type).transpose()?)
}

/// Reads the profile's settings layer: empty when nothing has been saved.
///
/// # Errors
///
/// * If the database query fails
/// * If a stored value doesn't parse
pub async fn get_youtube_settings(
    db: &LibraryDatabase,
) -> Result<YoutubeConfigLayer, GetYoutubeConfigError> {
    Ok(get_youtube_config(db)
        .await?
        .map(|row| row.settings)
        .unwrap_or_default())
}

/// Replaces the profile's settings with `settings`. Fields it leaves unset
/// are cleared, so lower layers show through. OAuth tokens and `visitorData`
/// are kept.
///
/// # Errors
///
/// * If the database query fails
/// * If a setting can't be serialized for its JSON column
/// * If `extract_timeout_secs` or `min_request_interval_ms` is above
///   `i64::MAX`, more than the column holds
pub async fn save_youtube_settings(
    db: &LibraryDatabase,
    settings: &YoutubeConfigLayer,
) -> Result<(), SaveYoutubeConfigError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("auth_mode", settings.auth_mode.map(AuthMode::as_str))
        .value(
            "cookies",
            settings
                .cookies
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .value(
            "po_token",
            settings.po_token.as_ref().map(ToString::to_string),
        )
        .value(
            "preferred_audio_format",
            settings
                .preferred_audio_format
                .map(PreferredAudioFormat::as_str),
        )
        .value(
            "ytdlp_provisioning",
            settings
                .ytdlp
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .value(
            "extract_timeout_secs",
            bigint("extract_timeout_secs", settings.extract_timeout_secs)?,
        )
        .value(
            "max_concurrent_extractions",
            settings.max_concurrent_extractions,
        )
        .value(
            "player_clients",
            settings
                .player_clients
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .value(
            "min_request_interval_ms",
            bigint("min_request_interval_ms", settings.min_request_interval_ms)?,
        )
        .value("max_retries", settings.max_retries)
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Stores the `InnerTube` `visitorData` id, or clears it with `None`.
///
/// # Errors
///
/// * If the database query fails
pub async fn save_youtube_visitor_data(
    db: &LibraryDatabase,
    visitor_data: Option<&str>,
) -> Result<(), DatabaseError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("visitor_data", visitor_data)
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Stores OAuth tokens, or clears them with `None`.
///
/// # Errors
///
/// * If the database query fails
pub async fn save_youtube_oauth_tokens(
    db: &LibraryDatabase,
    tokens: Option<&OAuthTokens>,
) -> Result<(), DatabaseError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value(
            "oauth_access_token",
            tokens.map(|tokens| tokens.access_token.as_str()),
        )
        .value(
            "oauth_refresh_token",
            tokens.and_then(|tokens| tokens.refresh_token.as_deref()),
        )
        .value(
            "oauth_token_type",
            tokens.map(|tokens| tokens.token_type.as_str()),
        )
        .value(
            "oauth_expires_at",
            tokens
                .and_then(|tokens| tokens.expires_at)
                .map(|expires_at| i64::try_from(expires_at).unwrap_or(i64::MAX)),
        )
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Signs out: clears the stored auth mode, cookies, and OAuth tokens. Other
/// settings and `visitorData` are kept.
///
/// # Errors
///
/// * If the database query fails
pub async fn clear_youtube_credentials(db: &LibraryDatabase) -> Result<(), DatabaseError> {
    db.update(TABLE)
        .value("auth_mode", DatabaseValue::Null)
        .value("cookies", DatabaseValue::Null)
        .value("oauth_access_token", DatabaseValue::Null)
        .value("oauth_refresh_token", DatabaseValue::Null)
        .value("oauth_token_type", DatabaseValue::Null)
        .value("oauth_expires_at", DatabaseValue::Null)
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::Arc, time::Duration};

    use moosicbox_youtube_models::{
        auth::{BrowserCookies, CookieSource, PoTokenConfig},
        ytdlp::{ReleaseChannel, YtDlpProvisioning},
    };
    use pretty_assertions::assert_eq;

    use super::*;

    async fn library_db() -> LibraryDatabase {
        let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library(&*database).await.unwrap();
        Arc::new(database).into()
    }

    fn full_settings() -> YoutubeConfigLayer {
        YoutubeConfigLayer {
            auth_mode: Some(AuthMode::Cookies),
            cookies: Some(CookieSource::Netscape {
                contents:
                    "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tx\n"
                        .to_string(),
            }),
            po_token: Some(PoTokenConfig::ProviderUrl(
                "http://127.0.0.1:4416/".parse().unwrap(),
            )),
            preferred_audio_format: Some(PreferredAudioFormat::Opus),
            ytdlp: Some(YtDlpProvisioning::Managed {
                channel: ReleaseChannel::Nightly,
                auto_update: false,
                update_interval: Duration::from_secs(7200),
            }),
            extract_timeout_secs: Some(45),
            max_concurrent_extractions: Some(3),
            player_clients: Some(vec!["tv".to_string(), "web_safari".to_string()]),
            min_request_interval_ms: Some(250),
            max_retries: Some(4),
        }
    }

    fn tokens() -> OAuthTokens {
        OAuthTokens {
            access_token: "access".to_string(),
            refresh_token: Some("refresh".to_string()),
            token_type: "Bearer".to_string(),
            expires_at: Some(1_800_000_000),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn nothing_is_stored_on_a_fresh_profile() {
        let db = library_db().await;

        assert_eq!(get_youtube_config(&db).await.unwrap(), None);
        assert!(get_youtube_settings(&db).await.unwrap().is_empty());

        // Signing out with nothing stored is fine and stores nothing
        clear_youtube_credentials(&db).await.unwrap();
        assert_eq!(get_youtube_config(&db).await.unwrap(), None);
    }

    #[test_log::test(switchy_async::test)]
    async fn settings_round_trip() {
        let db = library_db().await;

        save_youtube_settings(&db, &full_settings()).await.unwrap();

        let row = get_youtube_config(&db).await.unwrap().unwrap();
        assert_eq!(row.settings, full_settings());
        assert_eq!(row.oauth, None);
        assert_eq!(row.visitor_data, None);

        // The other cookie sources and provisioning kinds round-trip too
        for (cookies, ytdlp) in [
            (
                CookieSource::File {
                    path: PathBuf::from("/srv/cookies.txt"),
                },
                YtDlpProvisioning::Path {
                    path: PathBuf::from("/opt/yt-dlp"),
                },
            ),
            (
                CookieSource::Browser {
                    browser: "chrome+gnomekeyring:Profile 1"
                        .parse::<BrowserCookies>()
                        .unwrap(),
                },
                YtDlpProvisioning::System,
            ),
        ] {
            let settings = YoutubeConfigLayer {
                cookies: Some(cookies),
                ytdlp: Some(ytdlp),
                po_token: Some(PoTokenConfig::Static("token".to_string())),
                ..Default::default()
            };
            save_youtube_settings(&db, &settings).await.unwrap();
            assert_eq!(get_youtube_settings(&db).await.unwrap(), settings);
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn saving_settings_replaces_them_and_keeps_tokens_and_visitor_data() {
        let db = library_db().await;
        save_youtube_settings(&db, &full_settings()).await.unwrap();
        save_youtube_oauth_tokens(&db, Some(&tokens()))
            .await
            .unwrap();
        save_youtube_visitor_data(&db, Some("Cgt2aXNpdG9y"))
            .await
            .unwrap();

        let fewer = YoutubeConfigLayer {
            max_retries: Some(1),
            ..Default::default()
        };
        save_youtube_settings(&db, &fewer).await.unwrap();

        let row = get_youtube_config(&db).await.unwrap().unwrap();
        assert_eq!(row.settings, fewer, "unset fields are cleared");
        assert_eq!(row.oauth, Some(tokens()));
        assert_eq!(row.visitor_data.as_deref(), Some("Cgt2aXNpdG9y"));

        // Still one row
        assert_eq!(db.select(TABLE).execute(&*db).await.unwrap().len(), 1);
    }

    #[test_log::test(switchy_async::test)]
    async fn tokens_and_visitor_data_are_stored_and_cleared() {
        let db = library_db().await;

        // Either can be the first thing stored
        save_youtube_visitor_data(&db, Some("visitor"))
            .await
            .unwrap();
        let row = get_youtube_config(&db).await.unwrap().unwrap();
        assert_eq!(row.visitor_data.as_deref(), Some("visitor"));
        assert!(row.settings.is_empty());
        assert_eq!(row.oauth, None);

        save_youtube_oauth_tokens(&db, Some(&tokens()))
            .await
            .unwrap();
        assert_eq!(
            get_youtube_config(&db).await.unwrap().unwrap().oauth,
            Some(tokens())
        );

        let without_refresh = OAuthTokens {
            refresh_token: None,
            expires_at: None,
            ..tokens()
        };
        save_youtube_oauth_tokens(&db, Some(&without_refresh))
            .await
            .unwrap();
        assert_eq!(
            get_youtube_config(&db).await.unwrap().unwrap().oauth,
            Some(without_refresh)
        );

        save_youtube_oauth_tokens(&db, None).await.unwrap();
        save_youtube_visitor_data(&db, None).await.unwrap();
        let row = get_youtube_config(&db).await.unwrap().unwrap();
        assert_eq!(row.oauth, None);
        assert_eq!(row.visitor_data, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn signing_out_clears_credentials_only() {
        let db = library_db().await;
        save_youtube_settings(&db, &full_settings()).await.unwrap();
        save_youtube_oauth_tokens(&db, Some(&tokens()))
            .await
            .unwrap();
        save_youtube_visitor_data(&db, Some("visitor"))
            .await
            .unwrap();

        clear_youtube_credentials(&db).await.unwrap();

        let row = get_youtube_config(&db).await.unwrap().unwrap();
        assert_eq!(
            row.settings,
            YoutubeConfigLayer {
                auth_mode: None,
                cookies: None,
                ..full_settings()
            }
        );
        assert_eq!(row.oauth, None);
        assert_eq!(row.visitor_data.as_deref(), Some("visitor"));
    }

    #[test_log::test(switchy_async::test)]
    async fn malformed_stored_values_are_errors() {
        for (column, value) in [
            ("auth_mode", "PASSWORD"),
            ("cookies", "{\"type\":\"JAR\"}"),
            ("cookies", "not json"),
            ("po_token", "secret"),
            ("preferred_audio_format", "FLAC"),
            ("ytdlp_provisioning", "{\"type\":\"PATH\"}"),
            ("player_clients", "\"tv\""),
        ] {
            let db = library_db().await;
            save_youtube_settings(&db, &YoutubeConfigLayer::default())
                .await
                .unwrap();
            db.update(TABLE)
                .value(column, value)
                .execute(&*db)
                .await
                .unwrap();

            let error = get_youtube_config(&db).await.unwrap_err();
            assert!(
                matches!(error, GetYoutubeConfigError::Parse(_)),
                "{column} = {value}: {error:?}"
            );
            assert!(!error.to_string().contains("secret"), "{error}");
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn numbers_too_large_for_their_column_are_rejected_before_saving() {
        let db = library_db().await;
        save_youtube_settings(&db, &full_settings()).await.unwrap();

        for (settings, expected) in [
            (
                YoutubeConfigLayer {
                    extract_timeout_secs: Some(u64::MAX),
                    ..Default::default()
                },
                "extract_timeout_secs",
            ),
            (
                YoutubeConfigLayer {
                    min_request_interval_ms: Some(1 << 63),
                    ..Default::default()
                },
                "min_request_interval_ms",
            ),
        ] {
            assert!(matches!(
                save_youtube_settings(&db, &settings).await,
                Err(SaveYoutubeConfigError::OutOfRange { column, .. }) if column == expected
            ));
            // Nothing was written
            assert_eq!(get_youtube_settings(&db).await.unwrap(), full_settings());
        }

        // The largest storable values round-trip
        let largest = YoutubeConfigLayer {
            extract_timeout_secs: Some(i64::MAX.unsigned_abs()),
            min_request_interval_ms: Some(i64::MAX.unsigned_abs()),
            ..Default::default()
        };
        save_youtube_settings(&db, &largest).await.unwrap();
        assert_eq!(get_youtube_settings(&db).await.unwrap(), largest);
    }

    #[test_log::test(switchy_async::test)]
    async fn a_missing_table_is_a_database_error() {
        let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        let db: LibraryDatabase = Arc::new(database).into();

        assert!(matches!(
            get_youtube_config(&db).await,
            Err(GetYoutubeConfigError::Database(_))
        ));
        assert!(matches!(
            save_youtube_settings(&db, &full_settings()).await,
            Err(SaveYoutubeConfigError::Database(_))
        ));
        assert!(save_youtube_visitor_data(&db, Some("v")).await.is_err());
        assert!(save_youtube_oauth_tokens(&db, None).await.is_err());
        assert!(clear_youtube_credentials(&db).await.is_err());
    }
}
