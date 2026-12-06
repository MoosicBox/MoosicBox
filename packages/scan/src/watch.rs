//! Watching the local scan paths, so a folder whose music changes is scanned
//! again on its own.
//!
//! Each profile whose [`ScanSettings::auto_scan`] is on has a watcher on its
//! scan paths. A change to a music file or a picture marks the folder it's in
//! for scanning, and a new folder marks itself, as does a folder removed or
//! moved away, so the scan finds its tracks missing. Marked folders are scanned
//! together once no change has come for [`QUIET_PERIOD`], or at the latest
//! [`LONGEST_WAIT`] after the first change, so copying in a whole album scans
//! it once.
//!
//! Hidden files and folders, and files that are neither music nor pictures
//! (such as half-downloaded `.part` files), are ignored.
//!
//! [`ScanSettings::auto_scan`]: crate::db::models::ScanSettings::auto_scan

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use moosicbox_json_utils::database::DatabaseFetchError;
use notify::{
    Event, EventKind, RecursiveMode, Watcher as _,
    event::{AccessKind, AccessMode, ModifyKind, RemoveKind},
};
use switchy_async::util::CancellationToken;
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;

use crate::{Scanner, event::ScanTask};

/// How long the files must stop changing before the changed folders are
/// scanned.
pub const QUIET_PERIOD: Duration = Duration::from_secs(5);

/// The longest changed folders wait to be scanned while files keep changing.
pub const LONGEST_WAIT: Duration = Duration::from_mins(1);

/// How long the watcher sleeps when nothing is waiting to be scanned.
const IDLE: Duration = Duration::from_hours(1);

/// The music file extensions a scan reads.
const MUSIC_EXTENSIONS: [&str; 4] = ["flac", "m4a", "mp3", "opus"];

/// The picture extensions a scan can use as covers.
const PICTURE_EXTENSIONS: [&str; 5] = ["gif", "jpeg", "jpg", "png", "webp"];

/// Errors that can occur when starting to watch a profile's scan paths.
#[derive(Debug, Error)]
pub enum WatchError {
    /// Reading the scan settings or scan paths failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// The file watcher couldn't be created.
    #[error(transparent)]
    Notify(#[from] notify::Error),
}

/// Returns the folder to scan again after `changed`, which is in one of the
/// scan paths `roots`, or `None` when the change doesn't matter to the
/// library.
///
/// A changed music file or picture gives the folder it's in, and a changed
/// folder (`is_folder`) gives itself. Anything outside the scan paths,
/// hidden (or in a hidden folder), or another kind of file gives `None`.
#[must_use]
pub fn folder_to_scan(roots: &[PathBuf], changed: &Path, is_folder: bool) -> Option<PathBuf> {
    let root = roots
        .iter()
        .filter(|root| changed.starts_with(root))
        .max_by_key(|root| root.components().count())?;
    let inside = changed.strip_prefix(root).ok()?;

    if inside
        .components()
        .any(|part| part.as_os_str().to_string_lossy().starts_with('.'))
    {
        return None;
    }
    if is_folder {
        return Some(changed.to_path_buf());
    }

    let extension = changed.extension()?.to_string_lossy().to_lowercase();
    let readable = MUSIC_EXTENSIONS
        .iter()
        .chain(&PICTURE_EXTENSIONS)
        .any(|x| *x == extension);

    if readable {
        changed.parent().map(Path::to_path_buf)
    } else {
        None
    }
}

/// Whether an event of `kind` can mean a file's contents, or a folder's
/// files, changed. Reading a file, which scanning itself does, doesn't, and
/// nor does a change to a file's permissions or times.
#[must_use]
pub const fn changes_files(kind: &EventKind) -> bool {
    match kind {
        EventKind::Any | EventKind::Create(_) | EventKind::Remove(_) => true,
        EventKind::Modify(modify) => !matches!(modify, ModifyKind::Metadata(_)),
        EventKind::Access(access) => {
            matches!(access, AccessKind::Close(AccessMode::Write))
        }
        EventKind::Other => false,
    }
}

/// Gathers the folders to scan, until the files have stopped changing for a
/// while.
///
/// A folder is only kept once: adding one inside a folder already waiting
/// is a no-op, and adding a folder replaces the ones inside it.
#[derive(Debug, Clone)]
pub struct Debouncer {
    quiet_period: Duration,
    longest_wait: Duration,
    folders: BTreeSet<PathBuf>,
    first_change: Option<Instant>,
    last_change: Option<Instant>,
}

impl Debouncer {
    /// Creates a debouncer that lets folders be scanned once nothing has
    /// changed for `quiet_period`, or `longest_wait` after the first change,
    /// whichever is sooner.
    #[must_use]
    pub const fn new(quiet_period: Duration, longest_wait: Duration) -> Self {
        Self {
            quiet_period,
            longest_wait,
            folders: BTreeSet::new(),
            first_change: None,
            last_change: None,
        }
    }

