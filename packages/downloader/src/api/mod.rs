//! HTTP API endpoints for the download service.
//!
//! Provides REST API endpoints for managing downloads, download tasks, and download
//! locations via HTTP requests. Available when the `api` feature is enabled.

#![allow(clippy::needless_for_each)]

use std::{
    path::{Path, PathBuf},
    str::FromStr as _,
};

use crate::{
    CreateDownloadTasksError, DownloadApiSource, DownloadError, DownloadRequest,
    GetCreateDownloadTasksError, GetDownloadPathError,
    api::models::{
        ApiDownloadLocation, ApiDownloadTask, ApiDownloadTaskState, ApiDownloaderSettings,
    },
    db::{
        clear_download_history, create_download_location, delete_download_location,
        delete_download_task, get_download_locations, get_download_task, get_download_tasks,
        get_downloader_settings, models::DownloadTaskState, set_downloader_settings,
    },
    download, download_queue, existing_download_queue, get_download_path,
    partial::PartialDownload,
    queue::ProcessDownloadQueueError,
};
use actix_web::{
    Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorInternalServerError, ErrorNotFound},
    route,
    web::{self, Json},
};
use moosicbox_auth::NonTunnelRequestAuthorized;
use moosicbox_media_api::MediaApis;
use moosicbox_music_api::models::AudioQualityTier;
use moosicbox_music_models::{
    ApiSource,
    id::{Id, parse_id_ranges},
};
use moosicbox_os_interop::path::to_native_path;
use moosicbox_paging::Page;
use moosicbox_profiles::api::ProfileName;
use serde::Deserialize;
use serde_json::Value;
use switchy_database::profiles::LibraryDatabase;

pub mod models;

/// Binds download API service endpoints to an actix-web scope.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(download_endpoint)
        .service(retry_download_endpoint)
        .service(cancel_download_endpoint)
        .service(delete_download_endpoint)
        .service(clear_download_history_endpoint)
        .service(download_tasks_endpoint)
        .service(get_download_locations_endpoint)
        .service(add_download_location_endpoint)
        .service(remove_download_location_endpoint)
        .service(get_downloader_settings_endpoint)
        .service(update_downloader_settings_endpoint)
}

/// `OpenAPI` specification for the downloader API endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Downloader")),
    paths(
        download_endpoint,
        retry_download_endpoint,
        cancel_download_endpoint,
        delete_download_endpoint,
        clear_download_history_endpoint,
        download_tasks_endpoint,
        get_download_locations_endpoint,
        add_download_location_endpoint,
        remove_download_location_endpoint,
        get_downloader_settings_endpoint,
        update_downloader_settings_endpoint
    ),
    components(schemas(
        DownloadApiSource,
        moosicbox_music_models::id::Id,
        AudioQualityTier
    ))
)]
pub struct Api;

