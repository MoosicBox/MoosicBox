# MoosicBox Server Service

Running the MoosicBox server in the background on a desktop: a tray icon, starting at
login, and service files for systemd, launchd and the Windows Startup folder.

The server uses this crate behind its `tray`, `autostart` and `service` features. See
[Running in the Background](../README.md#running-in-the-background) in the server README
for how to use them.

## Installation

```toml
[dependencies]
moosicbox_server_service = { version = "0.5.0", features = ["tray", "autostart"] }
```

## Features

- `tray` - A tray icon showing the server's status, with a menu to open the server in a
  browser, turn starting at login on or off, and quit. Built on
  [`tray-icon`](https://crates.io/crates/tray-icon): a D-Bus `StatusNotifierItem` on Linux
  (no GTK needed) and the native tray on macOS and Windows, where
  [`tao`](https://crates.io/crates/tao) runs the event loop.
- `autostart` - Registers the server with the platform's login items through
  [`auto-launch`](https://crates.io/crates/auto-launch).

Without features the crate still generates service files and parses the server's service
subcommands.

## Usage

### Service files

```rust
use moosicbox_server_service::units::{LaunchSpec, ServiceKind};

let mut spec = LaunchSpec::new("/usr/local/bin/moosicbox_server");
spec.args.push("8001".to_string());

let unit = ServiceKind::Systemd.generate(&spec);
assert!(unit.contains("ExecStart=\"/usr/local/bin/moosicbox_server\" \"8001\""));
println!("{}", ServiceKind::Systemd.install_hint());
```

### Tray icon

`tray::run` takes the main thread for the tray and runs the server on a background
thread. The server reports its status through the `TrayHandle` and stops when
`stop_requested` resolves.

```rust,ignore
use moosicbox_server_service::tray::{self, ServerStatus, TrayOptions};

tray::run(TrayOptions::default(), |tray| {
    tray.set_status(ServerStatus::Running);
    // Run the server until it stops, and stop it once `tray.stop_requested()` resolves.
    Ok(())
})
```

The menu's behavior lives in `tray_state`, which has no platform code and is tested on
its own.
