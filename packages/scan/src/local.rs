//! Local filesystem scanning functionality.
//!
//! This module provides functions to scan music files from local filesystem paths,
//! extracting metadata from audio files using tag libraries and audio file parsers.

use futures::{Future, StreamExt as _};
use moosicbox_audiotags::{AudioTag, Tag};
use moosicbox_files::{sanitize_filename, search_for_cover};
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_library::db::{
    LocalTrackFile, get_local_track_files,
    scanned::{AlbumCovers, FileStamp, get_album_covers, set_file_stamps},
};
use moosicbox_lofty::{
    AudioFile, FileType, ItemKey, ParseOptions, Probe, TaggedFile, TaggedFileExt,
    mp4::{AdvisoryRating, Ilst, Mp4File},
};
use moosicbox_music_models::{Album, ApiSource, Artist, AudioFormat, Track, TrackApiSource};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::Metadata,
    num::ParseIntError,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, LazyLock},
    time::{Duration, SystemTime},
};
use switchy_async::sync::RwLock;
use switchy_async::task::JoinError;
use switchy_async::util::CancellationToken;
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;
use tokio::fs;

use crate::{
    CACHE_DIR, Scanner,
    db::replace_scan_issues,
    missing::{is_behind_a_link, is_cover_gone, is_reachable, scan_root, scan_roots},
    output::{ScanOutput, UpdateDatabaseError},
    report::{ScanIssue, ScanIssueKind, display_path},
};

