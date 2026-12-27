//! The `sign-in-link` command: a link that signs one device in, for whoever can use the
//! server's files.
//!
//! It works beside a running server, and when no device is signed in anymore: the link is
//! kept in the config database, where the server looks it up.

use std::{path::PathBuf, sync::Arc};

use moosicbox_config::AppType;
use switchy_database::config::ConfigDatabase;
use thiserror::Error;

/// Why there's no sign-in link.
#[derive(Debug, Error)]
pub enum SignInLinkError {
    /// This server has no database yet, or it's another user's.
    #[error(
        "There's no server database at {}. Run this as the user that runs the server, after its first start",
        .0.display()
    )]
    NoDatabase(PathBuf),
    /// There's no directory for the server's files.
    #[error("Couldn't find the directory with the server's files")]
    NoConfigDir,
    /// The database can't be opened.
    #[error("Couldn't open the server's database: {0}")]
    Open(#[from] switchy_database_connection::InitDbError),
    /// The link can't be saved, such as when this version of the server never ran.
    #[error("Couldn't save the link. Did this version of the server start before? {0}")]
    Save(#[from] moosicbox_auth::AuthError),
}

/// Makes a link that signs one device in to this machine's server, which listens on `port`,
/// within a day.
///
/// # Errors
///
/// * [`SignInLinkError::NoConfigDir`] if there's no directory for the server's files
/// * [`SignInLinkError::NoDatabase`] if the server never ran as this user
/// * [`SignInLinkError::Open`] if its database can't be opened
/// * [`SignInLinkError::Save`] if the link can't be saved in it
pub async fn create(app_type: AppType, port: u16) -> Result<String, SignInLinkError> {
    // Opening it would make a new one that no server uses
    #[cfg(feature = "sqlite")]
    let path = {
        let path = crate::db::get_config_db_path(app_type).ok_or(SignInLinkError::NoConfigDir)?;
        if !path.is_file() {
            return Err(SignInLinkError::NoDatabase(path));
        }
        path
    };
    #[cfg(not(feature = "sqlite"))]
    let _ = app_type;

    let db = switchy_database_connection::init(
        #[cfg(feature = "sqlite")]
        Some(&path),
        None,
    )
    .await?;
    let db = ConfigDatabase {
        database: Arc::new(db),
    };
    let link = create_in(&db, port).await;
    if let Err(e) = db.close().await {
        log::debug!("Couldn't close the database: {e}");
    }
    link
}

async fn create_in(db: &ConfigDatabase, port: u16) -> Result<String, SignInLinkError> {
    let token = moosicbox_auth::create_magic_token(db, None).await?;
    Ok(format!(
        "http://localhost:{port}/auth/magic-token?magicToken={token}"
    ))
}

#[cfg(all(test, feature = "sqlite-sqlx", not(feature = "simulator")))]
mod tests {
    use std::path::Path;

    use actix_web::{App, http::StatusCode, test, web};
    use moosicbox_auth::{DeviceAuth, DeviceAuthMiddleware};
    use switchy_database::Database;

    use super::*;

    async fn open(path: &Path) -> ConfigDatabase {
        let db = switchy_database_connection::init_sqlite_sqlx(Some(path))
            .await
            .unwrap();
        Arc::new(db as Box<dyn Database>).into()
    }

    #[test_log::test(actix_web::test)]
    async fn a_link_signs_a_device_in_beside_the_running_server() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.db");
        let server_db = open(&path).await;
        moosicbox_schema::migrate_config(&*server_db).await.unwrap();
        let auth = DeviceAuth::init(server_db, None, false).await.unwrap();
        auth.set_require_sign_in(true).await.unwrap();
        // The only device that's signed in is lost
        auth.sign_in("Lost phone").await.unwrap();
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(auth.clone()))
                .service(moosicbox_auth::api::bind_services(web::scope("/auth")))
                .wrap(DeviceAuthMiddleware::new(auth.clone())),
        )
        .await;

        // The command has a connection of its own
        let link = create_in(&open(&path).await, 8001).await.unwrap();

        let uri = link.strip_prefix("http://localhost:8001").unwrap();
        let request = || {
            test::TestRequest::get()
                .uri(&format!("{uri}&name=Laptop"))
                .to_request()
        };
        let tokens: serde_json::Value = test::call_and_read_body_json(&app, request()).await;
        let token = tokens["access_token"].as_str().unwrap();
        assert!(auth.verify_access_token(token).is_some());
        let status = test::call_service(&app, request()).await.status();
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}
