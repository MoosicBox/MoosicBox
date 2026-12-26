//! What a scan read, and what it left out and why.

use std::{collections::BTreeMap, fmt::Write as _, path::Path};

use strum_macros::{AsRefStr, EnumString};

use crate::ScanOrigin;

/// Why a scan left something out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, AsRefStr, EnumString)]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum ScanIssueKind {
    /// The library can't have it, however good it is, such as a file whose
    /// name can't be stored.
    Skipped,
    /// It couldn't be read, such as a file whose tags are broken.
    Failed,
}

/// A file or folder that a scan left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanIssue {
    /// Where it is, as [`display_path`] writes it.
    pub path: String,
    /// Whether it was skipped or failed.
    pub kind: ScanIssueKind,
    /// What was wrong with it.
    pub reason: String,
}

impl ScanIssue {
    /// What's at `path` was left out as `kind` because of `reason`.
    #[must_use]
    pub fn new(path: &Path, kind: ScanIssueKind, reason: &str) -> Self {
        Self {
            path: display_path(path),
            kind,
            // Parsers can quote the file, and PostgreSQL's text can't have NULs
            reason: reason.replace('\0', ""),
        }
    }
}

/// `path` as text. Bytes that aren't UTF-8 are written like `\xFF`, so two
/// paths that differ only in those stay apart.
#[must_use]
pub fn display_path(path: &Path) -> String {
    let mut text = String::new();
    for chunk in path.as_os_str().as_encoded_bytes().utf8_chunks() {
        text.push_str(chunk.valid());
        for byte in chunk.invalid() {
            let _ = write!(text, "\\x{byte:02X}");
        }
    }
    text
}

/// An origin that couldn't be scanned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedOrigin {
    /// The origin.
    pub origin: ScanOrigin,
    /// What went wrong.
    pub error: String,
}

/// What came of a scan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// How many tracks were scanned.
    pub scanned: usize,
    /// What was left out, by its path.
    pub issues: BTreeMap<String, ScanIssue>,
    /// The origins that couldn't be scanned.
    pub failed_origins: Vec<FailedOrigin>,
}

impl ScanReport {
    /// How many files and folders were skipped.
    #[must_use]
    pub fn skipped(&self) -> usize {
        self.count(ScanIssueKind::Skipped)
    }

    /// How many files and folders couldn't be read.
    #[must_use]
    pub fn failed(&self) -> usize {
        self.count(ScanIssueKind::Failed)
    }

    fn count(&self, kind: ScanIssueKind) -> usize {
        self.issues.values().filter(|x| x.kind == kind).count()
    }

    /// Adds what came of another scan to this one.
    pub fn merge(&mut self, other: Self) {
        self.scanned += other.scanned;
        self.issues.extend(other.issues);
        self.failed_origins.extend(other.failed_origins);
    }
}
