//! What a renderer does with a track it was handed, from what it says about itself.

use std::time::Duration;

use switchy_upnp::TransportState;

use crate::renderer::Timing;

/// How far from the end of a track, in seconds, a renderer that stopped is taken to have
/// played it to the end: they tell whole seconds, and are only asked now and then.
const END_TOLERANCE: f64 = 2.0;

/// How far past the length it tells, in seconds, a renderer's position may be for that
/// length to be believed. (Some make one up while they load a stream.)
const LENGTH_TOLERANCE: f64 = 5.0;

/// How long a track that was at its end stays so, for a renderer that goes back to the start
/// of it before it stops.
const END_MEMORY: Duration = Duration::from_secs(5);

/// How far past the end of a track, in seconds, a renderer that doesn't tell its position may
/// say that it plays it.
const OVERDUE: f64 = 30.0;

/// How long a renderer may take to seek. Some stop meanwhile, or still tell where they were.
const SEEK_GRACE: Duration = Duration::from_secs(5);

/// How far, in seconds, from where it was sent a renderer is taken to be there.
const SEEK_TOLERANCE: f64 = 10.0;

/// From where in a track, in seconds, the length is believed that only the renderer tells.
/// (See [`LENGTH_TOLERANCE`].)
const TOLD_LENGTH_FROM: f64 = 30.0;

/// Whether the URI a renderer reports is the one it was handed. Renderers report it either
/// as given or still XML-escaped.
pub fn is_same_uri(handed: &str, reported: &str) -> bool {
    let reported = reported.trim();
    reported == handed || reported == xml::escape::escape_str_attribute(handed)
}

/// What a renderer does with the track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// It was told to play it, and hasn't begun to yet.
    Starting,
    /// It waits for audio.
    Buffering,
    /// It plays.
    Playing,
    /// It's paused.
    Paused,
}

/// How a track ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// It played to its end.
    Finished,
    /// Somebody else stopped it, such as with the renderer's remote control.
    StoppedElsewhere,
    /// Somebody else had the renderer play something else.
    Replaced,
    /// The renderer couldn't play it.
    Failed,
}

/// What a renderer says about itself. What it doesn't tell is `None`.
#[derive(Debug, Clone, Default)]
pub struct Observation {
    pub state: Option<TransportState>,
    /// Whether it says that playing failed.
    pub failed: bool,
    pub uri: Option<String>,
    /// In seconds.
    pub position: Option<f64>,
    /// In seconds.
    pub duration: Option<f64>,
}

/// Follows a renderer through one track.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)]
pub struct Follower {
    uri: String,
    /// The track's length by its catalog.
    catalog_duration: Option<f64>,
    /// The track's length by the renderer.
    duration: Option<f64>,
    timing: Timing,
    phase: Phase,
    /// Whether it ever played (or was paused).
    began: bool,
    /// The last time it was seen loading, for one that hasn't begun.
    loading_at: Duration,
    /// Whether the renderer told our URI, so another one means another track.
    told_uri: bool,
    /// Whether the renderer told a position other than the start.
    told_position: bool,
    position: f64,
    observed_at: Duration,
    at_end_at: Option<Duration>,
    /// Whether it was stopped (before the track's end) the last time.
    stopped: bool,
    /// Whether it was paused from here, and not with its remote control.
    paused_here: bool,
    /// Since when it's paused at the end of the track, without having been told to.
    held_at_end_at: Option<Duration>,
    /// The position it told the last time, and since when it tells that one.
    told: Option<f64>,
    told_since: Duration,
    /// The last time it got anywhere.
    progress_at: Duration,
    /// When it was told to seek.
    sought_at: Option<Duration>,
    /// Whether it hasn't told yet that it is where it was sent.
    awaits_seek: bool,
}

impl Follower {
    /// Follows a renderer that was just told to play `uri`, `catalog_duration` seconds long.
    pub const fn new(uri: String, catalog_duration: Option<f64>, timing: Timing) -> Self {
        Self {
            uri,
            catalog_duration,
            duration: None,
            timing,
            phase: Phase::Starting,
            began: false,
            loading_at: Duration::ZERO,
            told_uri: false,
            told_position: false,
            position: 0.0,
            observed_at: Duration::ZERO,
            at_end_at: None,
            stopped: false,
            paused_here: false,
            held_at_end_at: None,
            told: None,
            told_since: Duration::ZERO,
            progress_at: Duration::ZERO,
            sought_at: None,
            awaits_seek: false,
        }
    }

    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// Where it is in the track, in seconds.
    pub const fn position(&self) -> f64 {
        self.position
    }

