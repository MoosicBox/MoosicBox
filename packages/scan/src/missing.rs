//! Tracks whose files are gone.
//!
//! When a local scan doesn't find a track's file any more, the track is
//! marked missing rather than deleted: it stays in the library, so likes,
//! playlists and play history keep it, but it's left out of the library's
//! listings, search and album and artist playback. Albums all of whose
//! tracks are missing drop out with them, as do artists all of whose albums
//! are. If a later scan finds the file again, the track is back.
//!
//! A file that was moved or renamed is still the same track, also when it took the
//! name of another. It's recognized when it has the same size, duration and tags, and
//! no other file or track could be meant.
//!
//! A scan only marks tracks missing when it can tell their files are gone.
//! When the scan path itself can't be reached, or is empty, as when the
//! drive it's on is unplugged or a network share isn't mounted, its tracks
//! are left as they are. Tracks in a folder that's there but can't be read
//! are left as they are too, as are those:
//!
//! * On a drive that's away and is a scan path of its own inside another
//! * Behind links that aren't followed because they lead up
//! * Whose files are there but that scans leave out for their names
//!
//! When a scan path is removed, its tracks that no other scan path has are
//! marked missing at once, since no scan looks for them any more. One whose equal
//! copy is in another scan path goes on there instead, as when the music was moved to
//! another drive.
//!
//! Tracks missing for longer than [`purge_after_days`] are purged: deleted
//! from the library, with the albums and artists they leave empty.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use moosicbox_json_utils::database::{DatabaseFetchError, ToValue as _};
use moosicbox_library::{
    db::{self as library_db, LocalTrackFile, RemovedItems, scanned::move_track_files},
    models::LibraryTrack,
};
use moosicbox_music_models::id::Id;
use switchy_database::{profiles::LibraryDatabase, query::FilterableQuery as _};
use tokio::fs;

use crate::{
    db::replace_scan_issues,
    local::{Listing, ReadFile, ScanError, is_left_out_by_name},
    output::ScanOutput,
};

/// The environment variable that sets how many days a track can be missing
/// before it's purged. `0` keeps missing tracks until their files come back.
pub const PURGE_AFTER_DAYS_VAR: &str = "MOOSICBOX_PURGE_MISSING_TRACKS_AFTER_DAYS";

/// How many days a track can be missing before it's purged, unless
/// [`PURGE_AFTER_DAYS_VAR`] says otherwise.
pub const DEFAULT_PURGE_AFTER_DAYS: u32 = 30;

/// How many days a track can be missing before it's purged.
///
/// It's the value of [`PURGE_AFTER_DAYS_VAR`], or
/// [`DEFAULT_PURGE_AFTER_DAYS`] when it's unset or isn't a number of days.
/// `0` means missing tracks are never purged.
#[must_use]
pub fn purge_after_days() -> u32 {
    parse_purge_after_days(switchy_env::var(PURGE_AFTER_DAYS_VAR).ok().as_deref())
}

fn parse_purge_after_days(value: Option<&str>) -> u32 {
    let Some(value) = value.map(str::trim).filter(|x| !x.is_empty()) else {
        return DEFAULT_PURGE_AFTER_DAYS;
    };

    value.parse().unwrap_or_else(|_| {
        log::warn!(
            "{PURGE_AFTER_DAYS_VAR}={value} isn't a number of days; purging missing tracks after {DEFAULT_PURGE_AFTER_DAYS} days"
        );
        DEFAULT_PURGE_AFTER_DAYS
    })
}

/// Which tracks changed when a scan compared the library with what it found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissingTracks {
    /// The tracks found missing.
    pub gone: Vec<u64>,
    /// The missing tracks found again.
    pub back: Vec<u64>,
    /// The files of tracks that are where they were, but that scans leave
    /// out for their names. The library keeps those tracks.
    pub left_out: Vec<PathBuf>,
}

