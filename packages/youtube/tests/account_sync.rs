//! Account sync over a fake signed-in `InnerTube`: subscriptions, liked
//! videos, and playlists brought into the library; a later sync adding only
//! what is new, refreshing synced playlists, and removing what the account
//! no longer has, but never what the user saved themselves; failures
//! counted; signing out; and the periodic sync.

#![allow(clippy::too_many_lines)]

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use common::{
    Account, CHANNEL, PLAYLIST, Setup, VIDEO, channel_renderers, innertube, playlist_lockup,
};
use moosicbox_library::video::LibraryVideoApi;
use moosicbox_music_models::id::Id;
use moosicbox_video_api::VideoApi;
use moosicbox_youtube::{
    db::{get_youtube_config, get_youtube_synced_ids},
    innertube::{InnerTubeError, pacing::Sleeper, parse},
    provider::{
        SYNC_INTERVAL_SETTING,
        sync::{SYNC_RECHECK, SyncError},
    },
};
use moosicbox_youtube_models::sync::{SyncCounts, SyncKind};
use pretty_assertions::assert_eq;
use switchy_async::sync::Notify;

fn sid(id: &str) -> Id {
    Id::String(id.to_string())
}

/// The liked videos (the playlist fixture's videos, both pages).
fn liked_ids() -> Vec<String> {
    parse::playlist(&innertube("browse_playlist"), "LL")
        .unwrap()
        .page
        .items
        .into_iter()
        .chain(parse::video_continuation(&innertube("browse_playlist_continuation")).items)
        .map(|x| x.id)
        .collect()
}

fn subscription_ids() -> Vec<String> {
    parse::search(&innertube("search_channels"))
        .unwrap()
        .page
        .items
        .into_iter()
        .map(|x| x.id().to_string())
        .collect()
}

async fn synced(setup: &Setup, kind: SyncKind) -> BTreeSet<String> {
    get_youtube_synced_ids(&setup.db, kind).await.unwrap()
}

async fn titles<T>(
    page: moosicbox_paging::PagingResult<T, moosicbox_video_api::Error>,
    title: fn(&T) -> String,
) -> Vec<String>
where
    T: Send + 'static,
{
    page.unwrap()
        .with_rest_of_items_in_batches()
        .await
        .unwrap()
        .iter()
        .map(title)
        .collect()
}

#[test_log::test(switchy_async::test)]
async fn an_anonymous_profile_has_nothing_to_sync() {
    let setup = Setup::new().await;
    assert!(matches!(
        setup.api.sync_account().await,
        Err(SyncError::NotSignedIn)
    ));
    let status = setup.api.sync_status().await.unwrap();
    assert!(!status.signed_in);
    assert_eq!(status.interval_secs, None);
    assert_eq!(status.last_synced_at, None);
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());
}

#[test_log::test(switchy_async::test)]
async fn the_account_library_syncs_into_the_library() {
    let setup = Setup::new().await;
    setup.sign_in().await;
    let library = LibraryVideoApi::new(setup.db.clone());

    let report = setup.api.sync_account().await.unwrap();

    // Every subscription, as saved channels with their feed metadata.
    let subscriptions = subscription_ids();
    assert_eq!(
        report.channels,
        SyncCounts {
            seen: 20,
            added: 20,
            removed: 0,
            failed: 0,
        }
    );
    assert_eq!(
        synced(&setup, SyncKind::Channel).await,
        subscriptions.iter().cloned().collect()
    );
    let channels = setup
        .api
        .channels(None, None)
        .await
        .unwrap()
        .with_rest_of_items_in_batches()
        .await
        .unwrap();
    assert_eq!(channels.len(), 20);
    assert!(
        channels
            .iter()
            .any(|x| x.id == sid(CHANNEL) && x.title == "Blender")
    );

    // Every liked video, saved.
    let liked = liked_ids();
    assert_eq!(report.videos.seen as usize, liked.len());
    assert_eq!(report.videos.added as usize, liked.len());
    assert_eq!(report.videos.failed, 0);
    let videos = titles(setup.api.videos(None, None, None).await, |x| {
        x.id.to_string()
    })
    .await;
    assert_eq!(
        videos.into_iter().collect::<BTreeSet<_>>(),
        liked.iter().cloned().collect()
    );

    // The playlists: the fixture's is added with its videos, the liked
    // list isn't a playlist, and one YouTube no longer has fails.
    assert_eq!(
        report.playlists,
        SyncCounts {
            seen: 2,
            added: 1,
            removed: 0,
            failed: 1,
        }
    );
    assert_eq!(
        synced(&setup, SyncKind::VideoPlaylist).await,
        BTreeSet::from([PLAYLIST.to_string()])
    );
    let playlists = setup
        .api
        .video_playlists(None, None)
        .await
        .unwrap()
        .page
        .into_items();
    assert_eq!(playlists.len(), 1);
    assert_eq!(playlists[0].id, sid(PLAYLIST));

    // When it finished.
    assert!(report.synced_at > 0);
    let status = setup.api.sync_status().await.unwrap();
    assert!(status.signed_in);
    assert_eq!(status.last_synced_at, Some(report.synced_at));
    assert_eq!(
        get_youtube_config(&setup.db, None)
            .await
            .unwrap()
            .unwrap()
            .last_synced_at,
        Some(report.synced_at)
    );

    // The library's own API lists the same.
    assert_eq!(
        library
            .channels(None, None)
            .await
            .unwrap()
            .with_rest_of_items_in_batches()
            .await
            .unwrap()
            .len(),
        20
    );
}

