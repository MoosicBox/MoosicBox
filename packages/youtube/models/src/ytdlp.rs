//! How the yt-dlp binary is found or installed.

use std::{fmt, path::PathBuf, str::FromStr, time::Duration};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// How often a managed yt-dlp checks for an update unless configured: daily.
pub const DEFAULT_UPDATE_INTERVAL: Duration = Duration::from_hours(24);

/// The yt-dlp release channel a managed install follows.
///
/// (De)serializes as `STABLE` or `NIGHTLY`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ReleaseChannel {
    /// `yt-dlp/yt-dlp` releases
    #[default]
    Stable,
    /// `yt-dlp/yt-dlp-nightly-builds` releases: `YouTube` fixes land here first
    Nightly,
}

impl ReleaseChannel {
    /// The channel's string form, `STABLE` or `NIGHTLY`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "STABLE",
            Self::Nightly => "NIGHTLY",
        }
    }
}

impl fmt::Display for ReleaseChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that names no [`ReleaseChannel`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Invalid yt-dlp release channel '{0}': expected STABLE or NIGHTLY")]
pub struct ParseReleaseChannelError(pub String);

impl FromStr for ReleaseChannel {
    type Err = ParseReleaseChannelError;

    /// Parses `STABLE` or `NIGHTLY`, ignoring case and surrounding whitespace.
    ///
    /// # Errors
    ///
    /// * If the string is neither
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_uppercase().as_str() {
            "STABLE" => Ok(Self::Stable),
            "NIGHTLY" => Ok(Self::Nightly),
            _ => Err(ParseReleaseChannelError(value.to_string())),
        }
    }
}

/// Where the yt-dlp binary comes from.
///
/// (De)serializes tagged by `type`: `{"type": "SYSTEM"}`,
/// `{"type": "PATH", "path": "/usr/bin/yt-dlp"}`, or
/// `{"type": "MANAGED", "channel": "STABLE", "autoUpdate": true,
/// "updateIntervalSecs": 86400}` (a managed install's fields are optional and
/// default to the stable channel, auto-updating daily).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum YtDlpProvisioning {
    /// `yt-dlp` on the `PATH`
    #[default]
    System,
    /// An explicit binary
    Path {
        /// The binary's path
        #[cfg_attr(feature = "openapi", schema(value_type = String))]
        path: PathBuf,
    },
    /// The standalone release binary, downloaded into the `MoosicBox` data
    /// directory, checksum-verified, and swapped in atomically
    #[serde(rename_all = "camelCase")]
    Managed {
        /// The release channel to follow
        #[serde(default)]
        channel: ReleaseChannel,
        /// Whether to check for and install updates in the background
        #[serde(default = "default_auto_update")]
        auto_update: bool,
        /// How often to check for an update
        #[serde(
            rename = "updateIntervalSecs",
            default = "default_update_interval",
            with = "duration_secs"
        )]
        #[cfg_attr(feature = "openapi", schema(value_type = u64))]
        update_interval: Duration,
    },
}

impl YtDlpProvisioning {
    /// A managed install on `channel` that auto-updates every
    /// [`DEFAULT_UPDATE_INTERVAL`].
    #[must_use]
    pub const fn managed(channel: ReleaseChannel) -> Self {
        Self::Managed {
            channel,
            auto_update: true,
            update_interval: DEFAULT_UPDATE_INTERVAL,
        }
    }

    /// The kind's string form: `SYSTEM`, `PATH`, or `MANAGED`.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::System => "SYSTEM",
            Self::Path { .. } => "PATH",
            Self::Managed { .. } => "MANAGED",
        }
    }
}

/// A managed yt-dlp install: the release binary in the `MoosicBox` data
/// directory, as of its last install or update check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ManagedInstall {
    /// The release channel it came from
    pub channel: ReleaseChannel,
    /// The release asset it was downloaded as (`yt-dlp_linux`,
    /// `yt-dlp_macos`, `yt-dlp.exe`, ...)
    pub asset: String,
    /// The binary's SHA-256, lowercase hex, as the release's `SHA2-256SUMS`
    /// lists it
    pub sha256: String,
    /// What `yt-dlp --version` printed
    pub version: Option<String>,
    /// When it was installed, in seconds since the Unix epoch
    pub installed_at: u64,
    /// When the release was last checked for an update, in seconds since the
    /// Unix epoch
    pub last_checked: u64,
}

/// What an install or update check of a managed yt-dlp did.
///
/// (De)serializes tagged by `type`: `UP_TO_DATE`, `INSTALLED`, or `UPDATED`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum UpdateOutcome {
    /// The installed binary is the release's
    UpToDate {
        /// The install
        install: ManagedInstall,
    },
    /// Nothing was installed; the release is now
    Installed {
        /// The new install
        install: ManagedInstall,
    },
    /// A different binary was installed; the release replaced it
    Updated {
        /// The version the replaced binary reported
        previous: Option<String>,
        /// The new install
        install: ManagedInstall,
    },
}

impl UpdateOutcome {
    /// The install as it is now.
    #[must_use]
    pub const fn install(&self) -> &ManagedInstall {
        match self {
            Self::UpToDate { install }
            | Self::Installed { install }
            | Self::Updated { install, .. } => install,
        }
    }