/// Errors that can occur during local filesystem scanning.
#[derive(Debug, Error)]
pub enum ScanError {
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Failed to parse integer from string.
    #[error(transparent)]
    ParseInt(#[from] ParseIntError),
    /// Failed to join asynchronous task.
    #[error(transparent)]
    Join(#[from] JoinError),
    /// Audio tag parsing failed.
    #[error(transparent)]
    Tag(#[from] moosicbox_audiotags::error::Error),
    /// I/O operation failed.
    #[error(transparent)]
    IO(#[from] tokio::io::Error),
    /// Database update operation failed.
    #[error(transparent)]
    UpdateDatabase(#[from] UpdateDatabaseError),
    /// Audio file parsing failed with Lofty.
    #[error(transparent)]
    Lofty(#[from] moosicbox_lofty::LoftyError),
    /// The path can't be stored as text.
    #[error("The path isn't valid UTF-8, so the library can't store it")]
    NotUtf8,
    /// An album cover was given without the album it's for.
    #[error("The album this cover is for isn't known")]
    UnknownAlbum,
    /// An artist cover was given without the artist it's for.
    #[error("The artist this cover is for isn't known")]
    UnknownArtist,
    /// A file was left out of a scan.
    #[error("Couldn't scan {}: {}", .0.path, .0.reason)]
    LeftOut(ScanIssue),
}

impl ScanError {
    /// Whether a file with this error is skipped, as nothing is wrong with
    /// what's in it, or failed.
    const fn kind(&self) -> ScanIssueKind {
        match self {
            Self::NotUtf8 => ScanIssueKind::Skipped,
            _ => ScanIssueKind::Failed,
        }
    }
}

/// How many files are read at once.
const READS_AT_ONCE: usize = 8;

/// How long after a file was changed it can be changed again without getting
/// another modification time. Some file systems only keep every other second.
const COARSEST_TIME: Duration = Duration::from_secs(3);

/// Scans a local filesystem directory for music files: see [`scan_folders`].
///
/// # Errors
///
/// * If the scan fails
pub async fn scan(
    directory: &str,
    db: &LibraryDatabase,
    _token: CancellationToken,
    scanner: Scanner,
) -> Result<(), ScanError> {
    scan_folders(&[directory.to_string()], db, &scanner).await
}

/// Scans local filesystem directories for music files.
///
/// Trash cans and other programs' data are left out. Links are followed, but
/// a file or folder is only scanned once: links to what's in a scan path
/// anyway lead nowhere, as do links back to a folder already scanned. Links up
/// to a folder around the music are skipped.
///
/// Files that have the size and modification time they had when they were last
/// read aren't opened, unless `scanner` does a
/// [full rescan](Scanner::with_full_rescan) or the pictures next to them changed.
///
/// A file that can't be scanned doesn't stop the others. It's in `scanner`'s
/// [`report`](Scanner::report), and kept with its reason until the folder is
/// scanned again: see [`crate::db::get_scan_issues`].
///
/// The library's tracks in the directories whose files are gone are marked
/// missing, and missing ones that are back are found again: see
/// [`crate::missing`]. Tracks missing for longer than
/// [`crate::missing::purge_after_days`] are then purged.
///
/// Music files removed from the library (see
/// [`moosicbox_library::db::get_excluded_files`]) are left out, and so are downloaded
/// videos' files (see [`moosicbox_library::db::video::get_video_files`]): they're the
/// library's videos, not music.
///
/// It waits for a running scan of the library to finish first.
///
/// # Errors
///
/// * If the scan fails
pub async fn scan_folders(
    directories: &[String],
    db: &LibraryDatabase,
    scanner: &Scanner,
) -> Result<(), ScanError> {
    let _scanning = crate::one_scan_at_a_time(db).await;
    let started = switchy_time::now();
    let excluded = moosicbox_library::db::get_excluded_files(db)
        .await?
        .into_iter()
        .chain(moosicbox_library::db::video::get_video_files(db).await?)
        .map(PathBuf::from)
        .collect::<BTreeSet<_>>();
    let roots = scan_roots(db).await?;
    let listings = futures::future::join_all(directories.iter().map(|directory| {
        let directory = Path::new(directory);
        let (roots, excluded) = (&roots, &excluded);
        async move {
            (
                directory,
                list_music(directory, roots, excluded, scanner).await,
            )
        }
    }))
    .await;

    let mut is_changed = scanner.full;
    let (mut items, mut issues, mut folders) = (BTreeMap::new(), vec![], vec![]);
    for (directory, mut listing) in listings {
        crate::missing::follow_moved_links(db, &listing).await?;
        let changes = crate::missing::update_missing_tracks(db, directory, &listing).await?;
        is_changed |= !changes.gone.is_empty() || !changes.back.is_empty();
        issues.append(&mut listing.issues);
        issues.extend(changes.left_out.iter().map(|path| {
            ScanIssue::new(
                path,
                ScanIssueKind::Skipped,
                "It's in the library, but scans leave out files with such a name",
            )
        }));
        // A folder can be in another one that's scanned too
        items.extend(
            listing
                .items
                .into_iter()
                .map(|item| (item.path().to_path_buf(), item)),
        );
        folders.push((directory, scan_root(&roots, directory), listing.unreadable));
    }

    let items = if scanner.full {
        items.into_values().collect()
    } else {
        let all = items.len();
        let changed = changed_items(db, &roots, items).await?;
        scanner.on_unchanged_tracks(all - changed.len()).await;
        changed
    };
    let mut read = read_items(items, scanner).await;
    issues.append(&mut read.issues);
    scanner.add_issues(&issues);

    if is_changed || !read.files.is_empty() {
        save(&read, db, started).await?;
    }
    crate::missing::purge_missing_tracks(db).await?;

    // What's in a place that's out of reach wasn't scanned again
    let rescanned = |path: &str| {
        let path = Path::new(path);
        folders.iter().any(|(directory, root, unreadable)| {
            (path.starts_with(directory) || path == *root)
                && !unreadable.iter().any(|x| path.starts_with(x) && path != x)
        })
    };
    keep_issues(db, rescanned, &issues).await;

    Ok(())
}

/// The `items` whose files changed since they were last read, or have other
/// pictures next to them than the library does.
async fn changed_items(
    db: &LibraryDatabase,
    roots: &[PathBuf],
    items: BTreeMap<PathBuf, ScanItem>,
) -> Result<Vec<ScanItem>, ScanError> {
    let known = get_local_track_files(db)
        .await?
        .into_iter()
        .map(|track| (PathBuf::from(&track.file), track))
        .collect::<BTreeMap<_, _>>();
    let unchanged = |item: &ScanItem| {
        known
            .get(item.path())
            .filter(|track| item.is_as_last_read(track))
    };

    let mut folders = BTreeMap::<u64, BTreeSet<&Path>>::new();
    for item in items.values() {
        if let (Some(track), Some(folder)) = (unchanged(item), item.path().parent()) {
            folders.entry(track.album_id).or_default().insert(folder);
        }
    }
    let covers = get_album_covers(db).await?;
    let mut other_covers = BTreeSet::new();
    for (album, folders) in folders {
        let Some(covers) = covers.get(&album) else {
            continue;
        };
        other_covers.extend(
            folders_with_other_covers(roots, covers, folders)
                .await
                .into_iter()
                .map(Path::to_path_buf),
        );
    }

    Ok(items
        .into_values()
        .filter(|item| {
            unchanged(item).is_none()
                || item
                    .path()
                    .parent()
                    .is_some_and(|folder| other_covers.contains(folder))
        })
        .collect())
}

/// Those of an album's `folders` that a scan has to read again for their
/// pictures, as `covers` are gone or older than the ones in there.
async fn folders_with_other_covers<'a>(
    roots: &[PathBuf],
    covers: &AlbumCovers,
    folders: BTreeSet<&'a Path>,
) -> BTreeSet<&'a Path> {
    let mut others = BTreeSet::new();
    for (name, cover) in [("cover", &covers.album), ("artist", &covers.artist)] {
        let cover = cover.as_deref().map(Path::new);
        if let Some(cover) = cover
            && is_cover_gone(roots, cover).await
        {
            return folders;
        }
        for folder in &folders {
            let found = search_for_cover(folder.to_path_buf(), name, None, None).await;
            // One from another folder of the album or artist is as good
            if let Some(found) = found_cover(found, folder)
                && cover.is_none_or(|cover| {
                    cover.starts_with(&*CACHE_DIR)
                        || (cover.parent() == Some(folder) && cover != Path::new(&found))
                })
            {
                others.insert(*folder);
            }
        }
    }
    others
}

/// Replaces the issues whose paths `rescanned` accepts with `issues`. When
/// that fails it's only logged: the music that was read matters more.
async fn keep_issues(
    db: &LibraryDatabase,
    rescanned: impl Fn(&str) -> bool + Send,
    issues: &[ScanIssue],
) {
    if let Err(e) = replace_scan_issues(db, rescanned, issues).await {
        log::error!("Couldn't save what the scan left out: {e:?}");
    }
}

/// Processes scanned items and updates the database with extracted metadata.
///
/// An item that can't be scanned doesn't stop the others. It's in
/// `scanner`'s [`report`](Scanner::report).
///
/// # Errors
///
/// * If the database or the search index can't be updated
pub async fn scan_items(
    items: Vec<ScanItem>,
    db: &LibraryDatabase,
    _token: CancellationToken,
    scanner: Scanner,
) -> Result<(), ScanError> {
    let started = switchy_time::now();
    let _scanning = crate::one_scan_at_a_time(db).await;
    let paths = items
        .iter()
        .map(|item| display_path(item.path()))
        .collect::<BTreeSet<_>>();
    let read = read_items(items, &scanner).await;
    scanner.add_issues(&read.issues);
    save(&read, db, started).await?;
    keep_issues(db, |path| paths.contains(path), &read.issues).await;

    Ok(())
}

/// Writes what was read to the library, and brings its caches and search
/// index up to date. The files were looked at when the scan `started` or later.
async fn save(
    read: &ReadItems,
    db: &LibraryDatabase,
    started: SystemTime,
) -> Result<(), ScanError> {
    crate::missing::follow_moved_files(db, &read.files).await?;
    read.output.update_database(db).await?;
    moosicbox_library::cache::clear_cache();
    read.output.reindex_global_search_index(db).await?;

    // Last, so that a scan that's stopped on the way there is done again. A file
    // that was just changed is read again next time, as another change could have
    // left it with the same time. One from the future says nothing about that
    let recent =
        nanos(started.checked_sub(COARSEST_TIME).unwrap_or(started))..=nanos(switchy_time::now());
    let stamps = read
        .files
        .iter()
        .map(|(path, file)| FileStamp {
            file: path.clone(),
            size: file.size,
            modified: file.modified.filter(|x| !recent.contains(&Some(*x))),
        })
        .collect::<Vec<_>>();
    set_file_stamps(db, &stamps)
        .await
        .map_err(DatabaseFetchError::from)?;

    log::info!("Finished total scan");

    Ok(())
}

/// What a music file is by itself, apart from where it is.
#[derive(Debug, Clone)]
pub(crate) struct ReadFile {
    /// Its size in bytes.
    pub size: u64,
    /// When it was last changed, in nanoseconds since the Unix epoch.
    pub modified: Option<i64>,
    /// Its length in seconds.
    pub duration: f64,
    /// The title it's tagged with.
    pub title: Option<String>,
    /// The track number it's tagged with.
    pub number: Option<u32>,
    /// The album it's tagged with.
    pub album: Option<String>,
    /// The album artist, or else the artist, it's tagged with.
    pub artist: Option<String>,
}

/// A music file's path, and the file.
type ReadTrack = (String, ReadFile);

/// What came of reading items.
struct ReadItems {
    /// What was read, for the library.
    output: ScanOutput,
    /// The music files read, by path.
    files: BTreeMap<String, ReadFile>,
    /// Which items couldn't be read, and why.
    issues: Vec<ScanIssue>,
}

/// When what `metadata` is of was last changed, in nanoseconds since the Unix
/// epoch, or `None` when the file system doesn't say.
fn modified(metadata: &Metadata) -> Option<i64> {
    metadata.modified().ok().and_then(nanos)
}

/// `time` in nanoseconds since the Unix epoch, unless it's out of range.
fn nanos(time: SystemTime) -> Option<i64> {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos()).ok(),
        Err(before) => i64::try_from(before.duration().as_nanos()).ok().map(|x| -x),
    }
}

/// Reads `items`, a few at a time.
async fn read_items(items: Vec<ScanItem>, scanner: &Scanner) -> ReadItems {
    {
        let track_count = items
            .iter()
            .filter(|x| matches!(x, ScanItem::Track { .. }))
            .count();
        let total = scanner.total.load(std::sync::atomic::Ordering::SeqCst);
        if total < track_count {
            scanner.increase_total(track_count - total).await;
        }
    }

    let output = Arc::new(RwLock::new(ScanOutput::new()));

    let mut results = futures::stream::iter(items)
        .map(|item| {
            let path = item.path().to_path_buf();
            let output = output.clone();
            let scanner = scanner.clone();
            let handle = switchy_async::runtime::Handle::current().spawn_with_name(
                "scan: scan item",
                async move {
                    match item {
                        ScanItem::Track { path, metadata, .. } => {
                            scan_track(path, output, metadata, scanner).await.map(Some)
                        }
                        ScanItem::AlbumCover {
                            path,
                            metadata,
                            album,
                        } => scan_album_cover(album, path, output, metadata, scanner)
                            .await
                            .map(|()| None),
                        ScanItem::ArtistCover {
                            path,
                            metadata,
                            artist,
                        } => scan_artist_cover(artist, path, output, metadata, scanner)
                            .await
                            .map(|()| None),
                    }
                },
            );
            async move { (path, handle.await) }
        })
        .buffered(READS_AT_ONCE);

    let (mut files, mut issues) = (BTreeMap::new(), vec![]);
    while let Some((path, result)) = results.next().await {
        // A parser that panics on a broken file ends up here too
        match result.map_err(ScanError::from).and_then(|x| x) {
            Ok(file) => files.extend(file),
            Err(e) => {
                log::warn!("Couldn't scan {}: {e:?}", path.display());
                issues.push(ScanIssue::new(&path, e.kind(), &e.to_string()));
            }
        }
    }
    drop(results);

    log::info!("Finished initial scan");

    let output = output.read().await.clone();
    ReadItems {
        output,
        files,
        issues,
    }
}

/// Where the cover a search found is, or `None` when it found none or
/// failed, which is no reason to leave out the track.
fn found_cover(result: Result<Option<PathBuf>, std::io::Error>, folder: &Path) -> Option<String> {
    match result {
        Ok(cover) => cover.and_then(|x| x.to_str().map(ToString::to_string)),
        Err(e) => {
            log::warn!("Couldn't get a cover in {}: {e:?}", folder.display());
            None
        }
    }
}

/// The name of `folder`, or `unknown` when it has none, as the root of the
/// filesystem doesn't.
fn folder_name(folder: Option<&Path>, unknown: &str) -> String {
    folder
        .and_then(Path::file_name)
        .and_then(OsStr::to_str)
        .unwrap_or(unknown)
        .to_string()
}

fn extract_track_number(track_filestem: &str) -> Option<u16> {
    let number = track_filestem
        .chars()
        .take_while(|c| c.is_numeric())
        .skip_while(|c| *c == '0')
        .collect::<String>();

    if number.is_empty() {
        None
    } else {
        number.parse::<u16>().ok()
    }
}

fn extract_track_name(track_filestem: &str) -> Option<String> {
    let name = track_filestem
        .chars()
        .skip_while(|c| c.is_numeric() || c.is_whitespace() || *c == '-' || *c == '_')
        .map(|c| if c == '_' { ' ' } else { c })
        .collect::<String>();

    if name.is_empty() { None } else { Some(name) }
}

#[allow(clippy::too_many_lines)]
fn scan_track(
    path: PathBuf,
    output: Arc<RwLock<ScanOutput>>,
    metadata: Metadata,
    scanner: Scanner,
) -> Pin<Box<dyn Future<Output = Result<ReadTrack, ScanError>> + Send>> {
    Box::pin(async move {
        let file = path.to_str().ok_or(ScanError::NotUtf8)?.to_string();

        let (
            tag,
            path_album,
            format,
            bytes,
            title,
            number,
            duration,
            album,
            album_artist,
            date_released,
            audio_bitrate,
            overall_bitrate,
            sample_rate,
            bit_depth,
            channels,
            explicit,
            read,
        ) = switchy_async::runtime::Handle::current()
            .spawn_blocking_with_name("scan: scan_track", move || {
                log::debug!("scan_track: path={}", path.display());
                let extension = path
                    .extension()
                    .and_then(std::ffi::OsStr::to_str)
                    .unwrap_or("")
                    .to_uppercase();

                let tag = match extension.as_str() {
                    "FLAC" | "MP4" | "M4A" | "MP3" | "WAV" => {
                        Some(Tag::new().read_from_path(&path))
                    }
                    _ => None,
                };
                let (moosicbox_lofty_tag, explicit) = read_audio_file(&path)?;

                let tag = match tag {
                    Some(Err(err)) if extension != "MP3" => return Err(ScanError::Tag(err)),
                    tag => tag.and_then(Result::ok),
                };
                let duration = track_duration(&path, tag.as_deref(), &moosicbox_lofty_tag);

                // A file close to the root doesn't have folders named for
                // its album and artist
                let path_album = path.parent().unwrap_or(&path).to_owned();
                let artist_dir_name = folder_name(path_album.parent(), "(unknown artist)");
                let album_dir_name = folder_name(Some(&path_album), "(unknown album)");

                let track_filestem = path
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .unwrap_or_default()
                    .to_string();

                let format = match extension.as_str() {
                    #[cfg(feature = "aac")]
                    "M4A" => AudioFormat::Aac,
                    #[cfg(feature = "flac")]
                    "FLAC" => AudioFormat::Flac,
                    #[cfg(feature = "mp3")]
                    "MP3" => AudioFormat::Mp3,
                    #[cfg(feature = "opus")]
                    "OPUS" => AudioFormat::Opus,
                    _ => AudioFormat::Source,
                };
                let bytes = metadata.len();
                let title = tag
                    .as_ref()
                    .and_then(|tag| tag.title().map(ToString::to_string))
                    .or_else(|| extract_track_name(&track_filestem))
                    .unwrap_or_else(|| "(untitled)".to_string());
                let number = u32::from(
                    tag.as_ref()
                        .and_then(|tag| tag.track_number())
                        .or_else(|| extract_track_number(&track_filestem))
                        .unwrap_or(1),
                );
                let album = tag
                    .as_ref()
                    .and_then(|tag| tag.album_title())
                    .unwrap_or(&album_dir_name)
                    .to_string();
                let artist_name = tag
                    .as_ref()
                    .and_then(|tag| tag.artist().or_else(|| tag.album_artist()))
                    .unwrap_or(&artist_dir_name)
                    .to_string();
                let album_artist = tag
                    .as_ref()
                    .and_then(|tag| tag.album_artist())
                    .unwrap_or(artist_name.as_str())
                    .to_string();
                let date_released = tag
                    .as_ref()
                    .and_then(|tag| tag.date())
                    .map(|date| date.to_string());

                let audio_bitrate = moosicbox_lofty_tag.properties().audio_bitrate();
                let overall_bitrate = moosicbox_lofty_tag.properties().overall_bitrate();
                let sample_rate = moosicbox_lofty_tag.properties().sample_rate();
                let bit_depth = moosicbox_lofty_tag.properties().bit_depth();
                let channels = moosicbox_lofty_tag.properties().channels();

                log::debug!("====== {} ======", path.display());
                log::debug!("title: {title}");
                log::debug!("format: {format:?}");
                log::debug!("number: {number}");
                log::debug!("duration: {duration}");
                log::debug!("bytes: {bytes}");
                log::debug!("audio_bitrate: {audio_bitrate:?}");
                log::debug!("overall_bitrate: {overall_bitrate:?}");
                log::debug!("sample_rate: {sample_rate:?}");
                log::debug!("bit_depth: {bit_depth:?}");
                log::debug!("channels: {channels:?}");
                log::debug!("album title: {album}");
                log::debug!("artist directory name: {artist_dir_name}");
                log::debug!("album directory name: {album_dir_name}");
                log::debug!("artist: {artist_name}");
                log::debug!("album_artist: {album_artist}");
                log::debug!("date_released: {date_released:?}");
                log::debug!("explicit: {explicit}");
                log::debug!(
                    "contains cover: {:?}",
                    tag.as_ref().is_some_and(|tag| tag.album_cover().is_some())
                );

                let album_artist = primary_album_artist(&album_artist).to_string();
                let read = ReadFile {
                    size: bytes,
                    modified: modified(&metadata),
                    duration,
                    title: tag.as_ref().and_then(|x| x.title().map(Into::into)),
                    number: tag.as_ref().and_then(|x| x.track_number()).map(Into::into),
                    album: tag.as_ref().and_then(|x| x.album_title().map(Into::into)),
                    artist: tag
                        .as_ref()
                        .is_some_and(|x| x.album_artist().or_else(|| x.artist()).is_some())
                        .then(|| album_artist.clone()),
                };

                Ok::<_, ScanError>((
                    tag,
                    path_album,
                    format,
                    bytes,
                    title,
                    number,
                    duration,
                    album,
                    album_artist,
                    date_released,
                    audio_bitrate,
                    overall_bitrate,
                    sample_rate,
                    bit_depth,
                    channels,
                    explicit,
                    read,
                ))
            })
            .await??;

        let mut output = output.write().await;

        let count = output
            .count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;

        log::info!("Scanning track {count}");

        scanner.on_scanned_track().await;

        let artist = output
            .add_artist(&album_artist, &None, ApiSource::library())
            .await;
        let mut artist = artist.write().await;
        let album = artist
            .add_album(
                &album,
                &date_released,
                path_album.to_str(),
                &None,
                ApiSource::library(),
            )
            .await;
        let mut album = album.write().await;
        let save_path = CACHE_DIR
            .join("local")
            .join(sanitize_filename(&artist.name))
            .join(sanitize_filename(&album.name));

        if album.cover.is_none() && !album.searched_cover {
            album.searched_cover = true;
            let cover = search_for_cover(
                path_album.clone(),
                "cover",
                Some(save_path.join("album.jpg")),
                tag,
            )
            .await;
            album.cover = found_cover(cover, &path_album);
            log::debug!(
                "Album artwork for {}: {:?}",
                path_album.display(),
                album.cover
            );
        }

        if artist.cover.is_none() && !artist.searched_cover {
            artist.searched_cover = true;
            let cover = search_for_cover(
                path_album.clone(),
                "artist",
                Some(save_path.join("artist.jpg")),
                None,
            )
            .await;
            artist.cover = found_cover(cover, &path_album);
            log::debug!(
                "Artist cover for {}: {:?}",
                path_album.display(),
                artist.cover
            );
        }

        drop(artist);

        let _ = album
            .add_track(
                &Some(&file),
                number,
                &title,
                duration,
                &Some(bytes),
                format,
                &bit_depth,
                &audio_bitrate,
                &overall_bitrate,
                &sample_rate,
                &channels,
                explicit,
                TrackApiSource::Local,
                &None,
                ApiSource::library(),
            )
            .await;

        drop(album);
        drop(output);

        Ok((file, read))
    })
}

#[allow(clippy::needless_pass_by_value)]
fn scan_album_cover(
    album: Option<Album>,
    path: PathBuf,
    output: Arc<RwLock<ScanOutput>>,
    _metadata: Metadata,
    _scanner: Scanner,
) -> Pin<Box<dyn Future<Output = Result<(), ScanError>> + Send>> {
    Box::pin(async move {
        let cover = path.to_str().ok_or(ScanError::NotUtf8)?.to_string();
        let album = album.ok_or(ScanError::UnknownAlbum)?;

        let artist = output
            .write()
            .await
            .add_artist(&album.artist, &None, ApiSource::library())
            .await;

        let output_album = artist
            .write()
            .await
            .add_album(
                &album.title,
                &album.date_released.map(|x| x.and_utc().to_rfc3339()),
                path.parent().and_then(|x| x.to_str()),
                &None,
                ApiSource::library(),
            )
            .await;

        output_album.write().await.cover = Some(cover);

        Ok(())
    })
}

#[allow(clippy::needless_pass_by_value)]
fn scan_artist_cover(
    artist: Option<Artist>,
    path: PathBuf,
    output: Arc<RwLock<ScanOutput>>,
    _metadata: Metadata,
    _scanner: Scanner,
) -> Pin<Box<dyn Future<Output = Result<(), ScanError>> + Send>> {
    Box::pin(async move {
        let cover = path.to_str().ok_or(ScanError::NotUtf8)?.to_string();
        let artist = artist.ok_or(ScanError::UnknownArtist)?;

        let output_artist = output
            .write()
            .await
            .add_artist(&artist.title, &None, ApiSource::library())
            .await;

        output_artist.write().await.cover = Some(cover);

        Ok(())
    })
}

/// The music file extensions a scan reads.
pub(crate) const MUSIC_EXTENSIONS: [&str; 4] = ["flac", "m4a", "mp3", "opus"];

/// The hidden folders, besides trash cans, that other programs keep their own
/// copies of files in.
const JUNK_FOLDERS: [&str; 11] = [
    ".AppleDB",
    ".AppleDesktop",
    ".AppleDouble",
    ".DocumentRevisions-V100",
    ".Spotlight-V100",
    ".TemporaryItems",
    ".fseventsd",
    ".git",
    ".snapshots",
    ".stfolder",
    ".stversions",
];

/// Whether a file or folder called `name` is other programs' data, such as
/// the `._song.mp3` files macOS writes and trash cans. Scans leave those out.
///
/// It only goes by names known to be junk: many an artist, album and track
/// has a name that starts with a dot, such as "...And Justice for All".
pub(crate) fn is_junk(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.starts_with("._")
        || name == ".Trash"
        || name == ".Trashes"
        || name.starts_with(".Trash-")
        || JUNK_FOLDERS.contains(&&*name)
}

/// Whether scans leave out the file at `inside`, a path in a scan path, for
/// what it or a folder it's in is called.
pub(crate) fn is_left_out_by_name(inside: &Path) -> bool {
    inside.iter().any(is_junk) || !inside.file_name().is_some_and(is_music_file)
}

/// Whether a scan reads a file called `name`: it goes by the extension,
/// ignoring case, and leaves out other programs' data.
fn is_music_file(name: &OsStr) -> bool {
    !is_junk(name)
        && Path::new(name).extension().is_some_and(|extension| {
            MUSIC_EXTENSIONS
                .iter()
                .any(|x| extension.eq_ignore_ascii_case(x))
        })
}

static MULTI_ARTIST_PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\S,\S").unwrap());

/// The length of the track at `path` in seconds.
///
/// MP3 frames are counted, since an MP3's headers often only estimate its length.
/// Otherwise it is the length `tag` states, or failing that the length in the stream
/// headers `file` read (Opus files have no `tag`).
fn track_duration(
    path: &Path,
    tag: Option<&(dyn AudioTag + Send + Sync)>,
    file: &TaggedFile,
) -> f64 {
    let stream = file.properties().duration().as_secs_f64();
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mp3"))
    {
        return mp3_duration::from_path(path).map_or_else(
            |error| {
                log::warn!(
                    "Could not count the MP3 frames of {}, using its stated length: {error:?}",
                    path.display()
                );
                stream
            },
            |duration| duration.as_secs_f64(),
        );
    }
    tag.and_then(moosicbox_audiotags::AudioTagEdit::duration)
        .filter(|seconds| *seconds > 0.0)
        .unwrap_or(stream)
}

/// Reads an audio file's properties and tags, along with whether the tags
/// mark it as explicit.
///
/// MP4 files carry the iTunes `rtng` atom, which only the MP4-specific reader
/// exposes, so those are read as [`Mp4File`] before being turned into a
/// [`TaggedFile`].
///
/// # Errors
///
/// * If the file can't be opened
/// * If the file's format is unknown or its contents can't be parsed
fn read_audio_file(path: &Path) -> Result<(TaggedFile, bool), moosicbox_lofty::LoftyError> {
    let options = ParseOptions::new().read_picture(false);
    let probe = Probe::open(path)?.options(options);

    let (file, rtng_explicit) = if probe.file_type() == Some(FileType::Mp4) {
        let file = Mp4File::read_from(&mut probe.into_inner(), options)?;
        let explicit =
            file.ilst().and_then(Ilst::advisory_rating) == Some(AdvisoryRating::Explicit);
        (TaggedFile::from(file), explicit)
    } else {
        (probe.read()?, false)
    };

    let explicit = rtng_explicit || file.tags().iter().any(tag_marks_explicit);

    Ok((file, explicit))
}

/// Whether a tag marks its track as explicit.
///
/// Recognizes the iTunes `ITUNESADVISORY` value (as an ID3 `TXXX` frame, a
/// Vorbis comment, or an MP4 freeform atom) and a plain `EXPLICIT` field.
fn tag_marks_explicit(tag: &moosicbox_lofty::Tag) -> bool {
    tag.items().any(|item| {
        let is_advisory_key = match item.key() {
            ItemKey::ParentalAdvisory => true,
            ItemKey::Unknown(key) => {
                // MP4 freeform atoms are keyed "----:<mean>:<name>"
                let name = key.rsplit(':').next().unwrap_or(key);
                name.eq_ignore_ascii_case("ITUNESADVISORY") || name.eq_ignore_ascii_case("EXPLICIT")
            }
            _ => false,
        };

        is_advisory_key && item.value().text().is_some_and(advisory_value_is_explicit)
    })
}

/// Whether an advisory tag value means explicit.
///
/// iTunes uses `1` (and historically `4`) for explicit, `2` for clean and `0`
/// for no rating; other taggers write words like `true` or `explicit`.
fn advisory_value_is_explicit(value: &str) -> bool {
    let value = value.trim();

    ["1", "4", "true", "yes", "explicit"]
        .iter()
        .any(|explicit| value.eq_ignore_ascii_case(explicit))
}

/// Returns the first artist of an album artist tag that lists several artists
/// separated by bare commas (`"A,B"`).
///
/// A comma followed or preceded by whitespace is treated as part of the name,
/// so names like `"Earth, Wind & Fire"` are kept whole.
fn primary_album_artist(album_artist: &str) -> &str {
    MULTI_ARTIST_PATTERN
        .find(album_artist)
        .and_then(|m| m.as_str().find(',').map(|offset| m.start() + offset))
        .map_or(album_artist, |comma| &album_artist[..comma])
}

/// A quick, bounded count of the files in a folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderEstimate {
    /// How many files were counted.
    pub files: u64,
    /// How many of those are music files a scan reads.
    pub music_files: u64,
    /// How many bytes the counted files take up.
    pub bytes: u64,
    /// Whether the whole folder was counted before reaching a limit.
    pub complete: bool,
}

/// Counts the files in the folder at `path` and its subfolders.
///
/// It stops once more than `max_files` are counted or `time_limit` passes. It reads
/// no file contents and doesn't follow symbolic links, so it's quick even on
/// a huge folder. Folders it can't read are skipped.
///
/// It blocks, so run it off the async runtime.
#[must_use]
pub fn estimate_folder(
    path: &Path,
    max_files: u64,
    time_limit: std::time::Duration,
) -> FolderEstimate {
    let started = switchy_time::instant_now();
    let mut estimate = FolderEstimate::default();
    let mut folders = vec![path.to_path_buf()];

    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };

