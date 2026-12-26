//! Download queue management and progress tracking.
//!
//! A queue runs a few of its tasks at once, in the order they were queued, and tells its
//! listeners how they go. A task whose source fails in a way that may pass waits, longer
//! each time, to be tried again, while the others go on (see [`RetryPolicy`]).

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::BTreeMap,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    pin::Pin,
    str::FromStr as _,
    sync::{Arc, LazyLock},
    time::Duration,
};

use futures::{Future, FutureExt as _};
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_scan::local::ScanItem;
use switchy_async::sync::{Mutex, Notify, RwLock};
use switchy_async::task::{JoinError, JoinHandle};
use switchy_async::time::Instant;
use switchy_async::util::CancellationToken;
use switchy_database::{
    DatabaseError, DatabaseValue, Row, profiles::LibraryDatabase, query::FilterableQuery,
};
use thiserror::Error;

use crate::{
    DownloadAlbumError, DownloadTrackError, Downloader,
    db::{
        claim_track_path, get_download_task,
        models::{DownloadItem, DownloadOutcome, DownloadTask, DownloadTaskState},
    },
    fetch::FetchError,
    partial::PartialDownload,
    video::DownloadVideoError,
};

/// How many of a queue's tasks run at once, so that one that hangs doesn't hold up the
/// others.
const MAX_RUNNING: usize = 3;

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
    /// The task panicked
    #[error("The download stopped unexpectedly")]
    Panicked,
}

impl ProcessDownloadQueueError {
    /// Whether trying the task again may succeed: its source, or the way to it, failed.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::DownloadTrack(e) => e.is_transient(),
            Self::DownloadAlbum(e) => e.is_transient(),
            Self::DownloadVideo(e) => e.is_transient(),
            _ => false,
        }
    }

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
                DownloadAlbumError::Fetch(e) => describe_fetch_error(e),
                e => format!("The cover couldn't be downloaded: {e}"),
            },
            Self::IO(e) => describe_io_error(e),
            Self::LocalScan(e) => format!("It was saved, but scanning it failed: {e}"),
            Self::Cancelled => "Cancelled".to_string(),
            Self::Panicked => "The download stopped unexpectedly".to_string(),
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
        DownloadVideoError::Fetch(e) => describe_fetch_error(e),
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
        DownloadTrackError::NotFound => "The track isn't available to download".to_string(),
        DownloadTrackError::InvalidSource => {
            "The track can't be downloaded from its source".to_string()
        }
        DownloadTrackError::IO(e) => describe_io_error(e),
        DownloadTrackError::Fetch(e) => describe_fetch_error(e),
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

/// Why a download's bytes couldn't be fetched, in a person's words.
fn describe_fetch_error(error: &FetchError) -> String {
    match error {
        FetchError::IO(e) => describe_io_error(e),
        e => format!("The download was interrupted: {e}"),
    }
}

/// How a task whose source fails in a way that may pass is tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// How many times a task is tried in all before it fails.
    pub attempts: u32,
    /// How long it waits after its first failure. Each wait is twice the one before.
    pub first_delay: Duration,
    /// The longest it waits.
    pub max_delay: Duration,
}

impl RetryPolicy {
    /// How long to wait after the `failed`th failure (from 1), or `None` once that was the
    /// last try.
    #[must_use]
    pub fn delay(&self, failed: u32) -> Option<Duration> {
        (failed < self.attempts).then(|| {
            2_u32
                .checked_pow(failed.saturating_sub(1))
                .and_then(|factor| self.first_delay.checked_mul(factor))
                .map_or(self.max_delay, |delay| delay.min(self.max_delay))
        })
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 6,
            first_delay: Duration::from_secs(5),
            max_delay: Duration::from_secs(300),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct ProcessDownloadTaskResponse {
    task_id: u64,
}

/// Whether a running task is past being cancelled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Saving {
    /// It isn't: it's still being fetched.
    #[default]
    No,
    /// Its file is being put in place, or is there already: it finishes.
    Yes,
    /// As [`Self::Yes`], and it was asked to be cancelled since: it isn't tried again.
    CancelledLate,
}

/// How far a queued task is.
#[derive(Debug, Default)]
struct Run {
    /// Whether it's being downloaded.
    running: bool,
    /// How many times it was tried and failed.
    failed: u32,
    /// When it's tried again, after a failure.
    retry_at: Option<Instant>,
    /// Cancelled to cancel it while it runs.
    cancel: CancellationToken,
    /// Cancelled once it has left the queue.
    left: CancellationToken,
    /// Whether it was queued again while it was being cancelled.
    again: bool,
    /// Whether its file is being saved already.
    saving: Saving,
}

/// What a queue does next.
#[derive(Debug)]
enum Next {
    /// Run a task, until its token is cancelled.
    Start(Box<DownloadTask>, CancellationToken),
    /// Wait for a change, or until a task is to be tried again.
    Wait(Option<Instant>),
    /// Nothing is left to do.
    Done,
}

#[derive(Debug)]
struct DownloadQueueState {
    /// The tasks waiting or running, in the order they were queued.
    tasks: Vec<DownloadTask>,
    /// How far each of [`Self::tasks`] is, by its id.
    runs: BTreeMap<u64, Run>,
    #[cfg(test)]
    results: Vec<Result<ProcessDownloadTaskResponse, ProcessDownloadQueueError>>,
}

impl DownloadQueueState {
    const fn new() -> Self {
        Self {
            tasks: vec![],
            runs: BTreeMap::new(),
            #[cfg(test)]
            results: vec![],
        }
    }

