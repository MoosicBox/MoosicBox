//! Plays related videos when the queue ends on a video, when that's turned
//! on (off by default; see [`moosicbox_app_state::AppState::autoplay_related`]).
//!
//! It doesn't wait for the queue to run out: an ended queue and a paused
//! last item look alike to the app. Instead, once the queue's last item is
//! a video and it's current, the first of its related videos that isn't
//! queued already is added after it. The queue then doesn't end there: the
//! player moves on to it like to any next item (prefetching it ahead), and
//! the queue shows what plays next. That's done once per video a session
//! reaches, so removing the added video ends the queue there after all.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex, PoisonError},
};

use moosicbox_app_native_ui::{Action, ActionVideos};
use moosicbox_media_models::{ApiMediaItem, MediaRef, Playable as _};
use moosicbox_session_models::{ApiSession, RepeatMode};
use moosicbox_video_models::api::ApiVideo;

use crate::{STATE, request::Request};

/// The video each session last had a related video added after, by
/// session.
static FOLLOWED: LazyLock<Mutex<BTreeMap<u64, MediaRef>>> = LazyLock::new(Mutex::default);

/// The video `session` is about to end its queue on: its current item, when
/// that's a video, the last item, and the session doesn't repeat.
#[must_use]
pub fn ending_video(session: &ApiSession) -> Option<&ApiVideo> {
    let position = usize::from(session.position?);
    let items = &session.playlist.items;
    if session.repeat != RepeatMode::Off || position + 1 != items.len() {
        return None;
    }
    items.get(position)?.as_video()
}

/// The first of `related` that isn't in `queue` already, to play next.
#[must_use]
pub fn next_related<'a>(queue: &[ApiMediaItem], related: &'a [ApiVideo]) -> Option<&'a ApiVideo> {
    related.iter().find(|video| {
        let video = video.media_ref();
        !queue.iter().any(|item| item.media_ref() == video)
    })
}

/// Marks `video` as the one `session_id` had a related video added after.
/// Answers `false` when it already was.
fn follow_once(session_id: u64, video: MediaRef) -> bool {
    let mut followed = FOLLOWED.lock().unwrap_or_else(PoisonError::into_inner);
    if followed.get(&session_id) == Some(&video) {
        return false;
    }
    followed.insert(session_id, video);
    true
}

/// The related video to add to `session`'s queue, if any.
///
/// That's when it's about to end on a video ([`ending_video`]) and
/// autoplaying related videos is on: the first video related to it that
/// isn't queued ([`next_related`]). Each video a session reaches gets one,
/// so asking again for the same video answers `None`.
pub async fn related_to_queue(session: &ApiSession) -> Option<ApiVideo> {
    let video = ending_video(session)?;
    match STATE.autoplay_related().await {
        Ok(true) => {}
        Ok(false) => return None,
        Err(e) => {
            log::warn!("autoplay: couldn't read the setting: {e:?}");
            return None;
        }
    }
    if !follow_once(session.session_id, video.media_ref()) {
        return None;
    }

    let page = match crate::videos::fetch_video_page(&video.api_source, &video.video_id).await {
        Ok(page) => page,
        Err(e) => {
            log::warn!(
                "autoplay: no related videos for {} video {}: {e:?}",
                video.api_source,
                video.video_id
            );
            return None;
        }
    };
    let next = next_related(&session.playlist.items, &page.related);
    if next.is_none() {
        log::debug!(
            "autoplay: every video related to {} is queued",
            video.video_id
        );
    }
    next.cloned()
}

/// Adds the next related video to `session`'s queue when it's about to end
/// on a video and autoplaying related videos is on ([`related_to_queue`]):
/// once per video it reaches.
pub async fn follow(session: &ApiSession) {
    let request = Request::for_session(session.session_id).await;
    let Some(next) = related_to_queue(session).await else {
        return;
    };

    log::info!(
        "autoplay: queueing \"{}\" after video {}",
        next.title,
        ending_video(session).map_or_else(String::new, |video| video.video_id.to_string())
    );
    let queue = Action::QueueVideos {
        videos: ActionVideos::from(&next),
        next: false,
    };
    if let Err(e) = crate::actions::run_action(queue, None, &request).await {
        log::warn!("autoplay: couldn't queue {}: {e:?}", next.video_id);
    }
}

/// Follows the current session ([`follow`]), as when autoplaying related
/// videos was just turned on.
pub async fn follow_current_session() {
    if let Some(session) = STATE.get_current_session().await {
        follow(&session).await;
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};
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

    fn session(items: Vec<ApiMediaItem>, position: u16) -> ApiSession {
        ApiSession {
            session_id: 1,
            position: Some(position),
            playlist: ApiSessionPlaylist {
                session_playlist_id: 1,
                items,
            },
            ..ApiSession::default()
        }
    }

    fn id(video: &ApiVideo) -> String {
        video.video_id.to_string()
    }

    #[test]
    fn the_queue_ends_on_its_last_item_when_its_a_video_and_nothing_repeats() {
        let queue = vec![video("a").into(), video("b").into()];

        assert_eq!(
            ending_video(&session(queue.clone(), 1)).map(id),
            Some("b".into())
        );
        assert_eq!(
            ending_video(&session(queue.clone(), 0)),
            None,
            "not the last"
        );
        let repeating = ApiSession {
            repeat: RepeatMode::All,
            ..session(queue.clone(), 1)
        };
        assert_eq!(ending_video(&repeating), None, "the queue starts over");
        let one = ApiSession {
            repeat: RepeatMode::One,
            ..session(queue, 1)
        };
        assert_eq!(ending_video(&one), None, "the video plays again");

        let track = vec![video("a").into(), ApiTrack::default().into()];
        assert_eq!(ending_video(&session(track, 1)), None, "a track");
        assert_eq!(ending_video(&session(vec![], 0)), None, "an empty queue");
        let nowhere = ApiSession {
            position: None,
            ..session(vec![video("a").into()], 0)
        };
        assert_eq!(ending_video(&nowhere), None);
    }

    #[test]
    fn the_next_related_video_is_the_first_not_queued_yet() {
        let queue = vec![video("a").into(), video("b").into()];
        let related = [video("a"), video("b"), video("c"), video("d")];

        assert_eq!(next_related(&queue, &related).map(id), Some("c".into()));
        assert_eq!(next_related(&queue, &related[..2]), None, "all queued");
        assert_eq!(next_related(&queue, &[]), None, "none related");
    }

    #[test]
    fn each_video_a_session_reaches_is_followed_once() {
        let a = MediaRef::video(Id::String("a".into()), ApiSource::library());
        let b = MediaRef::video(Id::String("b".into()), ApiSource::library());

        assert!(follow_once(90, a.clone()));
        assert!(!follow_once(90, a.clone()), "again for the same video");
        assert!(follow_once(91, a.clone()), "another session");
        assert!(follow_once(90, b), "the next video");
        assert!(follow_once(90, a), "back to the first");
    }
}
