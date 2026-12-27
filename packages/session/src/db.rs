//! Database operations for session management.
//!
//! This module contains internal database query implementations for session, playlist,
//! connection, and player operations. All functions in this module are private to the
//! crate and are exposed through the public API in the parent module.
//!
//! The database layer handles:
//! * Session CRUD operations
//! * Playlist and track management
//! * Connection and player registration
//! * Audio zone associations

use std::sync::Arc;

use moosicbox_audio_zone::models::Player;
use moosicbox_json_utils::{
    ParseError, ToValueType,
    database::{DatabaseFetchError, ToValue as _},
};
use moosicbox_media_models::{ApiMediaItem, MediaKind};
use moosicbox_music_models::ApiSource;
use moosicbox_session_models::{
    Connection, media_quality_from_row, media_quality_to_database_values,
};
use switchy_database::{
    Database, DatabaseValue,
    config::ConfigDatabase,
    profiles::LibraryDatabase,
    query::{FilterableQuery as _, SortDirection, qualified_column, select, where_in},
};

use crate::models::{self, CreateSession, PlaybackTarget, Session, SessionPlaylist, UpdateSession};

/// Reads a row's stored item, its `data` column.
fn item_from_row(row: &switchy_database::Row) -> Result<ApiMediaItem, DatabaseFetchError> {
    Ok(row.to_value("data")?)
}

/// An item's stored form, for its `data` column.
fn item_data(item: &ApiMediaItem) -> Result<DatabaseValue, DatabaseFetchError> {
    DatabaseValue::try_from(item)
        .map_err(|e| DatabaseFetchError::Parse(ParseError::Parse(format!("data: {e:?}"))))
}

pub async fn get_session_playlist_items(
    db: &LibraryDatabase,
    session_playlist_id: u64,
) -> Result<Vec<ApiMediaItem>, DatabaseFetchError> {
    db.select("session_playlist_items")
        .where_eq("session_playlist_id", session_playlist_id)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await?
        .iter()
        .map(item_from_row)
        .collect()
}

/// Appends `items` to the session playlist `session_playlist_id`, in order.
async fn insert_session_playlist_items(
    db: &dyn Database,
    session_playlist_id: u64,
    items: &[ApiMediaItem],
) -> Result<(), DatabaseFetchError> {
    for item in items {
        log::trace!("insert_session_playlist_items: Inserting item {item:?}");
        db.insert("session_playlist_items")
            .value("session_playlist_id", session_playlist_id)
            .value("media_type", item.kind())
            .value("media_id", item.id().to_string())
            .value("api_source", item.api_source().to_string())
            .value("data", item_data(item)?)
            .execute(db)
            .await?;
    }

    Ok(())
}

