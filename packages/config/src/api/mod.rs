//! HTTP API endpoints for `MoosicBox` configuration.
//!
//! This module provides `RESTful` API endpoints for managing `MoosicBox` profiles
//! and configuration through HTTP requests.
//!
//! # Endpoints
//!
//! * `GET /profiles` - Retrieve all profiles
//! * `POST /profiles?name=<name>` - Create or retrieve a profile by name
//! * `DELETE /profiles?name=<name>&confirm=true` - Delete a profile other than
//!   the one in use
//!
//! # Example
//!
//! ```rust,no_run
//! # #[cfg(feature = "api")]
//! # {
//! use actix_web::App;
//! use moosicbox_config::api::bind_services;
//!
//! let app = App::new()
//!     .service(bind_services(actix_web::web::scope("/config")));
//! # }
//! ```

#![allow(clippy::needless_for_each)]

use actix_web::{
    Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorConflict, ErrorInternalServerError, ErrorNotFound},
    route,
    web::{self, Json},
};
use moosicbox_auth::NonTunnelRequestAuthorized;
use moosicbox_profiles::api::ProfileNameUnverified;
use serde::Deserialize;
use switchy_database::config::ConfigDatabase;

use crate::{
    CreateProfileError, DeleteOtherProfileError, api::models::ApiProfile,
    profile_name::ProfileNameError,
};

pub mod models;

/// Binds the configuration API endpoints to an Actix-Web scope.
///
/// This function registers the profiles endpoints with the provided scope.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(get_profiles_endpoint)
        .service(create_profile_endpoint)
        .service(delete_profile_endpoint)
}

/// `OpenAPI` documentation structure for the configuration API.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Config")),
    paths(
        get_profiles_endpoint,
        create_profile_endpoint,
        delete_profile_endpoint,
    ),
    components(schemas())
)]
pub struct Api;

/// API endpoint to retrieve all `MoosicBox` profiles.
///
/// # Errors
///
/// * If a database error occurs while retrieving profiles
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Config"],
        get,
        path = "/profiles",
        description = "Get list of MoosicBox profiles",
        params(),
        responses(
            (
                status = 200,
                description = "The list of MoosicBox profiles",
                body = Vec<ApiProfile>,
            )
        )
    )
)]
#[route("/profiles", method = "GET")]
pub async fn get_profiles_endpoint(db: ConfigDatabase) -> Result<Json<Vec<ApiProfile>>> {
    Ok(Json(
        crate::db::get_profiles(&db)
            .await
            .map_err(ErrorInternalServerError)?
            .into_iter()
            .map(Into::into)
            .collect::<Vec<ApiProfile>>(),
    ))
}

/// Query parameters for creating a profile.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CreateProfileQuery {
    /// Name of the profile to create or retrieve
    pub name: String,
}

impl From<CreateProfileError> for actix_web::Error {
    fn from(err: CreateProfileError) -> Self {
        match err {
            CreateProfileError::Name(ProfileNameError::Taken(_)) => ErrorConflict(err.to_string()),
            CreateProfileError::Name(_) => ErrorBadRequest(err.to_string()),
            CreateProfileError::DatabaseFetch(_) | CreateProfileError::SetUp { .. } => {
                log::error!("{err:?}");
                ErrorInternalServerError(err.to_string())
            }
        }
    }
}

/// API endpoint to create a new `MoosicBox` profile.
///
/// If a profile with the given name already exists, returns the existing profile.
///
/// # Errors
///
/// * If a profile can't have the name
/// * If another profile's name differs only in case
/// * If the profile can't be set up
/// * If a database error occurs while creating the profile
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Config"],
        post,
        path = "/profiles",
        description = "Create a new MoosicBox profile",
        params(
            ("name" = String, Query, description = "The name of the profile"),
        ),
        responses(
            (
                status = 200,
                description = "The created MoosicBox profile",
                body = ApiProfile,
            ),
            (status = 400, description = "A profile can't have the name"),
            (status = 409, description = "Another profile's name differs only in case"),
        )
    )
)]
#[route("/profiles", method = "POST")]
pub async fn create_profile_endpoint(
    query: web::Query<CreateProfileQuery>,
    db: ConfigDatabase,
) -> Result<Json<ApiProfile>> {
    Ok(Json(
        // Sets the profile up on the server too, not just in the database
        crate::upsert_profile(&db, &query.name).await?.into(),
    ))
}

/// Query parameters for deleting a profile.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DeleteProfileQuery {
    /// Name of the profile to delete
    pub name: String,
    /// Must be `true`: deleting a profile deletes its library and settings
    #[serde(default)]
    pub confirm: bool,
}

impl From<DeleteOtherProfileError> for actix_web::Error {
    fn from(err: DeleteOtherProfileError) -> Self {
        match err {
            DeleteOtherProfileError::InUse(_) | DeleteOtherProfileError::OnlyProfile(_) => {
                ErrorConflict(err.to_string())
            }
            DeleteOtherProfileError::NotFound(_) => ErrorNotFound(err.to_string()),
            DeleteOtherProfileError::DatabaseFetch(_) => {
                log::error!("{err:?}");
                ErrorInternalServerError(err.to_string())
            }
        }
    }
}

