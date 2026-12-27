//! Keeps a queue that plays a channel's tab going: as it nears its end, the
//! tab's next videos are added to it.
//!
//! Playing a channel ([`moosicbox_app_native_ui::Action::PlayChannel`])
//! queues its tab's first page and follows the session ([`start`]). Each
//! time the session moves, [`follow`] checks whether few of the queued
//! videos are left to play: then it loads the tab's next page (shuffled,
//! when the channel was shuffled) and adds it to the queue, once per page.
//! It stops when the tab has no more, or when the queue no longer ends with
//! the last video it added (the queue was replaced or added to).

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex, PoisonError},
};

use moosicbox_app_native_ui::{Action, ActionVideos};
use moosicbox_media_models::{MediaRef, Playable};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_session_models::ApiSession;
use moosicbox_video_models::{ChannelSort, ChannelTab, api::ApiVideo};
use switchy::random::seq::SliceRandom as _;

use crate::request::Request;

/// How many videos of a channel's tab a play or each extension loads.
pub const CHANNEL_QUEUE_PAGE: u32 = 50;

/// How few videos may be left after the current one before the next page
/// is loaded.
pub const LOW_WATER: usize = 5;

/// A channel's tab, as a queue plays it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelList {
    /// The channel.
    pub channel_id: Id,
    /// Its source.
    pub api_source: ApiSource,
    /// The tab.
    pub tab: ChannelTab,
    /// How it's sorted (its own order when `None`).
    pub sort: Option<ChannelSort>,
    /// Whether each page is shuffled.
    pub shuffle: bool,
}

/// A session's queue playing a channel's list.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Following {
    list: ChannelList,
    /// Where the next page starts.
    next_offset: u32,
    /// The last video added: while the queue ends with it, it's the list's.
    last_video: MediaRef,
    /// Whether the next page is being loaded.
    loading: bool,
}

/// The channel list each session's queue plays, by session.
static FOLLOWING: LazyLock<Mutex<BTreeMap<u64, Following>>> = LazyLock::new(Mutex::default);

fn following() -> std::sync::MutexGuard<'static, BTreeMap<u64, Following>> {
    FOLLOWING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The videos of `list` to queue: the page as it comes, or shuffled.
#[must_use]
pub fn arranged(list: &ChannelList, mut videos: Vec<ApiVideo>) -> Vec<ApiVideo> {
    if list.shuffle {
        videos.shuffle(&mut switchy::random::rng());
    }
    videos
}

/// Follows `session_id`'s queue, which now plays `list`'s first `loaded`
/// videos ending with `last_video`, while the list `has_more`. Without more,
/// it's no longer followed.
pub fn start(
    session_id: u64,
    list: ChannelList,
    loaded: u32,
    last_video: MediaRef,
    has_more: bool,
) {
    let mut following = following();
    if has_more {
        following.insert(
            session_id,
            Following {
                list,
                next_offset: loaded,
                last_video,
                loading: false,
            },
        );
    } else {
        following.remove(&session_id);
    }
}

/// Whether `session` is close enough to its queue's end to load more: few
/// videos are left after the current one.
#[must_use]
pub fn nearly_done(session: &ApiSession) -> bool {
    let Some(position) = session.position else {
        return false;
    };
    let left = session
        .playlist
        .items
        .len()
        .saturating_sub(usize::from(position) + 1);
    left <= LOW_WATER
}

/// Claims loading `session`'s next page: answers its list and where the
/// page starts when its queue plays a channel's list, is nearly done, and
/// no page is being loaded. A queue that no longer ends with the list's
/// last video is forgotten.
fn claim(session: &ApiSession) -> Option<(ChannelList, u32)> {
    let mut following = following();
    let entry = following.get_mut(&session.session_id)?;
    let ends_with_list = session
        .playlist
        .items
        .last()
        .is_some_and(|item| item.media_ref() == entry.last_video);
    if !ends_with_list {
        log::debug!(
            "channel_queue: session {}'s queue changed; no longer following {:?}",
            session.session_id,
            entry.list
        );
        following.remove(&session.session_id);
        drop(following);
        return None;
    }
    if entry.loading || !nearly_done(session) {
        return None;
    }
    entry.loading = true;
    let claimed = (entry.list.clone(), entry.next_offset);
    drop(following);
    Some(claimed)
}

/// Records that `session_id`'s next page was added: `count` videos, the
/// last `last_video`, with more after them while `has_more`. A failed page
/// (`None`) is tried again on the next update.
fn loaded(session_id: u64, page: Option<(u32, MediaRef, bool)>) {
    let mut following = following();
    match page {
        Some((_, _, false)) => {
            following.remove(&session_id);
        }
        Some((count, last_video, true)) => {
            if let Some(entry) = following.get_mut(&session_id) {
                entry.next_offset = entry.next_offset.saturating_add(count);
                entry.last_video = last_video;
                entry.loading = false;
            }
        }
        None => {
            if let Some(entry) = following.get_mut(&session_id) {
                entry.loading = false;
            }
        }
    }
    drop(following);
}

/// The channel list `session_id`'s queue plays, if any.
#[must_use]
pub fn followed(session_id: u64) -> Option<ChannelList> {
    following().get(&session_id).map(|x| x.list.clone())
}

