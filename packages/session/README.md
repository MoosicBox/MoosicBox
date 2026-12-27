# MoosicBox Session

Session management library for the MoosicBox ecosystem, providing basic user session handling, playback state management, and connection tracking for audio devices and players.

## Features

- **Session Management**: Create, update, and delete user sessions
- **Playback State**: Track session playback state and playlist management
- **Audio Zone Integration**: Associate sessions with audio zones and players
- **Connection Management**: Track device connections and player registrations
- **Database Integration**: Store session data with PostgreSQL and SQLite support
- **Event System**: Optional event notifications for player updates
- **OpenAPI Support**: Optional OpenAPI schema generation for session endpoints
- **Audio Format Features**: Configurable format support with `aac`, `flac`, `mp3`, `opus`, `all-os-formats`, and `all-formats`

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
moosicbox_session = "0.1.4"
```

Enable optional features as needed:

```toml
[dependencies]
moosicbox_session = { version = "0.1.4", features = ["api"] }
```

```toml
[dependencies]
moosicbox_session = { version = "0.1.4", features = ["events"] }
```

```toml
[dependencies]
moosicbox_session = { version = "0.1.4", features = ["api", "openapi"] }
```

## Usage

### Creating and Managing Sessions

```rust
use moosicbox_session::{create_session, get_session, update_session, delete_session};
use moosicbox_media_models::{AudioQualityTier, MediaQualityRequest};
use moosicbox_session::models::{CreateSession, CreateSessionPlaylist, UpdateSession, PlaybackTarget};
use switchy_database::profiles::LibraryDatabase;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db: LibraryDatabase = /* your database connection */;

    // Create a new session
    let new_session = CreateSession {
        name: "My Music Session".to_string(),
        audio_zone_id: Some(1),
        playlist: CreateSessionPlaylist {
            // The queue: `ApiMediaItem`s (tracks and videos), stored as tagged JSON
            items: vec![],
        },
        // What its items are fetched at: the best audio, no video
        media_quality: MediaQualityRequest::default(),
    };

    let session = create_session(&db, &new_session).await?;
    println!("Created session: {}", session.id);

    // Update session
    let session_update = UpdateSession {
        session_id: session.id,
        profile: "default".to_string(),
        playback_target: PlaybackTarget::AudioZone { audio_zone_id: 1 },
        play: Some(false),
        stop: Some(true),
        name: Some("Paused Session".to_string()),
        active: Some(false),
        playing: Some(false),
        position: Some(2),     // Playlist position index
        seek: None,
        volume: Some(0.8),     // 80% volume
        playlist: None,
        quality: None,
        media_quality: Some(MediaQualityRequest::audio_only(AudioQualityTier::Lossless)),
        ..Default::default()
    };

    update_session(&db, &session_update).await?;

    // Get session
    let session = get_session(&db, session.id).await?;
    println!("Session state: {:?}", session);

    Ok(())
}
```

### Managing Connections and Players

```rust
use moosicbox_session::{
    register_connection,
    get_connections,
    create_players,
    get_players,
    delete_connection,
    delete_player,
};
use moosicbox_session::models::{RegisterConnection, RegisterPlayer};
use switchy_database::config::ConfigDatabase;

