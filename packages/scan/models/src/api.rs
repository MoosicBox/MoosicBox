//! API types for scan path configuration.
//!
//! This module provides serializable types used for configuring file system
//! paths to be scanned.

#![allow(clippy::module_name_repetitions)]

use alloc::string::String;

use serde::{Deserialize, Serialize};

/// Represents a file system path to be scanned.
///
/// This type is used to specify directories or files that should be included
/// in scanning operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiScanPath {
    /// The file system path to scan.
    pub path: String,
}

/// A quick, bounded count of what's in a folder that could be scanned, to
/// warn before adding one that's far bigger than a music library.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiScanPathEstimate {
    /// How many files were counted.
    pub files: u64,
    /// How many of those are music files a scan reads.
    pub music_files: u64,
    /// How many bytes the counted files take up.
    pub bytes: u64,
    /// Whether the whole folder was counted. Counting stops early at a limit
    /// on files or time, which on its own means the folder is very large.
    pub complete: bool,
}

impl ApiScanPathEstimate {
    /// The number of files past which a folder is very large.
    pub const LARGE_FILE_COUNT: u64 = 100_000;

    /// Whether the folder is very large: too big to count quickly, or more
    /// than [`Self::LARGE_FILE_COUNT`] files.
    #[must_use]
    pub const fn is_large(&self) -> bool {
        !self.complete || self.files > Self::LARGE_FILE_COUNT
    }
}

/// How a profile's library is scanned.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiScanSettings {
    /// Whether the local scan paths are watched, so a folder whose files
    /// change is scanned again on its own.
    pub auto_scan: bool,
}
