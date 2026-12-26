#![cfg(feature = "format-flac")]
//! Artist and track listings, album tracks and artist albums page in the
//! database and still return exactly what paging the full list in memory
//! returned. The same checks, along with the album listings, run against
//! `PostgreSQL` when `POSTGRES_TEST_URL` is set.

use std::sync::Arc;

use moosicbox_library::{
    album_tracks, artist_albums,
    db::{self, Hidden},
    favorite_albums, favorite_artists, favorite_tracks, filter_albums,
    models::{HiddenKind, LibraryAlbumType, LibraryArtist},
    sort_albums,
};
use moosicbox_music_api_models::{AlbumFilters, AlbumsRequest};
use moosicbox_music_models::{AlbumSort, ApiSource, ApiSources, TrackApiSource, id::Id};
use moosicbox_paging::PagingRequest;
use pretty_assertions::assert_eq;
use switchy_database::{
    DatabaseValue,
    profiles::LibraryDatabase,
    query::{FilterableQuery as _, SortDirection},
};

async fn sqlite_library() -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    LibraryDatabase::from(Arc::new(db))
}

fn tidal() -> ApiSource {
    ApiSource::register("Tidal", "Tidal")
}

async fn add_artist(db: &LibraryDatabase, id: i64, title: &str, api_sources: &ApiSources) {
    db.insert("artists")
        .value("id", id)
        .value("title", title)
        .value("cover", "")
        .value("api_sources", serde_json::to_string(api_sources).unwrap())
        .execute(&**db)
        .await
        .unwrap();
}

/// An album added at `date_added`, as `YYYY-MM-DD HH:MM:SS`.
async fn add_album(db: &LibraryDatabase, id: i64, artist_id: i64, title: &str, date_added: &str) {
    db.insert("albums")
        .value("id", id)
        .value("artist_id", artist_id)
        .value("title", title)
        .value("date_released", DatabaseValue::Null)
        .value("artwork", DatabaseValue::Null)
        .value("directory", format!("/music/{id}"))
        .value("blur", 0_i64)
        .execute(&**db)
        .await
        .unwrap();

    // A literal, so each database reads it as its own date type
    db.exec_raw(&format!(
        "UPDATE albums SET date_added = '{date_added}' WHERE id = {id}"
    ))
    .await
    .unwrap();
}

/// A track's album, source and `(bit_depth, sample_rate)` sizes.
type TrackSeed<'a> = (i64, &'a TrackApiSource, &'a [(i64, i64)]);

/// A FLAC track with a size for each `(bit_depth, sample_rate)` in `sizes`: the
/// first is its own, and the others are of what it's converted to.
async fn add_track(
    db: &LibraryDatabase,
    id: i64,
    album_id: i64,
    source: &TrackApiSource,
    sizes: &[(i64, i64)],
) {
    db.insert("tracks")
        .value("id", id)
        .value("album_id", album_id)
        .value("number", id)
        .value("title", format!("Track {id}"))
        .value("duration", 60.0)
        .value("file", format!("/music/{id}.flac"))
        .value("format", "FLAC")
        .value("source", source.to_string())
        .execute(&**db)
        .await
        .unwrap();

    for ((bit_depth, sample_rate), format) in sizes.iter().zip(["FLAC", "AAC", "MP3"]) {
        db.insert("track_sizes")
            .value("track_id", id)
            .value("bytes", 1000_i64)
            .value("format", format)
            .value("bit_depth", *bit_depth)
            .value("sample_rate", *sample_rate)
            .value("channels", 2_i64)
            .execute(&**db)
            .await
            .unwrap();
    }
}

