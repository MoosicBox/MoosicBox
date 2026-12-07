//! The `/youtube` HTTP endpoints for the stream extractor and its binary.
//!
//! * `GET /status`: whether yt-dlp runs (version, JavaScript runtimes, the
//!   outdated flag), where it comes from, and how requests are
//!   authenticated ([`YoutubeStatus`])
//! * `GET /provisioning`: where yt-dlp comes from ([`ProvisioningStatus`])
//! * `PUT /provisioning`: sets the profile's provisioning (installing a
//!   managed binary first, and saving only once it is in place)
//! * `DELETE /provisioning`: clears the profile's provisioning, so the
//!   config file, the environment, or the default decides
//! * `POST /provisioning/update`: checks a managed install's release now
//!
//! The handlers read the profile's settings (`youtube_config`) through the
//! `moosicbox-profile` request header and share a [`YoutubeApiState`], which
//! the server registers as `web::Data` and binds with [`bind_services`]
//! (spec/youtube Phase 8).

#![allow(clippy::needless_for_each)]
#![allow(clippy::module_name_repetitions)]

use std::sync::Arc;

use actix_web::{
    HttpResponse, ResponseError, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    http::StatusCode,
    route,
    web::{self, Json},
};
use moosicbox_youtube_models::{
    config::{YoutubeConfig, YoutubeConfigError, YoutubeConfigLayer},
    extract::ExtractorStatus,
    status::{AuthStatus, ProvisioningStatus, YoutubeStatus},
    ytdlp::{UpdateOutcome, YtDlpProvisioning},
};
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;

use crate::{
    config::{LoadYoutubeConfigError, env_layer, resolve_config},
    db::{
        GetYoutubeConfigError, SaveYoutubeConfigError, get_youtube_config, save_youtube_settings,
    },
    extract::{
        StreamCache, StreamExtractor as _,
        ytdlp::{
            YtDlpExtractor,
            provision::{ProvisionError, YtDlpProvisioner, install::unix_now},
        },
    },
};

/// What the `/youtube` handlers share.
#[derive(Debug, Clone)]
pub struct YoutubeApiState {
    provisioner: Arc<YtDlpProvisioner>,
    file_layer: Option<YoutubeConfigLayer>,
    stream_cache: Option<Arc<StreamCache>>,
}

impl YoutubeApiState {
    /// State using `provisioner` for yt-dlp, with no config-file settings.
    #[must_use]
    pub const fn new(provisioner: Arc<YtDlpProvisioner>) -> Self {
        Self {
            provisioner,
            file_layer: None,
            stream_cache: None,
        }
    }

    /// This state with the config file's `services.youtube` settings, the
    /// lowest settings layer.
    #[must_use]
    pub fn with_file_layer(mut self, layer: Option<YoutubeConfigLayer>) -> Self {
        self.file_layer = layer;
        self
    }

    /// This state reporting `cache`'s outdated flag in the status.
    #[must_use]
    pub fn with_stream_cache(mut self, cache: Arc<StreamCache>) -> Self {
        self.stream_cache = Some(cache);
        self
    }

    /// The provisioner.
    #[must_use]
    pub const fn provisioner(&self) -> &Arc<YtDlpProvisioner> {
        &self.provisioner
    }
}

