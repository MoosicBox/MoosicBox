#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "api")]
//! `GET /music-api/lyrics`: a track's lyrics from its source.

use std::{collections::BTreeMap, sync::Arc};

use actix_web::{App, http::StatusCode, test};
use moosicbox_menu_models::AlbumVersion;
use moosicbox_music_api::{
    Error, MusicApi, TrackOrId,
    models::{
        AlbumOrder, AlbumOrderDirection, AlbumsRequest, ArtistOrder, ArtistOrderDirection,
        MediaQualityRequest, MediaStreamSource, TrackOrder, TrackOrderDirection,
    },
};
use moosicbox_music_models::{
    Album, AlbumType, ApiSource, Artist, PlaybackQuality, Track,
    id::Id,
    lyrics::{Lyrics, LyricsSource},
};
use moosicbox_paging::{PagingResponse, PagingResult};

/// A source whose track `1` has synced lyrics, and no other track any.
struct LyricsMusicApi {
    source: ApiSource,
}

#[async_trait::async_trait]
impl MusicApi for LyricsMusicApi {
    fn source(&self) -> &ApiSource {
        &self.source
    }

    async fn track_lyrics(&self, track_id: &Id) -> Result<Option<Lyrics>, Error> {
        Ok((track_id == &Id::String("1".into())).then(|| {
            Lyrics::parse(
                "[00:01.00]One\n[00:02.00]Two",
                LyricsSource::Service {
                    name: "Test".into(),
                },
            )
            .unwrap()
        }))
    }

    async fn artists(
        &self,
        _offset: Option<u32>,
        _limit: Option<u32>,
        _order: Option<ArtistOrder>,
        _order_direction: Option<ArtistOrderDirection>,
    ) -> PagingResult<Artist, Error> {
        Ok(PagingResponse::empty())
    }

    async fn artist(&self, _artist_id: &Id) -> Result<Option<Artist>, Error> {
        Ok(None)
    }

    async fn add_artist(&self, _artist_id: &Id) -> Result<(), Error> {
        Ok(())
    }

    async fn remove_artist(&self, _artist_id: &Id) -> Result<(), Error> {
        Ok(())
    }

    async fn albums(&self, _request: &AlbumsRequest) -> PagingResult<Album, Error> {
        Ok(PagingResponse::empty())
    }

    async fn album(&self, _album_id: &Id) -> Result<Option<Album>, Error> {
        Ok(None)
    }

    async fn album_versions(
        &self,
        _album_id: &Id,
        _offset: Option<u32>,
        _limit: Option<u32>,
    ) -> PagingResult<AlbumVersion, Error> {
        Ok(PagingResponse::empty())
    }

    async fn artist_albums(
        &self,
        _artist_id: &Id,
        _album_type: Option<AlbumType>,
        _offset: Option<u32>,
        _limit: Option<u32>,
        _order: Option<AlbumOrder>,
        _order_direction: Option<AlbumOrderDirection>,
    ) -> PagingResult<Album, Error> {
        Ok(PagingResponse::empty())
    }

    async fn add_album(&self, _album_id: &Id) -> Result<(), Error> {
        Ok(())
    }

    async fn remove_album(&self, _album_id: &Id) -> Result<(), Error> {
        Ok(())
    }

    async fn tracks(
        &self,
        _track_ids: Option<&[Id]>,
        _offset: Option<u32>,
        _limit: Option<u32>,
        _order: Option<TrackOrder>,
        _order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<Track, Error> {
        Ok(PagingResponse::empty())
    }

    async fn track(&self, _track_id: &Id) -> Result<Option<Track>, Error> {
        Ok(None)
    }

    async fn album_tracks(
        &self,
        _album_id: &Id,
        _offset: Option<u32>,
        _limit: Option<u32>,
        _order: Option<TrackOrder>,
        _order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<Track, Error> {
        Ok(PagingResponse::empty())
    }

    async fn add_track(&self, _track_id: &Id) -> Result<(), Error> {
        Ok(())
    }

    async fn remove_track(&self, _track_id: &Id) -> Result<(), Error> {
        Ok(())
    }

    async fn media_source(
        &self,
        _track: TrackOrId,
        _quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        Ok(None)
    }

    async fn media_size(
        &self,
        _track: TrackOrId,
        _source: &MediaStreamSource,
        _quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error> {
        Ok(None)
    }
}

const PROFILE: &str = "lyrics-endpoint-test";

fn source() -> ApiSource {
    ApiSource::register("LyricsTest", "Lyrics Test")
}

fn register() {
    // The server knows the library's source from the start
    let _ = ApiSource::register_library();
    let api: Arc<Box<dyn MusicApi>> = Arc::new(Box::new(LyricsMusicApi { source: source() }));
    moosicbox_music_api::profiles::PROFILES.upsert(
        PROFILE.to_string(),
        Arc::new(BTreeMap::from([(source(), api)])),
    );
    moosicbox_profiles::PROFILES.add(PROFILE.to_string());
}

async fn get(uri: &str) -> actix_web::dev::ServiceResponse {
    register();
    let app = test::init_service(
        App::new().service(moosicbox_music_api_api::api::bind_services(
            actix_web::web::scope("/music-api"),
        )),
    )
    .await;
    let request = test::TestRequest::get()
        .uri(uri)
        .insert_header(("moosicbox-profile", PROFILE))
        .to_request();
    test::call_service(&app, request).await
}

#[actix_web::test]
async fn returns_a_tracks_synced_lyrics() {
    let response = get(&format!("/music-api/lyrics?trackId=1&source={}", source())).await;
    assert_eq!(response.status(), StatusCode::OK);

    let body: serde_json::Value = test::read_body_json(response).await;
    assert_eq!(
        body,
        serde_json::json!({
            "source": { "type": "SERVICE", "name": "Test" },
            "synced": true,
            "lines": [
                { "time": 1.0, "text": "One" },
                { "time": 2.0, "text": "Two" },
            ],
        })
    );
}

#[actix_web::test]
async fn a_track_without_lyrics_is_not_found() {
    let response = get(&format!("/music-api/lyrics?trackId=2&source={}", source())).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[actix_web::test]
async fn a_source_the_profile_doesnt_have_is_not_found() {
    let response = get("/music-api/lyrics?trackId=1&source=Library").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[actix_web::test]
async fn an_unknown_source_is_a_bad_request() {
    let response = get("/music-api/lyrics?trackId=1&source=Nowhere").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn a_library_track_id_must_be_a_number() {
    let response = get("/music-api/lyrics?trackId=abc").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
