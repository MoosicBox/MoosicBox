//! A session's queue and play history hold media items: tracks and videos, stored as
//! tagged `ApiMediaItem` JSON.

#![allow(clippy::float_cmp)]

use std::sync::Arc;

use moosicbox_media_models::{
    ApiMediaItem, AudioQualityTier, MediaKind, MediaQualityRequest, MediaRef, Playable as _,
    VideoPreference,
};
use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};
use moosicbox_session::models::{
    CreateSession, CreateSessionPlaylist, PlaybackTarget, Shuffle, UpdateSession,
    UpdateSessionPlaylist,
};
use moosicbox_video_models::{ChannelRef, api::ApiVideo};
use pretty_assertions::assert_eq;
use switchy_database::{Database, profiles::LibraryDatabase};

async fn library() -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    moosicbox_schema::migrate_config_sqlite(&*db).await.unwrap();
    let db: Arc<Box<dyn Database>> = Arc::new(db);
    LibraryDatabase::from(db)
}

fn youtube() -> ApiSource {
    ApiSource::register("YouTube", "YouTube")
}

fn tidal() -> ApiSource {
    ApiSource::register("Tidal", "Tidal")
}

fn track(id: u64, source: &ApiSource) -> ApiMediaItem {
    ApiTrack {
        track_id: Id::Number(id),
        title: format!("Track {id}"),
        duration: 120.5,
        artist: "Artist".into(),
        api_source: source.clone(),
        ..ApiTrack::default()
    }
    .into()
}

fn video(id: &str) -> ApiMediaItem {
    ApiVideo {
        video_id: Id::String(id.into()),
        title: format!("Video {id}"),
        duration: 301.25,
        channel: Some(ChannelRef {
            id: Id::String("UC1".into()),
            name: "Channel".into(),
        }),
        api_source: youtube(),
        ..ApiVideo::default()
    }
    .into()
}

fn mixed_queue() -> Vec<ApiMediaItem> {
    vec![
        track(1, &ApiSource::library()),
        video("dQw4w9WgXcQ"),
        track(2, &tidal()),
        video("dQw4w9WgXcQ"),
        track(3, &ApiSource::library()),
    ]
}

fn update(session_id: u64) -> UpdateSession {
    UpdateSession {
        session_id,
        profile: "master".into(),
        playback_target: PlaybackTarget::default(),
        ..UpdateSession::default()
    }
}

async fn create(db: &LibraryDatabase, items: Vec<ApiMediaItem>) -> u64 {
    moosicbox_session::create_session(
        db,
        &CreateSession {
            name: "Mixed".into(),
            audio_zone_id: None,
            playlist: CreateSessionPlaylist { items },
            media_quality: MediaQualityRequest::default(),
        },
    )
    .await
    .unwrap()
    .id
}

async fn queue(db: &LibraryDatabase, session_id: u64) -> Vec<ApiMediaItem> {
    moosicbox_session::get_session(db, session_id)
        .await
        .unwrap()
        .unwrap()
        .playlist
        .items
}

