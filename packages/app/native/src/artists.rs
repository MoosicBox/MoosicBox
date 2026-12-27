//! An artist's albums, as the artist's page lists them and as playing the
//! artist plays them.

use std::{collections::BTreeSet, time::Duration};

use futures_util::{
    StreamExt as _,
    future::{join_all, try_join},
    stream,
};
use moosicbox_app_native_ui::artists::{ArtistSection, artist_sections};
use moosicbox_app_state::AppStateError;
use moosicbox_media_api_api::models::ApiMediaApi;
use moosicbox_media_models::ApiMediaItem;
use moosicbox_music_models::{
    AlbumType, ApiSource,
    api::{ApiAlbum, ApiArtist},
    id::Id,
};
use moosicbox_paging::Page;
use switchy::time::Instant;
use switchy_async::time::timeout;

use crate::routes::{CLIENT, RouteError, album_music_api, server_host, server_json};

/// How many albums a request asks for.
const ALBUMS_PAGE: u32 = 100;

/// How many requests for an artist's music are made to a source at once.
const REQUESTS_AT_ONCE: usize = 4;

/// Fetches the artist `artist_id` of `source` from the server at `host`.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if the request fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch_artist(
    host: &str,
    artist_id: &str,
    source: Option<&ApiSource>,
) -> Result<ApiArtist, RouteError> {
    server_json(
        CLIENT
            .get(&format!("{host}/menu/artist"))
            .query_param("artistId", artist_id)
            .query_param_opt("source", source.map(AsRef::as_ref)),
    )
    .await
}

/// Fetches all of an artist's albums of `album_type` from `source`, as the
/// artist's page lists them.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if a request fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch_albums(
    host: &str,
    artist_id: &str,
    source: &ApiSource,
    album_type: AlbumType,
) -> Result<Vec<ApiAlbum>, RouteError> {
    let mut albums = vec![];
    let mut offset = 0;
    loop {
        let page: Page<ApiAlbum> = server_json(
            CLIENT
                .get(&format!("{host}/menu/albums"))
                .query_param("artistId", artist_id)
                .query_param("source", source.as_ref())
                .query_param("albumType", album_type.as_ref())
                .query_param("offset", &offset.to_string())
                .query_param("limit", &ALBUMS_PAGE.to_string()),
        )
        .await?;
        let more = page.has_more() && !page.items().is_empty();
        offset = page.offset() + page.limit();
        albums.extend(page.into_items());
        if !more {
            return Ok(albums);
        }
    }
}

/// An artist's tracks ([`fetch_tracks`]).
#[derive(Debug, Default, PartialEq)]
pub struct ArtistTracks {
    /// The tracks, album by album.
    pub tracks: Vec<ApiMediaItem>,
    /// Whether music from another source couldn't be loaded.
    pub incomplete: bool,
}

/// How long an artist's music may take to load.
#[derive(Debug, Clone, Copy)]
pub struct TimeLimits {
    /// How long the artist's own source may leave the app waiting for the
    /// next answer. A big library may take longer altogether.
    pub own_source: Duration,
    /// How long another source has for all of its music, while the rest
    /// waits for it.
    pub other_source: Duration,
}

impl Default for TimeLimits {
    fn default() -> Self {
        Self {
            own_source: Duration::from_secs(30),
            other_source: Duration::from_secs(10),
        }
    }
}

/// Fetches the tracks of everything on an artist's page, in its order.
///
/// What another source than the artist's own fails to answer, or not in time,
/// is left out, like on the page, where its sections stay away. A source the
/// server doesn't have (anymore) has nothing to leave out.
///
/// # Errors
///
/// * If the artist or its music from its own source can't be loaded, or not
///   within `limits`
pub async fn fetch_tracks(
    artist_id: &Id,
    source: &ApiSource,
    limits: TimeLimits,
) -> Result<ArtistTracks, AppStateError> {
    let host = server_host().await.map_err(failure)?;
    let artist = {
        let artist_id = artist_id.to_string();
        let artist = fetch_artist(&host, &artist_id, Some(source));
        timeout(limits.own_source, artist)
            .await
            .map_err(|_| too_slow())?
            .map_err(failure)?
    };

    let sections = artist_sections(&artist);
    let mut own = vec![];
    let mut others = vec![];
    for sections in sections.chunk_by(|a, b| a.source == b.source) {
        if sections[0].source == artist.api_source {
            own.extend_from_slice(sections);
        } else {
            others.push(sections.to_vec());
        }
    }

    let others = other_sources_tracks(host.clone(), others, limits.other_source);
    let own = source_tracks(host, own, Patience::ForEachAnswer(limits.own_source));
    let (mut all, others) = try_join(own, async { Ok(others.await) }).await?;
    all.tracks.extend(others.tracks);
    all.incomplete |= others.incomplete;
    Ok(all)
}

