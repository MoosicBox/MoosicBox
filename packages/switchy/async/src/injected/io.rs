//! Asynchronous I/O for the injected backend: switchy's traits and utilities, and the process's
//! standard streams (their blocking reads and writes run as the executor's blocking jobs).
//!
//! There are no sockets or files here: see the backend's module docs.

pub use super::blocking_io::{Stderr, Stdin, Stdout, stderr, stdin, stdout};
pub use crate::shared::io::*;
