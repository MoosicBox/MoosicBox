//! Download queue management and progress tracking.
//!
//! Provides a queue system for managing sequential download tasks with progress
//! tracking and state management. The queue processes tasks one at a time and
//! notifies listeners of download progress events.

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::BTreeMap,
    path::PathBuf,
    pin::Pin,
    str::FromStr as _,
    sync::{Arc, LazyLock},
    time::Duration,
};

use futures::Future;
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_scan::local::ScanItem;
use switchy_async::sync::{Mutex, RwLock};
use switchy_async::task::{JoinError, JoinHandle};
use switchy_async::util::CancellationToken;
use switchy_database::{
    DatabaseError, DatabaseValue, Row, profiles::LibraryDatabase, query::FilterableQuery,
};
use thiserror::Error;

use crate::{
    DownloadAlbumError, DownloadTrackError, Downloader,
    db::models::{DownloadItem, DownloadTask, DownloadTaskState},
    video::DownloadVideoError,
};

static TIMEOUT_DURATION: LazyLock<Duration> = LazyLock::new(|| Duration::from_secs(30));

/// Error updating a download task in the database.
#[derive(Debug, Error)]
pub enum UpdateTaskError {
    /// Database operation failed
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// No database connection available
    #[error("No database")]
    NoDatabase,
    /// Task row not found in database
    #[error("No row")]
    NoRow,
}

