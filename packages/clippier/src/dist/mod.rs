//! Binary distribution for Cargo workspaces.
//!
//! `clippier dist` turns the executables of a workspace into release
//! artifacts and publishes them through package channels. One `[dist]`
//! section in `clippier.toml` describes the products; every channel's
//! files are generated from it, so adding a channel never means writing a
//! manifest by hand.
//!
//! The pipeline builds each target once and reuses those exact binaries:
//!
//! 1. [`plan`] resolves a product, its version, tag and target matrix.
//! 2. [`build`] compiles one product for one target.
//! 3. [`inventory::stage`] copies the build outputs into a payload with an
//!    `artifacts.json` inventory of sizes and SHA-256 digests.
//! 4. [`package`] turns staged payloads into archives, deb/rpm/apk
//!    packages and npm platform packages.
//! 5. [`render`] writes the channel manifests (Homebrew, Scoop, winget,
//!    AUR, Nix, npm, install scripts) from the packaged artifacts.
//! 6. [`publish`] pushes them to GitHub Releases, npm, package repositories
//!    and taps; publishing an existing version is skipped, never replaced.
//!
//! All files for one product release live under a *dist directory*:
//!
//! ```text
//! <dist>/stage/<target>/      staged payload of one target
//! <dist>/artifacts/           archives and packages (the release assets)
//! <dist>/npm/<package>/       npm packages ready for `npm publish`
//! <dist>/manifests/<channel>/ generated channel manifests
//! ```

pub mod archive;
pub mod build;
pub mod cli;
pub mod config;
pub mod error;
pub mod inventory;
pub mod package;
pub mod plan;
pub mod publish;
pub mod render;
pub mod target;

#[cfg(test)]
pub(crate) mod fixtures;

// Helpers used by the packaging, rendering and publishing lanes.
#[allow(dead_code)]
mod util;

pub use config::{DistConfig, Format, ProductConfig, ProductKind};
pub use error::{DistError, Result};
pub use plan::ReleasePlan;
pub use target::Target;

use std::path::{Path, PathBuf};

/// Subdirectory of a dist directory holding staged payloads, one per target.
pub const STAGE_DIR: &str = "stage";
/// Subdirectory of a dist directory holding release assets.
pub const ARTIFACTS_DIR: &str = "artifacts";
/// Subdirectory of a dist directory holding npm packages.
pub const NPM_DIR: &str = "npm";
/// Subdirectory of a dist directory holding generated channel manifests.
pub const MANIFESTS_DIR: &str = "manifests";
/// File name of the checksum list written next to the release assets.
pub const CHECKSUMS_FILE: &str = "SHA256SUMS";

/// The directory layout of one product release.
#[derive(Debug, Clone)]
pub struct DistDir {
    root: PathBuf,
}

impl DistDir {
    /// Wraps the dist directory at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The dist directory itself.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The staged payload directory of `target`.
    #[must_use]
    pub fn stage(&self, target: &Target) -> PathBuf {
        self.root.join(STAGE_DIR).join(target.triple())
    }

    /// The directory of release assets.
    #[must_use]
    pub fn artifacts(&self) -> PathBuf {
        self.root.join(ARTIFACTS_DIR)
    }

    /// The directory of npm packages.
    #[must_use]
    pub fn npm(&self) -> PathBuf {
        self.root.join(NPM_DIR)
    }

    /// The directory of generated manifests for `channel`.
    #[must_use]
    pub fn manifests(&self, channel: &str) -> PathBuf {
        self.root.join(MANIFESTS_DIR).join(channel)
    }
}