        for entry in entries.flatten() {
            if estimate.files > max_files || started.elapsed() > time_limit {
                return estimate;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                folders.push(entry.path());
            } else if file_type.is_file() {
                estimate.files += 1;
                estimate.bytes += entry.metadata().map_or(0, |metadata| metadata.len());
                if is_music_file(&entry.file_name()) {
                    estimate.music_files += 1;
                }
            }
        }
    }

    estimate.complete = true;
    estimate
}

/// Represents an item discovered during filesystem scanning.
///
/// During directory traversal, files are classified into scan items for processing.
pub enum ScanItem {
    /// A music track file with metadata.
    Track {
        /// Path to the track file.
        path: PathBuf,
        /// File metadata (size, permissions, etc.).
        metadata: Metadata,
        /// Track information if already known.
        track: Option<Track>,
    },
    /// An album cover image file.
    AlbumCover {
        /// Path to the cover image file.
        path: PathBuf,
        /// File metadata (size, permissions, etc.).
        metadata: Metadata,
        /// Album information if already known.
        album: Option<Album>,
    },
    /// An artist cover image file.
    ArtistCover {
        /// Path to the cover image file.
        path: PathBuf,
        /// File metadata (size, permissions, etc.).
        metadata: Metadata,
        /// Artist information if already known.
        artist: Option<Artist>,
    },
}

