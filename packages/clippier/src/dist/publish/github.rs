//! Publishing to GitHub Releases.

use super::PublishOptions;
use crate::dist::{DistDir, DistError, Result, plan::Release};

/// Publishes `release` to GitHub Releases.
///
/// # Errors
///
/// * Not yet implemented
pub fn publish(release: &Release, dist: &DistDir, options: PublishOptions) -> Result<()> {
    let _ = (release, dist, options);
    Err(DistError::Config(
        "github publishing is not implemented yet".into(),
    ))
}
