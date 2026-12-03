//! Database operations for persisting Tidal authentication credentials.
//!
//! This module handles storage and retrieval of OAuth tokens and user configuration
//! in the database, enabling persistent authentication across sessions.

use moosicbox_json_utils::{ToValueType, database::ToValue as _};
use switchy::database::{DatabaseError, profiles::LibraryDatabase, query::FilterableQuery};
use thiserror::Error;

/// Data models for Tidal database persistence.
pub mod models;

use crate::db::models::TidalConfig;

/// Creates or updates Tidal OAuth configuration in the database.
///
/// # Errors
///
/// * If a database error occurs
#[allow(clippy::too_many_arguments)]
pub async fn create_tidal_config(
    db: &LibraryDatabase,
    client_id: &str,
    access_token: &str,
    refresh_token: &str,
    client_name: &str,
    expires_in: u32,
    scope: &str,
    token_type: &str,
    user: &str,
    user_id: u32,
) -> Result<(), DatabaseError> {
    db.upsert("tidal_config")
        .value("client_id", client_id)
        .value("access_token", access_token)
        .value("refresh_token", refresh_token)
        .value("client_name", client_name)
        .value("expires_in", expires_in)
        .value("scope", scope)
        .value("token_type", token_type)
        .value("user", user)
        .value("user_id", user_id)
        .where_eq("refresh_token", refresh_token)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Deletes a Tidal OAuth configuration from the database by refresh token.
///
/// # Errors
///
/// * If a database error occurs
pub async fn delete_tidal_config(
    db: &LibraryDatabase,
    refresh_token: &str,
) -> Result<(), DatabaseError> {
    db.delete("tidal_config")
        .where_eq("refresh_token", refresh_token)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Deletes every stored Tidal OAuth configuration, signing out.
///
/// # Errors
///
/// * If a database error occurs
pub async fn delete_tidal_configs(db: &LibraryDatabase) -> Result<(), DatabaseError> {
    db.delete("tidal_config").execute(&**db).await?;

    Ok(())
}

/// The Tidal client this profile's sign-in plays under, when one is set:
/// its id, and its secret when it has one.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_tidal_playback_client(
    db: &LibraryDatabase,
) -> Result<Option<(String, Option<String>)>, GetTidalConfigError> {
    let rows = db.select("tidal_playback_client").execute(&**db).await?;

    Ok(rows
        .first()
        .map(|row| -> Result<_, moosicbox_json_utils::ParseError> {
            Ok((row.to_value("client_id")?, row.to_value("client_secret")?))
        })
        .transpose()?)
}

/// Sets the Tidal client this profile's sign-in plays under, or with `None`,
/// goes back to the default.
///
/// # Errors
///
/// * If a database error occurs
pub async fn set_tidal_playback_client(
    db: &LibraryDatabase,
    client: Option<(&str, Option<&str>)>,
) -> Result<(), DatabaseError> {
    db.delete("tidal_playback_client").execute(&**db).await?;

    if let Some((client_id, client_secret)) = client {
        db.insert("tidal_playback_client")
            .value("client_id", client_id)
            .value("client_secret", client_secret)
            .execute(&**db)
            .await?;
    }

    Ok(())
}

/// Errors that can occur when retrieving Tidal configuration from the database.
#[derive(Debug, Error)]
pub enum GetTidalConfigError {
    /// Database query or connection error.
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// Failed to parse configuration data from database result.
    #[error(transparent)]
    Parse(#[from] moosicbox_json_utils::ParseError),
}

/// Retrieves the most recent Tidal OAuth configuration from the database.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_tidal_config(
    db: &LibraryDatabase,
) -> Result<Option<TidalConfig>, GetTidalConfigError> {
    let mut configs = db
        .select("tidal_config")
        .execute(&**db)
        .await?
        .to_value_type()?;

    configs.sort_by_key(|x: &TidalConfig| x.issued_at);

    Ok(configs.first().cloned())
}

/// Retrieves the access and refresh tokens from the database.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_tidal_access_tokens(
    db: &LibraryDatabase,
) -> Result<Option<(String, String)>, GetTidalConfigError> {
    Ok(get_tidal_config(db)
        .await?
        .map(|c| (c.access_token.clone(), c.refresh_token)))
}

/// Retrieves only the access token from the database.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_tidal_access_token(
    db: &LibraryDatabase,
) -> Result<Option<String>, GetTidalConfigError> {
    Ok(get_tidal_access_tokens(db).await?.map(|c| c.0))
}