    /// It was sent to `position` at `now`.
    pub const fn seeked(&mut self, position: f64, now: Duration) {
        self.position = position;
        self.observed_at = now;
        self.at_end_at = None;
        self.held_at_end_at = None;
        self.told_since = now;
        self.sought_at = Some(now);
        self.awaits_seek = true;
    }

    /// It was paused.
    pub const fn paused(&mut self) {
        self.phase = Phase::Paused;
        self.began = true;
        self.paused_here = true;
        self.held_at_end_at = None;
    }

    /// It was told to go on, and does.
    pub const fn resumed(&mut self) {
        self.phase = Phase::Buffering;
        self.paused_here = false;
    }

    /// Takes in what the renderer says at `now` (since it was told to play). Returns how the
    /// track ended, if it did.
    pub fn observe(&mut self, now: Duration, observation: &Observation) -> Option<End> {
        let since = now.saturating_sub(self.observed_at).as_secs_f64();
        self.observed_at = now;
        // Where it should be by now
        let expected = if self.phase == Phase::Playing && !self.stopped {
            self.position + since
        } else {
            self.position
        };

        if observation.state.is_some_and(TransportState::is_stopped) {
            return self.observe_stopped(now, expected, observation.failed);
        }
        self.stopped = false;

        if observation.position.is_some() && observation.position != self.told {
            self.told = observation.position;
            self.told_since = now;
            self.progress_at = now;
        }
        if self.phase == Phase::Paused {
            self.progress_at = now;
        }

        if let Some(uri) = &observation.uri {
            if is_same_uri(&self.uri, uri) {
                self.told_uri = true;
            } else if self.told_uri {
                return Some(End::Replaced);
            }
        }
        if let Some(duration) = observation.duration.filter(|duration| *duration > 0.0) {
            self.duration = Some(duration);
        }
        if self.began && self.is_at_end(expected) {
            self.at_end_at = Some(now);
        }

        let told = self.believed(now, expected, observation.position);
        match observation.state {
            Some(TransportState::Playing) => return self.observe_playing(now, expected, told),
            Some(TransportState::PausedPlayback) if self.began => {
                return self.observe_paused(now, expected, told);
            }
            Some(TransportState::Transitioning) if self.phase != Phase::Paused => {
                self.loading_at = now;
                if self.began {
                    self.phase = Phase::Buffering;
                    self.position = expected;
                }
            }
            None if self.began => return self.observe_unknown(now, expected, told),
            _ => {}
        }

        // Not playing, and perhaps never going to
        if now.saturating_sub(self.progress_at) < self.timing.stuck {
            return None;
        }
        Some(if self.began && self.is_surely_at_end(self.position) {
            End::Finished
        } else {
            End::Failed
        })
    }

    fn observe_playing(&mut self, now: Duration, expected: f64, told: Option<f64>) -> Option<End> {
        // Back at the start without having been sent there: it plays the track again
        if self.phase == Phase::Playing
            && self.told_position
            && !self.is_seeking(now)
            && self.passed_the_end(expected)
            && told.is_some_and(|told| told <= expected / 2.0)
        {
            return Some(End::Finished);
        }

        if self.phase != Phase::Playing {
            self.told_since = now;
        }
        self.phase = Phase::Playing;
        self.began = true;
        self.paused_here = false;
        self.held_at_end_at = None;
        self.progress_at = now;
        self.move_to(expected, told);

        let stalls = if told.is_some() && self.told_position {
            now.saturating_sub(self.told_since) >= self.timing.stall
                && self.is_surely_at_end(self.position)
        } else {
            let length = self.catalog_duration.into_iter().chain(self.duration);
            length
                .reduce(f64::max)
                .is_some_and(|length| self.position > length + OVERDUE)
        };
        stalls.then_some(End::Finished)
    }

