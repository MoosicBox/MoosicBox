# MoosicBox Native App

A cross-platform desktop music application built with the HyperChad framework, providing a native interface for the MoosicBox music server.

## Overview

The MoosicBox Native App is a desktop client that provides:

- **Cross-Platform Support**: Windows, macOS, and Linux
- **Multiple UI Backends**: Egui (GPU-accelerated), FLTK (lightweight), Web (HTML/JS)
- **Music Streaming**: Connect to local or remote MoosicBox servers
- **Multi-Source Support**: Local library, Tidal, Qobuz
- **High-Quality Audio**: Support for FLAC, AAC, MP3, Opus formats
- **Modern Interface**: Responsive design with native look and feel
- **Download Support**: Download music for offline playback

## Installation

### From Source

```bash
cargo install --path packages/app/native --features "default"
```

### Pre-built Binaries

Download from the [releases page](https://github.com/MoosicBox/MoosicBox/releases) or build locally.

### System Dependencies

#### Linux

```bash
# Ubuntu/Debian
sudo apt-get install pkg-config libssl-dev libgtk-3-dev

# For audio support
sudo apt-get install libasound2-dev libpulse-dev

# For Egui backend
sudo apt-get install libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev
```

#### macOS

```bash
# Using Homebrew
brew install pkg-config openssl

# For audio support
brew install portaudio
```

#### Windows

- Visual Studio Build Tools or Visual Studio Community
- Windows SDK

## Usage

### Basic Usage

Start the native app:

```bash
moosicbox-app-native
```

Or using cargo:

```bash
cargo run --bin moosicbox-app-native --features "default"
```

### Library Integration API

If you embed this crate in another Rust application, the primary public entry points are:

- `moosicbox_app_native::init()` - Initializes and returns the application router with all routes registered
- `moosicbox_app_native::init_app_state(state).await` - Initializes app state persistence and event listeners
- `moosicbox_app_native::actions::handle_action(action, value).await` - Dispatches UI actions (playback, queue, search, filtering)
- Global statics: `ROUTER`, `RENDERER`, `STATE_LOCK`, `STATE`, and `PROFILE`

### Connection Configuration

Server connections are configured through the in-app settings interface:

- Navigate to Settings → Connections
- Add a new connection with your server URL
- Select the connection to use

### UI Backend Selection

The default build includes multiple UI backends. You can enable specific backends with cargo features:

#### Egui (GPU Accelerated - Default)

```bash
cargo run --features "egui-wgpu"
```

Additional Egui graphics backend:

- `egui-glow` - OpenGL (Glow) backend for the same canonical HyperChad renderer.
  Glow is always compiled; it is used unless `egui-wgpu` is also enabled, in
  which case Wgpu wins.

There is one egui engine; version-selection features have been removed. Use
`--no-default-features --features "dev,egui-glow,x11"` for the focused Linux
OpenGL application configuration. Accessibility currently compiles both winit
platform backends through upstream AccessKit defaults; selecting `x11` or
`wayland` is not a guarantee of dependency-level platform isolation.

#### Egui on macOS through Nix

The `egui-native` shell in the repository's `flake.nix` works on macOS (Apple
Silicon and Intel). It provides the pinned Rust toolchain, Nix's `clang` (it
exports `CC`/`CXX`) and `apple-sdk`, which carries AppKit, Metal and CoreAudio,
so no Homebrew packages are needed. Its Linux-only parts (X11, Wayland, Mesa,
AMDVLK) are left out on Darwin: wgpu renders through Metal and winit through
AppKit.

From the repository root:

```bash
# Interactive: enters the shell (fish), then build and run.
nix develop .#egui-native
cargo run -p moosicbox_app_native --no-default-features \
    --features dev,egui-wgpu,all-decoders,cpal -- serve

# Or in one step, without an interactive shell.
nix develop .#egui-native --command cargo run -p moosicbox_app_native \
    --no-default-features --features dev,egui-wgpu,all-decoders,cpal -- serve
```

`serve` is required: it is the subcommand that opens the window. Don't add the
`x11` or `wayland` features; they only apply on Linux. For the OpenGL renderer,
replace `egui-wgpu` with `egui-glow`.

To have the app log which platform and GPU backend it actually used, also
select the renderer's `feedback` feature and turn on info logging:

```bash
RUST_LOG=info cargo run -p moosicbox_app_native -p hyperchad_renderer_egui \
    --no-default-features \
    --features moosicbox_app_native/dev,moosicbox_app_native/egui-wgpu,moosicbox_app_native/all-decoders,moosicbox_app_native/cpal,hyperchad_renderer_egui/feedback \
    --bin moosicbox-app-native -- serve
```