impl ScanItem {
    /// The path of the item's file.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Track { path, .. }
            | Self::AlbumCover { path, .. }
            | Self::ArtistCover { path, .. } => path,
        }
    }

    /// Whether the item is `track`'s file as it was when it was last read.
    fn is_as_last_read(&self, track: &LocalTrackFile) -> bool {
        let Self::Track { metadata, .. } = self else {
            return false;
        };
        track.size == Some(metadata.len())
            && track.modified.is_some()
            && track.modified == modified(metadata)
    }
}

/// What a scan found in a folder and the folders in it.
#[derive(Default)]
pub struct Listing {
    /// The music files found.
    pub items: Vec<ScanItem>,
    /// The files and folders that couldn't be read, or links that weren't
    /// followed on purpose, so what's in them is unknown.
    pub unreadable: Vec<PathBuf>,
    /// Why what couldn't be read couldn't be.
    pub issues: Vec<ScanIssue>,
}

impl Listing {
    /// Notes that what's at `path` can't be read because of `error`.
    fn add_unreadable(&mut self, path: PathBuf, error: &std::io::Error) {
        self.add_out_of_reach(path, &format!("Couldn't be read: {error}"));
    }

    /// Notes that what's at `path` is out of reach because of `reason`.
    fn add_out_of_reach(&mut self, path: PathBuf, reason: &str) {
        log::warn!("Couldn't scan {}: {reason}", path.display());
        self.issues
            .push(ScanIssue::new(&path, ScanIssueKind::Failed, reason));
        self.unreadable.push(path);
    }