    fn observe_paused(&mut self, now: Duration, expected: f64, told: Option<f64>) -> Option<End> {
        self.progress_at = now;
        // Some pause at the end of a track. Nobody presses pause right there, or else the
        // next track is what they get.
        if self.phase != Phase::Paused
            && !self.paused_here
            && !self.is_seeking(now)
            && (self.held_at_end_at.is_some() || self.passed_the_end(expected))
        {
            let since = *self.held_at_end_at.get_or_insert(now);
            return (now.saturating_sub(since) >= self.timing.stall).then_some(End::Finished);
        }
        self.phase = Phase::Paused;
        self.move_to(expected, told);
        None
    }

    /// It's in a state that isn't known here, such as a vendor's own name for a pause. What it
    /// does shows only in where it is.
    fn observe_unknown(&mut self, now: Duration, expected: f64, told: Option<f64>) -> Option<End> {
        let Some(told) = told.filter(|_| self.told_position) else {
            self.position = expected;
            let is_over = now.saturating_sub(self.progress_at) >= self.timing.stuck
                && self.is_surely_at_end(expected);
            return is_over.then_some(End::Finished);
        };
        if now.saturating_sub(self.told_since) >= self.timing.stall {
            return self.observe_paused(now, expected, Some(told));
        }
        if self.phase == Phase::Paused && self.told_since == now {
            // It moves again
            return self.observe_playing(now, expected, Some(told));
        }
        self.position = told;
        None
    }

    fn observe_stopped(&mut self, now: Duration, expected: f64, failed: bool) -> Option<End> {
        if !self.began {
            // It may take a while to begin
            if now.saturating_sub(self.loading_at) < self.timing.start {
                return None;
            }
            // Or it was over before anybody looked
            let short = self
                .catalog_duration
                .is_some_and(|duration| duration <= self.timing.start.as_secs_f64());
            return Some(if short && !failed {
                End::Finished
            } else {
                End::Failed
            });
        }

        let was_at_end = self
            .at_end_at
            .is_some_and(|at| now.saturating_sub(at) <= END_MEMORY);
        let unknown_length = self.catalog_duration.is_none() && self.duration.is_none();
        if self.phase != Phase::Paused
            && (self.is_at_end(expected)
                || was_at_end
                || (unknown_length && !failed && !self.is_seeking(now)))
        {
            return Some(End::Finished);
        }

        // Some stop for a moment when they seek or load
        self.position = expected;
        let stopped_before = std::mem::replace(&mut self.stopped, true);
        if !stopped_before || (self.is_seeking(now) && !failed) {
            return None;
        }
        Some(if failed {
            End::Failed
        } else {
            End::StoppedElsewhere
        })
    }

    /// Whether it was told to seek so recently that it may still be at it.
    fn is_seeking(&self, now: Duration) -> bool {
        self.sought_at
            .is_some_and(|at| now.saturating_sub(at) < SEEK_GRACE)
    }

    /// The position it told, unless it's the one of before a seek.
    fn believed(&mut self, now: Duration, expected: f64, told: Option<f64>) -> Option<f64> {
        let told = told?;
        if self.awaits_seek && self.is_seeking(now) && (told - expected).abs() > SEEK_TOLERANCE {
            return None;
        }
        self.awaits_seek = false;
        Some(told)
    }

    /// Moves to the position the renderer told, or else to where it should be.
    fn move_to(&mut self, expected: f64, told: Option<f64>) {
        self.told_position |= told.is_some_and(|position| position > 0.0);
        // One that is always at the start doesn't know where it is
        self.position = told.filter(|_| self.told_position).unwrap_or(expected);
    }

    /// Whether `position` is at the end of the track, by the length its catalog or the
    /// renderer tells. Either can be wrong.
    fn is_at_end(&self, position: f64) -> bool {
        let past = |duration: f64| position + END_TOLERANCE >= duration;
        self.catalog_duration.is_some_and(past)
            || self
                .duration
                .is_some_and(|duration| past(duration) && position <= duration + LENGTH_TOLERANCE)
    }

    /// Whether it came to the end of the track since it was last seen, now that it should be
    /// at `expected`. One that was already past the length of its catalog didn't: that length
    /// is wrong.
    fn passed_the_end(&self, expected: f64) -> bool {
        let told = self.duration.filter(|_| expected > TOLD_LENGTH_FROM);
        self.catalog_duration
            .into_iter()
            .chain(told)
            .any(|duration| {
                expected + END_TOLERANCE >= duration && self.position <= duration + LENGTH_TOLERANCE
            })
    }

