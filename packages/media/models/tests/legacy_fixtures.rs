#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
// The fixtures' tracks are FLAC.
#![cfg(feature = "flac")]
//! The legacy fixtures captured in spec/media Phase 0 (see `tests/fixtures/README.md`):
//! every stored and sent track is an `ApiTrack`, and its media form is the same object
//! tagged `"type": "TRACK"`, so the Phase 5 migration only has to add the tag.

use std::path::PathBuf;

use moosicbox_media_models::{ApiMediaItem, MediaKind, MediaOrigin, MediaRef, Playable};
use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};
use pretty_assertions::assert_eq;
use serde_json::Value;

fn register_sources() {
    // The stored JSON names these; ApiSource panics on unregistered ones.
    let _ = ApiSource::library();
    ApiSource::register("Tidal", "Tidal");
    ApiSource::register("Qobuz", "Qobuz");
}

fn fixture(path: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(path);
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

fn tracks() -> Vec<ApiTrack> {
    register_sources();
    serde_json::from_value(fixture("wire/api_tracks.json")).unwrap()
}

/// `track` tagged as an item, as JSON.
fn tagged(track: &ApiTrack) -> Value {
    let mut value = serde_json::to_value(track).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("type".into(), "TRACK".into());
    value
}

#[test_log::test]
fn every_legacy_track_becomes_a_tagged_track_item() {
    let tracks = tracks();
    assert_eq!(tracks.len(), 3);
    for track in tracks {
        let item = ApiMediaItem::Track(track.clone());
        assert_eq!(serde_json::to_value(&item).unwrap(), tagged(&track));
        assert_eq!(
            serde_json::from_value::<ApiMediaItem>(tagged(&track)).unwrap(),
            item
        );
        assert_eq!(item.kind(), MediaKind::Track);
        assert_eq!(item.media_ref().id, track.track_id);
    }
}

#[test_log::test]
fn the_fixture_tracks_resolve_to_their_sources() {
    let refs = tracks().iter().map(Playable::media_ref).collect::<Vec<_>>();
    assert_eq!(
        refs,
        [
            MediaRef::track(17_u64, MediaOrigin::Local),
            MediaRef::track(251_380_837_u64, ApiSource::register("Tidal", "Tidal")),
            MediaRef::track(64_868_955_u64, ApiSource::register("Qobuz", "Qobuz")),
        ]
    );
}

/// Every row of a `db/` fixture.
fn rows(table: &str) -> Vec<serde_json::Map<String, Value>> {
    let fixture = fixture(&format!("db/{table}.json"));
    assert_eq!(fixture["table"], table);
    fixture["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.as_object().unwrap().clone())
        .collect()
}

#[test_log::test]
fn every_stored_row_holds_an_api_track_matching_its_columns() {
    let tracks = tracks();
    for table in [
        "session_playlist_tracks",
        "playlist_tracks",
        "liked_tracks",
        "play_history",
    ] {
        let rows = rows(table);
        let mut data_rows = 0;
        for row in &rows {
            let Some(data) = row["data"].as_str() else {
                // Only create_session's legacy library rows have no data.
                assert_eq!(table, "session_playlist_tracks");
                assert_eq!(row["type"], "LIBRARY", "{row:?}");
                assert!(row["data"].is_null());
                continue;
            };
            data_rows += 1;
            let track: ApiTrack = serde_json::from_str(data).unwrap();
            assert!(tracks.contains(&track), "{table}: {track:?}");
            // `track_id` is the id as text and `type` the source id.
            assert_eq!(row["track_id"], track.track_id.to_string(), "{table}");
            assert_eq!(row["type"], track.api_source.to_string(), "{table}");
            // The stored text re-serializes byte for byte, so tagging it is lossless.
            assert_eq!(serde_json::to_string(&track).unwrap(), data, "{table}");
            let item = ApiMediaItem::Track(track);
            let item_json = serde_json::to_string(&item).unwrap();
            assert_eq!(
                item_json,
                format!("{{\"type\":\"TRACK\",{}", &data[1..]),
                "{table}"
            );
        }
        let expected = match table {
            "play_history" => 2,
            _ => 3,
        };
        assert_eq!(data_rows, expected, "{table}");
    }
    assert_eq!(rows("session_playlist_tracks").len(), 4);
    assert_eq!(rows("playlists")[0]["name"], "Road trip");
    // Playlist rows cache the duration next to the data.
    for row in rows("playlist_tracks") {
        let track: ApiTrack = serde_json::from_str(row["data"].as_str().unwrap()).unwrap();
        assert_eq!(row["duration"], track.duration);
    }
}

#[test_log::test]
fn every_wire_message_carries_the_fixture_tracks() {
    let tracks = tracks();
    let as_tracks =
        |value: &Value| -> Vec<ApiTrack> { serde_json::from_value(value.clone()).unwrap() };

    for (file, path) in [
        ("wire/update_session.json", &["playlist", "tracks"][..]),
        ("wire/api_update_session.json", &["playlist", "tracks"]),
        (
            "wire/ws_inbound_update_session.json",
            &["payload", "playlist", "tracks"],
        ),
        (
            "wire/ws_outbound_session_updated.json",
            &["payload", "playlist", "tracks"],
        ),
    ] {
        let value = fixture(file);
        let mut current = &value;
        for key in path {
            current = &current[*key];
        }
        assert_eq!(as_tracks(current), tracks, "{file}");
    }
    assert_eq!(
        fixture("wire/ws_inbound_update_session.json")["type"],
        "UPDATE_SESSION"
    );
    assert_eq!(
        fixture("wire/ws_outbound_session_updated.json")["type"],
        "SESSION_UPDATED"
    );

    let sessions = fixture("wire/ws_outbound_sessions.json");
    assert_eq!(sessions["type"], "SESSIONS");
    assert_eq!(
        as_tracks(&sessions["payload"][0]["playlist"]["tracks"]),
        tracks
    );
    assert_eq!(
        as_tracks(&fixture("wire/api_sessions.json")[0]["playlist"]["tracks"]),
        tracks
    );
    assert_eq!(as_tracks(&fixture("wire/playlist_tracks.json")), tracks);

    let history = fixture("wire/play_history.json");
    let played = history
        .as_array()
        .unwrap()
        .iter()
        .map(|played| {
            assert!(played["playedAt"].is_string());
            serde_json::from_value::<ApiTrack>(played["track"].clone()).unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(played, [tracks[0].clone(), tracks[1].clone()]);

    let playlist = fixture("wire/api_playlist.json");
    assert_eq!(playlist["trackCount"], 3);
}

#[test_log::test]
fn the_file_info_bodies_match_what_playable_gives() {
    let tracks = tracks();
    let infos = fixture("wire/files_tracks_info.json");
    let infos = infos.as_array().unwrap();
    assert_eq!(infos.len(), tracks.len());
    for (info, track) in infos.iter().zip(&tracks) {
        assert_eq!(info["id"], serde_json::to_value(&track.track_id).unwrap());
        assert_eq!(info["title"], track.title());
        assert_eq!(info["duration"], track.duration());
        assert_eq!(info["artist"].as_str(), track.subtitle());
    }
    assert_eq!(fixture("wire/files_track_info.json"), infos[0]);
    assert_eq!(
        infos[2]["albumId"],
        serde_json::to_value(Id::String("0886445635850".into())).unwrap()
    );
}