async fn setup_connections(db: &ConfigDatabase) -> Result<(), Box<dyn std::error::Error>> {
    // Register a new connection
    let connection = RegisterConnection {
        connection_id: "device-123".to_string(),
        name: "Living Room Speaker".to_string(),
        players: vec![
            RegisterPlayer {
                name: "Main Speaker".to_string(),
                audio_output_id: "speaker-1".to_string(),
            }
        ],
    };

    let registered = register_connection(db, &connection).await?;
    println!("Registered connection: {}", registered.id);

    // Get all connections
    let connections = get_connections(db).await?;
    for conn in connections {
        println!("Connection: {} with {} players", conn.name, conn.players.len());
    }

    // Register additional players to an existing connection
    let additional_players = vec![RegisterPlayer {
        name: "Kitchen Speaker".to_string(),
        audio_output_id: "speaker-2".to_string(),
    }];
    let created_players = create_players(db, "device-123", &additional_players).await?;
    println!("Added {} player(s)", created_players.len());

    // Get players for a specific connection
    let players = get_players(db, "device-123").await?;
    println!("Device has {} player(s)", players.len());

    // Delete a player by ID
    if let Some(conn) = connections.first() {
        if let Some(player) = conn.players.first() {
            delete_player(db, player.id).await?;
            println!("Deleted player: {}", player.id);
        }
    }

    // Delete a connection
    delete_connection(db, "device-123").await?;
    println!("Deleted connection");

    Ok(())
}
```

### Session Playlist Management

```rust
use moosicbox_media_models::Playable as _;
use moosicbox_session::{get_session_playlist, get_session_playlist_items};

async fn manage_playlist(db: &LibraryDatabase, session_id: u64) -> Result<(), Box<dyn std::error::Error>> {
    // Get session playlist
    if let Some(playlist) = get_session_playlist(db, session_id).await? {
        println!("Session playlist: {}", playlist.id);
        println!("Playlist has {} items", playlist.items.len());

        // Display the items (tracks and videos) in the playlist
        for item in &playlist.items {
            println!("{}: {}", item.kind(), item.title());
        }

        // Or get the items separately by playlist ID
        let items = get_session_playlist_items(db, playlist.id).await?;
        println!("Retrieved {} items", items.len());
    }

    Ok(())
}
```

### Audio Zone Integration

```rust
use moosicbox_session::{get_session_audio_zone, update_session};
use moosicbox_session::models::{PlaybackTarget, UpdateSession};

async fn manage_audio_zone(
    db: &LibraryDatabase,
    config_db: &ConfigDatabase,
    session_id: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    // Get current audio zone (the session's zone id is in the library database, the zone
    // and its players in the config database)
    if let Some(audio_zone) = get_session_audio_zone(db, config_db, session_id).await? {
        println!("Session audio zone: {}", audio_zone.id);
    }

    // Move the session to another audio zone
    let left = update_session(
        db,
        &UpdateSession {
            session_id,
            playback_target: PlaybackTarget::AudioZone { audio_zone_id: 456 },
            ..UpdateSession::default()
        },
    )
    .await?;
    println!("The session played on {left:?} until now");

    Ok(())
}
```

### Session State Queries

```rust
use moosicbox_session::{get_sessions, get_session_playing};

async fn query_sessions(db: &LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
    // Get all sessions
    let sessions = get_sessions(db).await?;
    println!("Found {} sessions", sessions.len());

    for session in sessions {
        // Check if session is playing
        if let Some(playing) = get_session_playing(db, session.id).await? {
            println!("Session {}: {}", session.id, if playing { "Playing" } else { "Paused" });
        }
    }

    Ok(())
}
```

### Sleep Timers and Scheduled Starts

A session can have a sleep timer, which stops it after some minutes or at the
end of its current track, and a scheduled start, which plays its queue at a
time. They're kept in the library database, so they survive restarts, and a
session has at most one of each. An end-of-track sleep timer is dropped when
the session pauses or stops, since there's nothing left for it to stop.

```rust
use moosicbox_session::{
    models::{CreateSessionSchedule, ScheduleAction, ScheduleWhen},
    set_session_schedule,
};

async fn sleep_in_half_an_hour(db: &LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
    set_session_schedule(
        db,
        &CreateSessionSchedule {
            session_id: 1,
            action: ScheduleAction::Stop,
            when: ScheduleWhen::InMinutes { minutes: 30 },
            time_zone: None,
            fade_in_seconds: None,
            stop_after_minutes: None,
        },
    )
    .await?;
    Ok(())
}
```

A schedule can also run at a time of day, read in the time zone the client
gives (an IANA name like `Europe/London`, kept with the schedule). With days
of the week it repeats on each of them; without, it runs once. A start can
fade the volume in over some seconds and stop the session again after some
minutes, like an alarm:

```rust
use moosicbox_session::{
    models::{CreateSessionSchedule, ScheduleAction, ScheduleDay, ScheduleWhen},
    set_session_schedule,
};