/// Six artists, added out of ID order, with albums and tracks, some tracks
/// with sizes in several formats and some streamed. Artist 5 and album
/// 6 are hidden, and so is track 9.
async fn seed(db: &LibraryDatabase) {
    let local = TrackApiSource::Local;
    let tidal_track = TrackApiSource::Api(tidal());

    for (id, title) in [
        (3, "the band"),
        (1, "Beatles"),
        (6, "Ásgeir"),
        (2, "Zappa"),
        (5, "Hidden Artist"),
        (4, "Bob"),
    ] {
        add_artist(db, id, title, &ApiSources::default()).await;
    }
    add_artist(
        db,
        7,
        "Tidal Artist",
        &ApiSources::default().with_source(tidal(), Id::Number(777)),
    )
    .await;

    for (id, artist_id, title, added) in [
        (1, 1, "Abbey Road", "2024-01-01 00:00:00"),
        (2, 2, "Hot Rats", "2023-01-01 00:00:00"),
        (3, 3, "The Band", "2025-01-01 00:00:00"),
        (4, 6, "Afterglow", "2024-02-01 00:00:00"),
        (5, 5, "Hidden By Artist", "2024-03-01 00:00:00"),
        (6, 4, "Hidden Album", "2024-04-01 00:00:00"),
        (7, 7, "Streamed", "2024-05-01 00:00:00"),
    ] {
        add_album(db, id, artist_id, title, added).await;
    }

    let tracks: [TrackSeed<'_>; 12] = [
        (1, &local, &[(16, 44_100), (24, 96_000)]),
        (1, &local, &[(16, 44_100)]),
        (2, &local, &[(16, 44_100)]),
        (3, &local, &[(24, 192_000), (16, 44_100), (24, 96_000)]),
        (4, &local, &[(16, 48_000)]),
        (5, &local, &[(16, 44_100)]),
        (6, &local, &[(16, 44_100)]),
        (7, &tidal_track, &[]),
        (2, &local, &[(16, 44_100)]),
        (4, &local, &[]),
        (3, &local, &[(16, 44_100)]),
        (1, &local, &[(16, 44_100)]),
    ];
    for (id, (album_id, source, sizes)) in (1..).zip(tracks) {
        add_track(db, id, album_id, source, sizes).await;
    }

    assert!(
        db::set_hidden(db, HiddenKind::Artist, 5, true)
            .await
            .unwrap()
    );
    assert!(
        db::set_hidden(db, HiddenKind::Album, 6, true)
            .await
            .unwrap()
    );
    assert!(
        db::set_hidden(db, HiddenKind::Track, 9, true)
            .await
            .unwrap()
    );
}

/// The pages callers ask for: none, the default, some in the middle, past the
/// end and empty.
fn pages() -> Vec<(Option<u32>, Option<u32>)> {
    vec![
        (None, None),
        (Some(0), None),
        (Some(2), None),
        (None, Some(3)),
        (Some(0), Some(3)),
        (Some(1), Some(2)),
        (Some(3), Some(4)),
        (Some(5), Some(100)),
        (Some(50), Some(10)),
        (Some(0), Some(0)),
    ]
}

/// What artist listings returned before they paged in the database: every
/// artist that isn't hidden, in ID order, paged in memory.
async fn artists_in_memory(db: &LibraryDatabase) -> Vec<LibraryArtist> {
    use moosicbox_json_utils::ToValueType as _;

    let rows = db
        .select("artists")
        .where_eq("hidden", 0_i64)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await
        .unwrap();
    rows.to_value_type().unwrap()
}

fn page_of<T: Clone>(all: &[T], offset: Option<u32>, limit: Option<u32>) -> Vec<T> {
    all.iter()
        .skip(offset.unwrap_or(0) as usize)
        .take(limit.map_or(usize::MAX, |x| x as usize))
        .cloned()
        .collect()
}

async fn assert_artist_pages_match_in_memory(db: &LibraryDatabase) {
    let all = artists_in_memory(db).await;
    assert_eq!(
        all.iter().map(|x| x.id).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 6, 7]
    );
    assert_eq!(db::get_artists(db).await.unwrap(), all);
    assert_eq!(db::count_artists(db, Hidden::Exclude).await.unwrap(), 6);

    for (offset, limit) in pages() {
        let response = favorite_artists(db, offset, limit, None, None, Hidden::Exclude)
            .await
            .unwrap();

        assert_eq!(response.total(), Some(6), "{offset:?} {limit:?}");
        assert_eq!(response.offset(), offset.unwrap_or(0));
        assert_eq!(response.limit(), limit.unwrap_or(6));
        assert_eq!(
            response.items(),
            &page_of(&all, offset, limit)[..],
            "{offset:?} {limit:?}"
        );
    }
}

