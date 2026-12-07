//! Syncing a signed-in account's library: its liked videos become saved
//! library videos, its subscriptions saved channels, and its playlists
//! library video playlists.
//!
//! [`SyncKind`] names what is synced (and how the provider remembers what a
//! sync brought in), [`SyncReport`] is what one sync did, and [`SyncStatus`]
//! is what `GET /youtube/sync` reports.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// What an account sync brings into the library.
///
/// (De)serializes as `VIDEO`, `CHANNEL`, or `VIDEO_PLAYLIST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum SyncKind {
    /// Liked videos, saved in the library
    Video,
    /// Subscriptions, saved library channels
    Channel,
    /// The account's playlists (made or saved), library video playlists
    VideoPlaylist,
}

impl SyncKind {
    /// Every kind, in the order a sync goes through them.
    pub const ALL: [Self; 3] = [Self::Video, Self::Channel, Self::VideoPlaylist];

    /// The kind's name: `VIDEO`, `CHANNEL`, or `VIDEO_PLAYLIST`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Video => "VIDEO",
            Self::Channel => "CHANNEL",
            Self::VideoPlaylist => "VIDEO_PLAYLIST",
        }
    }
}

impl fmt::Display for SyncKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A sync kind name that isn't one.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("'{0}' is not VIDEO, CHANNEL, or VIDEO_PLAYLIST")]
pub struct ParseSyncKindError(pub String);

impl FromStr for SyncKind {
    type Err = ParseSyncKindError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_uppercase().as_str() {
            "VIDEO" => Ok(Self::Video),
            "CHANNEL" => Ok(Self::Channel),
            "VIDEO_PLAYLIST" => Ok(Self::VideoPlaylist),
            _ => Err(ParseSyncKindError(value.to_string())),
        }
    }
}

/// What a sync did with one kind of item.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SyncCounts {
    /// How many the account has
    pub seen: u32,
    /// How many were brought into the library (or saved again)
    pub added: u32,
    /// How many an earlier sync brought in that the account no longer has,
    /// and were removed from the library
    pub removed: u32,
    /// How many couldn't be added or removed (each is logged)
    pub failed: u32,
}

/// What one account sync did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SyncReport {
    /// Liked videos → saved library videos
    pub videos: SyncCounts,
    /// Subscriptions → saved library channels
    pub channels: SyncCounts,
    /// The account's playlists → library video playlists
    pub playlists: SyncCounts,
    /// When it finished, in seconds since the Unix epoch
    pub synced_at: u64,
}

impl SyncReport {
    /// The counts of `kind`.
    #[must_use]
    pub const fn counts(&self, kind: SyncKind) -> &SyncCounts {
        match kind {
            SyncKind::Video => &self.videos,
            SyncKind::Channel => &self.channels,
            SyncKind::VideoPlaylist => &self.playlists,
        }
    }

    /// The counts of `kind`, to change.
    pub const fn counts_mut(&mut self, kind: SyncKind) -> &mut SyncCounts {
        match kind {
            SyncKind::Video => &mut self.videos,
            SyncKind::Channel => &mut self.channels,
            SyncKind::VideoPlaylist => &mut self.playlists,
        }
    }
}

/// When a profile's account was synced, and how often it is in the
/// background.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SyncStatus {
    /// Whether requests sign in to an account (only a signed-in account has
    /// a library to sync)
    pub signed_in: bool,
    /// Seconds between background syncs (`None`: only when asked)
    pub interval_secs: Option<u64>,
    /// When the last sync finished, in seconds since the Unix epoch
    pub last_synced_at: Option<u64>,
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn kinds_parse_and_serialize_by_name() {
        for kind in SyncKind::ALL {
            assert_eq!(kind.as_str().parse::<SyncKind>().unwrap(), kind);
            assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{kind}\""));
        }
        assert_eq!(
            "video_playlist".parse::<SyncKind>().unwrap(),
            SyncKind::VideoPlaylist
        );
        assert_eq!(
            "track".parse::<SyncKind>(),
            Err(ParseSyncKindError("track".to_string()))
        );
    }

    #[test]
    fn reports_count_each_kind_and_serialize_in_camel_case() {
        let mut report = SyncReport::default();
        report.counts_mut(SyncKind::Channel).added = 2;
        report.counts_mut(SyncKind::VideoPlaylist).removed = 1;
        report.synced_at = 1_700_000_000;

        assert_eq!(report.counts(SyncKind::Channel).added, 2);
        assert_eq!(report.counts(SyncKind::VideoPlaylist).removed, 1);
        assert_eq!(*report.counts(SyncKind::Video), SyncCounts::default());

        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["channels"]["added"], 2);
        assert_eq!(json["playlists"]["removed"], 1);
        assert_eq!(json["syncedAt"], 1_700_000_000);
        assert_eq!(serde_json::from_value::<SyncReport>(json).unwrap(), report);

        let status = SyncStatus {
            signed_in: true,
            interval_secs: Some(3600),
            last_synced_at: None,
        };
        let json = serde_json::to_value(status).unwrap();
        assert_eq!(json["signedIn"], true);
        assert_eq!(json["intervalSecs"], 3600);
        assert!(json["lastSyncedAt"].is_null());
    }
}
