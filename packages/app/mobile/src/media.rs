//! The phone's own media controls: Android's media notification and lock
//! screen, and iOS's Now Playing (the lock screen and Control Center).
//!
//! The app's playback state goes to the platform as JSON: on Android to
//! `MoosicBoxMedia.updateState`, which the playback service shows; on iOS to
//! the callback the app hands `moosicbox_media_attach`. The controls' commands
//! come back (`MoosicBoxMedia.mediaEvent`, `moosicbox_media_event`) and act on
//! the session wherever it plays, as the desktop's media keys do.

use std::fmt::Write as _;

use moosicbox_app_native::STATE;
use moosicbox_media_models::{ArtworkRef, Playable as _};
use moosicbox_session::models::{ApiSession, ApiUpdateSession};
use serde::Serialize;

/// The size the media session shows an item's artwork at.
const ARTWORK_SIZE: u16 = 300;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Track {
    id: String,
    number: u32,
    title: String,
    album: String,
    album_cover: Option<String>,
    artist: String,
    duration: f64,
}

#[derive(Serialize)]
struct Playlist {
    tracks: Vec<Track>,
}

#[derive(Serialize)]
struct State {
    playing: Option<bool>,
    position: Option<u16>,
    seek: Option<f64>,
    volume: Option<f64>,
    playlist: Option<Playlist>,
}

/// Adds the listeners that keep the media controls up to date to `state`.
#[must_use]
pub fn with_listeners(state: moosicbox_app_state::AppState) -> moosicbox_app_state::AppState {
    state
        .with_on_before_handle_playback_update_listener(update_state)
        .with_on_after_update_playlist_listener(update_playlist)
}

/// The server's URL and the query that authorizes its artwork.
async fn url_and_query() -> Option<(String, String)> {
    let url = STATE.api_url.read().await.clone()?;
    let mut query = String::new();
    let client_id = STATE.client_id.read().await.clone();
    if let Some(client_id) = client_id {
        let _ = write!(query, "&clientId={client_id}");
    }
    let signature = STATE.signature_token.read().await.clone();
    if let Some(signature) = signature {
        let _ = write!(query, "&signature={signature}");
    }
    Some((url, query))
}

/// The media session's entry for a queued item: its title, its subtitle as
/// the artist and its artwork, from the server.
fn track(item: &moosicbox_media_models::ApiMediaItem, url: &str, query: &str) -> Track {
    let (number, album) = item.as_track().map_or((0, String::new()), |track| {
        (track.number, track.album.clone())
    });
    Track {
        id: item.media_ref().to_string(),
        number,
        title: item.title().to_string(),
        album,
        album_cover: item
            .artwork()
            .map(|artwork| artwork_url(&artwork, url, query)),
        artist: item.subtitle().unwrap_or_default().to_string(),
        duration: item.duration(),
    }
}

fn artwork_url(artwork: &ArtworkRef, url: &str, query: &str) -> String {
    format!(
        "{url}{}{query}",
        artwork.server_path(ARTWORK_SIZE, ARTWORK_SIZE)
    )
}

async fn update_playlist(session: ApiSession) {
    let Some((url, query)) = url_and_query().await else {
        return;
    };
    send(&State {
        playing: Some(session.playing),
        position: session.position,
        seek: session.seek,
        volume: session.volume,
        playlist: Some(Playlist {
            tracks: session
                .playlist
                .items
                .iter()
                .map(|item| track(item, &url, &query))
                .collect(),
        }),
    });
}

async fn update_state(update: ApiUpdateSession) {
    let current = *STATE.current_session_id.read().await;
    if current != Some(update.session_id) {
        return;
    }
    let Some((url, query)) = url_and_query().await else {
        return;
    };
    send(&State {
        playing: update.playing,
        position: update.position,
        seek: update.seek,
        volume: update.volume,
        playlist: update.playlist.as_ref().map(|playlist| Playlist {
            tracks: playlist
                .items
                .iter()
                .map(|item| track(item, &url, &query))
                .collect(),
        }),
    });
}

/// Hands `state` to the platform's media controls.
fn send(state: &State) {
    match serde_json::to_string(state) {
        Ok(json) => platform::send(&json),
        Err(e) => log::error!("media: {e}"),
    }
}

