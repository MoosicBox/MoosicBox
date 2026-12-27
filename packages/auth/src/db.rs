//! Database operations for authentication token management.
//!
//! This module provides internal database functions for managing client access tokens
//! and magic tokens. All functions interact with the `ConfigDatabase` to persist and
//! retrieve authentication credentials.

use chrono::NaiveDateTime;
use moosicbox_auth_models::DeviceRights;
use moosicbox_json_utils::{
    ParseError, ToValueType,
    database::{DatabaseFetchError, ToValue as _},
};
use switchy_database::{
    DatabaseValue, Row, boxed,
    config::ConfigDatabase,
    query::{FilterableQuery, SortDirection, where_eq, where_gt},
};

/// Retrieves the most recent valid client access token from the database, only
/// of the ones for the tunnel server `host` if it's given.
///
/// Returns the client ID and access token if a valid (non-expired) token exists.
/// Tokens are sorted by update time, with the most recent returned first.
///
/// # Errors
///
/// * Database query fails
/// * Token data cannot be parsed to the expected type
pub async fn get_client_access_token(
    db: &ConfigDatabase,
    host: Option<&str>,
) -> Result<Option<(String, String)>, DatabaseFetchError> {
    let mut query = db.select("client_access_tokens").where_or(boxed![
        where_eq("expires", DatabaseValue::Null),
        where_gt("expires", DatabaseValue::Now),
    ]);
    if let Some(host) = host {
        query = query.where_eq("host", host);
    }

    Ok(query
        .sort("updated", SortDirection::Desc)
        .execute_first(&**db)
        .await?
        .and_then(|row| {
            if let (Some(a), Some(b)) = (row.get("client_id"), row.get("token")) {
                Some((a, b))
            } else {
                None
            }
        })
        .map(|(client_id, token)| {
            Ok::<_, ParseError>((client_id.to_value_type()?, token.to_value_type()?))
        })
        .transpose()?)
}

/// An access token for the tunnel server. The server itself takes it too.
pub struct ClientAccessToken {
    pub token: String,
    /// The tunnel server it's for, unless it's from before that was kept.
    pub host: Option<String>,
    pub created: NaiveDateTime,
    /// What whoever has it may do.
    pub rights: DeviceRights,
}

/// The `rights` of `row`. A level that this version doesn't know counts as the
/// least.
///
/// # Errors
///
/// * If the row has no `rights`
pub fn rights(row: &Row) -> Result<DeviceRights, ParseError> {
    let name: String = row.to_value("rights")?;
    Ok(DeviceRights::from_name(&name).unwrap_or_else(|| {
        log::warn!("Unknown rights '{name}'");
        DeviceRights::ListenOnly
    }))
}

/// Retrieves every valid (non-expired) client access token.
///
/// # Errors
///
/// * Database query fails
/// * Token data cannot be parsed to the expected type
pub async fn get_client_access_tokens(
    db: &ConfigDatabase,
) -> Result<Vec<ClientAccessToken>, DatabaseFetchError> {
    Ok(db
        .select("client_access_tokens")
        .where_or(boxed![
            where_eq("expires", DatabaseValue::Null),
            where_gt("expires", DatabaseValue::Now),
        ])
        .execute(&**db)
        .await?
        .iter()
        .map(|row| {
            Ok(ClientAccessToken {
                token: row.to_value("token")?,
                host: row.to_value("host")?,
                created: row.to_value("created")?,
                rights: rights(row)?,
            })
        })
        .collect::<Result<_, ParseError>>()?)
}

/// Changes what whoever has a client access token may do.
///
/// # Errors
///
/// * Database update operation fails
pub async fn set_client_access_token_rights(
    db: &ConfigDatabase,
    token: &str,
    rights: DeviceRights,
) -> Result<(), DatabaseFetchError> {
    db.update("client_access_tokens")
        .where_eq("token", token)
        .value("rights", rights.as_str())
        .execute(&**db)
        .await?;

    Ok(())
}

