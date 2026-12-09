//! Album listings page in the database and still return exactly what filtering,
//! sorting and paging every album in memory returned.

// The seeded library has FLAC, MP3 and AAC tracks, which only parse with those
// formats on, so the tests reading it are gated on the formats they need.
#![cfg_attr(
    not(all(
        feature = "format-aac",
        feature = "format-flac",
        feature = "format-mp3"
    )),
    allow(dead_code)
)]

use std::sync::Arc;

use moosicbox_library::{
    db::{self, AlbumsFilter, AlbumsOrder, Hidden},
    favorite_albums, filter_albums,
    models::{HiddenKind, LibraryAlbum},
    sort_albums,
};
use moosicbox_music_api_models::{AlbumFilters, AlbumsRequest};
use moosicbox_music_models::{
    AlbumSort, AlbumSource, AlbumType, ApiSource, ApiSources, TrackApiSource,
    id::{ApiId, Id},
};
use moosicbox_paging::PagingRequest;
use switchy_database::{DatabaseValue, profiles::LibraryDatabase};

async fn library() -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    LibraryDatabase::from(Arc::new(db))
}

fn tidal() -> ApiSource {
    ApiSource::register("Tidal", "Tidal")
}

async fn add_artist(db: &LibraryDatabase, id: u64, title: &str, api_sources: &ApiSources) {
    db.insert("artists")
        .value("id", id)
        .value("title", title)
        .value("api_sources", serde_json::to_string(api_sources).unwrap())
        .execute(&**db)
        .await
        .unwrap();
}

async fn add_album(
    db: &LibraryDatabase,
    id: u64,
    artist_id: u64,
    title: &str,
    date_released: Option<&str>,
    date_added: &str,
) {
    db.insert("albums")
        .value("id", id)
        .value("artist_id", artist_id)
        .value("title", title)
        .value(
            "date_released",
            date_released.map_or(DatabaseValue::Null, |x| DatabaseValue::String(x.into())),
        )
        .value("date_added", date_added)
        .execute(&**db)
        .await
        .unwrap();
}

/// A track and, with `quality`, its size in that format with a bit depth and
/// sample rate.
async fn add_track(
    db: &LibraryDatabase,
    id: u64,
    album_id: u64,
    source: &TrackApiSource,
    quality: Option<(&str, u8, u32)>,
) {
    db.insert("tracks")
        .value("id", id)
        .value("album_id", album_id)
        .value("number", 1)
        .value("title", format!("Track {id}"))
        .value("duration", 60.0)
        .value("file", format!("/music/{id}.flac"))
        .value("format", quality.map_or("FLAC", |x| x.0))
        .value("source", source.to_string())
        .execute(&**db)
        .await
        .unwrap();

    if let Some((format, bit_depth, sample_rate)) = quality {
        db.insert("track_sizes")
            .value("track_id", id)
            .value("bytes", 1000)
            .value("format", format)
            .value("bit_depth", bit_depth)
            .value("sample_rate", sample_rate)
            .value("channels", 2)
            .execute(&**db)
            .await
            .unwrap();
    }
}

