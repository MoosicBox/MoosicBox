# MoosicBox Server

The main music server component of MoosicBox - a music streaming server with support for multiple audio sources and formats.

## Overview

The MoosicBox Server is the core component that provides:

- **Music Library Management**: Index and serve your local music collection
- **Multi-Format Audio Support**: AAC, FLAC, MP3, Opus encoding on-the-fly
- **Streaming Sources Integration**: Tidal and Qobuz support, and YouTube videos played as audio
- **Multi-Zone Audio**: Control playback across multiple devices and zones
- **Web API**: RESTful API with OpenAPI documentation
- **WebSocket Support**: Real-time communication for clients
- **Database Flexibility**: SQLite and PostgreSQL support
- **Tunnel Integration**: Remote access through tunnel server
- **High-Quality Audio**: Hi-Fi audio playback with configurable quality

## Dependencies and local evaluation

The default feature set includes native codecs and audio output. Install a
native compiler toolchain and pkg-config; codec source builds may also require
Autoconf, Automake, and Libtool. On Linux the default CPAL backend needs ALSA
development headers. An installed Opus development library can avoid building
Opus from source. Optional libvips image support adds libvips dependencies.
See this package's and the audio encoder's `clippier.toml` for CI setup.

For a loopback-only evaluation, run
`BIND_ADDR=127.0.0.1 cargo run --locked -p moosicbox_server`, then open
`http://127.0.0.1:8000/openapi/swagger-ui/` for the API or `/health` for a health
check. The root URL is not the listening-client UI. Connect a separate client for
playback. The default bind is otherwise `0.0.0.0`. A new server only answers
signed-in devices, and the first one on its network to pair becomes its owner:
pair yours before others can reach the server. See
[Requiring Sign-In](#requiring-sign-in).

The music server supports SQLite/PostgreSQL configurations. MySQL/DuckDB
implementations in Switchy are reusable-library capabilities, not documented
end-to-end server configurations.

## Installation

### From Source

```bash
cargo install --path packages/server --features "all-apis,all-formats,all-sources"
```

### Slim server

If you only want to play your own music on the machine the server runs on, build
with the `slim` feature set instead of the defaults:

```bash
cargo install --path packages/server --no-default-features --features slim
```

`slim` keeps what a local setup needs:

- your library, scanning, search, and the album and artist menus
- file and artwork serving, in every audio format (`all-formats`)
- playback through the computer's audio output (`cpal`), with sessions, audio
  zones, and audio output settings
- playlists, backups, and the config and music API endpoints the app uses
- SQLite (`sqlite-sqlx`)

It leaves out everything that reaches other services or is only for development:
Tidal, Qobuz, and YouTube, the tunnel (so there is no remote access),
UPnP, the downloader, the audio pipeline API, the OpenAPI docs, telemetry, and
profiling.

On Linux x86_64 the stripped release binary is about 42 MB with `slim` against
about 64 MB with the defaults (roughly a third smaller), and the build compiles
about 520 crates instead of about 700.

Anything left out can be added back on top. For remote access, add the tunnel
together with the sign-in endpoints that magic links use and the tunnel's base64
encoding, as the defaults do: `--features slim,tunnel,auth-api,base64`. For
Tidal, use `--features slim,tidal,tidal-api`. To use PostgreSQL, add `postgres-sqlx` (the SQLite support stays in,
which is harmless).

CI builds `slim` on its own on Linux, and the binary size report on pull
requests lists it as `server-slim` next to the default `server`.

### Dependency selection

Codec dependencies depend on enabled features; the default server already enables
Opus and other formats. They are not optional prerequisites for that default
build. See [Dependencies and local evaluation](#dependencies-and-local-evaluation).

## Usage

### Basic Usage

Start the server (defaults to port 8000):

```bash
moosicbox-server
```

Or specify a custom port:

```bash
moosicbox-server 8001
```

Or using cargo:

```bash
cargo run --bin moosicbox-server --features "all-apis,all-formats,all-sources" -- 8001
```

### Development Mode

Run with debug logging:

```bash
RUST_BACKTRACE=1 RUST_LOG="moosicbox=debug" moosicbox-server 8001
```

### Production Deployment

With tunnel server integration:

```bash
WS_HOST="wss://tunnel.moosicbox.com/ws" \
TUNNEL_ACCESS_TOKEN='your_access_token' \
moosicbox-server 8001
```

Note: `STATIC_TOKEN` must be set at compile-time when using the `static-token-auth` feature.

### Running in the Background

The server can run in the background on a desktop and start when you log in. Two
optional features help, both off by default:

- `tray` shows a tray icon (menu bar on macOS, notification area on Windows) with the
  server's status and a menu to open the API docs in a browser and quit. On Linux the
  icon uses the `StatusNotifierItem` D-Bus protocol, which KDE, most other desktops and
  GNOME with the AppIndicator extension show; no GTK libraries are needed.
- `autostart` adds a "Start at login" entry to the tray menu and a `start-at-login`
  subcommand. It uses the platform's login items: an entry in `~/.config/autostart` on
  Linux, a launch agent on macOS and the `Run` registry key on Windows.

```bash
cargo install --path packages/server --features "tray,autostart"

moosicbox-server start-at-login on 8001   # start at login on port 8001
moosicbox-server start-at-login status
moosicbox-server start-at-login off
```

The tray icon only appears when there is a desktop session (on Linux, `DISPLAY` or
`WAYLAND_DISPLAY` is set). Set `MOOSICBOX_TRAY=0` to run without it. Choosing "Quit"
stops the server the same way Ctrl+C does.

To run the server as a service instead, for example on a machine without a desktop, use
the service manager's own files. Building with the `service` feature (included in `tray`
and `autostart`) adds a `service-file` subcommand that prints one for the installed
binary. It takes the service kind (`systemd`, `launchd` or `windows`, defaulting to the
current platform), any `--env KEY=VALUE` settings, then the server's own arguments:

```bash
moosicbox-server service-file systemd --env BIND_ADDR=127.0.0.1 8001 \
    > ~/.config/systemd/user/moosicbox-server.service
```

The files can also be written by hand, as below. Replace the path with where
`moosicbox-server` is installed.

#### Linux (systemd user service)

Save as `~/.config/systemd/user/moosicbox-server.service`:

```ini
[Unit]
Description=MoosicBox server
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
ExecStart="/home/you/.cargo/bin/moosicbox-server" "8001"
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

Then turn it on and check on it:

```bash
systemctl --user daemon-reload
systemctl --user enable --now moosicbox-server
systemctl --user status moosicbox-server
```

User services start when you log in. To keep the server running while you are logged
out, run `loginctl enable-linger $USER`.

#### macOS (launchd agent)

Save as `~/Library/LaunchAgents/com.moosicbox.server.plist`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.moosicbox.server</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Users/you/.cargo/bin/moosicbox-server</string>
        <string>8001</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
</dict>
</plist>
```

Then load it, which also starts it now:

```bash
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.moosicbox.server.plist
```

Unload it with `launchctl bootout gui/$(id -u)/com.moosicbox.server`.

#### Windows (Startup folder)

Press Win+R, run `shell:startup`, and save this as `moosicbox-server.cmd` in the folder
that opens:

```bat
@echo off
start "MoosicBox server" /min "C:\Users\you\.cargo\bin\moosicbox-server.exe" "8001"
```

It runs the next time you log in, in a minimized window. Delete the file to stop it.

### Library API

If you are embedding the server in your own Rust binary, use the exported entry points from `moosicbox_server`:

- `run_basic(...)` - Starts the server with default optional behavior.
- `run(...)` - Starts the server with full configuration, including optional pre-bound listener and feature-gated player/UPnP/telemetry settings.

```rust,no_run
use moosicbox_config::AppType;

async fn start() -> std::io::Result<()> {
    moosicbox_server::run_basic(AppType::App, "0.0.0.0", 8000, None, |_| {}).await
}
```

## Configuration

### Config File

The server reads `$XDG_CONFIG_HOME/moosicbox/server/config.json5` (`~/.config/moosicbox/server/config.json5`
by default on Linux, `~/Library/Application Support/moosicbox/server/config.json5` on macOS,
`%APPDATA%\moosicbox\server\config.json5` on Windows) at startup:

```json5
{
    server: {
        host: '127.0.0.1',
        port: 8001,
    },
    logging: {
        level: 'debug', // or full directives, e.g. 'moosicbox=debug,hyperchad=info'
    },
}
```

Environment variables and the port argument win over the file, so the order is: the port
argument, then `PORT`/`BIND_ADDR`/`MOOSICBOX_LOG`/`RUST_LOG`, then the config file, then the
defaults below. The server won't start with a malformed config file. See the
[`moosicbox_config` README](../config/README.md#configuration-file-format) for the full
format and where else the file is looked for.

### Environment Variables

| Variable                | Description                                                                       | Default                      |
| ----------------------- | --------------------------------------------------------------------------------- | ---------------------------- |
| `BIND_ADDR`             | Network address to bind to                                                        | `0.0.0.0`                    |
| `PORT`                  | Service port (can also be passed as first argument)                               | `8000`                       |
| `ACTIX_WORKERS`         | Number of Actix worker threads                                                    | Auto                         |
| `MAX_THREADS`           | Maximum blocking threads                                                          | `64`                         |
| `STATIC_TOKEN`          | Static authentication token (compile-time; requires `static-token-auth` feature)  | -                            |
| `WS_HOST`               | WebSocket tunnel host (requires `tunnel` feature)                                 | -                            |
| `TUNNEL_ACCESS_TOKEN`   | Tunnel server access token (requires `tunnel` feature)                            | -                            |
| `TUNNEL_ENABLED`        | Set to `false` to start with the tunnel turned off (requires `tunnel` feature)    | `true`                       |
| `TUNNEL_CA_FILE`        | PEM file with CAs to trust for the tunnel server on top of the system's           | -                            |
| `TUNNEL_PRIORITY`       | Which tunnel messages go first, such as `audio,ws`, or `size` (requires `tunnel`) | `control,ws,api,image,audio` |
| `ALLOWED_ORIGINS`       | More web pages' origins that may use the server, separated by commas (`*`: any)   | -                            |
| `MOOSICBOX_TRAY`        | Set to `0` to run without the tray icon (requires `tray` feature)                 | on when there is a desktop   |
| `YOUTUBE_SECRET_KEY`    | Key encrypting stored YouTube cookies and tokens (requires `youtube`)             | a key file in the data dir   |
| `YOUTUBE_INNERTUBE_URL` | Another InnerTube endpoint for YouTube browsing (requires `youtube`)              | YouTube's own                |
| `YOUTUBE_OAUTH_URL`     | Another base URL for YouTube's phone sign-in (requires `youtube`)                 | YouTube's own                |
| `YOUTUBE_*`             | Every profile's default YouTube settings ([list](../youtube/README.md#settings))  | -                            |

### Web Pages That Can Use the Server

Browsers tell the server which site a page is from. The server only takes
requests from pages on its own host, on the same machine or its network, from
the MoosicBox apps, and from `https://app.moosicbox.com`. `ALLOWED_ORIGINS` adds
others, such as `https://music.example.com` for a page behind a reverse proxy
that passes on neither `Host` nor `X-Forwarded-Host`. Requests that don't come
from a browser page aren't affected.

### Requiring Sign-In

A new server only answers signed-in devices. The first app on its network that
pairs becomes its owner, and approves the others from Settings, under Devices,
where requiring sign-in can also be turned off. A server that ran before that
was the default stays as it was. See the
[auth package](../auth/README.md#requiring-sign-in).

Behind a reverse proxy:

- **Pair your first device before the server can be reached through the proxy.**
- **Have the proxy send `X-Forwarded-For`** (or `Forwarded` or `X-Real-IP`).
  Without it, everyone who comes through the proxy looks like they're on the
  server's network, so the first of them could become the owner. nginx only
  sends it when told to:

```nginx
proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
```

### Signing In From the Server's Machine

Whoever can use the server's files can always sign a device in, also when no
signed-in device is left. The server can keep running meanwhile:

```bash
moosicbox-server sign-in-link
```

It prints a link that signs one device in, once, within a day. Enter it in the
app with "No signed-in device?", in setup or in the server's connection in
Settings. The setup code in the server's log works there too. Run the command as
the user that runs the server and with the same environment, such as with
`docker exec` for a server in a container. If the server's port isn't the
default one, add it, as in `moosicbox-server sign-in-link 8001`.

The link also gives a script a token of its own for the
[API](../auth/README.md#device-sign-in). It lasts an hour, and the answer's
`refresh_token` gets the next one:

```bash
TOKEN=$(curl -s "$(moosicbox-server sign-in-link 8001)&name=My%20script" | jq -r .access_token)
curl -H "Authorization: Bearer $TOKEN" http://localhost:8001/audio-zone
```

Requests from the server's own machine aren't let in without signing in: a
proxy on it can pass on requests from anywhere.

### Turning the Tunnel On and Off

With the `tunnel` feature, the tunnel can be turned on and off, and pointed at
another tunnel server, while the server runs, without a restart:

- `GET /tunnel/status` - the tunnel server's URL, whether the tunnel can
  connect to it (`configured`), whether the tunnel is on, whether it is
  connected, and how many remote clients are connected through it
- `POST /tunnel/enable` - turn the tunnel on and connect
- `POST /tunnel/disable` - disconnect and leave the tunnel off
- `POST /tunnel/server-url?url=wss://tunnel.example.com/ws` - use another
  tunnel server. A connected tunnel reconnects to it. This server registers
  with the tunnel server first if it has no credentials for it yet. It responds
  `400 Bad Request` for a URL that isn't `ws://` or `wss://`, and
  `502 Bad Gateway` when registering fails; nothing changes then.

Whoever runs the tunnel server can use this server, so all but `status` need a
signed-in device, even when the server doesn't require sign-in and also on the
server's own machine. Others get `401 Unauthorized`.

These choices are kept in the config database and survive restarts. Until
they're made through the API, the tunnel uses `WS_HOST` and `TUNNEL_ENABLED`;
after that, the saved choices win. A tunnel server that can't be used at
startup, such as one this server can't register with yet, doesn't stop the
server: it is tried again every 30 seconds until it works or another one is
set. Turning the tunnel off
through the tunnel itself cuts off remote clients, including the one that
asked.

Everything the tunnel sends shares one connection, so waiting messages are
sent in order of priority: pings, then WebSocket events, then API responses,
then pictures, then audio, and smaller responses first within each. A large
download then doesn't hold up live updates. `TUNNEL_PRIORITY` changes the
order: list the classes (`control`, `ws`, `api`, `image`, `audio`) highest
first, and any left out follow in the default order, or use `size` to order by
size alone.

Database backups are set up with `MOOSICBOX_BACKUPS`, `MOOSICBOX_BACKUP_INTERVAL_MINUTES`,
`MOOSICBOX_BACKUP_KEEP` and `MOOSICBOX_BACKUP_DIR`: see the
[backup package](../backup/README.md). Scheduled backups are off unless
`MOOSICBOX_BACKUPS=true`; backups can be made and restored through
`/backup` either way.

An update that merges duplicate tracks in a library backs that library up first
and names the file in the log. See
[going back to an earlier version](../backup/README.md#going-back-to-an-earlier-version).

A track whose file is deleted from a scan path is marked missing by the next
scan and left out of the library until its file is back. Tracks missing for
longer than 30 days are then purged; `MOOSICBOX_PURGE_MISSING_TRACKS_AFTER_DAYS`
changes that, and `0` keeps them. A scan path that can't be reached or is empty,
like an unplugged drive, marks nothing missing. See the
[scan package](../scan/README.md#missing-files).

### Database Setup

#### SQLite (Default)

No additional setup required. Database file created automatically.

#### PostgreSQL

```bash
# Enable PostgreSQL support with features
cargo run --bin moosicbox-server --features "all-apis,all-formats,all-sources,postgres-sqlx" -- 8001

# Connection string configured via switchy_database_connection
# See documentation for database connection configuration
```

## Features

The server supports various feature flags for customization:

### Audio Formats

- `format-aac` - AAC/M4A support (requires OS encoders/decoders)
- `format-flac` - FLAC support (requires OS encoders/decoders)
- `format-mp3` - MP3 support
- `format-opus` - Opus support (requires OS encoders/decoders)
- `all-formats` - Enable all formats (includes `all-os-formats` and `format-mp3`)

### Audio Sources

- `qobuz` - Qobuz streaming integration
- `tidal` - Tidal streaming integration
- `youtube` - YouTube videos, channels, and playlists (played as audio). yt-dlp comes
  from the `PATH`, an explicit path, or a managed download under
  `~/.local/moosicbox/server/youtube/yt-dlp`; stored cookies and tokens are encrypted
  with `YOUTUBE_SECRET_KEY` (64 hex digits or base64 of 32 bytes), else a key the server
  makes in `~/.local/moosicbox/server/youtube/secret.key`. A profile's config file can
  set its YouTube settings under `services.youtube`.
- `all-sources` - Enable all sources

### Audio Outputs

- `cpal` - Cross-platform audio library
- `jack` - JACK audio support
- `asio` - ASIO audio support (Windows)

### Database

- `sqlite-sqlx` - SQLite support via sqlx (default)
- `sqlite-rusqlite` - SQLite support via rusqlite
- `postgres-sqlx` - PostgreSQL support via sqlx
- `postgres-raw` - PostgreSQL support via raw connections
- `postgres-openssl` - PostgreSQL with OpenSSL
- `postgres-native-tls` - PostgreSQL with native TLS

### APIs

- `audio-output-api` - Audio output configuration API
- `audio-zone-api` - Audio zone management API
- `auth-api` - Authentication API
- `config-api` - Configuration API
- `downloader-api` - Download management API
- `files-api` - File serving API
- `library-api` - Local music library API
- `menu-api` - Menu API
- `music-api-api` - Music API integration
- `player-api` - Audio player API
- `qobuz-api` - Qobuz-specific API endpoints
- `scan-api` - Music library scanning API
- `search-api` - Global search API
- `session-api` - Session management API
- `tidal-api` - Tidal-specific API endpoints
- `youtube-api` - YouTube endpoints (`/youtube`: extractor status, yt-dlp provisioning,
  sign-in modes, account sync)
- `upnp-api` - UPnP/DLNA API
- `all-apis` - Enable all APIs (includes `app-apis`, `player-api`, `upnp-api`)

### Additional Features

- `openapi` - Enable OpenAPI documentation endpoints (enabled by default)
- `tunnel` - Enable tunnel server integration for remote access (enabled by default)
- `static-token-auth` - Enable static token authentication
- `tls` - Enable TLS support
- `console-subscriber` - Serve the [tokio console](https://github.com/tokio-rs/console); set `TOKIO_CONSOLE=0` to turn it off for a run
- `telemetry` - Enable telemetry and metrics (enabled by default)
- `otel` - Export traces and logs over OTLP, configured by the standard `OTEL_*` environment variables (see [`moosicbox_logging`](../logging/README.md#exporting-to-opentelemetry))
- `tray` - Show a tray icon with the server's status and a menu (see [Running in the Background](#running-in-the-background))
- `autostart` - Start the server at login, from the tray menu or the `start-at-login` subcommand
- `service` - Add the `service-file` subcommand that prints a systemd, launchd or Windows Startup file
- `profiling` - Enable profiling support (enabled by default)
- `profiling-puffin` - Enable Puffin profiler
- `profiling-tracy` - Enable Tracy profiler
- `profiling-tracing` - Enable tracing profiler

## API Documentation

When running with the `openapi` feature, API documentation is available, without
signing in, at:

- Swagger UI: `http://localhost:8001/openapi/swagger-ui/`
- ReDoc: `http://localhost:8001/openapi/redoc/`
- RapiDoc: `http://localhost:8001/openapi/rapidoc/`
- Scalar: `http://localhost:8001/openapi/scalar/`
- OpenAPI JSON: `http://localhost:8001/openapi/api-docs/openapi.json`

## Library Scanning

The server can automatically scan and index your music library. A server that
requires sign-in takes these requests with a
[token](#signing-in-from-the-servers-machine):

```bash
# Scan a directory
curl -X POST -H "Authorization: Bearer $TOKEN" \
    "http://localhost:8001/scan/run-scan-path?path=/path/to/music"

# List the files that scans left out, and why
curl -H "Authorization: Bearer $TOKEN" "http://localhost:8001/scan/issues"
```

## Multi-Zone Audio

Configure audio zones for different rooms/devices:

```bash
# Audio zone API is available at /audio-zone
# Requires the audio-zone-api feature (enabled by default with all-apis)
curl -H "Authorization: Bearer $TOKEN" "http://localhost:8001/audio-zone"
```

## Troubleshooting

### Common Issues

1. **Port already in use**: Choose a different port or stop other services
2. **Permission denied**: Ensure user has access to music directories
3. **Database connection failed**: Check database URL and credentials
4. **Audio playback issues**: Verify audio output configuration
5. **YouTube doesn't play** (a bot check, an outdated or missing yt-dlp, no
   JavaScript runtime): see the
   [YouTube troubleshooting](../youtube/README.md#troubleshooting); the app's
   YouTube settings and `GET /youtube/status` show yt-dlp's state

### Logs

Enable detailed logging:

```bash
RUST_LOG="moosicbox_server=debug,moosicbox_audio=debug" moosicbox-server 8001
```

## See Also

- [MoosicBox Tunnel Server](../tunnel_server/README.md) - Remote access proxy
- [MoosicBox Load Balancer](../load_balancer/README.md) - Load balancing proxy
- [MoosicBox Native App](../app/native/README.md) - Desktop client application
