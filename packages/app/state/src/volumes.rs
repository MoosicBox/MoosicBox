//! How loud sessions are at each place they play.
//!
//! A session has one volume, but a `UPnP` renderer has its own: it's what the session shows
//! while it plays there. It says nothing about any other place, nor about the renderer itself
//! once nobody follows it any more.

use std::collections::BTreeMap;

use moosicbox_session::models::{ApiSession, ApiUpdateSession, PlaybackTarget, UpdateSession};

use crate::AppState;

/// The loudest a session comes from a renderer to a place where nobody has chosen a volume for
/// it: the volume of a renderer may be far too loud elsewhere, such as on headphones.
const QUIET: f64 = 0.25;

/// How far apart two volumes can be and still be the same.
const SAME: f64 = 0.001;

/// A session at a place it plays.
type Place = (u64, PlaybackTarget);

/// What is known about the volumes of sessions.
#[derive(Debug, Default)]
pub struct Volumes {
    /// The volumes that were chosen there, or read from the renderer there.
    known: BTreeMap<Place, f64>,
    /// The volumes to bring back when they are unmuted.
    before_mute: BTreeMap<Place, f64>,
}

impl Volumes {
    /// Pressing the mute button at `place`, where the session is at `volume`. Returns the
    /// volume to change it to, or `None` if it's muted and the volume before isn't known: a
    /// guess could be far too loud.
    fn toggle_mute(&mut self, place: Place, volume: Option<f64>, is_known: bool) -> Option<f64> {
        if volume.is_some_and(|volume| volume <= 0.0) {
            return self.before_mute.remove(&place);
        }
        match volume.filter(|_| is_known) {
            Some(volume) => self.before_mute.insert(place, volume),
            None => self.before_mute.remove(&place),
        };
        Some(0.0)
    }

    /// The session is at `volume` at `place`. If somebody unmuted it there, the volume from
    /// before that isn't the one to bring back any more.
    fn heard(&mut self, place: &Place, volume: f64) {
        let is_other = |before: &f64| (before - volume).abs() > SAME;
        if volume > 0.0 && self.before_mute.get(place).is_some_and(is_other) {
            self.before_mute.remove(place);
        }
    }
}

impl AppState {
    /// Whether `target` is a `UPnP` renderer. Returns `None` for an audio zone that isn't
    /// known.
    async fn is_renderer(&self, target: &PlaybackTarget) -> Option<bool> {
        let is_upnp = |output_id: &str| output_id.starts_with("upnp:");
        match target {
            PlaybackTarget::AudioZone { audio_zone_id } => self
                .current_audio_zones
                .read()
                .await
                .iter()
                .find(|zone| zone.id == *audio_zone_id)
                .map(|zone| {
                    zone.players
                        .iter()
                        .any(|player| is_upnp(&player.audio_output_id))
                }),
            PlaybackTarget::ConnectionOutput { output_id, .. } => Some(is_upnp(output_id)),
        }
    }

    /// Takes in what `update` says about the volume of its session, before it's applied.
    pub(crate) async fn note_volume(&self, update: &ApiUpdateSession) {
        let target = PlaybackTarget::from(update.playback_target.clone());
        let session = {
            let sessions = self.current_sessions.read().await;
            sessions
                .iter()
                .find(|session| session.session_id == update.session_id)
                .map(|session| {
                    (
                        session.playback_target.clone(),
                        session.playing,
                        session.volume,
                    )
                })
        };
        let Some((before, was_playing, volume)) = session else {
            return;
        };
        let left = before.filter(|before| *before != target);
        let left_renderer = match &left {
            Some(left) => self.is_renderer(left).await,
            None => None,
        };
        let is_renderer = self.is_renderer(&target).await.unwrap_or(true);

        let mut volumes = self.volumes.write().await;
        if let Some(left) = left {
            let left = (update.session_id, left);
            if left_renderer == Some(false) {
                if let Some(volume) = volume {
                    volumes.known.insert(left, volume);
                }
            } else {
                volumes.known.remove(&left);
            }
        }
        let place = (update.session_id, target);
        // Nobody follows a renderer that doesn't play, so somebody may turn it up or down
        // unseen. It's told again once it plays.
        let turned = update.playing.is_some_and(|playing| playing != was_playing)
            || update.stop == Some(true);
        if is_renderer && turned {
            volumes.known.remove(&place);
        }
        if let Some(volume) = update.volume {
            volumes.heard(&place, volume);
            volumes.known.insert(place, volume);
        }
        drop(volumes);
    }