/// A library with mixed case and accented names, shared dates, missing release
/// dates, streaming-only albums and albums that aren't listed at all.
async fn seeded_library() -> LibraryDatabase {
    let db = library().await;
    let local = TrackApiSource::Local;
    let tidal_track = TrackApiSource::Api(tidal());

    add_artist(&db, 1, "Beatles", &ApiSources::default()).await;
    add_artist(
        &db,
        2,
        "Ásgeir",
        &ApiSources::default().with_source(tidal(), Id::Number(222)),
    )
    .await;
    add_artist(&db, 3, "the band", &ApiSources::default()).await;
    add_artist(&db, 4, "Zappa", &ApiSources::default()).await;

    let albums = [
        (
            1,
            1,
            "Abbey Road",
            Some("1969-09-26"),
            "2024-01-01T00:00:00",
        ),
        (2, 1, "abbey road (remaster)", None, "2024-01-01T00:00:00"),
        (
            3,
            2,
            "Dýrð í dauðaþögn",
            Some("2012-09-07"),
            "2024-02-01T00:00:00",
        ),
        (
            4,
            2,
            "In the Silence",
            Some("2014-01-27"),
            "2024-02-01T00:00:00",
        ),
        (5, 3, "Music from Big Pink", None, "2023-06-01T00:00:00"),
        (6, 3, "The Band", Some("1969-09-22"), "2025-03-01T00:00:00"),
        (7, 4, "Hot Rats", Some("1969-10-10"), "2022-12-31T00:00:00"),
        (
            8,
            4,
            "Apostrophe",
            Some("1974-03-22"),
            "2024-01-01T00:00:00",
        ),
        (9, 1, "Revolver", Some("1966-08-05"), "2021-01-01T00:00:00"),
        (
            10,
            2,
            "Afterglow",
            Some("2017-05-05"),
            "2024-02-01T00:00:00",
        ),
        (11, 4, "Sheik Yerbouti", None, "2020-01-01T00:00:00"),
        (
            12,
            3,
            "Stage Fright",
            Some("1970-08-17"),
            "2025-03-01T00:00:00",
        ),
        // Not listed: no tracks, only a local source-format file, and a local
        // track without a known size.
        (
            13,
            1,
            "Let It Be",
            Some("1970-05-08"),
            "2024-01-01T00:00:00",
        ),
        (
            14,
            2,
            "Bury the Moon",
            Some("2020-02-07"),
            "2024-01-01T00:00:00",
        ),
        (
            15,
            4,
            "Joe's Garage",
            Some("1979-09-03"),
            "2024-01-01T00:00:00",
        ),
    ];
    for (id, artist_id, title, released, added) in albums {
        add_album(&db, id, artist_id, title, released, added).await;
    }

    let tracks = [
        (1, &local, Some(("FLAC", 16, 44_100))),
        (1, &local, Some(("FLAC", 24, 96_000))),
        (2, &local, Some(("FLAC", 16, 44_100))),
        (3, &tidal_track, None),
        (4, &local, Some(("FLAC", 16, 44_100))),
        (4, &tidal_track, None),
        (5, &local, Some(("MP3", 16, 44_100))),
        (6, &local, Some(("FLAC", 24, 192_000))),
        (7, &local, Some(("FLAC", 16, 44_100))),
        (8, &tidal_track, None),
        (9, &local, Some(("FLAC", 16, 44_100))),
        (10, &local, Some(("FLAC", 16, 48_000))),
        (11, &local, Some(("FLAC", 16, 44_100))),
        (12, &local, Some(("AAC", 16, 44_100))),
        (14, &local, Some(("SOURCE", 16, 44_100))),
        (15, &local, None),
    ];
    for (id, (album_id, source, quality)) in (1..).zip(tracks) {
        add_track(&db, id, album_id, source, quality).await;
    }

    db
}

/// What album listings returned before they paged in the database: every
/// album that isn't hidden, filtered, sorted and paged in memory. An artist's
/// albums are listed while the artist is hidden.
async fn albums_in_memory(
    db: &LibraryDatabase,
    request: &AlbumsRequest,
) -> (Vec<LibraryAlbum>, u32) {
    let for_artist = request
        .filters
        .as_ref()
        .is_some_and(|x| x.artist_id.is_some() || x.artist_api_id.is_some());
    let hidden = if for_artist {
        Hidden::ExcludeOwn
    } else {
        Hidden::Exclude
    };
    let albums = db::get_albums(db, hidden).await.unwrap();
    let items = sort_albums(filter_albums(&albums, request).collect::<Vec<_>>(), request);
    let total = u32::try_from(items.len()).unwrap();
    let offset = request.page.as_ref().map_or(0, |x| x.offset);
    let limit = request.page.as_ref().map_or(total, |x| x.limit);

    (
        items
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .cloned()
            .collect(),
        total,
    )
}

fn sorts() -> Vec<Option<AlbumSort>> {
    vec![
        None,
        Some(AlbumSort::ArtistAsc),
        Some(AlbumSort::ArtistDesc),
        Some(AlbumSort::NameAsc),
        Some(AlbumSort::NameDesc),
        Some(AlbumSort::ReleaseDateAsc),
        Some(AlbumSort::ReleaseDateDesc),
        Some(AlbumSort::DateAddedAsc),
        Some(AlbumSort::DateAddedDesc),
    ]
}