impl From<GetDownloadPathError> for actix_web::Error {
    fn from(err: GetDownloadPathError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

impl From<GetCreateDownloadTasksError> for actix_web::Error {
    fn from(err: GetCreateDownloadTasksError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

impl From<CreateDownloadTasksError> for actix_web::Error {
    fn from(err: CreateDownloadTasksError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

impl From<ProcessDownloadQueueError> for actix_web::Error {
    fn from(err: ProcessDownloadQueueError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for the download endpoint.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DownloadQuery {
    /// Download location ID
    location_id: Option<u64>,
    /// Single track ID to download
    track_id: Option<String>,
    /// Multiple track IDs to download (comma-separated)
    track_ids: Option<String>,
    /// Single album ID to download
    album_id: Option<String>,
    /// Multiple album IDs to download (comma-separated)
    album_ids: Option<String>,
    /// Whether to download album cover
    download_album_cover: Option<bool>,
    /// Whether to download artist cover
    download_artist_cover: Option<bool>,
    /// Single video ID to download the audio of
    video_id: Option<String>,
    /// Multiple video IDs to download the audio of (comma-separated)
    video_ids: Option<String>,
    /// Audio quality for tracks and videos
    quality: Option<AudioQualityTier>,
    /// API source identifier
    source: String,
    /// `MoosicBox` server URL
    url: Option<String>,
}

impl From<DownloadError> for actix_web::Error {
    fn from(err: DownloadError) -> Self {
        log::error!("{err:?}");
        match err {
            DownloadError::VideoApiNotFound(_) | DownloadError::InvalidVideoSource => {
                ErrorBadRequest(err.to_string())
            }
            DownloadError::GetCreateDownloadTasks(GetCreateDownloadTasksError::NotFound) => {
                ErrorNotFound(err.to_string())
            }
            _ => ErrorInternalServerError(err.to_string()),
        }
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        post,
        path = "/download",
        description = "Queue the specified tracks, albums, or videos to be downloaded. A video's audio is downloaded (Opus as an `.opus` file, AAC as an `.m4a` file), tagged, and linked to the library's video",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("locationId" = Option<u64>, Query, description = "The download location to save the files to"),
            ("trackId" = Option<String>, Query, description = "A trackId to download"),
            ("trackIds" = Option<String>, Query, description = "A comma-separated list of trackIds to download"),
            ("albumId" = Option<String>, Query, description = "A albumId to download"),
            ("albumIds" = Option<String>, Query, description = "A comma-separated list of albumIds to download"),
            ("downloadAlbumCover" = Option<bool>, Query, description = "Whether or not to download the album cover, if available. Defaults to the downloader settings"),
            ("downloadArtistCover" = Option<bool>, Query, description = "Whether or not to download the artist cover, if available. Defaults to the downloader settings"),
            ("videoId" = Option<String>, Query, description = "A videoId to download the audio of"),
            ("videoIds" = Option<String>, Query, description = "A comma-separated list of videoIds to download the audio of"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to download the tracks and videos at"),
            ("source" = String, Query, description = "The API source to download the track from"),
            ("url" = Option<String>, Query, description = "The MoosicBox URL to download the audio from"),
        ),
        responses(
            (
                status = 200,
                description = "The download tasks queued, as `tasks`",
                body = Value,
            ),
            (status = 400, description = "Videos asked of a MoosicBox server or a source without videos"),
            (status = 404, description = "An item to download was not found"),
        )
    )
)]
#[route("/download", method = "POST")]
#[allow(clippy::future_not_send)]
/// Queues track, album, cover, and video download tasks from request query parameters.
///
/// # Errors
///
/// * If the download location cannot be resolved from the database
/// * If any provided `trackId`, `trackIds`, `albumId`, `albumIds`, `videoId`, or
///   `videoIds` values cannot be parsed
/// * If a `MOOSIC_BOX` source is selected without a `url` parameter
/// * If the source cannot be resolved to a known API, or videos are asked of a
///   `MOOSIC_BOX` source or a source without videos
/// * If an item to download isn't found
/// * If creating and enqueueing download tasks fails
pub async fn download_endpoint(
    query: web::Query<DownloadQuery>,
    profile: ProfileName,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Json<Value>> {
    let download_path = get_download_path(&db, query.location_id).await?;

    let api_source = match query.source.as_str() {
        "MoosicBox" | "MOOSIC_BOX" => ApiSource::library(),
        api => api.try_into().map_err(ErrorBadRequest)?,
    };

    let track_id = if let Some(track_id) = &query.track_id {
        Some(Id::try_from_str(track_id, &api_source).map_err(ErrorBadRequest)?)
    } else {
        None
    };

    let album_id = if let Some(album_id) = &query.album_id {
        Some(Id::try_from_str(album_id, &api_source).map_err(ErrorBadRequest)?)
    } else {
        None
    };

    let track_ids = if let Some(track_ids) = &query.track_ids {
        Some(parse_id_ranges(track_ids, &api_source).map_err(ErrorBadRequest)?)
    } else {
        None
    };

    let album_ids = if let Some(album_ids) = &query.album_ids {
        Some(parse_id_ranges(album_ids, &api_source).map_err(ErrorBadRequest)?)
    } else {
        None
    };

    // Video ids are opaque strings (a YouTube id may hold a `-`), so they're listed but
    // never ranges.
    let video_id = if let Some(video_id) = &query.video_id {
        Some(Id::try_from_str(video_id, &api_source).map_err(ErrorBadRequest)?)
    } else {
        None
    };

    let video_ids = if let Some(video_ids) = &query.video_ids {
        Some(
            video_ids
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(|id| Id::try_from_str(id, &api_source))
                .collect::<Result<Vec<_>, _>>()
                .map_err(ErrorBadRequest)?,
        )
    } else {
        None
    };

    let source = match query.source.as_str() {
        "MoosicBox" | "MOOSIC_BOX" => DownloadApiSource::MoosicBox(
            query
                .url
                .clone()
                .ok_or_else(|| ErrorBadRequest("Missing MoosicBox url"))?,
        ),
        api => DownloadApiSource::Api(api.try_into().map_err(ErrorBadRequest)?),
    };

    let quality = query.quality;

    log::debug!(
        "\
        GET /download: \
        download_path={download_path} \
        source={source:?} \
        quality={quality:?} \
        track_id={track_id:?} \
        track_ids={track_ids:?} \
        album_id={album_id:?} \
        album_ids={album_ids:?} \
        video_id={video_id:?} \
        video_ids={video_ids:?}\
        ",
        download_path = download_path.display(),
    );

    let request = DownloadRequest {
        directory: download_path,
        track_id,
        track_ids,
        album_id,
        album_ids,
        download_album_cover: query.download_album_cover,
        download_artist_cover: query.download_artist_cover,
        video_id,
        video_ids,
        quality,
        source,
    };

    let tasks = download(profile.as_ref(), request, db, media_apis)
        .await?
        .into_iter()
        .map(ApiDownloadTask::from)
        .collect::<Vec<_>>();

    Ok(Json(serde_json::json!({"success": true, "tasks": tasks})))
}

/// Query parameters for the retry download endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryDownloadQuery {
    /// Task ID to retry
    task_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        post,
        path = "/retry-download",
        description = "Retry a specific download task",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("taskId" = u64, Query, description = "The task ID to retry"),
        ),
        responses(
            (
                status = 200,
                description = "Retry a specific download task",
                body = Value,
            )
        )
    )
)]
#[route("/retry-download", method = "POST")]
/// Re-queues an existing download task by its task ID, whatever state it's in: one that's
/// waiting to be tried again is tried at once, and one that's running goes on.
///
/// # Errors
///
/// * If reading download tasks from the database fails
/// * If no task exists for the provided task ID
pub async fn retry_download_endpoint(
    query: web::Query<RetryDownloadQuery>,
    profile: ProfileName,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Json<Value>> {
    let task = get_download_task(&db, query.task_id)
        .await
        .map_err(ErrorInternalServerError)?
        .ok_or_else(|| ErrorNotFound(format!("Task not found with ID {}", query.task_id)))?;

    let mut queue = download_queue(profile.as_ref(), &db, &media_apis)
        .await
        .map_err(ErrorInternalServerError)?;
    queue.add_tasks_to_queue(vec![task]).await;
    queue.process();

    Ok(Json(serde_json::json!({"success": true})))
}

/// Query parameters for the cancel download endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelDownloadQuery {
    /// Task ID to cancel
    task_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        post,
        path = "/cancel-download",
        description = "Cancel a download task, whatever state it is in. A finished one stays finished",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("taskId" = u64, Query, description = "The task ID to cancel"),
        ),
        responses(
            (status = 200, description = "The task is cancelled, or was over already", body = Value),
            (status = 404, description = "The profile has no such task"),
        )
    )
)]
#[route("/cancel-download", method = "POST")]
/// Cancels a download task of the profile. A running task stops first; what a task fetched
/// is removed, and it ends up cancelled. One that's finished stays so.
///
/// # Errors
///
/// * If the profile has no such task
/// * If reading the task from the database fails
pub async fn cancel_download_endpoint(
    query: web::Query<CancelDownloadQuery>,
    profile: ProfileName,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Json<Value>> {
    let queue = download_queue(profile.as_ref(), &db, &media_apis)
        .await
        .map_err(ErrorInternalServerError)?;
    if queue.cancel(query.task_id).await? {
        Ok(Json(serde_json::json!({"success": true})))
    } else {
        Err(ErrorNotFound(format!(
            "Download task not found: {}",
            query.task_id
        )))
    }
}

/// Query parameters for the delete download task endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteDownloadTaskQuery {
    /// Task ID to delete
    task_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        post,
        path = "/delete-download",
        description = "Delete a specific download task",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("taskId" = u64, Query, description = "The task ID to delete"),
        ),
        responses(
            (
                status = 200,
                description = "The deleted download task",
                body = ApiDownloadTask
            )
        )
    )
)]
#[route("/delete-download", method = "POST")]
/// Deletes a queued or historical download task by task ID, cancelling it first if it's
/// waiting or running. A downloaded file stays.
///
/// # Errors
///
/// * If deleting the task from the database fails
/// * If no task exists for the provided task ID
pub async fn delete_download_endpoint(
    query: web::Query<DeleteDownloadTaskQuery>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<ApiDownloadTask>> {
    if let Some(queue) = existing_download_queue(profile.as_ref()).await {
        queue.cancel(query.task_id).await?;
    }
    let task = delete_download_task(&db, query.task_id)
        .await
        .map_err(ErrorInternalServerError)?
        .ok_or_else(|| ErrorNotFound(format!("Download task not found: {}", query.task_id)))?;
    PartialDownload::discard_stopped(Path::new(&task.file_path)).await;

    Ok(Json(task.into()))
}

/// Query parameters for the clear download history endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearDownloadHistoryQuery {
    /// Must be `true`: the history can't be brought back
    #[serde(default)]
    confirm: bool,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        delete,
        path = "/download-history",
        description = "Delete the download history: the downloads that finished, failed or were cancelled. Downloads waiting or underway stay, as do the downloaded files.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("confirm" = bool, Query, description = "Must be true"),
        ),
        responses(
            (
                status = 200,
                description = "How many downloads were deleted from the history",
                body = Value,
            ),
            (status = 400, description = "Not confirmed"),
        )
    )
)]
#[route("/download-history", method = "DELETE")]
/// Deletes the download history: the downloads that finished, failed or were
/// cancelled. Downloads waiting or underway stay, as do the downloaded files.
/// It can't be reached through the tunnel.
///
/// # Errors
///
/// * If `confirm` isn't `true`
/// * If the request comes through the tunnel
/// * If deleting the history from the database fails
pub async fn clear_download_history_endpoint(
    query: web::Query<ClearDownloadHistoryQuery>,
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Value>> {
    if !query.confirm {
        return Err(ErrorBadRequest(
            "The download history can't be brought back; send confirm=true to delete it",
        ));
    }

    let deleted = clear_download_history(&db)
        .await
        .map_err(ErrorInternalServerError)?;
    // What the failed ones fetched was kept for trying them again
    for task in &deleted {
        PartialDownload::discard_stopped(Path::new(&task.file_path)).await;
    }

    Ok(Json(serde_json::json!({ "deleted": deleted.len() })))
}

/// Query parameters for the get download tasks endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetDownloadTasks {
    /// Filter by task state (comma-separated)
    state: Option<String>,
    /// Page offset
    offset: Option<u32>,
    /// Page limit
    limit: Option<u32>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        get,
        path = "/download-tasks",
        description = "Get a list of the current and historical download tasks",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("state" = Option<String>, Query, description = "The download task state to filter by"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses(
            (
                status = 200,
                description = "A paginated response of download items",
                body = Value,
            )
        )
    )
)]
#[route("/download-tasks", method = "GET")]
/// Returns current and historical download tasks with optional state filtering.
///
/// # Panics
///
/// * If the total task count does not fit in `u32`
///
/// # Errors
///
/// * If parsing `state` values into valid task states fails
/// * If reading tasks from the database fails
pub async fn download_tasks_endpoint(
    query: web::Query<GetDownloadTasks>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<Page<ApiDownloadTask>>> {
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(30);
    let states = query
        .state
        .as_ref()
        .map(|x| {
            x.split(',')
                .map(ApiDownloadTaskState::from_str)
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()
        .map_err(ErrorBadRequest)?
        .map(|x| {
            x.into_iter()
                .map(DownloadTaskState::from)
                .collect::<Vec<_>>()
        });

    let tasks = get_download_tasks(&db)
        .await
        .map_err(ErrorInternalServerError)?
        .into_iter()
        .filter(|task| states.as_ref().is_none_or(|x| x.contains(&task.state)));

    let (mut current, mut history): (Vec<_>, Vec<_>) = tasks.partition(|task| match task.state {
        DownloadTaskState::Pending | DownloadTaskState::Paused | DownloadTaskState::Started => true,
        DownloadTaskState::Cancelled | DownloadTaskState::Finished | DownloadTaskState::Error => {
            false
        }
    });

    current.sort_by_key(|x| x.id);
    history.sort_by_key(|x| std::cmp::Reverse(x.id));

    #[allow(clippy::tuple_array_conversions)]
    let tasks = [current, history].concat();
    let total = u32::try_from(tasks.len()).unwrap();
    let mut tasks = tasks
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .map(Into::into)
        .collect::<Vec<ApiDownloadTask>>();

    let queue = existing_download_queue(profile.as_ref()).await;
    for task in &mut tasks {
        match task.state {
            ApiDownloadTaskState::Started => {
                let progress = queue
                    .as_ref()
                    .and_then(|queue| queue.progress(task.id))
                    .unwrap_or_default();
                #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
                task.speed.replace(progress.speed as u64);
                *task = task.clone().measured(progress.bytes);
            }
            // Its size is the file it saved, while that's there
            ApiDownloadTaskState::Finished => {
                let bytes = downloaded_len(&task.file_path).await.unwrap_or_else(|e| {
                    log::debug!("No size for finished task {}: {e:?}", task.id);
                    0
                });
                *task = task.clone().measured(bytes);
            }
            ApiDownloadTaskState::Pending
            | ApiDownloadTaskState::Paused
            | ApiDownloadTaskState::Cancelled
            | ApiDownloadTaskState::Error => {}
        }
    }

    Ok(Json(Page::WithTotal {
        offset,
        items: tasks,
        limit,
        total,
    }))
}

/// How many bytes the file at `path` has: none when it doesn't exist.
///
/// # Errors
///
/// * If the file exists but can't be opened or its metadata read
async fn downloaded_len(path: &str) -> std::io::Result<u64> {
    let file = match switchy_fs::unsync::OpenOptions::new()
        .read(true)
        .open(path)
        .await
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    Ok(file.metadata().await?.len())
}

/// Query parameters for the get download locations endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetDownloadLocations {
    /// Page offset
    offset: Option<u32>,
    /// Page limit
    limit: Option<u32>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        get,
        path = "/download-locations",
        description = "Get a list of the download locations",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses(
            (
                status = 200,
                description = "A paginated response of download locations",
                body = Value,
            )
        )
    )
)]
#[route("/download-locations", method = "GET")]
/// Returns configured download locations with pagination.
///
/// # Panics
///
/// * If the total location count does not fit in `u32`
///
/// # Errors
///
/// * If reading download locations from the database fails
pub async fn get_download_locations_endpoint(
    query: web::Query<GetDownloadLocations>,
    db: LibraryDatabase,
) -> Result<Json<Page<ApiDownloadLocation>>> {
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(30);
    let locations = get_download_locations(&db)
        .await
        .map_err(ErrorInternalServerError)?;
    let total = u32::try_from(locations.len()).unwrap();
    let locations = locations
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .map(Into::into)
        .collect::<Vec<ApiDownloadLocation>>();

    Ok(Json(Page::WithTotal {
        offset,
        items: locations,
        limit,
        total,
    }))
}

