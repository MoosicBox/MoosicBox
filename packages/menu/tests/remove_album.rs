//! Albums added from fake music services, and removed again one service at a
//! time.

use std::sync::Arc;

use moosicbox_library::db;
use moosicbox_library_music_api::LibraryMusicApi;
use moosicbox_media_api::test_utils::FakeMusicApi;
use moosicbox_menu::library::albums::{RemoveAlbumError, add_album, remove_album};
use moosicbox_music_models::{Album, ApiSource, Track, id::Id};
use pretty_assertions::assert_eq;
use switchy_database::{
    DatabaseValue, Row, profiles::LibraryDatabase, query::FilterableQuery as _,
};

/// A library, and the config folder its search index is in.
struct Library {
    db: LibraryDatabase,
    api: LibraryMusicApi,
    _config: tempfile::TempDir,
}

impl Library {
    async fn new() -> Self {
        let config = tempfile::tempdir().unwrap();
        moosicbox_config::set_root_dir(config.path().to_path_buf());

        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library_sqlite(&*db)
            .await
            .unwrap();
        let db = LibraryDatabase::from(Arc::new(db));
        moosicbox_library::reindex_global_search_index(&db)
            .await
            .unwrap();

        Self {
            api: LibraryMusicApi::new(db.clone()),
            db,
            _config: config,
        }
    }

    async fn add(&self, service: &FakeMusicApi) -> u64 {
        add_album(service, &self.api, &self.db, &album_id())
            .await
            .unwrap()
            .id
    }

    async fn remove(&self, service: &FakeMusicApi) {
        remove_album(service, &self.api, &self.db, &album_id())
            .await
            .unwrap();
    }

    /// The album's tracks and the services it's linked to, as listed.
    async fn album(&self, id: u64) -> Option<(Vec<String>, Vec<String>)> {
        let album = db::get_album(&self.db, ApiSource::library_ref(), &id.into())
            .await
            .unwrap()?;
        let mut tracks = db::get_album_tracks(&self.db, &id.into())
            .await
            .unwrap()
            .into_iter()
            .map(|x| x.title)
            .collect::<Vec<_>>();
        tracks.sort();
        let services = album
            .album_sources
            .iter()
            .filter(|x| !x.source.is_library())
            .map(|x| x.source.to_string())
            .collect();
        Some((tracks, services))
    }

    /// The services with links to albums or tracks, and to how many of them.
    async fn links(&self) -> Vec<(String, usize)> {
        let mut links = std::collections::BTreeMap::new();
        for row in self
            .db
            .select("api_sources")
            .columns(&["source"])
            .where_not_eq("entity_type", "artists")
            .execute(&*self.db)
            .await
            .unwrap()
        {
            let source = row.get("source").unwrap().as_str().unwrap().to_string();
            *links.entry(source).or_default() += 1;
        }
        links.into_iter().collect()
    }

    /// Adds a track of a local file to the album, with `column` set to `value`.
    async fn add_local_track(&self, album_id: u64, column: &str, value: DatabaseValue) {
        self.db
            .insert("tracks")
            .value("album_id", album_id)
            .value("number", 1)
            .value("title", "Local")
            .value("duration", 1.0)
            .value("file", "/music/local.flac")
            .value("format", "FLAC")
            .value("source", "LOCAL")
            .value(column, value)
            .execute(&*self.db)
            .await
            .unwrap();
    }

    /// Queues every track of the library in a session, and a video and
    /// another service's track that have the first one's ID.
    async fn queue_all(&self) {
        self.db
            .insert("session_playlists")
            .value("id", 1)
            .execute(&*self.db)
            .await
            .unwrap();
        let tracks = self
            .db
            .select("tracks")
            .columns(&["id", "title"])
            .execute(&*self.db)
            .await
            .unwrap();
        let id_of = |row: &Row| row.get("id").unwrap().as_u64().unwrap().to_string();
        let queued = tracks
            .iter()
            .map(|x| {
                let title = x.get("title").unwrap().as_str().unwrap().to_string();
                ("TRACK", "Library", id_of(x), title)
            })
            .chain([
                ("VIDEO", "Library", id_of(&tracks[0]), "Video".into()),
                ("TRACK", "Other", id_of(&tracks[0]), "Other".into()),
            ]);
        for (kind, source, id, title) in queued {
            self.db
                .insert("session_playlist_items")
                .value("session_playlist_id", 1)
                .value("media_type", kind)
                .value("media_id", id)
                .value("api_source", source)
                .value("data", title)
                .execute(&*self.db)
                .await
                .unwrap();
        }
    }