    /// Queues `tasks`, leaving out any already queued (by id). One of those that waits to
    /// be tried again is tried at once, and one that's being cancelled is queued again
    /// after. Returns the ones queued.
    fn add_tasks_to_queue(&mut self, tasks: Vec<DownloadTask>) -> Vec<DownloadTask> {
        let mut added = vec![];
        for task in tasks {
            if let Some(run) = self.runs.get_mut(&task.id) {
                log::debug!("Download task {} is already queued", task.id);
                if run.running {
                    run.again = run.cancel.is_cancelled();
                    if run.saving == Saving::CancelledLate {
                        run.saving = Saving::Yes;
                    }
                } else {
                    run.failed = 0;
                    run.retry_at = None;
                }
                continue;
            }
            self.runs.insert(task.id, Run::default());
            self.tasks.push(task.clone());
            added.push(task);
        }
        added
    }

    /// What to do at `now`: the first task that isn't running or waiting to be tried again
    /// is started, unless `limit` are running. Tasks for the same item run one after
    /// another.
    fn next(&mut self, now: Instant, limit: usize) -> Next {
        if self.tasks.is_empty() {
            return Next::Done;
        }
        let running = self
            .tasks
            .iter()
            .filter(|task| self.runs.get(&task.id).is_some_and(|run| run.running))
            .map(|task| &task.item)
            .collect::<Vec<_>>();
        if running.len() >= limit {
            return Next::Wait(None);
        }
        let ready = self.tasks.iter().find(|task| {
            self.runs
                .get(&task.id)
                .is_some_and(|run| !run.running && run.retry_at.is_none_or(|at| at <= now))
                && !running.contains(&&task.item)
        });
        if let Some(task) = ready.cloned()
            && let Some(run) = self.runs.get_mut(&task.id)
        {
            run.running = true;
            run.retry_at = None;
            run.saving = Saving::No;
            return Next::Start(Box::new(task), run.cancel.clone());
        }
        Next::Wait(
            self.runs
                .values()
                .filter_map(|run| run.retry_at)
                .filter(|at| *at > now)
                .min(),
        )
    }

    /// Has the running task with `task_id` finish rather than be cancelled from now on.
    /// Returns whether it still can: not once it's cancelled.
    fn commit(&mut self, task_id: u64) -> bool {
        let Some(run) = self.runs.get_mut(&task_id) else {
            return true;
        };
        if run.cancel.is_cancelled() {
            return false;
        }
        if run.saving == Saving::No {
            run.saving = Saving::Yes;
        }
        true
    }

