# MoosicBox Configuration

Configuration utilities and file-based configuration system for MoosicBox applications.

## Overview

The MoosicBox Config package provides:

- **File-based Configuration**: JSON5-based configuration files with support for comments and trailing commas
- **Directory Management**: Configuration and cache directory path utilities
- **Profile Support**: Multi-profile configuration directory management
- **Database Integration**: Basic profile and server identity management
- **App Type Support**: Configuration for different application types (app, server, local)
- **Path Utilities**: Helper functions for creating and managing config directories
- **Config Merging**: Merge global and profile-specific configurations

## Features

### Core Functionality

- **File-based Config**: Load and parse JSON5 configuration files with comments and trailing commas
- **Path Management**: Get and create configuration directory paths
- **Profile Directories**: Manage profile-specific configuration directories
- **Cache Directories**: Handle cache directory creation and access
- **App Type Support**: Support for app, server, and local application types
- **Root Directory Configuration**: Configurable root directory for all configs
- **Automatic File Discovery**: Prefer `.json5` files but fall back to `.json` (both parsed with JSON5)

### Available Operations

- **Directory Creation**: Automatically create config and cache directories
- **Profile Management**: Create, read, upsert, and delete user profiles
- **Server Identity**: Manage unique server identity for distributed setups
- **Path Resolution**: Resolve paths for different configuration contexts

### Optional Features

- **API Module**: REST API endpoints for profile management (requires `api` feature)
- **Database Module**: Profile and identity storage (requires `db` feature)

## Installation

### From Source

```bash
git clone https://github.com/MoosicBox/MoosicBox.git
cd MoosicBox
cargo build --release --package moosicbox_config
```

### Cargo Dependencies

```toml
[dependencies]
# Default features include api, db, file, and openapi
moosicbox_config = { path = "../config" }

# Or with specific features only
moosicbox_config = {
    path = "../config",
    default-features = false,
    features = ["db"]  # Choose specific features: api, db, file, openapi, youtube
}
```

## Configuration File Format

MoosicBox uses **JSON5** for configuration files, which allows:

- **Comments**: Both single-line (`//`) and multi-line (`/* */`) comments
- **Trailing commas**: In objects and arrays
- **Unquoted keys**: For valid JavaScript identifiers
- **Single quotes**: For strings

Configuration files can use either `.json5` or `.json` extensions. The system **prefers `.json5` files** but will also load `.json` files. Both formats are parsed using the JSON5 parser, so you can use JSON5 features even in `.json` files.

### Where Config Files Live

Config files are read from the `moosicbox` directory in your config directory:

| Platform              | Directory                                 |
| --------------------- | ----------------------------------------- |
| Any, if set           | `$XDG_CONFIG_HOME/moosicbox`              |
| Linux and other Unix  | `~/.config/moosicbox`                     |
| macOS                 | `~/Library/Application Support/moosicbox` |
| Windows               | `%APPDATA%\moosicbox`                     |

`XDG_CONFIG_HOME` is used on every platform when it is set to an absolute path. A relative
or empty value is ignored, as the XDG Base Directory specification says.

Each application type (`server`, `app`, `local`) has its own directory there:

```
~/.config/moosicbox/
├── server/
│   ├── config.json5          # Global server configuration (preferred)
│   ├── config.json           # Alternative format (also supported)
│   └── profiles/
│       ├── bob/
│       │   └── config.json5  # Bob's profile configuration
│       └── larry/
│           └── config.json5  # Larry's profile configuration
└── app/
    └── config.json5          # Global app configuration
```

If there is no config file there, the same layout under the data directory
(`~/.local/moosicbox/server/config.json5` and so on) is read instead, which is where config
files were read from before. Only the first file found is read; files are not merged across
the two places. A config file that exists but can't be read or parsed is an error rather
than being skipped.

Databases, caches and other data stay under the data directory (`~/.local/moosicbox`).

### What the Server and App Read

The server and the app (native and Tauri) read their global config file at startup. Environment
variables and command-line arguments always win over the file:

| Setting                        | Server                                                     | App                         |
| ------------------------------ | ---------------------------------------------------------- | --------------------------- |
| `server.host`                  | Bind address, unless `BIND_ADDR` is set                    | Not used                    |
| `server.port`                  | Port, unless given as the first argument or `PORT` is set  | Not used                    |
| `logging.level`                | Log level, unless `MOOSICBOX_LOG` or `RUST_LOG` is set     | Same as the server          |

`logging.level` is either a plain level (`"error"`, `"warn"`, `"info"`, `"debug"`,
`"trace"`), which applies to MoosicBox's own logs, or full filter directives in the
`RUST_LOG` format, such as `"moosicbox=debug,hyperchad=info"`.

A server with a malformed config file refuses to start and says which file is wrong. The app
starts with its defaults and logs the error.

The other settings (`logging.file`, backups, feature flags, the default profile and the
per-profile settings) can be loaded with the functions below but aren't acted on by the
server or app yet.

The native app's `MOOSICBOX_CONFIG_DIR` points both its data and its config files at one
directory, so with it set the app reads `$MOOSICBOX_CONFIG_DIR/app/config.json5`.

