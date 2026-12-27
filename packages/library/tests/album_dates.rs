//! One album with a partial or unreadable date must not fail the album list or
//! the search reindex.

use std::sync::Arc;

use moosicbox_library::{album, favorite_albums, reindex_global_search_index};
use moosicbox_music_api_models::AlbumsRequest;
use moosicbox_music_models::{Album, AlbumSort, ApiSource, TrackApiSource};
use switchy_database::profiles::LibraryDatabase;

/// A library whose albums have the given release dates, with IDs from 1 up.
async fn library(dates_released: &[&str]) -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    let db = LibraryDatabase::from(Arc::new(db));

    // Albums with only local tracks are listed once their sizes are known
    let source = TrackApiSource::Api(ApiSource::register("Tidal", "Tidal"));

    db.insert("artists")
        .value("id", 1)
        .value("title", "Artist")
        .execute(&*db)
        .await
        .unwrap();

    for (id, date_released) in (1..).zip(dates_released) {
        db.insert("albums")
            .value("id", id)
            .value("artist_id", 1)
            .value("title", format!("Album {id}"))
            .value("date_released", *date_released)
            .execute(&*db)
            .await
            .unwrap();
        db.insert("tracks")
            .value("id", id)
            .value("album_id", id)
            .value("number", 1)
            .value("title", format!("Track {id}"))
            .value("duration", 60.0)
            .value("file", format!("/music/{id}.flac"))
            .value("source", source.to_string())
            .execute(&*db)
            .await
            .unwrap();
    }

    db
}

#[test_log::test(switchy_async::test)]
async fn an_unreadable_date_does_not_fail_the_album_page() {
    let db = library(&["1997-05", "sometime in 1998", "1999-01-02"]).await;

    let request = AlbumsRequest {
        sort: Some(AlbumSort::NameAsc),
        ..Default::default()
    };
    let page = favorite_albums(&db, &request)
        .await
        .unwrap()
        .iter()
        .map(|album| Album::try_from(album.clone()).unwrap())
        .collect::<Vec<_>>();

    let dates = page
        .iter()
        .map(|album| album.date_released.map(|date| date.to_string()))
        .collect::<Vec<_>>();
    assert_eq!(
        dates,
        [
            Some("1997-05-01 00:00:00".to_string()),
            None,
            Some("1999-01-02 00:00:00".to_string()),
        ]
    );
    assert!(page.iter().all(|album| album.date_added.is_some()));

    let album = album(&db, &2.into()).await.unwrap().unwrap();
    let album = Album::try_from(album).unwrap();
    assert_eq!(album.date_released, None);
}

#[test_log::test(switchy_async::test)]
async fn an_unreadable_date_does_not_fail_the_search_reindex() {
    moosicbox_config::set_root_dir(moosicbox_config::get_tests_dir_path());
    let db = library(&["1997-05", "sometime in 1998"]).await;

    reindex_global_search_index(&db).await.unwrap();
}