/// Query parameters for the add download location endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddDownloadLocation {
    /// Filesystem path for the location
    path: String,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        post,
        path = "/download-locations",
        description = "Add a download location",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("path" = String, Query, description = "The download location path"),
        ),
        responses(
            (
                status = 200,
                description = "The successfully created download location",
                body = Value,
            )
        )
    )
)]
#[route("/download-locations", method = "POST")]
#[allow(clippy::future_not_send)]
/// Creates or updates a download location from a filesystem path.
///
/// # Errors
///
/// * If the provided path is invalid for the current platform
/// * If canonicalizing the path fails
/// * If the canonicalized path cannot be represented as UTF-8
/// * If creating the location in the database fails
pub async fn add_download_location_endpoint(
    query: web::Query<AddDownloadLocation>,
    db: LibraryDatabase,
) -> Result<Json<ApiDownloadLocation>> {
    let path = PathBuf::from_str(&to_native_path(&query.path))?.canonicalize()?;

    let location = create_download_location(
        &db,
        path.to_str()
            .ok_or_else(|| ErrorBadRequest(format!("Invalid path: {}", path.display())))?,
    )
    .await
    .map_err(ErrorInternalServerError)?;

    Ok(Json(location.into()))
}

/// Query parameters for the delete download location endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteDownloadLocation {
    /// Filesystem path to delete
    path: String,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        delete,
        path = "/download-locations",
        description = "Delete a download location",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("path" = String, Query, description = "The download location path"),
        ),
        responses(
            (
                status = 200,
                description = "The successfully deleted download location",
                body = Value,
            )
        )
    )
)]
#[route("/download-locations", method = "DELETE")]
#[allow(clippy::future_not_send)]
/// Removes a configured download location by filesystem path.
///
/// # Errors
///
/// * If the provided path is invalid for the current platform
/// * If canonicalizing the path fails
/// * If the canonicalized path cannot be represented as UTF-8
/// * If deleting the location from the database fails
pub async fn remove_download_location_endpoint(
    query: web::Query<DeleteDownloadLocation>,
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Option<ApiDownloadLocation>>> {
    let path = PathBuf::from_str(&to_native_path(&query.path))?.canonicalize()?;

    let location = delete_download_location(
        &db,
        path.to_str()
            .ok_or_else(|| ErrorBadRequest(format!("Invalid path: {}", path.display())))?,
    )
    .await
    .map_err(ErrorInternalServerError)?;

    Ok(Json(location.map(Into::into)))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        get,
        path = "/settings",
        description = "Get what downloads include when a request doesn't say",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (
                status = 200,
                description = "What downloads include when a request doesn't say",
                body = ApiDownloaderSettings,
            )
        )
    )
)]
#[route("/settings", method = "GET")]
#[allow(clippy::future_not_send)]
/// Retrieves what downloads include when a request doesn't say.
///
/// # Errors
///
/// * If reading the settings from the database fails
pub async fn get_downloader_settings_endpoint(
    db: LibraryDatabase,
) -> Result<Json<ApiDownloaderSettings>> {
    let settings = get_downloader_settings(&db)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(Json(settings.into()))
}

