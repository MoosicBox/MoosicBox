//! Supported release targets and how each package channel names them.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use super::{DistError, Result};

/// An operating system a release target runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Os {
    /// Linux.
    Linux,
    /// macOS.
    Macos,
    /// Windows.
    Windows,
}

/// A CPU architecture a release target runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Arch {
    /// 64-bit x86.
    X86_64,
    /// 64-bit ARM.
    Aarch64,
}

/// The C library a Linux target links against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Libc {
    /// GNU libc (dynamically linked).
    Gnu,
    /// musl (statically linked).
    Musl,
}

/// A supported Rust target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Target {
    os: Os,
    arch: Arch,
    libc: Option<Libc>,
}

/// Every target triple `clippier dist` can release.
pub const SUPPORTED_TARGETS: &[&str] = &[
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
];

/// The targets released when `[dist] targets` is not set.
pub const DEFAULT_TARGETS: &[&str] = &[
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
];

impl Target {
    /// The Rust target triple.
    #[must_use]
    pub const fn triple(&self) -> &'static str {
        match (self.os, self.arch, self.libc) {
            (Os::Linux, Arch::X86_64, Some(Libc::Musl)) => "x86_64-unknown-linux-musl",
            (Os::Linux, Arch::Aarch64, Some(Libc::Musl)) => "aarch64-unknown-linux-musl",
            (Os::Linux, Arch::X86_64, _) => "x86_64-unknown-linux-gnu",
            (Os::Linux, Arch::Aarch64, _) => "aarch64-unknown-linux-gnu",
            (Os::Macos, Arch::X86_64, _) => "x86_64-apple-darwin",
            (Os::Macos, Arch::Aarch64, _) => "aarch64-apple-darwin",
            (Os::Windows, Arch::X86_64, _) => "x86_64-pc-windows-msvc",
            (Os::Windows, Arch::Aarch64, _) => "aarch64-pc-windows-msvc",
        }
    }

    /// The operating system.
    #[must_use]
    pub const fn os(&self) -> Os {
        self.os
    }

    /// The CPU architecture.
    #[must_use]
    pub const fn arch(&self) -> Arch {
        self.arch
    }

    /// The C library of a Linux target; `None` elsewhere.
    #[must_use]
    pub const fn libc(&self) -> Option<Libc> {
        self.libc
    }

    /// Whether binaries for this target are Unix executables.
    #[must_use]
    pub const fn is_unix(&self) -> bool {
        !matches!(self.os, Os::Windows)
    }

    /// Whether this is a statically linked musl Linux target.
    #[must_use]
    pub const fn is_musl(&self) -> bool {
        matches!(self.libc, Some(Libc::Musl))
    }

    /// The executable file suffix (`.exe` on Windows).
    #[must_use]
    pub const fn exe_suffix(&self) -> &'static str {
        if self.is_unix() { "" } else { ".exe" }
    }

    /// The file name of executable `bin` on this target.
    #[must_use]
    pub fn exe_name(&self, bin: &str) -> String {
        format!("{bin}{}", self.exe_suffix())
    }

    /// The release archive extension: `zip` on Windows, `tar.gz` elsewhere.
    #[must_use]
    pub const fn archive_extension(&self) -> &'static str {
        if self.is_unix() { "tar.gz" } else { "zip" }
    }

    /// The GitHub Actions runner that builds this target natively.
    #[must_use]
    pub const fn runner(&self) -> &'static str {
        match (self.os, self.arch) {
            (Os::Linux, Arch::X86_64) => "ubuntu-latest",
            (Os::Linux, Arch::Aarch64) => "ubuntu-24.04-arm",
            (Os::Macos, _) => "macos-latest",
            (Os::Windows, Arch::X86_64) => "windows-latest",
            (Os::Windows, Arch::Aarch64) => "windows-11-arm",
        }
    }

    /// The Debian architecture name, for Linux targets.
    #[must_use]
    pub const fn deb_arch(&self) -> Option<&'static str> {
        match (self.os, self.arch) {
            (Os::Linux, Arch::X86_64) => Some("amd64"),
            (Os::Linux, Arch::Aarch64) => Some("arm64"),
            _ => None,
        }
    }

    /// The RPM, Alpine and Arch Linux architecture name, for Linux targets.
    #[must_use]
    pub const fn linux_arch(&self) -> Option<&'static str> {
        match (self.os, self.arch) {
            (Os::Linux, Arch::X86_64) => Some("x86_64"),
            (Os::Linux, Arch::Aarch64) => Some("aarch64"),
            _ => None,
        }
    }

    /// The OCI/Docker platform (`linux/amd64`), for Linux targets.
    #[must_use]
    pub const fn oci_platform(&self) -> Option<&'static str> {
        match (self.os, self.arch) {
            (Os::Linux, Arch::X86_64) => Some("linux/amd64"),
            (Os::Linux, Arch::Aarch64) => Some("linux/arm64"),
            _ => None,
        }
    }

    /// Node's `process.platform`.
    #[must_use]
    pub const fn npm_os(&self) -> &'static str {
        match self.os {
            Os::Linux => "linux",
            Os::Macos => "darwin",
            Os::Windows => "win32",
        }
    }

    /// Node's `process.arch`.
    #[must_use]
    pub const fn npm_cpu(&self) -> &'static str {
        match self.arch {
            Arch::X86_64 => "x64",
            Arch::Aarch64 => "arm64",
        }
    }

    /// The npm platform key, such as `linux-x64`, `linux-x64-musl` or
    /// `darwin-arm64`.
    #[must_use]
    pub fn npm_platform(&self) -> String {
        let musl = if self.is_musl() { "-musl" } else { "" };
        format!("{}-{}{musl}", self.npm_os(), self.npm_cpu())
    }

    /// Homebrew/Scoop/winget style architecture names.
    #[must_use]
    pub const fn winget_arch(&self) -> &'static str {
        match self.arch {
            Arch::X86_64 => "x64",
            Arch::Aarch64 => "arm64",
        }
    }

    /// The Nix system double (`x86_64-linux`, `aarch64-darwin`), for Unix targets.
    #[must_use]
    pub const fn nix_system(&self) -> Option<&'static str> {
        match (self.os, self.arch) {
            (Os::Linux, Arch::X86_64) => Some("x86_64-linux"),
            (Os::Linux, Arch::Aarch64) => Some("aarch64-linux"),
            (Os::Macos, Arch::X86_64) => Some("x86_64-darwin"),
            (Os::Macos, Arch::Aarch64) => Some("aarch64-darwin"),
            (Os::Windows, _) => None,
        }
    }
}