/// Error processing the download queue.
#[derive(Debug, Error)]
pub enum ProcessDownloadQueueError {
    /// Database fetch operation failed
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Database operation failed
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// Failed to update task
    #[error(transparent)]
    UpdateTask(#[from] UpdateTaskError),
    /// Task join failed
    #[error(transparent)]
    Join(#[from] JoinError),
    /// Failed to download track
    #[error(transparent)]
    DownloadTrack(#[from] DownloadTrackError),
    /// Failed to download album
    #[error(transparent)]
    DownloadAlbum(#[from] DownloadAlbumError),
    /// Failed to download a video's audio
    #[error(transparent)]
    DownloadVideo(#[from] DownloadVideoError),
    /// Local scan operation failed
    #[error(transparent)]
    LocalScan(#[from] moosicbox_scan::local::ScanError),
    /// I/O operation failed
    #[error(transparent)]
    IO(#[from] std::io::Error),
    /// No database connection available
    #[error("No database")]
    NoDatabase,
    /// No downloader configured
    #[error("No downloader")]
    NoDownloader,
    /// The task was cancelled
    #[error("Cancelled")]
    Cancelled,
}

impl ProcessDownloadQueueError {
    /// Why the task failed, in words a person can act on: what went wrong
    /// for them rather than where in the code, with the cause's own words
    /// where they help.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::DownloadVideo(e) => describe_video_error(e),
            Self::DownloadTrack(e) => describe_track_error(e),
            Self::DownloadAlbum(e) => match e {
                DownloadAlbumError::NotFound => "The album isn't available anymore".to_string(),
                DownloadAlbumError::InvalidSource => {
                    "The album can't be downloaded from its source".to_string()
                }
                DownloadAlbumError::DownloadTrack(e) => describe_track_error(e),
                DownloadAlbumError::IO(e) => describe_io_error(e),
                e => format!("The cover couldn't be downloaded: {e}"),
            },
            Self::IO(e) => describe_io_error(e),
            Self::LocalScan(e) => format!("It was saved, but scanning it failed: {e}"),
            Self::Cancelled => "Cancelled".to_string(),
            e @ (Self::DatabaseFetch(_)
            | Self::Database(_)
            | Self::UpdateTask(_)
            | Self::Join(_)
            | Self::NoDatabase
            | Self::NoDownloader) => format!("The server couldn't download it: {e}"),
        }
    }
}

/// Why downloading a video failed (see [`ProcessDownloadQueueError::describe`]).
fn describe_video_error(error: &DownloadVideoError) -> String {
    match error {
        DownloadVideoError::ApiNotFound(source) => {
            format!("{source} isn't available on this server")
        }
        DownloadVideoError::InvalidSource(_) => "Videos can't be downloaded from there".to_string(),
        DownloadVideoError::NotFound
        | DownloadVideoError::MediaSource(
            moosicbox_files::files::track::MediaSourceError::NotFound(_),
        ) => "The video isn't available to download".to_string(),
        DownloadVideoError::VideoApi(moosicbox_video_api::Error::Unauthorized) => {
            "The video's source needs you to sign in again".to_string()
        }
        DownloadVideoError::VideoApi(e) => format!("The video's source failed: {e}"),
        DownloadVideoError::MediaSource(e) => format!("The video's audio couldn't be found: {e}"),
        DownloadVideoError::NotAudioOnly(_) => {
            "The video has no audio-only stream to download".to_string()
        }
        DownloadVideoError::UnsupportedFormat(format) => format!(
            "The video's audio ({}) can't be saved as a file",
            format.container
        ),
        DownloadVideoError::GetTrackBytes(e) => format!("The download was interrupted: {e}"),
        DownloadVideoError::SaveBytesStreamToFile(e) => {
            format!("The download couldn't be saved: {e}")
        }
        DownloadVideoError::Remux(e) => format!("The audio couldn't be made into a file: {e}"),
        DownloadVideoError::Tag(e) => format!("The file couldn't be tagged: {e}"),
        DownloadVideoError::Library(e) => format!("It couldn't be added to the library: {e}"),
        DownloadVideoError::DatabaseFetch(e) => {
            format!("It couldn't be added to the library: {e}")
        }
        DownloadVideoError::IO(e) => describe_io_error(e),
        DownloadVideoError::Join(_) => "The download stopped unexpectedly".to_string(),
    }
}

/// Why downloading a track failed (see [`ProcessDownloadQueueError::describe`]).
fn describe_track_error(error: &DownloadTrackError) -> String {
    match error {
        DownloadTrackError::NotFound
        | DownloadTrackError::MediaSource(
            moosicbox_files::files::track::MediaSourceError::NotFound(_),
        ) => "The track isn't available to download".to_string(),
        DownloadTrackError::InvalidSource => {
            "The track can't be downloaded from its source".to_string()
        }
        DownloadTrackError::IO(e) => describe_io_error(e),
        DownloadTrackError::GetTrackBytes(e) => format!("The download was interrupted: {e}"),
        DownloadTrackError::SaveBytesStreamToFile(e) => {
            format!("The download couldn't be saved: {e}")
        }
        e => format!("The track couldn't be downloaded: {e}"),
    }
}

/// Why a file couldn't be written or read, in a person's words.
fn describe_io_error(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => {
            "The download folder can't be written to (permission denied)".to_string()
        }
        std::io::ErrorKind::StorageFull => "The download folder's disk is full".to_string(),
        std::io::ErrorKind::NotFound => format!("A file or folder is missing: {error}"),
        _ => format!("A file couldn't be written: {error}"),
    }
}

/// Cancellation tokens of the tasks waiting in or running in any download
/// queue, by task ID.
static CANCELLATIONS: LazyLock<std::sync::Mutex<BTreeMap<u64, CancellationToken>>> =
    LazyLock::new(|| std::sync::Mutex::new(BTreeMap::new()));

/// Returns the cancellation token of the task with `task_id`, registering
/// one if needed.
fn cancellation(task_id: u64) -> CancellationToken {
    CANCELLATIONS
        .lock()
        .unwrap()
        .entry(task_id)
        .or_default()
        .clone()
}

/// Cancels the task with `task_id` if a download queue has it: a waiting
/// task is skipped, and a running one stops and its partial file is
/// removed. Returns whether a queue had it.
///
/// # Panics
///
/// * If the cancellation registry's lock is poisoned
#[must_use]
pub fn cancel_task(task_id: u64) -> bool {
    CANCELLATIONS
        .lock()
        .unwrap()
        .get(&task_id)
        .map(CancellationToken::cancel)
        .is_some()
}

#[derive(Debug, Clone, PartialEq)]
struct ProcessDownloadTaskResponse {
    task_id: u64,
}

#[derive(Debug)]
struct DownloadQueueState {
    tasks: Vec<DownloadTask>,
    results: Vec<Result<ProcessDownloadTaskResponse, ProcessDownloadQueueError>>,
}

impl DownloadQueueState {
    const fn new() -> Self {
        Self {
            tasks: vec![],
            results: vec![],
        }
    }

    /// Queues `tasks`, leaving out any already queued (by id). Returns the
    /// ones queued.
    fn add_tasks_to_queue(&mut self, tasks: Vec<DownloadTask>) -> Vec<DownloadTask> {
        let mut added = vec![];
        for task in tasks {
            if self.tasks.iter().any(|queued| queued.id == task.id) {
                log::debug!("Download task {} is already queued", task.id);
                continue;
            }
            self.tasks.push(task.clone());
            added.push(task);
        }
        added
    }

    /// Removes `task` (queued at its `file_path`, and saved at `saved_path`) and any
    /// duplicate of it from the queue.
    fn finish_task(&mut self, task: &DownloadTask, saved_path: &str) {
        self.tasks.retain(|x| {
            !(task.item == x.item && (task.file_path == x.file_path || saved_path == x.file_path))
        });
    }

    /// Records that the task with `task_id` is saved at `path`.
    fn set_task_path(&mut self, task_id: u64, path: &str) {
        for task in self.tasks.iter_mut().filter(|task| task.id == task_id) {
            path.clone_into(&mut task.file_path);
        }
    }

    /// Where the task with `task_id` is saved, if it is queued.
    fn task_path(&self, task_id: u64) -> Option<&str> {
        self.tasks
            .iter()
            .find(|task| task.id == task_id)
            .map(|task| task.file_path.as_str())
    }

    pub fn current_task(&self) -> Option<&DownloadTask> {
        self.tasks.first()
    }
}

/// Generic progress event for download operations.
#[derive(Clone)]
pub enum GenericProgressEvent {
    /// Total size of the download in bytes
    Size {
        /// Total bytes to download, if known
        bytes: Option<u64>,
    },
    /// Current download speed
    Speed {
        /// Download speed in bytes per second
        bytes_per_second: f64,
    },
    /// Bytes read progress
    BytesRead {
        /// Bytes read so far
        read: usize,
        /// Total bytes to read
        total: usize,
    },
    /// Where the download is saved, once known and before any of it is written. A track
    /// is named for the container it is downloaded in, which its task's path only guessed.
    Path {
        /// The file the download is written to
        path: String,
    },
}

/// Progress event for a specific download task.
#[derive(Clone)]
pub enum ProgressEvent {
    /// Total size of the download
    Size {
        /// The download task
        task: DownloadTask,
        /// Total bytes to download, if known
        bytes: Option<u64>,
    },
    /// Current download speed
    Speed {
        /// The download task
        task: DownloadTask,
        /// Download speed in bytes per second
        bytes_per_second: f64,
    },
    /// Bytes read progress
    BytesRead {
        /// The download task
        task: DownloadTask,
        /// Bytes read so far
        read: usize,
        /// Total bytes to read
        total: usize,
    },
    /// Task state changed
    State {
        /// The download task
        task: DownloadTask,
        /// New task state
        state: DownloadTaskState,
    },
}

/// Future returned by progress listener callbacks.
pub type ProgressListenerFut = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Progress listener callback for generic progress events.
pub type ProgressListener =
    Box<dyn (FnMut(GenericProgressEvent) -> ProgressListenerFut) + Send + Sync>;

/// Future returned by progress listener reference callbacks.
pub type ProgressListenerRefFut = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Progress listener callback for task-specific progress events.
pub type ProgressListenerRef =
    Box<dyn (Fn(&ProgressEvent) -> ProgressListenerRefFut) + Send + Sync>;

/// Queue for managing and processing download tasks.
///
/// Downloads are processed sequentially in the order they are added.
#[derive(Clone)]
pub struct DownloadQueue {
    progress_listeners: Vec<Arc<ProgressListenerRef>>,
    database: Option<LibraryDatabase>,
    downloader: Option<Arc<Box<dyn Downloader + Send + Sync>>>,
    state: Arc<RwLock<DownloadQueueState>>,
    #[allow(clippy::type_complexity)]
    join_handle: Arc<Mutex<Option<JoinHandle<Result<(), ProcessDownloadQueueError>>>>>,
    scan: bool,
}

impl DownloadQueue {
    /// Creates a new empty download queue.
    #[must_use]
    pub fn new() -> Self {
        Self {
            progress_listeners: vec![],
            database: None,
            downloader: None,
            state: Arc::new(RwLock::new(DownloadQueueState::new())),
            join_handle: Arc::new(Mutex::new(None)),
            scan: true,
        }
    }

    /// Returns whether the queue has a database connection configured.
    #[must_use]
    pub const fn has_database(&self) -> bool {
        self.database.is_some()
    }

    /// Configures the queue with a database connection.
    #[must_use]
    pub fn with_database(mut self, database: LibraryDatabase) -> Self {
        self.database.replace(database);
        self
    }

    /// Returns whether the queue has a downloader configured.
    #[must_use]
    pub fn has_downloader(&self) -> bool {
        self.downloader.is_some()
    }

    /// Configures the queue with a downloader.
    #[must_use]
    pub fn with_downloader(mut self, downloader: Box<dyn Downloader + Send + Sync>) -> Self {
        self.downloader.replace(Arc::new(downloader));
        self
    }

    /// Adds a progress listener to receive download progress events.
    #[must_use]
    pub fn add_progress_listener(mut self, listener: ProgressListenerRef) -> Self {
        self.progress_listeners.push(Arc::new(listener));
        self
    }

    /// Configures whether to scan downloaded files.
    #[must_use]
    pub const fn with_scan(mut self, scan: bool) -> Self {
        self.scan = scan;
        self
    }

    /// Returns the currently processing download task, if any.
    #[must_use]
    pub async fn current_task(&self) -> Option<DownloadTask> {
        self.state.read().await.current_task().cloned()
    }

    /// Returns the current download speed in bytes per second, if available.
    #[must_use]
    pub fn speed(&self) -> Option<f64> {
        self.downloader
            .clone()
            .and_then(|downloader| downloader.speed())
    }

    /// Adds a task to the download queue (see [`Self::add_tasks_to_queue`]).
    pub async fn add_task_to_queue(&mut self, task: DownloadTask) {
        self.add_tasks_to_queue(vec![task]).await;
    }

    /// Adds multiple tasks to the download queue, leaving out any already in
    /// it.
    ///
    /// Each one queued is pending again (a task downloaded or failed before
    /// is downloaded afresh, its error forgotten), and its listeners hear so.
    /// Returns the ones queued, as they're queued.
    pub async fn add_tasks_to_queue(&mut self, tasks: Vec<DownloadTask>) -> Vec<DownloadTask> {
        let pending = tasks
            .into_iter()
            .map(|mut task| {
                cancellation(task.id);
                task.state = DownloadTaskState::Pending;
                task.error = None;
                task
            })
            .collect();
        let added = self.state.write().await.add_tasks_to_queue(pending);
        for task in &added {
            if self.database.is_none() {
                self.notify_state(task).await;
            } else if let Err(e) = self
                .update_task_state(&mut task.clone(), DownloadTaskState::Pending)
                .await
            {
                log::error!("Failed to set download task {} pending: {e:?}", task.id);
            }
        }
        added
    }

    /// Starts processing the download queue.
    ///
    /// Returns a handle to the background task processing the queue.
    pub fn process(&mut self) -> JoinHandle<Result<(), ProcessDownloadQueueError>> {
        let join_handle = self.join_handle.clone();
        let this = self.clone();

        switchy_async::runtime::Handle::current().spawn_with_name(
            "downloader: queue - process",
            async move {
                let mut handle = join_handle.lock().await;

                if let Some(handle) = handle.as_mut()
                    && !handle.is_finished()
                {
                    handle.await??;
                }

                handle.replace(switchy_async::runtime::Handle::current().spawn_with_name(
                    "downloader: queue - process_inner",
                    async move {
                        this.process_inner().await?;
                        Ok(())
                    },
                ));

                drop(handle);

                Ok::<_, ProcessDownloadQueueError>(())
            },
        )
    }

    #[allow(unused)]
    async fn shutdown(&self) -> Result<(), ProcessDownloadQueueError> {
        let mut handle = self.join_handle.lock().await;

        if let Some(handle) = handle.as_mut() {
            if handle.is_finished() {
                Ok(())
            } else {
                Ok(handle.await??)
            }
        } else {
            Ok(())
        }
    }

    async fn process_inner(&self) -> Result<(), ProcessDownloadQueueError> {
        while let Some(mut task) = {
            let state = self.state.as_ref().read().await;
            state.tasks.first().cloned()
        } {
            // Processing can rename the task's file (to its container's extension): the
            // queue still knows it by what it was queued as.
            let queued = task.clone();
            let token = cancellation(task.id);
            let result = if token.is_cancelled() {
                Err(ProcessDownloadQueueError::Cancelled)
            } else {
                tokio::select! {
                    result = self.process_task(&mut task) => result,
                    () = token.cancelled() => {
                        // The download stopped partway, so its file is incomplete. It's
                        // where the download said it saves it, which may not be the
                        // path the task was queued with.
                        let saved_path = self
                            .state
                            .read()
                            .await
                            .task_path(task.id)
                            .map(str::to_string)
                            .filter(|path| *path != queued.file_path);
                        for path in saved_path.iter().chain(std::iter::once(&queued.file_path)) {
                            if let Err(e) = tokio::fs::remove_file(path).await {
                                log::debug!("No partial download to remove at {path}: {e:?}");
                            }
                        }
                        Err(ProcessDownloadQueueError::Cancelled)
                    }
                }
            };
            CANCELLATIONS.lock().unwrap().remove(&task.id);

            let mut state = self.state.write().await;

            match &result {
                Err(ProcessDownloadQueueError::Cancelled) => {
                    log::debug!("Cancelled download task {}", task.id);
                    self.update_task_state(&mut task, DownloadTaskState::Cancelled)
                        .await?;
                }
                Err(err) => {
                    log::error!("Encountered error when processing task in DownloadQueue: {err:?}");
                    task.error = Some(err.describe());
                    self.update_task_state(&mut task, DownloadTaskState::Error)
                        .await?;
                }
                Ok(_) => {}
            }

            state.results.push(result);
            let saved_path = state
                .task_path(queued.id)
                .unwrap_or(&task.file_path)
                .to_string();
            state.finish_task(&queued, &saved_path);
        }

        Ok(())
    }

    /// Moves `task` to `state`, stored with its error (only a failed task
    /// keeps one), and tells the listeners.
    async fn update_task_state(
        &self,
        task: &mut DownloadTask,
        state: DownloadTaskState,
    ) -> Result<Row, UpdateTaskError> {
        task.state = state;
        if state != DownloadTaskState::Error {
            task.error = None;
        }

        let row = self
            .update_task(
                task.id,
                &[
                    (
                        "state",
                        DatabaseValue::String(task.state.as_ref().to_string()),
                    ),
                    ("error", DatabaseValue::StringOpt(task.error.clone())),
                ],
            )
            .await;

        self.notify_state(task).await;

        row
    }

    /// Tells the listeners `task` is in its state.
    async fn notify_state(&self, task: &DownloadTask) {
        for listener in &self.progress_listeners {
            listener(&ProgressEvent::State {
                task: task.clone(),
                state: task.state,
            })
            .await;
        }
    }

    /// Records the size of the file a finished `task` saved as its size,
    /// which may differ from the stream it fetched (a video's audio is
    /// remuxed). The size it fetched stays when the file can't be measured.
    async fn record_saved_size(&self, task: &mut DownloadTask) {
        let size = match tokio::fs::metadata(&task.file_path).await {
            Ok(metadata) => metadata.len(),
            Err(e) => {
                log::debug!("No saved size for task {}: {e:?}", task.id);
                return;
            }
        };
        task.total_bytes = Some(size);
        if let Err(e) = self
            .update_task(task.id, &[("total_bytes", DatabaseValue::UInt64(size))])
            .await
        {
            log::error!("Failed to set DownloadTask total_bytes: {e:?}");
        }
    }

    async fn update_task(
        &self,
        task_id: u64,
        values: &[(&str, DatabaseValue)],
    ) -> Result<Row, UpdateTaskError> {
        let db = self.database.clone().ok_or(UpdateTaskError::NoDatabase)?;

        db.update("download_tasks")
            .where_eq("id", task_id)
            .values(values.to_vec())
            .execute_first(&*db)
            .await?
            .ok_or(UpdateTaskError::NoRow)
    }

    #[allow(
        unreachable_code,
        unused,
        clippy::too_many_lines,
        clippy::uninhabited_references,
        clippy::cognitive_complexity
    )]
    async fn process_task(
        &self,
        task: &mut DownloadTask,
    ) -> Result<ProcessDownloadTaskResponse, ProcessDownloadQueueError> {
        log::debug!("Processing task {task:?}");

        self.update_task_state(task, DownloadTaskState::Started)
            .await?;

        let mut task_size = None;
        let database = self
            .database
            .clone()
            .ok_or(ProcessDownloadQueueError::NoDatabase)?;

        let task_id = task.id;
        let listeners = self.progress_listeners.clone();
        let mut send_task = task.clone();

        let on_progress = Box::new({
            let database = database.clone();
            let state = self.state.clone();
            move |event: GenericProgressEvent| {
                if let GenericProgressEvent::Path { path } = &event {
                    path.clone_into(&mut send_task.file_path);
                }
                let database = database.clone();
                let state = state.clone();
                let send_task = send_task.clone();
                let listeners = listeners.clone();
                Box::pin(async move {
                    match event.clone() {
                        GenericProgressEvent::Path { path } => {
                            log::debug!("Task {task_id} is saved at {path}");
                            state.write().await.set_task_path(task_id, &path);
                            if let Err(err) = database
                                .update("download_tasks")
                                .where_eq("id", task_id)
                                .value("file_path", path)
                                .execute_first(&*database)
                                .await
                            {
                                log::error!("Failed to set DownloadTask file_path: {err:?}");
                            }
                        }
                        GenericProgressEvent::Size { bytes, .. } => {
                            log::debug!("Got size of task: {bytes:?}");
                            if let Some(size) = bytes {
                                task_size.replace(size);
                                let database = database.clone();
                                switchy_async::runtime::Handle::current().spawn_with_name(
                                    "downloader: queue - on_progress - size",
                                    async move {
                                        if let Err(err) = database
                                            .update("download_tasks")
                                            .where_eq("id", task_id)
                                            .value("total_bytes", size)
                                            .execute_first(&*database)
                                            .await
                                        {
                                            log::error!(
                                                "Failed to set DownloadTask total_bytes: {err:?}"
                                            );
                                        }
                                    },
                                );
                            }
                        }
                        GenericProgressEvent::Speed { .. }
                        | GenericProgressEvent::BytesRead { .. } => {}
                    }

                    let event = match event {
                        // Not a progress event of its own: the task's path is updated
                        // in the events that follow.
                        GenericProgressEvent::Path { .. } => return,
                        GenericProgressEvent::Size { bytes } => ProgressEvent::Size {
                            task: send_task.clone(),
                            bytes,
                        },
                        GenericProgressEvent::Speed { bytes_per_second } => ProgressEvent::Speed {
                            task: send_task.clone(),
                            bytes_per_second,
                        },
                        GenericProgressEvent::BytesRead { read, total } => {
                            ProgressEvent::BytesRead {
                                task: send_task.clone(),
                                read,
                                total,
                            }
                        }
                    };
                    for listener in &listeners {
                        listener(&event).await;
                    }
                }) as ProgressListenerFut
            }
        });

        let downloader = self
            .downloader
            .clone()
            .ok_or(ProcessDownloadQueueError::NoDownloader)?;

        let path = PathBuf::from_str(&task.file_path).unwrap();

        let scanner = if self.scan {
            let scan_paths = moosicbox_scan::get_scan_paths(&database.clone()).await?;

            if scan_paths.iter().any(|x| path.starts_with(x)) {
                Some(moosicbox_scan::Scanner::new(
                    moosicbox_scan::event::ScanTask::Local {
                        paths: vec![path.parent().unwrap().to_str().unwrap().to_string()],
                    },
                ))
            } else {
                None
            }
        } else {
            None
        };

        match &task.item {
            DownloadItem::Track {
                track_id,
                quality,
                source,
                ..
            } => {
                let saved = downloader
                    .download_track_id(
                        &task.file_path,
                        track_id,
                        *quality,
                        source.clone(),
                        on_progress,
                        Some(*TIMEOUT_DURATION),
                    )
                    .await?;

                self.record_saved_path(&database, task, &saved.path).await?;
                let path = PathBuf::from_str(&saved.path).unwrap();

                if let Some(scanner) = scanner {
                    let metadata = tokio::fs::File::open(&path).await?.metadata().await?;

                    moosicbox_scan::local::scan_items(
                        vec![ScanItem::Track {
                            path,
                            metadata,
                            track: Some(saved.track),
                        }],
                        &database,
                        CancellationToken::new(),
                        scanner.clone(),
                    )
                    .await?;

                    scanner.on_scan_finished().await;
                }
            }
            DownloadItem::AlbumCover {
                album_id, source, ..
            } => {
                let album = downloader
                    .download_album_cover(&task.file_path, album_id, source.clone(), on_progress)
                    .await?;

                if let Some(scanner) = scanner {
                    let metadata = tokio::fs::File::open(&path).await?.metadata().await?;

                    moosicbox_scan::local::scan_items(
                        vec![ScanItem::AlbumCover {
                            path,
                            metadata,
                            album: Some(album),
                        }],
                        &database,
                        CancellationToken::new(),
                        scanner.clone(),
                    )
                    .await?;

                    scanner.on_scan_finished().await;
                }
            }
            DownloadItem::Video {
                video_id,
                quality,
                source,
                ..
            } => {
                let saved = downloader
                    .download_video_id(
                        &task.file_path,
                        video_id,
                        *quality,
                        source.clone(),
                        on_progress,
                        Some(*TIMEOUT_DURATION),
                    )
                    .await?;
                // Not scanned: the file is the library video's audio, not music.
                self.record_saved_path(&database, task, &saved.path).await?;
            }
            DownloadItem::ArtistCover {
                album_id, source, ..
            } => {
                let artist = downloader
                    .download_artist_cover(&task.file_path, album_id, source.clone(), on_progress)
                    .await?;

                if let Some(scanner) = scanner {
                    let metadata = tokio::fs::File::open(&path).await?.metadata().await?;

                    moosicbox_scan::local::scan_items(
                        vec![ScanItem::ArtistCover {
                            path,
                            metadata,
                            artist: Some(artist),
                        }],
                        &database,
                        CancellationToken::new(),
                        scanner.clone(),
                    )
                    .await?;

                    scanner.on_scan_finished().await;
                }
            }
        }

        if let Some(size) = task_size {
            task.total_bytes.replace(size);
        }
        self.record_saved_size(task).await;

        self.update_task_state(task, DownloadTaskState::Finished)
            .await?;

        Ok(ProcessDownloadTaskResponse { task_id: task.id })
    }
}

impl DownloadQueue {
    /// Records that `task` was saved at `saved_path`.
    ///
    /// A track or video is named for the container it was downloaded in, which the
    /// task's path only guessed. The download usually said so as it went (a `Path`
    /// event); otherwise the task's stored path is updated now.
    async fn record_saved_path(
        &self,
        database: &LibraryDatabase,
        task: &mut DownloadTask,
        saved_path: &str,
    ) -> Result<(), ProcessDownloadQueueError> {
        let known_path = self
            .state
            .read()
            .await
            .task_path(task.id)
            .map_or_else(|| task.file_path.clone(), str::to_string);
        if saved_path != known_path {
            database
                .update("download_tasks")
                .where_eq("id", task.id)
                .value("file_path", saved_path)
                .execute_first(&**database)
                .await?;
            self.state.write().await.set_task_path(task.id, saved_path);
        }
        saved_path.clone_into(&mut task.file_path);
        Ok(())
    }
}

impl Default for DownloadQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DownloadQueue {
    fn drop(&mut self) {
        let handle = self.join_handle.clone();

        switchy_async::runtime::Handle::current().spawn_with_name(
            "downloader: queue - drop",
            async move {
                let mut handle = handle.lock().await;
                if let Some(handle) = handle.as_mut()
                    && !handle.is_finished()
                    && let Err(err) = handle.await
                {
                    log::error!("Failed to drop DownloadQueue: {err:?}");
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use moosicbox_music_api::models::AudioQualityTier;
    use moosicbox_music_models::{Album, ApiSource, Artist, Track, id::Id};
    use pretty_assertions::assert_eq;
    use switchy_database::{
        Database, Row,
        query::*,
        schema::{
            AlterTableStatement, ColumnInfo, CreateIndexStatement, CreateTableStatement,
            DropIndexStatement, DropTableStatement, TableInfo,
        },
    };

    use crate::{
        DownloadApiSource,
        db::models::{DownloadItem, DownloadTaskState},
    };

    use super::*;

    /// Downloads nothing; with `extension`, "saves" the file with that extension instead of
    /// the task's, like a download whose container differs from the guess, and says so
    /// with a [`GenericProgressEvent::Path`]. With `stall`, it writes part of the file and
    /// never finishes, like a download in progress.
    #[derive(Default)]
    struct TestDownloader {
        extension: Option<&'static str>,
        stall: bool,
    }

    /// The id of a video [`TestDownloader`] fails to download, as one with
    /// no audio-only stream.
    const NO_AUDIO_ONLY_VIDEO: &str = "no-audio-only";

    static TIDAL_API_SOURCE: LazyLock<ApiSource> =
        LazyLock::new(|| ApiSource::register("Tidal", "Tidal"));

    #[async_trait]
    impl Downloader for TestDownloader {
        async fn download_track_id(
            &self,
            path: &str,
            track_id: &Id,
            _quality: AudioQualityTier,
            _source: DownloadApiSource,
            mut on_progress: ProgressListener,
            _timeout_duration: Option<Duration>,
        ) -> Result<crate::DownloadedTrack, DownloadTrackError> {
            let path = self.extension.map_or_else(
                || path.to_string(),
                |extension| {
                    PathBuf::from(path)
                        .with_extension(extension)
                        .to_str()
                        .unwrap()
                        .to_string()
                },
            );
            if self.extension.is_some() {
                on_progress(GenericProgressEvent::Path { path: path.clone() }).await;
            }
            if self.stall {
                std::fs::write(&path, b"partial").unwrap();
                std::future::pending::<()>().await;
            }
            Ok(crate::DownloadedTrack {
                track: Track {
                    id: track_id.to_owned(),
                    ..Default::default()
                },
                path,
            })
        }

        async fn download_album_cover(
            &self,
            _path: &str,
            album_id: &Id,
            _source: DownloadApiSource,
            _on_size: ProgressListener,
        ) -> Result<Album, DownloadAlbumError> {
            Ok(Album {
                id: album_id.to_owned(),
                ..Default::default()
            })
        }

        async fn download_artist_cover(
            &self,
            _path: &str,
            _album_id: &Id,
            _source: DownloadApiSource,
            _on_size: ProgressListener,
        ) -> Result<Artist, DownloadAlbumError> {
            Ok(Artist::default())
        }

        async fn download_video_id(
            &self,
            path: &str,
            video_id: &Id,
            _quality: AudioQualityTier,
            _source: DownloadApiSource,
            mut on_progress: ProgressListener,
            _timeout_duration: Option<Duration>,
        ) -> Result<crate::video::DownloadedVideo, crate::video::DownloadVideoError> {
            // A video with only a muxed stream, which isn't downloaded
            if *video_id == Id::from(NO_AUDIO_ONLY_VIDEO) {
                return Err(crate::video::DownloadVideoError::NotAudioOnly(
                    moosicbox_music_api::models::StreamFormat::default(),
                ));
            }
            let path = self.extension.map_or_else(
                || path.to_string(),
                |extension| {
                    PathBuf::from(path)
                        .with_extension(extension)
                        .to_str()
                        .unwrap()
                        .to_string()
                },
            );
            if self.extension.is_some() {
                on_progress(GenericProgressEvent::Path { path: path.clone() }).await;
            }
            if self.stall {
                std::fs::write(&path, b"partial").unwrap();
                std::future::pending::<()>().await;
            }
            Ok(crate::video::DownloadedVideo {
                video: moosicbox_video_models::Video {
                    id: video_id.to_owned(),
                    ..Default::default()
                },
                path,
            })
        }
    }

    /// The table and columns of each update a [`TestDatabase`] ran.
    type Updates = Arc<std::sync::Mutex<Vec<(String, Vec<String>)>>>;

    /// Answers every query with nothing, and records the columns each update sets.
    #[derive(Debug, Default)]
    struct TestDatabase {
        updates: Updates,
    }

    #[async_trait]
    impl Database for TestDatabase {
        async fn query(&self, _query: &SelectQuery<'_>) -> Result<Vec<Row>, DatabaseError> {
            Ok(vec![])
        }

        async fn query_first(
            &self,
            _query: &SelectQuery<'_>,
        ) -> Result<Option<Row>, DatabaseError> {
            Ok(None)
        }

        async fn exec_delete(
            &self,
            _statement: &DeleteStatement<'_>,
        ) -> Result<Vec<Row>, DatabaseError> {
            Ok(vec![])
        }

        async fn exec_delete_first(
            &self,
            _statement: &DeleteStatement<'_>,
        ) -> Result<Option<Row>, DatabaseError> {
            Ok(None)
        }

        async fn exec_insert(
            &self,
            _statement: &InsertStatement<'_>,
        ) -> Result<Row, DatabaseError> {
            Ok(Row { columns: vec![] })
        }

        async fn exec_update(
            &self,
            _statement: &UpdateStatement<'_>,
        ) -> Result<Vec<Row>, DatabaseError> {
            Ok(vec![Row { columns: vec![] }])
        }

        async fn exec_update_first(
            &self,
            statement: &UpdateStatement<'_>,
        ) -> Result<Option<Row>, DatabaseError> {
            self.updates.lock().unwrap().push((
                statement.table_name.to_string(),
                statement
                    .values
                    .iter()
                    .map(|(column, _)| (*column).to_string())
                    .collect(),
            ));
            Ok(Some(Row { columns: vec![] }))
        }

        async fn exec_upsert(
            &self,
            _statement: &UpsertStatement<'_>,
        ) -> Result<Vec<Row>, DatabaseError> {
            Ok(vec![Row { columns: vec![] }])
        }

        async fn exec_upsert_first(
            &self,
            _statement: &UpsertStatement<'_>,
        ) -> Result<Row, DatabaseError> {
            Ok(Row { columns: vec![] })
        }

        async fn exec_upsert_multi(
            &self,
            _statement: &UpsertMultiStatement<'_>,
        ) -> Result<Vec<Row>, DatabaseError> {
            Ok(vec![Row { columns: vec![] }])
        }

        async fn exec_create_table(
            &self,
            _statement: &CreateTableStatement<'_>,
        ) -> Result<(), DatabaseError> {
            Ok(())
        }

        async fn exec_drop_table(
            &self,
            _statement: &DropTableStatement<'_>,
        ) -> Result<(), DatabaseError> {
            Ok(())
        }

        async fn exec_create_index(
            &self,
            _statement: &CreateIndexStatement<'_>,
        ) -> Result<(), DatabaseError> {
            Ok(())
        }

        async fn exec_drop_index(
            &self,
            _statement: &DropIndexStatement<'_>,
        ) -> Result<(), DatabaseError> {
            Ok(())
        }

        async fn exec_alter_table(
            &self,
            _statement: &AlterTableStatement<'_>,
        ) -> Result<(), DatabaseError> {
            Ok(())
        }

        #[cfg(feature = "raw-sql")]
        async fn exec_raw(&self, _statement: &str) -> Result<(), DatabaseError> {
            Ok(())
        }

        #[cfg(feature = "raw-sql")]
        async fn query_raw(&self, _statement: &str) -> Result<Vec<Row>, DatabaseError> {
            Ok(vec![])
        }

        async fn table_exists(&self, _table_name: &str) -> Result<bool, DatabaseError> {
            Ok(false)
        }

        async fn get_table_info(
            &self,
            _table_name: &str,
        ) -> Result<Option<TableInfo>, DatabaseError> {
            Ok(None)
        }

        async fn get_table_columns(
            &self,
            _table_name: &str,
        ) -> Result<Vec<ColumnInfo>, DatabaseError> {
            Ok(vec![])
        }

        async fn column_exists(
            &self,
            _table_name: &str,
            _column_name: &str,
        ) -> Result<bool, DatabaseError> {
            Ok(false)
        }

        async fn list_tables(&self) -> Result<Vec<String>, DatabaseError> {
            Ok(vec![])
        }

        async fn begin_transaction(
            &self,
        ) -> Result<Box<dyn switchy_database::DatabaseTransaction>, DatabaseError> {
            unimplemented!("Transaction support not implemented for test database")
        }
    }

    fn new_queue() -> DownloadQueue {
        DownloadQueue::new()
            .with_scan(false)
            .with_database(LibraryDatabase {
                database: Arc::new(Box::new(TestDatabase::default())),
            })
            .with_downloader(Box::new(TestDownloader::default()))
    }

    fn track_task(id: u64, file_path: String) -> DownloadTask {
        DownloadTask {
            id,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Track {
                track_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                quality: AudioQualityTier::Highest,
                artist_id: 1.into(),
                artist: "artist".into(),
                album_id: 1.into(),
                album: "album".into(),
                title: "title".into(),
                contains_cover: false,
            },
            file_path,
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        }
    }

    /// A track saved under another extension than its task guessed has its task's
    /// `file_path` updated; one saved where the task said is left alone.
    #[test_log::test(switchy_async::test)]
    async fn a_track_saved_under_another_extension_updates_its_task_path() {
        for (extension, path_updated) in [(Some("mp3"), true), (None, false)] {
            let database = TestDatabase::default();
            let updates = database.updates.clone();
            let mut queue = DownloadQueue::new()
                .with_scan(false)
                .with_database(LibraryDatabase {
                    database: Arc::new(Box::new(database)),
                })
                .with_downloader(Box::new(TestDownloader {
                    extension,
                    stall: false,
                }));
            queue
                .add_task_to_queue(track_task(7, "/music/artist/album/1_title.flac".into()))
                .await;
            queue.process().await.unwrap().unwrap();
            queue.shutdown().await.unwrap();

            let results = queue.state.read().await.results.len();
            assert_eq!(results, 1, "{extension:?}");
            let file_path_updates = updates
                .lock()
                .unwrap()
                .iter()
                .filter(|(table, columns)| {
                    table == "download_tasks" && columns.iter().any(|c| c == "file_path")
                })
                .count();
            assert_eq!(
                file_path_updates,
                usize::from(path_updated),
                "{extension:?}"
            );
        }
    }

    fn video_task(id: u64, file_path: String) -> DownloadTask {
        DownloadTask {
            id,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Video {
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                video_id: "dQw4w9WgXcQ".into(),
                quality: AudioQualityTier::Highest,
                channel_id: None,
                channel: Some("channel".into()),
                title: "title".into(),
                contains_cover: true,
            },
            file_path,
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        }
    }

    /// A video saved as another file than its task guessed (an `.m4a` rather than an
    /// `.opus`) has its task's `file_path` updated, and finishes.
    #[test_log::test(switchy_async::test)]
    async fn a_video_saved_as_another_file_updates_its_task_path() {
        for (extension, path_updated) in [(Some("m4a"), true), (None, false)] {
            let database = TestDatabase::default();
            let updates = database.updates.clone();
            let mut queue = DownloadQueue::new()
                .with_scan(false)
                .with_database(LibraryDatabase {
                    database: Arc::new(Box::new(database)),
                })
                .with_downloader(Box::new(TestDownloader {
                    extension,
                    stall: false,
                }));
            queue
                .add_task_to_queue(video_task(9, "/videos/channel/title_id.opus".into()))
                .await;
            queue.process().await.unwrap().unwrap();
            queue.shutdown().await.unwrap();

            let state = queue.state.read().await;
            assert_eq!(state.results.len(), 1, "{extension:?}");
            assert!(state.results[0].is_ok(), "{:?}", state.results[0]);
            drop(state);
            let updates = updates.lock().unwrap().clone();
            let file_path_updates = updates
                .iter()
                .filter(|(table, columns)| {
                    table == "download_tasks" && columns.iter().any(|c| c == "file_path")
                })
                .count();
            assert_eq!(
                file_path_updates,
                usize::from(path_updated),
                "{extension:?}"
            );
            assert!(
                updates
                    .iter()
                    .any(|(table, columns)| table == "download_tasks"
                        && columns.iter().any(|c| c == "state")),
                "{extension:?}"
            );
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_can_process_single_track_download_task() {
        let mut queue = new_queue();
        let file_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("test")
            .join("test.m4a")
            .to_str()
            .unwrap()
            .to_string();

        queue
            .add_task_to_queue(DownloadTask {
                id: 1,
                state: DownloadTaskState::Pending,
                item: DownloadItem::Track {
                    track_id: 1.into(),
                    source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                    quality: AudioQualityTier::Highest,
                    artist_id: 1.into(),
                    artist: "artist".into(),
                    album_id: 1.into(),
                    album: "album".into(),
                    title: "title".into(),
                    contains_cover: false,
                },
                file_path,
                created: String::new(),
                updated: String::new(),
                total_bytes: None,
                error: None,
            })
            .await;

        queue.process().await.unwrap().unwrap();
        queue.shutdown().await.unwrap();

        let responses = queue
            .state
            .read()
            .await
            .results
            .iter()
            .map(|result| result.as_ref().ok().cloned())
            .collect::<Vec<_>>();

        assert_eq!(
            responses,
            vec![Some(ProcessDownloadTaskResponse { task_id: 1 })]
        );
    }

    /// While a download saved under another extension than its task guessed runs, the
    /// queue knows the file by its new path: progress reads it, and cancelling removes it.
    #[test_log::test(switchy_async::test(no_simulator))]
    async fn cancelling_a_renamed_download_removes_its_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let queued_path = dir.path().join("1_title.flac");
        let saved_path = dir.path().join("1_title.mp3");
        let database = TestDatabase::default();
        let updates = database.updates.clone();
        let mut queue = DownloadQueue::new()
            .with_scan(false)
            .with_database(LibraryDatabase {
                database: Arc::new(Box::new(database)),
            })
            .with_downloader(Box::new(TestDownloader {
                extension: Some("mp3"),
                stall: true,
            }));
        queue
            .add_task_to_queue(track_task(9101, queued_path.to_str().unwrap().to_string()))
            .await;
        let handle = queue.process();

        let mut waited = Duration::ZERO;
        while !saved_path.exists() {
            assert!(
                waited < Duration::from_secs(10),
                "the download never started"
            );
            switchy_async::time::sleep(Duration::from_millis(10)).await;
            waited += Duration::from_millis(10);
        }
        assert_eq!(
            queue.current_task().await.map(|task| task.file_path),
            Some(saved_path.to_str().unwrap().to_string()),
            "the running task is known by where it's saved"
        );
        assert!(
            updates.lock().unwrap().iter().any(|(table, columns)| {
                table == "download_tasks" && columns.iter().any(|c| c == "file_path")
            }),
            "the task's stored path is updated before the download finishes"
        );

        assert!(cancel_task(9101));
        handle.await.unwrap().unwrap();
        queue.shutdown().await.unwrap();

        let state = queue.state.read().await;
        assert!(matches!(
            state.results.as_slice(),
            [Err(ProcessDownloadQueueError::Cancelled)]
        ));
        assert!(state.tasks.is_empty(), "the cancelled task left the queue");
        drop(state);
        assert!(!saved_path.exists(), "the partial file is removed");
        assert!(!queued_path.exists());
    }

    #[test_log::test]
    fn a_task_saved_under_another_path_finishes_with_its_duplicates() {
        let mut state = DownloadQueueState::new();
        let task = track_task(1, "/music/1_title.flac".into());
        let duplicate = track_task(2, "/music/1_title.flac".into());
        let other = track_task(3, "/music/2_other.flac".into());
        state.add_tasks_to_queue(vec![task.clone(), duplicate, other]);
        assert_eq!(state.task_path(1), Some("/music/1_title.flac"));
        state.set_task_path(1, "/music/1_title.mp3");
        assert_eq!(state.task_path(1), Some("/music/1_title.mp3"));
        assert_eq!(state.task_path(2), Some("/music/1_title.flac"));
        assert_eq!(state.task_path(9), None);

        state.finish_task(&task, "/music/1_title.mp3");
        assert_eq!(
            state.tasks.iter().map(|task| task.id).collect::<Vec<_>>(),
            vec![3]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_cancelled_waiting_task_is_skipped() {
        let mut queue = new_queue();
        let file_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("test")
            .join("test.m4a")
            .to_str()
            .unwrap()
            .to_string();
        let task = |id: u64| DownloadTask {
            id,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Track {
                track_id: id.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                quality: AudioQualityTier::Highest,
                artist_id: 1.into(),
                artist: "artist".into(),
                album_id: 1.into(),
                album: "album".into(),
                title: "title".into(),
                contains_cover: false,
            },
            file_path: file_path.clone(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };

        queue.add_tasks_to_queue(vec![task(9001), task(9002)]).await;
        assert!(cancel_task(9001));
        assert!(!cancel_task(9003), "a task no queue has can't be cancelled");

        queue.process().await.unwrap().unwrap();
        queue.shutdown().await.unwrap();

        let state = queue.state.read().await;
        assert!(matches!(
            state.results.as_slice(),
            [
                Err(ProcessDownloadQueueError::Cancelled),
                Ok(ProcessDownloadTaskResponse { task_id: 9002 }),
            ]
        ));
        drop(state);
        assert!(!cancel_task(9001), "finished tasks leave the registry");
        assert!(
            PathBuf::from(&file_path).exists(),
            "skipped tasks keep files"
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_can_process_multiple_track_download_tasks() {
        let mut queue = new_queue();
        let file_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("test")
            .join("test.m4a")
            .to_str()
            .unwrap()
            .to_string();

        queue
            .add_tasks_to_queue(vec![
                DownloadTask {
                    id: 1,
                    state: DownloadTaskState::Pending,
                    item: DownloadItem::Track {
                        track_id: 1.into(),
                        source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                        quality: AudioQualityTier::Highest,
                        artist_id: 1.into(),
                        artist: "artist".into(),
                        album_id: 1.into(),
                        album: "album".into(),
                        title: "title".into(),
                        contains_cover: false,
                    },
                    file_path: file_path.clone(),
                    created: String::new(),
                    updated: String::new(),
                    total_bytes: None,
                    error: None,
                },
                DownloadTask {
                    id: 2,
                    state: DownloadTaskState::Pending,
                    item: DownloadItem::Track {
                        track_id: 2.into(),
                        source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                        quality: AudioQualityTier::Highest,
                        artist_id: 1.into(),
                        artist: "artist".into(),
                        album_id: 1.into(),
                        album: "album".into(),
                        title: "title".into(),
                        contains_cover: false,
                    },
                    file_path,
                    created: String::new(),
                    updated: String::new(),
                    total_bytes: None,
                    error: None,
                },
            ])
            .await;

        queue.process().await.unwrap().unwrap();
        queue.shutdown().await.unwrap();

        let responses = queue
            .state
            .read()
            .await
            .results
            .iter()
            .map(|result| result.as_ref().ok().cloned())
            .collect::<Vec<_>>();

        assert_eq!(
            responses,
            vec![
                Some(ProcessDownloadTaskResponse { task_id: 1 }),
                Some(ProcessDownloadTaskResponse { task_id: 2 })
            ]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_can_process_duplicate_track_download_tasks() {
        let mut queue = new_queue();
        let file_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("test")
            .join("test.m4a")
            .to_str()
            .unwrap()
            .to_string();

        queue
            .add_tasks_to_queue(vec![
                DownloadTask {
                    id: 1,
                    state: DownloadTaskState::Pending,
                    item: DownloadItem::Track {
                        track_id: 1.into(),
                        source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                        quality: AudioQualityTier::Highest,
                        artist_id: 1.into(),
                        artist: "artist".into(),
                        album_id: 1.into(),
                        album: "album".into(),
                        title: "title".into(),
                        contains_cover: false,
                    },
                    file_path: file_path.clone(),
                    created: String::new(),
                    updated: String::new(),
                    total_bytes: None,
                    error: None,
                },
                DownloadTask {
                    id: 1,
                    state: DownloadTaskState::Pending,
                    item: DownloadItem::Track {
                        track_id: 1.into(),
                        source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                        quality: AudioQualityTier::Highest,
                        artist_id: 1.into(),
                        artist: "artist".into(),
                        album_id: 1.into(),
                        album: "album".into(),
                        title: "title".into(),
                        contains_cover: false,
                    },
                    file_path,
                    created: String::new(),
                    updated: String::new(),
                    total_bytes: None,
                    error: None,
                },
            ])
            .await;

        queue.process().await.unwrap().unwrap();
        queue.shutdown().await.unwrap();

        let responses = queue
            .state
            .read()
            .await
            .results
            .iter()
            .map(|result| result.as_ref().ok().cloned())
            .collect::<Vec<_>>();

        assert_eq!(
            responses,
            vec![Some(ProcessDownloadTaskResponse { task_id: 1 })]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_can_process_another_track_download_task_after_processing_has_already_started() {
        let mut queue = new_queue();
        let file_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("test")
            .join("test.m4a")
            .to_str()
            .unwrap()
            .to_string();

        queue
            .add_task_to_queue(DownloadTask {
                id: 1,
                state: DownloadTaskState::Pending,
                item: DownloadItem::Track {
                    track_id: 1.into(),
                    source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                    quality: AudioQualityTier::Highest,
                    artist_id: 1.into(),
                    artist: "artist".into(),
                    album_id: 1.into(),
                    album: "album".into(),
                    title: "title".into(),
                    contains_cover: false,
                },
                file_path: file_path.clone(),
                created: String::new(),
                updated: String::new(),
                total_bytes: None,
                error: None,
            })
            .await;

        queue.process();

        queue
            .add_task_to_queue(DownloadTask {
                id: 2,
                state: DownloadTaskState::Pending,
                item: DownloadItem::Track {
                    track_id: 2.into(),
                    source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                    quality: AudioQualityTier::Highest,
                    artist_id: 1.into(),
                    artist: "artist".into(),
                    album_id: 1.into(),
                    album: "album".into(),
                    title: "title".into(),
                    contains_cover: false,
                },
                file_path,
                created: String::new(),
                updated: String::new(),
                total_bytes: None,
                error: None,
            })
            .await;

        switchy_async::time::sleep(std::time::Duration::from_millis(0)).await;

        queue.shutdown().await.unwrap();

        let responses = queue
            .state
            .read()
            .await
            .results
            .iter()
            .map(|result| result.as_ref().ok().cloned())
            .collect::<Vec<_>>();

        assert_eq!(
            responses,
            vec![
                Some(ProcessDownloadTaskResponse { task_id: 1 }),
                Some(ProcessDownloadTaskResponse { task_id: 2 })
            ]
        );
    }

    #[test_log::test]
    fn test_download_queue_state_new_is_empty() {
        let state = DownloadQueueState::new();

        assert_eq!(state.tasks.len(), 0);
        assert_eq!(state.results.len(), 0);
        assert!(state.current_task().is_none());
    }

    #[test_log::test]
    fn test_download_queue_state_add_task_to_queue() {
        let mut state = DownloadQueueState::new();
        let task = DownloadTask {
            id: 1,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Track {
                track_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                quality: AudioQualityTier::Highest,
                artist_id: 1.into(),
                artist: "artist".into(),
                album_id: 1.into(),
                album: "album".into(),
                title: "title".into(),
                contains_cover: false,
            },
            file_path: "/test/path".to_string(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };

        state.add_tasks_to_queue(vec![task]);

        assert_eq!(state.tasks.len(), 1);
        assert!(state.current_task().is_some());
        assert_eq!(state.current_task().unwrap().id, 1);
    }

    #[test_log::test]
    fn test_download_queue_state_add_tasks_to_queue() {
        let mut state = DownloadQueueState::new();
        let task1 = DownloadTask {
            id: 1,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Track {
                track_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                quality: AudioQualityTier::Highest,
                artist_id: 1.into(),
                artist: "artist".into(),
                album_id: 1.into(),
                album: "album".into(),
                title: "title".into(),
                contains_cover: false,
            },
            file_path: "/test/path1".to_string(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };
        let task2 = DownloadTask {
            id: 2,
            state: DownloadTaskState::Pending,
            item: DownloadItem::AlbumCover {
                album_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                artist_id: 1.into(),
                artist: "artist".into(),
                title: "album".into(),
                contains_cover: true,
            },
            file_path: "/test/path2".to_string(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };

        state.add_tasks_to_queue(vec![task1, task2]);

        assert_eq!(state.tasks.len(), 2);
        assert_eq!(state.current_task().unwrap().id, 1);
    }

    #[test_log::test]
    fn test_download_queue_state_finish_task_removes_matching_task() {
        let mut state = DownloadQueueState::new();
        let task = DownloadTask {
            id: 1,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Track {
                track_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                quality: AudioQualityTier::Highest,
                artist_id: 1.into(),
                artist: "artist".into(),
                album_id: 1.into(),
                album: "album".into(),
                title: "title".into(),
                contains_cover: false,
            },
            file_path: "/test/path".to_string(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };

        state.add_tasks_to_queue(vec![task.clone()]);
        assert_eq!(state.tasks.len(), 1);

        state.finish_task(&task, &task.file_path);
        assert_eq!(state.tasks.len(), 0);
    }

    #[test_log::test]
    fn test_download_queue_state_finish_task_does_not_remove_different_path() {
        let mut state = DownloadQueueState::new();
        let task1 = DownloadTask {
            id: 1,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Track {
                track_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                quality: AudioQualityTier::Highest,
                artist_id: 1.into(),
                artist: "artist".into(),
                album_id: 1.into(),
                album: "album".into(),
                title: "title".into(),
                contains_cover: false,
            },
            file_path: "/test/path1".to_string(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };
        let task2 = DownloadTask {
            id: 2,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Track {
                track_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                quality: AudioQualityTier::Highest,
                artist_id: 1.into(),
                artist: "artist".into(),
                album_id: 1.into(),
                album: "album".into(),
                title: "title".into(),
                contains_cover: false,
            },
            file_path: "/test/path2".to_string(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };

        state.add_tasks_to_queue(vec![task1.clone()]);
        state.add_tasks_to_queue(vec![task2]);

        state.finish_task(&task1, &task1.file_path);
        assert_eq!(state.tasks.len(), 1);
        assert_eq!(state.tasks[0].file_path, "/test/path2");
    }

    #[test_log::test]
    fn test_download_queue_state_finish_task_does_not_remove_different_item_type() {
        let mut state = DownloadQueueState::new();
        let track_task = DownloadTask {
            id: 1,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Track {
                track_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                quality: AudioQualityTier::Highest,
                artist_id: 1.into(),
                artist: "artist".into(),
                album_id: 1.into(),
                album: "album".into(),
                title: "title".into(),
                contains_cover: false,
            },
            file_path: "/test/path".to_string(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };
        let cover_task = DownloadTask {
            id: 2,
            state: DownloadTaskState::Pending,
            item: DownloadItem::AlbumCover {
                album_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                artist_id: 1.into(),
                artist: "artist".into(),
                title: "album".into(),
                contains_cover: true,
            },
            file_path: "/test/path".to_string(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };

        state.add_tasks_to_queue(vec![track_task.clone()]);
        state.add_tasks_to_queue(vec![cover_task]);

        // Finishing track_task should only remove the track, not the album cover
        state.finish_task(&track_task, &track_task.file_path);
        assert_eq!(state.tasks.len(), 1);
        assert!(matches!(
            state.tasks[0].item,
            DownloadItem::AlbumCover { .. }
        ));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_has_database_false_initially() {
        let queue = DownloadQueue::new();
        assert!(!queue.has_database());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_has_database_true_after_with_database() {
        let queue = DownloadQueue::new().with_database(LibraryDatabase {
            database: Arc::new(Box::new(TestDatabase::default())),
        });
        assert!(queue.has_database());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_has_downloader_false_initially() {
        let queue = DownloadQueue::new();
        assert!(!queue.has_downloader());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_has_downloader_true_after_with_downloader() {
        let queue = DownloadQueue::new().with_downloader(Box::new(TestDownloader::default()));
        assert!(queue.has_downloader());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_speed_returns_none_without_downloader() {
        let queue = DownloadQueue::new();
        assert!(queue.speed().is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_current_task_returns_none_when_empty() {
        let queue = DownloadQueue::new();
        assert!(queue.current_task().await.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_current_task_returns_first_task() {
        let mut queue = DownloadQueue::new();
        let task = DownloadTask {
            id: 42,
            state: DownloadTaskState::Pending,
            item: DownloadItem::Track {
                track_id: 1.into(),
                source: DownloadApiSource::Api(TIDAL_API_SOURCE.clone()),
                quality: AudioQualityTier::Highest,
                artist_id: 1.into(),
                artist: "artist".into(),
                album_id: 1.into(),
                album: "album".into(),
                title: "title".into(),
                contains_cover: false,
            },
            file_path: "/test/path".to_string(),
            created: String::new(),
            updated: String::new(),
            total_bytes: None,
            error: None,
        };

        queue.add_task_to_queue(task).await;

        let current = queue.current_task().await;
        assert!(current.is_some());
        assert_eq!(current.unwrap().id, 42);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_default_creates_empty_queue() {
        let queue = DownloadQueue::default();

        assert!(!queue.has_database());
        assert!(!queue.has_downloader());
        assert!(queue.scan);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_with_scan_false() {
        let queue = DownloadQueue::new().with_scan(false);

        assert!(!queue.scan);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_download_queue_with_scan_true() {
        let queue = DownloadQueue::new().with_scan(false).with_scan(true);

        assert!(queue.scan);
    }

    /// A task's state as a listener heard it: (id, state, size, error).
    type HeardState = (u64, DownloadTaskState, Option<u64>, Option<String>);

    /// Listens to a queue's task states.
    fn state_listener() -> (ProgressListenerRef, Arc<std::sync::Mutex<Vec<HeardState>>>) {
        let states = Arc::new(std::sync::Mutex::new(vec![]));
        let listener: ProgressListenerRef = Box::new({
            let states = states.clone();
            move |event| {
                if let ProgressEvent::State { task, state } = event {
                    states.lock().unwrap().push((
                        task.id,
                        *state,
                        task.total_bytes,
                        task.error.clone(),
                    ));
                }
                Box::pin(async {})
            }
        });
        (listener, states)
    }

    /// A task is pending once queued, then started, then finished with the
    /// size of the file it saved (not the stream it fetched), which is
    /// stored.
    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_finished_task_is_the_size_of_the_file_it_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("title_id.opus");
        std::fs::write(&path, vec![0_u8; 1234]).unwrap();
        let database = TestDatabase::default();
        let updates = database.updates.clone();
        let (listener, states) = state_listener();
        let mut queue = DownloadQueue::new()
            .with_scan(false)
            .with_database(LibraryDatabase {
                database: Arc::new(Box::new(database)),
            })
            .with_downloader(Box::new(TestDownloader::default()))
            .add_progress_listener(listener);

        queue
            .add_task_to_queue(DownloadTask {
                total_bytes: Some(99_999),
                ..video_task(5, path.to_str().unwrap().to_string())
            })
            .await;
        queue.process().await.unwrap().unwrap();
        queue.shutdown().await.unwrap();

        assert_eq!(
            states.lock().unwrap().clone(),
            vec![
                (5, DownloadTaskState::Pending, Some(99_999), None),
                (5, DownloadTaskState::Started, Some(99_999), None),
                (5, DownloadTaskState::Finished, Some(1234), None),
            ]
        );
        assert!(
            updates
                .lock()
                .unwrap()
                .iter()
                .any(|(table, columns)| table == "download_tasks"
                    && columns.iter().any(|c| c == "total_bytes")),
            "the saved size is stored"
        );
    }

    /// A task that fails says why in words a person can act on, and keeps
    /// it (stored with its state) until it's queued again.
    #[test_log::test(switchy_async::test)]
    async fn a_failed_task_says_why_until_it_is_queued_again() {
        let database = TestDatabase::default();
        let updates = database.updates.clone();
        let (listener, states) = state_listener();
        let mut queue = DownloadQueue::new()
            .with_scan(false)
            .with_database(LibraryDatabase {
                database: Arc::new(Box::new(database)),
            })
            .with_downloader(Box::new(TestDownloader::default()))
            .add_progress_listener(listener);
        let mut task = video_task(6, "/videos/channel/title_id.opus".into());
        if let DownloadItem::Video { video_id, .. } = &mut task.item {
            *video_id = Id::from(NO_AUDIO_ONLY_VIDEO);
        }

        queue.add_task_to_queue(task.clone()).await;
        queue.process().await.unwrap().unwrap();
        queue.shutdown().await.unwrap();

        let reason = "The video has no audio-only stream to download".to_string();
        assert_eq!(
            states.lock().unwrap().last().cloned(),
            Some((6, DownloadTaskState::Error, None, Some(reason.clone())))
        );
        assert!(
            updates
                .lock()
                .unwrap()
                .iter()
                .any(|(table, columns)| table == "download_tasks"
                    && columns.iter().any(|c| c == "error")),
            "the reason is stored"
        );

        // Queued again, it's pending with no reason, as it's answered and
        // as it's queued
        states.lock().unwrap().clear();
        let queued = queue
            .add_tasks_to_queue(vec![DownloadTask {
                state: DownloadTaskState::Error,
                error: Some(reason),
                ..task
            }])
            .await;
        assert_eq!(
            queued
                .iter()
                .map(|task| (task.id, task.state, task.error.clone()))
                .collect::<Vec<_>>(),
            vec![(6, DownloadTaskState::Pending, None)]
        );
        assert_eq!(
            queue
                .state
                .read()
                .await
                .tasks
                .first()
                .map(|task| task.state),
            Some(DownloadTaskState::Pending)
        );
        assert_eq!(
            states.lock().unwrap().first().cloned(),
            Some((6, DownloadTaskState::Pending, None, None))
        );
    }

    /// A task already waiting isn't queued twice, so it isn't downloaded
    /// twice.
    #[test_log::test(switchy_async::test)]
    async fn a_task_already_queued_is_not_queued_again() {
        let (listener, states) = state_listener();
        let mut queue = DownloadQueue::new().add_progress_listener(listener);
        let task = video_task(7, "/videos/channel/title_id.opus".into());

        queue.add_task_to_queue(task.clone()).await;
        queue
            .add_tasks_to_queue(vec![task, video_task(8, "/videos/other.opus".into())])
            .await;

        let queued = queue
            .state
            .read()
            .await
            .tasks
            .iter()
            .map(|task| task.id)
            .collect::<Vec<_>>();
        assert_eq!(queued, vec![7, 8]);
        // Each was heard as pending once
        assert_eq!(
            states
                .lock()
                .unwrap()
                .iter()
                .map(|(id, state, ..)| (*id, *state))
                .collect::<Vec<_>>(),
            vec![
                (7, DownloadTaskState::Pending),
                (8, DownloadTaskState::Pending)
            ]
        );
    }

    #[test_log::test]
    fn failures_are_described_in_words_a_person_can_act_on() {
        let described = |e: DownloadVideoError| ProcessDownloadQueueError::from(e).describe();
        assert_eq!(
            described(DownloadVideoError::NotFound),
            "The video isn't available to download"
        );
        assert_eq!(
            described(DownloadVideoError::VideoApi(
                moosicbox_video_api::Error::Unauthorized
            )),
            "The video's source needs you to sign in again"
        );
        assert_eq!(
            described(DownloadVideoError::IO(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied
            ))),
            "The download folder can't be written to (permission denied)"
        );
        assert_eq!(
            ProcessDownloadQueueError::IO(std::io::Error::from(std::io::ErrorKind::StorageFull))
                .describe(),
            "The download folder's disk is full"
        );
        assert_eq!(
            ProcessDownloadQueueError::from(DownloadTrackError::NotFound).describe(),
            "The track isn't available to download"
        );
        assert_eq!(
            ProcessDownloadQueueError::from(DownloadAlbumError::NotFound).describe(),
            "The album isn't available anymore"
        );
        // Others keep their cause's own words
        assert!(
            ProcessDownloadQueueError::NoDownloader
                .describe()
                .ends_with("No downloader"),
        );
    }
}
