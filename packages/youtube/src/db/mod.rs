//! The `youtube_config` table: a profile's `YouTube` settings (the database
//! [`YoutubeConfigLayer`]), OAuth tokens, and `InnerTube` `visitorData`.
//!
//! The table holds at most one row. Each settings column is `NULL` when the
//! profile doesn't set that field, so lower layers (environment, config file,
//! defaults) show through.
//!
//! Credentials (the `cookies` column and the OAuth access and refresh tokens)
//! are encrypted at rest with the server's [`SecretKey`] when there is one
//! (see [`crate::secrets`]); every function that reads or writes them takes
//! the key. Without a key they are stored as written.

use std::collections::BTreeSet;

use moosicbox_json_utils::database::ToValue as _;
use moosicbox_youtube_models::{
    auth::{AccountClient, AuthMode, CookieSource, OAuthTokens, PoTokenConfig},
    config::{PreferredAudioFormat, YoutubeConfigLayer},
    health::AuthHealth,
    sync::SyncKind,
};
use switchy_database::{
    DatabaseError, DatabaseValue, profiles::LibraryDatabase, query::FilterableQuery as _,
};
use thiserror::Error;

use crate::secrets::{SealError, SecretKey, is_sealed, seal};

/// The `youtube_config` row model and its conversions.
pub mod models;

pub use models::YoutubeConfigRow;

/// The table's name.
pub const TABLE: &str = "youtube_config";

/// The id of the table's only row.
const ROW_ID: i64 = 1;

/// The columns that hold credentials, sealed when there is a key.
pub const CREDENTIAL_COLUMNS: [&str; 3] = ["cookies", "oauth_access_token", "oauth_refresh_token"];

