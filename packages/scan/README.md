# MoosicBox Scan

Music library scanning system for discovering, analyzing, and indexing audio files from local storage and music API sources.

## Overview

The MoosicBox Scan package provides music library scanning capabilities for the MoosicBox server. It supports scanning both local audio files and remote music APIs (Tidal, Qobuz, etc.) to build and maintain the music library database.

## Features

### Core Scanning

- **Local File Scanning**: Recursive directory scanning for audio files
- **Music API Scanning**: Integration with external music services (via `moosicbox_music_api`)
- **Multi-Format Support**: MP3, FLAC, AAC, and Opus audio files
- **Metadata Extraction**: Basic metadata from ID3, Vorbis, and MP4 tags
- **Cover Art Handling**: Album and artist cover image extraction and caching
- **Progress Tracking**: Scan progress events and listener system

### Supported Operations

- Enable/disable scan origins (Local, Tidal, Qobuz, etc.)
- Manage local scan paths (add, remove, list)
- Run scans on-demand via API
- Track scan progress through event listeners

## Architecture

The package is organized into several modules:

- **`lib.rs`**: Core scanner implementation and origin management
- **`local.rs`**: Local filesystem scanning (requires `local` feature)
- **`music_api.rs`**: Remote music API scanning
- **`api.rs`**: REST API endpoints for scan operations (requires `api` feature)
- **`event.rs`**: Progress event system for scan tracking
- **`output.rs`**: Scan result processing and database updates
- **`db/`**: Database operations for scan locations and origins

## Usage

### Basic Scanning

```rust
use moosicbox_scan::{Scanner, ScanOrigin, event::ScanTask};
use moosicbox_music_api::MusicApis;
use switchy_database::profiles::LibraryDatabase;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db = LibraryDatabase::new(/* ... */);
    let music_apis = MusicApis::default();

    // Create scanner for local files
    let scanner = Scanner::from_origin(&db, ScanOrigin::Local).await?;

    // Run scan
    scanner.scan(music_apis, &db).await?;

    Ok(())
}
```

### Managing Scan Paths (Local)

```rust
use moosicbox_scan::{add_scan_path, get_scan_paths, remove_scan_path};

async fn manage_paths(db: &LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
    // Add a path to scan
    add_scan_path(db, "/home/user/Music").await?;

    // Get all configured paths
    let paths = get_scan_paths(db).await?;
    println!("Scan paths: {:?}", paths);

    // Remove a path
    remove_scan_path(db, "/home/user/Music").await?;

    Ok(())
}
```

### Managing Scan Origins

```rust
use std::str::FromStr;

use moosicbox_scan::{enable_scan_origin, disable_scan_origin, get_scan_origins, ScanOrigin};

async fn manage_origins(db: &LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
    let tidal = ScanOrigin::from_str("API:TIDAL")?;

    // Enable a music API origin
    enable_scan_origin(db, &tidal).await?;

    // Get all enabled origins
    let origins = get_scan_origins(db).await?;

    // Disable an origin
    disable_scan_origin(db, &tidal).await?;

    Ok(())
}
```

### Running Scans

```rust
use std::str::FromStr;

use moosicbox_scan::{run_scan, ScanOrigin};

async fn scan_library(
    db: &LibraryDatabase,
    music_apis: MusicApis,
) -> Result<(), Box<dyn std::error::Error>> {
    let tidal = ScanOrigin::from_str("API:TIDAL")?;

    // Scan specific origins. Every one is tried, whichever others fail
    let report = run_scan(
        Some(vec![ScanOrigin::Local, tidal]),
        db,
        music_apis.clone(),
    ).await?;

    println!(
        "{} scanned, {} skipped, {} failed",
        report.scanned,
        report.skipped(),
        report.failed(),
    );
    for origin in &report.failed_origins {
        println!("{:?} couldn't be scanned", origin.origin);
    }

    // Scan all enabled origins
    run_scan(None, db, music_apis).await?;

    Ok(())
}
```

### Progress Tracking

```rust
use moosicbox_scan::event::{add_progress_listener, ProgressEvent};

async fn track_progress() {
    add_progress_listener(Box::new(|event| {
        Box::pin(async move {
            match event {
                ProgressEvent::ScanCountUpdated { scanned, total, .. } => {
                    println!("Total files to scan: {}", total);
                }
                ProgressEvent::ItemScanned { scanned, total, .. } => {
                    println!("Progress: {}/{}", scanned, total);
                }
                ProgressEvent::ScanFinished { scanned, total, .. } => {
                    println!("Scan complete: {} items scanned", scanned);
                }
                _ => {}
            }
        })
    }))
    .await;
}
```