async fn assert_track_pages_match_in_memory(db: &LibraryDatabase) {
    let id_lists: Vec<Option<Vec<Id>>> = vec![
        None,
        Some(vec![]),
        Some(vec![Id::Number(3)]),
        // Hidden tracks come back when asked for by ID, unknown IDs don't
        Some(vec![
            Id::Number(12),
            Id::Number(9),
            Id::Number(1),
            Id::Number(4),
            Id::Number(99),
        ]),
    ];

    for ids in id_lists {
        let all = db::get_tracks(db, ids.as_deref()).await.unwrap();
        let total = u32::try_from(all.len()).unwrap();
        assert_eq!(
            db::count_tracks(db, ids.as_deref(), Hidden::Exclude)
                .await
                .unwrap(),
            u64::from(total)
        );

        let mut sorted = all.clone();
        sorted.sort_by_key(|x| x.id);
        assert_eq!(sorted, all, "tracks are listed lowest ID first");

        for (offset, limit) in pages() {
            let response = favorite_tracks(
                db,
                ids.as_deref(),
                offset,
                limit,
                None,
                None,
                Hidden::Exclude,
            )
            .await
            .unwrap();

            assert_eq!(
                response.total(),
                Some(total),
                "{ids:?} {offset:?} {limit:?}"
            );
            assert_eq!(response.offset(), offset.unwrap_or(0));
            assert_eq!(response.limit(), limit.unwrap_or(total));
            assert_eq!(
                response.items(),
                &page_of(&all, offset, limit)[..],
                "{ids:?} {offset:?} {limit:?}"
            );
        }
    }

    // Listing every track leaves out hidden ones and those of hidden albums
    // and artists; a track is listed once, whatever sizes it has.
    let listed = db::get_tracks(db, None).await.unwrap();
    assert_eq!(
        listed.iter().map(|x| x.id).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5, 8, 10, 11, 12]
    );
}

/// Album listings, paged in the database or in memory, against filtering,
/// sorting and paging every album in memory.
async fn assert_album_pages_match_in_memory(db: &LibraryDatabase) {
    let albums = db::get_albums(db, Hidden::Exclude).await.unwrap();
    assert_eq!(
        albums.iter().map(|x| x.id).collect::<Vec<_>>(),
        vec![7, 4, 3, 2, 1]
    );

    let sorts = [
        None,
        Some(AlbumSort::NameAsc),
        Some(AlbumSort::ArtistDesc),
        Some(AlbumSort::DateAddedAsc),
        Some(AlbumSort::DateAddedDesc),
    ];
    let filters = [
        None,
        Some(AlbumFilters {
            search: Some("band".into()),
            ..AlbumFilters::default()
        }),
    ];
    let pages = [
        None,
        Some(PagingRequest {
            offset: 1,
            limit: 2,
        }),
    ];

    for sort in sorts {
        for filters in &filters {
            for page in &pages {
                let request = AlbumsRequest {
                    sort,
                    filters: filters.clone(),
                    page: page.clone(),
                    ..AlbumsRequest::default()
                };
                let expected = sort_albums(filter_albums(&albums, &request).collect(), &request);
                let total = u32::try_from(expected.len()).unwrap();
                let expected = page_of(
                    &expected.into_iter().cloned().collect::<Vec<_>>(),
                    page.as_ref().map(|x| x.offset),
                    page.as_ref().map(|x| x.limit),
                );

                let response = favorite_albums(db, &request).await.unwrap();

                assert_eq!(response.total(), Some(total), "{request:?}");
                assert_eq!(response.items(), &expected[..], "{request:?}");
            }
        }
    }
}

/// More albums for artist 1 on top of [`seed`]: one with tracks of two
/// formats, one hidden and one without tracks, and tracks for album 8 that
/// share a number.
async fn seed_artist_albums(db: &LibraryDatabase) {
    for (id, title) in [
        (8, "Let It Be"),
        (9, "Revolver"),
        (10, "Hidden Beatles"),
        (11, "No Tracks"),
    ] {
        add_album(db, id, 1, title, "2024-06-01 00:00:00").await;
    }

    let local = TrackApiSource::Local;
    let tidal_track = TrackApiSource::Api(tidal());
    let tracks: [TrackSeed<'_>; 6] = [
        (8, &local, &[(16, 44_100), (24, 96_000)]),
        (8, &local, &[(16, 44_100)]),
        (8, &local, &[]),
        (9, &local, &[(24, 192_000)]),
        (9, &tidal_track, &[]),
        (10, &local, &[(16, 44_100)]),
    ];
    for (id, (album_id, source, sizes)) in (13..).zip(tracks) {
        add_track(db, id, album_id, source, sizes).await;
    }
    // Two tracks with the same number keep their order from page to page
    db.update("tracks")
        .value("number", 1_i64)
        .where_in("id", vec![13_i64, 14])
        .execute(&**db)
        .await
        .unwrap();

    assert!(
        db::set_hidden(db, HiddenKind::Album, 10, true)
            .await
            .unwrap()
    );
}

