//! Syncing a signed-in account's library into the `MoosicBox` library.
//!
//! [`YoutubeVideoApi::sync_account`] reads the account's subscriptions,
//! liked videos, and playlists (made or saved) through `InnerTube` and runs
//! the library's flows with the provider's [`Catalog`] as the source:
//!
//! * Subscriptions become saved library channels, liked videos saved library
//!   videos (with their channels), and playlists library video playlists
//!   (with their videos, in order). The liked videos list (`LL`) is synced as
//!   liked videos, not as a playlist.
//! * What a sync brought in is remembered by `YouTube` id
//!   (`youtube_synced_items`). The next sync adds only what is new, brings
//!   the playlists it brought in up to date with the account (their videos
//!   and details), and removes from the library what it brought in that the
//!   account no longer has. Items the user added or removed in `MoosicBox`
//!   are left as they are: a synced item the user removed isn't added again.
//! * An item that fails is logged and counted, and the rest go on; a failed
//!   add is retried by the next sync.
//!
//! One sync runs at a time per profile (the routes' and the background's).
//! [`YoutubeVideoApi::start_periodic_sync`] syncs in the background every
//! `sync_interval` (counted from the last sync, which survives restarts)
//! while the profile is signed in.

use std::{
    collections::BTreeSet,
    sync::{PoisonError, Weak},
    time::{Duration, UNIX_EPOCH},
};

use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_library::{
    db::video::{self as library_db, VideoItemKind},
    video::{self as library, LibraryVideoError},
};
use moosicbox_music_models::id::Id;
use moosicbox_youtube_models::{
    innertube::{YtChannel, YtPlaylist, YtVideo},
    sync::{SyncCounts, SyncKind, SyncReport, SyncStatus},
};
use switchy_database::DatabaseError;
use thiserror::Error;

use super::{Inner, YoutubeVideoApi, library::Catalog};
use crate::{
    API_SOURCE,
    auth::YoutubeAuthError,
    db::{
        GetYoutubeConfigError, get_youtube_synced_ids, save_youtube_last_synced,
        set_youtube_synced_ids,
    },
    innertube::{InnerTubeError, convert},
};

/// How long the background sync waits before looking again while it has
/// nothing to do (no interval, not signed in) or after a failed sync.
pub const SYNC_RECHECK: Duration = Duration::from_mins(5);

/// How many items one window of an account list asks for.
const SYNC_PAGE_SIZE: u32 = 100;

/// Account playlists that aren't synced as playlists: the liked videos
/// (`LL`), which sync as liked videos.
pub const UNSYNCED_PLAYLISTS: [&str; 1] = ["LL"];

/// Why an account sync failed.
#[derive(Debug, Error)]
pub enum SyncError {
    /// Requests don't sign in to an account (anonymous, or cookies that
    /// don't sign in)
    #[error("Syncing needs a signed-in YouTube account")]
    NotSignedIn,
    /// The sign-in or the settings couldn't be read
    #[error(transparent)]
    Auth(#[from] YoutubeAuthError),
    /// Reading an account list failed
    #[error(transparent)]
    InnerTube(#[from] InnerTubeError),
    /// Reading what the last sync saw failed
    #[error(transparent)]
    Read(#[from] GetYoutubeConfigError),
    /// Saving what this sync saw failed
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// Reading the library failed
    #[error(transparent)]
    Library(DatabaseFetchError),
}

/// How long until a sync every `interval` is due at `now`.
///
/// It is due `interval` after `last_synced` (both in seconds since the Unix
/// epoch), or right away when there has been none. A last sync in the future
/// (the clock went back) counts as now.
#[must_use]
pub fn sync_due_in(interval: Duration, last_synced: Option<u64>, now: u64) -> Duration {
    last_synced.map_or(Duration::ZERO, |last| {
        interval.saturating_sub(Duration::from_secs(now.saturating_sub(last)))
    })
}

fn unix_now() -> u64 {
    switchy_time::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// One item of an account list: its `YouTube` id and what the library flow
/// is given for it.
trait Synced: Sized + Send + Sync {
    const KIND: SyncKind;

    fn youtube_id(&self) -> &str;

    /// `catalog`, answering lookups of `items` without fetching them.
    fn known<'a>(catalog: Catalog<'a>, items: &[Self]) -> Catalog<'a>;
}

impl Synced for YtVideo {
    const KIND: SyncKind = SyncKind::Video;

    fn youtube_id(&self) -> &str {
        &self.id
    }

    fn known<'a>(catalog: Catalog<'a>, items: &[Self]) -> Catalog<'a> {
        catalog.with_videos(items.iter().map(convert::video))
    }
}

impl Synced for YtChannel {
    const KIND: SyncKind = SyncKind::Channel;