The startup log then contains `HyperChad native platform window=Ok("AppKit")
display=Ok("AppKit")` and `HyperChad native renderer=Wgpu adapter="Apple ..."
... backend=Metal`.

To try it against a populated library, build the server and start the same
seeded fixture server the Linux visual suite uses (standard-library Python 3
only), then add its printed `url` under Settings:

```bash
cargo build -p moosicbox_server --no-default-features \
    --features all-apis,all-formats,all-sources,sqlite-sqlx
python3 packages/hyperchad/renderer/egui/scripts/seeded_server.py \
    --server target/debug/moosicbox-server --root /tmp/moosicbox-seeded
```

Worth checking on a Mac, since the Linux suite cannot: Retina scaling (a scale
factor of 2) of text and images, window resize, trackpad scrolling and
momentum, Command-key shortcuts in text fields, the system IME (for example
Japanese or Pinyin input in the search field), audio output through CoreAudio,
and links opening in the default browser.

#### FLTK (Lightweight)

```bash
cargo run --features "fltk" --no-default-features
```

#### Web Interface (HTML + JavaScript)

```bash
cargo run --features "html,vanilla-js" --no-default-features
```

The web interface supports additional deployment options:

- `actix` - Deploy with Actix web server
- `lambda` - Deploy as AWS Lambda function

## Configuration

### Environment Variables

| Variable        | Description                                                  | Default  |
| --------------- | ------------------------------------------------------------ | -------- |
| `WINDOW_WIDTH`  | Initial window width                                         | `1000.0` |
| `WINDOW_HEIGHT` | Initial window height                                        | `600.0`  |
| `WINDOW_X`      | Initial window X position                                    | -        |
| `WINDOW_Y`      | Initial window Y position                                    | -        |
| `MAX_THREADS`   | Maximum blocking threads                                     | `64`     |
| `EXTRA_CA_FILE` | PEM file with CAs to trust on top of the system's             | -        |
| `TOKIO_CONSOLE` | `0` turns off the tokio console (`console-subscriber` only)  | -        |
| `RUST_LOG`      | Logging configuration                                        | -        |

For a server with a certificate of a private CA, add the CA to the operating system's
store, or name its certificate in `EXTRA_CA_FILE` (which has no effect on Android, or on
what a web view loads by itself). Certificates are always checked.

Note: Server connection settings are configured through the in-app settings interface rather than environment variables.

### Config File

The app reads `$XDG_CONFIG_HOME/moosicbox/app/config.json5` (`~/.config/moosicbox/app/config.json5`
by default on Linux, `~/Library/Application Support/moosicbox/app/config.json5` on macOS,
`%APPDATA%\moosicbox\app\config.json5` on Windows) at startup. Today it uses the log level
from it, which `MOOSICBOX_LOG` and `RUST_LOG` override:

```json5
{
    logging: {
        level: 'debug',
    },
}
```

