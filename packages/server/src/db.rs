//! Database path utilities for configuration and profile databases.
//!
//! This module provides functions for determining database file paths for both the server
//! configuration database and per-profile library databases. It handles path creation and
//! validation for `SQLite` database files.

use moosicbox_config::{AppType, get_app_config_dir_path, get_profile_dir_path};

/// Returns the directory path for the configuration database.
///
/// This is the parent directory that will contain the `config.db` file.
///
/// # Returns
///
/// * `Some(PathBuf)` - The database directory path if it can be determined
/// * `None` - If the application config directory cannot be determined
#[cfg_attr(feature = "profiling", profiling::function)]
#[must_use]
pub fn get_config_db_dir_path(app_type: AppType) -> Option<std::path::PathBuf> {
    get_app_config_dir_path(app_type).map(|x| x.join("db"))
}

/// Returns the file path for the configuration database.
///
/// The database file is named `config.db` and resides in the database directory.
///
/// # Returns
///
/// * `Some(PathBuf)` - The database file path if the database directory can be determined
/// * `None` - If the database directory cannot be determined
#[cfg_attr(feature = "profiling", profiling::function)]
#[must_use]
pub fn get_config_db_path(app_type: AppType) -> Option<std::path::PathBuf> {
    get_config_db_dir_path(app_type).map(|x| x.join("config.db"))
}

/// Creates the configuration database directory if needed and returns the database path.
///
/// This function ensures that the parent directory exists (creating it if necessary) before
/// returning the database file path. It's suitable for use before opening or creating the
/// database file.
///
/// # Returns
///
/// * `Some(PathBuf)` - The database file path if the directory exists or was created successfully
/// * `None` - If the path cannot be determined or the directory cannot be created
#[cfg_attr(feature = "profiling", profiling::function)]
#[must_use]
pub fn make_config_db_path(app_type: AppType) -> Option<std::path::PathBuf> {
    if let Some(path) = get_config_db_path(app_type)
        && (path.is_file()
            || path
                .parent()
                .is_some_and(|x| x.is_dir() || std::fs::create_dir_all(x).is_ok()))
    {
        return Some(path);
    }

    None
}

/// Returns the directory path for a profile's database files.
///
/// Each profile has its own directory for storing profile-specific data including the library
/// database.
///
/// # Returns
///
/// * `Some(PathBuf)` - The profile database directory path if it can be determined
/// * `None` - If the profile directory cannot be determined
#[cfg_attr(feature = "profiling", profiling::function)]
#[must_use]
pub fn get_profile_db_dir_path(app_type: AppType, profile: &str) -> Option<std::path::PathBuf> {
    get_profile_dir_path(app_type, profile).map(|x| x.join("db"))
}

/// Returns the file path for a profile's library database.
///
/// The library database file is named `library.db` and contains music library data specific to
/// the profile.
///
/// # Returns
///
/// * `Some(PathBuf)` - The library database file path if the profile database directory can be determined
/// * `None` - If the profile database directory cannot be determined
#[cfg_attr(feature = "profiling", profiling::function)]
#[must_use]
pub fn get_profile_library_db_path(app_type: AppType, profile: &str) -> Option<std::path::PathBuf> {
    get_profile_db_dir_path(app_type, profile).map(|x| x.join("library.db"))
}

/// Creates the profile library database directory if needed and returns the database path.
///
/// This function ensures that the parent directory exists (creating it if necessary) before
/// returning the library database file path. It's suitable for use before opening or creating
/// the library database file.
///
/// # Returns
///
/// * `Some(PathBuf)` - The library database file path if the directory exists or was created successfully
/// * `None` - If the path cannot be determined or the directory cannot be created
#[cfg_attr(feature = "profiling", profiling::function)]
#[must_use]
pub fn make_profile_library_db_path(
    app_type: AppType,
    profile: &str,
) -> Option<std::path::PathBuf> {
    if let Some(path) = get_profile_library_db_path(app_type, profile)
        && (path.is_file()
            || path
                .parent()
                .is_some_and(|x| x.is_dir() || std::fs::create_dir_all(x).is_ok()))
    {
        return Some(path);
    }

    None
}

