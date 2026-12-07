//! Capabilities of the program hosting the app.
//!
//! The desktop and mobile shell can do things the app's pages can't, like
//! showing the system folder and file pickers, finding servers on the local network, or
//! keeping the app in the system tray.
//! The shell registers a [`Host`] at startup with [`set_host`], and the app
//! offers those features only when one is registered.

use std::{future::Future, pin::Pin, sync::OnceLock};

/// A boxed future returned by a [`Host`] capability.
pub type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A `MoosicBox` server found on the local network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredServer {
    /// The server's name.
    pub name: String,
    /// The server's address, such as `http://192.168.1.20:8000`.
    pub url: String,
}

/// What the program hosting the app can do for it.
pub trait Host: Send + Sync {
    /// Whether [`Host::pick_folder`] can show a folder picker here.
    fn can_pick_folders(&self) -> bool;

    /// Asks the user to choose a folder, answering its path, or `None` if
    /// they cancel.
    fn pick_folder<'a>(&'a self, title: &'a str) -> HostFuture<'a, Option<String>>;

    /// Whether [`Host::pick_file`] can show a file picker here.
    fn can_pick_files(&self) -> bool {
        false
    }

    /// Asks the user to choose a file with one of `extensions` (none: any
    /// file), answering its path, or `None` if they cancel.
    fn pick_file<'a>(
        &'a self,
        title: &'a str,
        extensions: &'a [&'a str],
    ) -> HostFuture<'a, Option<String>> {
        let _ = (title, extensions);
        Box::pin(async { None })
    }

    /// The `MoosicBox` servers found on the local network so far.
    fn discovered_servers(&self) -> HostFuture<'_, Vec<DiscoveredServer>>;

    /// Whether the app can keep running in the system tray once its window
    /// closes.
    fn has_tray(&self) -> bool {
        false
    }
}

static HOST: OnceLock<Box<dyn Host>> = OnceLock::new();

/// Registers the program hosting the app. Only the first registration counts.
pub fn set_host(host: impl Host + 'static) {
    if HOST.set(Box::new(host)).is_err() {
        log::warn!("set_host: a host is already registered");
    }
}

/// The program hosting the app, if it registered one.
#[must_use]
pub fn host() -> Option<&'static dyn Host> {
    HOST.get().map(AsRef::as_ref)
}

/// Whether the host can show a folder picker.
#[must_use]
pub fn can_pick_folders() -> bool {
    host().is_some_and(Host::can_pick_folders)
}

/// Whether the host can show a file picker.
#[must_use]
pub fn can_pick_files() -> bool {
    host().is_some_and(Host::can_pick_files)
}

/// Asks the host to show its file picker for a file with one of
/// `extensions`, if it has one.
pub async fn pick_file(title: &str, extensions: &[&str]) -> Option<String> {
    match host() {
        Some(host) if host.can_pick_files() => host.pick_file(title, extensions).await,
        _ => None,
    }
}

/// Whether the host can keep the app running in the system tray.
#[must_use]
pub fn has_tray() -> bool {
    host().is_some_and(Host::has_tray)
}
