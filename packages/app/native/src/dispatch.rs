//! Runs the user's actions as they come, without a slow one holding up the
//! rest.
//!
//! Actions run in lanes ([`Lane`]): those of a lane one after the other, and
//! the lanes beside each other. So pausing, or moving something in the queue,
//! doesn't wait for an artist's albums to load, while what's loaded gets to
//! the queue in the order it was asked. The one exception to that order:
//! something new to play takes the place of what still loads
//! ([`QueueUse::supersedes`]).

use std::collections::BTreeMap;

use hyperchad::actions::logic::Value;
use moosicbox_app_native_ui::Action;
use switchy::unsync::util::CancellationToken;

use crate::{actions, request::Request};

/// Actions that wait for each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Lane {
    /// What controls the player or changes the queue as it is, which acts at
    /// once.
    Controls,
    /// What puts something in the queue, which may load a lot first.
    Queue,
    /// What the canvases show.
    Canvas,
    /// Menus, which load what they're about.
    Menus,
    /// Starting downloads.
    Downloads,
    /// Changes to playlists.
    Playlists,
}

/// What an action does with the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueueUse {
    /// Loads something to play instead of it.
    Replace,
    /// Loads something to add to it.
    Add,
    /// Plays something that's in it.
    Jump,
    /// Empties it.
    Clear,
    /// Changes it, or how it plays, or nothing about it.
    Other,
}

impl QueueUse {
    /// Whether an action makes an `earlier` one that still loads needless.
    const fn supersedes(self, earlier: Self) -> bool {
        match self {
            // Whatever is added before would be gone
            Self::Replace => matches!(earlier, Self::Replace | Self::Add),
            Self::Clear => matches!(earlier, Self::Add),
            Self::Jump => matches!(earlier, Self::Replace),
            Self::Add | Self::Other => false,
        }
    }
}

/// Where `action` runs, and what it does with the queue there.
const fn place(action: &Action) -> (Lane, QueueUse) {
    match action {
        Action::TogglePlayback
        | Action::PreviousTrack
        | Action::NextTrack
        | Action::SetVolume
        | Action::ToggleMute
        | Action::PlayOnChosenTarget
        | Action::PlayOnSessionTarget
        | Action::SeekCurrentTrackPercent
        | Action::CycleRepeat
        | Action::DropInQueue { .. }
        | Action::MoveInQueue { .. }
        | Action::RemoveFromQueue { .. }
        | Action::ShuffleQueue
        | Action::ToggleShuffle => (Lane::Controls, QueueUse::Other),
        Action::PlayQueuePosition { .. } => (Lane::Controls, QueueUse::Jump),
        Action::ClearQueue => (Lane::Controls, QueueUse::Clear),
        Action::PlayAlbum { .. }
        | Action::PlayAlbumStartingAtTrackId { .. }
        | Action::PlayArtist { .. }
        | Action::PlayTracks { .. }
        | Action::PlayTrackList { .. }
        | Action::PlayVideos { .. }
        | Action::PlayVideoFrom { .. }
        | Action::PlayChannel { .. }
        | Action::PlayVideoPlaylist { .. } => (Lane::Queue, QueueUse::Replace),
        Action::AddAlbumToQueue { .. }
        | Action::PlayAlbumNext { .. }
        | Action::QueueArtist { .. }
        | Action::QueueTracks { .. }
        | Action::QueueTrackList { .. }
        | Action::QueueVideos { .. }
        | Action::QueueChannel { .. }
        | Action::QueueVideoPlaylist { .. } => (Lane::Queue, QueueUse::Add),
        Action::RefreshVisualization | Action::ShowSpectrum { .. } => {
            (Lane::Canvas, QueueUse::Other)
        }
        Action::ShowVideoMenu { .. }
        | Action::ShowTrackMenu { .. }
        | Action::ShowAlbumMenu { .. }
        | Action::ShowArtistMenu { .. } => (Lane::Menus, QueueUse::Other),
        Action::Download { .. } => (Lane::Downloads, QueueUse::Other),
        Action::DropInPlaylist { .. } | Action::MoveInPlaylist { .. } => {
            (Lane::Playlists, QueueUse::Other)
        }
    }
}

/// An action waiting in its lane.
struct Job {
    action: Action,
    value: Option<Value>,
    request: Request,
    /// Cancelled once it's done.
    done: CancellationToken,
}

/// Runs the user's actions, each in its lane.
#[derive(Default)]
pub struct Dispatcher {
    lanes: BTreeMap<Lane, flume::Sender<Job>>,
    /// The actions in the queue's lane.
    queue: Vec<Loading>,
}

/// An action that loads something for the queue, or waits to.
struct Loading {
    queue_use: QueueUse,
    superseded: CancellationToken,
    done: CancellationToken,
}

impl Dispatcher {
    /// Has `action` run with its event's `value` once those before it in its
    /// lane did, telling the user when it fails
    /// ([`actions::handle_action`]). Doesn't wait for that.
    pub async fn dispatch(&mut self, action: Action, value: Option<Value>) {
        let request = Request::new().await;
        let (mut lane, mut queue_use) = place(&action);
        if actions::only_seeks(&action, &request).await {
            (lane, queue_use) = (Lane::Controls, QueueUse::Other);
        }

        let done = CancellationToken::new();
        self.queue.retain(|x| !x.done.is_cancelled());
        for earlier in &self.queue {
            if queue_use.supersedes(earlier.queue_use) {
                earlier.superseded.cancel();
            }
        }
        if lane == Lane::Queue {
            self.queue.push(Loading {
                queue_use,
                superseded: request.superseded.clone(),
                done: done.clone(),
            });
        }

        let sender = self.lanes.entry(lane).or_insert_with(|| {
            let (sender, jobs) = flume::unbounded();
            switchy_async::runtime::Handle::current()
                .spawn_with_name("moosicbox_app: run actions", run(jobs));
            sender
        });
        if sender
            .send(Job {
                action,
                value,
                request,
                done,
            })
            .is_err()
        {
            log::error!("Nothing is left to run actions in {lane:?}");
        }
    }
}

/// Runs a lane's `jobs`, one after the other.
async fn run(jobs: flume::Receiver<Job>) {
    while let Ok(Job {
        action,
        value,
        request,
        done,
    }) = jobs.recv_async().await
    {
        // In a task of its own, so one that panics doesn't end the lane
        let result = switchy_async::runtime::Handle::current()
            .spawn_with_name("moosicbox_app: run action", async move {
                actions::handle_request(action, value, &request).await
            })
            .await;
        done.cancel();
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => log::error!("Failed to handle action: {e:?}"),
            Err(e) => log::error!("An action ended early: {e:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::QueueUse::{Add, Clear, Jump, Other, Replace};

    #[test]
    fn something_new_to_play_supersedes_what_it_makes_needless() {
        for (later, earlier) in [
            (Replace, vec![Replace, Add]),
            // What was added stays in the queue it's a jump in
            (Jump, vec![Replace]),
            (Clear, vec![Add]),
            (Add, vec![]),
            (Other, vec![]),
        ] {
            let superseded = [Replace, Add]
                .into_iter()
                .filter(|x| later.supersedes(*x))
                .collect::<Vec<_>>();
            assert_eq!(superseded, earlier, "{later:?}");
        }
    }
}
