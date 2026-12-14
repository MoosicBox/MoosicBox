//! npm packages: one package per platform holding the executables, and a
//! main package whose launchers run the installed platform's executables.

use std::path::PathBuf;

use crate::dist::{DistDir, DistError, Result, plan::Release, target::Target};

/// Writes the npm platform package of `release` for `target` under the npm
/// directory and returns it.
///
/// # Errors
///
/// * Not yet implemented
pub fn platform_package(release: &Release, dist: &DistDir, target: &Target) -> Result<PathBuf> {
    let _ = (release, dist, target);
    Err(DistError::Config(
        "npm packaging is not implemented yet".into(),
    ))
}

/// Writes the main npm package of `release` under the npm directory and
/// returns it.
///
/// # Errors
///
/// * Not yet implemented
pub fn main_package(release: &Release, dist: &DistDir) -> Result<PathBuf> {
    let _ = (release, dist);
    Err(DistError::Config(
        "npm packaging is not implemented yet".into(),
    ))
}
