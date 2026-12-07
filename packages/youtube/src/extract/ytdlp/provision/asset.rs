//! Which yt-dlp release asset runs on a platform, and where releases are
//! downloaded from.

use moosicbox_youtube_models::ytdlp::ReleaseChannel;

/// The checksum file every yt-dlp release carries: `<sha256>  <asset>` lines.
pub const CHECKSUMS_FILE: &str = "SHA2-256SUMS";

/// The pure-Python zipapp asset (needs Python 3.10 or newer on the `PATH`),
/// for Unix platforms without a standalone build.
pub const ZIPAPP_ASSET: &str = "yt-dlp";

/// An operating system and CPU architecture, as `std::env::consts` names
/// them, and whether the C library is musl.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Platform {
    /// `linux`, `macos`, `windows`, `freebsd`, ...
    pub os: &'static str,
    /// `x86_64`, `aarch64`, `arm`, `x86`, ...
    pub arch: &'static str,
    /// Whether the C library is musl (Linux)
    pub musl: bool,
}

impl Platform {
    /// The platform this program was built for.
    #[must_use]
    pub const fn current() -> Self {
        Self {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            musl: cfg!(target_env = "musl"),
        }
    }

    /// Whether it is Windows, where programs end in `.exe`.
    #[must_use]
    pub fn is_windows(&self) -> bool {
        self.os == "windows"
    }

    /// What a managed binary is called: `yt-dlp`, or `yt-dlp.exe` on
    /// Windows.
    #[must_use]
    pub fn binary_name(&self) -> &'static str {
        if self.is_windows() {
            "yt-dlp.exe"
        } else {
            "yt-dlp"
        }
    }

    /// The release asset that runs here: a standalone build where yt-dlp
    /// publishes one, the zipapp on other Unix platforms, `None` elsewhere.
    #[must_use]
    pub fn asset(&self) -> Option<&'static str> {
        Some(match (self.os, self.arch, self.musl) {
            ("linux", "x86_64", false) => "yt-dlp_linux",
            ("linux", "x86_64", true) => "yt-dlp_musllinux",
            ("linux", "aarch64", false) => "yt-dlp_linux_aarch64",
            ("linux", "aarch64", true) => "yt-dlp_musllinux_aarch64",
            ("linux", "arm", false) => "yt-dlp_linux_armv7l",
            ("macos", "x86_64" | "aarch64", _) => "yt-dlp_macos",
            ("windows", "x86_64", _) => "yt-dlp.exe",
            ("windows", "x86", _) => "yt-dlp_x86.exe",
            ("windows", "aarch64", _) => "yt-dlp_arm64.exe",
            (
                "linux" | "freebsd" | "openbsd" | "netbsd" | "dragonfly" | "illumos" | "solaris",
                ..,
            ) => ZIPAPP_ASSET,
            // Other Windows architectures, mobile, and the rest
            _ => return None,
        })
    }
}

impl std::fmt::Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}", self.os, self.arch)?;
        if self.musl {
            f.write_str("-musl")?;
        }
        Ok(())
    }
}

/// The GitHub repository `channel` releases come from.
#[must_use]
pub const fn repository(channel: ReleaseChannel) -> &'static str {
    match channel {
        ReleaseChannel::Stable => "yt-dlp/yt-dlp",
        ReleaseChannel::Nightly => "yt-dlp/yt-dlp-nightly-builds",
    }
}

/// The URL of `file` in `channel`'s latest release.
#[must_use]
pub fn release_url(channel: ReleaseChannel, file: &str) -> String {
    format!(
        "https://github.com/{}/releases/latest/download/{file}",
        repository(channel)
    )
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const fn platform(os: &'static str, arch: &'static str, musl: bool) -> Platform {
        Platform { os, arch, musl }
    }

    #[test]
    fn every_platform_gets_its_asset() {
        let cases = [
            (platform("linux", "x86_64", false), Some("yt-dlp_linux")),
            (platform("linux", "x86_64", true), Some("yt-dlp_musllinux")),
            (
                platform("linux", "aarch64", false),
                Some("yt-dlp_linux_aarch64"),
            ),
            (
                platform("linux", "aarch64", true),
                Some("yt-dlp_musllinux_aarch64"),
            ),
            (platform("linux", "arm", false), Some("yt-dlp_linux_armv7l")),
            (platform("linux", "arm", true), Some("yt-dlp")),
            (platform("linux", "riscv64", false), Some("yt-dlp")),
            (platform("macos", "aarch64", false), Some("yt-dlp_macos")),
            (platform("macos", "x86_64", false), Some("yt-dlp_macos")),
            (platform("windows", "x86_64", false), Some("yt-dlp.exe")),
            (platform("windows", "x86", false), Some("yt-dlp_x86.exe")),
            (
                platform("windows", "aarch64", false),
                Some("yt-dlp_arm64.exe"),
            ),
            (platform("windows", "arm", false), None),
            (platform("freebsd", "x86_64", false), Some("yt-dlp")),
            (platform("android", "aarch64", false), None),
            (platform("ios", "aarch64", false), None),
        ];
        for (platform, asset) in cases {
            assert_eq!(platform.asset(), asset, "{platform}");
        }
    }

    #[test]
    fn binaries_and_platforms_are_named() {
        assert_eq!(
            platform("windows", "x86_64", false).binary_name(),
            "yt-dlp.exe"
        );
        assert_eq!(platform("linux", "x86_64", false).binary_name(), "yt-dlp");
        assert_eq!(
            platform("linux", "x86_64", true).to_string(),
            "linux-x86_64-musl"
        );
        assert_eq!(
            platform("macos", "aarch64", false).to_string(),
            "macos-aarch64"
        );
        assert_eq!(Platform::current().os, std::env::consts::OS);
    }

    #[test]
    fn releases_come_from_the_channels_repository() {
        assert_eq!(
            release_url(ReleaseChannel::Stable, CHECKSUMS_FILE),
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS"
        );
        assert_eq!(
            release_url(ReleaseChannel::Nightly, "yt-dlp_linux"),
            "https://github.com/yt-dlp/yt-dlp-nightly-builds/releases/latest/download/yt-dlp_linux"
        );
    }
}