/// Compares the library's local tracks in `directory` with the music files a
/// scan of it found in `listing`.
///
/// Tracks whose files weren't found are marked missing, and missing ones
/// whose files were are found again.
///
/// A track whose file is there but left out for its name, as an earlier
/// version didn't, is kept, and so is one that can't be looked for.
///
/// Nothing is marked missing when the scan can't tell what's gone: when the
/// scan path holding `directory` can't be reached or is empty, or for
/// tracks in folders `listing` couldn't read.
///
/// # Errors
///
/// * If there was a database error
pub async fn update_missing_tracks(
    db: &LibraryDatabase,
    directory: &Path,
    listing: &Listing,
) -> Result<MissingTracks, ScanError> {
    let roots = scan_roots(db).await?;
    let root = scan_root(&roots, directory);

    let found = listing.track_paths().collect::<BTreeSet<_>>();
    // Files that came back are found again whether or not the rest of the
    // scan path can be trusted
    let reachable = is_reachable(root).await;
    if !reachable {
        log::warn!(
            "The scan path {} can't be reached or is empty, so its tracks aren't marked missing",
            root.display()
        );
    }

    let mut changes = MissingTracks::default();
    let (mut gone, mut back) = (vec![], vec![]);
    for track in library_db::get_local_track_files(db).await? {
        let path = Path::new(&track.file);
        if !path.starts_with(directory) {
            continue;
        }
        let mut there = found.contains(path);
        if !there && path.strip_prefix(root).is_ok_and(is_left_out_by_name) {
            match fs::metadata(path).await {
                Ok(metadata) => there = metadata.is_file(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                // It may be there
                Err(e) => {
                    log::warn!("Couldn't look for {}: {e}", path.display());
                    continue;
                }
            }
            if there {
                changes.left_out.push(path.to_path_buf());
            }
        }
        if there && track.missing {
            back.push(track);
        } else if !there
            && !track.missing
            && reachable
            && !listing.unreadable.iter().any(|x| path.starts_with(x))
        {
            gone.push(track);
        }
    }

    // Another scan can give a track the path its file is at now in the
    // meantime. That track is left as it is
    let updated = library_db::set_tracks_missing(db, &back, false).await?
        + library_db::set_tracks_missing(db, &gone, true).await?;
    changes.gone = gone.iter().map(|track| track.id).collect();
    changes.back = back.iter().map(|track| track.id).collect();
    if updated > 0 {
        log::info!(
            "In {}: {} tracks went missing and {} came back",
            directory.display(),
            changes.gone.len(),
            changes.back.len()
        );
        moosicbox_library::cache::clear_cache();
    }

    Ok(changes)
}

/// Gives the library's tracks the paths that `listing` has their files at.
///
/// It's for files reached another way than before: a link to their folder was
/// added, or the folder it leads to became a scan path. The tracks would go
/// missing and be added again as other ones otherwise.
///
/// It goes by where the folders really are, so it doesn't see links to the
/// files themselves. A track whose path can't be changed keeps the one it has.
///
/// # Errors
///
/// * If the tracks can't be read from the database
pub async fn follow_moved_links(db: &LibraryDatabase, listing: &Listing) -> Result<(), ScanError> {
    let tracks = library_db::get_local_track_files(db).await?;
    let known = tracks
        .iter()
        .map(|track| Path::new(&track.file))
        .collect::<BTreeSet<_>>();
    let found = listing.track_paths().collect::<BTreeSet<_>>();

    let new = found.difference(&known).copied().collect::<Vec<_>>();
    if new.is_empty() {
        return Ok(());
    }

    // Looking up folders can be slow, and wake disks that sleep, so only
    // those with a file called the same as a new one are: links to folders
    // don't change what the files in them are called
    let names = new
        .iter()
        .filter_map(|path| path.file_name())
        .collect::<BTreeSet<_>>();
    let mut elsewhere = tracks
        .iter()
        .filter(|track| {
            let path = Path::new(&track.file);
            !found.contains(path) && path.file_name().is_some_and(|x| names.contains(x))
        })
        .collect::<Vec<_>>();
    if elsewhere.is_empty() {
        return Ok(());
    }
    // Of two tracks with the same file, the one that isn't missing goes first
    elsewhere.sort_by_key(|track| track.missing);

    let mut folders = RealFolders::default();
    let mut moved = BTreeMap::new();
    for path in new {
        if let (Some(real), Some(file)) = (folders.real_path(path).await, path.to_str()) {
            moved.insert(real, file);
        }
    }
    // Tracks from different paths could be the same but for those
    let mut taken = BTreeMap::new();
    for track in elsewhere {
        if let Some(real) = folders.real_path(Path::new(&track.file)).await
            && let Some(file) = moved.get(&real)
            && *taken.entry(file).or_insert(&track.file) == &track.file
        {
            log::info!("The track {} is at {file} now", track.file);
            if let Err(e) = library_db::set_track_file(db, track.id, file).await {
                log::error!("Couldn't change the path of {}: {e:?}", track.file);
            }
        }
    }

    Ok(())
}

/// Gives the library's tracks the paths of the files `read` that they're in now.
///
/// A file is a track's when its size, duration and tags are, and the track isn't in
/// the file it was: that's gone, or has another song in it, as when files swapped
/// their names or were renumbered. It's only taken for a track's when it's the only
/// one that could be, and the track is the only one it could be of: of equal copies,
/// nothing tells which is which.
///
/// A track whose file has another song in it now, and that isn't in any other, is
/// missing: what refers to it isn't about the new song.
///
/// # Errors
///
/// * If there was a database error
pub(crate) async fn follow_moved_files(
    db: &LibraryDatabase,
    read: &BTreeMap<String, ReadFile>,
) -> Result<(), ScanError> {
    let known = library_db::get_local_track_files(db).await?;
    if known.is_empty() {
        return Ok(());
    }

    // The files that aren't what the library has at their paths
    let in_place = known
        .iter()
        .filter(|track| read.contains_key(&track.file))
        .map(|track| (track.file.as_str(), track))
        .collect::<BTreeMap<_, _>>();
    let there = in_place.values().copied().collect::<Vec<_>>();
    let mut tracks = tracks_by_id(db, &there).await?;
    let unchanged = there
        .into_iter()
        .filter(|known| {
            tracks
                .get(&known.id)
                .zip(read.get(&known.file))
                .is_some_and(|(track, file)| is_same_file(track, known, file))
        })
        .map(|known| known.file.as_str())
        .collect::<BTreeSet<_>>();
    let mut by_size = BTreeMap::<u64, Vec<(&str, &ReadFile)>>::new();
    for (path, file) in read {
        if !unchanged.contains(path.as_str()) {
            by_size.entry(file.size).or_default().push((path, file));
        }
    }

    // The tracks that could be in them. The folder a file was moved from may not
    // have been scanned since
    let roots = scan_roots(db).await?;
    let mut elsewhere = vec![];
    for track in &known {
        if track.size.is_some_and(|size| by_size.contains_key(&size))
            && !unchanged.contains(track.file.as_str())
            && (track.missing
                || read.contains_key(&track.file)
                || is_gone(&roots, Path::new(&track.file)).await)
        {
            elsewhere.push(track);
        }
    }
    let unread = elsewhere
        .iter()
        .copied()
        .filter(|track| !tracks.contains_key(&track.id))
        .collect::<Vec<_>>();
    tracks.append(&mut tracks_by_id(db, &unread).await?);

    let mut matches = vec![];
    for known in elsewhere {
        let files = known.size.and_then(|size| by_size.get(&size));
        for (path, file) in files.into_iter().flatten() {
            if *path != known.file && is_same_file(&tracks[&known.id], known, file) {
                matches.push((*path, known));
            }
        }
    }
    // A track that got the tags of an equal copy that's gone stays where it is. Its file
    // has another time than the copy then, while moving the copy there keeps it
    let could_move = matches
        .iter()
        .map(|(_, known)| known.id)
        .collect::<BTreeSet<_>>();
    matches.retain(|(path, known)| {
        let file = &read[*path];
        in_place.get(path).is_none_or(|current| {
            could_move.contains(&current.id)
                || is_other_song(&tracks[&current.id], file)
                || known.modified.is_none()
                || file.modified.is_none()
                || known.modified == file.modified
        })
    });
    // New tags change a track where it is, even if a copy still has the old ones
    let taken = matches
        .iter()
        .map(|(path, _)| *path)
        .collect::<BTreeSet<_>>();
    matches.retain(|(_, known)| {
        read.get(&known.file).is_none_or(|file| {
            taken.contains(known.file.as_str()) || is_other_song(&tracks[&known.id], file)
        })
    });

    let taken = matches
        .iter()
        .map(|(path, _)| *path)
        .collect::<BTreeSet<_>>();
    let moves = only_matches(&matches);
    let followed = moves.iter().map(|(id, _)| *id).collect::<BTreeSet<_>>();
    let replaced = in_place
        .iter()
        .filter(|(path, track)| {
            !followed.contains(&track.id)
                && (taken.contains(*path) || is_other_song(&tracks[&track.id], &read[**path]))
        })
        .map(|(_, track)| track.id)
        .collect::<Vec<_>>();
    move_track_files(db, &moves, &replaced).await?;

    Ok(())
}

/// The tracks and files in `matches` that go only with each other, as IDs and paths.
fn only_matches(matches: &[(&str, &LocalTrackFile)]) -> Vec<(u64, String)> {
    let mut tracks_of = BTreeMap::<&str, usize>::new();
    let mut files_of = BTreeMap::<u64, usize>::new();
    for (path, known) in matches {
        *tracks_of.entry(path).or_default() += 1;
        *files_of.entry(known.id).or_default() += 1;
    }
    matches
        .iter()
        .filter(|(path, known)| tracks_of[path] == 1 && files_of[&known.id] == 1)
        .map(|(path, known)| {
            log::info!("The file of track {} was moved to {path}", known.id);
            (known.id, (*path).to_string())
        })
        .collect()
}

/// The library's tracks among `files`, by ID.
async fn tracks_by_id(
    db: &LibraryDatabase,
    files: &[&LocalTrackFile],
) -> Result<BTreeMap<u64, LibraryTrack>, DatabaseFetchError> {
    let ids = files.iter().map(|x| Id::from(x.id)).collect::<Vec<_>>();
    let mut tracks = BTreeMap::new();
    for ids in ids.chunks(500) {
        for track in library_db::get_tracks(db, Some(ids)).await? {
            tracks.insert(track.id, track);
        }
    }
    Ok(tracks)
}

/// Whether two durations in seconds are those of the same recording.
fn is_as_long(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.01
}

/// Whether `file` has the size, duration and tags of `track`, whose file is `known`.
/// What the file has no tag for doesn't count, as the track has it from where the
/// file was.
fn is_same_file(track: &LibraryTrack, known: &LocalTrackFile, file: &ReadFile) -> bool {
    let is_title = file.title.as_ref().map_or_else(
        || {
            // Many MP3 files of the same duration are equally big, whatever is in
            // them, but moving one doesn't change its time
            file.modified.is_some() && file.modified == known.modified
                || !Path::new(&known.file)
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("mp3"))
        },
        |title| *title == track.title,
    );
    is_title
        && Some(file.size) == known.size
        && is_as_long(track.duration, file.duration)
        && file.number.is_none_or(|x| x == track.number)
        && file.album.as_ref().is_none_or(|x| *x == track.album)
        && file.artist.as_ref().is_none_or(|x| *x == track.artist)
}