/// The queue of the session `session_id`.
pub async fn get_session_playlist(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<Option<SessionPlaylist>, DatabaseFetchError> {
    let session = db
        .select("sessions")
        .columns(&["session_playlist_id"])
        .where_eq("id", session_id)
        .execute_first(&**db)
        .await?;

    match session {
        Some(session) => get_playlist(db, session.to_value("session_playlist_id")?).await,
        None => Ok(None),
    }
}

/// The session playlist `id`.
pub async fn get_playlist(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<SessionPlaylist>, DatabaseFetchError> {
    if let Some(playlist) = &db
        .select("session_playlists")
        .where_eq("id", id)
        .execute_first(&**db)
        .await?
    {
        Ok(Some(
            session_playlist_as_model_query(playlist, db.into()).await?,
        ))
    } else {
        Ok(None)
    }
}

/// The id of the audio zone `session_id` plays in, if any. The zone itself lives in the
/// config database: look it up there.
pub async fn get_session_audio_zone_id(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<Option<u64>, DatabaseFetchError> {
    let session = db
        .select("sessions")
        .where_eq("id", session_id)
        .execute_first(&**db)
        .await?;

    Ok(match session.as_ref().map(playback_target).transpose()? {
        Some(Some(PlaybackTarget::AudioZone { audio_zone_id })) => Some(audio_zone_id),
        _ => None,
    })
}

pub async fn get_session_playing(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<bool>, DatabaseFetchError> {
    Ok(db
        .select("sessions")
        .columns(&["playing"])
        .where_eq("id", id)
        .execute_first(&**db)
        .await?
        .and_then(|row| row.get("playing"))
        .map(|x| x.to_value_type() as Result<Option<bool>, _>)
        .transpose()?
        .flatten())
}

pub async fn get_session(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<Session>, DatabaseFetchError> {
    Ok(
        if let Some(session) = &db
            .select("sessions")
            .where_eq("id", id)
            .execute_first(&**db)
            .await?
        {
            Some(session_as_model_query(session, db.into()).await?)
        } else {
            None
        },
    )
}

pub async fn get_sessions(db: &LibraryDatabase) -> Result<Vec<Session>, DatabaseFetchError> {
    let mut sessions = vec![];

    for session in &db.select("sessions").execute(&**db).await? {
        sessions.push(session_as_model_query(session, db.into()).await?);
    }

    Ok(sessions)
}

pub async fn create_session(
    db: &LibraryDatabase,
    session: &CreateSession,
) -> Result<Session, DatabaseFetchError> {
    let mut playlist: SessionPlaylist = db
        .insert("session_playlists")
        .execute(&**db)
        .await?
        .to_value_type()?;

    insert_session_playlist_items(&**db, playlist.id, &session.playlist.items).await?;
    playlist.items.clone_from(&session.playlist.items);

    let playback_target = session
        .audio_zone_id
        .map(|audio_zone_id| PlaybackTarget::AudioZone { audio_zone_id });

    let new_session: Session = db
        .insert("sessions")
        .value("session_playlist_id", playlist.id)
        .value("name", session.name.clone())
        .value(
            "playback_target",
            playback_target.as_ref().map(|x| x.as_ref().to_string()),
        )
        .value("audio_zone_id", session.audio_zone_id)
        .values(media_quality_to_database_values(session.media_quality).to_vec())
        .execute(&**db)
        .await?
        .to_value_type()?;

    Ok(Session {
        id: new_session.id,
        active: new_session.active,
        playing: new_session.playing,
        position: new_session.position,
        seek: new_session.seek,
        volume: new_session.volume,
        repeat: new_session.repeat,
        shuffle: new_session.shuffle,
        media_quality: new_session.media_quality,
        name: new_session.name,
        playback_target,
        playlist,
        schedules: vec![],
        schedule_runs: vec![],
    })
}

/// Who asks for a session to be updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Updater {
    /// Somebody who may move it.
    User,
    /// The player it plays on, which tells what it does.
    Player,
}

/// What an update did to a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Updated {
    /// It plays where it did, or isn't there.
    InPlace,
    /// It moved here from another target.
    MovedFrom(PlaybackTarget),
    /// Nothing: the player who told of the update is one the session has left.
    Left,
}

/// Updates the session, its queue included, in one transaction.
pub async fn update_session(
    db: &LibraryDatabase,
    session: &UpdateSession,
    updater: Updater,
) -> Result<Updated, DatabaseFetchError> {
    let tx = db.begin_transaction().await?;

    match update_session_in(&*tx, session, updater).await {
        Ok(outcome) => {
            tx.commit().await?;
            log::trace!("update_session: Finished updating session: {outcome:?}");
            Ok(outcome)
        }
        Err(e) => {
            if let Err(e) = tx.rollback().await {
                log::error!("update_session: Failed to roll back: {e:?}");
            }
            Err(e)
        }
    }
}

async fn update_session_in(
    tx: &dyn Database,
    session: &UpdateSession,
    updater: Updater,
) -> Result<Updated, DatabaseFetchError> {
    // This write changes nothing, but has concurrent updates wait for each other before they
    // read anything: SQLite refuses a transaction that read before another one wrote
    let Some(row) = tx
        .update("sessions")
        .where_eq("id", session.session_id)
        .value("id", session.session_id)
        .execute(tx)
        .await?
        .into_iter()
        .next()
    else {
        log::debug!("update_session: No session {}", session.session_id);
        return Ok(Updated::InPlace);
    };

    let left = playback_target(&row)?.filter(|target| *target != session.playback_target);
    if left.is_some() && updater == Updater::Player {
        return Ok(Updated::Left);
    }

    if let Some(playlist) = &session.playlist {
        // The one of the session, whatever the update says: players don't know it
        let playlist_id: u64 = row.to_value("session_playlist_id")?;
        log::trace!("update_session: Replacing the items of playlist {playlist_id}");
        tx.delete("session_playlist_items")
            .where_eq("session_playlist_id", playlist_id)
            .execute(tx)
            .await?;
        insert_session_playlist_items(tx, playlist_id, &playlist.items).await?;
    }

    let values = session_values(session);
    log::trace!("update_session: Updating session values values={values:?}");
    tx.update("sessions")
        .where_eq("id", session.session_id)
        .values(values)
        .execute(tx)
        .await?;

    Ok(left.map_or(Updated::InPlace, Updated::MovedFrom))
}

/// The columns that `session` sets.
fn session_values(session: &UpdateSession) -> Vec<(&'static str, DatabaseValue)> {
    let (audio_zone_id, connection_id, output_id) = match &session.playback_target {
        PlaybackTarget::AudioZone { audio_zone_id } => (
            DatabaseValue::UInt64(*audio_zone_id),
            DatabaseValue::Null,
            DatabaseValue::Null,
        ),
        PlaybackTarget::ConnectionOutput {
            connection_id,
            output_id,
        } => (
            DatabaseValue::Null,
            DatabaseValue::String(connection_id.to_owned()),
            DatabaseValue::String(output_id.to_owned()),
        ),
    };
    let mut values = vec![
        (
            "playback_target",
            DatabaseValue::String(session.playback_target.as_ref().to_string()),
        ),
        ("audio_zone_id", audio_zone_id),
        ("connection_id", connection_id),
        ("output_id", output_id),
    ];

    if let Some(name) = &session.name {
        values.push(("name", DatabaseValue::String(name.clone())));
    }
    if let Some(active) = session.active {
        values.push(("active", DatabaseValue::Bool(active)));
    }
    if let Some(playing) = session.playing {
        values.push(("playing", DatabaseValue::Bool(playing)));
    }
    if let Some(position) = session.position {
        values.push(("position", DatabaseValue::Int64(i64::from(position))));
    }
    if let Some(seek) = session.seek {
        #[allow(clippy::cast_possible_truncation)]
        values.push(("seek", DatabaseValue::Int64(seek as i64)));
    }
    if let Some(volume) = session.volume {
        values.push(("volume", DatabaseValue::Real64(volume)));
    }
    if let Some(repeat) = session.repeat {
        values.push((
            "repeat_mode",
            DatabaseValue::String(repeat.as_ref().to_string()),
        ));
    }
    if let Some(shuffle) = &session.shuffle {
        values.push(("shuffle", shuffle.to_database_value()));
    }
    if let Some(quality) = session.media_quality {
        values.extend(media_quality_to_database_values(quality));
    }

    values
}

pub async fn delete_session(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<(), DatabaseFetchError> {
    log::debug!("Deleting session_playlist_items for session_id={session_id}");
    db.delete("session_playlist_items")
        .where_in(
            "session_playlist_items.id",
            select("session_playlist_items")
                .columns(&["session_playlist_items.id"])
                .join(
                    "session_playlists",
                    (
                        qualified_column("session_playlist_items", "session_playlist_id"),
                        qualified_column("session_playlists", "id"),
                    ),
                )
                .join(
                    "sessions",
                    (
                        qualified_column("sessions", "session_playlist_id"),
                        qualified_column("session_playlists", "id"),
                    ),
                )
                .where_eq("sessions.id", session_id),
        )
        .execute(&**db)
        .await?;

    log::debug!("Deleting active_players for session_id={session_id}");
    db.delete("active_players")
        .where_eq("session_id", session_id)
        .execute(&**db)
        .await?;

    log::debug!("Deleting session_schedules for session_id={session_id}");
    crate::schedule::delete_session_schedules(db, session_id).await?;

    log::debug!("Deleting session for session_id={session_id}");
    let playlist_id: u64 = db
        .delete("sessions")
        .where_eq("id", session_id)
        .execute(&**db)
        .await?
        .into_iter()
        .next()
        .ok_or(DatabaseFetchError::InvalidRequest)?
        .to_value("session_playlist_id")?;

    log::debug!("Deleting session_playlists for session_id={session_id}");
    db.delete("session_playlists")
        .where_eq("id", playlist_id)
        .execute(&**db)
        .await?;

    Ok(())
}

pub async fn get_connections(
    db: &ConfigDatabase,
) -> Result<Vec<models::Connection>, DatabaseFetchError> {
    let mut connections = vec![];

    for connection in &db.select("connections").execute(&**db).await? {
        connections.push(connection_as_model_query(connection, db.into()).await?);
    }

    Ok(connections)
}

pub async fn register_connection(
    db: &ConfigDatabase,
    connection: &models::RegisterConnection,
) -> Result<models::Connection, DatabaseFetchError> {
    let row: models::Connection = db
        .upsert("connections")
        .where_eq("id", connection.connection_id.clone())
        .value("id", connection.connection_id.clone())
        .value("name", connection.name.clone())
        .execute_first(&**db)
        .await?
        .to_value_type()?;

    Ok(models::Connection {
        id: row.id.clone(),
        name: row.name,
        created: row.created,
        updated: row.updated,
        players: get_players(db, &row.id).await?,
    })
}

pub async fn delete_connection(
    db: &ConfigDatabase,
    connection_id: &str,
) -> Result<(), DatabaseFetchError> {
    db.delete("players")
        .where_in(
            "players.id",
            select("players")
                .columns(&["players.id"])
                .join(
                    "connections",
                    (
                        qualified_column("connections", "id"),
                        qualified_column("players", "connection_id"),
                    ),
                )
                .where_eq("connections.id", connection_id),
        )
        .execute(&**db)
        .await?;

    db.delete("connections")
        .where_eq("id", connection_id)
        .execute(&**db)
        .await?;

    Ok(())
}

pub async fn get_players(
    db: &ConfigDatabase,
    connection_id: &str,
) -> Result<Vec<Player>, DatabaseFetchError> {
    Ok(db
        .select("players")
        .where_eq("connection_id", connection_id)
        .execute(&**db)
        .await?
        .to_value_type()?)
}

pub async fn create_player(
    db: &ConfigDatabase,
    connection_id: &str,
    player: &models::RegisterPlayer,
) -> Result<Player, DatabaseFetchError> {
    Ok(db
        .upsert("players")
        .where_eq("connection_id", connection_id)
        .where_eq("audio_output_id", &player.audio_output_id)
        .where_eq("name", &player.name)
        .value("connection_id", connection_id)
        .value("name", &player.name)
        .value("audio_output_id", &player.audio_output_id)
        .value("available", 1)
        .execute_first(&**db)
        .await?
        .to_value_type()?)
}

/// The kind of output an ID names, like `cpal` in `cpal:Speakers`. Outputs of
/// different kinds register separately.
fn output_kind(audio_output_id: &str) -> &str {
    audio_output_id
        .split_once(':')
        .map_or(audio_output_id, |(kind, _)| kind)
}

/// Marks the connection's players unavailable when they're of a kind in
/// `registered` but not in it: their device no longer has them.
pub async fn mark_missing_players_unavailable(
    db: &ConfigDatabase,
    connection_id: &str,
    registered: &[models::RegisterPlayer],
) -> Result<(), DatabaseFetchError> {
    let kinds = registered
        .iter()
        .map(|player| output_kind(&player.audio_output_id))
        .collect::<std::collections::BTreeSet<_>>();

    for player in get_players(db, connection_id).await? {
        let missing = kinds.contains(output_kind(&player.audio_output_id))
            && !registered.iter().any(|registered| {
                registered.audio_output_id == player.audio_output_id
                    && registered.name == player.name
            });
        if missing && player.available {
            db.update("players")
                .where_eq("id", player.id)
                .value("available", 0)
                .execute(&**db)
                .await?;
        }
    }

    Ok(())
}

pub async fn delete_player(db: &ConfigDatabase, player_id: u64) -> Result<(), DatabaseFetchError> {
    db.delete("players")
        .where_eq("id", player_id)
        .execute(&**db)
        .await?;

    Ok(())
}

pub async fn delete_library_track_from_session_playlists(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<ApiMediaItem>, DatabaseFetchError> {
    Ok(
        delete_library_tracks_from_session_playlists(db, Some(&[id]))
            .await?
            .into_iter()
            .next(),
    )
}

pub async fn delete_library_tracks_from_session_playlists(
    db: &LibraryDatabase,
    ids: Option<&[u64]>,
) -> Result<Vec<ApiMediaItem>, DatabaseFetchError> {
    if ids.is_some_and(<[u64]>::is_empty) {
        return Ok(vec![]);
    }

    db.delete("session_playlist_items")
        .where_eq("media_type", MediaKind::Track)
        .where_eq("api_source", ApiSource::library().to_string())
        .filter_if_some(ids.map(|ids| {
            where_in(
                "media_id",
                ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            )
        }))
        .execute(&**db)
        .await?
        .iter()
        .map(item_from_row)
        .collect()
}

async fn connection_as_model_query(
    row: &switchy_database::Row,
    db: Arc<Box<dyn Database>>,
) -> Result<Connection, DatabaseFetchError> {
    let id = row.to_value::<String>("id")?;
    let players = get_players(&db.clone().into(), &id).await?;
    Ok(Connection {
        id,
        name: row.to_value("name")?,
        created: row.to_value("created")?,
        updated: row.to_value("updated")?,
        players,
    })
}

/// Where the session in `row` plays: the only place that is kept.
fn playback_target(
    row: &switchy_database::Row,
) -> Result<Option<PlaybackTarget>, DatabaseFetchError> {
    let target: Option<String> = row.to_value("playback_target")?;

    Ok(
        match target.and_then(|x| PlaybackTarget::default_from_str(&x)) {
            Some(PlaybackTarget::AudioZone { .. }) => Some(PlaybackTarget::AudioZone {
                audio_zone_id: row.to_value("audio_zone_id")?,
            }),
            Some(PlaybackTarget::ConnectionOutput { .. }) => {
                Some(PlaybackTarget::ConnectionOutput {
                    connection_id: row.to_value("connection_id")?,
                    output_id: row.to_value("output_id")?,
                })
            }
            None => None,
        },
    )
}

async fn session_as_model_query(
    row: &switchy_database::Row,
    db: Arc<Box<dyn Database>>,
) -> Result<Session, DatabaseFetchError> {
    let id = row.to_value("id")?;
    let playlist_id = row.to_value("session_playlist_id")?;

    match get_playlist(&db.clone().into(), playlist_id).await? {
        Some(playlist) => Ok(Session {
            id,
            name: row.to_value("name")?,
            active: row.to_value("active")?,
            playing: row.to_value("playing")?,
            position: row.to_value("position")?,
            #[allow(clippy::cast_precision_loss)]
            seek: row.to_value::<Option<i64>>("seek")?.map(|x| x as f64),
            volume: row.to_value("volume")?,
            repeat: row
                .to_value::<Option<String>>("repeat_mode")?
                .and_then(|x| x.parse().ok())
                .unwrap_or_default(),
            shuffle: models::Shuffle::from_stored(
                row.to_value::<Option<String>>("shuffle")?.as_deref(),
            ),
            media_quality: media_quality_from_row(row)?,
            playback_target: playback_target(row)?,
            playlist,
            schedules: crate::schedule::get_schedules(&db.clone().into(), id).await?,
            schedule_runs: crate::schedule::get_schedule_runs(&db.into(), id).await?,
        }),
        None => Err(DatabaseFetchError::InvalidRequest),
    }
}

async fn session_playlist_as_model_query(
    row: &switchy_database::Row,
    db: Arc<Box<dyn Database>>,
) -> Result<SessionPlaylist, DatabaseFetchError> {
    let id = row.to_value("id")?;
    let items = get_session_playlist_items(&db.clone().into(), id).await?;
    log::trace!("Got SessionPlaylistItems for session_playlist {id}: {items:?}");

    Ok(SessionPlaylist { id, items })
}

/// Records that `session_id` started playing `item`, unless it is already the
/// session's most recent play.
pub async fn record_play(
    db: &LibraryDatabase,
    session_id: u64,
    item: &ApiMediaItem,
) -> Result<(), DatabaseFetchError> {
    let media_id = item.id().to_string();
    let source = item.api_source().to_string();

    let last = db
        .select("play_history")
        .where_eq("session_id", session_id)
        .sort("id", SortDirection::Desc)
        .limit(1)
        .execute_first(&**db)
        .await?;

    if let Some(last) = &last
        && last.to_value::<MediaKind>("media_type")? == item.kind()
        && last.to_value::<String>("media_id")? == media_id
        && last.to_value::<String>("api_source")? == source
    {
        return Ok(());
    }

    db.insert("play_history")
        .value("session_id", session_id)
        .value("media_type", item.kind())
        .value("media_id", media_id)
        .value("api_source", source)
        .value("data", item_data(item)?)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Returns the most recent `limit` plays across all sessions, newest first.
pub async fn get_play_history(
    db: &LibraryDatabase,
    limit: usize,
) -> Result<Vec<models::ApiPlayedItem>, DatabaseFetchError> {
    db.select("play_history")
        .sort("id", SortDirection::Desc)
        .limit(limit)
        .execute(&**db)
        .await?
        .iter()
        .map(|row| {
            Ok(models::ApiPlayedItem {
                played_at: row.to_value("played_at")?,
                item: item_from_row(row)?,
            })
        })
        .collect()
}