/// Query parameters for the update downloader settings endpoint. Settings
/// left out are kept.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDownloaderSettingsQuery {
    /// Whether to download the album's cover with its tracks
    download_album_cover: Option<bool>,
    /// Whether to download the artist's picture with their tracks
    download_artist_cover: Option<bool>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Downloader"],
        post,
        path = "/settings",
        description = "Change what downloads include when a request doesn't say",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("downloadAlbumCover" = Option<bool>, Query, description = "Whether to download the album's cover with its tracks"),
            ("downloadArtistCover" = Option<bool>, Query, description = "Whether to download the artist's picture with their tracks"),
        ),
        responses(
            (
                status = 200,
                description = "The settings, changed",
                body = ApiDownloaderSettings,
            )
        )
    )
)]
#[route("/settings", method = "POST")]
#[allow(clippy::future_not_send)]
/// Changes what downloads include when a request doesn't say. Settings left
/// out of the query are kept.
///
/// # Errors
///
/// * If reading or saving the settings in the database fails
pub async fn update_downloader_settings_endpoint(
    query: web::Query<UpdateDownloaderSettingsQuery>,
    db: LibraryDatabase,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<ApiDownloaderSettings>> {
    let mut settings = get_downloader_settings(&db)
        .await
        .map_err(ErrorInternalServerError)?;
    if let Some(download_album_cover) = query.download_album_cover {
        settings.download_album_cover = download_album_cover;
    }
    if let Some(download_artist_cover) = query.download_artist_cover {
        settings.download_artist_cover = download_artist_cover;
    }
    set_downloader_settings(&db, settings)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(Json(settings.into()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use actix_web::{App, http::StatusCode, test};
    use moosicbox_schema::get_sqlite_library_migrations;
    use pretty_assertions::assert_eq;
    use switchy_database::{profiles::PROFILES, query::FilterableQuery as _};
    use switchy_schema_test_utils::MigrationTestBuilder;

    use super::*;
    use crate::db::{
        create_download_task,
        models::{CreateDownloadTask, DownloadItem},
    };

    /// A profile of its own with a migrated library database.
    async fn profile(name: &str) -> LibraryDatabase {
        let database: Arc<Box<dyn switchy_database::Database>> = Arc::new(
            switchy::database_connection::init_sqlite_sqlx(None)
                .await
                .unwrap(),
        );
        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&**database)
            .await
            .unwrap();
        moosicbox_profiles::PROFILES.add(name.to_string());
        PROFILES.add_fetch(name, database)
    }

    /// Adds a download task in `state`, for the artist `artist_id`'s cover.
    async fn task(db: &LibraryDatabase, artist_id: u64, state: DownloadTaskState) {
        let task = create_download_task(
            db,
            &CreateDownloadTask {
                file_path: format!("/music/{artist_id}.jpg"),
                item: DownloadItem::ArtistCover {
                    source: ApiSource::library().into(),
                    artist_id: artist_id.into(),
                    album_id: artist_id.into(),
                    title: format!("Artist {artist_id}"),
                    contains_cover: true,
                },
            },
        )
        .await
        .unwrap();
        db.update("download_tasks")
            .where_eq("id", task.id)
            .value("state", state.as_ref())
            .execute(&**db)
            .await
            .unwrap();
    }

    #[actix_web::test]
    async fn clearing_the_download_history_keeps_downloads_still_to_come() {
        const PROFILE: &str = "clearing_the_download_history";
        let db = profile(PROFILE).await;
        let states = [
            DownloadTaskState::Pending,
            DownloadTaskState::Paused,
            DownloadTaskState::Cancelled,
            DownloadTaskState::Started,
            DownloadTaskState::Finished,
            DownloadTaskState::Error,
        ];
        for (artist_id, state) in (1..).zip(states) {
            task(&db, artist_id, state).await;
        }

        let app =
            test::init_service(App::new().service(bind_services(web::scope("/downloader")))).await;
        let clear = |query: &str| {
            test::TestRequest::delete()
                .uri(&format!("/downloader/download-history?{query}"))
                .insert_header(("moosicbox-profile", PROFILE))
        };

        let response = test::call_service(&app, clear("").to_request()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = test::call_service(
            &app,
            clear("confirm=true")
                .insert_header(("user-agent", "MOOSICBOX_TUNNEL"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(get_download_tasks(&db).await.unwrap().len(), states.len());

        let response = test::call_service(&app, clear("confirm=true").to_request()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = test::read_body_json(response).await;
        assert_eq!(body, serde_json::json!({ "deleted": 3 }));

        let mut left = get_download_tasks(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|task| task.state)
            .collect::<Vec<_>>();
        left.reverse();
        assert_eq!(
            left,
            vec![
                DownloadTaskState::Pending,
                DownloadTaskState::Paused,
                DownloadTaskState::Started,
            ]
        );

        PROFILES.remove(PROFILE);
    }

    /// Tasks left by a server that stopped are no queue's; whatever their state, they can be
    /// cancelled, tried again, cleared, and deleted.
    #[actix_web::test]
    async fn tasks_of_every_state_are_cancelled_retried_cleared_and_deleted() {
        const PROFILE: &str = "tasks_of_every_state";
        let db = profile(PROFILE).await;
        // Without its source every one fails, which is an end too
        moosicbox_media_api::profiles::PROFILES.upsert(PROFILE.to_string(), MediaApis::new());
        let states = [
            DownloadTaskState::Pending,
            DownloadTaskState::Paused,
            DownloadTaskState::Cancelled,
            DownloadTaskState::Started,
            DownloadTaskState::Finished,
            DownloadTaskState::Error,
        ];
        let app =
            test::init_service(App::new().service(bind_services(web::scope("/downloader")))).await;
        let post = |path: &str, id: u64| {
            test::TestRequest::post()
                .uri(&format!("/downloader/{path}?taskId={id}"))
                .insert_header(("moosicbox-profile", PROFILE))
                .to_request()
        };
        let state_of = async |id: u64| {
            let task = get_download_task(&db, id).await.unwrap();
            task.map(|task| task.state)
        };

        for (artist_id, state) in (1..).zip(states) {
            task(&db, artist_id, state).await;
        }
        for (id, state) in (1..).zip(states) {
            let response = test::call_service(&app, post("cancel-download", id)).await;
            assert_eq!(response.status(), StatusCode::OK, "{state:?}");
            let expected = match state {
                DownloadTaskState::Finished => DownloadTaskState::Finished,
                _ => DownloadTaskState::Cancelled,
            };
            assert_eq!(state_of(id).await, Some(expected), "{state:?}");
        }
        let response = test::call_service(&app, post("cancel-download", 99)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let clear = test::TestRequest::delete()
            .uri("/downloader/download-history?confirm=true")
            .insert_header(("moosicbox-profile", PROFILE))
            .to_request();
        let body: Value = test::read_body_json(test::call_service(&app, clear).await).await;
        assert_eq!(body, serde_json::json!({ "deleted": states.len() }));

        for (artist_id, state) in (11..).zip(states) {
            task(&db, artist_id, state).await;
            let id = get_download_tasks(&db).await.unwrap()[0].id;
            let response = test::call_service(&app, post("retry-download", id)).await;
            assert_eq!(response.status(), StatusCode::OK, "{state:?}");
            let mut ended = None;
            for _ in 0..500 {
                ended = state_of(id).await;
                let queue = existing_download_queue(PROFILE).await.unwrap();
                if ended == Some(DownloadTaskState::Error) && queue.current_task().await.is_none() {
                    break;
                }
                switchy_async::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert_eq!(ended, Some(DownloadTaskState::Error), "{state:?}");

            let response = test::call_service(&app, post("delete-download", id)).await;
            assert_eq!(response.status(), StatusCode::OK, "{state:?}");
            assert_eq!(state_of(id).await, None, "{state:?}");
        }

        crate::stop_downloads(PROFILE).await;
        PROFILES.remove(PROFILE);
        moosicbox_media_api::profiles::PROFILES.remove(PROFILE);
    }

    #[actix_web::test]
    async fn videos_are_queued_by_id_and_refused_from_where_they_cant_come() {
        const PROFILE: &str = "queueing_videos";
        let db = profile(PROFILE).await;
        let tube = ApiSource::register("DownloaderApiTube", "Downloader API Tube");
        let video = |id: &str| moosicbox_video_models::Video {
            id: Id::from(id),
            title: format!("Video {id}"),
            channel: Some(moosicbox_video_models::ChannelRef::new(
                Id::from("UC1"),
                "A Channel",
            )),
            api_source: tube.clone(),
            ..Default::default()
        };
        moosicbox_media_api::profiles::PROFILES.upsert(
            PROFILE.to_string(),
            MediaApis::from_apis(
                [],
                [
                    moosicbox_media_api::test_utils::FakeVideoApi::new(tube.clone())
                        .with_videos(vec![video("a-1"), video("b_2"), video("c3")])
                        .boxed(),
                ],
            ),
        );
        let downloads = tempfile::tempdir().unwrap();
        let location = create_download_location(&db, downloads.path().to_str().unwrap())
            .await
            .unwrap();

        let app =
            test::init_service(App::new().service(bind_services(web::scope("/downloader")))).await;
        let download = |query: &str| {
            test::TestRequest::post()
                .uri(&format!(
                    "/downloader/download?locationId={}&{query}",
                    location.id
                ))
                .insert_header(("moosicbox-profile", PROFILE))
                .to_request()
        };

        // A YouTube-style id holding a `-` is one id, not a range.
        let response = test::call_service(
            &app,
            download("videoId=c3&videoIds=a-1,b_2&quality=LOW&source=DownloaderApiTube"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        // The tasks it queued come back, so a client can follow them
        let body: Value = test::read_body_json(response).await;
        let mut answered = body["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|task| {
                (
                    task["item"]["videoId"].as_str().unwrap().to_string(),
                    task["state"].as_str().unwrap().to_string(),
                )
            })
            .collect::<Vec<_>>();
        answered.sort();
        assert_eq!(
            answered,
            ["a-1", "b_2", "c3"]
                .map(|id| (id.to_string(), "PENDING".to_string()))
                .to_vec()
        );
        let mut tasks = get_download_tasks(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|task| (task.item, task.file_path))
            .collect::<Vec<_>>();
        tasks.sort_by(|a, b| a.1.cmp(&b.1));
        let folder = downloads.path().join("A_Channel");
        let expected = ["a-1", "b_2", "c3"]
            .into_iter()
            .map(|id| {
                (
                    DownloadItem::Video {
                        source: DownloadApiSource::Api(tube.clone()),
                        video_id: Id::from(id),
                        quality: AudioQualityTier::Low,
                        channel_id: Some(Id::from("UC1")),
                        channel: Some("A Channel".to_string()),
                        title: format!("Video {id}"),
                        contains_cover: false,
                    },
                    folder
                        .join(format!("Video_{0}_{0}.opus", id.replace('-', "_")))
                        .to_str()
                        .unwrap()
                        .to_string(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(tasks, expected);

        let response =
            test::call_service(&app, download("videoId=missing&source=DownloaderApiTube")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = test::call_service(
            &app,
            download("videoId=c3&source=MOOSIC_BOX&url=http://elsewhere"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        ApiSource::register("DownloaderApiMusic", "Downloader API Music");
        let response =
            test::call_service(&app, download("videoId=c3&source=DownloaderApiMusic")).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        PROFILES.remove(PROFILE);
        moosicbox_media_api::profiles::PROFILES.remove(PROFILE);
    }

    /// A finished task is listed as done at the size of the file it saved,
    /// not as 0 bytes at 0%.
    #[actix_web::test]
    async fn finished_tasks_are_listed_done_at_the_size_of_their_file() {
        const PROFILE: &str = "finished_task_stats";
        let db = profile(PROFILE).await;
        let dir = tempfile::tempdir().unwrap();
        let saved = dir.path().join("1.jpg");
        std::fs::write(&saved, [0_u8; 4321]).unwrap();
        task(&db, 1, DownloadTaskState::Finished).await;
        task(&db, 2, DownloadTaskState::Finished).await;
        task(&db, 3, DownloadTaskState::Error).await;
        // The first's file is there; the second's is gone, with the size it saved
        db.update("download_tasks")
            .where_eq("artist_id", 1)
            .value("file_path", saved.to_str().unwrap())
            .execute(&*db)
            .await
            .unwrap();
        db.update("download_tasks")
            .where_eq("artist_id", 2)
            .value("total_bytes", 777)
            .execute(&*db)
            .await
            .unwrap();
        db.update("download_tasks")
            .where_eq("artist_id", 3)
            .value("error", "The download folder's disk is full")
            .execute(&*db)
            .await
            .unwrap();

        let app =
            test::init_service(App::new().service(bind_services(web::scope("/downloader")))).await;
        let response = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/downloader/download-tasks?state=FINISHED,ERROR")
                .insert_header(("moosicbox-profile", PROFILE))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let page: Page<ApiDownloadTask> = test::read_body_json(response).await;
        let stats = page
            .iter()
            .map(|task| {
                (
                    task.bytes,
                    task.total_bytes,
                    task.progress,
                    task.error.clone(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            stats,
            vec![
                (
                    0,
                    None,
                    0.0,
                    Some("The download folder's disk is full".to_string())
                ),
                (777, Some(777), 100.0, None),
                (4321, Some(4321), 100.0, None),
            ]
        );

        PROFILES.remove(PROFILE);
    }

    #[actix_web::test]
    async fn a_file_that_isnt_there_has_no_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video.opus");
        let path = path.to_str().unwrap();

        assert_eq!(downloaded_len(path).await.unwrap(), 0);

        std::fs::write(path, [0_u8; 1234]).unwrap();
        assert_eq!(downloaded_len(path).await.unwrap(), 1234);

        // A path through a file is an error, not a file still to come
        assert!(downloaded_len(&format!("{path}/child")).await.is_err());
    }
}