    /// Whether `position` is at the end of the track by a length that isn't likely to be made
    /// up, for a renderer that doesn't say that it's over.
    fn is_surely_at_end(&self, position: f64) -> bool {
        let by_catalog = self
            .catalog_duration
            .is_some_and(|duration| position + END_TOLERANCE >= duration);
        by_catalog || (position > TOLD_LENGTH_FROM && self.is_at_end(position))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use TransportState::{NoMediaPresent, PausedPlayback, Playing, Stopped, Transitioning};

    const URI: &str = "http://host/files/media?type=TRACK&id=1";

    /// A follower of a track, asked once a second.
    struct Track(Follower, u64);

    impl Track {
        fn new(duration: Option<f64>) -> Self {
            Self(
                Follower::new(URI.to_string(), duration, Timing::default()),
                0,
            )
        }

        fn see(&mut self, observation: &Observation) -> Option<End> {
            self.1 += 1;
            self.0.observe(Duration::from_secs(self.1), observation)
        }

        fn state(&mut self, state: TransportState) -> Option<End> {
            self.see(&Observation {
                state: Some(state),
                ..Observation::default()
            })
        }

        fn playing_at(&mut self, position: f64) -> Option<End> {
            self.see(&Observation {
                state: Some(Playing),
                position: Some(position),
                uri: Some(URI.to_string()),
                ..Observation::default()
            })
        }
    }

    #[test_log::test]
    fn a_track_that_stops_at_its_end_finished() {
        for stopped in [Stopped, NoMediaPresent] {
            let mut track = Track::new(Some(100.0));
            assert_eq!(track.state(Stopped), None);
            assert_eq!(track.0.phase(), Phase::Starting);
            assert_eq!(track.state(Transitioning), None);
            assert_eq!(track.playing_at(0.0), None);
            assert_eq!(track.0.phase(), Phase::Playing);
            assert_eq!(track.playing_at(98.0), None);
            assert_eq!(track.state(stopped), Some(End::Finished));
        }
    }

    #[test_log::test]
    fn a_track_that_stops_before_its_end_was_stopped() {
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(50.0), None);
        assert_eq!(track.state(Stopped), None);
        assert_eq!(track.state(Stopped), Some(End::StoppedElsewhere));

        // A moment's stop is none
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(50.0), None);
        assert_eq!(track.state(Stopped), None);
        assert_eq!(track.playing_at(50.0), None);
        assert_eq!(track.state(Stopped), None);

