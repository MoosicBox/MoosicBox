//! What the user asked an action for.
//!
//! Loading music may take long, and the user goes on meanwhile: to another
//! session or server, or by pausing. So what an action belongs to is kept from
//! when it's asked for ([`Request`]), and what happened since is looked at
//! once its music is there.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex, PoisonError},
};

use moosicbox_app_state::AppStateError;
use moosicbox_session_models::{ApiSession, PlaybackTarget};
use switchy::unsync::util::CancellationToken;

use crate::STATE;

/// What an action belongs to: the session, profile and server that were
/// current when it was asked for.
#[derive(Default)]
pub struct Request {
    server: u64,
    profile: Option<String>,
    /// The session, when there was one.
    session_id: Option<u64>,
    /// The playback target the user had chosen.
    pub chosen_target: Option<PlaybackTarget>,
    /// Its place among all requests.
    number: u64,
    /// Whether the user wants music to play or not, instead of the other of
    /// both.
    pub playing: Option<bool>,
    /// Cancelled when another action makes this one needless.
    pub superseded: CancellationToken,
}

impl Request {
    /// A request for the current session.
    pub async fn new() -> Self {
        // First the server: a switch meanwhile then counts as one since
        Self {
            server: STATE.server_switches(),
            profile: STATE.profile.read().await.clone(),
            session_id: STATE.get_current_session().await.map(|x| x.session_id),
            chosen_target: STATE.current_playback_target.read().await.clone(),
            number: Commands::get().next_number(),
            ..Self::default()
        }
    }

    /// A request of the app itself, for a session.
    pub async fn for_session(session_id: u64) -> Self {
        Self {
            session_id: Some(session_id),
            ..Self::new().await
        }
    }

    /// Whether there was a session.
    pub const fn has_session(&self) -> bool {
        self.session_id.is_some()
    }

    /// The profile it belongs to.
    ///
    /// # Errors
    ///
    /// * If the app is connected to another server or profile by now, or was
    ///   to none
    pub async fn profile(&self) -> Result<String, AppStateError> {
        let Some(profile) = self.profile.clone() else {
            return Err(AppStateError::unknown("there's no server connection"));
        };
        if self.server != STATE.server_switches()
            || STATE.profile.read().await.as_ref() != Some(&profile)
        {
            return Err(AppStateError::unknown(
                "the app changed to another server or profile",
            ));
        }
        Ok(profile)
    }

    /// The session it belongs to as it is now, if there was one and it still
    /// exists.
    pub async fn session(&self) -> Option<ApiSession> {
        let session_id = self.session_id?;
        let sessions = STATE.current_sessions.read().await;
        sessions
            .iter()
            .find(|x| x.session_id == session_id)
            .cloned()
    }

    /// Whether the user paused `session_id` since, and didn't have it play
    /// again: what's loaded then stays paused.
    pub fn paused_since(&self, session_id: u64) -> bool {
        let commands = Commands::get();
        // Without a session, there was nothing to pause but what loads
        let without_session = self.session_id.is_none().then_some(None);
        std::iter::once(Some(session_id))
            .chain(without_session)
            .filter_map(|x| commands.last.get(&x))
            .filter(|(number, _)| *number > self.number)
            .max()
            .is_some_and(|(_, playing)| !playing)
    }

    /// Remembers that the user played or paused its session.
    pub fn note_playing(&self, playing: bool) {
        Commands::get().note(self.session_id, (self.number, playing));
    }
}

/// The last request in each session (or without one) that played or paused it:
/// its number, and whether it was to play.
#[derive(Default)]
struct Commands {
    requests: u64,
    last: BTreeMap<Option<u64>, (u64, bool)>,
}

impl Commands {
    fn get() -> std::sync::MutexGuard<'static, Self> {
        static COMMANDS: LazyLock<Mutex<Commands>> = LazyLock::new(Mutex::default);
        COMMANDS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Requests may be done in another order than they were made in.
    fn note(&mut self, session_id: Option<u64>, command: (u64, bool)) {
        let last = self.last.entry(session_id).or_default();
        *last = (*last).max(command);
    }

    const fn next_number(&mut self) -> u64 {
        self.requests += 1;
        self.requests
    }
}