fn filters() -> Vec<Option<AlbumFilters>> {
    vec![
        None,
        Some(AlbumFilters::default()),
        Some(AlbumFilters {
            name: Some("abbey".into()),
            ..AlbumFilters::default()
        }),
        Some(AlbumFilters {
            artist: Some("ásgeir".into()),
            ..AlbumFilters::default()
        }),
        Some(AlbumFilters {
            search: Some("band".into()),
            ..AlbumFilters::default()
        }),
        Some(AlbumFilters {
            artist_id: Some(Id::Number(2)),
            ..AlbumFilters::default()
        }),
        Some(AlbumFilters {
            artist_id: Some(Id::String("2".into())),
            ..AlbumFilters::default()
        }),
        Some(AlbumFilters {
            album_type: Some(AlbumType::Lp),
            ..AlbumFilters::default()
        }),
        Some(AlbumFilters {
            album_type: Some(AlbumType::Live),
            ..AlbumFilters::default()
        }),
        Some(AlbumFilters {
            artist_id: Some(Id::Number(222)),
            artist_api_id: Some(ApiId {
                source: tidal(),
                id: Id::Number(222),
            }),
            ..AlbumFilters::default()
        }),
    ]
}

fn sources() -> Vec<Option<Vec<AlbumSource>>> {
    vec![
        None,
        Some(vec![AlbumSource::Local]),
        Some(vec![AlbumSource::Api(tidal())]),
        Some(vec![AlbumSource::Local, AlbumSource::Api(tidal())]),
        Some(vec![]),
    ]
}

fn pages() -> Vec<Option<PagingRequest>> {
    vec![
        None,
        Some(PagingRequest {
            offset: 0,
            limit: 4,
        }),
        Some(PagingRequest {
            offset: 3,
            limit: 4,
        }),
        Some(PagingRequest {
            offset: 10,
            limit: 100,
        }),
        Some(PagingRequest {
            offset: 50,
            limit: 10,
        }),
        Some(PagingRequest {
            offset: 0,
            limit: 0,
        }),
    ]
}

/// Hides the album "Afterglow" and the artist Zappa, whose albums are
/// "Hot Rats", "Apostrophe" and "Sheik Yerbouti".
async fn hide_some(db: &LibraryDatabase) {
    assert!(
        db::set_hidden(db, HiddenKind::Album, 10, true)
            .await
            .unwrap()
    );
    assert!(
        db::set_hidden(db, HiddenKind::Artist, 4, true)
            .await
            .unwrap()
    );
}

#[cfg(all(
    feature = "format-aac",
    feature = "format-flac",
    feature = "format-mp3"
))]
#[test_log::test(switchy_async::test)]
async fn album_pages_match_filtering_and_paging_in_memory() {
    assert_pages_match_in_memory(&seeded_library().await).await;
}

#[cfg(all(
    feature = "format-aac",
    feature = "format-flac",
    feature = "format-mp3"
))]
#[test_log::test(switchy_async::test)]
async fn album_pages_with_hidden_albums_match_filtering_and_paging_in_memory() {
    let db = seeded_library().await;
    hide_some(&db).await;

    assert_pages_match_in_memory(&db).await;
}

async fn assert_pages_match_in_memory(db: &LibraryDatabase) {
    let mut checked = 0;
    for sort in sorts() {
        for filters in filters() {
            for sources in sources() {
                for page in pages() {
                    let request = AlbumsRequest {
                        include_hidden: false,
                        sources: sources.clone(),
                        sort,
                        filters: filters.clone(),
                        page: page.clone(),
                    };

                    let (expected, expected_total) = albums_in_memory(db, &request).await;
                    let response = favorite_albums(db, &request).await.unwrap();

                    assert_eq!(response.total(), Some(expected_total), "{request:?}");
                    assert_eq!(response.offset(), page.as_ref().map_or(0, |x| x.offset));
                    assert_eq!(
                        response.limit(),
                        page.as_ref().map_or(expected_total, |x| x.limit)
                    );
                    assert_eq!(response.items(), &expected[..], "{request:?}");
                    checked += 1;
                }
            }
        }
    }

    assert_eq!(checked, 9 * 10 * 5 * 6);
}