/// Why the stored `YouTube` config couldn't be read.
#[derive(Debug, Error)]
pub enum GetYoutubeConfigError {
    /// The database query failed
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// A stored value doesn't parse
    #[error(transparent)]
    Parse(#[from] moosicbox_json_utils::ParseError),
    /// A stored credential is encrypted and can't be opened (no key, or
    /// another key)
    #[error(transparent)]
    Sealed(#[from] SealError),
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
    /// A credential couldn't be encrypted
    #[error(transparent)]
    Seal(#[from] SealError),
    /// A stored value couldn't be read back
    #[error(transparent)]
    Parse(#[from] moosicbox_json_utils::ParseError),
}

/// Converts an optional unsigned setting for its signed `BIGINT` column.
fn bigint(column: &'static str, value: Option<u64>) -> Result<Option<i64>, SaveYoutubeConfigError> {
    value
        .map(|value| {
            i64::try_from(value).map_err(|_| SaveYoutubeConfigError::OutOfRange { column, value })
        })
        .transpose()
}

/// The `cookies` column's value: the source as JSON, sealed with `key`.
fn cookies_value(
    key: Option<&SecretKey>,
    cookies: Option<&CookieSource>,
) -> Result<Option<String>, SaveYoutubeConfigError> {
    Ok(cookies
        .map(serde_json::to_string)
        .transpose()?
        .map(|json| seal(key, "cookies", &json))
        .transpose()?)
}

/// Reads the profile's stored `YouTube` config, or `None` when nothing has been
/// saved. Sealed credentials are opened with `key`.
///
/// # Errors
///
/// * If the database query fails
/// * If a stored value doesn't parse
/// * If a stored credential is sealed and `key` doesn't open it
pub async fn get_youtube_config(
    db: &LibraryDatabase,
    key: Option<&SecretKey>,
) -> Result<Option<YoutubeConfigRow>, GetYoutubeConfigError> {
    let rows = db
        .select(TABLE)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    rows.first()
        .map(|row| YoutubeConfigRow::from_row(row, key))
        .transpose()
}

/// Reads the profile's settings layer: empty when nothing has been saved.
///
/// # Errors
///
/// * If the database query fails
/// * If a stored value doesn't parse
/// * If a stored credential is sealed and `key` doesn't open it
pub async fn get_youtube_settings(
    db: &LibraryDatabase,
    key: Option<&SecretKey>,
) -> Result<YoutubeConfigLayer, GetYoutubeConfigError> {
    Ok(get_youtube_config(db, key)
        .await?
        .map(|row| row.settings)
        .unwrap_or_default())
}

/// Reads the stored `InnerTube` `visitorData`, without touching credentials
/// (no key needed).
///
/// # Errors
///
/// * If the database query fails
pub async fn get_youtube_visitor_data(
    db: &LibraryDatabase,
) -> Result<Option<String>, GetYoutubeConfigError> {
    let rows = db
        .select(TABLE)
        .columns(&["visitor_data"])
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(rows
        .first()
        .map(|row| row.to_value::<Option<String>>("visitor_data"))
        .transpose()?
        .flatten())
}

/// Replaces the profile's settings with `settings`, sealing the cookies with
/// `key`. Fields it leaves unset are cleared, so lower layers show through.
/// OAuth tokens and `visitorData` are kept.
///
/// # Errors
///
/// * If the database query fails
/// * If a setting can't be serialized for its JSON column
/// * If `extract_timeout_secs`, `min_request_interval_ms`, or
///   `sync_interval_secs` is above `i64::MAX`, more than the column holds
/// * If the cookies can't be sealed
pub async fn save_youtube_settings(
    db: &LibraryDatabase,
    key: Option<&SecretKey>,
    settings: &YoutubeConfigLayer,
) -> Result<(), SaveYoutubeConfigError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("auth_mode", settings.auth_mode.map(AuthMode::as_str))
        .value("cookies", cookies_value(key, settings.cookies.as_ref())?)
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
        .value(
            "sync_interval_secs",
            bigint("sync_interval_secs", settings.sync_interval_secs)?,
        )
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Stores the profile's auth mode and cookie source (sealed with `key`),
/// leaving every other setting as it is. `None` clears a field.
///
/// # Errors
///
/// * If the database query fails
/// * If the cookies can't be serialized or sealed
pub async fn save_youtube_cookies(
    db: &LibraryDatabase,
    key: Option<&SecretKey>,
    auth_mode: Option<AuthMode>,
    cookies: Option<&CookieSource>,
) -> Result<(), SaveYoutubeConfigError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("auth_mode", auth_mode.map(AuthMode::as_str))
        .value("cookies", cookies_value(key, cookies)?)
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Stores the profile's cookie source (sealed with `key`), leaving the auth
/// mode and every other setting as it is: a jar whose cookies `YouTube`
/// rotated.
///
/// # Errors
///
/// * If the database query fails
/// * If the cookies can't be serialized or sealed
pub async fn save_youtube_rotated_cookies(
    db: &LibraryDatabase,
    key: Option<&SecretKey>,
    cookies: &CookieSource,
) -> Result<(), SaveYoutubeConfigError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("cookies", cookies_value(key, Some(cookies))?)
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Stores whether the profile's sign-in works (`OK` is stored as `NULL`).
///
/// # Errors
///
/// * If the database query fails
/// * If the health can't be serialized
pub async fn save_youtube_auth_health(
    db: &LibraryDatabase,
    health: &AuthHealth,
) -> Result<(), SaveYoutubeConfigError> {
    let value = match health {
        AuthHealth::Ok => None,
        AuthHealth::NeedsReconnect { .. } => Some(serde_json::to_string(health)?),
    };
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("auth_health", value)
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Stores the profile's auth mode (or clears it with `None`), leaving every
/// other setting as it is.
///
/// # Errors
///
/// * If the database query fails
pub async fn save_youtube_auth_mode(
    db: &LibraryDatabase,
    auth_mode: Option<AuthMode>,
) -> Result<(), DatabaseError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("auth_mode", auth_mode.map(AuthMode::as_str))
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Stores the profile's PO-token setting (or clears it with `None`), leaving
/// every other setting as it is.
///
/// # Errors
///
/// * If the database query fails
pub async fn save_youtube_po_token(
    db: &LibraryDatabase,
    po_token: Option<&PoTokenConfig>,
) -> Result<(), DatabaseError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("po_token", po_token.map(ToString::to_string))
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

/// Stores OAuth tokens (sealed with `key`), or clears them with `None`.
///
/// # Errors
///
/// * If the database query fails
/// * If a token can't be sealed
pub async fn save_youtube_oauth_tokens(
    db: &LibraryDatabase,
    key: Option<&SecretKey>,
    tokens: Option<&OAuthTokens>,
) -> Result<(), SaveYoutubeConfigError> {
    let access_token = tokens
        .map(|tokens| seal(key, "oauth_access_token", &tokens.access_token))
        .transpose()?;
    let refresh_token = tokens
        .and_then(|tokens| tokens.refresh_token.as_deref())
        .map(|token| seal(key, "oauth_refresh_token", token))
        .transpose()?;
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("oauth_access_token", access_token)
        .value("oauth_refresh_token", refresh_token)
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

/// Seals the credentials stored before the server had `key`: each plain
/// credential column is rewritten sealed. Answers how many were sealed.
///
/// # Errors
///
/// * If the database query fails
/// * If a stored credential isn't text
/// * If a credential can't be sealed
pub async fn seal_youtube_credentials(
    db: &LibraryDatabase,
    key: &SecretKey,
) -> Result<usize, SaveYoutubeConfigError> {
    let rows = db
        .select(TABLE)
        .columns(&CREDENTIAL_COLUMNS)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;
    let Some(row) = rows.first() else {
        return Ok(0);
    };

    let mut sealed = 0;
    for column in CREDENTIAL_COLUMNS {
        let Some(stored) = row.to_value::<Option<String>>(column)? else {
            continue;
        };
        if is_sealed(&stored) {
            continue;
        }
        db.update(TABLE)
            .value(column, seal(Some(key), column, &stored)?)
            .where_eq("id", ROW_ID)
            .execute(&**db)
            .await?;
        sealed += 1;
    }
    if sealed > 0 {
        log::info!("Encrypted {sealed} stored YouTube credential(s) at rest");
    }

    Ok(sealed)
}

/// The table of what the last account sync brought into the library.
pub const SYNCED_ITEMS_TABLE: &str = "youtube_synced_items";

/// Records when the account's library was last synced (seconds since the
/// Unix epoch).
///
/// # Errors
///
/// * If the database query fails
pub async fn save_youtube_last_synced(
    db: &LibraryDatabase,
    synced_at: u64,
) -> Result<(), DatabaseError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value(
            "last_synced_at",
            i64::try_from(synced_at).unwrap_or(i64::MAX),
        )
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// The `YouTube` ids of the `kind` items the last account sync saw.
///
/// # Errors
///
/// * If the database query fails
pub async fn get_youtube_synced_ids(
    db: &LibraryDatabase,
    kind: SyncKind,
) -> Result<BTreeSet<String>, GetYoutubeConfigError> {
    let rows = db
        .select(SYNCED_ITEMS_TABLE)
        .columns(&["youtube_id"])
        .where_eq("kind", kind.as_str())
        .execute(&**db)
        .await?;

    Ok(rows
        .iter()
        .map(|row| row.to_value::<String>("youtube_id"))
        .collect::<Result<_, _>>()?)
}

/// Replaces the `YouTube` ids of the `kind` items an account sync saw with
/// `ids`, all at once.
///
/// # Errors
///
/// * If the database query fails, in which case the stored ids are kept
pub async fn set_youtube_synced_ids(
    db: &LibraryDatabase,
    kind: SyncKind,
    ids: &BTreeSet<String>,
) -> Result<(), DatabaseError> {
    let tx = db.begin_transaction().await?;
    let result = async {
        tx.delete(SYNCED_ITEMS_TABLE)
            .where_eq("kind", kind.as_str())
            .execute(&*tx)
            .await?;
        for id in ids {
            tx.insert(SYNCED_ITEMS_TABLE)
                .value("kind", kind.as_str())
                .value("youtube_id", id.as_str())
                .execute(&*tx)
                .await?;
        }
        Ok::<_, DatabaseError>(())
    }
    .await;
    match result {
        Ok(()) => tx.commit().await,
        Err(e) => {
            tx.rollback().await?;
            Err(e)
        }
    }
}

/// Forgets what every account sync saw (signing out: another account's
/// sync starts over).
///
/// # Errors
///
/// * If the database query fails
pub async fn clear_youtube_synced_ids(db: &LibraryDatabase) -> Result<(), DatabaseError> {
    db.delete(SYNCED_ITEMS_TABLE).execute(&**db).await?;
    Ok(())
}

/// Stores the `InnerTube` client an OAuth sign-in's account requests work
/// through (or, with `None`, forgets it).
///
/// # Errors
///
/// * If the database query fails
pub async fn save_youtube_account_client(
    db: &LibraryDatabase,
    client: Option<AccountClient>,
) -> Result<(), DatabaseError> {
    db.upsert(TABLE)
        .value("id", ROW_ID)
        .value("account_client", client.map(AccountClient::as_str))
        .value("updated", DatabaseValue::Now)
        .where_eq("id", ROW_ID)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Signs out: clears the stored auth mode, cookies, OAuth tokens, sign-in
/// health, and account client. Other settings and `visitorData` are kept.
/// No key is needed: nothing is read.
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
        .value("auth_health", DatabaseValue::Null)
        .value("account_client", DatabaseValue::Null)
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
        auth::BrowserCookies,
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
            sync_interval_secs: Some(3600),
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

        assert_eq!(get_youtube_config(&db, None).await.unwrap(), None);
        assert!(get_youtube_settings(&db, None).await.unwrap().is_empty());

        // Signing out with nothing stored is fine and stores nothing
        clear_youtube_credentials(&db).await.unwrap();
        assert_eq!(get_youtube_config(&db, None).await.unwrap(), None);
    }

    #[test_log::test(switchy_async::test)]
    async fn settings_round_trip() {
        let db = library_db().await;

        save_youtube_settings(&db, None, &full_settings())
            .await
            .unwrap();

        let row = get_youtube_config(&db, None).await.unwrap().unwrap();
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
            save_youtube_settings(&db, None, &settings).await.unwrap();
            assert_eq!(get_youtube_settings(&db, None).await.unwrap(), settings);
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn the_last_sync_and_what_it_saw_are_stored_per_kind() {
        let db = library_db().await;
        for kind in SyncKind::ALL {
            assert!(get_youtube_synced_ids(&db, kind).await.unwrap().is_empty());
        }

        save_youtube_last_synced(&db, 1_700_000_000).await.unwrap();
        let row = get_youtube_config(&db, None).await.unwrap().unwrap();
        assert_eq!(row.last_synced_at, Some(1_700_000_000));
        assert!(row.settings.is_empty(), "only the sync time is stored");

        let ids = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
        set_youtube_synced_ids(&db, SyncKind::Video, &ids(&["a", "b"]))
            .await
            .unwrap();
        set_youtube_synced_ids(&db, SyncKind::Channel, &ids(&["a"]))
            .await
            .unwrap();
        assert_eq!(
            get_youtube_synced_ids(&db, SyncKind::Video).await.unwrap(),
            ids(&["a", "b"])
        );

        // Setting a kind replaces only that kind's ids
        set_youtube_synced_ids(&db, SyncKind::Video, &ids(&["c"]))
            .await
            .unwrap();
        assert_eq!(
            get_youtube_synced_ids(&db, SyncKind::Video).await.unwrap(),
            ids(&["c"])
        );
        assert_eq!(
            get_youtube_synced_ids(&db, SyncKind::Channel)
                .await
                .unwrap(),
            ids(&["a"])
        );
        assert!(
            get_youtube_synced_ids(&db, SyncKind::VideoPlaylist)
                .await
                .unwrap()
                .is_empty()
        );

        // Saving settings keeps the sync time
        save_youtube_settings(&db, None, &full_settings())
            .await
            .unwrap();
        let row = get_youtube_config(&db, None).await.unwrap().unwrap();
        assert_eq!(row.last_synced_at, Some(1_700_000_000));
        assert_eq!(row.settings.sync_interval_secs, Some(3600));

        clear_youtube_synced_ids(&db).await.unwrap();
        for kind in SyncKind::ALL {
            assert!(get_youtube_synced_ids(&db, kind).await.unwrap().is_empty());
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn saving_settings_replaces_them_and_keeps_tokens_and_visitor_data() {
        let db = library_db().await;
        save_youtube_settings(&db, None, &full_settings())
            .await
            .unwrap();
        save_youtube_oauth_tokens(&db, None, Some(&tokens()))
            .await
            .unwrap();
        save_youtube_visitor_data(&db, Some("Cgt2aXNpdG9y"))
            .await
            .unwrap();

        let fewer = YoutubeConfigLayer {
            max_retries: Some(1),
            ..Default::default()
        };
        save_youtube_settings(&db, None, &fewer).await.unwrap();

        let row = get_youtube_config(&db, None).await.unwrap().unwrap();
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
        let row = get_youtube_config(&db, None).await.unwrap().unwrap();
        assert_eq!(row.visitor_data.as_deref(), Some("visitor"));
        assert!(row.settings.is_empty());
        assert_eq!(row.oauth, None);

        save_youtube_oauth_tokens(&db, None, Some(&tokens()))
            .await
            .unwrap();
        assert_eq!(
            get_youtube_config(&db, None).await.unwrap().unwrap().oauth,
            Some(tokens())
        );

        let without_refresh = OAuthTokens {
            refresh_token: None,
            expires_at: None,
            ..tokens()
        };
        save_youtube_oauth_tokens(&db, None, Some(&without_refresh))
            .await
            .unwrap();
        assert_eq!(
            get_youtube_config(&db, None).await.unwrap().unwrap().oauth,
            Some(without_refresh)
        );

        save_youtube_oauth_tokens(&db, None, None).await.unwrap();
        save_youtube_visitor_data(&db, None).await.unwrap();
        let row = get_youtube_config(&db, None).await.unwrap().unwrap();
        assert_eq!(row.oauth, None);
        assert_eq!(row.visitor_data, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn signing_out_clears_credentials_only() {
        let db = library_db().await;
        save_youtube_settings(&db, None, &full_settings())
            .await
            .unwrap();
        save_youtube_oauth_tokens(&db, None, Some(&tokens()))
            .await
            .unwrap();
        save_youtube_visitor_data(&db, Some("visitor"))
            .await
            .unwrap();

        clear_youtube_credentials(&db).await.unwrap();

        let row = get_youtube_config(&db, None).await.unwrap().unwrap();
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
    async fn sign_in_health_is_stored_and_cleared_by_signing_out() {
        let db = library_db().await;
        save_youtube_settings(&db, None, &full_settings())
            .await
            .unwrap();
        let row = get_youtube_config(&db, None).await.unwrap().unwrap();
        assert_eq!(row.auth_health, AuthHealth::Ok);

        let broken = AuthHealth::NeedsReconnect {
            reason: moosicbox_youtube_models::health::ReconnectReason::SignedOut,
            since: 1_700_000_000,
        };
        save_youtube_auth_health(&db, &broken).await.unwrap();
        assert_eq!(
            get_youtube_config(&db, None)
                .await
                .unwrap()
                .unwrap()
                .auth_health,
            broken
        );
        assert_eq!(
            raw(&db, "auth_health").await.as_deref(),
            Some(r#"{"state":"NEEDS_RECONNECT","reason":"SIGNED_OUT","since":1700000000}"#)
        );

        save_youtube_auth_health(&db, &AuthHealth::Ok)
            .await
            .unwrap();
        assert_eq!(raw(&db, "auth_health").await, None, "OK is stored as NULL");

        save_youtube_auth_health(&db, &broken).await.unwrap();
        clear_youtube_credentials(&db).await.unwrap();
        assert_eq!(
            get_youtube_config(&db, None)
                .await
                .unwrap()
                .unwrap()
                .auth_health,
            AuthHealth::Ok
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn the_account_client_is_stored_and_cleared_by_signing_out() {
        let db = library_db().await;
        let stored = |db: LibraryDatabase| async move {
            get_youtube_config(&db, None)
                .await
                .unwrap()
                .unwrap_or_default()
                .account_client
        };
        assert_eq!(stored(db.clone()).await, None);

        save_youtube_account_client(&db, Some(AccountClient::Tv))
            .await
            .unwrap();
        assert_eq!(stored(db.clone()).await, Some(AccountClient::Tv));
        assert_eq!(raw(&db, "account_client").await.as_deref(), Some("TV"));
        save_youtube_account_client(&db, Some(AccountClient::Web))
            .await
            .unwrap();
        assert_eq!(stored(db.clone()).await, Some(AccountClient::Web));
        save_youtube_account_client(&db, None).await.unwrap();
        assert_eq!(raw(&db, "account_client").await, None);

        save_youtube_account_client(&db, Some(AccountClient::Tv))
            .await
            .unwrap();
        clear_youtube_credentials(&db).await.unwrap();
        assert_eq!(stored(db.clone()).await, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn rotated_cookies_replace_the_jar_only_and_are_sealed() {
        let db = library_db().await;
        let key = key(3);
        save_youtube_settings(&db, Some(&key), &full_settings())
            .await
            .unwrap();

        let rotated = CookieSource::Netscape {
            contents: ".youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\trotated\n".to_string(),
        };
        save_youtube_rotated_cookies(&db, Some(&key), &rotated)
            .await
            .unwrap();

        assert!(is_sealed(&raw(&db, "cookies").await.unwrap()));
        assert!(!raw(&db, "cookies").await.unwrap().contains("rotated"));
        assert_eq!(
            get_youtube_settings(&db, Some(&key)).await.unwrap(),
            YoutubeConfigLayer {
                cookies: Some(rotated),
                ..full_settings()
            },
            "the auth mode and other settings stay"
        );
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
            ("auth_health", "{\"state\":\"BROKEN\"}"),
            ("account_client", "TVHTML5"),
        ] {
            let db = library_db().await;
            save_youtube_settings(&db, None, &YoutubeConfigLayer::default())
                .await
                .unwrap();
            db.update(TABLE)
                .value(column, value)
                .execute(&*db)
                .await
                .unwrap();

            let error = get_youtube_config(&db, None).await.unwrap_err();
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
        save_youtube_settings(&db, None, &full_settings())
            .await
            .unwrap();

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
            (
                YoutubeConfigLayer {
                    sync_interval_secs: Some(u64::MAX),
                    ..Default::default()
                },
                "sync_interval_secs",
            ),
        ] {
            assert!(matches!(
                save_youtube_settings(&db, None, &settings).await,
                Err(SaveYoutubeConfigError::OutOfRange { column, .. }) if column == expected
            ));
            // Nothing was written
            assert_eq!(
                get_youtube_settings(&db, None).await.unwrap(),
                full_settings()
            );
        }

        // The largest storable values round-trip
        let largest = YoutubeConfigLayer {
            extract_timeout_secs: Some(i64::MAX.unsigned_abs()),
            min_request_interval_ms: Some(i64::MAX.unsigned_abs()),
            ..Default::default()
        };
        save_youtube_settings(&db, None, &largest).await.unwrap();
        assert_eq!(get_youtube_settings(&db, None).await.unwrap(), largest);
    }

    fn key(byte: u8) -> SecretKey {
        SecretKey::from_bytes([byte; 32])
    }

    async fn raw(db: &LibraryDatabase, column: &str) -> Option<String> {
        db.select(TABLE)
            .execute(&**db)
            .await
            .unwrap()
            .first()
            .unwrap()
            .to_value(column)
            .unwrap()
    }

    #[test_log::test(switchy_async::test)]
    async fn credentials_are_encrypted_at_rest_with_a_key() {
        let db = library_db().await;
        let key = key(9);

        save_youtube_settings(&db, Some(&key), &full_settings())
            .await
            .unwrap();
        save_youtube_oauth_tokens(&db, Some(&key), Some(&tokens()))
            .await
            .unwrap();

        // Stored sealed: nothing of the jar or the tokens shows
        for column in CREDENTIAL_COLUMNS {
            let stored = raw(&db, column).await.unwrap();
            assert!(is_sealed(&stored), "{column}: {stored}");
            for secret in ["SAPISID", "access", "refresh"] {
                assert!(!stored.contains(secret), "{column}: {stored}");
            }
        }
        // Other settings stay readable
        assert_eq!(raw(&db, "auth_mode").await.as_deref(), Some("COOKIES"));

        // They open with the key
        let row = get_youtube_config(&db, Some(&key)).await.unwrap().unwrap();
        assert_eq!(row.settings, full_settings());
        assert_eq!(row.oauth, Some(tokens()));

        // Without it, or with another key, reading fails naming the column
        for wrong in [None, Some(&self::key(8))] {
            let error = get_youtube_config(&db, wrong).await.unwrap_err();
            assert!(
                matches!(error, GetYoutubeConfigError::Sealed(_)),
                "{error:?}"
            );
            assert!(
                error.to_string().contains("youtube_config.cookies"),
                "{error}"
            );
        }

        // Signing out needs no key and clears them
        clear_youtube_credentials(&db).await.unwrap();
        let row = get_youtube_config(&db, None).await.unwrap().unwrap();
        assert_eq!(row.settings.cookies, None);
        assert_eq!(row.oauth, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn plain_credentials_are_sealed_once_there_is_a_key() {
        let db = library_db().await;
        let key = key(4);
        // Stored before the server had a key
        save_youtube_settings(&db, None, &full_settings())
            .await
            .unwrap();
        save_youtube_oauth_tokens(&db, None, Some(&tokens()))
            .await
            .unwrap();
        assert!(!is_sealed(&raw(&db, "cookies").await.unwrap()));

        // Plain values read with a key too
        assert_eq!(
            get_youtube_config(&db, Some(&key))
                .await
                .unwrap()
                .unwrap()
                .oauth,
            Some(tokens())
        );

        assert_eq!(seal_youtube_credentials(&db, &key).await.unwrap(), 3);
        for column in CREDENTIAL_COLUMNS {
            assert!(is_sealed(&raw(&db, column).await.unwrap()), "{column}");
        }
        let row = get_youtube_config(&db, Some(&key)).await.unwrap().unwrap();
        assert_eq!(row.settings, full_settings());
        assert_eq!(row.oauth, Some(tokens()));

        // Sealing again changes nothing; a token without a refresh token is
        // one less column; an empty table is nothing to seal
        assert_eq!(seal_youtube_credentials(&db, &key).await.unwrap(), 0);
        let fresh = library_db().await;
        assert_eq!(seal_youtube_credentials(&fresh, &key).await.unwrap(), 0);
    }

    #[test_log::test(switchy_async::test)]
    async fn auth_settings_are_saved_one_by_one() {
        let db = library_db().await;
        let key = key(5);
        save_youtube_settings(&db, Some(&key), &full_settings())
            .await
            .unwrap();

        // Cookies and the mode together, sealed; everything else kept
        let browser = CookieSource::Browser {
            browser: "firefox".parse().unwrap(),
        };
        save_youtube_cookies(
            &db,
            Some(&key),
            Some(AuthMode::BrowserCookies),
            Some(&browser),
        )
        .await
        .unwrap();
        assert!(is_sealed(&raw(&db, "cookies").await.unwrap()));
        assert_eq!(
            get_youtube_settings(&db, Some(&key)).await.unwrap(),
            YoutubeConfigLayer {
                auth_mode: Some(AuthMode::BrowserCookies),
                cookies: Some(browser),
                ..full_settings()
            }
        );

        // The mode alone
        save_youtube_auth_mode(&db, Some(AuthMode::Anonymous))
            .await
            .unwrap();
        let settings = get_youtube_settings(&db, Some(&key)).await.unwrap();
        assert_eq!(settings.auth_mode, Some(AuthMode::Anonymous));
        assert!(settings.cookies.is_some(), "the jar is kept");

        // The PO token alone
        let po_token = PoTokenConfig::Static("tok".to_string());
        save_youtube_po_token(&db, Some(&po_token)).await.unwrap();
        assert_eq!(
            get_youtube_settings(&db, Some(&key))
                .await
                .unwrap()
                .po_token,
            Some(po_token)
        );
        save_youtube_po_token(&db, None).await.unwrap();
        save_youtube_auth_mode(&db, None).await.unwrap();
        save_youtube_cookies(&db, None, None, None).await.unwrap();
        let settings = get_youtube_settings(&db, Some(&key)).await.unwrap();
        assert_eq!(settings.po_token, None);
        assert_eq!(settings.auth_mode, None);
        assert_eq!(settings.cookies, None);
        assert_eq!(settings.ytdlp, full_settings().ytdlp, "untouched");

        // Each works on a fresh profile too
        let fresh = library_db().await;
        save_youtube_auth_mode(&fresh, Some(AuthMode::OAuth))
            .await
            .unwrap();
        assert_eq!(
            get_youtube_settings(&fresh, None).await.unwrap().auth_mode,
            Some(AuthMode::OAuth)
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn visitor_data_reads_without_the_key() {
        let db = library_db().await;
        assert_eq!(get_youtube_visitor_data(&db).await.unwrap(), None);
        save_youtube_settings(&db, Some(&key(1)), &full_settings())
            .await
            .unwrap();
        assert_eq!(get_youtube_visitor_data(&db).await.unwrap(), None);
        save_youtube_visitor_data(&db, Some("visitor"))
            .await
            .unwrap();
        assert_eq!(
            get_youtube_visitor_data(&db).await.unwrap().as_deref(),
            Some("visitor")
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn a_missing_table_is_a_database_error() {
        let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        let db: LibraryDatabase = Arc::new(database).into();

        assert!(matches!(
            get_youtube_config(&db, None).await,
            Err(GetYoutubeConfigError::Database(_))
        ));
        assert!(matches!(
            save_youtube_settings(&db, None, &full_settings()).await,
            Err(SaveYoutubeConfigError::Database(_))
        ));
        assert!(save_youtube_visitor_data(&db, Some("v")).await.is_err());
        assert!(get_youtube_visitor_data(&db).await.is_err());
        assert!(save_youtube_auth_mode(&db, None).await.is_err());
        assert!(save_youtube_po_token(&db, None).await.is_err());
        assert!(save_youtube_cookies(&db, None, None, None).await.is_err());
        assert!(seal_youtube_credentials(&db, &key(1)).await.is_err());
        assert!(save_youtube_oauth_tokens(&db, None, None).await.is_err());
        assert!(clear_youtube_credentials(&db).await.is_err());
        assert!(save_youtube_last_synced(&db, 1).await.is_err());
        assert!(get_youtube_synced_ids(&db, SyncKind::Video).await.is_err());
        assert!(
            set_youtube_synced_ids(&db, SyncKind::Video, &BTreeSet::from(["a".to_string()]))
                .await
                .is_err()
        );
        assert!(clear_youtube_synced_ids(&db).await.is_err());
    }
}