/// Deletes a client access token.
///
/// # Errors
///
/// * Database delete operation fails
pub async fn delete_client_access_token(
    db: &ConfigDatabase,
    token: &str,
) -> Result<(), DatabaseFetchError> {
    db.delete("client_access_tokens")
        .where_eq("token", token)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Creates or updates a client access token in the database.
///
/// Stores the client ID and access token pair for the tunnel server `host`, creating a new
/// record or updating an existing one if a matching token and client ID already exist.
///
/// # Errors
///
/// * Database upsert operation fails
pub async fn create_client_access_token(
    db: &ConfigDatabase,
    host: &str,
    client_id: &str,
    token: &str,
) -> Result<(), DatabaseFetchError> {
    db.upsert("client_access_tokens")
        .where_eq("token", token)
        .where_eq("client_id", client_id)
        .value("token", token)
        .value("client_id", client_id)
        .value("host", host)
        .execute_first(&**db)
        .await?;

    Ok(())
}

/// Marks the client access tokens stored before their tunnel server was as
/// being for `host`.
///
/// # Errors
///
/// * Database update operation fails
pub async fn adopt_client_access_tokens(
    db: &ConfigDatabase,
    host: &str,
) -> Result<(), DatabaseFetchError> {
    db.update("client_access_tokens")
        .where_eq("host", DatabaseValue::Null)
        .value("host", host)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Uses up a magic token, so it only works once, even for two requests at the
/// same time.
///
/// Returns whether it was there and hadn't expired.
///
/// # Errors
///
/// * Database delete operation fails
#[cfg(feature = "api")]
pub async fn take_magic_token(
    db: &ConfigDatabase,
    magic_token: &str,
) -> Result<bool, DatabaseFetchError> {
    let taken = db
        .delete("magic_tokens")
        .where_or(boxed![
            where_eq("expires", DatabaseValue::Null),
            where_gt("expires", DatabaseValue::Now),
        ])
        .where_eq("magic_token", magic_token)
        .execute(&**db)
        .await?;

    Ok(!taken.is_empty())
}

/// Deletes every magic token, so none signs a device in anymore.
///
/// # Errors
///
/// * Database delete operation fails
#[cfg(feature = "api")]
pub async fn delete_magic_tokens(db: &ConfigDatabase) -> Result<(), DatabaseFetchError> {
    db.delete("magic_tokens").execute(&**db).await?;

    Ok(())
}

/// Saves a magic token to the database.
///
/// The token is set to expire in 24 hours from creation. It's committed when this returns,
/// so a program that then exits, such as the server's `sign-in-link` command, doesn't lose it.
///
/// # Errors
///
/// * Database insert operation fails
#[cfg(feature = "api")]
pub async fn save_magic_token(
    db: &ConfigDatabase,
    magic_token: &str,
) -> Result<(), DatabaseFetchError> {
    // An insert by itself gives its row back before SQLite commits it
    let transaction = db.begin_transaction().await?;
    transaction
        .insert("magic_tokens")
        .value("magic_token", magic_token)
        .value("expires", DatabaseValue::now().plus_days(1))
        .execute(&*transaction)
        .await?;
    transaction.commit().await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use moosicbox_schema::get_sqlite_config_migrations;
    use pretty_assertions::assert_eq;
    use switchy_schema_test_utils::MigrationTestBuilder;

    use super::*;

    #[test_log::test(switchy_async::test)]
    async fn credentials_are_only_for_their_own_tunnel_server() {
        let db = ConfigDatabase {
            database: Arc::new(
                switchy::database_connection::init_sqlite_sqlx(None)
                    .await
                    .unwrap(),
            ),
        };
        MigrationTestBuilder::new(get_sqlite_config_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();
        // From before the tunnel server was kept
        db.insert("client_access_tokens")
            .value("token", "old-token")
            .value("client_id", "old")
            .execute(&*db)
            .await
            .unwrap();
        let old = Some(("old".to_string(), "old-token".to_string()));
        let new = Some(("new".to_string(), "new-token".to_string()));

        assert_eq!(
            get_client_access_token(&db, Some("https://a.example.com"))
                .await
                .unwrap(),
            None
        );

        adopt_client_access_tokens(&db, "https://a.example.com")
            .await
            .unwrap();
        create_client_access_token(&db, "https://b.example.com", "new", "new-token")
            .await
            .unwrap();
        // There's nothing left to adopt
        adopt_client_access_tokens(&db, "https://b.example.com")
            .await
            .unwrap();

        for (host, credentials) in [
            ("https://a.example.com", old),
            ("https://b.example.com", new),
            ("https://c.example.com", None),
        ] {
            assert_eq!(
                get_client_access_token(&db, Some(host)).await.unwrap(),
                credentials,
                "{host}"
            );
        }
        assert!(get_client_access_token(&db, None).await.unwrap().is_some());
    }
}