    /// Marks `folder` to be scanned, as of `now`.
    pub fn add(&mut self, folder: PathBuf, now: Instant) {
        self.first_change.get_or_insert(now);
        self.last_change = Some(now);

        if self.folders.iter().any(|x| folder.starts_with(x)) {
            return;
        }
        self.folders.retain(|x| !x.starts_with(&folder));
        self.folders.insert(folder);
    }

    /// The folders waiting to be scanned.
    #[must_use]
    pub const fn folders(&self) -> &BTreeSet<PathBuf> {
        &self.folders
    }

    /// How long from `now` until the waiting folders should be scanned, or
    /// `None` when none are waiting.
    #[must_use]
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        let quiet = self.last_change? + self.quiet_period;
        let longest = self.first_change? + self.longest_wait;

        Some(quiet.min(longest).saturating_duration_since(now))
    }

    /// Takes the waiting folders if they're due to be scanned at `now`.
    pub fn take_due(&mut self, now: Instant) -> Option<BTreeSet<PathBuf>> {
        if !self.due_in(now)?.is_zero() {
            return None;
        }

        self.first_change = None;
        self.last_change = None;
        Some(std::mem::take(&mut self.folders))
    }

    /// Marks the folders that `event` changed in `roots`, as of `now`. An
    /// event that says changes were missed marks all of `roots`.
    pub fn add_event(&mut self, roots: &[PathBuf], event: &Event, now: Instant) {
        if event.need_rescan() {
            for root in roots {
                self.add(root.clone(), now);
            }
            return;
        }
        if !changes_files(&event.kind) {
            return;
        }

        for path in &event.paths {
            let folder = folder_to_scan(roots, path, path.is_dir())
                .or_else(|| removed_folder(roots, event.kind, path));
            if let Some(folder) = folder {
                self.add(folder, now);
            }
        }
    }
}

/// The folder to scan when `path`, which isn't a music file or picture, may
/// have been a folder that an event of `kind` removed or moved away: the
/// folder itself, which a scan finds gone, so its tracks go missing.
///
/// A folder moved out of the scan paths gives no event for the files in it,
/// and once it's gone it can't be told from a file by looking.
fn removed_folder(roots: &[PathBuf], kind: EventKind, path: &Path) -> Option<PathBuf> {
    let may_be_folder = matches!(
        kind,
        EventKind::Any
            | EventKind::Remove(RemoveKind::Any | RemoveKind::Folder | RemoveKind::Other)
            | EventKind::Modify(ModifyKind::Name(_) | ModifyKind::Any)
    );

    if may_be_folder && !path.exists() {
        folder_to_scan(roots, path, true)
    } else {
        None
    }
}

