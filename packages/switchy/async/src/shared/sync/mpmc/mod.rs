//! Multi-producer, multi-consumer channel implementation for simulator runtime.
//!
//! This module provides MPMC channels with deterministic execution for testing.

mod errors;
pub mod flume;

pub use flume::*;
