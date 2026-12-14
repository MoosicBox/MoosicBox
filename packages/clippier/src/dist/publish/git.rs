//! Publishing generated manifests by committing them to a Git repository:
//! a Homebrew tap, a Scoop bucket or an AUR package.

use super::PublishOptions;
use crate::dist::{DistDir, DistError, Result, plan::Release};

/// A Git-hosted channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum GitChannel {
    /// The Homebrew tap of `[dist.homebrew]`.
    Homebrew,
    /// The Scoop bucket of `[dist.scoop]`.
    Scoop,
    /// The AUR `-bin` package.
    Aur,
}

/// Commits the rendered manifests of `channel` to its repository and
/// pushes them.
///
/// # Errors
///
/// * Not yet implemented
pub fn publish(
    release: &Release,
    dist: &DistDir,
    channel: GitChannel,
    options: PublishOptions,
) -> Result<()> {
    let _ = (release, dist, channel, options);
    Err(DistError::Config(
        "git publishing is not implemented yet".into(),
    ))
}