/// What other sources than the artist's own have in `time`, by source.
async fn other_sources_tracks(
    host: String,
    sources: Vec<Vec<ArtistSection>>,
    time: Duration,
) -> ArtistTracks {
    let mut all = ArtistTracks::default();
    if sources.is_empty() {
        return all;
    }

    let patience = Patience::Until(Instant::now() + time);
    let served = match timeout(patience.left(), served_sources(&host)).await {
        Ok(Ok(served)) => Some(served),
        // Each is asked for its music then
        failed => {
            log::warn!("Couldn't load which sources the server has: {failed:?}");
            None
        }
    };

    let mut loading = vec![];
    for sections in sources {
        let source = &sections[0].source;
        if served.as_ref().is_some_and(|x| !x.contains(source)) {
            log::debug!("The server doesn't have {source:?} anymore");
            continue;
        }
        loading.push(source_tracks(host.clone(), sections, patience));
    }
    for loaded in join_all(loading).await {
        match loaded {
            Ok(loaded) => {
                all.tracks.extend(loaded.tracks);
                all.incomplete |= loaded.incomplete;
            }
            Err(e) => {
                log::warn!("Leaving out music of another source: {e:?}");
                all.incomplete = true;
            }
        }
    }
    all
}

/// The sources the server has for the profile.
async fn served_sources(host: &str) -> Result<BTreeSet<ApiSource>, AppStateError> {
    let sources: Page<ApiMediaApi> = server_json(CLIENT.get(&format!("{host}/media-api")))
        .await
        .map_err(failure)?;
    Ok(sources
        .into_items()
        .iter()
        .filter_map(|x| x.id.parse().ok())
        .collect())
}

/// How long to wait for a source, and what for.
#[derive(Clone, Copy)]
enum Patience {
    /// The artist's own source: it has so long for each answer, and nothing
    /// may be missing.
    ForEachAnswer(Duration),
    /// Another source: what isn't there by then is left out, as is what fails.
    Until(Instant),
}

impl Patience {
    fn left(self) -> Duration {
        match self {
            Self::ForEachAnswer(time) => time,
            Self::Until(end) => end.saturating_duration_since(Instant::now()),
        }
    }
}

/// The tracks of an artist's `sections`, all from one source.
async fn source_tracks(
    host: String,
    sections: Vec<ArtistSection>,
    patience: Patience,
) -> Result<ArtistTracks, AppStateError> {
    let mut incomplete = false;
    let mut left_out = |e: AppStateError| {
        if matches!(patience, Patience::ForEachAnswer(_)) {
            return Err(e);
        }
        log::warn!("Leaving out music of another source: {e:?}");
        incomplete = true;
        Ok(())
    };

    let mut loading = stream::iter(sections)
        .map(|section| {
            let host = host.clone();
            async move {
                let artist_id = section.artist_id.to_string();
                fetch_albums(&host, &artist_id, &section.source, section.album_type)
                    .await
                    .map(|albums| (section.source, albums))
                    .map_err(failure)
            }
        })
        .buffered(REQUESTS_AT_ONCE);
    let mut albums = vec![];
    loop {
        match timeout(patience.left(), loading.next()).await {
            Ok(Some(Ok((source, section)))) => {
                albums.extend(section.into_iter().map(|x| (source.clone(), x.album_id)));
            }
            Ok(Some(Err(e))) => left_out(e)?,
            Ok(None) => break,
            // What's after it is left out as well
            Err(_) => {
                left_out(too_slow())?;
                break;
            }
        }
    }
    drop(loading);

    let mut loading =
        stream::iter(albums)
            .map(|(source, album_id)| async move {
                album_tracks(&source, &album_id).await.map_err(failure)
            })
            .buffered(REQUESTS_AT_ONCE);
    let mut tracks = vec![];
    loop {
        match timeout(patience.left(), loading.next()).await {
            Ok(Some(Ok(album))) => tracks.extend(album),
            Ok(Some(Err(e))) => left_out(e)?,
            Ok(None) => break,
            Err(_) => {
                left_out(too_slow())?;
                break;
            }
        }
    }

    Ok(ArtistTracks { tracks, incomplete })
}

fn too_slow() -> AppStateError {
    AppStateError::unknown("the source takes too long to answer")
}

/// A failed request's error, for futures that are `Send` ([`RouteError`] isn't).
#[allow(clippy::needless_pass_by_value)]
fn failure(error: RouteError) -> AppStateError {
    AppStateError::unknown(error.to_string())
}

/// The tracks of an album's first version.
async fn album_tracks(source: &ApiSource, album_id: &Id) -> Result<Vec<ApiMediaItem>, RouteError> {
    let api = album_music_api(source).await?;
    let versions = api.album_versions(album_id, None, None).await?;
    Ok(versions
        .into_items()
        .into_iter()
        .next()
        .map_or_default(|version| version.tracks.into_iter().map(Into::into).collect()))
}