    fn youtube_id(&self) -> &str {
        &self.id
    }

    fn known<'a>(catalog: Catalog<'a>, items: &[Self]) -> Catalog<'a> {
        catalog.with_channels(items.iter().map(convert::channel))
    }
}

impl Synced for YtPlaylist {
    const KIND: SyncKind = SyncKind::VideoPlaylist;

    fn youtube_id(&self) -> &str {
        &self.id
    }

    fn known<'a>(catalog: Catalog<'a>, items: &[Self]) -> Catalog<'a> {
        catalog.with_playlists(items.iter().map(convert::playlist))
    }
}

/// The background sync's task, aborted when dropped.
pub(crate) struct PeriodicSync {
    task: switchy_async::task::JoinHandle<()>,
}

impl Drop for PeriodicSync {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn id(id: &str) -> Id {
    Id::String(id.to_string())
}

/// Whether a library flow failed because the item isn't in the library
/// (the user removed it already).
const fn not_in_library(error: &LibraryVideoError) -> bool {
    matches!(error, LibraryVideoError::NotInLibrary { .. })
}

impl YoutubeVideoApi {
    /// Whether requests sign in to an account now.
    ///
    /// # Errors
    ///
    /// * If the credentials can't be read
    pub async fn is_signed_in(&self) -> Result<bool, YoutubeAuthError> {
        Ok(self
            .inner
            .auth
            .innertube_credentials()
            .await?
            .is_signed_in())
    }

    /// Whether the account is signed in, how often it syncs in the
    /// background, and when it last synced.
    ///
    /// # Errors
    ///
    /// * If the settings or the credentials can't be read
    pub async fn sync_status(&self) -> Result<SyncStatus, SyncError> {
        let config = self.inner.auth.config().await?;
        let stored = self.inner.auth.stored().await?;
        Ok(SyncStatus {
            signed_in: self.is_signed_in().await?,
            interval_secs: config.sync_interval.map(|x| x.as_secs()),
            last_synced_at: stored.last_synced_at,
        })
    }

    /// Syncs the signed-in account's subscriptions, liked videos, and
    /// playlists into the library (see the [module docs](self)). Waits for a
    /// sync already running for the profile.
    ///
    /// # Errors
    ///
    /// * [`SyncError::NotSignedIn`] if requests don't sign in to an account
    /// * If an account list can't be read (`YouTube` signing the request out
    ///   is [`SyncError::InnerTube`] with `NotSignedIn`); what was synced
    ///   before it stays
    /// * If what the sync saw can't be read or saved, or the library can't be
    ///   read
    pub async fn sync_account(&self) -> Result<SyncReport, SyncError> {
        let _running = self.inner.auth.sync_lock().lock().await;
        if !self.is_signed_in().await? {
            return Err(SyncError::NotSignedIn);
        }
        log::info!("Syncing the YouTube account's library");
        let client = &self.inner.client;
        // A sync reads the account's lists as they are now, not as they were
        // when they were last browsed.
        client.cursors().clear();
        let mut report = SyncReport::default();

        let channels = client
            .subscriptions_paged(0, SYNC_PAGE_SIZE)
            .await?
            .with_rest_of_items()
            .await?;
        report.channels = self.sync_kind(channels).await?;

        let videos = client
            .liked_videos_paged(0, SYNC_PAGE_SIZE)
            .await?
            .with_rest_of_items()
            .await?;
        report.videos = self.sync_kind(videos).await?;

        let playlists = client
            .user_playlists_paged(0, SYNC_PAGE_SIZE)
            .await?
            .with_rest_of_items()
            .await?
            .into_iter()
            .filter(|playlist| !UNSYNCED_PLAYLISTS.contains(&playlist.id.as_str()))
            .collect();
        report.playlists = self.sync_kind(playlists).await?;

        report.synced_at = unix_now();
        save_youtube_last_synced(self.inner.auth.db(), report.synced_at).await?;
        log::info!(
            "Synced the YouTube account: channels {:?}, videos {:?}, playlists {:?}",
            report.channels,
            report.videos,
            report.playlists
        );
        Ok(report)
    }

