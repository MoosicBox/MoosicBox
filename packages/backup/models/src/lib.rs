//! Types for the server's database backups.
//!
//! The server keeps copies of its databases: its config database and each
//! profile's library database. These are the types its backup API answers
//! with, so clients can list, make and restore backups without depending on
//! the backup service itself.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![cfg_attr(not(any(feature = "std", test)), no_std)]

extern crate alloc;

use alloc::{string::String, vec::Vec};

use serde::{Deserialize, Serialize};

/// Which of the server's databases a backup is of.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum BackupDatabase {
    /// The server's config database: its profiles and settings.
    Config,
    /// One profile's library database: its music, playlists and sessions.
    Library {
        /// The profile the library belongs to.
        profile: String,
    },
}

/// Why a backup was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum BackupKind {
    /// Made on the server's backup schedule. Only these are pruned to the
    /// number of backups the server keeps.
    Scheduled,
    /// Made when someone asked for one.
    Manual,
    /// Made of a database just before a backup was restored over it, so the
    /// restore can be undone.
    PreRestore,
}

impl BackupKind {
    /// Every kind of backup.
    pub const ALL: [Self; 3] = [Self::Scheduled, Self::Manual, Self::PreRestore];

    /// The name of this kind in a backup's file name.
    #[must_use]
    pub const fn file_tag(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
            Self::PreRestore => "pre-restore",
        }
    }

    /// The kind a backup's file name names with `tag`, if any.
    #[must_use]
    pub fn from_file_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.file_tag() == tag)
    }
}

/// One backup on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiBackup {
    /// What names this backup to restore, verify or delete it.
    pub id: String,
    /// The database this is a backup of.
    pub database: BackupDatabase,
    /// Why it was made.
    pub kind: BackupKind,
    /// When it was made, in milliseconds since the Unix epoch.
    pub created: u64,
    /// How many bytes it takes up.
    pub size: u64,
}

/// How the server makes backups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiBackupSettings {
    /// Whether this server's databases can be backed up at all. Only
    /// databases kept in files on the server can be.
    pub supported: bool,
    /// Whether backups are made on a schedule.
    pub scheduled: bool,
    /// How many minutes apart scheduled backups are.
    pub interval_minutes: u64,
    /// How many scheduled backups of each database are kept.
    pub keep: usize,
    /// The folder on the server the backups are in.
    pub directory: String,
}

/// The server's backups and how it makes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiBackups {
    /// How the server makes backups.
    pub settings: ApiBackupSettings,
    /// Every backup, newest first.
    pub backups: Vec<ApiBackup>,
}

/// What a restore did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiRestore {
    /// The backup that was restored.
    pub restored: ApiBackup,
    /// The backup made of the database just before, to undo the restore
    /// with.
    pub safety_backup: ApiBackup,
}

/// Whether a backup is intact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiVerify {
    /// Whether the backup is a whole, readable database.
    pub valid: bool,
    /// What's wrong with it, when it isn't.
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn databases_serialize_tagged_by_type() {
        assert_eq!(
            serde_json::to_string(&BackupDatabase::Config).unwrap(),
            r#"{"type":"CONFIG"}"#
        );
        assert_eq!(
            serde_json::to_string(&BackupDatabase::Library {
                profile: "master".into()
            })
            .unwrap(),
            r#"{"type":"LIBRARY","profile":"master"}"#
        );
    }

    #[test]
    fn kinds_round_trip_through_their_file_tags() {
        for kind in BackupKind::ALL {
            assert_eq!(BackupKind::from_file_tag(kind.file_tag()), Some(kind));
        }
        assert_eq!(BackupKind::from_file_tag("weekly"), None);
        assert_eq!(
            serde_json::to_string(&BackupKind::PreRestore).unwrap(),
            r#""PRE_RESTORE""#
        );
    }
}