    /// Removes the task with `task_id` from the queue.
    fn finish_task(&mut self, task_id: u64) {
        self.tasks.retain(|task| task.id != task_id);
        if let Some(run) = self.runs.remove(&task_id) {
            run.left.cancel();
        }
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
    /// The download is complete and about to be put in its place, which can't be undone:
    /// it isn't cancelled anymore. One that's cancelled already goes no further than
    /// telling this.
    Publishing,
}

/// Has the task with `task_id` finish rather than be cancelled from now on. Doesn't return
/// when it's cancelled already, which ends it.
async fn commit(state: &RwLock<DownloadQueueState>, task_id: u64) {
    let committed = state.write().await.commit(task_id);
    if !committed {
        std::future::pending::<()>().await;
    }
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

/// How a running download goes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DownloadProgress {
    /// How many bytes it has fetched.
    pub bytes: u64,
    /// Its speed in bytes per second.
    pub speed: f64,
}

/// Queue for managing and processing download tasks.
///
/// Downloads are started in the order they are added, a few at once.
#[derive(Clone)]
pub struct DownloadQueue {
    progress_listeners: Vec<Arc<ProgressListenerRef>>,
    database: Option<LibraryDatabase>,
    downloader: Option<Arc<Box<dyn Downloader + Send + Sync>>>,
    state: Arc<RwLock<DownloadQueueState>>,
    /// How the running tasks go, by id.
    progress: Arc<std::sync::Mutex<BTreeMap<u64, DownloadProgress>>>,
    /// Told when there may be something else to do.
    changed: Arc<Notify>,
    /// Cancelled when the queue stops.
    stopped: CancellationToken,
    /// Held while a saved file is scanned: scans of the same artist or album at once
    /// could each add it to the library.
    pub(crate) scanning: Arc<Mutex<()>>,
    join_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    retry_policy: RetryPolicy,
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
            progress: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            changed: Arc::new(Notify::new()),
            stopped: CancellationToken::new(),
            scanning: Arc::new(Mutex::new(())),
            join_handle: Arc::new(Mutex::new(None)),
            retry_policy: RetryPolicy::default(),
            scan: true,
        }
    }