#[test_log::test(switchy_async::test)]
async fn later_syncs_add_what_is_new_and_remove_what_the_account_dropped() {
    let setup = Setup::new().await;
    setup.sign_in().await;
    setup.api.sync_account().await.unwrap();
    let liked = liked_ids();

    // The user removes a synced subscription in MoosicBox, and adds a
    // channel of their own.
    let subscriptions = subscription_ids();
    setup
        .api
        .remove_channel(&sid(&subscriptions[1]))
        .await
        .unwrap();

    // The account drops all but the first three subscriptions, unlikes
    // everything, and drops the fixture playlist for another one.
    {
        let mut account = setup.innertube.account.lock().unwrap();
        *account = Account {
            subscriptions: channel_renderers().into_iter().take(3).collect(),
            likes: false,
            playlists: vec![playlist_lockup("PLother000000000000000000000000000")],
        };
    }

    let report = setup.api.sync_account().await.unwrap();
    assert_eq!(
        report.channels,
        SyncCounts {
            seen: 3,
            added: 0,
            removed: 17,
            failed: 0,
        },
        "the user's removal isn't undone or counted again"
    );
    assert_eq!(
        synced(&setup, SyncKind::Channel).await,
        subscriptions.iter().take(3).cloned().collect()
    );
    let channels = titles(setup.api.channels(None, None).await, |x| x.id.to_string()).await;
    assert_eq!(
        channels.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([subscriptions[0].clone(), subscriptions[2].clone()])
    );

    assert_eq!(
        report.videos,
        SyncCounts {
            seen: 0,
            added: 0,
            removed: u32::try_from(liked.len()).unwrap(),
            failed: 0,
        }
    );
    assert_eq!(
        setup.api.videos(None, None, None).await.unwrap().total(),
        Some(0)
    );
    assert!(synced(&setup, SyncKind::Video).await.is_empty());

    assert_eq!(
        report.playlists,
        SyncCounts {
            seen: 1,
            added: 0,
            removed: 1,
            failed: 1,
        }
    );
    assert_eq!(
        setup.api.video_playlists(None, None).await.unwrap().total(),
        Some(0)
    );
    assert_eq!(setup.count("video_playlist_items").await, 0);
    // What failed to add isn't remembered, so the next sync tries again.
    assert!(synced(&setup, SyncKind::VideoPlaylist).await.is_empty());
}

#[test_log::test(switchy_async::test)]
async fn what_the_user_saved_before_a_sync_stays_when_the_account_drops_it() {
    let setup = Setup::new().await;
    setup.sign_in().await;

    // The user subscribes in MoosicBox to a channel the account follows too.
    setup.api.add_channel(&sid(CHANNEL)).await.unwrap();

    let report = setup.api.sync_account().await.unwrap();
    assert_eq!(report.channels.seen, 20);
    assert_eq!(report.channels.added, 19, "the user's own isn't the sync's");
    assert!(!synced(&setup, SyncKind::Channel).await.contains(CHANNEL));

    // The account unsubscribes from everything.
    {
        let mut account = setup.innertube.account.lock().unwrap();
        account.subscriptions = vec![];
    }
    let report = setup.api.sync_account().await.unwrap();
    assert_eq!(
        report.channels,
        SyncCounts {
            seen: 0,
            added: 0,
            removed: 19,
            failed: 0,
        }
    );
    let channels = titles(setup.api.channels(None, None).await, |x| x.id.to_string()).await;
    assert_eq!(channels, vec![CHANNEL.to_string()]);
}

