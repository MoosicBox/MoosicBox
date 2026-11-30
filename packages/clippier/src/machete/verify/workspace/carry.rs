//! Build-script outputs written inside the scratch source tree, carried across
//! runs of a persistent isolation directory.
//!
//! Some build scripts write into their own package directory and watch what
//! they wrote (`rerun-if-changed`). In a checkout those files persist, so an
//! incremental build stays fresh; a scratch copy recreated from the checkout
//! would lose them every run and rerun those scripts and all their dependents.
//! Carried files are restored only where the checkout has nothing at that path,
//! after checkout provenance is recorded, and stay classified as generated.
use super::super::super::verify::InputDigest;
use super::super::BoxError;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

const CARRY: &str = "carried";

/// Cargo configuration and manifests are never carried; changing them is an
/// input change, not a build output.
fn carriable(path: &Path) -> bool {
    path.components().all(|part| part.as_os_str() != ".cargo")
        && path
            .file_name()
            .is_some_and(|name| name != "Cargo.toml" && name != "Cargo.lock")
}

/// Directories between `relative` and the project root, deepest first.
fn ancestors(relative: &Path) -> impl Iterator<Item = &Path> {
    relative
        .ancestors()
        .skip(1)
        .filter(|directory| !directory.as_os_str().is_empty())
}

fn set_directory_mtime(directory: &Path, from: &Path) -> Result<(), BoxError> {
    fs::File::open(directory)?.set_modified(fs::metadata(from)?.modified()?)?;
    Ok(())
}

/// Keep this run's build-script outputs inside the project for the next run.
///
/// # Errors
/// * Filesystem failures while replacing the carried tree.
pub(super) fn save(
    isolation: &Path,
    project: &Path,
    generated: &[InputDigest],
) -> Result<(), BoxError> {
    let carry = isolation.join(CARRY);
    if carry.exists() {
        fs::remove_dir_all(&carry)?;
    }
    let mut directories = BTreeSet::new();
    for input in generated.iter().filter(|input| carriable(&input.path)) {
        let source = project.join(&input.path);
        let Ok(metadata) = fs::symlink_metadata(&source) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let destination = carry.join(&input.path);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        super::copy_preserving_mtime(&source, &destination, &metadata)?;
        directories.extend(ancestors(&input.path).map(Path::to_owned));
    }
    // Deepest first, so setting a parent's time is not undone by its children.
    for directory in directories.iter().rev() {
        set_directory_mtime(&carry.join(directory), &project.join(directory))?;
    }
    Ok(())
}

/// Restore carried outputs absent from the fresh copy of `checkout`, then give
/// every directory touched its checkout (or previously built) timestamp.
///
/// # Errors
/// * Filesystem failures while restoring.
pub(super) fn restore(isolation: &Path, project: &Path, checkout: &Path) -> Result<(), BoxError> {
    let carry = isolation.join(CARRY);
    if !carry.is_dir() {
        return Ok(());
    }
    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in fs::read_dir(carry.join(&relative))? {
            let entry = entry?;
            let path = relative.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() && carriable(&path) {
                files.push(path);
            }
        }
    }
    let mut directories = BTreeSet::new();
    for relative in files {
        let destination = project.join(&relative);
        if fs::symlink_metadata(&destination).is_ok() {
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let source = carry.join(&relative);
        super::copy_preserving_mtime(&source, &destination, &fs::metadata(&source)?)?;
        directories.extend(ancestors(&relative).map(Path::to_owned));
    }
    for directory in directories.iter().rev() {
        let original = checkout.join(directory);
        let from = if original.is_dir() {
            original
        } else {
            carry.join(directory)
        };
        set_directory_mtime(&project.join(directory), &from)?;
    }
    Ok(())
}