    /// Configures how tasks are tried again when their source fails.
    #[must_use]
    pub const fn with_retry_policy(mut self, retry_policy: RetryPolicy) -> Self {
        self.retry_policy = retry_policy;
        self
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

    /// Returns the first of the queued tasks, if any.
    #[must_use]
    pub async fn current_task(&self) -> Option<DownloadTask> {
        self.state.read().await.current_task().cloned()
    }

    /// Returns the speed of the running downloads together in bytes per second, or `None`
    /// without a downloader.
    ///
    /// # Panics
    ///
    /// * If the lock of the downloads' progress is poisoned
    #[must_use]
    pub fn speed(&self) -> Option<f64> {
        self.downloader.as_ref()?;
        Some(
            self.progress
                .lock()
                .unwrap()
                .values()
                .map(|progress| progress.speed)
                .sum(),
        )
    }

    /// Returns how the download of the task with `task_id` goes, while it runs.
    ///
    /// # Panics
    ///
    /// * If the lock of the downloads' progress is poisoned
    #[must_use]
    pub fn progress(&self, task_id: u64) -> Option<DownloadProgress> {
        self.progress.lock().unwrap().get(&task_id).copied()
    }

    /// Adds a task to the download queue (see [`Self::add_tasks_to_queue`]).
    pub async fn add_task_to_queue(&mut self, task: DownloadTask) {
        self.add_tasks_to_queue(vec![task]).await;
    }

    /// Adds multiple tasks to the download queue, leaving out any already in
    /// it (one of those that waits to be tried again is tried at once).
    ///
    /// Each one queued is pending again (a task downloaded or failed before
    /// is downloaded afresh, its error forgotten), and its listeners hear so.
    /// Returns the ones queued, as they're queued.
    pub async fn add_tasks_to_queue(&mut self, tasks: Vec<DownloadTask>) -> Vec<DownloadTask> {
        let pending = tasks
            .into_iter()
            .map(|mut task| {
                task.state = DownloadTaskState::Pending;
                task.error = None;
                task.outcome = None;
                task
            })
            .collect();
        // Held until they're stored as pending, so none is started or ends before that
        let mut state = self.state.write().await;
        let added = state.add_tasks_to_queue(pending);
        for task in &added {
            self.store_state(&mut task.clone(), DownloadTaskState::Pending)
                .await;
        }
        drop(state);
        self.changed.notify_one();
        added
    }

    /// Starts processing the download queue, until none of its tasks are left.
    ///
    /// Returns a handle to starting it; [`Self::add_tasks_to_queue`] while it's processed
    /// doesn't need another call, but may have one.
    pub fn process(&mut self) -> JoinHandle<Result<(), ProcessDownloadQueueError>> {
        let this = self.clone();

        switchy_async::runtime::Handle::current().spawn_with_name(
            "downloader: queue - process",
            async move {
                let mut handle = this.join_handle.lock().await;

                if let Some(handle) = handle.as_mut()
                    && !handle.is_finished()
                    && let Err(e) = handle.await
                {
                    log::error!("Processing the download queue stopped: {e:?}");
                }

                handle.replace(switchy_async::runtime::Handle::current().spawn_with_name(
                    "downloader: queue - process_inner",
                    {
                        let this = this.clone();
                        async move { this.process_inner().await }
                    },
                ));

                drop(handle);

                Ok::<_, ProcessDownloadQueueError>(())
            },
        )
    }

    /// Waits until the queue has nothing left to do.
    #[cfg(test)]
    async fn shutdown(&self) -> Result<(), ProcessDownloadQueueError> {
        let mut handle = self.join_handle.lock().await;
        if let Some(handle) = handle.as_mut()
            && !handle.is_finished()
        {
            handle.await?;
        }
        drop(handle);
        Ok(())
    }

    /// Stops processing the queue. Its unfinished tasks stay as they are, with what they
    /// fetched, for another queue to go on with (see [`crate::resume_downloads`]).
    pub fn stop(&self) {
        self.stopped.cancel();
    }

    /// Cancels the task with `task_id`, whatever it's doing: one that's waiting is taken
    /// from the queue, one that's running stops first, and one that failed, or that no
    /// queue has (it was left by one), won't be tried again. What it fetched is removed; a
    /// file it was to replace stays. A task that's finished or cancelled already is left
    /// alone, and one whose file is complete finishes: this waits until it's done.
    ///
    /// Returns whether there is such a task.
    ///
    /// # Errors
    ///
    /// * If the database operation fails
    pub async fn cancel(&self, task_id: u64) -> Result<bool, ProcessDownloadQueueError> {
        if self.cancel_queued(task_id).await {
            return Ok(true);
        }
        let Some(db) = &self.database else {
            return Ok(false);
        };
        let Some(mut task) = get_download_task(db, task_id).await? else {
            return Ok(false);
        };
        if !matches!(
            task.state,
            DownloadTaskState::Finished | DownloadTaskState::Cancelled
        ) {
            PartialDownload::discard_stopped(Path::new(&task.file_path)).await;
            self.store_state(&mut task, DownloadTaskState::Cancelled)
                .await;
        }
        Ok(true)
    }

    /// Cancels the task with `task_id` if it's queued, and returns whether it was.
    async fn cancel_queued(&self, task_id: u64) -> bool {
        let mut state = self.state.write().await;
        let Some(run) = state.runs.get_mut(&task_id) else {
            return false;
        };
        if run.running {
            if run.saving == Saving::No {
                run.again = false;
                run.cancel.cancel();
            } else {
                run.saving = Saving::CancelledLate;
            }
            let left = run.left.clone();
            drop(state);
            tokio::select! {
                () = left.cancelled() => {}
                () = self.stopped.cancelled() => {}
            }
            return true;
        }
        if let Some(mut task) = state.tasks.iter().find(|task| task.id == task_id).cloned() {
            PartialDownload::discard_stopped(Path::new(&task.file_path)).await;
            self.store_state(&mut task, DownloadTaskState::Cancelled)
                .await;
        }
        #[cfg(test)]
        state
            .results
            .push(Err(ProcessDownloadQueueError::Cancelled));
        state.finish_task(task_id);
        drop(state);
        self.changed.notify_one();
        true
    }

    async fn process_inner(&self) {
        loop {
            if self.stopped.is_cancelled() {
                return;
            }
            let next = self.state.write().await.next(Instant::now(), MAX_RUNNING);
            match next {
                Next::Start(task, cancel) => {
                    let this = self.clone();
                    switchy_async::runtime::Handle::current().spawn_with_name(
                        "downloader: queue - task",
                        async move {
                            this.run_task(*task, cancel).await;
                        },
                    );
                }
                Next::Wait(until) => {
                    let retry = async {
                        match until {
                            Some(at) => switchy_async::time::sleep_until(at).await,
                            None => std::future::pending().await,
                        }
                    };
                    tokio::select! {
                        () = self.changed.notified() => {}
                        () = retry => {}
                        () = self.stopped.cancelled() => return,
                    }
                }
                Next::Done => return,
            }
        }
    }

    /// Tries `task` once, and takes it from the queue unless it's to be tried again.
    async fn run_task(&self, queued: DownloadTask, cancel: CancellationToken) {
        let mut task = queued.clone();
        let result = tokio::select! {
            () = self.stopped.cancelled() => return,
            () = cancel.cancelled() => Err(ProcessDownloadQueueError::Cancelled),
            // A panic must not leave the task running for good
            result = AssertUnwindSafe(self.process_task(&mut task)).catch_unwind() => {
                result.unwrap_or(Err(ProcessDownloadQueueError::Panicked))
            }
        };
        // It may have failed as it was cancelled
        let result = result.map_err(|e| {
            if cancel.is_cancelled() {
                ProcessDownloadQueueError::Cancelled
            } else {
                e
            }
        });
        if let Ok(mut progress) = self.progress.lock() {
            progress.remove(&task.id);
        }

        let mut state = self.state.write().await;
        // Where the download said it's saved, which may not be where it was queued
        if let Some(path) = state.task_path(task.id) {
            path.clone_into(&mut task.file_path);
        }
        let Some(run) = state.runs.get_mut(&task.id) else {
            return;
        };
        let result = match result {
            Err(e) if run.saving == Saving::CancelledLate && e.is_transient() => {
                Err(ProcessDownloadQueueError::Cancelled)
            }
            result => result,
        };
        match &result {
            Err(ProcessDownloadQueueError::Cancelled) => {
                log::debug!("Cancelled download task {}", task.id);
                for path in [&queued.file_path, &task.file_path] {
                    PartialDownload::discard_stopped(Path::new(path)).await;
                }
                if run.again {
                    // Whoever cancelled it is done waiting: it's another run now
                    let cancelled = std::mem::take(run);
                    self.store_state(&mut task, DownloadTaskState::Pending)
                        .await;
                    cancelled.left.cancel();
                    drop(state);
                    self.changed.notify_one();
                    return;
                }
                self.store_state(&mut task, DownloadTaskState::Cancelled)
                    .await;
            }
            Err(e) => {
                run.failed += 1;
                if e.is_transient()
                    && let Some(delay) = self.retry_policy.delay(run.failed)
                {
                    log::warn!(
                        "Download task {} failed (try {}), trying again in {delay:?}: {e:?}",
                        task.id,
                        run.failed
                    );
                    run.running = false;
                    run.retry_at = Some(Instant::now() + delay);
                    self.store_state(&mut task, DownloadTaskState::Pending)
                        .await;
                    drop(state);
                    self.changed.notify_one();
                    return;
                }
                log::error!("Download task {} failed: {e:?}", task.id);
                let reason = e.describe();
                task.error = Some(if run.failed > 1 {
                    format!("{reason} (tried {} times)", run.failed)
                } else {
                    reason
                });
                self.store_state(&mut task, DownloadTaskState::Error).await;
            }
            Ok(_) => {
                self.store_state(&mut task, DownloadTaskState::Finished)
                    .await;
            }
        }

        #[cfg(test)]
        state.results.push(result);
        state.finish_task(task.id);
        drop(state);
        self.changed.notify_one();
    }

    /// [`Self::update_task_state`], for a state that holds whether or not it can be stored.
    async fn store_state(&self, task: &mut DownloadTask, state: DownloadTaskState) {
        match self.update_task_state(task, state).await {
            Ok(_) | Err(UpdateTaskError::NoDatabase) => {}
            Err(e) => log::error!("Failed to set download task {} {state:?}: {e:?}", task.id),
        }
    }

    /// Moves `task` to `state`, stored with its error (only a failed task
    /// keeps one) and its outcome (only a finished one does), and tells the
    /// listeners.
    async fn update_task_state(
        &self,
        task: &mut DownloadTask,
        state: DownloadTaskState,
    ) -> Result<Row, UpdateTaskError> {
        task.state = state;
        if state != DownloadTaskState::Error {
            task.error = None;
        }
        if state != DownloadTaskState::Finished {
            task.outcome = None;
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
                    (
                        "outcome",
                        DatabaseValue::StringOpt(
                            task.outcome.map(|outcome| outcome.as_ref().to_string()),
                        ),
                    ),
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

    /// Downloads `task` once, and adds what it saved to the library. It's finished then,
    /// but not said to be yet.
    #[allow(clippy::too_many_lines)]
    async fn process_task(
        &self,
        task: &mut DownloadTask,
    ) -> Result<ProcessDownloadTaskResponse, ProcessDownloadQueueError> {
        log::debug!("Processing task {task:?}");

        self.update_task_state(task, DownloadTaskState::Started)
            .await?;

        let database = self
            .database
            .clone()
            .ok_or(ProcessDownloadQueueError::NoDatabase)?;

        self.claim_path(&database, task).await?;

        let task_id = task.id;
        let listeners = self.progress_listeners.clone();
        let mut send_task = task.clone();

        let on_progress = Box::new({
            let database = database.clone();
            let state = self.state.clone();
            let progress = self.progress.clone();
            move |event: GenericProgressEvent| {
                match &event {
                    GenericProgressEvent::Path { path } => {
                        path.clone_into(&mut send_task.file_path);
                    }
                    GenericProgressEvent::Size { bytes } => {
                        send_task.total_bytes = bytes.or(send_task.total_bytes);
                    }
                    GenericProgressEvent::Speed { bytes_per_second } => {
                        if let Ok(mut progress) = progress.lock() {
                            progress.entry(task_id).or_default().speed = *bytes_per_second;
                        }
                    }
                    GenericProgressEvent::BytesRead { total, .. } => {
                        if let Ok(mut progress) = progress.lock() {
                            progress.entry(task_id).or_default().bytes = *total as u64;
                        }
                    }
                    GenericProgressEvent::Publishing => {}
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
                            if let Some(size) = bytes
                                && let Err(err) = database
                                    .update("download_tasks")
                                    .where_eq("id", task_id)
                                    .value("total_bytes", size)
                                    .execute_first(&*database)
                                    .await
                            {
                                log::error!("Failed to set DownloadTask total_bytes: {err:?}");
                            }
                        }
                        GenericProgressEvent::Publishing => commit(&state, task_id).await,
                        GenericProgressEvent::Speed { .. }
                        | GenericProgressEvent::BytesRead { .. } => {}
                    }

                    let event = match event {
                        // Not a progress event of its own: the task's path is updated
                        // in the events that follow.
                        GenericProgressEvent::Path { .. } | GenericProgressEvent::Publishing => {
                            return;
                        }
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

        let outcome: DownloadOutcome = match &task.item.clone() {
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

                commit(&self.state, task.id).await;

                let outcome = saved.outcome;
                self.record_saved_path(&database, task, &saved.path).await?;
                let path = PathBuf::from_str(&saved.path).unwrap();

                if let Some(scanner) = scanner {
                    let _scanning = self.scanning.lock().await;
                    let metadata = tokio::fs::metadata(&path).await?;

                    let item = ScanItem::Track {
                        path,
                        metadata,
                        track: Some(saved.track),
                    };
                    scan_item(item, &database, &scanner).await?;
                }
                outcome
            }
            DownloadItem::AlbumCover {
                album_id, source, ..
            } => {
                let (album, outcome) = downloader
                    .download_album_cover(
                        &task.file_path,
                        album_id,
                        source.clone(),
                        on_progress,
                        Some(*TIMEOUT_DURATION),
                    )
                    .await?;
                commit(&self.state, task.id).await;

                if let Some(scanner) = scanner {
                    let _scanning = self.scanning.lock().await;
                    let metadata = tokio::fs::metadata(&path).await?;

                    let item = ScanItem::AlbumCover {
                        path,
                        metadata,
                        album: Some(album),
                    };
                    scan_item(item, &database, &scanner).await?;
                }
                outcome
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
                commit(&self.state, task.id).await;
                // Not scanned: the file is the library video's audio, not music.
                self.record_saved_path(&database, task, &saved.path).await?;
                saved.outcome
            }
            DownloadItem::ArtistCover {
                album_id, source, ..
            } => {
                let (artist, outcome) = downloader
                    .download_artist_cover(
                        &task.file_path,
                        album_id,
                        source.clone(),
                        on_progress,
                        Some(*TIMEOUT_DURATION),
                    )
                    .await?;
                commit(&self.state, task.id).await;

                if let Some(scanner) = scanner {
                    let _scanning = self.scanning.lock().await;
                    let metadata = tokio::fs::metadata(&path).await?;

                    let item = ScanItem::ArtistCover {
                        path,
                        metadata,
                        artist: Some(artist),
                    };
                    scan_item(item, &database, &scanner).await?;
                }
                outcome
            }
        };

        task.outcome = Some(outcome);
        self.record_saved_size(task).await;

        Ok(ProcessDownloadTaskResponse { task_id: task.id })
    }
}

/// Adds a downloaded `item` to the library.
///
/// # Errors
///
/// * If the item can't be read, so the download isn't taken for a good one
/// * If the library can't be updated
async fn scan_item(
    item: ScanItem,
    database: &LibraryDatabase,
    scanner: &moosicbox_scan::Scanner,
) -> Result<(), moosicbox_scan::local::ScanError> {
    moosicbox_scan::local::scan_items(
        vec![item],
        database,
        CancellationToken::new(),
        scanner.clone(),
    )
    .await?;
    scanner.on_scan_finished().await;

    scanner
        .report()
        .issues
        .into_values()
        .next()
        .map_or(Ok(()), |issue| {
            Err(moosicbox_scan::local::ScanError::LeftOut(issue))
        })
}

impl DownloadQueue {
    /// Gives a track's `task` a path no other track was downloaded to, unless it has one.
    async fn claim_path(
        &self,
        database: &LibraryDatabase,
        task: &mut DownloadTask,
    ) -> Result<(), ProcessDownloadQueueError> {
        let DownloadItem::Track {
            source, track_id, ..
        } = &task.item
        else {
            return Ok(());
        };
        let path = claim_track_path(database, &task.file_path, source, track_id).await?;
        if path != task.file_path {
            self.record_saved_path(database, task, &path).await?;
        }
        Ok(())
    }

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
        saving: Option<Arc<Gate>>,
    }

    /// Stops a [`TestDownloader`]'s track as its file is put in place.
    #[derive(Default)]
    struct Gate {
        /// Told when it's there.
        reached: Notify,
        /// Told to go on.
        passed: Notify,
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
                let partial = PartialDownload::acquire(Path::new(&path)).await.unwrap();
                partial.restart("", None).await.unwrap();
                std::future::pending::<()>().await;
                drop(partial);
            }
            if let Some(gate) = &self.saving {
                on_progress(GenericProgressEvent::Publishing).await;
                gate.reached.notify_one();
                gate.passed.notified().await;
            }
            Ok(crate::DownloadedTrack {
                track: Track {
                    id: track_id.to_owned(),
                    ..Default::default()
                },
                path,
                outcome: DownloadOutcome::Downloaded,
            })
        }

        async fn download_album_cover(
            &self,
            _path: &str,
            album_id: &Id,
            _source: DownloadApiSource,
            _on_size: ProgressListener,
            _timeout_duration: Option<Duration>,
        ) -> Result<(Album, DownloadOutcome), DownloadAlbumError> {
            let album = Album {
                id: album_id.to_owned(),
                ..Default::default()
            };
            Ok((album, DownloadOutcome::Skipped))
        }

        async fn download_artist_cover(
            &self,
            _path: &str,
            _album_id: &Id,
            _source: DownloadApiSource,
            _on_size: ProgressListener,
            _timeout_duration: Option<Duration>,
        ) -> Result<(Artist, DownloadOutcome), DownloadAlbumError> {
            Ok((Artist::default(), DownloadOutcome::Skipped))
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
                let partial = PartialDownload::acquire(Path::new(&path)).await.unwrap();
                partial.restart("", None).await.unwrap();
                std::future::pending::<()>().await;
                drop(partial);
            }
            Ok(crate::video::DownloadedVideo {
                video: moosicbox_video_models::Video {
                    id: video_id.to_owned(),
                    ..Default::default()
                },
                path,
                outcome: DownloadOutcome::Downloaded,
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
            outcome: None,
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
                    ..TestDownloader::default()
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
            outcome: None,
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
                    ..TestDownloader::default()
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
                outcome: None,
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
    async fn a_download_cancelled_as_its_file_is_put_in_place_finishes() {
        let gate = Arc::new(Gate::default());
        let mut queue = new_queue().with_downloader(Box::new(TestDownloader {
            saving: Some(gate.clone()),
            ..TestDownloader::default()
        }));
        queue
            .add_task_to_queue(track_task(7, "/music/1_title.flac".into()))
            .await;
        queue.process().await.unwrap().unwrap();
        gate.reached.notified().await;

        // It waits for the task to finish rather than saying it's cancelled
        let cancel = queue.cancel(7);
        let mut cancel = std::pin::pin!(cancel);
        let wait = Duration::from_millis(50);
        assert!(
            switchy_async::time::timeout(wait, &mut cancel)
                .await
                .is_err()
        );
        gate.passed.notify_one();
        assert!(cancel.await.unwrap());

        queue.shutdown().await.unwrap();
        let results = std::mem::take(&mut queue.state.write().await.results);
        assert!(matches!(results[..], [Ok(_)]), "{results:?}");
    }

    #[test_log::test]
    fn a_cancelled_download_isnt_put_in_place() {
        let mut state = DownloadQueueState::new();
        state.add_tasks_to_queue(vec![track_task(7, "/music/1.flac".into())]);
        let Next::Start(_, cancel) = state.next(Instant::now(), 1) else {
            panic!("the task doesn't start");
        };
        assert!(state.commit(7));
        assert_eq!(state.runs[&7].saving, Saving::Yes);
        cancel.cancel();
        assert!(!state.commit(7));
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_task_retried_while_its_cancelled_runs_again_and_the_cancel_returns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1_title.flac");
        let mut queue = new_queue().with_downloader(Box::new(TestDownloader {
            stall: true,
            ..TestDownloader::default()
        }));
        let task = track_task(7, path.to_str().unwrap().into());
        queue.add_task_to_queue(task.clone()).await;
        queue.process().await.unwrap().unwrap();
        let bytes = dir.path().join(".1_title_flac.part");
        let running = async || {
            for _ in 0..500 {
                if bytes.exists() {
                    return;
                }
                switchy_async::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the task doesn't run");
        };
        running().await;

        // The retry comes before the task has noticed it's cancelled
        let cancelling = queue.clone();
        let both = async { tokio::join!(cancelling.cancel(7), queue.add_task_to_queue(task)) };
        let (cancelled, ()) = switchy_async::time::timeout(Duration::from_secs(10), both)
            .await
            .expect("the cancel waits for the run after it");
        assert!(cancelled.unwrap());

        running().await;
        assert!(queue.current_task().await.is_some());
        assert!(queue.cancel(7).await.unwrap());
        assert_eq!(queue.current_task().await, None);
        assert!(!bytes.exists());
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn cancelling_a_renamed_download_removes_its_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let queued_path = dir.path().join("1_title.flac");
        let saved_path = dir.path().join("1_title.mp3");
        let partial_path = dir.path().join(".1_title_mp3.part");
        // Downloaded before: it's only replaced by a whole file
        std::fs::write(&saved_path, b"whole").unwrap();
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
                ..TestDownloader::default()
            }));
        queue
            .add_task_to_queue(track_task(9101, queued_path.to_str().unwrap().to_string()))
            .await;
        let handle = queue.process();

        let mut waited = Duration::ZERO;
        while !partial_path.exists() {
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

        assert!(queue.cancel(9101).await.unwrap());
        handle.await.unwrap().unwrap();
        queue.shutdown().await.unwrap();

        let state = queue.state.read().await;
        assert!(matches!(
            state.results.as_slice(),
            [Err(ProcessDownloadQueueError::Cancelled)]
        ));
        assert!(state.tasks.is_empty(), "the cancelled task left the queue");
        drop(state);
        assert!(!partial_path.exists(), "the partial file is removed");
        assert_eq!(std::fs::read(&saved_path).unwrap(), b"whole");
        assert!(!queued_path.exists());
    }

    #[test_log::test]
    fn a_task_saved_under_another_path_finishes_without_its_duplicates() {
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

        state.finish_task(task.id);
        assert_eq!(
            state.tasks.iter().map(|task| task.id).collect::<Vec<_>>(),
            vec![2, 3]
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
            outcome: None,
        };

        queue.add_tasks_to_queue(vec![task(9001), task(9002)]).await;
        assert!(queue.cancel(9001).await.unwrap());
        assert!(
            !queue.cancel(9003).await.unwrap(),
            "a task there isn't can't be cancelled"
        );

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
                    outcome: None,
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
                    outcome: None,
                },
            ])
            .await;

        queue.process().await.unwrap().unwrap();
        queue.shutdown().await.unwrap();

        let mut responses = queue
            .state
            .read()
            .await
            .results
            .iter()
            .map(|result| result.as_ref().ok().cloned())
            .collect::<Vec<_>>();

        // They run at once, so either may be done first
        responses.sort_by_key(|response| response.as_ref().map(|response| response.task_id));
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
                    outcome: None,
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
                    outcome: None,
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
                outcome: None,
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
                outcome: None,
            })
            .await;

        switchy_async::time::sleep(std::time::Duration::from_millis(0)).await;

        queue.shutdown().await.unwrap();

        let mut responses = queue
            .state
            .read()
            .await
            .results
            .iter()
            .map(|result| result.as_ref().ok().cloned())
            .collect::<Vec<_>>();

        // They run at once, so either may be done first
        responses.sort_by_key(|response| response.as_ref().map(|response| response.task_id));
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
            outcome: None,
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
            outcome: None,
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
            outcome: None,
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
            outcome: None,
        };

        state.add_tasks_to_queue(vec![task.clone()]);
        assert_eq!(state.tasks.len(), 1);

        state.finish_task(task.id);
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
            outcome: None,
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
            outcome: None,
        };

        state.add_tasks_to_queue(vec![task1.clone()]);
        state.add_tasks_to_queue(vec![task2]);

        state.finish_task(task1.id);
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
            outcome: None,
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
            outcome: None,
        };

        state.add_tasks_to_queue(vec![track_task.clone()]);
        state.add_tasks_to_queue(vec![cover_task]);

        // Finishing track_task should only remove the track, not the album cover
        state.finish_task(track_task.id);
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
            outcome: None,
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
