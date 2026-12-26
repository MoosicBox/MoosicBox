//! API types for scan path configuration.
//!
//! This module provides serializable types used for configuring file system
//! paths to be scanned.

#![allow(clippy::module_name_repetitions)]

use alloc::{string::String, vec::Vec};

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

/// What removing a scan path does to the library, to tell before doing it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiScanPathRemoval {
    /// How many tracks leave the library's listings and search.
    pub tracks: u64,
    /// After how many days those tracks are deleted from the library unless
    /// a scan finds them again, or 0 when they never are.
    pub purge_after_days: u32,
}

/// Why a scan left something out.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ApiScanIssueKind {
    /// The library can't have it, such as a file whose name can't be stored.
    Skipped,
    /// It couldn't be read, such as a file whose tags are broken.
    Failed,
}

/// A file or folder that a scan left out.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiScanIssue {
    /// Where it is. Bytes that aren't UTF-8 are written like `\xFF`.
    pub path: String,
    /// Whether it was skipped or failed.
    pub kind: ApiScanIssueKind,
    /// What was wrong with it.
    pub reason: String,
}

/// The first files and folders that scans left out.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiScanIssues {
    /// The first ones, in path order.
    pub issues: Vec<ApiScanIssue>,
    /// How many there are in all.
    pub total: u64,
}

impl ApiScanIssues {
    /// How many are listed unless a request says otherwise.
    pub const DEFAULT_LIMIT: usize = 100;
    /// The most that are listed.
    pub const MAX_LIMIT: usize = 1000;
}

/// An origin that couldn't be scanned.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiFailedScanOrigin {
    /// The origin, such as `LOCAL` or `API:Tidal`.
    pub origin: String,
    /// What went wrong.
    pub error: String,
}

/// What came of a scan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiScanReport {
    /// Whether every origin was scanned. Files that were left out don't
    /// make it `false`.
    pub success: bool,
    /// How many tracks were scanned.
    pub scanned: usize,
    /// How many files and folders were skipped.
    pub skipped: usize,
    /// How many files and folders couldn't be read.
    pub failed: usize,
    /// The files and folders that were left out, in path order, up to
    /// [`ApiScanIssues::MAX_LIMIT`] of them.
    pub issues: Vec<ApiScanIssue>,
    /// The origins that couldn't be scanned.
    pub failed_origins: Vec<ApiFailedScanOrigin>,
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