    /// Whether a binary was installed (anything but [`Self::UpToDate`]).
    #[must_use]
    pub const fn changed(&self) -> bool {
        !matches!(self, Self::UpToDate { .. })
    }
}

const fn default_auto_update() -> bool {
    true
}

const fn default_update_interval() -> Duration {
    DEFAULT_UPDATE_INTERVAL
}

/// (De)serializes a [`Duration`] as whole seconds.
mod duration_secs {
    use std::time::Duration;

    use serde::{Deserialize as _, Deserializer, Serializer};

    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn serialize<S: Serializer>(value: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(value.as_secs())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        u64::deserialize(deserializer).map(Duration::from_secs)
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn release_channels_parse_and_serialize() {
        for channel in [ReleaseChannel::Stable, ReleaseChannel::Nightly] {
            assert_eq!(channel.as_str().parse::<ReleaseChannel>().unwrap(), channel);
            assert_eq!(
                serde_json::to_string(&channel).unwrap(),
                format!("\"{channel}\"")
            );
        }
        assert_eq!(
            " nightly ".parse::<ReleaseChannel>().unwrap(),
            ReleaseChannel::Nightly
        );
        assert_eq!(
            "master".parse::<ReleaseChannel>(),
            Err(ParseReleaseChannelError("master".to_string()))
        );
        assert_eq!(ReleaseChannel::default(), ReleaseChannel::Stable);
    }

    #[test]
    fn provisioning_round_trips_through_json() {
        let cases = [
            (YtDlpProvisioning::System, r#"{"type":"SYSTEM"}"#),
            (
                YtDlpProvisioning::Path {
                    path: PathBuf::from("/opt/yt-dlp"),
                },
                r#"{"type":"PATH","path":"/opt/yt-dlp"}"#,
            ),
            (
                YtDlpProvisioning::Managed {
                    channel: ReleaseChannel::Nightly,
                    auto_update: false,
                    update_interval: Duration::from_secs(3600),
                },
                r#"{"type":"MANAGED","channel":"NIGHTLY","autoUpdate":false,"updateIntervalSecs":3600}"#,
            ),
        ];

        for (provisioning, json) in cases {
            assert_eq!(serde_json::to_string(&provisioning).unwrap(), json);
            assert_eq!(
                serde_json::from_str::<YtDlpProvisioning>(json).unwrap(),
                provisioning
            );
        }
    }

    #[test]
    fn managed_fields_default_to_a_daily_stable_auto_update() {
        assert_eq!(
            serde_json::from_str::<YtDlpProvisioning>(r#"{"type":"MANAGED"}"#).unwrap(),
            YtDlpProvisioning::managed(ReleaseChannel::Stable)
        );
        assert_eq!(
            YtDlpProvisioning::managed(ReleaseChannel::Stable),
            YtDlpProvisioning::Managed {
                channel: ReleaseChannel::Stable,
                auto_update: true,
                update_interval: Duration::from_hours(24),
            }
        );
        assert_eq!(YtDlpProvisioning::default(), YtDlpProvisioning::System);
    }

    #[test]
    fn malformed_provisioning_is_rejected() {
        for json in [
            r#"{"type":"PATH"}"#,
            r#"{"type":"DOWNLOAD"}"#,
            r#"{"path":"/opt/yt-dlp"}"#,
            r#"{"type":"MANAGED","channel":"MASTER"}"#,
            r#"{"type":"MANAGED","updateIntervalSecs":-1}"#,
            r#""SYSTEM""#,
        ] {
            assert!(
                serde_json::from_str::<YtDlpProvisioning>(json).is_err(),
                "{json}"
            );
        }
    }

    #[test]
    fn update_outcomes_serialize_tagged_and_expose_the_install() {
        let install = ManagedInstall {
            channel: ReleaseChannel::Stable,
            asset: "yt-dlp_linux".into(),
            sha256: "ab".repeat(32),
            version: Some("2026.11.23".into()),
            installed_at: 1_700_000_000,
            last_checked: 1_700_000_100,
        };
        let updated = UpdateOutcome::Updated {
            previous: Some("2026.08.19".into()),
            install: install.clone(),
        };
        let json = serde_json::to_value(&updated).unwrap();
        assert_eq!(json["type"], "UPDATED");
        assert_eq!(json["previous"], "2026.08.19");
        assert_eq!(json["install"]["asset"], "yt-dlp_linux");
        assert_eq!(json["install"]["installedAt"], 1_700_000_000);
        assert_eq!(json["install"]["lastChecked"], 1_700_000_100);
        assert_eq!(
            serde_json::from_value::<UpdateOutcome>(json).unwrap(),
            updated
        );

        assert!(updated.changed());
        assert!(
            UpdateOutcome::Installed {
                install: install.clone()
            }
            .changed()
        );
        let up_to_date = UpdateOutcome::UpToDate {
            install: install.clone(),
        };
        assert!(!up_to_date.changed());
        assert_eq!(up_to_date.install(), &install);
        assert_eq!(updated.install(), &install);
    }

    #[test]
    fn provisioning_kinds() {
        assert_eq!(YtDlpProvisioning::System.kind(), "SYSTEM");
        assert_eq!(
            YtDlpProvisioning::Path {
                path: PathBuf::new()
            }
            .kind(),
            "PATH"
        );
        assert_eq!(
            YtDlpProvisioning::managed(ReleaseChannel::Nightly).kind(),
            "MANAGED"
        );
    }
}
