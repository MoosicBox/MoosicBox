//! The now playing page's lyrics: fetched from the server for the current
//! track when the page shows them, and followed along as the track plays.
//!
//! The lyrics last shown are kept with the line drawn as being sung, so a
//! session's progress updates only draw the lines again when another line is
//! being sung.

use std::sync::{Arc, Mutex, PoisonError};

use hyperchad::{renderer::Content, router::RouteRequest, template::Containers};
use moosicbox_app_native_ui::{
    albums::encode_query_value,
    lyrics::{lyrics_lines, lyrics_panel},
    state::State,
};
use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id, lyrics::Lyrics};
use switchy::http::models::Method;

use crate::{
    STATE, convert_state,
    routes::{CLIENT, ForServer as _, RouteError, require_ready_connection},
};

/// The lyrics last shown, and the line drawn as being sung.
struct Shown {
    /// The track they're for: its source and its ID there.
    track: (ApiSource, Id),
    /// The track's lyrics, if it has any.
    lyrics: Option<Arc<Lyrics>>,
    /// The line drawn as being sung.
    line: Option<usize>,
}

static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

/// The track playing in `state`.
fn current_track(state: &State) -> Option<&ApiTrack> {
    let playback = state.player.playback.as_ref()?;
    playback.tracks.get(usize::from(playback.position))
}

/// Identifies `track` across sources.
fn track_key(track: &ApiTrack) -> (ApiSource, Id) {
    (track.api_source.clone(), track.track_id.clone())
}

/// Fetches `track`'s lyrics from the server at `host`.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if the request fails, or its answer isn't lyrics
/// * [`RouteError::RouteFailed`] if the server answers with an error
async fn fetch_lyrics(host: &str, track: &ApiTrack) -> Result<Option<Lyrics>, RouteError> {
    let response = CLIENT
        .get(&format!(
            "{host}/music-api/lyrics?trackId={}&source={}",
            encode_query_value(&track.track_id.to_string()),
            encode_query_value(track.api_source.as_ref()),
        ))
        .for_server()
        .send()
        .await?;

    // The track has no lyrics
    if response.status() == switchy::http::models::StatusCode::NotFound {
        return Ok(None);
    }
    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(Some(response.json().await?))
}

/// Handles the now playing page's lyrics panel: the current track's lyrics,
/// if it has any, at the line being sung.
///
/// Lyrics that can't be fetched leave the panel empty.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::BackendUnavailable`] if the server isn't ready
/// * [`RouteError::MissingConnection`] if no server connection is configured
pub async fn lyrics_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    let Some(track) = current_track(&state) else {
        return Ok(Content::builder()
            .with_fragments(lyrics_panel(None, 0.0))
            .build());
    };
    let host = require_ready_connection(&state)?.api_url.clone();
    let key = track_key(track);

    let shown = SHOWN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|shown| shown.track == key)
        .map(|shown| shown.lyrics.clone());
    let lyrics = match shown {
        Some(lyrics) => lyrics,
        None => match fetch_lyrics(&host, track).await {
            Ok(lyrics) => lyrics.map(Arc::new),
            Err(e) => {
                log::warn!("Couldn't fetch the lyrics of {key:?}: {e:?}");
                return Ok(Content::builder()
                    .with_fragments(lyrics_panel(None, 0.0))
                    .build());
            }
        },
    };

    let seek = state.player.playback.as_ref().map_or(0.0, |x| x.seek);
    let line = lyrics.as_ref().and_then(|lyrics| lyrics.line_at(seek));
    *SHOWN.lock().unwrap_or_else(PoisonError::into_inner) = Some(Shown {
        track: key,
        lyrics: lyrics.clone(),
        line,
    });

    Ok(Content::builder()
        .with_fragments(lyrics_panel(lyrics.as_deref(), seek))
        .build())
}

/// The lyrics' lines drawn again, when the current track's synced lyrics are
/// shown and another line is being sung than the one drawn as sung.
#[must_use]
pub fn follow(state: &State) -> Option<Containers> {
    let playback = state.player.playback.as_ref()?;
    let track = current_track(state)?;
    let (lyrics, line) = sing(&track_key(track), playback.seek)?;

    Some(lyrics_lines(&lyrics, line))
}

/// Marks the line being sung `seek` seconds into `track` as drawn, if its
/// lyrics are shown and it isn't drawn yet.
///
/// Returns the lyrics, and the line being sung.
fn sing(track: &(ApiSource, Id), seek: f64) -> Option<(Arc<Lyrics>, Option<usize>)> {
    let mut guard = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let shown = guard.as_mut().filter(|shown| &shown.track == track)?;
    let lyrics = shown.lyrics.clone()?;
    let line = lyrics.line_at(seek);
    if line == shown.line {
        return None;
    }
    shown.line = line;
    drop(guard);

    Some((lyrics, line))
}

#[cfg(test)]
mod tests {
    use moosicbox_app_native_ui::state::{PlaybackState, PlayerState};
    use moosicbox_music_models::lyrics::LyricsSource;
    use moosicbox_session_models::RepeatMode;

    use super::*;

    fn track(id: &str) -> ApiTrack {
        ApiTrack {
            track_id: Id::String(id.into()),
            api_source: ApiSource::register("LyricsFollowTest", "Lyrics Follow Test"),
            ..ApiTrack::default()
        }
    }

    fn state(track_id: &str, seek: f64) -> State {
        State {
            player: PlayerState {
                playback: Some(PlaybackState {
                    session_id: 1,
                    playing: true,
                    position: 0,
                    seek,
                    volume: 1.0,
                    tracks: vec![track(track_id)],
                    repeat: RepeatMode::Off,
                    shuffle: false,
                    buffering: false,
                }),
            },
            ..State::default()
        }
    }

    fn show(track_id: &str, lyrics: &str, line: Option<usize>) {
        *SHOWN.lock().unwrap() = Some(Shown {
            track: track_key(&track(track_id)),
            lyrics: Lyrics::parse(lyrics, LyricsSource::File).map(Arc::new),
            line,
        });
    }

    /// The tests share the lyrics shown, so they run as one.
    #[test]
    fn follows_along_with_the_shown_lyrics() {
        let synced = "[00:10.00]One\n[00:20.00]Two";

        // Drawn again only when another line is being sung
        show("a", synced, Some(0));
        assert_eq!(follow(&state("a", 12.0)), None);
        let lines = follow(&state("a", 21.0)).expect("the second line is sung");
        let html: String = lines.iter().map(ToString::to_string).collect();
        assert!(html.contains("ScrollIntoView"), "{html}");
        assert_eq!(follow(&state("a", 22.0)), None);

        // Seeking back to before the first line
        assert!(follow(&state("a", 1.0)).is_some());

        // Another track's lyrics are left alone until they're loaded
        assert_eq!(follow(&state("b", 21.0)), None);

        // Plain lyrics have no line being sung
        show("a", "One\nTwo", None);
        assert_eq!(follow(&state("a", 21.0)), None);

        // Neither do tracks without lyrics
        show("a", "", None);
        assert_eq!(follow(&state("a", 21.0)), None);
    }
}