    /// Syncs one kind: adds what is new since the last sync, refreshes the
    /// playlists it synced before, removes what the account no longer has,
    /// and remembers what it saw.
    async fn sync_kind<T: Synced>(&self, items: Vec<T>) -> Result<SyncCounts, SyncError> {
        let kind = T::KIND;
        let db = self.inner.auth.db();
        let previous = get_youtube_synced_ids(db, kind).await?;
        let seen = items
            .iter()
            .map(|item| item.youtube_id().to_string())
            .collect::<BTreeSet<_>>();
        let mut counts = SyncCounts {
            seen: u32::try_from(seen.len()).unwrap_or(u32::MAX),
            ..SyncCounts::default()
        };
        let mut synced = BTreeSet::new();
        let catalog = T::known(Catalog::new(self), &items);

        let mut done = BTreeSet::new();
        for item in &items {
            let youtube_id = item.youtube_id();
            if !done.insert(youtube_id) {
                continue;
            }
            let item_id = id(youtube_id);
            if previous.contains(youtube_id) {
                synced.insert(youtube_id.to_string());
                if kind == SyncKind::VideoPlaylist {
                    match library::refresh_video_playlist(&catalog, db, &item_id).await {
                        Ok(_) => {}
                        // The user removed it: it stays removed.
                        Err(e) if not_in_library(&e) => {}
                        Err(e) => {
                            counts.failed += 1;
                            log::warn!(
                                "Failed to refresh the synced YouTube playlist {youtube_id}: {e}"
                            );
                        }
                    }
                }
                continue;
            }
            if self.saved_by_user(kind, &item_id).await? {
                // The user added it themselves: it's theirs, not the sync's,
                // so the account dropping it later won't remove it.
                continue;
            }
            let added = match kind {
                SyncKind::Video => library::add_video(&catalog, db, &item_id).await.map(|_| ()),
                SyncKind::Channel => library::add_channel(&catalog, db, &item_id)
                    .await
                    .map(|_| ()),
                SyncKind::VideoPlaylist => library::add_video_playlist(&catalog, db, &item_id)
                    .await
                    .map(|_| ()),
            };
            match added {
                Ok(()) => {
                    counts.added += 1;
                    synced.insert(youtube_id.to_string());
                }
                Err(e) => {
                    counts.failed += 1;
                    log::warn!("Failed to sync the YouTube {kind} {youtube_id}: {e}");
                }
            }
        }

        for youtube_id in previous.difference(&seen) {
            let item_id = id(youtube_id);
            let removed = match kind {
                SyncKind::Video => library::remove_video(&catalog, db, &item_id)
                    .await
                    .map(|_| ()),
                SyncKind::Channel => library::remove_channel(&catalog, db, &item_id)
                    .await
                    .map(|_| ()),
                SyncKind::VideoPlaylist => library::remove_video_playlist(&catalog, db, &item_id)
                    .await
                    .map(|_| ()),
            };
            match removed {
                Ok(()) => counts.removed += 1,
                Err(e) if not_in_library(&e) => {}
                Err(e) => {
                    counts.failed += 1;
                    // Kept, so the next sync tries again.
                    synced.insert(youtube_id.clone());
                    log::warn!("Failed to remove the unsynced YouTube {kind} {youtube_id}: {e}");
                }
            }
        }

        set_youtube_synced_ids(db, kind, &synced).await?;
        Ok(counts)
    }

