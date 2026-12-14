//! winget manifests.

use std::path::PathBuf;

use crate::dist::{DistDir, DistError, Result, plan::Release};

/// Writes the winget files of `release` under the manifests directory and
/// returns them.
///
/// # Errors
///
/// * Not yet implemented
pub fn render(release: &Release, dist: &DistDir) -> Result<Vec<PathBuf>> {
    let _ = (release, dist);
    Err(DistError::Config(
        "winget rendering is not implemented yet".into(),
    ))
}