    /// Notes which of the scan path `root` and the ones among `roots` in
    /// `directory` can't be read or are empty. Returns whether `root` can be
    /// read.
    async fn check_roots(&mut self, directory: &Path, root: &Path, roots: &[PathBuf]) -> bool {
        let nested = roots
            .iter()
            .map(PathBuf::as_path)
            .filter(|x| x.starts_with(directory) && *x != root);
        for root in std::iter::once(root).chain(nested) {
            if is_reachable(root).await {
                continue;
            }
            match fs::read_dir(root).await {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    self.add_unreadable(root.to_path_buf(), &e);
                }
                _ => self.add_out_of_reach(root.to_path_buf(), NOT_MOUNTED),
            }
        }
        !self.unreadable.iter().any(|x| x == root)
    }

    /// Notes the link that leads up on the way from the scan path `root`,
    /// which is really at `real_root`, to `directory`. Returns whether there's
    /// none.
    async fn check_links(&mut self, directory: &Path, root: &Path, real_root: &Path) -> bool {
        let link = link_up_to(directory, root, real_root).await;
        if let Some(link) = &link {
            self.add_link_up(link);
        }
        link.is_none()
    }

    /// Notes that the link at `path` isn't followed because it leads up.
    /// What the library has from behind it is left as it is.
    fn add_link_up(&mut self, path: &Path) {
        log::warn!("The link {} leads up and isn't followed", path.display());
        self.issues.push(ScanIssue::new(
            path,
            ScanIssueKind::Skipped,
            "It links to a folder around the music, such as a whole disk, so it isn't followed",
        ));
        self.unreadable.push(path.to_path_buf());
    }

    /// The paths of the music files found.
    pub fn track_paths(&self) -> impl Iterator<Item = &Path> {
        self.items.iter().filter_map(|item| match item {
            ScanItem::Track { path, .. } => Some(path.as_path()),
            ScanItem::AlbumCover { .. } | ScanItem::ArtistCover { .. } => None,
        })
    }
}