/// Whether `file` can't be `track` with new tags or in another recording.
fn is_other_song(track: &LibraryTrack, file: &ReadFile) -> bool {
    !is_as_long(track.duration, file.duration)
        && file.title.as_ref().is_some_and(|x| *x != track.title)
}

/// The tracks only in `folder` that the library has the same of in another scan
/// path, with that one's ID and path. There's only one of each.
///
/// They're there when the music was scanned at its new place before the old one was
/// removed.
async fn tracks_also_elsewhere(
    db: &LibraryDatabase,
    folder: &Path,
) -> Result<Vec<(u64, LocalTrackFile)>, DatabaseFetchError> {
    let roots = other_scan_roots(db, folder).await?;
    let known = library_db::get_local_track_files(db).await?;
    let mut by_size = BTreeMap::<u64, (Vec<&LocalTrackFile>, Vec<&LocalTrackFile>)>::new();
    for track in known.iter().filter(|track| !track.missing) {
        if let Some(size) = track.size {
            let (here, there) = by_size.entry(size).or_default();
            if is_only_in(folder, &roots, Path::new(&track.file)) {
                here.push(track);
            } else {
                there.push(track);
            }
        }
    }
    by_size.retain(|_, (here, there)| !here.is_empty() && !there.is_empty());

    let files = by_size
        .values()
        .flat_map(|(here, there)| here.iter().chain(there).copied())
        .collect::<Vec<_>>();
    let tracks = tracks_by_id(db, &files).await?;
    let is_same = |a: &LocalTrackFile, b: &LocalTrackFile| {
        let (a, b) = (&tracks[&a.id], &tracks[&b.id]);
        is_as_long(a.duration, b.duration)
            && (a.number, &a.title, &a.album, &a.artist)
                == (b.number, &b.title, &b.album, &b.artist)
    };
    let mut pairs = vec![];
    for (here, there) in by_size.values() {
        for track in here {
            let mut same = there.iter().filter(|x| is_same(track, x));
            if let (Some(other), None) = (same.next(), same.next())
                && here.iter().filter(|x| is_same(x, other)).count() == 1
            {
                pairs.push((track.id, (*other).clone()));
            }
        }
    }
    Ok(pairs)
}

