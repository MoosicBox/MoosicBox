//! Asynchronous I/O for the native backend: switchy's traits and utilities, and the process's
//! standard streams.

pub use super::blocking_io::{Stderr, Stdin, Stdout, stderr, stdin, stdout};
pub use crate::shared::io::*;