    /// The titles queued by [`Self::queue_all`] that are still queued.
    async fn queued(&self) -> Vec<String> {
        let mut titles = self
            .db
            .select("session_playlist_items")
            .columns(&["data"])
            .execute(&*self.db)
            .await
            .unwrap()
            .iter()
            .map(|x| x.get("data").unwrap().as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        titles.sort();
        titles
    }

    /// Gives the library's first track another title, and returns its ID.
    #[cfg(feature = "api")]
    async fn rename_a_track(&self, title: &str) -> Id {
        let id = self
            .db
            .select("tracks")
            .columns(&["id"])
            .sort("id", switchy_database::query::SortDirection::Asc)
            .execute_first(&*self.db)
            .await
            .unwrap()
            .and_then(|x| x.get("id")?.as_u64())
            .unwrap();
        self.db
            .update("tracks")
            .value("title", title)
            .where_eq("id", id)
            .execute(&*self.db)
            .await
            .unwrap();
        id.into()
    }

    /// Whether the row `id` of `table` is marked missing.
    async fn is_missing(&self, table: &str, id: u64) -> bool {
        let row = self
            .db
            .select(table)
            .columns(&["missing_since"])
            .where_eq("id", id)
            .execute_first(&*self.db)
            .await
            .unwrap()
            .unwrap();
        !row.get("missing_since").unwrap().is_null()
    }
}

fn album_id() -> Id {
    "album".into()
}

/// A service with the album, which has two tracks named after the service.
fn service(name: &str) -> FakeMusicApi {
    let source = ApiSource::register(name, name);
    let tracks = [1, 2].map(|number| Track {
        id: format!("track-{number}").into(),
        number,
        title: format!("{name} {number}"),
        album: "Zanzibar".to_string(),
        album_id: album_id(),
        artist: "Artist".to_string(),
        artist_id: "artist".into(),
        track_source: source.clone().into(),
        api_source: source.clone(),
        ..Default::default()
    });
    let album = Album {
        id: album_id(),
        title: "Zanzibar".to_string(),
        artist: "Artist".to_string(),
        artist_id: "artist".into(),
        album_source: source.clone().into(),
        api_source: source.clone(),
        ..Default::default()
    };

    FakeMusicApi::new(source)
        .with_albums(vec![album])
        .with_tracks(tracks.to_vec())
}

/// How many albums and tracks searching for the album finds.
fn found() -> usize {
    moosicbox_search::global_search("Zanzibar", None, Some(100))
        .unwrap()
        .results
        .len()
}

fn strings<const N: usize>(strings: [&str; N]) -> Vec<String> {
    strings.map(ToString::to_string).to_vec()
}

#[test_log::test(switchy_async::test(no_simulator))]
#[serial_test::serial]
async fn an_album_goes_one_service_at_a_time_and_comes_back_clean() {
    let library = Library::new().await;
    let (one, two) = (service("RemoveOne"), service("RemoveTwo"));

    let id = library.add(&one).await;
    assert_eq!(library.add(&two).await, id);
    assert_eq!(
        library.album(id).await,
        Some((
            strings(["RemoveOne 1", "RemoveOne 2", "RemoveTwo 1", "RemoveTwo 2"]),
            strings(["RemoveOne", "RemoveTwo"]),
        ))
    );
    assert_eq!(found(), 5);

    library.remove(&one).await;
    let only_two = Some((
        strings(["RemoveTwo 1", "RemoveTwo 2"]),
        strings(["RemoveTwo"]),
    ));
    assert_eq!(library.album(id).await, only_two);
    assert_eq!(library.links().await, [("RemoveTwo".to_string(), 3)]);
    assert_eq!(found(), 3);

    // It's not that service's album any more
    let again = remove_album(&one, &library.api, &library.db, &album_id()).await;
    assert!(matches!(again, Err(RemoveAlbumError::NoAlbum)));
    assert_eq!(library.album(id).await, only_two);

    library.remove(&two).await;
    assert_eq!(library.album(id).await, None);
    assert_eq!(library.links().await, []);
    assert_eq!(found(), 0);

    // The database may reuse the IDs of what was removed
    let id = library.add(&one).await;
    assert_eq!(
        library.album(id).await,
        Some((
            strings(["RemoveOne 1", "RemoveOne 2"]),
            strings(["RemoveOne"]),
        ))
    );
    assert_eq!(library.links().await, [("RemoveOne".to_string(), 3)]);
    assert_eq!(found(), 3);
}

#[test_log::test(switchy_async::test(no_simulator))]
#[serial_test::serial]
async fn an_album_stays_for_its_local_tracks_even_hidden_ones() {
    let library = Library::new().await;
    let service = service("RemoveBesideLocal");

    let id = library.add(&service).await;
    library.add_local_track(id, "hidden", true.into()).await;
    // A hidden track of the service goes all the same
    library
        .db
        .update("tracks")
        .value("hidden", true)
        .where_eq("title", "RemoveBesideLocal 1")
        .execute(&*library.db)
        .await
        .unwrap();

    library.remove(&service).await;

    assert_eq!(library.album(id).await, Some((vec![], vec![])));
    let tracks = library
        .db
        .select("tracks")
        .columns(&["title"])
        .execute(&*library.db)
        .await
        .unwrap()
        .iter()
        .filter_map(|x| x.get("title"))
        .collect::<Vec<_>>();
    assert_eq!(tracks, [DatabaseValue::String("Local".to_string())]);
}

#[test_log::test(switchy_async::test(no_simulator))]
#[serial_test::serial]
async fn only_the_services_tracks_leave_the_queues() {
    let library = Library::new().await;
    let (one, two) = (service("QueueOne"), service("QueueTwo"));
    let id = library.add(&one).await;
    library.add(&two).await;
    library.queue_all().await;
    let all = strings([
        "Other",
        "QueueOne 1",
        "QueueOne 2",
        "QueueTwo 1",
        "QueueTwo 2",
        "Video",
    ]);
    assert_eq!(library.queued().await, all);

    // If the queues can't be changed, nothing is removed, so it can be tried again
    let album = library.album(id).await;
    library
        .db
        .exec_raw(
            "CREATE TRIGGER busy BEFORE DELETE ON session_playlist_items
            BEGIN SELECT RAISE(ABORT, 'busy'); END",
        )
        .await
        .unwrap();
    let failed = remove_album(&one, &library.api, &library.db, &album_id()).await;
    assert!(matches!(failed, Err(RemoveAlbumError::DatabaseFetch(_))));
    assert_eq!(library.album(id).await, album);
    assert_eq!(library.queued().await, all);
    library.db.exec_raw("DROP TRIGGER busy").await.unwrap();

    library.remove(&one).await;
    assert_eq!(
        library.queued().await,
        strings(["Other", "QueueTwo 1", "QueueTwo 2", "Video"])
    );
}

#[test_log::test(switchy_async::test(no_simulator))]
#[serial_test::serial]
async fn an_album_left_with_missing_files_is_missing() {
    let library = Library::new().await;
    let service = service("RemoveBesideMissing");
    let id = library.add(&service).await;
    library
        .add_local_track(id, "missing_since", DatabaseValue::Now)
        .await;
    let artist = db::get_album(&library.db, ApiSource::library_ref(), &id.into())
        .await
        .unwrap()
        .unwrap()
        .artist_id;
    assert!(!library.is_missing("albums", id).await);

    library.remove(&service).await;

    assert!(library.is_missing("albums", id).await);
    assert!(library.is_missing("artists", artist).await);
    assert_eq!(found(), 0);
}

/// The endpoints clear what the library's API remembers, even if they fail.
#[cfg(feature = "api")]
#[test_log::test(switchy_async::test(no_simulator))]
#[serial_test::serial]
async fn the_endpoints_leave_nothing_outdated_in_the_librarys_cache() {
    use actix_web::{
        App,
        http::Method,
        test::{TestRequest, call_service, init_service},
    };
    use moosicbox_media_api::MediaApis;
    use moosicbox_menu::api::{
        add_album_endpoint, refavorite_album_endpoint, remove_album_endpoint,
    };
    use moosicbox_music_api::MusicApi;

    const PROFILE: &str = "remove-album-endpoints";

    let library = Library::new().await;
    let fake = service("RemoveEndpoint");
    library.add(&fake).await;

    let cached: Arc<Box<dyn MusicApi>> = Arc::new(Box::new(library.api.clone().cached()));
    let mut apis = MediaApis::new();
    apis.add_music(cached.clone());
    apis.add_music(fake.boxed());
    switchy_database::profiles::PROFILES.add(PROFILE.to_string(), library.db.clone().into());
    moosicbox_library_music_api::profiles::PROFILES.add(PROFILE.to_string(), library.db.clone());
    moosicbox_media_api::profiles::PROFILES.upsert(PROFILE.to_string(), apis);

    let app = init_service(
        App::new()
            .service(add_album_endpoint)
            .service(remove_album_endpoint)
            .service(refavorite_album_endpoint),
    )
    .await;

    // The service has no artist to add the album again with, so the last one fails
    for (method, path, works) in [
        (Method::POST, "/album", true),
        (Method::DELETE, "/album", true),
        (Method::POST, "/album/re-favorite", false),
    ] {
        // The library's API remembers a track by the title it had before
        let track = library.rename_a_track("Before").await;
        cached.clear_cache().await;
        let before = cached.track(&track).await.unwrap();
        assert_eq!(library.rename_a_track("After").await, track);
        assert_eq!(cached.track(&track).await.unwrap(), before);

        let uri = format!("{path}?albumId=album&source=RemoveEndpoint&moosicboxProfile={PROFILE}");
        let request = TestRequest::with_uri(&uri).method(method.clone());
        let response = call_service(&app, request.to_request()).await;
        assert_eq!(response.status().is_success(), works, "{method} {path}");

        let now = library.api.track(&track).await.unwrap();
        pretty_assertions::assert_ne!(now, before);
        assert_eq!(now.is_none(), method == Method::DELETE);
        assert_eq!(cached.track(&track).await.unwrap(), now, "{method} {path}");
        if now.is_none() {
            library.add(&service("RemoveEndpoint")).await;
        }
    }

    switchy_database::profiles::PROFILES.remove(PROFILE);
    moosicbox_library_music_api::profiles::PROFILES.remove(PROFILE);
    moosicbox_media_api::profiles::PROFILES.remove(PROFILE);
}
