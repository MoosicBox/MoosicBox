//! How queue edits play with the session's shuffle mode.
//!
//! While shuffle is on, the tracks after the current one are in random order,
//! and the session keeps the order they had before ([`Shuffle::On`]) so
//! turning shuffle off can put them back. These functions make the queue edits
//! that keep the two in step; each returns the new queue and, when it
//! changed, the shuffle mode to send along with it.

use moosicbox_music_models::api::ApiTrack;
use moosicbox_session_models::{QueuedTrackId, Shuffle};
use switchy::random::{RandomSource, RngExt as _, seq::SliceRandom as _};

/// A queue to send, with the shuffle mode to send along with it when it
/// changed.
#[derive(Debug)]
pub struct QueueEdit {
    /// The whole queue.
    pub tracks: Vec<ApiTrack>,
    /// The session's new shuffle mode, if it changed.
    pub shuffle: Option<Shuffle>,
}

/// The index of the first track after the one at `position`, within `len`.
fn upcoming_start(position: u16, len: usize) -> usize {
    (usize::from(position) + 1).min(len)
}

fn ids(tracks: &[ApiTrack]) -> Vec<QueuedTrackId> {
    tracks.iter().map(Into::into).collect()
}

/// Turns shuffle on or off for the queue `tracks` playing at `position`.
///
/// On shuffles the tracks after the current one, remembering their order; off
/// puts them back in that order.
pub fn toggle_shuffle(
    shuffle: &Shuffle,
    mut tracks: Vec<ApiTrack>,
    position: u16,
    rng: &mut impl RandomSource,
) -> QueueEdit {
    let start = upcoming_start(position, tracks.len());
    let upcoming = tracks.split_off(start);

    let shuffle = if shuffle.is_on() {
        tracks.extend(shuffle.unshuffle(upcoming));
        Shuffle::Off
    } else {
        let unshuffled = ids(&upcoming);
        tracks.extend(upcoming);
        tracks[start..].shuffle(rng);
        Shuffle::On { unshuffled }
    };

    QueueEdit {
        tracks,
        shuffle: Some(shuffle),
    }
}

/// Adds `added` to the queue `tracks` playing at `position`: right after the
/// current track when `next`, otherwise at the end, or, while shuffle is on,
/// each at a random upcoming position.
///
/// While shuffle is on, the added tracks also join the order turning it off
/// restores: in front of the rest when `next`, otherwise after it.
pub fn add(
    shuffle: &Shuffle,
    mut tracks: Vec<ApiTrack>,
    position: u16,
    added: Vec<ApiTrack>,
    next: bool,
    rng: &mut impl RandomSource,
) -> QueueEdit {
    let start = upcoming_start(position, tracks.len());

    let shuffle = match shuffle {
        Shuffle::On { unshuffled } => {
            let mut unshuffled = unshuffled.clone();
            if next {
                unshuffled.splice(0..0, ids(&added));
                tracks.splice(start..start, added);
            } else {
                unshuffled.extend(ids(&added));
                for track in added {
                    let at = rng.gen_range(start..=tracks.len());
                    tracks.insert(at, track);
                }
            }
            Some(Shuffle::On { unshuffled })
        }
        Shuffle::Off => {
            let at = if next { start } else { tracks.len() };
            tracks.splice(at..at, added);
            None
        }
    };

    QueueEdit { tracks, shuffle }
}

