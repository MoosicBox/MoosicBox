//! HTTP API endpoints for music library scanning.
//!
//! This module provides REST API endpoints for initiating scans, managing
//! scan origins, and configuring scan paths.

#![allow(clippy::needless_for_each)]

use std::str::FromStr;

use actix_web::{
    HttpResponse, Result, Scope, delete,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorInternalServerError},
    post,
    web::{self, Json},
};
use moosicbox_auth::NonTunnelRequestAuthorized;
use moosicbox_media_api::MediaApis;
#[cfg(feature = "local")]
use moosicbox_music_api::SourceToMusicApi as _;
#[cfg(feature = "local")]
use moosicbox_music_models::ApiSource;
#[cfg(feature = "local")]
use moosicbox_os_interop::path::to_native_path;
#[cfg(feature = "watch")]
use moosicbox_profiles::api::ProfileName;
use serde::Deserialize;
use serde_json::Value;
use switchy_database::profiles::LibraryDatabase;

use crate::{
    ScanOrigin, disable_scan_origin, enable_scan_origin,
    models::api::{
        ApiFailedScanOrigin, ApiScanIssue, ApiScanIssueKind, ApiScanIssues, ApiScanReport,
    },
    report::{ScanIssue, ScanIssueKind, ScanReport},
    run_scan,
};

/// Validates a path to prevent path traversal attacks.
///
/// This function canonicalizes the path and checks for common path traversal patterns.
/// Returns the canonicalized path string if valid, or an error if the path is unsafe.
///
/// # Errors
///
/// * If the path contains traversal sequences like `..`
/// * If the path cannot be canonicalized (doesn't exist or isn't accessible)
#[cfg(feature = "local")]
fn validate_path(path: &str) -> Result<String, actix_web::Error> {
    // Check for obvious path traversal patterns in the raw input
    if path.contains("..") {
        return Err(ErrorBadRequest("Path traversal detected: '..' not allowed"));
    }

    // Canonicalize the path to resolve symlinks and normalize the path
    let path_buf = std::path::Path::new(path);
    let canonical = path_buf
        .canonicalize()
        .map_err(|e| ErrorBadRequest(format!("Invalid path: {e}")))?;

    // Convert back to string and verify no traversal occurred
    let canonical_str = canonical
        .to_str()
        .ok_or_else(|| ErrorBadRequest("Path contains invalid UTF-8"))?;

    // Double-check the canonicalized path doesn't contain traversal patterns
    if canonical_str.contains("..") {
        return Err(ErrorBadRequest(
            "Path traversal detected after canonicalization",
        ));
    }

    Ok(canonical_str.to_string())
}

/// Binds all scan-related API endpoints to an Actix-Web scope.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    let scope = scope
        .service(run_scan_endpoint)
        .service(start_scan_endpoint)
        .service(enable_scan_origin_endpoint)
        .service(disable_scan_origin_endpoint);

    #[cfg(feature = "local")]
    let scope = scope
        .service(get_scan_origins_endpoint)
        .service(run_scan_path_endpoint)
        .service(get_scan_paths_endpoint)
        .service(add_scan_path_endpoint)
        .service(estimate_scan_path_endpoint)
        .service(get_scan_path_removal_endpoint)
        .service(remove_scan_path_endpoint)
        .service(get_scan_settings_endpoint)
        .service(update_scan_settings_endpoint)
        .service(get_scan_issues_endpoint);

    scope
}

impl From<ScanIssue> for ApiScanIssue {
    fn from(value: ScanIssue) -> Self {
        Self {
            path: value.path,
            kind: match value.kind {
                ScanIssueKind::Skipped => ApiScanIssueKind::Skipped,
                ScanIssueKind::Failed => ApiScanIssueKind::Failed,
            },
            reason: value.reason,
        }
    }
}

impl From<ScanReport> for ApiScanReport {
    fn from(value: ScanReport) -> Self {
        Self {
            success: value.failed_origins.is_empty(),
            scanned: value.scanned,
            skipped: value.skipped(),
            failed: value.failed(),
            issues: value
                .issues
                .into_values()
                .take(ApiScanIssues::MAX_LIMIT)
                .map(Into::into)
                .collect(),
            failed_origins: value
                .failed_origins
                .into_iter()
                .map(|x| ApiFailedScanOrigin {
                    origin: x.origin.to_string(),
                    error: x.error,
                })
                .collect(),
        }
    }
}

