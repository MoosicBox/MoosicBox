//! Desktop implementation of the player plugin.
//!
//! On desktop platforms (Windows, macOS, Linux) the plugin connects playback
//! to the operating system's media controls: media keys, macOS Now Playing,
//! Linux MPRIS and Windows SMTC. Playback state updates become the controls'
//! metadata and status, and the controls' commands come back to the app as
//! [`MediaEvent`]s over the channel passed to [`Player::init_channel`].

use std::{
    cell::RefCell,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::de::DeserializeOwned;
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};
use tauri::{AppHandle, Runtime, ipc::InvokeResponseBody, plugin::PluginApi};

use crate::models::{
    InitChannel, InitChannelResponse, MediaEvent, StateResponse, Track, UpdateState,
};

/// How far the seek forward and backward commands move, in seconds.
const SEEK_STEP: f64 = 10.0;

thread_local! {
    /// The media controls, owned by the main thread, which some platforms
    /// require for them.
    static CONTROLS: RefCell<Option<MediaControls>> = const { RefCell::new(None) };
}

/// Initializes the desktop player plugin.
///
/// Creates a new [`Player`] instance for desktop platforms.
#[must_use]
pub fn init<R: Runtime, C: DeserializeOwned>(
    app: &AppHandle<R>,
    _api: &PluginApi<R, C>,
) -> Player<R> {
    Player {
        app: app.clone(),
        playback: Arc::default(),
    }
}

/// What the media controls show, merged from partial state updates.
#[derive(Debug, Clone, Default)]
struct Playback {
    playing: bool,
    position: u16,
    seek: f64,
    tracks: Vec<Track>,
}

impl Playback {
    fn apply(&mut self, update: UpdateState) {
        if let Some(playing) = update.playing {
            self.playing = playing;
        }
        if let Some(position) = update.position {
            self.position = position;
        }
        if let Some(seek) = update.seek {
            self.seek = seek;
        }
        if let Some(playlist) = update.playlist {
            self.tracks = playlist.tracks;
        }
    }

    fn track(&self) -> Option<&Track> {
        self.tracks.get(usize::from(self.position))
    }
}

/// Desktop player implementation, backed by the OS media controls.
pub struct Player<R: Runtime> {
    app: AppHandle<R>,
    playback: Arc<Mutex<Playback>>,
}

impl<R: Runtime> Player<R> {
    /// Updates what the OS media controls show from a partial playback state.
    ///
    /// # Errors
    ///
    /// * If the update can't be handed to the main thread
    ///
    /// # Panics
    ///
    /// * If the playback state lock is poisoned
    #[allow(clippy::needless_pass_by_value)]
    pub fn update_state(&self, payload: UpdateState) -> crate::Result<StateResponse> {
        let playback = {
            let mut playback = self.playback.lock().unwrap();
            playback.apply(payload);
            playback.clone()
        };

        self.app.run_on_main_thread(move || {
            CONTROLS.with_borrow_mut(|controls| {
                if let Some(controls) = controls {
                    show_playback(controls, &playback);
                }
            });
        })?;

        Ok(StateResponse {})
    }

    /// Connects the OS media controls, sending their commands as
    /// [`MediaEvent`]s over the given channel.
    ///
    /// # Errors
    ///
    /// * If the setup can't be handed to the main thread
    #[allow(clippy::needless_pass_by_value)]
    pub fn init_channel(&self, payload: InitChannel) -> crate::Result<InitChannelResponse> {
        let channel = payload.channel;
        let playback = self.playback.clone();
        let app = self.app.clone();

        self.app.run_on_main_thread(move || {
            let config = PlatformConfig {
                dbus_name: "moosicbox",
                display_name: "MoosicBox",
                hwnd: window_handle(&app),
            };

            let mut controls = match MediaControls::new(config) {
                Ok(controls) => controls,
                Err(e) => {
                    log::error!("Failed to create the OS media controls: {e:?}");
                    return;
                }
            };

            if let Err(e) = controls.attach(move |event| {
                let Some(event) = media_event(&event, &playback.lock().unwrap()) else {
                    return;
                };
                let event = match serde_json::to_string(&event) {
                    Ok(event) => InvokeResponseBody::Json(event),
                    Err(e) => {
                        log::error!("Failed to serialize media event: {e:?}");
                        return;
                    }
                };
                if let Err(e) = channel.send(event) {
                    log::error!("Failed to send media event: {e:?}");
                }
            }) {
                log::error!("Failed to listen to the OS media controls: {e:?}");
                return;
            }

            CONTROLS.set(Some(controls));
        })?;

        Ok(InitChannelResponse {})
    }
}