#[test_log::test(switchy_async::test)]
async fn listings_leave_out_albums_without_a_playable_track() {
    let db = seeded_library().await;

    let ids = |albums: Vec<LibraryAlbum>| albums.into_iter().map(|x| x.id).collect::<Vec<_>>();

    let all = (1..=12).rev().collect::<Vec<u64>>();
    assert_eq!(
        ids(db::get_albums(&db, Hidden::Exclude).await.unwrap()),
        all
    );
    assert_eq!(
        ids(
            db::get_album_summaries(&db, &AlbumsFilter::default(), AlbumsOrder::Newest)
                .await
                .unwrap()
        ),
        all
    );
    assert_eq!(
        db::count_albums(&db, &AlbumsFilter::default())
            .await
            .unwrap(),
        12
    );
}

#[test_log::test(switchy_async::test)]
async fn album_ids_stop_at_the_limit() {
    let db = seeded_library().await;
    let tidal_only = [TrackApiSource::Api(tidal())];
    let filter = AlbumsFilter {
        artist_id: None,
        sources: Some(&tidal_only),
        ..AlbumsFilter::default()
    };

    assert_eq!(db::count_albums(&db, &filter).await.unwrap(), 3);
    assert_eq!(
        db::get_album_ids(&db, &filter, AlbumsOrder::Newest, Some(2))
            .await
            .unwrap(),
        vec![8, 4]
    );
    assert_eq!(
        db::get_album_ids(
            &db,
            &AlbumsFilter::default(),
            AlbumsOrder::DateAddedDesc,
            Some(4)
        )
        .await
        .unwrap(),
        vec![12, 6, 10, 4]
    );
}

#[test_log::test(switchy_async::test)]
async fn an_empty_source_list_matches_no_album() {
    let db = seeded_library().await;
    let filter = AlbumsFilter {
        artist_id: None,
        sources: Some(&[]),
        ..AlbumsFilter::default()
    };

    assert_eq!(db::count_albums(&db, &filter).await.unwrap(), 0);
    assert!(
        db::get_album_ids(&db, &filter, AlbumsOrder::Newest, None)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        db::get_album_summaries(&db, &filter, AlbumsOrder::Newest)
            .await
            .unwrap()
            .is_empty()
    );
}

#[cfg(feature = "format-flac")]
#[test_log::test(switchy_async::test)]
async fn albums_by_ids_keep_the_given_order() {
    let db = seeded_library().await;

    let albums = db::get_albums_by_ids(&db, &[3, 13, 1, 9]).await.unwrap();

    assert_eq!(
        albums.iter().map(|x| x.id).collect::<Vec<_>>(),
        vec![3, 1, 9]
    );
    assert_eq!(albums[1].versions.len(), 2);
    assert!(db::get_albums_by_ids(&db, &[]).await.unwrap().is_empty());
}

#[test_log::test(switchy_async::test)]
async fn hidden_albums_are_left_out_of_database_paged_listings_and_their_totals() {
    let db = seeded_library().await;
    hide_some(&db).await;

    let page = |sort, filters| AlbumsRequest {
        sort,
        filters,
        page: Some(PagingRequest {
            offset: 0,
            limit: 4,
        }),
        ..AlbumsRequest::default()
    };
    let listed = |request: AlbumsRequest| {
        let db = db.clone();
        async move {
            let response = favorite_albums(&db, &request).await.unwrap();
            (
                response.items().iter().map(|x| x.id).collect::<Vec<_>>(),
                response.total(),
            )
        }
    };

    // Twelve albums are listed, less "Afterglow" and Zappa's three
    assert_eq!(listed(page(None, None)).await, (vec![12, 9, 6, 5], Some(8)));
    assert_eq!(
        listed(page(Some(AlbumSort::DateAddedDesc), None)).await,
        (vec![12, 6, 4, 3], Some(8))
    );
    assert_eq!(
        db::count_albums(&db, &AlbumsFilter::default())
            .await
            .unwrap(),
        8
    );
    assert_eq!(
        db::count_albums(
            &db,
            &AlbumsFilter {
                hidden: Hidden::Include,
                ..AlbumsFilter::default()
            }
        )
        .await
        .unwrap(),
        12
    );

    // An artist's page leaves out their hidden album, and lists the albums of
    // a hidden artist
    let by = |id| {
        Some(AlbumFilters {
            artist_id: Some(Id::Number(id)),
            ..AlbumFilters::default()
        })
    };
    assert_eq!(listed(page(None, by(2))).await, (vec![4, 3], Some(2)));
    assert_eq!(listed(page(None, by(4))).await, (vec![11, 8, 7], Some(3)));
}