#[test_log::test(switchy_async::test)]
async fn synced_playlists_are_refreshed_and_kept_ones_left_alone() {
    let setup = Setup::new().await;
    setup.sign_in().await;
    setup.api.sync_account().await.unwrap();
    let before = setup.count("video_playlist_items").await;
    assert!(before > 0);

    setup.innertube.clear();
    let report = setup.api.sync_account().await.unwrap();
    assert_eq!(report.channels.added, 0);
    assert_eq!(report.videos.added, 0);
    assert_eq!(report.playlists.added, 0);
    assert_eq!(report.playlists.removed, 0);
    // The synced playlist was read again (refreshed); its items are the same.
    assert!(
        setup
            .innertube
            .calls()
            .contains(&format!("browse:VL{PLAYLIST}")),
        "{:?}",
        setup.innertube.calls()
    );
    assert_eq!(setup.count("video_playlist_items").await, before);

    // A synced playlist the user removed stays removed.
    setup
        .api
        .remove_video_playlist(&sid(PLAYLIST))
        .await
        .unwrap();
    let report = setup.api.sync_account().await.unwrap();
    assert_eq!(report.playlists.added, 0);
    assert_eq!(report.playlists.failed, 1, "only the missing playlist");
    assert_eq!(
        setup.api.video_playlists(None, None).await.unwrap().total(),
        Some(0)
    );
}

#[test_log::test(switchy_async::test)]
async fn a_failing_account_list_fails_the_sync_and_keeps_what_was_synced() {
    let setup = Setup::new().await;
    setup.sign_in().await;
    setup.api.sync_account().await.unwrap();
    let channels = synced(&setup, SyncKind::Channel).await;

    setup
        .innertube
        .failing
        .lock()
        .unwrap()
        .insert("browse".into(), 401);
    assert!(matches!(
        setup.api.sync_account().await,
        Err(SyncError::InnerTube(InnerTubeError::NotSignedIn))
    ));
    assert_eq!(synced(&setup, SyncKind::Channel).await, channels);
    assert_eq!(
        setup.api.channels(None, None).await.unwrap().total(),
        Some(20)
    );
}

#[test_log::test(switchy_async::test)]
async fn signing_out_keeps_the_library_and_forgets_what_was_synced() {
    let setup = Setup::new().await;
    setup.sign_in().await;
    setup.api.sync_account().await.unwrap();

    setup.auth.logout().await.unwrap();
    for kind in SyncKind::ALL {
        assert!(synced(&setup, kind).await.is_empty(), "{kind}");
    }
    assert_eq!(
        setup.api.channels(None, None).await.unwrap().total(),
        Some(20)
    );
    assert!(matches!(
        setup.api.sync_account().await,
        Err(SyncError::NotSignedIn)
    ));

    // Another account's sync doesn't take the first one's items out.
    setup.sign_in().await;
    setup.innertube.account.lock().unwrap().subscriptions = vec![];
    let report = setup.api.sync_account().await.unwrap();
    assert_eq!(report.channels.removed, 0);
    assert_eq!(
        setup.api.channels(None, None).await.unwrap().total(),
        Some(20)
    );
    assert!(setup.api.video(&sid(VIDEO)).await.unwrap().is_some());
}

/// Records each wait, then holds the background sync until released.
#[derive(Default)]
struct GatedSleeper {
    waits: Mutex<Vec<Duration>>,
    waited: Notify,
    release: Notify,
}

#[async_trait]
impl Sleeper for GatedSleeper {
    async fn sleep(&self, duration: Duration) {
        self.waits.lock().unwrap().push(duration);
        self.waited.notify_one();
        self.release.notified().await;
    }
}

#[test_log::test(switchy_async::test)]
async fn the_periodic_sync_runs_every_interval_while_signed_in() {
    let sleeper = Arc::new(GatedSleeper::default());
    let setup = Setup::with_sync_sleeper(sleeper.clone()).await;

    // Without an interval it only looks again later.
    setup.api.start_periodic_sync();
    assert!(setup.api.is_syncing_periodically());
    sleeper.waited.notified().await;
    assert_eq!(*sleeper.waits.lock().unwrap(), [SYNC_RECHECK]);

    // With one, but signed out: still nothing to do.
    setup
        .api
        .set_settings(BTreeMap::from([(
            SYNC_INTERVAL_SETTING.to_string(),
            "3600".to_string(),
        )]))
        .await
        .unwrap();
    sleeper.release.notify_one();
    sleeper.waited.notified().await;
    assert_eq!(*sleeper.waits.lock().unwrap(), [SYNC_RECHECK, SYNC_RECHECK]);
    assert_eq!(setup.api.sync_status().await.unwrap().last_synced_at, None);

    // Signed in, the first sync is due right away, then the next an
    // interval after it.
    setup.sign_in().await;
    sleeper.release.notify_one();
    sleeper.waited.notified().await;
    assert_eq!(
        *sleeper.waits.lock().unwrap(),
        [SYNC_RECHECK, SYNC_RECHECK, Duration::from_hours(1)]
    );
    let status = setup.api.sync_status().await.unwrap();
    assert!(status.last_synced_at.is_some());
    assert_eq!(status.interval_secs, Some(3600));
    assert_eq!(
        setup.api.channels(None, None).await.unwrap().total(),
        Some(20)
    );

    assert!(setup.api.stop_periodic_sync());
    assert!(!setup.api.is_syncing_periodically());
    assert!(!setup.api.stop_periodic_sync());
}