/// Turns an OS media control command into the app's media event.
fn media_event(event: &MediaControlEvent, playback: &Playback) -> Option<MediaEvent> {
    let play = |play| MediaEvent {
        play: Some(play),
        ..MediaEvent::default()
    };
    let seek_to = |seconds: f64| MediaEvent {
        seek: Some(seconds.max(0.0)),
        ..MediaEvent::default()
    };
    let step = |direction: &SeekDirection| -> f64 {
        match direction {
            SeekDirection::Forward => 1.0,
            SeekDirection::Backward => -1.0,
        }
    };

    Some(match event {
        MediaControlEvent::Play => play(true),
        MediaControlEvent::Pause | MediaControlEvent::Stop => play(false),
        MediaControlEvent::Toggle => play(!playback.playing),
        MediaControlEvent::Next => MediaEvent {
            next_track: Some(true),
            ..MediaEvent::default()
        },
        MediaControlEvent::Previous => MediaEvent {
            prev_track: Some(true),
            ..MediaEvent::default()
        },
        MediaControlEvent::SetPosition(MediaPosition(position)) => seek_to(position.as_secs_f64()),
        MediaControlEvent::Seek(direction) => {
            seek_to(step(direction).mul_add(SEEK_STEP, playback.seek))
        }
        MediaControlEvent::SeekBy(direction, amount) => {
            seek_to(step(direction).mul_add(amount.as_secs_f64(), playback.seek))
        }
        _ => return None,
    })
}

/// Shows the current track and whether it's playing in the media controls.
fn show_playback(controls: &mut MediaControls, playback: &Playback) {
    let track = playback.track();
    let metadata = MediaMetadata {
        title: track.map(|x| x.title.as_str()),
        album: track.map(|x| x.album.as_str()),
        artist: track.map(|x| x.artist.as_str()),
        cover_url: track.and_then(|x| x.album_cover.as_deref()),
        duration: track.map(|x| Duration::from_secs_f64(x.duration.max(0.0))),
    };
    if let Err(e) = controls.set_metadata(metadata) {
        log::error!("Failed to set media metadata: {e:?}");
    }

    let progress = Some(MediaPosition(Duration::from_secs_f64(
        playback.seek.max(0.0),
    )));
    let status = match (track, playback.playing) {
        (None, _) => MediaPlayback::Stopped,
        (Some(_), true) => MediaPlayback::Playing { progress },
        (Some(_), false) => MediaPlayback::Paused { progress },
    };
    if let Err(e) = controls.set_playback(status) {
        log::error!("Failed to set media playback: {e:?}");
    }
}

/// The main window's native handle, which Windows needs for its media
/// controls.
#[cfg(target_os = "windows")]
fn window_handle<R: Runtime>(app: &AppHandle<R>) -> Option<*mut std::ffi::c_void> {
    use tauri::Manager as _;

    app.get_webview_window("main")
        .and_then(|window| window.hwnd().ok())
        .map(|hwnd| hwnd.0)
}

/// The main window's native handle, which only Windows needs.
#[cfg(not(target_os = "windows"))]
const fn window_handle<R: Runtime>(_app: &AppHandle<R>) -> Option<*mut std::ffi::c_void> {
    None
}
