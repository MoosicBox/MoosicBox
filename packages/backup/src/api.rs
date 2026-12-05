//! HTTP endpoints for the server's backups.
//!
//! * `GET /backups` - every backup, newest first, and how backups are made
//! * `POST /backups` - back up every database now
//! * `DELETE /backups?id=<id>` - delete a backup
//! * `GET /verify?id=<id>` - check that a backup is whole and readable
//! * `POST /restore?id=<id>` - restore a backup, first backing up the
//!   database it replaces
//!
//! The endpoints use the [`Backups`] the app has as data:
//!
//! ```rust,no_run
//! # use std::sync::Arc;
//! # use moosicbox_backup::{Backups, api::bind_services};
//! # fn example(backups: Arc<Backups>) {
//! let app = actix_web::App::new()
//!     .app_data(actix_web::web::Data::from(backups))
//!     .service(bind_services(actix_web::web::scope("/backup")));
//! # }
//! ```

#![allow(clippy::needless_for_each)]

use actix_web::{
    HttpResponse, ResponseError, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    http::StatusCode,
    route,
    web::{self, Json},
};
use moosicbox_backup_models::{ApiBackup, ApiBackups, ApiRestore, ApiVerify, BackupKind};
use serde::Deserialize;

use crate::{BackupError, Backups};

/// Binds the backup endpoints to `scope`.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(get_backups_endpoint)
        .service(create_backups_endpoint)
        .service(delete_backup_endpoint)
        .service(verify_backup_endpoint)
        .service(restore_backup_endpoint)
}

/// `OpenAPI` documentation for the backup endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Backup")),
    paths(
        get_backups_endpoint,
        create_backups_endpoint,
        delete_backup_endpoint,
        verify_backup_endpoint,
        restore_backup_endpoint,
    ),
    components(schemas(
        ApiBackup,
        ApiBackups,
        ApiRestore,
        ApiVerify,
        moosicbox_backup_models::ApiBackupSettings,
        moosicbox_backup_models::BackupDatabase,
        BackupKind,
    ))
)]
pub struct Api;

impl ResponseError for BackupError {
    fn status_code(&self) -> StatusCode {
        match self {
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Unsupported(_) | Self::Invalid(_) => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn error_response(&self) -> HttpResponse {
        if self.status_code().is_server_error() {
            log::error!("Backup request failed: {self:?}");
        }
        HttpResponse::build(self.status_code()).body(self.to_string())
    }
}

/// Names one backup.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BackupIdQuery {
    /// The backup's id, as listed.
    pub id: String,
}

/// Lists every backup, newest first, and how backups are made.
///
/// # Errors
///
/// * If the backups folder can't be read
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Backup"],
        get,
        path = "/backups",
        description = "List the server's database backups, newest first, and how it makes them",
        params(),
        responses(
            (status = 200, description = "The backups and backup settings", body = ApiBackups)
        )
    )
)]
#[route("/backups", method = "GET")]
pub async fn get_backups_endpoint(backups: web::Data<Backups>) -> Result<Json<ApiBackups>> {
    Ok(Json(backups.overview().await?))
}

/// Backs up every database now.
///
/// # Errors
///
/// * If none of the server's databases can be backed up
/// * If backing up any database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Backup"],
        post,
        path = "/backups",
        description = "Back up every database now",
        params(),
        responses(
            (status = 200, description = "The backups made", body = Vec<ApiBackup>)
        )
    )
)]
#[route("/backups", method = "POST")]
pub async fn create_backups_endpoint(backups: web::Data<Backups>) -> Result<Json<Vec<ApiBackup>>> {
    Ok(Json(backups.back_up_all(BackupKind::Manual).await?))
}

/// Deletes a backup.
///
/// # Errors
///
/// * If there's no such backup
/// * If it can't be deleted
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Backup"],
        delete,
        path = "/backups",
        description = "Delete a backup",
        params(
            ("id" = String, Query, description = "The backup's id"),
        ),
        responses(
            (status = 204, description = "The backup was deleted")
        )
    )
)]
#[route("/backups", method = "DELETE")]
pub async fn delete_backup_endpoint(
    query: web::Query<BackupIdQuery>,
    backups: web::Data<Backups>,
) -> Result<HttpResponse> {
    backups.delete(&query.id).await?;
    Ok(HttpResponse::NoContent().finish())
}

/// Checks that a backup is whole and readable.
///
/// # Errors
///
/// * If there's no such backup
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Backup"],
        get,
        path = "/verify",
        description = "Check that a backup is whole and readable",
        params(
            ("id" = String, Query, description = "The backup's id"),
        ),
        responses(
            (status = 200, description = "Whether the backup is intact", body = ApiVerify)
        )
    )
)]
#[route("/verify", method = "GET")]
pub async fn verify_backup_endpoint(
    query: web::Query<BackupIdQuery>,
    backups: web::Data<Backups>,
) -> Result<Json<ApiVerify>> {
    Ok(Json(backups.verify(&query.id).await?))
}

/// Restores a backup over the database it's a backup of, first backing up
/// that database so the restore can be undone.
///
/// # Errors
///
/// * If there's no such backup, or it's damaged
/// * If its database can't be restored here
/// * If the restore fails, leaving the database as it was
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Backup"],
        post,
        path = "/restore",
        description = "Restore a backup over its database, backing up the database first",
        params(
            ("id" = String, Query, description = "The backup's id"),
        ),
        responses(
            (status = 200, description = "What was restored, and the backup made first", body = ApiRestore)
        )
    )
)]
#[route("/restore", method = "POST")]
pub async fn restore_backup_endpoint(
    query: web::Query<BackupIdQuery>,
    backups: web::Data<Backups>,
) -> Result<Json<ApiRestore>> {
    Ok(Json(backups.restore(&query.id).await?))
}