/// API endpoint to delete a `MoosicBox` profile, along with its library and
/// settings.
///
/// The profile the request comes from (its `moosicbox-profile`) can't be
/// deleted, and neither can the only profile, so there's always one to use.
/// It can't be reached through the tunnel.
///
/// # Errors
///
/// * If `confirm` isn't `true`
/// * If the request doesn't say which profile it comes from
/// * If the request comes through the tunnel
/// * If the profile is the one the request comes from, or the only one
/// * If there's no profile by that name
/// * If a database error occurs while deleting the profile
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Config"],
        delete,
        path = "/profiles",
        description = "Delete a MoosicBox profile other than the one in use, with its library and settings",
        params(
            ("moosicbox-profile" = String, Header, description = "The MoosicBox profile in use, which can't be deleted"),
            ("name" = String, Query, description = "The name of the profile to delete"),
            ("confirm" = bool, Query, description = "Must be true"),
        ),
        responses(
            (
                status = 200,
                description = "The deleted MoosicBox profile",
                body = ApiProfile,
            ),
            (status = 400, description = "Not confirmed"),
            (status = 404, description = "No profile by that name"),
            (status = 409, description = "The profile is in use, or the only one"),
        )
    )
)]
#[route("/profiles", method = "DELETE")]
pub async fn delete_profile_endpoint(
    query: web::Query<DeleteProfileQuery>,
    active: ProfileNameUnverified,
    db: ConfigDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<ApiProfile>> {
    if !query.confirm {
        return Err(ErrorBadRequest(
            "Deleting a profile deletes its library and settings; send confirm=true to do it",
        ));
    }

    Ok(Json(
        crate::delete_other_profile(&db, &query.name, &active.0)
            .await?
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use actix_web::{App, http::StatusCode, test};
    use moosicbox_schema::get_sqlite_config_migrations;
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

    async fn profile_names(db: &ConfigDatabase) -> Vec<String> {
        crate::get_profiles(db)
            .await
            .unwrap()
            .into_iter()
            .map(|profile| profile.name)
            .collect()
    }

    #[actix_web::test]
    async fn a_profile_that_cannot_be_set_up_is_not_kept() {
        let db = config_db().await;
        moosicbox_profiles::events::on_profiles_updated_event(|added, _| {
            let fails = added.iter().any(|x| x == "cannot be set up");
            async move {
                if fails {
                    return Err(Box::new(std::io::Error::other("no room"))
                        as moosicbox_profiles::events::BoxErrorSend);
                }
                Ok(())
            }
        })
        .await;

        for _ in 0..2 {
            let error = crate::upsert_profile(&db, "cannot be set up")
                .await
                .unwrap_err();
            assert_eq!(
                error.to_string(),
                "Failed to set up profile 'cannot be set up': no room"
            );
            assert_eq!(profile_names(&db).await, Vec::<String>::new());
        }
        crate::upsert_profile(&db, "fine").await.unwrap();
        assert_eq!(profile_names(&db).await, vec!["fine"]);
    }

    #[actix_web::test]
    async fn existing_profiles_with_odd_names_are_kept_and_can_be_deleted() {
        let db = config_db().await;
        crate::db::create_profile(&db, "home").await.unwrap();
        crate::db::create_profile(&db, "./home").await.unwrap();

        let odd = crate::upsert_profile(&db, "./home").await.unwrap();
        assert_eq!(odd.name, "./home");
        crate::delete_other_profile(&db, "./home", "home")
            .await
            .unwrap();
        assert_eq!(profile_names(&db).await, vec!["home"]);
    }

    fn delete(query: &str, active: &str) -> test::TestRequest {
        test::TestRequest::delete()
            .uri(&format!("/config/profiles?{query}"))
            .insert_header(("moosicbox-profile", active.to_string()))
    }

    // One test, since the config database the endpoint uses is global
    #[actix_web::test]
    async fn deleting_a_profile_needs_confirming_and_keeps_one_to_use() {
        let db = config_db().await;
        switchy_database::config::init(db.database.clone());
        crate::create_profile(&db, "home").await.unwrap();
        crate::create_profile(&db, "guest").await.unwrap();

        let app =
            test::init_service(App::new().service(bind_services(web::scope("/config")))).await;

        let response = test::call_service(&app, delete("name=guest", "home").to_request()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = test::call_service(
            &app,
            delete("name=guest&confirm=true", "home")
                .insert_header(("user-agent", "MOOSICBOX_TUNNEL"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response =
            test::call_service(&app, delete("name=home&confirm=true", "home").to_request()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);

        let response = test::call_service(
            &app,
            delete("name=nobody&confirm=true", "home").to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        assert_eq!(profile_names(&db).await, vec!["home", "guest"]);

        let create = |query: &str| {
            test::TestRequest::post()
                .uri(&format!("/config/profiles?{query}"))
                .to_request()
        };
        for (query, status) in [
            ("name=./home", StatusCode::BAD_REQUEST),
            ("name=Home", StatusCode::CONFLICT),
            ("name=home", StatusCode::OK),
        ] {
            let response = test::call_service(&app, create(query)).await;
            assert_eq!(response.status(), status, "{query}");
        }
        assert_eq!(profile_names(&db).await, vec!["home", "guest"]);

        let response =
            test::call_service(&app, delete("name=guest&confirm=true", "home").to_request()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let deleted: ApiProfile = test::read_body_json(response).await;
        assert_eq!(deleted.name, "guest");
        assert_eq!(profile_names(&db).await, vec!["home"]);

        // The last profile stays, even when asked from another profile
        let response =
            test::call_service(&app, delete("name=home&confirm=true", "guest").to_request()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(profile_names(&db).await, vec!["home"]);
    }
}
