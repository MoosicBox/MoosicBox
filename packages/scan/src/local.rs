//! Local filesystem scanning functionality.
//!
//! This module provides functions to scan music files from local filesystem paths,
//! extracting metadata from audio files using tag libraries and audio file parsers.

use async_recursion::async_recursion;
use futures::Future;
use moosicbox_audiotags::{AudioTag, Tag};
use moosicbox_files::{sanitize_filename, search_for_cover};
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_lofty::{
    AudioFile, FileType, ItemKey, ParseOptions, Probe, TaggedFile, TaggedFileExt,
    mp4::{AdvisoryRating, Ilst, Mp4File},
};
use moosicbox_music_models::{Album, ApiSource, Artist, AudioFormat, Track, TrackApiSource};
use regex::Regex;
use std::{
    collections::BTreeSet,
    fs::Metadata,
    num::ParseIntError,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, LazyLock},
};
use switchy_async::sync::RwLock;
use switchy_async::task::JoinError;
use switchy_async::util::CancellationToken;
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;
use tokio::fs::{self, DirEntry};

use crate::{
    CACHE_DIR, Scanner,
    output::{ScanOutput, UpdateDatabaseError},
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
}

/// Scans a local filesystem directory for music files.
///
/// The library's tracks in the directory whose files are gone are marked
/// missing, and missing ones that are back are found again: see
/// [`crate::missing`]. Tracks missing for longer than
/// [`crate::missing::purge_after_days`] are then purged.
///
/// Music files removed from the library (see
/// [`moosicbox_library::db::get_excluded_files`]) are left out, and so are downloaded
/// videos' files (see [`moosicbox_library::db::video::get_video_files`]): they're the
/// library's videos, not music.
///
/// # Errors
///
/// * If the scan fails
pub async fn scan(
    directory: &str,
    db: &LibraryDatabase,
    token: CancellationToken,
    scanner: Scanner,
) -> Result<(), ScanError> {
    let directory = Path::new(directory);
    let excluded = moosicbox_library::db::get_excluded_files(db)
        .await?
        .into_iter()
        .chain(moosicbox_library::db::video::get_video_files(db).await?)
        .map(PathBuf::from)
        .collect::<BTreeSet<_>>();
    let listing = scan_dir(
        directory.to_path_buf(),
        token.clone(),
        scanner.clone(),
        Arc::new(excluded),
    )
    .await?;

    let changes = crate::missing::update_missing_tracks(db, directory, &listing).await?;
    let purged = crate::missing::purge_missing_tracks(db).await?;

    // A folder that's gone, like a removed file the watcher took for one,
    // has nothing to add; unless it took tracks with it, there's nothing to
    // write or search again
    if listing.items.is_empty()
        && changes == crate::missing::MissingTracks::default()
        && purged == moosicbox_library::db::RemovedItems::default()
        && !fs::try_exists(directory).await.unwrap_or(true)
    {
        return Ok(());
    }

    scan_items(listing.items, db, token, scanner).await
}