/// Returns the path of `profile`'s library database, if the profile has a folder to itself.
///
/// Deleting a profile may only delete what's in there. The folders are compared as they are on
/// disk, after links and without regard to how a name is written: `./master` is the folder of
/// `master`, and so is `Master` on a file system that ignores case.
///
/// # Returns
///
/// * `Some(PathBuf)` - The library database file path
/// * `None` - If the folder doesn't exist, one of the `others` uses it too, or it's outside the
///   profiles folder
///
/// # Errors
///
/// * If a folder can't be looked up, so it isn't known whose it is
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
pub fn get_own_profile_library_db_path(
    app_type: AppType,
    profile: &str,
    others: &[String],
) -> std::io::Result<Option<std::path::PathBuf>> {
    let (Some(profiles_dir), Some(dir), Some(path)) = (
        moosicbox_config::get_profiles_dir_path(app_type),
        get_profile_db_dir_path(app_type, profile),
        get_profile_library_db_path(app_type, profile),
    ) else {
        return Ok(None);
    };
    let Some(dir) = resolve_dir(&dir)? else {
        return Ok(None);
    };
    if !dir.path.starts_with(std::fs::canonicalize(profiles_dir)?) {
        return Ok(None);
    }
    if find_dir_owner(app_type, &dir, others)?.is_some() {
        return Ok(None);
    }
    Ok(Some(path))
}

/// Returns which of the `others` has the folder of `profile`, compared as they are on disk.
///
/// # Returns
///
/// * `Some(&str)` - The first of the `others` with the same folder
/// * `None` - If `profile`'s folder doesn't exist, or none of the `others` uses it
///
/// # Errors
///
/// * If a folder can't be looked up, so it isn't known whose it is
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
pub fn get_profile_sharing_library<'a>(
    app_type: AppType,
    profile: &str,
    others: &'a [String],
) -> std::io::Result<Option<&'a str>> {
    let Some(dir) = get_profile_db_dir_path(app_type, profile) else {
        return Ok(None);
    };
    let Some(dir) = resolve_dir(&dir)? else {
        return Ok(None);
    };
    find_dir_owner(app_type, &dir, others)
}

/// Finds the first of `profiles` whose database folder is `dir`.
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
fn find_dir_owner<'a>(
    app_type: AppType,
    dir: &ResolvedDir,
    profiles: &'a [String],
) -> std::io::Result<Option<&'a str>> {
    for profile in profiles {
        if let Some(other) = get_profile_db_dir_path(app_type, profile)
            && resolve_dir(&other)?.is_some_and(|x| x.is(dir))
        {
            return Ok(Some(profile));
        }
    }
    Ok(None)
}

/// A folder as it is on disk.
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
struct ResolvedDir {
    path: std::path::PathBuf,
    /// The device and inode: a file system that ignores case may leave a path's case as it is.
    #[cfg(unix)]
    id: (u64, u64),
}

#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
impl ResolvedDir {
    fn is(&self, other: &Self) -> bool {
        #[cfg(unix)]
        if self.id == other.id {
            return true;
        }
        self.path == other.path
    }
}

/// Resolves the folder `path`, or returns `None` if there's none.
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
fn resolve_dir(path: &std::path::Path) -> std::io::Result<Option<ResolvedDir>> {
    let resolve = || {
        let path = std::fs::canonicalize(path)?;
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt as _;

            let metadata = std::fs::metadata(&path)?;
            (metadata.dev(), metadata.ino())
        };
        std::io::Result::Ok(ResolvedDir {
            path,
            #[cfg(unix)]
            id,
        })
    };
    match resolve() {
        Ok(dir) => Ok(Some(dir)),
        // A name that's too long or has a NUL can't be a folder's either
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::NotADirectory
                    | std::io::ErrorKind::InvalidFilename
                    | std::io::ErrorKind::InvalidInput
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}