#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Scan")),
    paths(
        run_scan_endpoint,
        start_scan_endpoint,
        run_scan_path_endpoint,
        get_scan_origins_endpoint,
        enable_scan_origin_endpoint,
        disable_scan_origin_endpoint,
        get_scan_paths_endpoint,
        add_scan_path_endpoint,
        estimate_scan_path_endpoint,
        get_scan_path_removal_endpoint,
        remove_scan_path_endpoint,
        get_scan_settings_endpoint,
        update_scan_settings_endpoint,
        get_scan_issues_endpoint,
    ),
    components(schemas(
        ScanOrigin,
        ApiFailedScanOrigin,
        ApiScanIssue,
        ApiScanIssueKind,
        ApiScanIssues,
        ApiScanReport,
        crate::models::api::ApiScanPath,
        crate::models::api::ApiScanPathEstimate,
        crate::models::api::ApiScanPathRemoval,
        crate::models::api::ApiScanSettings,
    ))
)]
/// `OpenAPI` documentation structure for scan endpoints.
pub struct Api;

/// Query parameters for scan endpoints.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ScanQuery {
    /// Comma-separated list of scan origins to scan.
    origins: Option<String>,
    /// Whether to read local files that haven't changed too.
    #[serde(default)]
    full: bool,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        post,
        path = "/run-scan",
        description = "Run a scan for the specified origin(s)",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("origins" = Option<String>, Query, description = "Comma-separated list of ScanOrigins"),
            ("full" = Option<bool>, Query, description = "Whether to read local files that haven't changed too"),
        ),
        responses(
            (
                status = 200,
                description = "Every origin was scanned; the report says which files were left out",
                body = ApiScanReport,
            ),
            (
                status = 500,
                description = "An origin couldn't be scanned; the report says which, and what came of the others",
                body = ApiScanReport,
            )
        )
    )
)]
/// Runs a synchronous scan for the specified origin(s), blocking until complete.
///
/// It answers with an [`ApiScanReport`], with status 500 when an origin
/// couldn't be scanned.
///
/// # Errors
///
/// * If any provided scan origin string cannot be parsed
/// * If the enabled scan origins cannot be retrieved
#[post("/run-scan")]
pub async fn run_scan_endpoint(
    query: web::Query<ScanQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
    _: NonTunnelRequestAuthorized,
) -> Result<HttpResponse> {
    let music_apis = media_apis.music_apis();
    let origins = query
        .origins
        .as_ref()
        .map(|origins| {
            origins
                .split(',')
                .map(str::trim)
                .map(|s| {
                    ScanOrigin::from_str(s)
                        .map_err(|_e| ErrorBadRequest(format!("Invalid ScanOrigin value: {s}")))
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;

    let report = run_scan(origins, &db, music_apis, query.full)
        .await
        .map_err(|e| {
            log::error!("Failed to scan: {e:?}");
            ErrorInternalServerError("Failed to scan")
        })?;
    let report = ApiScanReport::from(report);

    Ok(if report.success {
        HttpResponse::Ok().json(report)
    } else {
        HttpResponse::InternalServerError().json(report)
    })
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        post,
        path = "/start-scan",
        description = "Start a scan for the specified origin(s)",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("origins" = Option<String>, Query, description = "Comma-separated list of ScanOrigins"),
            ("full" = Option<bool>, Query, description = "Whether to read local files that haven't changed too"),
        ),
        responses(
            (
                status = 200,
                description = "The scan has successfully started",
                body = Value,
            )
        )
    )
)]
/// Starts an asynchronous scan for the specified origin(s) in the background.
///
/// # Errors
///
/// * If any provided scan origin string cannot be parsed
#[post("/start-scan")]
pub async fn start_scan_endpoint(
    query: web::Query<ScanQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Value>> {
    let music_apis = media_apis.music_apis();
    let origins = query
        .origins
        .as_ref()
        .map(|origins| {
            origins
                .split(',')
                .map(str::trim)
                .map(|s| {
                    ScanOrigin::from_str(s)
                        .map_err(|_e| ErrorBadRequest(format!("Invalid ScanOrigin value: {s}")))
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;

    switchy_async::runtime::Handle::current().spawn_with_name("scan", async move {
        // An origin that can't be scanned is logged as it fails
        if let Err(e) = run_scan(origins, &db, music_apis, query.full).await {
            moosicbox_assert::die_or_error!("Scan error: {e:?}");
        }
    });

    Ok(Json(serde_json::json!({"success": true})))
}

/// Query parameters for local path scan endpoint.
#[cfg(feature = "local")]
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ScanPathQuery {
    /// Filesystem path to scan.
    path: String,
    /// Whether to read files that haven't changed too.
    #[serde(default)]
    full: bool,
}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        post,
        path = "/run-scan-path",
        description = "Run a local scan on the specific path",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("path" = String, Query, description = "Local file path to scan"),
            ("full" = Option<bool>, Query, description = "Whether to read local files that haven't changed too"),
        ),
        responses(
            (
                status = 200,
                description = "The path was scanned; the report says which files were left out",
                body = ApiScanReport,
            )
        )
    )
)]
/// Runs a local filesystem scan on a specific path.
///
/// # Errors
///
/// * If the provided path is invalid or unsafe
/// * If the scan operation fails
#[post("/run-scan-path")]
pub async fn run_scan_path_endpoint(
    query: web::Query<ScanPathQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<ApiScanReport>> {
    let music_apis = media_apis.music_apis();
    // Validate and canonicalize the path to prevent path traversal attacks
    let validated_path = validate_path(&query.path)?;

    let scanner = crate::Scanner::new(crate::event::ScanTask::Local {
        paths: vec![validated_path],
    })
    .with_full_rescan(query.full);

    let report = scanner.scan(music_apis, &db).await.map_err(|e| {
        log::error!("Failed to scan: {e:?}");
        ErrorInternalServerError("Failed to scan")
    })?;

    Ok(Json(report.into()))
}

/// Query parameters for the get scan origins endpoint.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetScanOriginsQuery {}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        get,
        path = "/scan-origins",
        description = "Get the enabled scan origins",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (
                status = 200,
                description = "The enabled scan origins",
                body = Value,
            )
        )
    )
)]
/// Retrieves all enabled scan origins.
///
/// # Errors
///
/// * If the enabled scan origins cannot be retrieved
#[actix_web::get("/scan-origins")]
pub async fn get_scan_origins_endpoint(
    _query: web::Query<GetScanOriginsQuery>,
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Value>> {
    let origins = crate::get_scan_origins(&db).await.map_err(|e| {
        log::error!("Failed to get scan origins: {e:?}");
        ErrorInternalServerError("Failed to get scan origins")
    })?;

    Ok(Json(serde_json::json!({"origins": origins})))
}

/// Query parameters for the enable scan origin endpoint.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct EnableScanOriginQuery {
    /// The scan origin to enable.
    origin: ScanOrigin,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        post,
        path = "/scan-origins",
        description = "Enable a scan origin",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("origin" = ScanOrigin, Query, description = "ScanOrigin to enable"),
        ),
        responses(
            (
                status = 200,
                description = "The ScanOrigin was successfully enabled",
                body = Value,
            )
        )
    )
)]
/// Enables a scan origin for future scans.
///
/// # Errors
///
/// * If the scan origin cannot be enabled
#[post("/scan-origins")]
pub async fn enable_scan_origin_endpoint(
    query: web::Query<EnableScanOriginQuery>,
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Value>> {
    enable_scan_origin(&db, &query.origin).await.map_err(|e| {
        log::error!("Failed to enable scan origin: {e:?}");
        ErrorInternalServerError("Failed to enable scan origin")
    })?;

    Ok(Json(serde_json::json!({"success": true})))
}

/// Query parameters for the disable scan origin endpoint.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DisableScanOriginQuery {
    /// The scan origin to disable.
    origin: ScanOrigin,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        delete,
        path = "/scan-origins",
        description = "Disable a scan origin",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("origin" = ScanOrigin, Query, description = "ScanOrigin to disable"),
        ),
        responses(
            (
                status = 200,
                description = "The ScanOrigin was successfully disabled",
                body = Value,
            )
        )
    )
)]
/// Disables a scan origin to prevent future scans.
///
/// # Errors
///
/// * If the scan origin cannot be disabled
#[delete("/scan-origins")]
pub async fn disable_scan_origin_endpoint(
    query: web::Query<DisableScanOriginQuery>,
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Value>> {
    disable_scan_origin(&db, &query.origin).await.map_err(|e| {
        log::error!("Failed to disable scan origin: {e:?}");
        ErrorInternalServerError("Failed to disable scan origin")
    })?;

    Ok(Json(serde_json::json!({"success": true})))
}

#[cfg(feature = "local")]
/// Query parameters for the get scan paths endpoint.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetScanPathsQuery {}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        get,
        path = "/scan-paths",
        description = "Get the enabled local scan paths",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (
                status = 200,
                description = "The enabled local scan paths",
                body = Vec<crate::models::api::ApiScanPath>,
            )
        )
    )
)]
/// Retrieves all enabled local filesystem scan paths.
///
/// # Errors
///
/// * If the scan paths cannot be retrieved
#[actix_web::get("/scan-paths")]
pub async fn get_scan_paths_endpoint(
    _query: web::Query<GetScanPathsQuery>,
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Vec<crate::models::api::ApiScanPath>>> {
    let paths = crate::get_scan_paths(&db)
        .await
        .map_err(|e| {
            log::error!("Failed to get scan paths: {e:?}");
            ErrorInternalServerError("Failed to get scan paths")
        })?
        .into_iter()
        .map(|x| crate::models::api::ApiScanPath { path: x })
        .collect();

    Ok(Json(paths))
}

#[cfg(feature = "local")]
/// Query parameters for the add scan path endpoint.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AddScanPathQuery {
    /// The filesystem path to add.
    path: String,
}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        post,
        path = "/scan-paths",
        description = "Enable a local scan path",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("path" = String, Query, description = "Local scan path to enable"),
        ),
        responses(
            (
                status = 200,
                description = "The local scan path was successfully enabled",
                body = Value,
            )
        )
    )
)]
/// Enables a local filesystem path for scanning.
///
/// # Errors
///
/// * If the provided path is invalid or unsafe
/// * If the scan path cannot be enabled
#[post("/scan-paths")]
pub async fn add_scan_path_endpoint(
    query: web::Query<AddScanPathQuery>,
    db: LibraryDatabase,
    #[cfg(feature = "watch")] profile: ProfileName,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Value>> {
    // Validate and canonicalize the path to prevent path traversal attacks
    let validated_path = validate_path(&to_native_path(&query.path))?;

    crate::add_scan_path(&db, &validated_path)
        .await
        .map_err(|e| {
            log::error!("Failed to add scan path: {e:?}");
            ErrorInternalServerError("Failed to add scan path")
        })?;

    #[cfg(feature = "watch")]
    watch_scan_paths(&profile, &db).await;

    Ok(Json(serde_json::json!({"success": true})))
}