/// A profile's watcher, which stops when dropped.
struct Watching {
    _watcher: notify::RecommendedWatcher,
    token: CancellationToken,
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

/// Each profile's watcher.
static WATCHING: LazyLock<Mutex<BTreeMap<String, Watching>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Starts or stops watching `profile`'s scan paths to match its scan
/// settings and scan paths in `db`. Call it again whenever either changes.
///
/// # Errors
///
/// * If reading the scan settings or scan paths fails
/// * If the file watcher can't be created
///
/// # Panics
///
/// * If the lock on the watchers is poisoned
pub async fn refresh(profile: &str, db: &LibraryDatabase) -> Result<(), WatchError> {
    let roots = if crate::db::get_scan_settings(db).await?.auto_scan {
        crate::get_scan_paths(db).await?
    } else {
        vec![]
    };

    if roots.is_empty() {
        stop(profile);
        return Ok(());
    }

    let watching = watch(profile, db.clone(), roots.into_iter().map(PathBuf::from))?;
    WATCHING
        .lock()
        .unwrap()
        .insert(profile.to_string(), watching);

    Ok(())
}

/// Stops watching `profile`'s scan paths.
///
/// # Panics
///
/// * If the lock on the watchers is poisoned
pub fn stop(profile: &str) {
    WATCHING.lock().unwrap().remove(profile);
}

/// Stops watching every profile's scan paths.
///
/// # Panics
///
/// * If the lock on the watchers is poisoned
pub fn stop_all() {
    WATCHING.lock().unwrap().clear();
}

/// Watches `roots`, scanning the folders in them that change.
fn watch(
    profile: &str,
    db: LibraryDatabase,
    roots: impl Iterator<Item = PathBuf>,
) -> Result<Watching, notify::Error> {
    let (tx, rx) = switchy_async::sync::mpsc::unbounded();
    let mut watcher = notify::recommended_watcher(move |event| {
        // The receiver is gone once the watcher stops
        let _ = tx.send(event);
    })?;

    let roots = roots
        .filter(|root| match watcher.watch(root, RecursiveMode::Recursive) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("Can't watch {} for changes: {e}", root.display());
                false
            }
        })
        .collect::<Vec<_>>();
    log::debug!("watch: profile={profile} roots={roots:?}");

    let token = CancellationToken::new();
    switchy_async::runtime::Handle::current().spawn_with_name(
        &format!("scan: watch '{profile}'"),
        scan_changes(db, roots, rx, token.clone()),
    );

    Ok(Watching {
        _watcher: watcher,
        token,
    })
}