/// Acts on a command from the media controls, off the caller's thread. `play`
/// is 1 to play, 0 to pause and anything else for neither; `seek` is the
/// position in seconds to seek to, or NaN.
fn on_media_event(play: i32, next_track: bool, prev_track: bool, seek: f64) {
    let play = match play {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    let seek = (!seek.is_nan()).then_some(seek);
    crate::runtime().spawn(async move {
        if let Err(e) = media_event(play, next_track, prev_track, seek).await {
            log::error!("media: {e:?}");
        }
    });
}

#[cfg(target_os = "android")]
mod platform {
    use std::sync::OnceLock;

    use jni::{
        EnvUnowned, JavaVM,
        objects::{Global, JClass, JValue},
        sys::{jboolean, jdouble, jint},
    };

    /// `MoosicBoxMedia`, which `attach` hands over from the app's own thread
    /// (a native thread can't find the app's classes).
    static MEDIA: OnceLock<(JavaVM, Global<JClass<'static>>)> = OnceLock::new();

    /// Hands `json` to `MoosicBoxMedia.updateState`.
    pub fn send(json: &str) {
        let Some((vm, class)) = MEDIA.get() else {
            return;
        };
        let result = vm.attach_current_thread(|env| {
            let json = env.new_string(json)?;
            env.call_static_method(
                class,
                jni::jni_str!("updateState"),
                jni::jni_sig!("(Ljava/lang/String;)V"),
                &[JValue::Object(&json)],
            )?;
            Ok::<_, jni::errors::Error>(())
        });
        if let Err(e) = result {
            log::error!("media: updateState: {e}");
        }
    }

    /// `MoosicBoxMedia.attach()`: lets the app send the media controls its
    /// state.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_moosicbox_mobile_MoosicBoxMedia_attach<'local>(
        mut env: EnvUnowned<'local>,
        class: JClass<'local>,
    ) {
        env.with_env(|env| -> jni::errors::Result<()> {
            let vm = env.get_java_vm()?;
            let class = env.new_global_ref(class)?;
            let _ = MEDIA.set((vm, class));
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }

    /// `MoosicBoxMedia.mediaEvent(play, nextTrack, prevTrack, seek)`: a
    /// command from the media controls (see `on_media_event`).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_moosicbox_mobile_MoosicBoxMedia_mediaEvent<'local>(
        _env: EnvUnowned<'local>,
        _class: JClass<'local>,
        play: jint,
        next_track: jboolean,
        prev_track: jboolean,
        seek: jdouble,
    ) {
        super::on_media_event(play, next_track, prev_track, seek);
    }
}

#[cfg(target_os = "ios")]
mod platform {
    use std::{
        ffi::{CString, c_char},
        sync::OnceLock,
    };

    /// Called with each playback state, as NUL-terminated JSON, from any
    /// thread.
    type StateCallback = unsafe extern "C" fn(json: *const c_char);

    static CALLBACK: OnceLock<StateCallback> = OnceLock::new();

    /// Hands `json` to the app's callback.
    pub fn send(json: &str) {
        let Some(callback) = CALLBACK.get() else {
            return;
        };
        let Ok(json) = CString::new(json) else {
            return;
        };
        // SAFETY: the app's callback takes a NUL-terminated string it doesn't
        // keep past the call.
        unsafe { callback(json.as_ptr()) };
    }

    /// Lets the app's Now Playing get the app's playback state: `callback`
    /// gets each state as JSON, from any thread.
    #[unsafe(no_mangle)]
    pub extern "C" fn moosicbox_media_attach(callback: StateCallback) {
        let _ = CALLBACK.set(callback);
    }

    /// A command from Now Playing's controls (see `on_media_event`).
    #[unsafe(no_mangle)]
    pub extern "C" fn moosicbox_media_event(
        play: i32,
        next_track: bool,
        prev_track: bool,
        seek: f64,
    ) {
        super::on_media_event(play, next_track, prev_track, seek);
    }
}

/// Acts on a command from the media controls, as the Tauri app does.
async fn media_event(
    play: Option<bool>,
    next_track: bool,
    prev_track: bool,
    seek: Option<f64>,
) -> Result<(), moosicbox_app_state::AppStateError> {
    use hyperchad::actions::logic::Value;
    use moosicbox_app_native::actions::handle_action;
    use moosicbox_app_native_ui::Action;

    let session = STATE.get_current_session().await;
    if let Some(play) = play
        && session
            .as_ref()
            .is_some_and(|session| session.playing != play)
    {
        handle_action(Action::TogglePlayback, None).await?;
    }
    if next_track {
        handle_action(Action::NextTrack, None).await?;
    }
    if prev_track {
        handle_action(Action::PreviousTrack, None).await?;
    }
    if let Some(seek) = seek {
        let duration = session.as_ref().and_then(|session| {
            session
                .playlist
                .items
                .get(usize::from(session.position.unwrap_or(0)))
                .map(moosicbox_media_models::Playable::duration)
        });
        if let Some(duration) = duration.filter(|duration| *duration > 0.0) {
            #[allow(clippy::cast_possible_truncation)]
            let percent = (seek / duration) as f32;
            handle_action(Action::SeekCurrentTrackPercent, Some(Value::Real(percent))).await?;
        }
    }
    Ok(())
}