#[cfg(feature = "local")]
/// Query parameters for the scan path estimate endpoint.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct EstimateScanPathQuery {
    /// The filesystem path to estimate.
    path: String,
}

/// The most files counted before a folder is called very large.
#[cfg(feature = "local")]
const ESTIMATE_MAX_FILES: u64 = crate::models::api::ApiScanPathEstimate::LARGE_FILE_COUNT;
/// The longest a folder is counted for before it's called very large.
#[cfg(feature = "local")]
const ESTIMATE_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(feature = "local")]
impl From<crate::local::FolderEstimate> for crate::models::api::ApiScanPathEstimate {
    fn from(value: crate::local::FolderEstimate) -> Self {
        Self {
            files: value.files,
            music_files: value.music_files,
            bytes: value.bytes,
            complete: value.complete,
        }
    }
}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        get,
        path = "/scan-path-estimate",
        description = "Quickly count the files in a folder, to warn before adding a very large one as a scan path",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("path" = String, Query, description = "Local folder to count"),
        ),
        responses(
            (
                status = 200,
                description = "What the folder holds, counted up to a limit on files and time",
                body = crate::models::api::ApiScanPathEstimate,
            )
        )
    )
)]
/// Quickly counts the files in a folder, up to a limit on files and time, so
/// a client can warn before adding a very large folder as a scan path.
///
/// # Errors
///
/// * If the provided path is invalid or unsafe
/// * If the count can't be run
#[actix_web::get("/scan-path-estimate")]
pub async fn estimate_scan_path_endpoint(
    query: web::Query<EstimateScanPathQuery>,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<crate::models::api::ApiScanPathEstimate>> {
    let path = std::path::PathBuf::from(validate_path(&to_native_path(&query.path))?);

    let estimate = switchy_async::runtime::Handle::current()
        .spawn_blocking_with_name("scan: estimate_scan_path", move || {
            crate::local::estimate_folder(&path, ESTIMATE_MAX_FILES, ESTIMATE_TIME_LIMIT)
        })
        .await
        .map_err(|e| {
            log::error!("Failed to estimate scan path: {e:?}");
            ErrorInternalServerError("Failed to count the folder")
        })?;

    Ok(Json(estimate.into()))
}

#[cfg(feature = "local")]
/// Query parameters for the remove scan path endpoint.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RemoveScanPathQuery {
    /// The filesystem path to remove.
    path: String,
}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        get,
        path = "/scan-path-removal",
        description = "Get what removing a local scan path would do to the library, to ask before doing it",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("path" = String, Query, description = "Local scan path that could be removed"),
        ),
        responses(
            (
                status = 200,
                description = "How many tracks would leave the library, and when they'd be deleted from it",
                body = crate::models::api::ApiScanPathRemoval,
            )
        )
    )
)]
/// Counts the tracks that removing a scan path would take out of the
/// library's listings, so a client can ask before removing it. It changes
/// nothing.
///
/// # Errors
///
/// * If the tracks can't be read from the database
#[actix_web::get("/scan-path-removal")]
pub async fn get_scan_path_removal_endpoint(
    query: web::Query<RemoveScanPathQuery>,
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<crate::models::api::ApiScanPathRemoval>> {
    let tracks = crate::missing::tracks_only_in(&db, std::path::Path::new(&query.path))
        .await
        .map_err(|e| {
            log::error!("Failed to count the scan path's tracks: {e:?}");
            ErrorInternalServerError("Failed to count the scan path's tracks")
        })?;

    Ok(Json(crate::models::api::ApiScanPathRemoval {
        tracks: tracks.len() as u64,
        purge_after_days: crate::missing::purge_after_days(),
    }))
}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        delete,
        path = "/scan-paths",
        description = "Disable a local scan path",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("path" = String, Query, description = "Local scan path to disable"),
        ),
        responses(
            (
                status = 200,
                description = "The local scan path was successfully disabled",
                body = Value,
            )
        )
    )
)]
/// Disables a local filesystem path to prevent scanning. Its tracks that are
/// in no other scan path leave the library's listings and search.
///
/// # Errors
///
/// * If the scan path cannot be disabled
#[delete("/scan-paths")]
pub async fn remove_scan_path_endpoint(
    query: web::Query<RemoveScanPathQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
    #[cfg(feature = "watch")] profile: ProfileName,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Value>> {
    crate::remove_scan_path(&db, &query.path)
        .await
        .map_err(|e| {
            log::error!("Failed to remove scan path: {e:?}");
            ErrorInternalServerError("Failed to remove scan path")
        })?;

    // What the library's music API remembers of its tracks is out of date
    if let Some(api) = media_apis.music_apis().get(&ApiSource::library()) {
        api.clear_cache().await;
    }

    #[cfg(feature = "watch")]
    watch_scan_paths(&profile, &db).await;

    Ok(Json(serde_json::json!({"success": true})))
}