/// Where folders really are, each looked up once.
#[derive(Default)]
struct RealFolders(BTreeMap<PathBuf, Option<PathBuf>>);

impl RealFolders {
    /// Where the file at `path` is, with the links to its folder followed.
    async fn real_path(&mut self, path: &Path) -> Option<PathBuf> {
        let (folder, name) = (path.parent()?, path.file_name()?);
        if !self.0.contains_key(folder) {
            let real = fs::canonicalize(folder).await.ok();
            self.0.insert(folder.to_path_buf(), real);
        }
        Some(self.0.get(folder)?.as_ref()?.join(name))
    }
}

/// The library's tracks that go missing when `folder` stops being a scan
/// path: the ones in it that no other scan path has.
///
/// # Errors
///
/// * If there was a database error
pub async fn tracks_only_in(
    db: &LibraryDatabase,
    folder: &Path,
) -> Result<Vec<LocalTrackFile>, DatabaseFetchError> {
    let roots = other_scan_roots(db, folder).await?;

    Ok(library_db::get_local_track_files(db)
        .await?
        .into_iter()
        .filter(|track| !track.missing && is_only_in(folder, &roots, Path::new(&track.file)))
        .collect())
}

/// The local scan paths besides `folder`.
async fn other_scan_roots(
    db: &LibraryDatabase,
    folder: &Path,
) -> Result<Vec<PathBuf>, DatabaseFetchError> {
    let mut roots = scan_roots(db).await?;
    roots.retain(|root| root != folder);
    Ok(roots)
}