/// Album tracks and artist albums, paged in the database, against paging
/// the full lists in memory.
async fn assert_album_contents_match_in_memory(db: &LibraryDatabase) {
    let album_ids = [1_u64, 8, 6, 99];
    for album_id in album_ids {
        let album_id = Id::Number(album_id);
        let all = db::get_album_tracks(db, &album_id).await.unwrap();
        let total = u32::try_from(all.len()).unwrap();
        assert_eq!(
            db::count_album_tracks(db, &album_id).await.unwrap(),
            u64::from(total)
        );

        for (offset, limit) in pages() {
            let response = album_tracks(db, &album_id, offset, limit).await.unwrap();

            assert_eq!(
                response.total(),
                Some(total),
                "{album_id} {offset:?} {limit:?}"
            );
            assert_eq!(response.offset(), offset.unwrap_or(0));
            assert_eq!(response.limit(), limit.unwrap_or(total));
            assert_eq!(
                response.items(),
                &page_of(&all, offset, limit)[..],
                "{album_id} {offset:?} {limit:?}"
            );
        }
    }

    // By number, each once
    let tracks = db::get_album_tracks(db, &Id::Number(8)).await.unwrap();
    assert_eq!(
        tracks.iter().map(|x| x.id).collect::<Vec<_>>(),
        vec![13, 14, 15]
    );

    for artist_id in [1_u64, 4, 5, 99] {
        let artist_id = Id::Number(artist_id);
        let all = db::get_artist_albums(db, &artist_id).await.unwrap();
        let total = u32::try_from(all.len()).unwrap();
        assert_eq!(
            db::count_artist_albums(db, &artist_id).await.unwrap(),
            u64::from(total)
        );

        for album_type in [None, Some(LibraryAlbumType::Lp)] {
            for (offset, limit) in pages() {
                let response = artist_albums(db, &artist_id, offset, limit, album_type)
                    .await
                    .unwrap();

                assert_eq!(
                    response.total(),
                    Some(total),
                    "{artist_id} {offset:?} {limit:?}"
                );
                assert_eq!(response.offset(), offset.unwrap_or(0));
                assert_eq!(response.limit(), limit.unwrap_or(total));
                assert_eq!(
                    response.items(),
                    &page_of(&all, offset, limit)[..],
                    "{artist_id} {offset:?} {limit:?}"
                );
            }
        }

        // Library albums have no other type
        let response = artist_albums(
            db,
            &artist_id,
            None,
            None,
            Some(LibraryAlbumType::EpsAndSingles),
        )
        .await
        .unwrap();
        assert_eq!(response.total(), Some(0));
        assert!(response.items().is_empty());
    }

    // Highest ID first, without the hidden album; the one with tracks of
    // two qualities has a version for each
    let albums = db::get_artist_albums(db, &Id::Number(1)).await.unwrap();
    assert_eq!(
        albums.iter().map(|x| x.id).collect::<Vec<_>>(),
        vec![11, 9, 8, 1]
    );
    assert_eq!(albums[1].versions.len(), 2);
}

