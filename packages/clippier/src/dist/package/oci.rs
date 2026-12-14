//! Multi-platform OCI image build contexts made from staged Linux payloads.

use std::path::PathBuf;

use crate::dist::{DistDir, DistError, Result, plan::Release};

/// Writes the OCI build context of `release` (a `Dockerfile` and one
/// payload per platform) and returns its directory.
///
/// # Errors
///
/// * Not yet implemented
pub fn context(release: &Release, dist: &DistDir) -> Result<PathBuf> {
    let _ = (release, dist);
    Err(DistError::Config(
        "OCI contexts are not implemented yet".into(),
    ))
}
