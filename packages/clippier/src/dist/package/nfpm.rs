//! deb, rpm and apk packages built with nFPM.

use std::path::PathBuf;

use super::LinuxPackager;
use crate::dist::{DistDir, DistError, Result, plan::Release, target::Target};

/// Writes the nFPM configuration of `release` for `target` and returns its
/// YAML text.
///
/// # Errors
///
/// * Not yet implemented
pub fn config(
    release: &Release,
    dist: &DistDir,
    target: &Target,
    packager: LinuxPackager,
) -> Result<String> {
    let _ = (release, dist, target, packager);
    Err(DistError::Config(
        "nfpm packaging is not implemented yet".into(),
    ))
}

/// Builds the `packager` package of `release` for `target` into the
/// artifacts directory with the `nfpm` program, returning its path.
///
/// # Errors
///
/// * Not yet implemented
pub fn package(
    release: &Release,
    dist: &DistDir,
    target: &Target,
    packager: LinuxPackager,
    nfpm: &str,
) -> Result<PathBuf> {
    let _ = (release, dist, target, packager, nfpm);
    Err(DistError::Config(
        "nfpm packaging is not implemented yet".into(),
    ))
}