## Usage

### File-based Configuration

```rust
use moosicbox_config::{AppType, file::{load_global_config, load_profile_config, load_merged_config}};

fn load_configurations() -> Result<(), Box<dyn std::error::Error>> {
    // Load global configuration
    let global_config = load_global_config(AppType::Server)?;

    if let Some(server) = global_config.server {
        println!("Server host: {:?}", server.host);
        println!("Server port: {:?}", server.port);
    }

    // Load profile-specific configuration
    let profile_config = load_profile_config(AppType::Server, "bob")?;

    if let Some(paths) = profile_config.library_paths {
        println!("Library paths: {:?}", paths);
    }

    // Load merged configuration (global + profile)
    let merged = load_merged_config(AppType::Server, "bob")?;
    println!("Default profile: {:?}", merged.global.default_profile);

    Ok(())
}
```

### Example Configuration Files

**Global Configuration** (`~/.config/moosicbox/server/config.json5`):

```json5
{
    // Server configuration
    server: {
        host: '0.0.0.0',
        port: 8080,
    },

    // Automatic backup settings
    backup: {
        enabled: true,
        schedule: '0 0 * * *', // Daily at midnight
        retentionDays: 30,
    },

    // Logging configuration
    logging: {
        level: 'info',
        file: '/var/log/moosicbox/server.log',
    },

    // Feature flags
    features: {
        experimental: false,
    },

    // Default profile to use
    defaultProfile: 'default',
}
```

**Profile Configuration** (`~/.config/moosicbox/server/profiles/bob/config.json5`):

```json5
{
    // Music library paths
    libraryPaths: [
        '/music/library1',
        '/music/library2', // Trailing comma is fine!
    ],

    // Streaming service credentials
    services: {
        tidal: {
            accessToken: 'your-tidal-token',
            refreshToken: 'your-refresh-token',
        },
        qobuz: {
            appId: 'your-app-id',
            userAuthToken: 'your-auth-token',
        },
        // YouTube settings (with the `youtube` feature): the lowest layer,
        // under the `YOUTUBE_*` environment and the profile's own settings
        youtube: {
            authMode: 'COOKIES',
            cookies: { type: 'FILE', path: '/secrets/youtube-cookies.txt' },
            poToken: 'PROVIDER_URL:http://127.0.0.1:4416',
            ytdlp: { type: 'MANAGED', channel: 'STABLE' },
            syncIntervalSecs: 3600,
        },
    },

    // Playback preferences
    playback: {
        gapless: true,
        // Seconds (0 to 30) consecutive tracks overlap, except those of one album.
        // Read when a player opens its audio output
        crossfadeDuration: 2.5,
    },

    // Audio quality settings
    audioQuality: {
        preferredFormat: 'FLAC',
        bitDepth: 24,
        sampleRate: 96000,
    },

    // Player settings
    player: {
        volume: 0.8,
        bufferSize: 4096,
    },
}
```

### Basic Path Management

```rust
use moosicbox_config::{
    AppType, get_config_dir_path, get_profile_dir_path,
    make_config_dir_path, make_profile_dir_path
};

fn setup_directories() -> Result<(), Box<dyn std::error::Error>> {
    // Get configuration directory path
    if let Some(config_dir) = get_config_dir_path() {
        println!("Config directory: {:?}", config_dir);
    }

    // Create configuration directory if it doesn't exist
    if let Some(config_dir) = make_config_dir_path() {
        println!("Config directory created: {:?}", config_dir);
    }

    // Get profile-specific directory
    if let Some(profile_dir) = get_profile_dir_path(AppType::Server, "default") {
        println!("Profile directory: {:?}", profile_dir);
    }

    // Create profile directory
    if let Some(profile_dir) = make_profile_dir_path(AppType::Server, "default") {
        println!("Profile directory created: {:?}", profile_dir);
    }

    Ok(())
}
```

### Root Directory Configuration

```rust
use moosicbox_config::set_root_dir;
use std::path::PathBuf;

fn configure_root_directory() {
    // Set custom root directory (before any other operations)
    let custom_root = PathBuf::from("/opt/moosicbox");
    set_root_dir(custom_root);

    // Now all config paths will be relative to /opt/moosicbox
}
```

### Profile Management (with db feature)

A new profile's name is also its folder's, so `profile_name::check_profile_name` refuses
names that some system doesn't allow, and names that differ from an existing one only in
case. A profile that can't be set up isn't kept.

```rust
use moosicbox_config::{upsert_profile, delete_profile, get_profiles};
use switchy_database::config::ConfigDatabase;

async fn manage_profiles(db: &ConfigDatabase) -> Result<(), Box<dyn std::error::Error>> {
    // Create or get existing profile
    let profile = upsert_profile(db, "my_profile").await?;
    println!("Profile: {}", profile.name);

    // Get all profiles
    let profiles = get_profiles(db).await?;
    for profile in profiles {
        println!("Found profile: {}", profile.name);
    }

    // Delete profile
    let deleted_profiles = delete_profile(db, "my_profile").await?;
    println!("Deleted {} profiles", deleted_profiles.len());

    Ok(())
}
```

