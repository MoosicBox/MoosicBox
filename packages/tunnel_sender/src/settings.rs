//! The tunnel settings changed while the server runs, kept in the config
//! database so they survive a restart.

use moosicbox_json_utils::{
    ParseError, ToValueType,
    database::{DatabaseFetchError, ToValue as _},
};
use switchy_database::config::ConfigDatabase;

/// The tunnel settings changed while the server runs. A setting that was
/// never changed is `None`, so the server falls back to its environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TunnelSettings {
    /// Whether the tunnel is turned on.
    pub enabled: Option<bool>,
    /// The tunnel server's WebSocket URL, such as
    /// `wss://tunnel.example.com/ws`.
    pub server_url: Option<String>,
}

impl ToValueType<TunnelSettings> for &switchy_database::Row {
    fn to_value_type(self) -> Result<TunnelSettings, ParseError> {
        Ok(TunnelSettings {
            enabled: self.to_value("enabled")?,
            server_url: self.to_value("server_url")?,
        })
    }
}

/// Reads the tunnel settings, which are all `None` until they're changed.
///
/// # Errors
///
/// * If a database error occurs
/// * If the stored settings can't be read
pub async fn get_tunnel_settings(
    db: &ConfigDatabase,
) -> Result<TunnelSettings, DatabaseFetchError> {
    Ok(db
        .select("tunnel_settings")
        .execute_first(&**db)
        .await?
        .as_ref()
        .map(ToValueType::to_value_type)
        .transpose()?
        .unwrap_or_default())
}

/// Saves the tunnel settings, replacing what was saved before.
///
/// # Errors
///
/// * If a database error occurs
pub async fn set_tunnel_settings(
    db: &ConfigDatabase,
    settings: &TunnelSettings,
) -> Result<(), DatabaseFetchError> {
    db.delete("tunnel_settings").execute(&**db).await?;
    db.insert("tunnel_settings")
        .value("enabled", settings.enabled.map(i64::from))
        .value("server_url", settings.server_url.clone())
        .execute(&**db)
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use moosicbox_schema::get_sqlite_config_migrations;
    use pretty_assertions::assert_eq;
    use switchy_schema_test_utils::MigrationTestBuilder;

    use super::*;

    async fn config_db() -> ConfigDatabase {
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
        db
    }

    #[test_log::test(switchy_async::test)]
    async fn settings_are_unset_until_saved() {
        let db = config_db().await;

        assert_eq!(
            get_tunnel_settings(&db).await.unwrap(),
            TunnelSettings::default()
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn saved_settings_replace_the_last_ones() {
        let db = config_db().await;

        let settings = TunnelSettings {
            enabled: Some(false),
            server_url: Some("wss://tunnel.example.com/ws".to_string()),
        };
        set_tunnel_settings(&db, &settings).await.unwrap();
        assert_eq!(get_tunnel_settings(&db).await.unwrap(), settings);

        let settings = TunnelSettings {
            enabled: Some(true),
            server_url: None,
        };
        set_tunnel_settings(&db, &settings).await.unwrap();
        assert_eq!(get_tunnel_settings(&db).await.unwrap(), settings);
    }
}