/// The next page of the channel's tab `session`'s queue plays, when it's
/// nearly done ([`claim`]).
///
/// It's loaded from the server and arranged as the list is
/// ([`arranged`]). Each page is answered once; `None` when there's none to
/// add (yet).
pub async fn next_videos(session: &ApiSession) -> Option<Vec<ApiVideo>> {
    let (list, offset) = claim(session)?;
    let page = crate::videos::fetch_channel_tab_videos(
        &list.api_source,
        &list.channel_id,
        list.tab,
        list.sort,
        offset,
        CHANNEL_QUEUE_PAGE,
    )
    .await
    .map_err(|e| log::warn!("channel_queue: couldn't load {list:?} from {offset}: {e:?}"));
    let Ok((videos, has_more)) = page else {
        loaded(session.session_id, None);
        return None;
    };
    let count = u32::try_from(videos.len()).unwrap_or(u32::MAX);
    let videos = arranged(&list, videos);
    let Some(last_video) = videos.last().map(Playable::media_ref) else {
        log::debug!("channel_queue: {list:?} has no more videos from {offset}");
        following().remove(&session.session_id);
        return None;
    };
    log::info!("channel_queue: {count} more videos of {list:?} from {offset}");
    loaded(session.session_id, Some((count, last_video, has_more)));
    Some(videos)
}

/// Adds the next page of the channel's tab `session`'s queue plays to it
/// when it's nearly done ([`next_videos`]), after the rest.
pub async fn follow(session: &ApiSession) {
    let request = Request::for_session(session.session_id).await;
    let Some(videos) = next_videos(session).await else {
        return;
    };
    let queue = Action::QueueVideos {
        videos: ActionVideos::of(&videos),
        next: false,
    };
    if let Err(e) = crate::actions::run_action(queue, None, &request).await {
        log::warn!("channel_queue: couldn't queue the next videos: {e:?}");
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_media_models::ApiMediaItem;
    use moosicbox_session_models::ApiSessionPlaylist;

    use super::*;

    fn video(id: &str) -> ApiVideo {
        ApiVideo {
            video_id: Id::String(id.into()),
            title: id.into(),
            api_source: ApiSource::library(),
            ..ApiVideo::default()
        }
    }

    fn list(shuffle: bool) -> ChannelList {
        ChannelList {
            channel_id: Id::String("UC1".into()),
            api_source: ApiSource::library(),
            tab: ChannelTab::Videos,
            sort: Some(ChannelSort::Popular),
            shuffle,
        }
    }

    fn session(session_id: u64, ids: &[String], position: u16) -> ApiSession {
        ApiSession {
            session_id,
            position: Some(position),
            playlist: ApiSessionPlaylist {
                session_playlist_id: 1,
                items: ids.iter().map(|id| ApiMediaItem::from(video(id))).collect(),
            },
            ..ApiSession::default()
        }
    }

    fn ids(count: usize) -> Vec<String> {
        (0..count).map(|n| format!("v{n}")).collect()
    }

    fn last(ids: &[String]) -> MediaRef {
        video(ids.last().unwrap()).media_ref()
    }

    #[test]
    fn a_queue_is_nearly_done_with_few_videos_left() {
        let queue = ids(10);
        assert!(!nearly_done(&session(1, &queue, 0)));
        assert!(!nearly_done(&session(1, &queue, 3)), "6 left");
        assert!(nearly_done(&session(1, &queue, 4)), "5 left");
        assert!(nearly_done(&session(1, &queue, 9)), "the last");
        let nowhere = ApiSession {
            position: None,
            ..session(1, &queue, 0)
        };
        assert!(!nearly_done(&nowhere));
    }

    #[test]
    fn the_next_page_is_claimed_once_when_nearly_done() {
        let queue = ids(10);
        start(201, list(false), 10, last(&queue), true);
        assert_eq!(followed(201), Some(list(false)));

        assert_eq!(claim(&session(201, &queue, 2)), None, "not yet");
        assert_eq!(
            claim(&session(201, &queue, 5)),
            Some((list(false), 10)),
            "nearly done"
        );
        assert_eq!(claim(&session(201, &queue, 6)), None, "being loaded");

        // The page came: the next starts after it, and ends the new queue
        let longer = ids(20);
        loaded(201, Some((10, last(&longer), true)));
        assert_eq!(claim(&session(201, &longer, 6)), None);
        assert_eq!(claim(&session(201, &longer, 15)), Some((list(false), 20)));

        // A failed page is tried again
        loaded(201, None);
        assert_eq!(claim(&session(201, &longer, 15)), Some((list(false), 20)));

        // The last page ends it
        loaded(201, Some((3, last(&longer), false)));
        assert_eq!(followed(201), None);
        assert_eq!(claim(&session(201, &longer, 19)), None);
    }

    #[test]
    fn a_changed_queue_or_a_list_without_more_isnt_followed() {
        let queue = ids(3);
        start(202, list(true), 3, last(&queue), true);
        // Something else was queued after it
        let mut changed = queue.clone();
        changed.push("other".into());
        assert_eq!(claim(&session(202, &changed, 3)), None);
        assert_eq!(followed(202), None, "forgotten");

        start(203, list(false), 3, last(&queue), false);
        assert_eq!(followed(203), None, "the whole list is queued");
        assert_eq!(claim(&session(203, &queue, 2)), None);

        // A session that isn't followed has nothing to claim
        assert_eq!(claim(&session(204, &queue, 2)), None);
    }

    #[test]
    fn a_shuffled_list_is_queued_shuffled_and_an_ordered_one_in_order() {
        let videos = ids(40).iter().map(|id| video(id)).collect::<Vec<_>>();
        assert_eq!(arranged(&list(false), videos.clone()), videos);
        let shuffled = arranged(&list(true), videos.clone());
        assert_ne!(shuffled, videos, "40 videos in the same order");
        let mut sorted = shuffled
            .iter()
            .map(|video| video.video_id.to_string())
            .collect::<Vec<_>>();
        sorted.sort();
        let mut expected = ids(40);
        expected.sort();
        assert_eq!(sorted, expected);
    }
}