    /// Takes in what the server's list of `sessions` says about their volumes, before it takes
    /// the place of the one from before. Updates may have been missed in between, such as while
    /// there was no connection.
    pub(crate) async fn note_sessions(&self, sessions: &[ApiSession]) {
        for session in sessions {
            let Some(target) = session.playback_target.clone() else {
                continue;
            };
            let has_moved = self
                .current_sessions
                .read()
                .await
                .iter()
                .find(|before| before.session_id == session.session_id)
                .and_then(|before| before.playback_target.as_ref())
                .is_some_and(|before| *before != target);
            let is_renderer = self.is_renderer(&target).await.unwrap_or(true);
            let place = (session.session_id, target);

            let mut volumes = self.volumes.write().await;
            if has_moved {
                // Nobody knows what else happened where it was
                let is_other = |(id, _): &Place| *id != session.session_id;
                volumes.known.retain(|place, _| is_other(place));
                volumes.before_mute.retain(|place, _| is_other(place));
            }
            if let Some(volume) = session.volume {
                volumes.heard(&place, volume);
            }
            if !is_renderer {
                if let Some(volume) = session.volume {
                    volumes.known.insert(place, volume);
                }
            } else if !session.playing
                || volumes.known.get(&place).is_some_and(|known| {
                    session
                        .volume
                        .is_none_or(|volume| (volume - known).abs() > SAME)
                })
            {
                // The list doesn't say whether its volume was read from the renderer
                volumes.known.remove(&place);
            }
            drop(volumes);
        }
    }

    /// Forgets the volumes of all sessions, which are those of another server from now on.
    pub(crate) async fn forget_volumes(&self) {
        *self.volumes.write().await = Volumes::default();
    }

    /// Returns `update`, which may have its session play somewhere else, with the volume it has
    /// there if it comes from a `UPnP` renderer, whose volume isn't taken along. That's the one
    /// it had there last, or else a quiet one.
    ///
    /// Nothing is changed when it goes to a renderer, which keeps its own volume. An audio zone
    /// that isn't known may be of speakers.
    #[must_use]
    pub async fn with_volume_of_target(&self, update: UpdateSession) -> UpdateSession {
        if update.volume.is_some() {
            return update;
        }
        let session = {
            let sessions = self.current_sessions.read().await;
            sessions
                .iter()
                .find(|session| session.session_id == update.session_id)
                .and_then(|session| Some((session.playback_target.clone()?, session.volume)))
        };
        let Some((from, volume)) = session else {
            return update;
        };
        if from == update.playback_target
            || self.is_renderer(&from).await == Some(false)
            || self.is_renderer(&update.playback_target).await == Some(true)
        {
            return update;
        }
        let place = (update.session_id, update.playback_target.clone());
        let known = self.volumes.read().await.known.get(&place).copied();
        UpdateSession {
            volume: Some(known.unwrap_or_else(|| volume.unwrap_or(QUIET).min(QUIET))),
            ..update
        }
    }