        // Paused here at its end, it's not over
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(99.0), None);
        track.0.paused();
        for _ in 0..100 {
            assert_eq!(track.state(PausedPlayback), None);
        }
        assert_eq!(track.0.phase(), Phase::Paused);
        assert_eq!(track.state(Stopped), None);
        assert_eq!(track.state(Stopped), Some(End::StoppedElsewhere));
    }

    #[test_log::test]
    fn a_position_that_goes_back_to_the_start_is_the_end() {
        // It plays it again, or is about to stop
        for start in [0.0, 1.0] {
            let mut track = Track::new(Some(100.0));
            assert_eq!(track.playing_at(98.0), None);
            assert_eq!(track.playing_at(start), Some(End::Finished));
        }
        // Without a length from the catalog
        let mut track = Track::new(None);
        track.0.duration = Some(100.0);
        assert_eq!(track.playing_at(98.0), None);
        assert_eq!(track.playing_at(0.0), Some(End::Finished));

        // It isn't while it stops first
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(98.0), None);
        assert_eq!(track.state(Transitioning), None);
        assert_eq!(track.playing_at(0.0), None);
        assert_eq!(track.state(Stopped), Some(End::Finished));

        // Going back with a seek isn't, also when it still tells where it was
        for told in [10.0, 99.0] {
            let mut track = Track::new(Some(100.0));
            assert_eq!(track.playing_at(98.0), None);
            track.0.seeked(10.0, Duration::from_secs(1));
            assert_eq!(track.playing_at(told), None);
            assert!(track.0.position() < 12.0);
            assert_eq!(track.playing_at(11.0), None);
            assert_eq!(track.state(Stopped), None);
        }
        // Nor is going back from elsewhere, with its remote control
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(80.0), None);
        assert_eq!(track.playing_at(0.0), None);

        // Nor when the track is much longer than its catalog says
        for (state, back) in [(Playing, 0.0), (PausedPlayback, 150.0)] {
            let mut track = Track::new(Some(100.0));
            assert_eq!(track.playing_at(150.0), None);
            for _ in 0..20 {
                let seen = Observation {
                    state: Some(state),
                    position: Some(back),
                    ..Observation::default()
                };
                assert_eq!(track.see(&seen), None);
                if state == Playing {
                    break;
                }
            }
        }
    }

    #[test_log::test]
    fn a_vendors_own_state_is_told_by_the_position() {
        let vendors = |position| Observation {
            position: Some(position),
            ..Observation::default()
        };
        // Its name for a pause, however long
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(50.0), None);
        for _ in 0..200 {
            assert_eq!(track.see(&vendors(50.0)), None);
        }
        assert_eq!(track.0.phase(), Phase::Paused);
        assert!((track.0.position() - 50.0).abs() < 0.1);
        // And for playing
        assert_eq!(track.see(&vendors(51.0)), None);
        assert_eq!(track.0.phase(), Phase::Playing);
        assert_eq!(track.see(&vendors(52.0)), None);
        assert_eq!(track.state(Stopped), None);
        assert_eq!(track.state(Stopped), Some(End::StoppedElsewhere));

        // Staying at the end is the end
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(99.0), None);
        let ended = (0..30).find_map(|_| track.see(&vendors(99.0)));
        assert_eq!(ended, Some(End::Finished));
    }

    #[test_log::test]
    fn a_seek_may_stop_it_for_a_few_seconds() {
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(50.0), None);
        track.0.seeked(20.0, Duration::from_secs(1));
        for _ in 0..4 {
            assert_eq!(track.state(Stopped), None);
        }
        assert_eq!(track.playing_at(20.0), None);
        assert_eq!(track.0.phase(), Phase::Playing);

        // Not for longer
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(50.0), None);
        track.0.seeked(20.0, Duration::from_secs(1));
        for _ in 0..4 {
            assert_eq!(track.state(Stopped), None);
        }
        assert_eq!(track.state(Stopped), Some(End::StoppedElsewhere));

        // To right before the end, the stop is the end
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(50.0), None);
        track.0.seeked(98.0, Duration::from_secs(1));
        assert_eq!(track.state(Stopped), Some(End::Finished));
    }

    #[test_log::test]
    fn a_renderer_that_stays_at_the_end_is_done() {
        // Still playing, by what it says
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(99.0), None);
        for _ in 0..4 {
            assert_eq!(track.playing_at(99.0), None);
        }
        assert_eq!(track.playing_at(99.0), Some(End::Finished));

        // Paused, without having been told to
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(98.0), None);
        for _ in 0..5 {
            assert_eq!(track.state(PausedPlayback), None);
            assert_eq!(track.0.phase(), Phase::Playing);
        }
        assert_eq!(track.state(PausedPlayback), Some(End::Finished));

        // Elsewhere it isn't, however long it stays
        for state in [Playing, PausedPlayback] {
            let mut track = Track::new(Some(100.0));
            assert_eq!(track.playing_at(50.0), None);
            for _ in 0..100 {
                let stays = Observation {
                    state: Some(state),
                    position: Some(50.0),
                    ..Observation::default()
                };
                assert_eq!(track.see(&stays), None);
            }
        }
        // Nor at the end of a length made up while it loads
        let mut track = Track::new(Some(100.0));
        let loads = Observation {
            state: Some(Playing),
            position: Some(3.0),
            duration: Some(4.0),
            ..Observation::default()
        };
        for _ in 0..100 {
            assert_eq!(track.see(&loads), None);
        }
    }

    #[test_log::test]
    fn without_a_position_the_time_it_plays_counts() {
        for told in [None, Some(0.0)] {
            let mut track = Track::new(Some(30.0));
            for _ in 0..31 {
                let playing = Observation {
                    state: Some(Playing),
                    position: told,
                    ..Observation::default()
                };
                assert_eq!(track.see(&playing), None);
            }
            assert_eq!(track.state(Stopped), Some(End::Finished));

            // One that never stops is given up on
            let mut track = Track::new(Some(30.0));
            let playing = Observation {
                state: Some(Playing),
                position: told,
                ..Observation::default()
            };
            let ended = (0..100).position(|_| track.see(&playing).is_some());
            assert_eq!(ended, Some(61));

            let mut track = Track::new(Some(30.0));
            for _ in 0..15 {
                assert_eq!(track.state(Playing), None);
            }
            assert_eq!(track.state(Stopped), None);
            assert_eq!(track.state(Stopped), Some(End::StoppedElsewhere));
        }

        // Nothing is known at all: the queue goes on
        let mut track = Track::new(None);
        assert_eq!(track.state(Playing), None);
        assert_eq!(track.state(Stopped), Some(End::Finished));
    }

    #[test_log::test]
    fn a_made_up_length_is_not_the_end() {
        let mut track = Track::new(Some(100.0));
        let playing = Observation {
            state: Some(Playing),
            position: Some(50.0),
            duration: Some(1.0),
            ..Observation::default()
        };
        assert_eq!(track.see(&playing), None);
        assert_eq!(track.state(Stopped), None);
        assert_eq!(track.state(Stopped), Some(End::StoppedElsewhere));

        // The catalog can be the one that's wrong
        let mut track = Track::new(Some(100.0));
        let playing = Observation {
            duration: Some(51.0),
            ..playing
        };
        assert_eq!(track.see(&playing), None);
        assert_eq!(track.state(Stopped), Some(End::Finished));
    }

    #[test_log::test]
    fn another_uri_is_another_track_only_once_ours_was_told() {
        let other = Observation {
            state: Some(Playing),
            uri: Some("http://other/".to_string()),
            ..Observation::default()
        };
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.see(&other), None);
        assert_eq!(track.playing_at(3.0), None);
        // None at all says nothing
        assert_eq!(track.state(Playing), None);
        assert_eq!(track.see(&other), Some(End::Replaced));
    }

    #[test_log::test]
    fn a_track_that_never_begins_failed() {
        let mut track = Track::new(Some(100.0));
        for _ in 0..14 {
            assert_eq!(track.state(Stopped), None);
        }
        assert_eq!(track.state(Stopped), Some(End::Failed));

        // Loading may take a while, but not forever
        let loading = Observation {
            state: Some(Transitioning),
            ..Observation::default()
        };
        let paused = Observation {
            state: Some(PausedPlayback),
            ..Observation::default()
        };
        for never in [loading, paused, Observation::default()] {
            let mut track = Track::new(Some(100.0));
            for _ in 0..59 {
                assert_eq!(track.see(&never), None);
            }
            assert_eq!(track.see(&never), Some(End::Failed));

            // Nor in the middle of it, except when it's paused, or may be
            let mut track = Track::new(Some(1000.0));
            assert_eq!(track.playing_at(50.0), None);
            let ended = (0..200).find_map(|_| track.see(&never));
            let is_loading = never.state == Some(Transitioning);
            assert_eq!(ended, is_loading.then_some(End::Failed));
        }
        let mut track = Track::new(Some(100.0));
        for _ in 0..50 {
            assert_eq!(track.state(Transitioning), None);
        }
        assert_eq!(track.state(Stopped), None);

        // The time it was paused doesn't count
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(50.0), None);
        track.0.paused();
        for _ in 0..100 {
            assert_eq!(track.state(PausedPlayback), None);
        }
        track.0.resumed();
        assert_eq!(track.state(Transitioning), None);

        // An error in the middle of it
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(50.0), None);
        let failed = Observation {
            state: Some(Stopped),
            failed: true,
            ..Observation::default()
        };
        assert_eq!(track.see(&failed), None);
        assert_eq!(track.see(&failed), Some(End::Failed));
    }

    #[test_log::test]
    fn an_unknown_state_changes_nothing() {
        let mut track = Track::new(Some(100.0));
        assert_eq!(track.playing_at(50.0), None);
        assert_eq!(track.see(&Observation::default()), None);
        assert_eq!(track.0.phase(), Phase::Playing);
        assert!((track.0.position() - 51.0).abs() < 0.1);
    }
}