/// Replaces the queue with `tracks`, to play from `position`. While shuffle is
/// on, the tracks after that one are shuffled.
pub fn replace(
    shuffle: &Shuffle,
    mut tracks: Vec<ApiTrack>,
    position: u16,
    rng: &mut impl RandomSource,
) -> QueueEdit {
    let shuffle = shuffle.is_on().then(|| {
        let start = upcoming_start(position, tracks.len());
        let unshuffled = ids(&tracks[start..]);
        tracks[start..].shuffle(rng);
        Shuffle::On { unshuffled }
    });

    QueueEdit { tracks, shuffle }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::id::Id;
    use switchy::random::Rng;

    use super::*;

    fn track(id: u64) -> ApiTrack {
        ApiTrack {
            track_id: Id::Number(id),
            ..ApiTrack::default()
        }
    }

    fn queue(ids: &[u64]) -> Vec<ApiTrack> {
        ids.iter().copied().map(track).collect()
    }

    fn numbers(tracks: &[ApiTrack]) -> Vec<u64> {
        tracks
            .iter()
            .map(|track| match track.track_id {
                Id::Number(id) => id,
                Id::String(_) => unreachable!(),
            })
            .collect()
    }

    fn sorted(mut ids: Vec<u64>) -> Vec<u64> {
        ids.sort_unstable();
        ids
    }

    fn rng() -> Rng {
        Rng::from_seed(Some(7))
    }

    #[test]
    fn shuffling_on_keeps_the_played_and_current_tracks_in_place() {
        let edit = toggle_shuffle(
            &Shuffle::Off,
            queue(&[1, 2, 3, 4, 5, 6, 7, 8]),
            2,
            &mut rng(),
        );

        let tracks = numbers(&edit.tracks);
        assert_eq!(tracks[..3], [1, 2, 3]);
        assert_eq!(sorted(tracks[3..].to_vec()), vec![4, 5, 6, 7, 8]);
        assert_eq!(
            edit.shuffle,
            Some(Shuffle::On {
                unshuffled: ids(&queue(&[4, 5, 6, 7, 8]))
            })
        );
    }

    #[test]
    fn shuffling_off_restores_the_order_from_before() {
        let mut rng = rng();
        let on = toggle_shuffle(&Shuffle::Off, queue(&[1, 2, 3, 4, 5, 6]), 0, &mut rng);
        let off = toggle_shuffle(&on.shuffle.unwrap(), on.tracks, 0, &mut rng);

        assert_eq!(numbers(&off.tracks), vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(off.shuffle, Some(Shuffle::Off));
    }

    #[test]
    fn shuffling_off_after_moving_on_restores_only_whats_left() {
        let mut rng = rng();
        let on = toggle_shuffle(&Shuffle::Off, queue(&[1, 2, 3, 4, 5]), 0, &mut rng);
        // Two tracks later
        let off = toggle_shuffle(&on.shuffle.unwrap(), on.tracks.clone(), 2, &mut rng);

        let played = numbers(&on.tracks[..3]);
        let rest: Vec<u64> = [2, 3, 4, 5]
            .into_iter()
            .filter(|id| !played.contains(id))
            .collect();
        assert_eq!(numbers(&off.tracks[..3]), played);
        assert_eq!(numbers(&off.tracks[3..]), rest);
    }

    #[test]
    fn duplicates_are_restored_one_for_one() {
        let mut rng = rng();
        let on = toggle_shuffle(&Shuffle::Off, queue(&[1, 2, 3, 2, 4, 2]), 0, &mut rng);
        let off = toggle_shuffle(&on.shuffle.unwrap(), on.tracks, 0, &mut rng);

        assert_eq!(numbers(&off.tracks), vec![1, 2, 3, 2, 4, 2]);
    }

    #[test]
    fn adding_while_shuffled_goes_in_upcoming_and_restores_at_the_end() {
        let mut rng = rng();
        let on = toggle_shuffle(&Shuffle::Off, queue(&[1, 2, 3, 4]), 1, &mut rng);
        let added = add(
            on.shuffle.as_ref().unwrap(),
            on.tracks,
            1,
            queue(&[10, 11, 12]),
            false,
            &mut rng,
        );

        let tracks = numbers(&added.tracks);
        assert_eq!(tracks[..2], [1, 2]);
        assert_eq!(sorted(tracks[2..].to_vec()), vec![3, 4, 10, 11, 12]);

        let off = toggle_shuffle(&added.shuffle.unwrap(), added.tracks, 1, &mut rng);
        assert_eq!(numbers(&off.tracks), vec![1, 2, 3, 4, 10, 11, 12]);
    }

    #[test]
    fn playing_next_while_shuffled_stays_next() {
        let mut rng = rng();
        let on = toggle_shuffle(&Shuffle::Off, queue(&[1, 2, 3, 4]), 0, &mut rng);
        let added = add(
            on.shuffle.as_ref().unwrap(),
            on.tracks,
            0,
            queue(&[10]),
            true,
            &mut rng,
        );
        assert_eq!(numbers(&added.tracks)[..2], [1, 10]);

        let off = toggle_shuffle(&added.shuffle.unwrap(), added.tracks, 0, &mut rng);
        assert_eq!(numbers(&off.tracks), vec![1, 10, 2, 3, 4]);
    }

    #[test]
    fn adding_without_shuffle_appends_or_plays_next() {
        let end = add(
            &Shuffle::Off,
            queue(&[1, 2, 3]),
            0,
            queue(&[10]),
            false,
            &mut rng(),
        );
        assert_eq!(numbers(&end.tracks), vec![1, 2, 3, 10]);
        assert_eq!(end.shuffle, None);

        let next = add(
            &Shuffle::Off,
            queue(&[1, 2, 3]),
            0,
            queue(&[10]),
            true,
            &mut rng(),
        );
        assert_eq!(numbers(&next.tracks), vec![1, 10, 2, 3]);
    }

    #[test]
    fn replacing_while_shuffled_shuffles_after_the_starting_track() {
        let on = Shuffle::On {
            unshuffled: ids(&queue(&[7, 8])),
        };
        let edit = replace(&on, queue(&[1, 2, 3, 4, 5, 6]), 2, &mut rng());

        let tracks = numbers(&edit.tracks);
        assert_eq!(tracks[..3], [1, 2, 3]);
        assert_eq!(sorted(tracks[3..].to_vec()), vec![4, 5, 6]);
        assert_eq!(
            edit.shuffle,
            Some(Shuffle::On {
                unshuffled: ids(&queue(&[4, 5, 6]))
            })
        );

        let off = replace(&Shuffle::Off, queue(&[1, 2, 3]), 0, &mut rng());
        assert_eq!(numbers(&off.tracks), vec![1, 2, 3]);
        assert_eq!(off.shuffle, None);
    }
}