    /// Returns the volume that pressing the mute button changes the session to, which is at
    /// `volume` and is to play on `target`. Unmuting brings back the volume it was muted at
    /// there, and is `None` where that isn't known.
    ///
    /// On a `UPnP` renderer it's only known if it was read from there while it played, or
    /// chosen since.
    pub async fn toggle_mute(
        &self,
        session_id: u64,
        target: &PlaybackTarget,
        volume: Option<f64>,
    ) -> Option<f64> {
        let is_there = self
            .current_sessions
            .read()
            .await
            .iter()
            .any(|x| x.session_id == session_id && x.playback_target.as_ref() == Some(target));
        let is_own = is_there && self.is_renderer(target).await == Some(false);
        let place = (session_id, target.clone());
        let mut volumes = self.volumes.write().await;
        let is_known = is_own || volumes.known.contains_key(&place);
        volumes.toggle_mute(place, volume, is_known)
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_zone::models::{ApiAudioZoneWithSession, ApiPlayer};

    use super::*;

    const RENDERER: u64 = 1;
    const OTHER_RENDERER: u64 = 2;
    const UNKNOWN_ZONE: u64 = 9;

    const fn zone(audio_zone_id: u64) -> PlaybackTarget {
        PlaybackTarget::AudioZone { audio_zone_id }
    }

    fn speakers() -> PlaybackTarget {
        PlaybackTarget::ConnectionOutput {
            connection_id: "pc".to_string(),
            output_id: "cpal:Speakers".to_string(),
        }
    }

    /// An app with a session at `volume` on `target`.
    async fn app(target: PlaybackTarget, volume: f64, playing: bool) -> AppState {
        let state = AppState::new();
        *state.current_audio_zones.write().await = [RENDERER, OTHER_RENDERER]
            .map(|id| ApiAudioZoneWithSession {
                id,
                session_id: 1,
                name: "Renderer".to_string(),
                players: vec![ApiPlayer {
                    player_id: id,
                    audio_output_id: format!("upnp:uuid:{id}"),
                    name: "Renderer".to_string(),
                    playing: false,
                    available: true,
                }],
            })
            .to_vec();
        *state.current_sessions.write().await = vec![ApiSession {
            session_id: 1,
            playback_target: Some(target),
            volume: Some(volume),
            playing,
            ..ApiSession::default()
        }];
        state
    }

    fn update(target: PlaybackTarget) -> UpdateSession {
        UpdateSession {
            session_id: 1,
            profile: "master".to_string(),
            playback_target: target,
            play: None,
            stop: None,
            name: None,
            active: None,
            playing: None,
            position: None,
            seek: None,
            volume: None,
            playlist: None,
            quality: None,
            media_quality: None,
            repeat: None,
            shuffle: None,
            buffering: None,
        }
    }

    async fn is_at(state: &AppState, target: PlaybackTarget, volume: f64) {
        let update = UpdateSession {
            volume: Some(volume),
            ..update(target)
        };
        state.apply_session_update(&update.into()).await;
    }

    async fn plays(state: &AppState, target: PlaybackTarget, playing: bool) {
        let update = UpdateSession {
            playing: Some(playing),
            ..update(target)
        };
        state.apply_session_update(&update.into()).await;
    }

    /// Moves the session, and returns the volume it's sent with.
    async fn move_to(state: &AppState, target: PlaybackTarget) -> Option<f64> {
        let update = state.with_volume_of_target(update(target)).await;
        let volume = update.volume;
        state.apply_session_update(&update.into()).await;
        volume
    }

    /// Presses the mute button, and returns the volume that's sent.
    async fn press_mute(state: &AppState, target: PlaybackTarget) -> Option<f64> {
        let volume = state.current_sessions.read().await[0].volume;
        let volume = state.toggle_mute(1, &target, volume).await;
        if let Some(volume) = volume {
            is_at(state, target, volume).await;
        }
        volume
    }

    #[test_log::test(switchy_async::test)]
    async fn unmuting_a_renderer_brings_back_only_what_was_read_from_it() {
        // Read from it, or chosen for it
        let state = app(zone(RENDERER), 1.0, true).await;
        is_at(&state, zone(RENDERER), 0.3).await;
        assert_eq!(press_mute(&state, zone(RENDERER)).await, Some(0.0));
        assert_eq!(press_mute(&state, zone(RENDERER)).await, Some(0.3));

        // The volume the session had before, wherever that was
        let state = app(speakers(), 0.8, false).await;
        assert_eq!(move_to(&state, zone(RENDERER)).await, None);
        assert_eq!(press_mute(&state, zone(RENDERER)).await, Some(0.0));
        assert_eq!(press_mute(&state, zone(RENDERER)).await, None);

        // From before the app was started, or the zones were known
        for target in [zone(RENDERER), zone(UNKNOWN_ZONE)] {
            let state = app(target.clone(), 0.8, false).await;
            assert_eq!(press_mute(&state, target.clone()).await, Some(0.0));
            assert_eq!(press_mute(&state, target).await, None);
        }

        // Somebody may have turned it down since it stopped
        let state = app(zone(RENDERER), 1.0, true).await;
        is_at(&state, zone(RENDERER), 0.3).await;
        plays(&state, zone(RENDERER), false).await;
        assert_eq!(press_mute(&state, zone(RENDERER)).await, Some(0.0));
        assert_eq!(press_mute(&state, zone(RENDERER)).await, None);

        // Another one was muted
        let state = app(zone(RENDERER), 1.0, true).await;
        is_at(&state, zone(RENDERER), 0.3).await;
        assert_eq!(press_mute(&state, zone(RENDERER)).await, Some(0.0));
        assert_eq!(move_to(&state, zone(OTHER_RENDERER)).await, None);
        assert_eq!(press_mute(&state, zone(OTHER_RENDERER)).await, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn unmuting_elsewhere_brings_back_the_volume_of_the_session() {
        let state = app(speakers(), 1.0, false).await;
        assert_eq!(press_mute(&state, speakers()).await, Some(0.0));
        assert_eq!(press_mute(&state, speakers()).await, Some(1.0));
        // It was muted before the app was started
        let state = app(speakers(), 0.0, false).await;
        assert_eq!(press_mute(&state, speakers()).await, None);
        // The renderer it's on isn't there, so it would play here
        let state = app(zone(RENDERER), 1.0, false).await;
        assert_eq!(press_mute(&state, speakers()).await, Some(0.0));
        assert_eq!(press_mute(&state, speakers()).await, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn the_volume_of_a_renderer_is_not_taken_elsewhere() {
        // Nobody chose a volume there yet
        let state = app(zone(RENDERER), 1.0, true).await;
        assert_eq!(move_to(&state, speakers()).await, Some(QUIET));
        let state = app(zone(RENDERER), 0.1, true).await;
        assert_eq!(move_to(&state, speakers()).await, Some(0.1));

        // It's as loud there as it was
        let state = app(speakers(), 0.6, true).await;
        assert_eq!(move_to(&state, zone(RENDERER)).await, None);
        is_at(&state, zone(RENDERER), 1.0).await;
        assert_eq!(move_to(&state, zone(OTHER_RENDERER)).await, None);
        assert_eq!(move_to(&state, speakers()).await, Some(0.6));
        is_at(&state, speakers(), 0.5).await;
        assert_eq!(move_to(&state, zone(RENDERER)).await, None);
        assert_eq!(move_to(&state, speakers()).await, Some(0.5));

        // The zone it goes to, or comes from, isn't in the app's list
        let state = app(zone(RENDERER), 1.0, true).await;
        assert_eq!(move_to(&state, zone(UNKNOWN_ZONE)).await, Some(QUIET));
        let state = app(zone(UNKNOWN_ZONE), 1.0, true).await;
        assert_eq!(move_to(&state, speakers()).await, Some(QUIET));
        assert_eq!(move_to(&state, zone(RENDERER)).await, None);
        // Only one that surely comes from speakers stays as loud as it is
        let state = app(speakers(), 0.6, true).await;
        assert_eq!(move_to(&state, zone(UNKNOWN_ZONE)).await, None);

        // One that is asked for is sent as it is
        let state = app(zone(RENDERER), 1.0, true).await;
        let asked = UpdateSession {
            volume: Some(0.9),
            ..update(speakers())
        };
        let sent = state.with_volume_of_target(asked).await;
        assert_eq!(sent.volume, Some(0.9));

        // Another server's sessions have the same ids
        let state = app(speakers(), 0.6, true).await;
        assert_eq!(move_to(&state, zone(RENDERER)).await, None);
        state.forget_volumes().await;
        assert_eq!(move_to(&state, speakers()).await, Some(QUIET));
    }

    /// The server lists the session, as when the app is connected again.
    async fn is_listed(state: &AppState, target: PlaybackTarget, volume: f64, playing: bool) {
        let session = ApiSession {
            session_id: 1,
            playback_target: Some(target),
            volume: Some(volume),
            playing,
            ..ApiSession::default()
        };
        let sessions = moosicbox_ws::models::SessionsPayload {
            payload: vec![session],
        };
        state
            .handle_ws_message(moosicbox_ws::models::OutboundPayload::Sessions(sessions))
            .await
            .unwrap();
        // It's handled in a task of its own
        for _ in 0..1000 {
            let is_there = {
                let sessions = state.current_sessions.read().await;
                sessions[0].volume == Some(volume) && sessions[0].playing == playing
            };
            if is_there {
                return;
            }
            switchy_async::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        panic!("the list wasn't taken in");
    }

    #[test_log::test(switchy_async::test)]
    async fn an_outdated_volume_does_not_come_back() {
        // It was remembered there, and then turned down without the app hearing of it
        let state = app(speakers(), 0.8, true).await;
        is_at(&state, speakers(), 0.8).await;
        state.current_sessions.write().await[0].volume = Some(0.2);
        assert_eq!(move_to(&state, zone(RENDERER)).await, None);
        assert_eq!(move_to(&state, speakers()).await, Some(0.2));

        // The list the server sends on connecting again says so
        let state = app(speakers(), 0.8, true).await;
        is_at(&state, speakers(), 0.8).await;
        is_listed(&state, speakers(), 0.1, true).await;
        assert_eq!(move_to(&state, zone(RENDERER)).await, None);
        assert_eq!(move_to(&state, speakers()).await, Some(0.1));

        // It was moved meanwhile, so nobody knows how loud it was there last
        let state = app(speakers(), 0.8, true).await;
        is_at(&state, speakers(), 0.8).await;
        is_listed(&state, zone(RENDERER), 0.9, true).await;
        assert_eq!(move_to(&state, speakers()).await, Some(QUIET));

        // It was unmuted elsewhere, and muted again
        let state = app(speakers(), 0.8, true).await;
        assert_eq!(press_mute(&state, speakers()).await, Some(0.0));
        is_listed(&state, speakers(), 0.1, true).await;
        is_at(&state, speakers(), 0.0).await;
        assert_eq!(press_mute(&state, speakers()).await, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn a_list_of_sessions_does_not_tell_the_volume_of_a_renderer() {
        for (volume, playing, unmuted) in [
            // The same as was read from it
            (0.3, true, Some(0.3)),
            (0.9, true, None),
            // Nobody follows it
            (0.3, false, None),
        ] {
            let state = app(zone(RENDERER), 1.0, true).await;
            is_at(&state, zone(RENDERER), 0.3).await;
            is_listed(&state, zone(RENDERER), volume, true).await;
            is_listed(&state, zone(RENDERER), volume, playing).await;
            assert_eq!(press_mute(&state, zone(RENDERER)).await, Some(0.0));
            assert_eq!(press_mute(&state, zone(RENDERER)).await, unmuted);
        }

        // An app opened in the middle of a track knows it once the server told it
        let state = app(zone(RENDERER), 0.3, true).await;
        is_listed(&state, zone(RENDERER), 0.3, true).await;
        is_at(&state, zone(RENDERER), 0.3).await;
        assert_eq!(press_mute(&state, zone(RENDERER)).await, Some(0.0));
        assert_eq!(press_mute(&state, zone(RENDERER)).await, Some(0.3));
    }
}