    /// Whether the `YouTube` item `item_id` of `kind` is already saved in the
    /// library (the user added it before a sync brought it in).
    async fn saved_by_user(&self, kind: SyncKind, item_id: &Id) -> Result<bool, SyncError> {
        let db = self.inner.auth.db();
        let kind = match kind {
            SyncKind::Video => VideoItemKind::Video,
            SyncKind::Channel => VideoItemKind::Channel,
            SyncKind::VideoPlaylist => VideoItemKind::VideoPlaylist,
        };
        let Some(id) = library_db::get_video_item_id_from_source(db, kind, &API_SOURCE, item_id)
            .await
            .map_err(SyncError::Library)?
        else {
            return Ok(false);
        };
        library_db::is_video_item_saved(db, kind, id)
            .await
            .map_err(SyncError::Library)
    }

    /// When the background sync should look next, and whether a sync is due
    /// now.
    async fn periodic_wait(&self) -> (Duration, bool) {
        let config = match self.inner.auth.config().await {
            Ok(config) => config,
            Err(e) => {
                log::debug!("periodic sync: the YouTube settings can't be read: {e}");
                return (SYNC_RECHECK, false);
            }
        };
        let Some(interval) = config.sync_interval else {
            return (SYNC_RECHECK, false);
        };
        let last = match self.inner.auth.stored().await {
            Ok(stored) => stored.last_synced_at,
            Err(e) => {
                log::debug!("periodic sync: the last sync time can't be read: {e}");
                return (SYNC_RECHECK, false);
            }
        };
        let due_in = sync_due_in(interval, last, unix_now());
        if !due_in.is_zero() {
            return (due_in, false);
        }
        match self.is_signed_in().await {
            Ok(true) => (Duration::ZERO, true),
            Ok(false) => (SYNC_RECHECK, false),
            Err(e) => {
                log::debug!("periodic sync: the credentials can't be read: {e}");
                (SYNC_RECHECK, false)
            }
        }
    }

    /// Starts syncing the account in the background every `sync_interval`
    /// of the profile's settings (read each time, so changing the setting
    /// takes effect within [`SYNC_RECHECK`]), while it is signed in.
    /// Replaces a background sync already running. Needs a `switchy_async`
    /// runtime. It stops when the provider is dropped, or with
    /// [`Self::stop_periodic_sync`].
    pub fn start_periodic_sync(&self) {
        let weak = std::sync::Arc::downgrade(&self.inner);
        let sleeper = self.inner.sync_sleeper.clone();
        let task = switchy_async::task::spawn(async move {
            run_periodic_sync(weak, sleeper).await;
        });
        *self
            .inner
            .periodic_sync
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(PeriodicSync { task });
    }

    /// Stops the background sync. Returns whether one ran.
    pub fn stop_periodic_sync(&self) -> bool {
        self.inner
            .periodic_sync
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .is_some()
    }

    /// Whether a background sync runs.
    #[must_use]
    pub fn is_syncing_periodically(&self) -> bool {
        self.inner
            .periodic_sync
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|sync| !sync.task.is_finished())
    }
}

async fn run_periodic_sync(
    weak: Weak<Inner>,
    sleeper: std::sync::Arc<dyn crate::innertube::pacing::Sleeper>,
) {
    loop {
        let wait = {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let api = YoutubeVideoApi { inner };
            let (wait, due) = api.periodic_wait().await;
            if due {
                match api.sync_account().await {
                    Ok(_) => continue,
                    Err(e) => {
                        log::warn!("The periodic YouTube account sync failed: {e}");
                        SYNC_RECHECK
                    }
                }
            } else {
                wait
            }
        };
        sleeper.sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn a_sync_is_due_an_interval_after_the_last() {
        let hour = Duration::from_hours(1);
        assert_eq!(sync_due_in(hour, None, 1_000), Duration::ZERO);
        assert_eq!(sync_due_in(hour, Some(1_000), 1_000), hour, "just synced");
        assert_eq!(
            sync_due_in(hour, Some(1_000), 1_600),
            Duration::from_mins(50)
        );
        assert_eq!(sync_due_in(hour, Some(1_000), 4_600), Duration::ZERO);
        assert_eq!(sync_due_in(hour, Some(1_000), 99_999), Duration::ZERO);
        // A last sync in the future counts as now.
        assert_eq!(sync_due_in(hour, Some(5_000), 1_000), hour);
    }
}