A malformed config file is logged and otherwise ignored. With `MOOSICBOX_CONFIG_DIR` set,
the app reads `$MOOSICBOX_CONFIG_DIR/app/config.json5` instead. See the
[`moosicbox_config` README](../../config/README.md#configuration-file-format) for the full format.

## Features

### Audio Formats Support

- **FLAC** - Lossless audio with full quality
- **AAC/M4A** - High-quality lossy compression
- **MP3** - Universal compatibility
- **Opus** - Modern, efficient codec

### Music Sources

- **Local Library** - Your personal music collection
- **Tidal** - Hi-Fi streaming service
- **Qobuz** - Hi-Res audio streaming

### Playback Features

- **Audio Visualization** - Real-time waveform display
- **Volume Control** - Adjust playback volume
- **Seek Control** - Navigate within tracks
- **Queue Management** - Control playback order

#### Planned Features

- Gapless playback
- Crossfade transitions
- Replay Gain normalization
- Equalizer controls
- Lyrics display

### Interface Features

- **Library Browser** - Navigate your music collection
- **Albums View** - Browse and filter albums by source
- **Artist View** - View artist details and albums
- **Audio Zones** - Manage playback zones
- **Playback Sessions** - View and control active sessions
- **Settings** - Configure connections, downloads, and music API sources
- **Download Manager** - Offline music management

## Building

### Development Build

```bash
# Debug build with all features
cargo build --features "default"

# Specific UI backend
cargo build --features "egui-wgpu,all-decoders,all-sources"
```

### Release Build

```bash
# Optimized release build
cargo build --release --features "default"

# Minimal build for distribution
cargo build --release --features "egui-wgpu,all-os-decoders" --no-default-features
```

### Cross-Platform Builds

```bash
# Build for Windows from Linux
cargo build --release --target x86_64-pc-windows-gnu

# Build for macOS from Linux (requires cross-compilation setup)
cargo build --release --target x86_64-apple-darwin

# Build AppImage for Linux
cargo install cargo-appimage
cargo appimage --release
```

## Bundled Mode

For self-contained deployment with embedded server:

```bash
# Build with bundled server
cargo build --release --features "bundled,all-sources,all-decoders"

# This creates a single executable with embedded MoosicBox server
```

### Bundled Mode Features

- **Standalone Operation** - Embedded server runs in the same process
- **Auto-Configuration** - Automatic server startup and initialization
- **Performance** - Direct in-process communication with the server

## Development

### Local Development

```bash
# Start with debug features
cargo run --features "dev,console-subscriber,debug"
```

Note: The `dev` feature enables asset serving and static route handling for development.

### Testing Different Backends

```bash
# Test Egui backend
cargo test --features "egui-wgpu"

# Test FLTK backend
cargo test --features "fltk"

# Test web backend
cargo test --features "html,vanilla-js"
```

### Performance Profiling

```bash
# Profile with puffin
cargo run --features "profiling-puffin,egui-wgpu"

# Profile with tracing
cargo run --features "profiling-tracing,egui-wgpu"

# Profile with Tracy
cargo run --features "profiling-tracy,egui-wgpu"
```

## Packaging

### Windows Installer

```bash
# Build MSI installer
cargo install cargo-wix
cargo wix --install

# Build NSIS installer (requires NSIS)
cargo install cargo-wix
cargo wix --installer nsis
```

### macOS Bundle

```bash
# Create .app bundle
cargo install cargo-bundle
cargo bundle --release

# Create DMG
cargo install cargo-bundle
cargo bundle --format dmg --release
```

### Linux Packages

```bash
# Create AppImage
cargo install cargo-appimage
cargo appimage --release

# Create Debian package
cargo install cargo-deb
cargo deb --release

# Create RPM package (requires rpm tools)
cargo install cargo-rpm
cargo rpm build --release
```

## User Interface

### Main Interface Components

The user interface is built using the HyperChad framework and includes:

1. **Home View** - Main dashboard with library access
2. **Albums View** - Browse and filter albums by source
3. **Artists View** - View artist details and albums
4. **Player Controls** - Play, pause, skip, seek, volume control
5. **Audio Visualization** - Real-time waveform display
6. **Settings** - Configure connections, downloads, music API sources, and scan settings
7. **Audio Zones & Sessions** - Manage playback zones and sessions

The interface and keyboard shortcuts are currently determined by the UI backend being used (Egui, FLTK, or Web). **Note**: Standardized keybindings across all UI backends is a planned future enhancement.

## Troubleshooting

### Common Issues

1. **Connection failed**: Check server URL and network connectivity
2. **Audio playback issues**: Verify audio drivers and output device
3. **High CPU usage**: Try different UI backend or disable visualizations
4. **Crashes**: Check system dependencies and graphics drivers

### Debug Information

```bash
# Enable detailed logging
RUST_LOG=moosicbox_app_native=debug moosicbox-app-native

# Audio debugging
RUST_LOG=moosicbox_audio=debug moosicbox-app-native

# Network debugging
RUST_LOG=moosicbox_http=debug moosicbox-app-native
```

### Performance Issues

```bash
# Disable GPU acceleration (OpenGL via Glow) if issues occur; use wayland
# instead of x11 on a Wayland session
cargo run --no-default-features --features "dev,egui-glow,x11"

# Use lightweight FLTK backend
cargo run --features "fltk" --no-default-features
```

## Architecture

The MoosicBox Native App is structured as follows:

- **Main Application** (`moosicbox_app_native`) - Application entry point and routing
- **UI Components** (`moosicbox_app_native_ui`) - HyperChad-based UI components
- **Bundled Server** (`moosicbox_app_native_bundled`) - Optional embedded server mode
- **App State** (`moosicbox_app_state`) - Application state management
- **Player** (`moosicbox_player`) - Audio playback functionality
- **Music API** (`moosicbox_music_api`) - Multi-source music integration

## See Also

- [MoosicBox App Native UI](ui/README.md) - UI component library
- [MoosicBox App Native Bundled](bundled/README.md) - Bundled server mode