/// Whether `path` is in `folder` and in none of the other scan paths `roots`.
fn is_only_in(folder: &Path, roots: &[PathBuf], path: &Path) -> bool {
    path.starts_with(folder) && !roots.iter().any(|root| path.starts_with(root))
}

/// Marks the tracks in the scan path `folder` missing, except for those that
/// another scan path has too, as `folder` stops being one. What scans left
/// out of it is forgotten.
///
/// A track with an equal copy in another scan path takes the copy's place, and what
/// refers to the copy refers to it. It's only hidden if both were.
///
/// Unlike [`update_missing_tracks`], it does so whether or not their files
/// are there: no scan looks for them any more.
///
/// # Errors
///
/// * If there was a database error
/// * If the search index can't be rebuilt
pub async fn leave_folder(db: &LibraryDatabase, folder: &Path) -> Result<MissingTracks, ScanError> {
    let mut copies = tracks_also_elsewhere(db, folder).await?;
    if !copies.is_empty() {
        let _scanning = crate::one_scan_at_a_time(db).await;
        copies = tracks_also_elsewhere(db, folder).await?;
        // First, so that removing the folder again finishes the work if this fails
        let ids = copies.iter().map(|(id, copy)| (copy.id, *id)).collect();
        crate::items::refer_to_others(db, &ids).await?;
        show_as_others(db, &ids).await?;
        let moves = copies
            .iter()
            .map(|(id, copy)| (*id, copy.file.clone()))
            .collect::<Vec<_>>();
        let replaced = copies.iter().map(|(_, copy)| copy.id).collect::<Vec<_>>();
        move_track_files(db, &moves, &replaced).await?;
        let ids = copies.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        crate::items::update_stored(db, &ids).await?;
        log::info!(
            "{} tracks of {} are in another scan path",
            ids.len(),
            folder.display()
        );
    }

    let roots = other_scan_roots(db, folder).await?;
    let gone = tracks_only_in(db, folder).await?;
    replace_scan_issues(db, |path| is_only_in(folder, &roots, Path::new(path)), &[]).await?;

    let missing = library_db::set_tracks_missing(db, &gone, true).await?;
    if missing > 0 || !copies.is_empty() {
        log::info!(
            "{} tracks went missing with the scan path {}",
            gone.len(),
            folder.display()
        );
        moosicbox_library::cache::clear_cache();
        ScanOutput::new().reindex_global_search_index(db).await?;
    }

    Ok(MissingTracks {
        gone: gone.iter().map(|track| track.id).collect(),
        ..MissingTracks::default()
    })
}

/// Shows the hidden tracks that are values of `ids` and whose keys aren't hidden.
async fn show_as_others(
    db: &LibraryDatabase,
    ids: &BTreeMap<u64, u64>,
) -> Result<(), DatabaseFetchError> {
    for others in ids.keys().copied().collect::<Vec<_>>().chunks(500) {
        let shown = db
            .select("tracks")
            .columns(&["id"])
            .where_in("id", others.to_vec())
            .where_eq("hidden", 0)
            .execute(&**db)
            .await?
            .iter()
            .map(|row| Ok(ids[&row.to_value::<u64>("id")?]))
            .collect::<Result<Vec<_>, DatabaseFetchError>>()?;
        // PostgreSQL has no empty lists
        if shown.is_empty() {
            continue;
        }
        db.update("tracks")
            .value("hidden", 0)
            .where_in("id", shown)
            .where_not_eq("hidden", 0)
            .execute(&**db)
            .await?;
    }
    Ok(())
}

