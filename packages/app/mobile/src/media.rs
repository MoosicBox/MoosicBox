//! The phone's own media controls (Android's media notification and lock
//! screen, iOS's Now Playing) through `hyperchad_media_session`: the app's
//! playback state goes to them, and their commands act on the session wherever
//! it plays, as the desktop's media keys do.

use std::fmt::Write as _;

use hyperchad_media_session::{Command, Item, Update};
use moosicbox_app_native::STATE;
use moosicbox_media_models::{ArtworkRef, Playable as _};
use moosicbox_session::models::{ApiSession, ApiUpdateSession};

/// The size the media controls show an item's artwork at.
const ARTWORK_SIZE: u16 = 300;

/// Adds the listeners that keep the media controls up to date to `state`, and
/// acts on their commands.
#[must_use]
pub fn with_listeners(state: moosicbox_app_state::AppState) -> moosicbox_app_state::AppState {
    hyperchad_media_session::on_command(|command| {
        crate::runtime().spawn(async move {
            if let Err(e) = media_command(command).await {
                log::error!("media: {e:?}");
            }
        });
    });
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

/// The media controls' entry for a queued item: its title, its subtitle as the
/// artist and its artwork, from the server.
fn item(item: &moosicbox_media_models::ApiMediaItem, url: &str, query: &str) -> Item {
    let (number, album) = item.as_track().map_or((0, String::new()), |track| {
        (track.number, track.album.clone())
    });
    Item {
        id: item.media_ref().to_string(),
        number,
        title: item.title().to_string(),
        album,
        artwork_url: item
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
    hyperchad_media_session::update(&Update {
        playing: Some(session.playing),
        position: session.position.map(u32::from),
        seek: session.seek,
        volume: session.volume,
        queue: Some(
            session
                .playlist
                .items
                .iter()
                .map(|entry| item(entry, &url, &query))
                .collect(),
        ),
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
    hyperchad_media_session::update(&Update {
        playing: update.sets_playing(),
        position: update.position.map(u32::from),
        seek: update.seek,
        volume: update.volume,
        queue: update.playlist.as_ref().map(|playlist| {
            playlist
                .items
                .iter()
                .map(|entry| item(entry, &url, &query))
                .collect()
        }),
    });
}

/// Acts on a command from the media controls, as the Tauri app does.
async fn media_command(command: Command) -> Result<(), moosicbox_app_state::AppStateError> {
    use hyperchad::actions::logic::Value;
    use moosicbox_app_native::actions::handle_action;
    use moosicbox_app_native_ui::Action;

    let session = STATE.get_current_session().await;
    match command {
        Command::Play | Command::Pause => {
            let play = command == Command::Play;
            if session
                .as_ref()
                .is_some_and(|session| session.playing != play)
            {
                handle_action(Action::TogglePlayback, None).await?;
            }
        }
        Command::Next => handle_action(Action::NextTrack, None).await?,
        Command::Previous => handle_action(Action::PreviousTrack, None).await?,
        Command::Seek(seek) => {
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
    }
    Ok(())
}