impl FromStr for Target {
    type Err = DistError;

    fn from_str(triple: &str) -> Result<Self> {
        let (os, arch, libc) = match triple {
            "x86_64-unknown-linux-gnu" => (Os::Linux, Arch::X86_64, Some(Libc::Gnu)),
            "aarch64-unknown-linux-gnu" => (Os::Linux, Arch::Aarch64, Some(Libc::Gnu)),
            "x86_64-unknown-linux-musl" => (Os::Linux, Arch::X86_64, Some(Libc::Musl)),
            "aarch64-unknown-linux-musl" => (Os::Linux, Arch::Aarch64, Some(Libc::Musl)),
            "x86_64-apple-darwin" => (Os::Macos, Arch::X86_64, None),
            "aarch64-apple-darwin" => (Os::Macos, Arch::Aarch64, None),
            "x86_64-pc-windows-msvc" => (Os::Windows, Arch::X86_64, None),
            "aarch64-pc-windows-msvc" => (Os::Windows, Arch::Aarch64, None),
            other => return Err(DistError::UnsupportedTarget(other.to_string())),
        };
        Ok(Self { os, arch, libc })
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.triple())
    }
}

impl Serialize for Target {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.triple())
    }
}

impl<'de> Deserialize<'de> for Target {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let triple = String::deserialize(deserializer)?;
        triple.parse().map_err(serde::de::Error::custom)
    }
}

/// Picks the target a Linux package channel should use for `arch`: the GNU
/// build when both exist (distribution packages link against the system
/// libc), otherwise the musl build.
#[must_use]
pub fn linux_package_target(targets: &[Target], arch: Arch) -> Option<Target> {
    let mut candidates: Vec<_> = targets
        .iter()
        .filter(|target| target.os() == Os::Linux && target.arch() == arch)
        .copied()
        .collect();
    candidates.sort_by_key(Target::is_musl);
    candidates.first().copied()
}

/// Picks the target a self-contained binary channel (Nix prebuilt, OCI
/// scratch images) should use for `arch` on Linux: the static musl build
/// when it exists, otherwise the GNU build.
#[must_use]
pub fn linux_static_target(targets: &[Target], arch: Arch) -> Option<Target> {
    let mut candidates: Vec<_> = targets
        .iter()
        .filter(|target| target.os() == Os::Linux && target.arch() == arch)
        .copied()
        .collect();
    candidates.sort_by_key(|target| !target.is_musl());
    candidates.first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_supported_triple_round_trips() {
        for triple in SUPPORTED_TARGETS {
            let target: Target = triple.parse().unwrap();
            assert_eq!(target.triple(), *triple);
            assert_eq!(target.to_string(), *triple);
        }
    }

    #[test]
    fn unknown_triples_are_refused() {
        assert!(matches!(
            "riscv64gc-unknown-linux-gnu".parse::<Target>(),
            Err(DistError::UnsupportedTarget(_))
        ));
    }

    #[test]
    fn channel_names() {
        let musl: Target = "x86_64-unknown-linux-musl".parse().unwrap();
        assert_eq!(musl.npm_platform(), "linux-x64-musl");
        assert_eq!(musl.deb_arch(), Some("amd64"));
        let mac: Target = "aarch64-apple-darwin".parse().unwrap();
        assert_eq!(mac.npm_platform(), "darwin-arm64");
        assert_eq!(mac.nix_system(), Some("aarch64-darwin"));
        assert_eq!(mac.deb_arch(), None);
        let windows: Target = "x86_64-pc-windows-msvc".parse().unwrap();
        assert_eq!(windows.exe_name("tool"), "tool.exe");
        assert_eq!(windows.archive_extension(), "zip");
        assert_eq!(windows.npm_platform(), "win32-x64");
    }

    #[test]
    fn linux_target_preferences() {
        let targets: Vec<Target> = [
            "x86_64-unknown-linux-musl",
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
        ]
        .iter()
        .map(|t| t.parse().unwrap())
        .collect();
        assert_eq!(
            linux_package_target(&targets, Arch::X86_64)
                .unwrap()
                .triple(),
            "x86_64-unknown-linux-gnu"
        );
        assert_eq!(
            linux_static_target(&targets, Arch::X86_64)
                .unwrap()
                .triple(),
            "x86_64-unknown-linux-musl"
        );
        assert_eq!(
            linux_static_target(&targets, Arch::Aarch64)
                .unwrap()
                .triple(),
            "aarch64-unknown-linux-gnu"
        );
    }
}