/// Starts or stops watching `profile`'s scan paths to match its settings,
/// logging rather than failing when it can't.
#[cfg(feature = "watch")]
async fn watch_scan_paths(profile: &ProfileName, db: &LibraryDatabase) {
    if let Err(e) = crate::watch::refresh(profile.as_ref(), db).await {
        log::error!("Failed to watch the scan paths for changes: {e:?}");
    }
}

/// Query parameters for the scan issues endpoint.
#[cfg(feature = "local")]
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetScanIssuesQuery {
    /// The most to list.
    limit: Option<usize>,
}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        get,
        path = "/issues",
        description = "Get the first local files and folders that scans left out, and why",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("limit" = Option<usize>, Query, description = "The most to list: 100 unless given, and up to 1000"),
        ),
        responses(
            (
                status = 200,
                description = "What the last scan of each folder left out, in path order, and how much there is in all",
                body = ApiScanIssues,
            )
        )
    )
)]
/// Retrieves the first local files and folders that the last scan of their
/// folder left out, and why, with how many there are in all.
///
/// # Errors
///
/// * If reading them from the database fails
#[actix_web::get("/issues")]
pub async fn get_scan_issues_endpoint(
    query: web::Query<GetScanIssuesQuery>,
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<ApiScanIssues>> {
    let limit = query
        .limit
        .unwrap_or(ApiScanIssues::DEFAULT_LIMIT)
        .min(ApiScanIssues::MAX_LIMIT);
    let failed = |e| {
        log::error!("Failed to get scan issues: {e:?}");
        ErrorInternalServerError("Failed to get scan issues")
    };
    let issues = crate::db::get_scan_issues(&db, limit)
        .await
        .map_err(failed)?;
    let total = crate::db::count_scan_issues(&db).await.map_err(failed)?;

    Ok(Json(ApiScanIssues {
        issues: issues.into_iter().map(Into::into).collect(),
        total,
    }))
}

#[cfg(feature = "local")]
impl From<crate::db::models::ScanSettings> for crate::models::api::ApiScanSettings {
    fn from(value: crate::db::models::ScanSettings) -> Self {
        Self {
            auto_scan: value.auto_scan,
        }
    }
}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        get,
        path = "/settings",
        description = "Get how the library is scanned",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (
                status = 200,
                description = "How the library is scanned",
                body = crate::models::api::ApiScanSettings,
            )
        )
    )
)]
/// Retrieves how the library is scanned.
///
/// # Errors
///
/// * If reading the settings from the database fails
#[actix_web::get("/settings")]
pub async fn get_scan_settings_endpoint(
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<crate::models::api::ApiScanSettings>> {
    let settings = crate::db::get_scan_settings(&db).await.map_err(|e| {
        log::error!("Failed to get scan settings: {e:?}");
        ErrorInternalServerError("Failed to get scan settings")
    })?;

    Ok(Json(settings.into()))
}

/// Query parameters for the update scan settings endpoint. Settings left
/// out are kept.
#[cfg(feature = "local")]
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateScanSettingsQuery {
    /// Whether to watch the local scan paths and scan the folders whose
    /// files change.
    auto_scan: Option<bool>,
}

#[cfg(feature = "local")]
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Scan"],
        post,
        path = "/settings",
        description = "Change how the library is scanned",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("autoScan" = Option<bool>, Query, description = "Whether to watch the local scan paths and scan the folders whose files change"),
        ),
        responses(
            (
                status = 200,
                description = "The settings, changed",
                body = crate::models::api::ApiScanSettings,
            )
        )
    )
)]
/// Changes how the library is scanned. Settings left out of the query are
/// kept. Turning `autoScan` on starts watching the local scan paths, and
/// turning it off stops.
///
/// # Errors
///
/// * If reading or saving the settings in the database fails
/// * If the scan paths can't be watched
#[post("/settings")]
pub async fn update_scan_settings_endpoint(
    query: web::Query<UpdateScanSettingsQuery>,
    db: LibraryDatabase,
    #[cfg(feature = "watch")] profile: ProfileName,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<crate::models::api::ApiScanSettings>> {
    let mut settings = crate::db::get_scan_settings(&db).await.map_err(|e| {
        log::error!("Failed to get scan settings: {e:?}");
        ErrorInternalServerError("Failed to get scan settings")
    })?;
    if let Some(auto_scan) = query.auto_scan {
        settings.auto_scan = auto_scan;
    }
    crate::db::set_scan_settings(&db, settings)
        .await
        .map_err(|e| {
            log::error!("Failed to save scan settings: {e:?}");
            ErrorInternalServerError("Failed to save scan settings")
        })?;

    #[cfg(feature = "watch")]
    crate::watch::refresh(profile.as_ref(), &db)
        .await
        .map_err(|e| {
            log::error!("Failed to watch the scan paths for changes: {e:?}");
            ErrorInternalServerError("Failed to watch the scan paths for changes")
        })?;

    Ok(Json(settings.into()))
}
