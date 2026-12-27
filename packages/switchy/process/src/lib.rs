//! The standard library's child processes, with a deterministic simulator.
//!
//! See the crate's README for what the simulator models.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "simulator")]
pub mod simulator;
mod streams;

#[cfg(feature = "simulator")]
#[doc(hidden)]
pub use streams::print_to;
pub use streams::{IsTerminal, Stderr, Stdin, StdinLock, Stdout, stderr, stdin, stdout};
#[cfg(not(feature = "simulator"))]
pub use streams::{eprint, eprintln, print, println};

#[cfg(feature = "simulator")]
pub use simulator::{
    Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Output, Stdio,
};
#[cfg(not(feature = "simulator"))]
pub use std::process::{
    Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Output, Stdio,
};

/// This process's id (see [`std::process::id`]); in simulation, that of the simulated process the
/// current thread belongs to, if it is one's.
#[must_use]
pub fn id() -> u32 {
    #[cfg(feature = "simulator")]
    if let Some(process) = simulator::current() {
        return process.id();
    }
    std::process::id()
}

/// End this process with exit code `code` (see [`std::process::exit`]); in simulation, the
/// simulated process the current thread belongs to, if it is one's.
pub fn exit(code: i32) -> ! {
    #[cfg(feature = "simulator")]
    simulator::host::exit(code);
    std::process::exit(code)
}

/// What only Unix processes have, as `std::os::unix::process`. In simulation it exists on every
/// host.
#[cfg(any(feature = "simulator", unix))]
pub mod unix {
    #[cfg(feature = "simulator")]
    pub use crate::simulator::unix::{CommandExt, ExitStatusExt};
    #[cfg(not(feature = "simulator"))]
    pub use std::os::unix::process::{CommandExt, ExitStatusExt};
}

/// What only Windows processes have, as `std::os::windows::process`. In simulation it exists on
/// every host.
#[cfg(any(feature = "simulator", windows))]
pub mod windows {
    #[cfg(feature = "simulator")]
    pub use crate::simulator::windows::CommandExt;
    #[cfg(not(feature = "simulator"))]
    pub use std::os::windows::process::CommandExt;
}