/// Processes scanned items and updates the database with extracted metadata.
///
/// # Errors
///
/// * If the scan fails
/// * If a tokio task failed to join
pub async fn scan_items(
    items: Vec<ScanItem>,
    db: &LibraryDatabase,
    _token: CancellationToken,
    scanner: Scanner,
) -> Result<(), ScanError> {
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

    let handles = items.into_iter().map({
        let output = output.clone();
        let scanner = scanner.clone();
        move |item| {
            let output = output.clone();
            let scanner = scanner.clone();
            switchy_async::runtime::Handle::current().spawn_with_name(
                "scan: scan item",
                async move {
                    match item {
                        ScanItem::Track { path, metadata, .. } => {
                            scan_track(path, output, metadata, scanner).await
                        }
                        ScanItem::AlbumCover {
                            path,
                            metadata,
                            album,
                        } => scan_album_cover(album, path, output, metadata, scanner).await,
                        ScanItem::ArtistCover {
                            path,
                            metadata,
                            artist,
                        } => scan_artist_cover(artist, path, output, metadata, scanner).await,
                    }
                },
            )
        }
    });

    for resp in futures::future::join_all(handles).await {
        resp??;
    }

    log::info!("Finished initial scan");

    let output = output.read().await;
    output.update_database(db).await?;
    output.reindex_global_search_index(db).await?;
    drop(output);

    log::info!("Finished total scan");

    Ok(())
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
) -> Pin<Box<dyn Future<Output = Result<(), ScanError>> + Send>> {
    Box::pin(async move {
        let (
            path,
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
                        Some(Tag::new().read_from_path(path.to_str().unwrap()))
                    }
                    _ => None,
                };
                let (moosicbox_lofty_tag, explicit) = read_audio_file(&path).map_err(|e| {
                    moosicbox_assert::die_or_error!(
                        "Failed to read lofty tags: path={path:?} ({e:?})"
                    );
                    e
                })?;

                let tag = match tag {
                    Some(Err(err)) if extension != "MP3" => return Err(ScanError::Tag(err)),
                    tag => tag.and_then(Result::ok),
                };
                let duration = track_duration(&path, tag.as_deref(), &moosicbox_lofty_tag);

                let path_artist = path.clone().parent().unwrap().parent().unwrap().to_owned();
                let artist_dir_name = path_artist
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string();
                let path_album = path.clone().parent().unwrap().to_owned();
                let album_dir_name = path_album
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string();

                let track_filestem = path.file_stem().unwrap().to_str().unwrap().to_string();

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
                let number = i32::from(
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

                log::debug!("====== {} ======", path.clone().to_str().unwrap());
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

                Ok::<_, ScanError>((
                    path.clone(),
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
                Some(path_album.to_str().unwrap()),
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
            if let Some(cover) = search_for_cover(
                path_album.clone(),
                "cover",
                Some(save_path.join("album.jpg")),
                tag,
            )
            .await?
            {
                let cover = Some(cover.to_str().unwrap().to_string());

                log::debug!(
                    "Found album artwork for {}: {:?}",
                    path_album.to_str().unwrap(),
                    cover
                );

                album.cover = cover;
            }
        }

        if artist.cover.is_none() && !artist.searched_cover {
            artist.searched_cover = true;
            if let Some(cover) = search_for_cover(
                path_album.clone(),
                "artist",
                Some(save_path.join("artist.jpg")),
                None,
            )
            .await?
            {
                let cover = Some(cover.to_str().unwrap().to_string());

                log::debug!(
                    "Found artist cover for {}: {:?}",
                    path_album.to_str().unwrap(),
                    cover
                );

                artist.cover = cover;
            }
        }

        drop(artist);

        let _ = album
            .add_track(
                &Some(path.to_str().unwrap()),
                u32::try_from(number).unwrap(),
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

        Ok(())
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
        if let Some(album) = album
            && let Some(path_str) = path.to_str()
        {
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

            output_album.write().await.cover = Some(path_str.to_string());

            return Ok(());
        }

        unimplemented!("scan album cover without Album info");
        // search in current directory for audio files
        // search in db for the file path?
        // if not then scan tag data
        // use album/artist to determine artist/album and if should be created or not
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
        if let Some(artist) = artist
            && let Some(path_str) = path.to_str()
        {
            let output_artist = output
                .write()
                .await
                .add_artist(&artist.title, &None, ApiSource::library())
                .await;

            output_artist.write().await.cover = Some(path_str.to_string());

            return Ok(());
        }

        unimplemented!("scan artist cover without Artist info");
    })
}

static MUSIC_FILE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r".+\.(flac|m4a|mp3|opus)").unwrap());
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
                if MUSIC_FILE_PATTERN.is_match(&entry.file_name().to_string_lossy()) {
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

/// What a scan found in a folder and the folders in it.
#[derive(Default)]
pub struct Listing {
    /// The music files found.
    pub items: Vec<ScanItem>,
    /// The folders that are there but couldn't be read, so what's in them
    /// is unknown.
    pub unreadable: Vec<PathBuf>,
}

impl Listing {
    fn extend(&mut self, other: Self) {
        self.items.extend(other.items);
        self.unreadable.extend(other.unreadable);
    }

    /// The paths of the music files found.
    pub fn track_paths(&self) -> impl Iterator<Item = &Path> {
        self.items.iter().filter_map(|item| match item {
            ScanItem::Track { path, .. } => Some(path.as_path()),
            ScanItem::AlbumCover { .. } | ScanItem::ArtistCover { .. } => None,
        })
    }
}

#[async_recursion]
async fn process_dir_entry(
    p: DirEntry,
    token: CancellationToken,
    scanner: Scanner,
    excluded: Arc<BTreeSet<PathBuf>>,
) -> Result<Listing, ScanError> {
    let metadata = p.metadata().await?;

    if metadata.is_dir() {
        Ok(scan_dir(p.path(), token.clone(), scanner.clone(), excluded).await?)
    } else if metadata.is_file()
        && MUSIC_FILE_PATTERN.is_match(p.path().file_name().unwrap().to_str().unwrap())
        && !excluded.contains(&p.path())
    {
        scanner.increase_total(1).await;
        Ok(Listing {
            items: vec![ScanItem::Track {
                path: p.path(),
                metadata,
                track: None,
            }],
            unreadable: vec![],
        })
    } else {
        Ok(Listing::default())
    }
}

/// Lists the music files in the folder at `path` and the folders in it,
/// leaving out the files `excluded`. A folder that isn't there has nothing in
/// it, and one that can't be read is listed as unreadable.
async fn scan_dir(
    path: PathBuf,
    token: CancellationToken,
    scanner: Scanner,
    excluded: Arc<BTreeSet<PathBuf>>,
) -> Result<Listing, ScanError> {
    let mut dir = match fs::read_dir(&path).await {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Listing::default()),
        Err(e) => {
            log::warn!("Couldn't read the folder {}: {e}", path.display());
            return Ok(Listing {
                items: vec![],
                unreadable: vec![path],
            });
        }
    };

    let mut entries = vec![];

    while let Some(entry) = dir.next_entry().await? {
        entries.push(entry);
    }

    // Sort entries for deterministic processing
    entries.sort_by_key(tokio::fs::DirEntry::file_name);

    let mut listing = Listing::default();

    for entry in entries {
        listing.extend(
            process_dir_entry(entry, token.clone(), scanner.clone(), excluded.clone()).await?,
        );
    }

    Ok(listing)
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
    fn test_music_file_pattern_matches_valid_extensions() {
        assert!(MUSIC_FILE_PATTERN.is_match("song.flac"));
        assert!(MUSIC_FILE_PATTERN.is_match("track.m4a"));
        assert!(MUSIC_FILE_PATTERN.is_match("music.mp3"));
        assert!(MUSIC_FILE_PATTERN.is_match("audio.opus"));
    }

    #[test_log::test]
    fn test_music_file_pattern_rejects_invalid_extensions() {
        assert!(!MUSIC_FILE_PATTERN.is_match("image.jpg"));
        assert!(!MUSIC_FILE_PATTERN.is_match("document.pdf"));
        assert!(!MUSIC_FILE_PATTERN.is_match("video.mp4"));
        assert!(!MUSIC_FILE_PATTERN.is_match("cover.png"));
    }

    #[test_log::test]
    fn test_music_file_pattern_requires_filename_before_extension() {
        // Pattern is ".+\." so requires at least one char before extension
        assert!(!MUSIC_FILE_PATTERN.is_match(".flac"));
        assert!(MUSIC_FILE_PATTERN.is_match("a.flac"));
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