/// Why a `/youtube` request failed.
#[derive(Debug, Error)]
pub enum YoutubeApiError {
    /// The merged settings are invalid
    #[error(transparent)]
    InvalidConfig(#[from] YoutubeConfigError),
    /// The stored settings couldn't be read
    #[error(transparent)]
    Read(#[from] GetYoutubeConfigError),
    /// The settings couldn't be saved
    #[error(transparent)]
    Save(#[from] SaveYoutubeConfigError),
    /// yt-dlp couldn't be installed or updated
    #[error(transparent)]
    Provision(#[from] ProvisionError),
    /// An update was asked of a provisioning that isn't managed
    #[error("yt-dlp isn't managed ({0}), so there is nothing to update")]
    NotManaged(&'static str),
}

impl From<LoadYoutubeConfigError> for YoutubeApiError {
    fn from(error: LoadYoutubeConfigError) -> Self {
        match error {
            LoadYoutubeConfigError::Config(error) => Self::InvalidConfig(error),
            LoadYoutubeConfigError::Database(error) => Self::Read(error),
        }
    }
}

impl ResponseError for YoutubeApiError {
    fn status_code(&self) -> StatusCode {
        match self {
            Self::InvalidConfig(_)
            | Self::NotManaged(_)
            | Self::Provision(ProvisionError::UnsupportedPlatform { .. }) => {
                StatusCode::BAD_REQUEST
            }
            Self::Provision(
                ProvisionError::Fetch(_)
                | ProvisionError::InvalidChecksums(_)
                | ProvisionError::MissingChecksum { .. }
                | ProvisionError::ChecksumMismatch { .. }
                | ProvisionError::TooLarge { .. }
                | ProvisionError::BrokenBinary { .. },
            ) => StatusCode::BAD_GATEWAY,
            Self::Read(_) | Self::Save(_) | Self::Provision(ProvisionError::Io { .. }) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }

    fn error_response(&self) -> HttpResponse {
        HttpResponse::build(self.status_code()).json(serde_json::json!({
            "error": self.to_string(),
        }))
    }
}

/// The profile's settings: the stored row's settings layer, and the
/// effective settings with the file and environment layers under it.
async fn profile_config(
    state: &YoutubeApiState,
    db: &LibraryDatabase,
) -> Result<(YoutubeConfig, crate::db::YoutubeConfigRow), YoutubeApiError> {
    let row = get_youtube_config(db).await?.unwrap_or_default();
    let config = resolve_config(
        state.file_layer.clone(),
        env_layer()?,
        Some(row.settings.clone()),
    )?;
    Ok((config, row))
}

fn provisioning_status(
    state: &YoutubeApiState,
    config: &YoutubeConfig,
    profile_setting: Option<YtDlpProvisioning>,
) -> ProvisioningStatus {
    let provisioner = &state.provisioner;
    ProvisioningStatus {
        program: provisioner.program(&config.ytdlp).display().to_string(),
        managed: provisioner.managed_install(&config.ytdlp),
        auto_updating: match &config.ytdlp {
            YtDlpProvisioning::Managed { channel, .. } => provisioner.is_auto_updating(*channel),
            YtDlpProvisioning::System | YtDlpProvisioning::Path { .. } => false,
        },
        provisioning: config.ytdlp.clone(),
        profile_setting,
    }
}

/// Whether yt-dlp runs, where it comes from, and how requests are
/// authenticated, for the profile in `db`.
///
/// # Errors
///
/// * [`YoutubeApiError::Read`] if the stored settings can't be read
/// * [`YoutubeApiError::InvalidConfig`] if the merged settings are invalid
pub async fn youtube_status(
    state: &YoutubeApiState,
    db: &LibraryDatabase,
) -> Result<YoutubeStatus, YoutubeApiError> {
    let (config, row) = profile_config(state, db).await?;
    let extractor =
        YtDlpExtractor::with_config(state.provisioner.runner(&config.ytdlp), &config.extraction);
    let mut extractor: ExtractorStatus = extractor.status().await;
    if let Some(cache) = &state.stream_cache
        && cache.is_outdated()
    {
        extractor.outdated = true;
        extractor.error.get_or_insert_with(|| {
            "YouTube refused streams it extracted even after a fresh extraction: \
             yt-dlp may be outdated"
                .to_string()
        });
    }

    Ok(YoutubeStatus {
        extractor,
        auth: AuthStatus::new(&config, row.oauth.as_ref(), unix_now()),
        provisioning: provisioning_status(state, &config, row.settings.ytdlp),
    })
}

/// Where yt-dlp comes from for the profile in `db`.
///
/// # Errors
///
/// * [`YoutubeApiError::Read`] if the stored settings can't be read
/// * [`YoutubeApiError::InvalidConfig`] if the merged settings are invalid
pub async fn get_provisioning(
    state: &YoutubeApiState,
    db: &LibraryDatabase,
) -> Result<ProvisioningStatus, YoutubeApiError> {
    let (config, row) = profile_config(state, db).await?;
    Ok(provisioning_status(state, &config, row.settings.ytdlp))
}

/// Sets (or, with `None`, clears) the profile's provisioning.
///
/// The merged settings are validated and the result is put in place first
/// (installing a managed binary, starting or stopping its updater); the
/// setting is saved only once that worked.
///
/// # Errors
///
/// * [`YoutubeApiError::Read`] if the stored settings can't be read
/// * [`YoutubeApiError::InvalidConfig`] if the merged settings are invalid
/// * [`YoutubeApiError::Provision`] if a managed binary can't be installed
/// * [`YoutubeApiError::Save`] if the setting can't be saved
pub async fn set_provisioning(
    state: &YoutubeApiState,
    db: &LibraryDatabase,
    provisioning: Option<YtDlpProvisioning>,
) -> Result<ProvisioningStatus, YoutubeApiError> {
    let row = get_youtube_config(db).await?.unwrap_or_default();
    let settings = YoutubeConfigLayer {
        ytdlp: provisioning.clone(),
        ..row.settings
    };
    let config = resolve_config(
        state.file_layer.clone(),
        env_layer()?,
        Some(settings.clone()),
    )?;

    state.provisioner.apply(&config.ytdlp).await?;
    save_youtube_settings(db, &settings).await?;
    if let Some(cache) = &state.stream_cache {
        cache.reset_outdated();
    }
    log::debug!("set_provisioning: yt-dlp is now {}", config.ytdlp.kind());

    Ok(provisioning_status(state, &config, provisioning))
}

/// Checks the profile's managed yt-dlp release now, installing it if it is
/// new.
///
/// # Errors
///
/// * [`YoutubeApiError::Read`] if the stored settings can't be read
/// * [`YoutubeApiError::InvalidConfig`] if the merged settings are invalid
/// * [`YoutubeApiError::NotManaged`] if yt-dlp isn't a managed install
/// * [`YoutubeApiError::Provision`] if the check or install fails
pub async fn update_provisioning(
    state: &YoutubeApiState,
    db: &LibraryDatabase,
) -> Result<UpdateOutcome, YoutubeApiError> {
    let (config, _) = profile_config(state, db).await?;
    let YtDlpProvisioning::Managed { channel, .. } = config.ytdlp else {
        return Err(YoutubeApiError::NotManaged(config.ytdlp.kind()));
    };
    let outcome = state.provisioner.update(channel).await?;
    if outcome.changed()
        && let Some(cache) = &state.stream_cache
    {
        cache.reset_outdated();
    }
    Ok(outcome)
}

/// Binds the `/youtube` endpoints to `scope`. The server registers a
/// [`YoutubeApiState`] as `web::Data`.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(status_endpoint)
        .service(get_provisioning_endpoint)
        .service(set_provisioning_endpoint)
        .service(clear_provisioning_endpoint)
        .service(update_provisioning_endpoint)
}

/// `OpenAPI` documentation for the `/youtube` endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "YouTube")),
    paths(
        status_endpoint,
        get_provisioning_endpoint,
        set_provisioning_endpoint,
        clear_provisioning_endpoint,
        update_provisioning_endpoint,
    ),
    components(schemas(
        YoutubeStatus,
        ProvisioningStatus,
        AuthStatus,
        ExtractorStatus,
        YtDlpProvisioning,
        UpdateOutcome,
        moosicbox_youtube_models::status::CookieKind,
        moosicbox_youtube_models::status::PoTokenKind,
        moosicbox_youtube_models::status::OAuthStatus,
        moosicbox_youtube_models::ytdlp::ManagedInstall,
        moosicbox_youtube_models::ytdlp::ReleaseChannel,
    ))
)]
pub struct Api;

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        get,
        path = "/status",
        description = "Whether the stream extractor runs, where it comes from, and how requests are authenticated",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The YouTube provider's state", body = YoutubeStatus),
        )
    )
)]
#[route("/status", method = "GET")]
/// `GET /status`: [`youtube_status`].
///
/// # Errors
///
/// * Whatever [`youtube_status`] fails with
pub async fn status_endpoint(
    state: web::Data<YoutubeApiState>,
    db: LibraryDatabase,
) -> Result<Json<YoutubeStatus>> {
    Ok(Json(youtube_status(&state, &db).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        get,
        path = "/provisioning",
        description = "Where yt-dlp comes from",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The yt-dlp provisioning", body = ProvisioningStatus),
        )
    )
)]
#[route("/provisioning", method = "GET")]
/// `GET /provisioning`: [`get_provisioning`].
///
/// # Errors
///
/// * Whatever [`get_provisioning`] fails with
pub async fn get_provisioning_endpoint(
    state: web::Data<YoutubeApiState>,
    db: LibraryDatabase,
) -> Result<Json<ProvisioningStatus>> {
    Ok(Json(get_provisioning(&state, &db).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        put,
        path = "/provisioning",
        description = "Set the profile's yt-dlp provisioning, installing a managed binary first",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        request_body = YtDlpProvisioning,
        responses(
            (status = 200, description = "The new yt-dlp provisioning", body = ProvisioningStatus),
            (status = 400, description = "The settings are invalid"),
            (status = 502, description = "The managed binary couldn't be installed"),
        )
    )
)]
#[route("/provisioning", method = "PUT")]
/// `PUT /provisioning`: [`set_provisioning`] with the body.
///
/// # Errors
///
/// * Whatever [`set_provisioning`] fails with
pub async fn set_provisioning_endpoint(
    state: web::Data<YoutubeApiState>,
    db: LibraryDatabase,
    provisioning: Json<YtDlpProvisioning>,
) -> Result<Json<ProvisioningStatus>> {
    Ok(Json(
        set_provisioning(&state, &db, Some(provisioning.into_inner())).await?,
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        delete,
        path = "/provisioning",
        description = "Clear the profile's yt-dlp provisioning: the config file, the environment, or the default decides",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The yt-dlp provisioning now", body = ProvisioningStatus),
        )
    )
)]
#[route("/provisioning", method = "DELETE")]
/// `DELETE /provisioning`: [`set_provisioning`] with `None`.
///
/// # Errors
///
/// * Whatever [`set_provisioning`] fails with
pub async fn clear_provisioning_endpoint(
    state: web::Data<YoutubeApiState>,
    db: LibraryDatabase,
) -> Result<Json<ProvisioningStatus>> {
    Ok(Json(set_provisioning(&state, &db, None).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        post,
        path = "/provisioning/update",
        description = "Check the managed yt-dlp release now and install it if it is new",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "What the check did", body = UpdateOutcome),
            (status = 400, description = "yt-dlp isn't managed"),
            (status = 502, description = "The release couldn't be fetched or verified"),
        )
    )
)]
#[route("/provisioning/update", method = "POST")]
/// `POST /provisioning/update`: [`update_provisioning`].
///
/// # Errors
///
/// * Whatever [`update_provisioning`] fails with
pub async fn update_provisioning_endpoint(
    state: web::Data<YoutubeApiState>,
    db: LibraryDatabase,
) -> Result<Json<UpdateOutcome>> {
    Ok(Json(update_provisioning(&state, &db).await?))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::extract::ytdlp::provision::{FetchError, checksum::ChecksumsError};

    #[test]
    fn errors_map_to_statuses() {
        let cases: Vec<(YoutubeApiError, StatusCode)> = vec![
            (
                YoutubeApiError::NotManaged("SYSTEM"),
                StatusCode::BAD_REQUEST,
            ),
            (
                YoutubeApiError::InvalidConfig(YoutubeConfigError::InvalidValue {
                    name: "ytdlp.path",
                    reason: "is empty".into(),
                }),
                StatusCode::BAD_REQUEST,
            ),
            (
                ProvisionError::UnsupportedPlatform {
                    platform: "windows-arm".into(),
                }
                .into(),
                StatusCode::BAD_REQUEST,
            ),
            (
                ProvisionError::Fetch(FetchError::Status {
                    url: "u".into(),
                    status: 404,
                })
                .into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::InvalidChecksums(ChecksumsError { line: 1 }).into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::MissingChecksum {
                    asset: "yt-dlp_linux".into(),
                }
                .into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::ChecksumMismatch {
                    asset: "a".into(),
                    expected: "b".into(),
                    actual: "c".into(),
                }
                .into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::TooLarge { limit: 1 }.into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::BrokenBinary {
                    path: "/x".into(),
                    message: "m".into(),
                }
                .into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::Io {
                    action: "write",
                    path: "/x".into(),
                    source: std::io::Error::other("disk full"),
                }
                .into(),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                SaveYoutubeConfigError::OutOfRange {
                    column: "c",
                    value: u64::MAX,
                }
                .into(),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        ];
        for (error, status) in cases {
            assert_eq!(error.status_code(), status, "{error}");
            let response = error.error_response();
            assert_eq!(response.status(), status);
        }
    }

    #[cfg(feature = "openapi")]
    #[test]
    fn every_endpoint_is_documented() {
        use utoipa::OpenApi as _;

        let api = serde_json::to_value(Api::openapi()).unwrap();
        for (path, method) in [
            ("/status", "get"),
            ("/provisioning", "get"),
            ("/provisioning", "put"),
            ("/provisioning", "delete"),
            ("/provisioning/update", "post"),
        ] {
            assert!(
                api["paths"][path].get(method).is_some(),
                "{method} {path} missing"
            );
        }
        for schema in ["YoutubeStatus", "ProvisioningStatus", "UpdateOutcome"] {
            assert!(
                api["components"]["schemas"].get(schema).is_some(),
                "{schema} missing"
            );
        }
    }
}
