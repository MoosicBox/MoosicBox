//! Publishing to npm.

use super::PublishOptions;
use crate::dist::{DistDir, DistError, Result, plan::Release};

/// Publishes `release` to npm.
///
/// # Errors
///
/// * Not yet implemented
pub fn publish(release: &Release, dist: &DistDir, options: PublishOptions) -> Result<()> {
    let _ = (release, dist, options);
    Err(DistError::Config(
        "npm publishing is not implemented yet".into(),
    ))
}