/// Artist, album and track listings keep hidden items when asked to, paged
/// the same way.
async fn assert_listings_include_hidden_when_asked(db: &LibraryDatabase) {
    let artists = favorite_artists(db, Some(1), Some(10), None, None, Hidden::Include)
        .await
        .unwrap();
    assert_eq!(artists.total(), Some(7));
    assert_eq!(
        artists.items().iter().map(|x| x.id).collect::<Vec<_>>(),
        vec![2, 3, 4, 5, 6, 7]
    );

    let albums = favorite_albums(
        db,
        &AlbumsRequest {
            include_hidden: true,
            ..AlbumsRequest::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(albums.total(), Some(7));
    assert_eq!(
        albums.items().iter().map(|x| x.id).collect::<Vec<_>>(),
        vec![7, 6, 5, 4, 3, 2, 1]
    );

    // Hidden tracks, and the tracks of the hidden album 6 and artist 5
    let tracks = favorite_tracks(db, None, None, None, None, None, Hidden::Include)
        .await
        .unwrap();
    assert_eq!(tracks.total(), Some(12));
    let ids = tracks.items().iter().map(|x| x.id).collect::<Vec<_>>();
    for id in [6, 7, 9] {
        assert!(ids.contains(&id), "track {id} in {ids:?}");
    }
    let page = favorite_tracks(db, None, Some(10), Some(5), None, None, Hidden::Include)
        .await
        .unwrap();
    assert_eq!(page.items(), &tracks.items()[10..]);

    // Asking for tracks by ID is the same either way
    let ids = [Id::Number(9), Id::Number(6)];
    let by_id = |hidden| favorite_tracks(db, Some(&ids), None, None, None, None, hidden);
    assert_eq!(
        by_id(Hidden::Include).await.unwrap().items(),
        by_id(Hidden::Exclude).await.unwrap().items()
    );
}

#[test_log::test(switchy_async::test)]
async fn listings_include_hidden_items_when_asked() {
    let db = sqlite_library().await;
    seed(&db).await;

    assert_listings_include_hidden_when_asked(&db).await;
}

#[test_log::test(switchy_async::test)]
async fn album_tracks_and_artist_albums_match_paging_in_memory() {
    let db = sqlite_library().await;
    seed(&db).await;
    seed_artist_albums(&db).await;

    assert_album_contents_match_in_memory(&db).await;
}

#[test_log::test(switchy_async::test)]
async fn artist_pages_match_paging_in_memory() {
    let db = sqlite_library().await;
    seed(&db).await;

    assert_artist_pages_match_in_memory(&db).await;
}

#[test_log::test(switchy_async::test)]
async fn track_pages_match_paging_in_memory() {
    let db = sqlite_library().await;
    seed(&db).await;

    assert_track_pages_match_in_memory(&db).await;
}

#[test_log::test(switchy_async::test)]
async fn album_pages_match_paging_in_memory() {
    let db = sqlite_library().await;
    seed(&db).await;

    assert_album_pages_match_in_memory(&db).await;
}

/// The library listings against a real `PostgreSQL` server, on a database of
/// their own there. Skipped when `POSTGRES_TEST_URL` is unset.
mod postgres {
    use std::sync::Arc;

    use switchy_database::{Database, profiles::LibraryDatabase};
    use switchy_database_connection::{Credentials, init_postgres_sqlx};

    use super::{
        assert_album_contents_match_in_memory, assert_album_pages_match_in_memory,
        assert_artist_pages_match_in_memory, assert_listings_include_hidden_when_asked,
        assert_track_pages_match_in_memory, seed, seed_artist_albums,
    };

    async fn fresh_library(name: &str) -> Option<LibraryDatabase> {
        let url = std::env::var("POSTGRES_TEST_URL").ok()?;
        let admin = Credentials::from_url(&url).unwrap();
        let creds = Credentials::new(
            admin.host().to_string(),
            admin.port(),
            name.to_string(),
            admin.user().to_string(),
            admin.password().map(ToString::to_string),
        );
        let admin = init_postgres_sqlx(admin).await.unwrap();
        admin
            .exec_raw(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
            .await
            .unwrap();
        admin
            .exec_raw(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();

        let db: Box<dyn Database> = init_postgres_sqlx(creds).await.unwrap();
        moosicbox_schema::migrate_library_postgres(&*db)
            .await
            .unwrap();
        Some(LibraryDatabase::from(Arc::new(db)))
    }

    #[test_log::test(switchy_async::test)]
    async fn library_listings_on_postgres() {
        let Some(db) = fresh_library("moosicbox_library_listings").await else {
            return;
        };
        seed(&db).await;

        assert_artist_pages_match_in_memory(&db).await;
        assert_track_pages_match_in_memory(&db).await;
        assert_album_pages_match_in_memory(&db).await;
        assert_listings_include_hidden_when_asked(&db).await;
    }

    #[test_log::test(switchy_async::test)]
    async fn album_contents_on_postgres() {
        let Some(db) = fresh_library("moosicbox_library_album_contents").await else {
            return;
        };
        seed(&db).await;
        seed_artist_albums(&db).await;

        assert_album_contents_match_in_memory(&db).await;
    }
}