/// The local scan paths.
pub(crate) async fn scan_roots(db: &LibraryDatabase) -> Result<Vec<PathBuf>, DatabaseFetchError> {
    Ok(crate::get_scan_paths(db)
        .await?
        .into_iter()
        .map(PathBuf::from)
        .collect())
}

/// Whether the file at `path` was deleted, rather than being out of reach
/// with the scan path among `roots` that holds it or behind a link in there.
pub(crate) async fn is_gone(roots: &[PathBuf], path: &Path) -> bool {
    let Some(folder) = path.parent() else {
        return false;
    };
    let root = scan_root(roots, folder);
    is_deleted(path).await && is_reachable(root).await && !is_behind_a_link(path, root).await
}

/// Whether the cover at `path` was deleted, as [`is_gone`] has it.
pub(crate) async fn is_cover_gone(roots: &[PathBuf], path: &Path) -> bool {
    // Embedded and downloaded covers are in the cache, which is always within
    // reach
    if path.starts_with(&*crate::CACHE_DIR) {
        is_deleted(path).await
    } else {
        is_gone(roots, path).await
    }
}

/// Whether there's nothing at `path`. It's false for anything but a full
/// path, such as a URL.
pub(crate) async fn is_deleted(path: &Path) -> bool {
    path.is_absolute()
        && fs::symlink_metadata(path)
            .await
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The scan path among `roots` that holds `directory`, or `directory` itself
/// when none does.
pub(crate) fn scan_root<'a>(roots: &'a [PathBuf], directory: &'a Path) -> &'a Path {
    roots
        .iter()
        .filter(|root| directory.starts_with(root))
        .max_by_key(|root| root.components().count())
        .map_or(directory, PathBuf::as_path)
}

/// Whether the scan path `root` can be read and has anything in it. An
/// unplugged drive or unmounted share is either not there or an empty
/// folder.
pub(crate) async fn is_reachable(root: &Path) -> bool {
    match fs::read_dir(root).await {
        Ok(mut entries) => matches!(entries.next_entry().await, Ok(Some(_))),
        Err(_) => false,
    }
}

/// Whether `file`, which isn't there, is out of reach behind a link in
/// `root` whose target isn't there or is empty, rather than deleted.
pub(crate) async fn is_behind_a_link(file: &Path, root: &Path) -> bool {
    for path in file
        .ancestors()
        .take_while(|path| path.starts_with(root) && *path != root)
    {
        if let Ok(metadata) = fs::symlink_metadata(path).await {
            return metadata.is_symlink() && !is_reachable(path).await;
        }
    }
    false
}

/// Purges the tracks missing for longer than [`purge_after_days`], with the
/// albums and artists they leave empty. Nothing is purged when it's `0`.
///
/// # Errors
///
/// * If there was a database error, in which case nothing is purged
pub async fn purge_missing_tracks(db: &LibraryDatabase) -> Result<RemovedItems, ScanError> {
    let days = purge_after_days();
    if days == 0 {
        return Ok(RemovedItems::default());
    }

    let removed = library_db::purge_missing_tracks(db, days).await?;
    if removed != RemovedItems::default() {
        log::info!("Purged what was missing for more than {days} days: {removed:?}");
        moosicbox_library::cache::clear_cache();
    }

    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purging_waits_30_days_unless_told_otherwise() {
        assert_eq!(parse_purge_after_days(None), 30);
        assert_eq!(parse_purge_after_days(Some("")), 30);
        assert_eq!(parse_purge_after_days(Some(" 7 ")), 7);
        assert_eq!(parse_purge_after_days(Some("0")), 0);
        assert_eq!(parse_purge_after_days(Some("soon")), 30);
        assert_eq!(parse_purge_after_days(Some("-1")), 30);
    }

    #[test]
    fn the_innermost_scan_path_holds_a_folder() {
        let roots = [PathBuf::from("/music"), PathBuf::from("/music/live")];

        assert_eq!(
            scan_root(&roots, Path::new("/music/live/2024")),
            Path::new("/music/live")
        );
        assert_eq!(
            scan_root(&roots, Path::new("/music/a")),
            Path::new("/music")
        );
        assert_eq!(scan_root(&roots, Path::new("/other")), Path::new("/other"));
    }
}
