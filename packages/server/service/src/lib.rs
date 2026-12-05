//! Running the `MoosicBox` server in the background on a desktop.
//!
//! * [`units`] generates systemd, launchd and Windows Startup files that start the server at
//!   login, and [`cli`] parses the server's `service-file` and `start-at-login` subcommands
//! * `tray` (with the `tray` feature) shows a tray icon with the server's status and a menu
//!   to open it in a browser, turn starting at login on or off, and quit
//! * `autostart` (with the `autostart` feature) registers the server with the platform's
//!   login items

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "autostart")]
pub mod autostart;
pub mod cli;
#[cfg(feature = "tray")]
pub mod icon;
pub mod options;
#[cfg(feature = "tray")]
pub mod tray;
pub mod tray_state;
pub mod units;

use std::path::PathBuf;

/// The absolute path of the running binary, with symlinks resolved.
///
/// # Errors
///
/// * If the platform cannot report the running binary's path or it no longer exists
pub fn current_exe() -> std::io::Result<PathBuf> {
    std::env::current_exe().and_then(std::fs::canonicalize)
}
