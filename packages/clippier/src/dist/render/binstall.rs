//! `cargo binstall` metadata.

use std::path::PathBuf;

use crate::dist::{DistDir, DistError, Result, plan::Release};

/// Writes the binstall files of `release` under the manifests directory and
/// returns them.
///
/// # Errors
///
/// * Not yet implemented
pub fn render(release: &Release, dist: &DistDir) -> Result<Vec<PathBuf>> {
    let _ = (release, dist);
    Err(DistError::Config(
        "binstall rendering is not implemented yet".into(),
    ))
}
