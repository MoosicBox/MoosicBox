//! Local sockets: Unix domain sockets and Windows named pipes behind one API, natively or in a
//! simulation.
//!
//! See the crate's README for what the simulator models.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{fmt, path::PathBuf};

#[cfg(all(feature = "native", any(unix, windows)))]
pub mod native;
#[cfg(feature = "simulator")]
pub mod simulator;

#[cfg(all(feature = "native", not(feature = "simulator"), any(unix, windows)))]
pub use native::{Listener, Stream};
#[cfg(feature = "simulator")]
pub use simulator::{Listener, Stream};

/// What a local socket is called.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Name {
    /// A Unix domain socket's path.
    Path(PathBuf),
    /// A Windows named pipe's name (`\\.\pipe\NAME`).
    Pipe(String),
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path) => path.display().fmt(f),
            Self::Pipe(name) => name.fmt(f),
        }
    }
}

/// The error for a kind of name the backend's system does not have.
#[cfg(all(feature = "native", any(unix, windows)))]
fn unsupported(name: &Name) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("this system has no local sockets named like {name}"),
    )
}