/// Why a scan path or a link's target that's gone or empty isn't scanned.
const NOT_MOUNTED: &str = "Can't be reached or is empty: its drive may not be mounted";

/// A folder to list.
struct Folder {
    /// Where the scan got to it, which is the path its files are stored by.
    path: PathBuf,
    /// Where it really is, with the links on the way followed.
    real: PathBuf,
    /// Whether a link led to it.
    linked: bool,
    /// Whether it's what a link points at, rather than a folder in there.
    link: bool,
}

/// Lists the music files in `directory` and the folders in it, leaving out
/// other programs' data and the files `excluded`. A folder that isn't there
/// has nothing in it, and one that can't be read is listed as unreadable, as
/// is a scan path that's gone or empty, `directory`'s or one in it.
///
/// A link is followed unless what it points at is scanned anyway, by where
/// it really is in one of the scan paths `roots`, or was already through
/// another link. One that leads up, to a folder around the scan path it's in
/// or around the link itself, is skipped: it could lead to the whole disk.
/// What a link points at that isn't there, or is an empty folder, is listed as
/// unreadable: its drive may not be mounted.
async fn list_music(
    directory: &Path,
    roots: &[PathBuf],
    excluded: &BTreeSet<PathBuf>,
    scanner: &Scanner,
) -> Listing {
    let mut listing = Listing::default();

    let root = scan_root(roots, directory);
    if !listing.check_roots(directory, root, roots).await {
        return listing;
    }
    let real_root = fs::canonicalize(root).await.unwrap_or_else(|_| root.into());
    if !listing.check_links(directory, root, &real_root).await {
        return listing;
    }
    let real = match fs::canonicalize(directory).await {
        Ok(real) => real,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound || is_behind_a_link(directory, root).await {
                listing.add_unreadable(directory.to_path_buf(), &e);
            }
            return listing;
        }
    };

    let real_roots = RealRoots::new(roots.iter().map(PathBuf::as_path).chain([root])).await;

    // The folder itself can be a link in a scan path, or be in one
    let linked = directory
        .strip_prefix(root)
        .is_ok_and(|inside| real != real_root.join(inside));
    if linked && real_roots.scan(&real) {
        return listing;
    }

    let mut seen = BTreeSet::new();
    let mut folders = vec![Folder {
        path: directory.to_path_buf(),
        real,
        linked,
        link: linked,
    }];

    while let Some(folder) = folders.pop() {
        if !seen.insert(folder.real.clone()) {
            continue;
        }
        let entries = match read_folder(&folder.path).await {
            Ok(entries) => entries,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    listing.add_unreadable(folder.path, &e);
                }
                continue;
            }
        };
        if folder.link && entries.is_empty() {
            listing.add_out_of_reach(folder.path, NOT_MOUNTED);
            continue;
        }

        let mut inside = vec![];
        for entry in entries {
            let (name, path) = (entry.file_name(), entry.path());
            if is_junk(&name) || excluded.contains(&path) {
                continue;
            }

            let link = entry.file_type().await.is_ok_and(|x| x.is_symlink());
            let (real, metadata) = match look_up(&entry, link, &folder.real).await {
                Ok(found) => found,
                // Deleted since the folder was read
                Err(e) if !link && e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    listing.add_unreadable(path, &e);
                    continue;
                }
            };

            let linked = folder.linked || link;
            if metadata.is_dir() {
                if linked && (real_roots.scan(&real) || seen.contains(&real)) {
                    continue;
                }
                if link && leads_up(&real, &folder.real, &real_root) {
                    listing.add_link_up(&path);
                } else {
                    inside.push(Folder {
                        path,
                        real,
                        linked,
                        link,
                    });
                }
            } else if metadata.is_file() && is_music_file(&name) {
                // A link can give a music file's name to a file without one,
                // which isn't scanned where it really is
                if linked
                    && (real.file_name().is_some_and(is_music_file) && real_roots.scan(&real)
                        || !seen.insert(real))
                {
                    continue;
                }
                scanner.increase_total(1).await;
                listing.items.push(ScanItem::Track {
                    path,
                    metadata,
                    track: None,
                });
            }
        }
        // The last one is taken first
        folders.extend(inside.into_iter().rev());
    }

    listing
}

/// Whether a link to `real` in the folder that's really at `folder` leads up:
/// to a folder around the scan path that's really at `root`, or around the
/// link itself.
fn leads_up(real: &Path, folder: &Path, root: &Path) -> bool {
    (real != root && root.starts_with(real)) || folder.starts_with(real)
}

/// The first link that leads up on the way from the scan path `root`, which
/// is really at `real_root`, to `directory`.
async fn link_up_to(directory: &Path, root: &Path, real_root: &Path) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    let mut folder = real_root.to_path_buf();
    for name in directory.strip_prefix(root).ok()? {
        path.push(name);
        let real = fs::canonicalize(&path).await.ok()?;
        if real != folder.join(name) && real != real_root && leads_up(&real, &folder, real_root) {
            return Some(path);
        }
        folder = real;
    }
    None
}

/// Where `entry` really is, and what's there. It's in the folder that is
/// really at `folder`, and `link` is whether it's a link.
async fn look_up(
    entry: &fs::DirEntry,
    link: bool,
    folder: &Path,
) -> Result<(PathBuf, Metadata), std::io::Error> {
    if link {
        let real = fs::canonicalize(entry.path()).await?;
        let metadata = fs::metadata(&real).await?;
        Ok((real, metadata))
    } else {
        Ok((folder.join(entry.file_name()), entry.metadata().await?))
    }
}