async fn weekday_alarm(db: &LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
    set_session_schedule(
        db,
        &CreateSessionSchedule {
            session_id: 1,
            action: ScheduleAction::Start,
            when: ScheduleWhen::TimeOfDay {
                hour: 7,
                minute: 30,
                days: ScheduleDay::WEEKDAYS.to_vec(),
            },
            time_zone: Some("Europe/London".into()),
            fade_in_seconds: Some(60),
            stop_after_minutes: Some(45),
        },
    )
    .await?;
    Ok(())
}
```

Something has to run them: the server takes the due ones with
`schedule::take_due_schedules` when `schedule::next_run_at` comes, or when the
`events` feature's schedules-updated event fires, and sends each session the
update from `schedule::schedule_update`, then records how each run went with
`schedule::record_run`. A start that fades in starts silent, and the server
raises its volume with `schedule::Fade`: to the session's, or on a UPnP renderer to the
one the renderer is at. A server that can't read that, such as the one in the apps, starts
it without a fade. If the session moves meanwhile, the fade ends where it is. Starts missed by more than ten
minutes, such as while the server was off, are skipped and recorded as missed.
Each session keeps its last five runs, which `Session` carries as
`schedule_runs`.

### API Endpoints (`api` feature)

When the `api` feature is enabled, mount the session endpoints with `api::bind_services`:

```rust
use actix_web::{App, web};
use moosicbox_session::api::bind_services;

let app = App::new().service(bind_services(web::scope("/session")));
```

This binds session routes including `/session`, `/sessions`, `/session-playlist`, `/session-playlist-items`, `/play-history`, `/session-audio-zone`, `/session-playing`, `/register-players`, `/register-connection`, and `/schedules` (GET, POST and DELETE a session's sleep timer and scheduled start).

### OpenAPI Documentation (`api` + `openapi` features)

When both the `api` and `openapi` features are enabled, export OpenAPI docs with `api::Api`:

```rust
use utoipa::OpenApi;

let openapi = moosicbox_session::api::Api::openapi();
```

### Player Update Events (`events` feature)

When the `events` feature is enabled, subscribe to and trigger player update events:

```rust
use moosicbox_session::events::{on_players_updated_event, trigger_players_updated_event};

async fn events_example() {
    on_players_updated_event(|| async { Ok(()) }).await;
    let _ = trigger_players_updated_event().await;
}
```

## Core Types

### Session

Represents a user session with playback state, playlist, and audio zone information.

### Connection

Represents a device connection with associated players.

### Player

Represents an audio output device or player within a connection.

### SessionPlaylist

Links sessions to playlists for playback management.

## Error Handling

The library uses `DatabaseFetchError` for database operations.

## Dependencies

Core dependencies:

- `moosicbox_session_models`: Session data models and types
- `moosicbox_audio_zone`: Audio zone integration
- `moosicbox_media_models`: Queued and played items (`ApiMediaItem`, tracks and videos) and `MediaQualityRequest`
- `moosicbox_music_models`: Source ids and `PlaybackQuality`
- `moosicbox_json_utils`: JSON parsing and database utilities
- `switchy_database`: Database abstraction layer
- `switchy_async`: Async runtime utilities

Optional dependencies:

- `actix-web`: Web framework for API endpoints (feature: `api`)
- `moosicbox_paging`: Pagination support (feature: `api`)
- `utoipa`: OpenAPI documentation (feature: `openapi`)

This library provides the foundation for managing user sessions and playback state in the MoosicBox ecosystem.