/// Scans the folders that the events from `rx` change, until `token` is
/// cancelled.
async fn scan_changes(
    db: LibraryDatabase,
    roots: Vec<PathBuf>,
    mut rx: switchy_async::sync::mpsc::Receiver<notify::Result<Event>>,
    token: CancellationToken,
) {
    let mut debouncer = Debouncer::new(QUIET_PERIOD, LONGEST_WAIT);

    loop {
        let wait = debouncer
            .due_in(switchy_time::instant_now())
            .unwrap_or(IDLE);

        switchy_async::select! {
            () = token.cancelled() => break,
            event = rx.recv_async() => match event {
                Ok(Ok(event)) => {
                    debouncer.add_event(&roots, &event, switchy_time::instant_now());
                }
                Ok(Err(e)) => log::warn!("Watching for changes failed: {e}"),
                Err(_) => break,
            },
            () = switchy_async::time::sleep(wait) => {
                if let Some(folders) = debouncer.take_due(switchy_time::instant_now()) {
                    let paths = folders
                        .into_iter()
                        .map(|x| x.to_string_lossy().into_owned())
                        .collect::<Vec<_>>();
                    log::info!("Scanning changed folders: {paths:?}");

                    let scanner = Scanner::new(ScanTask::Local { paths });
                    switchy_async::select! {
                        () = token.cancelled() => break,
                        result = scanner.scan_all_local(&db) => {
                            if let Err(e) = result {
                                log::error!("Failed to scan changed folders: {e:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    log::debug!("scan_changes: stopped watching {roots:?}");
}

#[cfg(test)]
mod tests {
    use notify::event::{CreateKind, DataChange, Flag, MetadataKind, RenameMode};
    use pretty_assertions::assert_eq;

    use super::*;

    fn roots() -> Vec<PathBuf> {
        vec![PathBuf::from("/music"), PathBuf::from("/music/more")]
    }

    fn folders(paths: &[&str]) -> BTreeSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test_log::test]
    fn a_changed_track_scans_its_folder() {
        assert_eq!(
            folder_to_scan(
                &roots(),
                Path::new("/music/Artist/Album/01 Song.flac"),
                false
            ),
            Some(PathBuf::from("/music/Artist/Album"))
        );
        assert_eq!(
            folder_to_scan(
                &roots(),
                Path::new("/music/Artist/Album/01 Song.MP3"),
                false
            ),
            Some(PathBuf::from("/music/Artist/Album"))
        );
        assert_eq!(
            folder_to_scan(&roots(), Path::new("/music/Artist/Album/cover.jpg"), false),
            Some(PathBuf::from("/music/Artist/Album"))
        );
    }

    #[test_log::test]
    fn a_changed_folder_scans_itself() {
        assert_eq!(
            folder_to_scan(&roots(), Path::new("/music/Artist/Vol. 2"), true),
            Some(PathBuf::from("/music/Artist/Vol. 2"))
        );
        assert_eq!(
            folder_to_scan(&roots(), Path::new("/music"), true),
            Some(PathBuf::from("/music"))
        );
    }

    #[test_log::test]
    fn other_files_and_hidden_ones_are_ignored() {
        for path in [
            "/music/Artist/Album/notes.txt",
            "/music/Artist/Album/01 Song.flac.part",
            "/music/Artist/Album/01 Song.flac~",
            "/music/Artist/Album/README",
            "/music/Artist/Album/.01 Song.flac",
            "/music/.Trash/01 Song.flac",
        ] {
            assert_eq!(
                folder_to_scan(&roots(), Path::new(path), false),
                None,
                "{path}"
            );
        }
        assert_eq!(
            folder_to_scan(&roots(), Path::new("/music/.hidden"), true),
            None
        );
    }

    #[test_log::test]
    fn changes_outside_the_scan_paths_are_ignored() {
        assert_eq!(
            folder_to_scan(&roots(), Path::new("/musicals/Song.flac"), false),
            None
        );
        assert_eq!(
            folder_to_scan(&roots(), Path::new("/other/Song.flac"), false),
            None
        );
    }

    #[test_log::test]
    fn the_innermost_scan_path_decides_what_is_hidden() {
        let roots = vec![PathBuf::from("/home/me/.music")];

        assert_eq!(
            folder_to_scan(&roots, Path::new("/home/me/.music/Album/01.opus"), false),
            Some(PathBuf::from("/home/me/.music/Album"))
        );
    }

    #[test_log::test]
    fn only_changes_to_contents_count() {
        assert!(changes_files(&EventKind::Create(CreateKind::File)));
        assert!(changes_files(&EventKind::Remove(RemoveKind::Any)));
        assert!(changes_files(&EventKind::Modify(ModifyKind::Data(
            DataChange::Content
        ))));
        assert!(changes_files(&EventKind::Access(AccessKind::Close(
            AccessMode::Write
        ))));

        assert!(!changes_files(&EventKind::Access(AccessKind::Open(
            AccessMode::Read
        ))));
        assert!(!changes_files(&EventKind::Access(AccessKind::Close(
            AccessMode::Read
        ))));
        assert!(!changes_files(&EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::AccessTime
        ))));
        assert!(!changes_files(&EventKind::Other));
    }

    #[test_log::test]
    fn folders_are_due_once_changes_stop() {
        let start = Instant::now();
        let mut debouncer = Debouncer::new(Duration::from_secs(5), Duration::from_secs(60));

        assert_eq!(debouncer.due_in(start), None);
        assert_eq!(debouncer.take_due(start), None);

        debouncer.add(PathBuf::from("/music/A"), start);
        debouncer.add(PathBuf::from("/music/B"), start + Duration::from_secs(3));

        assert_eq!(
            debouncer.due_in(start + Duration::from_secs(4)),
            Some(Duration::from_secs(4))
        );
        assert_eq!(debouncer.take_due(start + Duration::from_secs(7)), None);
        assert_eq!(
            debouncer.take_due(start + Duration::from_secs(8)),
            Some(folders(&["/music/A", "/music/B"]))
        );

        assert_eq!(debouncer.due_in(start + Duration::from_secs(8)), None);
        assert!(debouncer.folders().is_empty());
    }

    #[test_log::test]
    fn folders_that_keep_changing_are_due_after_the_longest_wait() {
        let start = Instant::now();
        let mut debouncer = Debouncer::new(Duration::from_secs(5), Duration::from_secs(60));

        for second in (0..=60).step_by(2) {
            debouncer.add(
                PathBuf::from("/music/A"),
                start + Duration::from_secs(second),
            );
        }

        assert_eq!(
            debouncer.due_in(start + Duration::from_secs(60)),
            Some(Duration::ZERO)
        );
        assert_eq!(
            debouncer.take_due(start + Duration::from_secs(60)),
            Some(folders(&["/music/A"]))
        );
    }

    #[test_log::test]
    fn a_folder_is_scanned_once_with_the_folders_around_it() {
        let now = Instant::now();
        let mut debouncer = Debouncer::new(Duration::from_secs(5), Duration::from_secs(60));

        debouncer.add(PathBuf::from("/music/Artist/Album 1"), now);
        debouncer.add(PathBuf::from("/music/Artist/Album 2"), now);
        debouncer.add(PathBuf::from("/music/Artist/Album 1"), now);
        assert_eq!(
            debouncer.folders(),
            &folders(&["/music/Artist/Album 1", "/music/Artist/Album 2"])
        );

        debouncer.add(PathBuf::from("/music/Artist"), now);
        assert_eq!(debouncer.folders(), &folders(&["/music/Artist"]));

        debouncer.add(PathBuf::from("/music/Artist/Album 3"), now);
        debouncer.add(PathBuf::from("/music/Artistic"), now);
        assert_eq!(
            debouncer.folders(),
            &folders(&["/music/Artist", "/music/Artistic"])
        );
    }

    #[test_log::test]
    fn events_mark_the_folders_they_change() {
        let now = Instant::now();
        let mut debouncer = Debouncer::new(Duration::from_secs(5), Duration::from_secs(60));

        debouncer.add_event(
            &roots(),
            &Event::new(EventKind::Access(AccessKind::Open(AccessMode::Read)))
                .add_path(PathBuf::from("/music/A/01.flac")),
            now,
        );
        assert!(debouncer.folders().is_empty());

        debouncer.add_event(
            &roots(),
            &Event::new(EventKind::Create(CreateKind::File))
                .add_path(PathBuf::from("/music/A/01.flac"))
                .add_path(PathBuf::from("/music/B/notes.txt")),
            now,
        );
        assert_eq!(debouncer.folders(), &folders(&["/music/A"]));

        debouncer.add_event(
            &roots(),
            &Event::new(EventKind::Other).set_flag(Flag::Rescan),
            now,
        );
        assert_eq!(debouncer.folders(), &folders(&["/music"]));
    }

    #[test_log::test]
    fn a_new_folder_on_disk_is_scanned_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let album = root.join("Artist").join("Album. Vol 2");
        std::fs::create_dir_all(&album).unwrap();

        let mut debouncer = Debouncer::new(Duration::from_secs(5), Duration::from_secs(60));
        debouncer.add_event(
            std::slice::from_ref(&root),
            &Event::new(EventKind::Create(CreateKind::Folder)).add_path(album.clone()),
            Instant::now(),
        );

        assert_eq!(debouncer.folders(), &BTreeSet::from([album]));
    }

    #[test_log::test]
    fn a_folder_moved_away_is_scanned_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        // Gone from disk, as a folder moved out of the scan path is
        let album = root.join("Artist").join("Album. Vol 2");
        let now = Instant::now();

        let mut debouncer = Debouncer::new(Duration::from_secs(5), Duration::from_secs(60));
        debouncer.add_event(
            std::slice::from_ref(&root),
            &Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::From)))
                .add_path(album.clone()),
            now,
        );
        assert_eq!(debouncer.folders(), &BTreeSet::from([album.clone()]));

        // A removed file isn't a folder, nor is a path that's still there
        let mut debouncer = Debouncer::new(Duration::from_secs(5), Duration::from_secs(60));
        debouncer.add_event(
            std::slice::from_ref(&root),
            &Event::new(EventKind::Remove(RemoveKind::File)).add_path(album),
            now,
        );
        let notes = root.join("notes.txt");
        std::fs::write(&notes, "").unwrap();
        debouncer.add_event(
            std::slice::from_ref(&root),
            &Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::To))).add_path(notes),
            now,
        );
        assert!(debouncer.folders().is_empty());
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn the_watcher_sees_a_new_track() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let album = root.join("Album");
        std::fs::create_dir(&album).unwrap();

        let (tx, mut rx) = switchy_async::sync::mpsc::unbounded();
        let mut watcher = notify::recommended_watcher(move |event| {
            let _ = tx.send(event);
        })
        .unwrap();
        watcher.watch(&root, RecursiveMode::Recursive).unwrap();

        // The folder was there before watching began, so only the track
        // can mark it
        std::fs::write(album.join("01 Song.flac"), [0; 10]).unwrap();

        let mut debouncer = Debouncer::new(Duration::from_secs(5), Duration::from_secs(60));
        let roots = vec![root.clone()];
        let deadline = Instant::now() + Duration::from_secs(10);
        while debouncer.folders().is_empty() && Instant::now() < deadline {
            let event = switchy_async::time::timeout(Duration::from_secs(10), rx.recv_async())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            debouncer.add_event(&roots, &event, Instant::now());
        }

        assert_eq!(debouncer.folders(), &BTreeSet::from([album]));
    }
}