/// Where the scan paths really are, without the ones that aren't there.
struct RealRoots(Vec<PathBuf>);

impl RealRoots {
    async fn new(roots: impl Iterator<Item = &Path> + Send) -> Self {
        let mut real = vec![];
        for root in roots {
            if let Ok(root) = fs::canonicalize(root).await {
                real.push(root);
            }
        }
        Self(real)
    }

    /// Whether what's really at `real` is scanned as a part of a scan path.
    fn scan(&self, real: &Path) -> bool {
        self.0.iter().any(|root| {
            real.strip_prefix(root)
                .is_ok_and(|inside| !inside.iter().any(is_junk))
        })
    }
}

/// What's in the folder at `path`, in name order.
async fn read_folder(path: &Path) -> Result<Vec<fs::DirEntry>, std::io::Error> {
    let mut folder = fs::read_dir(path).await?;
    let mut entries = vec![];
    while let Some(entry) = folder.next_entry().await? {
        entries.push(entry);
    }
    entries.sort_by_key(fs::DirEntry::file_name);

    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use moosicbox_lofty::{TagExt as _, id3::v2::Id3v2Tag, ogg::VorbisComments};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Issue #136: the duration a scan records must not be shorter than the audio, or a
    /// player or renderer that trusts it stops early. Opus files were recorded as 10 s.
    #[test]
    fn scanned_durations_match_the_audio() {
        // The fixtures' generated lengths (see the fixtures' generate.py).
        for (name, seconds) in [
            ("sine_s16_44100_stereo.flac", 2.0),
            ("chirp_s24_96000_stereo.flac", 1.0),
            ("sine_s16_48000_mono.flac", 2.0),
            ("sine_44100_stereo_cbr320.mp3", 2.0),
            ("sine_44100_stereo_vbr.mp3", 2.0),
            ("sine_44100_stereo.m4a", 2.0),
            ("sine_48000_stereo.opus", 2.0),
        ] {
            let path = PathBuf::from(format!(
                "{}/../audio_pipeline/test_fixtures/{name}",
                env!("CARGO_MANIFEST_DIR")
            ));
            let tag = Tag::new().read_from_path(&path).ok();
            let (file, _) = read_audio_file(&path).unwrap();
            let duration = track_duration(&path, tag.as_deref(), &file);
            // MP3 frame counts include the encoder's priming and padding (about 38 ms).
            assert!(
                (seconds - 0.001..=seconds + 0.05).contains(&duration),
                "{name}: scanned {duration} s of {seconds} s"
            );
        }
    }

    #[test_log::test]
    fn estimating_a_folder_counts_its_files_and_music() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Album")).unwrap();
        std::fs::write(dir.path().join("Album/01 Song.flac"), [0; 10]).unwrap();
        std::fs::write(dir.path().join("Album/cover.jpg"), [0; 5]).unwrap();
        std::fs::write(dir.path().join("notes.txt"), [0; 1]).unwrap();

        let estimate = estimate_folder(dir.path(), 100, std::time::Duration::from_secs(10));

        assert_eq!(
            estimate,
            FolderEstimate {
                files: 3,
                music_files: 1,
                bytes: 16,
                complete: true,
            }
        );
    }

    #[test_log::test]
    fn estimating_stops_at_the_file_limit() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::write(dir.path().join(format!("{i}.mp3")), []).unwrap();
        }

        let estimate = estimate_folder(dir.path(), 2, std::time::Duration::from_secs(10));

        assert!(!estimate.complete);
        assert_eq!(estimate.files, 3);
    }

    #[test_log::test]
    fn test_extract_track_number_with_leading_digits() {
        assert_eq!(extract_track_number("01 Song Title"), Some(1));
        assert_eq!(extract_track_number("05 Song Title"), Some(5));
        assert_eq!(extract_track_number("12 Song Title"), Some(12));
        assert_eq!(extract_track_number("123 Song Title"), Some(123));
    }

    #[test_log::test]
    fn test_extract_track_number_with_leading_zeros() {
        // Leading zeros should be skipped
        assert_eq!(extract_track_number("001 Song Title"), Some(1));
        assert_eq!(extract_track_number("007 Song Title"), Some(7));
        assert_eq!(extract_track_number("0010 Song Title"), Some(10));
    }

    #[test_log::test]
    fn test_extract_track_number_all_zeros_returns_none() {
        // All zeros should return None since skip_while removes them all
        assert_eq!(extract_track_number("000 Song Title"), None);
    }

    #[test_log::test]
    fn test_extract_track_number_without_number_prefix() {
        assert_eq!(extract_track_number("Song Title"), None);
        assert_eq!(extract_track_number("No Number Here"), None);
    }

    #[test_log::test]
    fn test_extract_track_number_with_only_number() {
        assert_eq!(extract_track_number("42"), Some(42));
        assert_eq!(extract_track_number("7"), Some(7));
    }

    #[test_log::test]
    fn test_extract_track_name_skips_leading_numbers_and_separators() {
        assert_eq!(
            extract_track_name("01 Song Title"),
            Some("Song Title".to_string())
        );
        assert_eq!(
            extract_track_name("01-Song Title"),
            Some("Song Title".to_string())
        );
        assert_eq!(
            extract_track_name("01_Song Title"),
            Some("Song Title".to_string())
        );
    }

    #[test_log::test]
    fn test_extract_track_name_with_multiple_separators() {
        assert_eq!(
            extract_track_name("01 - Song Title"),
            Some("Song Title".to_string())
        );
        assert_eq!(
            extract_track_name("01__Song Title"),
            Some("Song Title".to_string())
        );
    }

    #[test_log::test]
    fn test_extract_track_name_converts_underscores_to_spaces() {
        assert_eq!(
            extract_track_name("01_Song_Title"),
            Some("Song Title".to_string())
        );
        assert_eq!(
            extract_track_name("Song_With_Underscores"),
            Some("Song With Underscores".to_string())
        );
    }

    #[test_log::test]
    fn test_extract_track_name_without_number_prefix() {
        assert_eq!(
            extract_track_name("Song Title"),
            Some("Song Title".to_string())
        );
        assert_eq!(
            extract_track_name("Another Song"),
            Some("Another Song".to_string())
        );
    }

    #[test_log::test]
    fn test_extract_track_name_empty_after_skipping() {
        // If only numbers and separators, should return None
        assert_eq!(extract_track_name("01 "), None);
        assert_eq!(extract_track_name("123-_-"), None);
    }

    #[test_log::test]
    fn test_extract_track_name_number_only() {
        // Pure numbers should return None
        assert_eq!(extract_track_name("12345"), None);
    }

    #[test_log::test]
    fn only_known_junk_is_left_out() {
        for name in [
            "._x",
            ".Trash",
            ".Trash-1000",
            ".Trashes",
            ".git",
            ".stversions",
        ] {
            assert!(is_junk(OsStr::new(name)), "{name}");
        }
        for name in [
            "...And Justice for All",
            ".38 Special",
            ".hack",
            "..",
            ".Trashed",
        ] {
            assert!(!is_junk(OsStr::new(name)), "{name}");
        }
    }

    #[test_log::test]
    fn music_files_go_by_their_extension() {
        for name in [
            "song.flac",
            "track.m4a",
            "audio.opus",
            "a.flac",
            "SONG.MP3",
            "Vol. 2.Flac",
            ".song.mp3",
            "...Baby One More Time.mp3",
            ".38 Special.opus",
        ] {
            assert!(is_music_file(OsStr::new(name)), "{name}");
        }
        for name in [
            "image.jpg",
            "video.mp4",
            "flac",
            ".flac",
            "._song.mp3",
            ".1_song_mp3.part",
            "song.mp3.part",
            "song.mp3.crdownload",
            "a.flac.cue",
            "song.mp3~",
        ] {
            assert!(!is_music_file(OsStr::new(name)), "{name}");
        }
    }

    #[test_log::test]
    fn test_multi_artist_pattern_matches_comma_between_non_whitespace() {
        // Pattern is "\S,\S" - non-whitespace, comma, non-whitespace
        assert!(MULTI_ARTIST_PATTERN.is_match("Artist1,Artist2"));
        assert!(MULTI_ARTIST_PATTERN.is_match("a,b"));
    }

    #[test_log::test]
    fn test_multi_artist_pattern_no_match_with_spaces_around_comma() {
        // Pattern doesn't match when there are spaces around the comma
        assert!(!MULTI_ARTIST_PATTERN.is_match("Artist1, Artist2"));
        assert!(!MULTI_ARTIST_PATTERN.is_match("Artist1 ,Artist2"));
        assert!(!MULTI_ARTIST_PATTERN.is_match("Artist1 , Artist2"));
    }

    fn tag_with(key: ItemKey, value: &str) -> moosicbox_lofty::Tag {
        let mut tag = moosicbox_lofty::Tag::new(moosicbox_lofty::TagType::VorbisComments);
        tag.push_unchecked(moosicbox_lofty::TagItem::new(
            key,
            moosicbox_lofty::ItemValue::Text(value.to_string()),
        ));
        tag
    }

    #[test_log::test]
    fn test_tag_marks_explicit_for_itunes_advisory() {
        assert!(tag_marks_explicit(&tag_with(
            ItemKey::Unknown("ITUNESADVISORY".to_string()),
            "1"
        )));
        assert!(tag_marks_explicit(&tag_with(
            ItemKey::Unknown("iTunesAdvisory".to_string()),
            "4"
        )));
        assert!(tag_marks_explicit(&tag_with(
            ItemKey::Unknown("----:com.apple.iTunes:ITUNESADVISORY".to_string()),
            "1"
        )));
        assert!(tag_marks_explicit(&tag_with(
            ItemKey::ParentalAdvisory,
            "1"
        )));
    }

    #[test_log::test]
    fn test_tag_marks_explicit_for_explicit_field() {
        assert!(tag_marks_explicit(&tag_with(
            ItemKey::Unknown("EXPLICIT".to_string()),
            "true"
        )));
        assert!(tag_marks_explicit(&tag_with(
            ItemKey::Unknown("explicit".to_string()),
            "Yes"
        )));
    }

    #[test_log::test]
    fn test_tag_does_not_mark_explicit_for_clean_or_unrated() {
        assert!(!tag_marks_explicit(&tag_with(
            ItemKey::Unknown("ITUNESADVISORY".to_string()),
            "2"
        )));
        assert!(!tag_marks_explicit(&tag_with(
            ItemKey::Unknown("ITUNESADVISORY".to_string()),
            "0"
        )));
        assert!(!tag_marks_explicit(&tag_with(
            ItemKey::Unknown("EXPLICIT".to_string()),
            "false"
        )));
        assert!(!tag_marks_explicit(&tag_with(ItemKey::Comment, "1")));
        assert!(!tag_marks_explicit(&moosicbox_lofty::Tag::new(
            moosicbox_lofty::TagType::VorbisComments
        )));
    }

    /// Copies an audio fixture to a fresh temporary file, applies `tag` to it,
    /// and returns whether [`read_audio_file`] reads it as explicit.
    fn read_explicit_from_fixture(fixture: &str, tag: impl FnOnce(&Path)) -> bool {
        static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../audio_pipeline/test_fixtures")
            .join(fixture);
        let dir = std::env::temp_dir().join(format!(
            "moosicbox_scan_explicit_{}_{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(fixture);
        std::fs::copy(&source, &path).unwrap();

        tag(&path);
        let (_, explicit) = read_audio_file(&path).unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
        explicit
    }

    #[test_log::test]
    fn test_read_audio_file_reads_mp4_advisory_rating() {
        for (rating, expected) in [
            (AdvisoryRating::Explicit, true),
            (AdvisoryRating::Clean, false),
            (AdvisoryRating::Inoffensive, false),
        ] {
            let explicit = read_explicit_from_fixture("sine_44100_stereo.m4a", |path| {
                let mut ilst = Ilst::new();
                ilst.set_advisory_rating(rating);
                ilst.save_to_path(path).unwrap();
            });
            assert_eq!(explicit, expected, "{rating:?}");
        }

        assert!(!read_explicit_from_fixture("sine_44100_stereo.m4a", |_| {}));
    }

    #[test_log::test]
    fn test_read_audio_file_reads_vorbis_advisory_comment() {
        for (value, expected) in [("1", true), ("2", false)] {
            let explicit = read_explicit_from_fixture("sine_s16_44100_stereo.flac", |path| {
                let mut comments = VorbisComments::new();
                comments.insert("ITUNESADVISORY".to_string(), value.to_string());
                comments.save_to_path(path).unwrap();
            });
            assert_eq!(explicit, expected, "ITUNESADVISORY={value}");
        }
    }

    #[test_log::test]
    fn test_read_audio_file_reads_id3_advisory_frame() {
        for (value, expected) in [("1", true), ("0", false)] {
            let explicit = read_explicit_from_fixture("sine_44100_stereo_cbr320.mp3", |path| {
                let mut tag = Id3v2Tag::default();
                tag.insert_user_text("ITUNESADVISORY".to_string(), value.to_string());
                tag.save_to_path(path).unwrap();
            });
            assert_eq!(explicit, expected, "TXXX:ITUNESADVISORY={value}");
        }
    }

    #[test_log::test]
    fn test_primary_album_artist() {
        let test_cases = [
            // (input, expected primary artist)
            ("Artist1,Artist2", "Artist1"),
            ("A,B", "A"),
            ("John Doe,Jane Doe", "John Doe"),
            ("Band1,Band2,Band3", "Band1"),
            // Multi-byte character right before the comma
            ("Beyoncé,Jay-Z", "Beyoncé"),
            ("Sigur Rós,Jónsi", "Sigur Rós"),
            // Commas with surrounding whitespace are part of the name
            ("Earth, Wind & Fire", "Earth, Wind & Fire"),
            (
                "Crosby, Stills, Nash & Young",
                "Crosby, Stills, Nash & Young",
            ),
            ("Peter, Paul and Mary", "Peter, Paul and Mary"),
            ("Artist1 ,Artist2", "Artist1 ,Artist2"),
            ("Single Artist", "Single Artist"),
            ("Artist1 & Artist2", "Artist1 & Artist2"),
        ];

        for (input, expected) in test_cases {
            assert_eq!(
                primary_album_artist(input),
                expected,
                "Failed for input: {input}"
            );
        }
    }
}
