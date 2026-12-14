//! Publishing to winget, through komac.

use super::PublishOptions;
use crate::dist::{DistDir, DistError, Result, plan::Release};

/// Publishes `release` to winget, through komac.
///
/// # Errors
///
/// * Not yet implemented
pub fn publish(release: &Release, dist: &DistDir, options: PublishOptions) -> Result<()> {
    let _ = (release, dist, options);
    Err(DistError::Config(
        "winget publishing is not implemented yet".into(),
    ))
}
