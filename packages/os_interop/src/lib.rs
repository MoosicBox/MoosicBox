//! Operating system interoperability utilities for `MoosicBox`.
//!
//! Helpers for the places where one operating system's conventions meet
//! another's, such as a path written from WSL (Windows Subsystem for Linux)
//! that has to be opened on Windows.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod path;