### Server Identity Management (with db feature)

```rust
use moosicbox_config::{get_server_identity, get_or_init_server_identity};
use switchy_database::config::ConfigDatabase;

async fn manage_server_identity(db: &ConfigDatabase) -> Result<(), Box<dyn std::error::Error>> {
    // Get existing server identity
    if let Some(identity) = get_server_identity(db).await? {
        println!("Server identity: {}", identity);
    }

    // Get or create server identity
    let identity = get_or_init_server_identity(db).await?;
    println!("Server identity: {}", identity);

    Ok(())
}
```

### API Integration (with api feature)

```rust
use actix_web::{App, HttpServer};
use moosicbox_config::api;

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    HttpServer::new(|| {
        App::new()
            .service(api::bind_services(
                actix_web::web::scope("/config")
            ))
    })
    .bind(("127.0.0.1", 8080))?
    .run()
    .await
}
```

## Programming Interface

### File-based Configuration Functions

```rust
// Load configuration files (JSON5 format)
pub fn load_global_config(app_type: AppType) -> Result<GlobalConfig, ConfigError>;
pub fn load_profile_config(app_type: AppType, profile: &str) -> Result<ProfileConfig, ConfigError>;
pub fn load_merged_config(app_type: AppType, profile: &str) -> Result<MergedConfig, ConfigError>;

// Where config files are read from
pub fn get_config_home_dir_path() -> Option<PathBuf>;
pub fn set_config_home_dir(path: PathBuf);
pub fn find_global_config_file(app_type: AppType) -> Option<PathBuf>;
pub fn find_profile_config_file(app_type: AppType, profile: &str) -> Option<PathBuf>;

// `logging.level` as log filter directives
impl LoggingConfig {
    pub fn filter_directives(&self) -> Option<String>;
}
```

### Core Functions

```rust
// Path management
pub fn set_root_dir(path: PathBuf);
pub fn get_config_dir_path() -> Option<PathBuf>;
pub fn get_app_config_dir_path(app_type: AppType) -> Option<PathBuf>;
pub fn get_profiles_dir_path(app_type: AppType) -> Option<PathBuf>;
pub fn get_profile_dir_path(app_type: AppType, profile: &str) -> Option<PathBuf>;
pub fn get_cache_dir_path() -> Option<PathBuf>;

// Directory creation
pub fn make_config_dir_path() -> Option<PathBuf>;
pub fn make_profile_dir_path(app_type: AppType, profile: &str) -> Option<PathBuf>;
pub fn make_cache_dir_path() -> Option<PathBuf>;
```

### Database Functions (with db feature)

```rust
// Profile management
pub async fn create_profile(db: &ConfigDatabase, name: &str) -> Result<models::Profile, CreateProfileError>;
pub async fn upsert_profile(db: &ConfigDatabase, name: &str) -> Result<models::Profile, CreateProfileError>;
pub async fn upsert_own_profile(db: &ConfigDatabase, name: &str) -> Result<models::Profile, CreateProfileError>;
pub async fn delete_profile(db: &ConfigDatabase, name: &str) -> Result<Vec<models::Profile>, DatabaseFetchError>;
pub async fn get_profiles(db: &ConfigDatabase) -> Result<Vec<models::Profile>, DatabaseFetchError>;

// Server identity
pub async fn get_server_identity(db: &ConfigDatabase) -> Result<Option<String>, DatabaseError>;
pub async fn get_or_init_server_identity(db: &ConfigDatabase) -> Result<String, GetOrInitServerIdentityError>;
```

### API Functions (with api feature)

```rust
// Service binding
pub fn bind_services<T>(scope: Scope<T>) -> Scope<T>;
```

## Data Types

### AppType Enum

```rust
#[derive(Copy, Clone, Debug)]
pub enum AppType {
    App,    // Application configuration
    Server, // Server configuration
    Local,  // Local configuration
}
```

## Feature Flags

- **`api`**: Enable REST API endpoints for profile management
- **`db`**: Enable database functionality for profiles and server identity
- **`file`**: Enable file-based configuration loading with JSON5 support
- **`openapi`**: Enable OpenAPI/utoipa schema generation for the API (implies `api`)
- **`youtube`**: Read `services.youtube` in profile config files (`ProfileConfig::youtube`,
  `moosicbox_youtube_models::config::YoutubeConfigLayer`; implies `file`)

## Default Behavior

- **Root Directory**: Defaults to `~/.local/moosicbox` if not set
- **Directory Creation**: Automatically creates directories when using `make_*` functions
- **Profile Support**: Each app type can have multiple named profiles
- **Cache Management**: Separate cache directory for temporary data

## Dependencies

- **Database**: Optional database integration via `switchy_database` for profiles (with `db` feature)
- **Home Directory**: Uses `home` crate for default root directory resolution
- **Path Management**: Cross-platform path handling

## Error Handling

All database operations return `Result` types with appropriate error handling:

- **DatabaseError**: Database operation failures
- **DatabaseFetchError**: Data fetching failures
- **GetOrInitServerIdentityError**: Server identity initialization errors