### Cancellation

```rust
use moosicbox_scan::cancel;

async fn cancel_scan() {
    // Cancel any running scans
    cancel();
}
```

## REST API Endpoints

When the `api` feature is enabled, the following endpoints are available:

### Service Binding

Use `moosicbox_scan::api::bind_services` to register all scan endpoints on an Actix scope:

```rust
use actix_web::web;
use moosicbox_scan::api::bind_services;

let scan_scope = bind_services(web::scope("/scan"));
```

- `POST /run-scan?origins=LOCAL,API:TIDAL` - Run a scan synchronously and get its report: how many files were scanned, skipped and failed, which were left out and why, and the origins that failed (then with status 500)
- `POST /start-scan?origins=LOCAL` - Start a scan asynchronously
- `GET /scan-origins` - Get enabled scan origins (requires `local` feature)
- `POST /scan-origins?origin=API:TIDAL` - Enable a scan origin
- `DELETE /scan-origins?origin=API:TIDAL` - Disable a scan origin
- `GET /scan-paths` - Get local scan paths (requires `local` feature)
- `POST /scan-paths?path=/music` - Add a local scan path (requires `local` feature)
- `GET /scan-path-removal?path=/music` - Get how many tracks removing a scan path takes out of the library, and after how many days they're purged (requires `local` feature)
- `DELETE /scan-paths?path=/music` - Remove a local scan path, marking its tracks missing (requires `local` feature)
- `POST /run-scan-path?path=/music` - Scan a specific path and get its report (requires `local` feature)
- `GET /issues?limit=100` - Get the first files that scans left out, and why, with how many there are in all (100 unless given, up to 1000; requires `local` feature)
- `GET /settings` - Get how the library is scanned (requires `local` feature)
- `POST /settings?autoScan=true` - Change how the library is scanned; settings left out are kept (requires `local` feature)

`/run-scan`, `/start-scan` and `/run-scan-path` take `full=true` to read every local file again: otherwise the ones whose size and modification time are the same as when they were last read aren't opened. A library has one scan at a time, so a scan waits for the one that's running.

## Feature Flags

- `default`: `["all-formats", "api", "local", "openapi", "watch"]`
- `api`: Enables REST API endpoints
- `local`: Enables local filesystem scanning
- `watch`: Watches the local scan paths and scans again the folders whose files change, for profiles that turn it on
- `openapi`: Enables OpenAPI documentation
- `all-formats`: Enables all audio format support
- `all-os-formats`: `["aac", "flac", "opus"]`
- `aac`: AAC/M4A format support
- `flac`: FLAC format support
- `mp3`: MP3 format support
- `opus`: Opus format support
- `fail-on-warnings`: Treat warnings as errors

## Dependencies

Key dependencies from `Cargo.toml`:

```toml
[dependencies]
moosicbox_audiotags = { workspace = true, optional = true }  # Metadata extraction
moosicbox_lofty = { workspace = true, optional = true }      # Audio properties
mp3-duration = { workspace = true, optional = true }         # MP3 duration calculation
moosicbox_files = { workspace = true }                       # File utilities
moosicbox_library = { workspace = true }                     # Database models
moosicbox_music_api = { workspace = true }                   # Music API integration
moosicbox_search = { workspace = true }                      # Search index updates
```

## Implementation Details

### Local Scanning

The local scanner (`local.rs`):

1. Walks directory trees, following links (see Links below)
2. Identifies audio files by extension (`.flac`, `.m4a`, `.mp3`, `.opus`), in upper or lower case, leaving out trash cans and other programs' data (`._*`, `.Trash*`, `.stversions`, `.git` and the like). Other names that start with a dot, such as `...And Justice for All`, are scanned
3. Extracts metadata using `moosicbox_audiotags` and `moosicbox_lofty`
4. Searches for cover art in album directories or embedded in files
5. Updates the library database with discovered tracks
6. Marks the tracks whose files are gone missing, finds missing ones that are back, and purges ones missing for too long (`missing.rs`, see below)

### Files Left Out

A file that can't be scanned doesn't stop the others. It's left out, and kept
in the `scan_issues` table with the reason until its folder is scanned again:

- `FAILED`: it couldn't be read, such as a broken music file, or a scan path
  that can't be reached or is empty