#[test_log::test(switchy_async::test)]
async fn a_mixed_track_and_video_queue_round_trips() {
    let db = library().await;

    // Created with its items
    let session_id = create(&db, mixed_queue()).await;
    assert_eq!(queue(&db, session_id).await, mixed_queue());
    let session = moosicbox_session::get_session(&db, session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        moosicbox_session::get_session_playlist_items(&db, session.playlist.id)
            .await
            .unwrap(),
        mixed_queue()
    );

    // Replaced by an update
    let mut reordered = mixed_queue();
    reordered.reverse();
    reordered.push(video("other"));
    moosicbox_session::update_session(
        &db,
        &UpdateSession {
            playlist: Some(UpdateSessionPlaylist {
                session_playlist_id: session.playlist.id,
                items: reordered.clone(),
            }),
            ..update(session_id)
        },
    )
    .await
    .unwrap();
    assert_eq!(queue(&db, session_id).await, reordered);
    assert_eq!(
        moosicbox_session::get_sessions(&db).await.unwrap()[0]
            .playlist
            .items,
        reordered
    );

    // Each is stored tagged, with its kind, id, and source in their own columns
    let rows = db
        .select("session_playlist_items")
        .columns(&["media_type", "media_id", "api_source", "data"])
        .execute(&*db)
        .await
        .unwrap();
    let columns = rows
        .iter()
        .map(|row| {
            (
                row.get("media_type").unwrap().as_str().unwrap().to_string(),
                row.get("media_id").unwrap().as_str().unwrap().to_string(),
                row.get("api_source").unwrap().as_str().unwrap().to_string(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        columns,
        reordered
            .iter()
            .map(|item| (
                item.kind().to_string(),
                item.id().to_string(),
                item.api_source().to_string()
            ))
            .collect::<Vec<_>>()
    );
    assert!(
        rows[0]
            .get("data")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with(r#"{"type":"TRACK","trackId":3,"#)
    );
    assert!(
        rows[1]
            .get("data")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with(r#"{"type":"VIDEO","videoId":"dQw4w9WgXcQ","#)
    );

    // Deleting the session deletes its items
    moosicbox_session::delete_session(&db, session_id)
        .await
        .unwrap();
    assert_eq!(
        db.select("session_playlist_items")
            .execute(&*db)
            .await
            .unwrap()
            .len(),
        0
    );
}

#[test_log::test(switchy_async::test)]
async fn shuffle_remembers_videos_by_ref() {
    let db = library().await;
    let session_id = create(&db, mixed_queue()).await;

    let shuffle = Shuffle::on(&mixed_queue());
    moosicbox_session::update_session(
        &db,
        &UpdateSession {
            shuffle: Some(shuffle.clone()),
            ..update(session_id)
        },
    )
    .await
    .unwrap();

    let session = moosicbox_session::get_session(&db, session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.shuffle, shuffle);
    let Shuffle::On { unshuffled } = &session.shuffle else {
        panic!("shuffle is on");
    };
    assert_eq!(
        unshuffled[1],
        MediaRef::video(Id::String("dQw4w9WgXcQ".into()), youtube())
    );
}

#[test_log::test(switchy_async::test)]
async fn playing_items_records_them_in_the_history() {
    let db = library().await;
    // A video and a track with the same id
    let items = vec![video("7"), track(7, &youtube()), video("7")];
    let session_id = create(&db, items.clone()).await;

    for position in [0, 0, 1, 2] {
        moosicbox_session::update_session(
            &db,
            &UpdateSession {
                playing: Some(true),
                position: Some(position),
                ..update(session_id)
            },
        )
        .await
        .unwrap();
    }

    // Newest first; replaying the current item isn't another play, but the track
    // with the video's id is a different item
    let history = moosicbox_session::get_play_history(&db, 10).await.unwrap();
    assert_eq!(
        history
            .iter()
            .map(|played| played.item.clone())
            .collect::<Vec<_>>(),
        vec![items[2].clone(), items[1].clone(), items[0].clone()]
    );
    assert_eq!(history[0].item.kind(), MediaKind::Video);
    assert!(!history[0].played_at.is_empty());
    assert_eq!(
        moosicbox_session::get_play_history(&db, 1)
            .await
            .unwrap()
            .len(),
        1
    );

    // Not playing records nothing
    moosicbox_session::update_session(
        &db,
        &UpdateSession {
            playing: Some(false),
            position: Some(1),
            ..update(session_id)
        },
    )
    .await
    .unwrap();
    assert_eq!(
        moosicbox_session::get_play_history(&db, 10)
            .await
            .unwrap()
            .len(),
        3
    );
}

#[test_log::test(switchy_async::test)]
async fn a_session_keeps_its_media_quality() {
    let db = library().await;
    let lossless = MediaQualityRequest::audio_only(AudioQualityTier::Lossless);
    let session = moosicbox_session::create_session(
        &db,
        &CreateSession {
            name: "Quality".into(),
            audio_zone_id: None,
            playlist: CreateSessionPlaylist::default(),
            media_quality: lossless,
        },
    )
    .await
    .unwrap();
    assert_eq!(session.media_quality, lossless);
    let read = moosicbox_session::get_session(&db, session.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.media_quality, lossless);

    let video = MediaQualityRequest::audio_only(AudioQualityTier::Standard)
        .with_video(VideoPreference::MaxHeight(1080));
    moosicbox_session::update_session(
        &db,
        &UpdateSession {
            media_quality: Some(video),
            ..update(session.id)
        },
    )
    .await
    .unwrap();
    assert_eq!(
        moosicbox_session::get_session(&db, session.id)
            .await
            .unwrap()
            .unwrap()
            .media_quality,
        video
    );

    // An update that leaves it out keeps it
    moosicbox_session::update_session(
        &db,
        &UpdateSession {
            name: Some("Renamed".into()),
            ..update(session.id)
        },
    )
    .await
    .unwrap();
    let read = moosicbox_session::get_session(&db, session.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.media_quality, video);
    assert_eq!(read.name, "Renamed");

    // A session created without one fetches the best audio, no video
    let session_id = create(&db, vec![]).await;
    assert_eq!(
        moosicbox_session::get_session(&db, session_id)
            .await
            .unwrap()
            .unwrap()
            .media_quality,
        MediaQualityRequest::default()
    );
}

#[test_log::test(switchy_async::test)]
async fn removing_library_tracks_leaves_other_items_queued() {
    let db = library().await;
    let session_id = create(&db, mixed_queue()).await;

    // Nothing to remove
    assert_eq!(
        moosicbox_session::delete_library_tracks_from_session_playlists(&db, Some(&[]))
            .await
            .unwrap(),
        vec![]
    );
    // Track 2 is Tidal's, not the library's
    assert_eq!(
        moosicbox_session::delete_library_track_from_session_playlists(&db, 2)
            .await
            .unwrap(),
        None
    );

    let removed = moosicbox_session::delete_library_tracks_from_session_playlists(&db, Some(&[1]))
        .await
        .unwrap();
    assert_eq!(removed, vec![track(1, &ApiSource::library())]);
    let queued = queue(&db, session_id).await;
    assert_eq!(queued, mixed_queue()[1..].to_vec());

    let removed = moosicbox_session::delete_library_tracks_from_session_playlists(&db, None)
        .await
        .unwrap();
    assert_eq!(removed, vec![track(3, &ApiSource::library())]);
    assert_eq!(
        queue(&db, session_id)
            .await
            .iter()
            .map(ApiMediaItem::media_ref)
            .collect::<Vec<_>>(),
        vec![
            MediaRef::video(Id::String("dQw4w9WgXcQ".into()), youtube()),
            MediaRef::track(2, tidal()),
            MediaRef::video(Id::String("dQw4w9WgXcQ".into()), youtube()),
        ]
    );
}

#[test_log::test(switchy_async::test)]
async fn an_unreadable_stored_item_is_an_error() {
    let db = library().await;
    let session_id = create(&db, vec![video("a")]).await;
    let session = moosicbox_session::get_session(&db, session_id)
        .await
        .unwrap()
        .unwrap();

    // An untagged track, as rows were before the media items migration
    db.insert("session_playlist_items")
        .value("session_playlist_id", session.playlist.id)
        .value("media_type", "TRACK")
        .value("media_id", "1")
        .value("api_source", "Library")
        .value("data", r#"{"trackId":1}"#)
        .execute(&*db)
        .await
        .unwrap();
    assert!(
        moosicbox_session::get_session(&db, session_id)
            .await
            .is_err()
    );
    assert!(
        moosicbox_session::get_session_playlist_items(&db, session.playlist.id)
            .await
            .is_err()
    );

    db.insert("play_history")
        .value("session_id", session_id)
        .value("media_type", "VIDEO")
        .value("media_id", "a")
        .value("api_source", "YouTube")
        .value("data", "not json")
        .execute(&*db)
        .await
        .unwrap();
    assert!(moosicbox_session::get_play_history(&db, 10).await.is_err());
}
