//! apt and rpm repositories: adding packages to a local copy of the
//! repository tree and regenerating its signed metadata.

use std::path::Path;

use crate::dist::{DistDir, DistError, Result};

/// How to build a repository.
#[derive(Debug, Clone, Default)]
pub struct RepoOptions {
    /// The repository channel (suite), such as `stable`.
    pub channel: String,
    /// Origin and label of the repository.
    pub origin: String,
    /// GPG key id that signs the metadata; unsigned without one.
    pub gpg_key: Option<String>,
}

/// The kind of repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum RepoKind {
    /// An apt repository of `.deb` packages.
    Apt,
    /// A yum/dnf repository of `.rpm` packages.
    Rpm,
}

/// Adds the packages of `dists` to the repository at `repo_dir` and
/// regenerates its metadata.
///
/// # Errors
///
/// * Not yet implemented
pub fn update(
    kind: RepoKind,
    dists: &[DistDir],
    repo_dir: &Path,
    options: &RepoOptions,
) -> Result<()> {
    let _ = (kind, dists, repo_dir, options);
    Err(DistError::Config(
        "repositories are not implemented yet".into(),
    ))
}
