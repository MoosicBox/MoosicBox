//! Tracks whose files are gone.
//!
//! When a local scan doesn't find a track's file any more, the track is
//! marked missing rather than deleted: it stays in the library, so likes,
//! playlists and play history keep it, but it's left out of the library's
//! listings, search and album and artist playback. Albums all of whose
//! tracks are missing drop out with them, as do artists all of whose albums
//! are. If a later scan finds the file again, the track is back.
//!
//! A scan only marks tracks missing when it can tell their files are gone.
//! When the scan path itself can't be reached, or is empty, as when the
//! drive it's on is unplugged or a network share isn't mounted, its tracks
//! are left as they are. Tracks in a folder that's there but can't be read
//! are left as they are too.
//!
//! Tracks missing for longer than [`purge_after_days`] are purged: deleted
//! from the library, with the albums and artists they leave empty.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use moosicbox_library::db::{self as library_db, RemovedItems};
use moosicbox_music_models::TrackApiSource;
use switchy_database::profiles::LibraryDatabase;
use tokio::fs;

use crate::{
    db::get_scan_locations_for_origin,
    local::{Listing, ScanError},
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
}

/// Compares the library's local tracks in `directory` with the music files a
/// scan of it found in `listing`.
///
/// Tracks whose files weren't found are marked missing, and missing ones
/// whose files were are found again.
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
    let roots = get_scan_locations_for_origin(db, TrackApiSource::Local)
        .await?
        .into_iter()
        .filter_map(|location| location.path.map(PathBuf::from))
        .collect::<Vec<_>>();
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
    for track in library_db::get_local_track_files(db).await? {
        let path = Path::new(&track.file);
        if !path.starts_with(directory) {
            continue;
        }
        let there = found.contains(path);
        if there && track.missing {
            changes.back.push(track.id);
        } else if !there
            && !track.missing
            && reachable
            && !listing.unreadable.iter().any(|x| path.starts_with(x))
        {
            changes.gone.push(track.id);
        }
    }

    let updated = library_db::set_tracks_missing(db, &changes.back, false).await?
        + library_db::set_tracks_missing(db, &changes.gone, true).await?;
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

/// The scan path among `roots` that holds `directory`, or `directory` itself
/// when none does.
fn scan_root<'a>(roots: &'a [PathBuf], directory: &'a Path) -> &'a Path {
    roots
        .iter()
        .filter(|root| directory.starts_with(root))
        .max_by_key(|root| root.components().count())
        .map_or(directory, PathBuf::as_path)
}

/// Whether the scan path `root` can be read and has anything in it. An
/// unplugged drive or unmounted share is either not there or an empty
/// folder.
async fn is_reachable(root: &Path) -> bool {
    match fs::read_dir(root).await {
        Ok(mut entries) => matches!(entries.next_entry().await, Ok(Some(_))),
        Err(_) => false,
    }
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