- `SKIPPED`: it can't be stored, such as one whose path isn't UTF-8, or it's
  a library track's file that scans leave out for its name (the library keeps
  the track)

A track that's in the library already stays there when its file breaks.
What a scan doesn't know, such as an album's date or cover, is left as it is
in the library. Covers whose files are deleted from disk are removed.

### Links

Symbolic links to files and folders are followed, once each: what's in the
scan path anyway is only scanned where it is, two links to the same place
count once, and links that go in circles end. A link up to a folder around the
scan path or around the link itself, such as Wine's `z:`, is skipped and
reported, and the tracks the library has from behind it stay. A track keeps its likes and playlists when another link to its
folder, or the folder itself as a scan path, is added. While a link's target
can't be reached or is an empty folder, the tracks behind it aren't marked
missing.

### Missing Files

A track whose file a scan doesn't find any more is marked missing rather than
deleted. It stays in the library, so likes, playlists and play history keep
it, but it's left out of the listings, search, and album and artist playback.
Albums all of whose tracks are missing drop out too, as do artists all of
whose albums are. When a later scan finds the file again, the track is back
as it was.

A scan only marks tracks missing when it can tell their files are gone:

- When the scan path can't be reached, or is an empty folder, as an unplugged
  drive or an unmounted network share leaves, none of its tracks are marked,
  also when it's inside another scan path that is there
- Tracks in a folder that's there but can't be read are left as they are
- So are tracks whose files are there but that scans leave out for their names
- A folder deleted from a scan path that's there takes its tracks with it
- Removing a scan path marks its tracks missing at once, but for those in
  another scan path

A track stays the same one when its file is moved or renamed, also when files
swap names or are renumbered: its size, duration and tags say which it is. When
several files or tracks are equal, or a file gets new tags and another name
between two scans, it's a new track, and the old one is missing. So it is when
another song, with another title and length, takes a file's place. To move music
to another drive, either remove the old scan path first, or add and scan the new
one first: the tracks go on in the equal files at the new place.

Music files removed from the library (see the library package's Removing
section) are left out of scans until they're let back in, and don't count
as missing.

Tracks missing for longer than 30 days are purged after a scan: deleted from
the library, with the albums and artists they leave without tracks.
`MOOSICBOX_PURGE_MISSING_TRACKS_AFTER_DAYS` changes how many days, and `0`
keeps missing tracks until their files come back.

### Scanning Changed Folders

With the `watch` feature, a profile whose `autoScan` setting is on (it's off
until turned on) has its local scan paths watched for changes (`watch.rs`):

1. A new, changed, moved or deleted music file or picture marks the folder it's in, and a new folder marks itself
2. Trash cans, other programs' data, and other kinds of files (such as half-downloaded `.part` files), are ignored
3. Marked folders are scanned together once nothing has changed for 5 seconds, or a minute after the first change while files keep changing
4. A folder inside one already marked is only scanned once, with the folder around it

Call `moosicbox_scan::watch::refresh(profile, &db)` when a profile is loaded
and whenever its settings or scan paths change; the API endpoints do this
themselves. Deleted files mark their tracks missing (see Missing Files).

### Music API Scanning

The music API scanner (`music_api.rs`):

1. Fetches albums from configured music services
2. Retrieves tracks for each album
3. Downloads and caches cover artwork
4. Creates database entries for artists, albums, and tracks
5. Stores API source mappings for external content

### Database Integration

Scan results are processed through `ScanOutput` which:

- Deduplicates artists and albums
- Handles cover art caching
- Batch inserts/updates library database
- Rebuilds global search index

## Error Handling

```rust
use moosicbox_scan::ScanError;

match scanner.scan(music_apis, &db).await {
    Ok(report) => println!("Scanned {}, left out {}", report.scanned, report.issues.len()),
    Err(ScanError::DatabaseFetch(e)) => eprintln!("Database error: {}", e),
    Err(ScanError::Local(e)) => eprintln!("Local scan error: {}", e),
    Err(ScanError::MusicApi(e)) => eprintln!("Music API error: {}", e),
    Err(e) => eprintln!("Scan error: {}", e),
}
```

## See Also

- [moosicbox_scan_models](models/README.md) - Data models for scan operations
- [moosicbox_library](../library/README.md) - Library database management
- [moosicbox_music_api](../music_api/README.md) - Music API integrations
- [moosicbox_files](../files/README.md) - File handling utilities
