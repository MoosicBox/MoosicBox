//! Where backups are kept, and finding them again.
//!
//! Backups live in one folder: the config database's in `config/`, and each
//! profile's library database's in `library/<profile>/`. A backup's file is
//! named for when it was made and why, `<milliseconds>-<kind>.db`, so the
//! folder alone says everything about each backup. A backup's id is its path
//! within the folder.

use std::path::{Path, PathBuf};

use moosicbox_backup_models::{ApiBackup, BackupDatabase, BackupKind};

/// The extension of finished backups. A backup being written has
/// [`PARTIAL_EXTENSION`] until it's done, so it's never listed half-written.
const EXTENSION: &str = "db";

/// The extension of a backup that's still being written.
pub const PARTIAL_EXTENSION: &str = "partial";

/// The extension of the journal of a backup that's still being written.
const PARTIAL_JOURNAL_EXTENSION: &str = "partial-journal";

const CONFIG_DIR: &str = "config";
const LIBRARY_DIR: &str = "library";

/// A backup on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBackup {
    /// What the backup is.
    pub info: ApiBackup,
    /// Where it is.
    pub path: PathBuf,
}

/// Whether `profile` can name a folder of its own: one plain path
/// component. A profile named otherwise, which could reach outside the
/// backups folder, can't be backed up.
#[must_use]
pub fn is_safe_profile_dir(profile: &str) -> bool {
    !profile.is_empty() && profile != "." && profile != ".." && !profile.contains(['/', '\\', '\0'])
}

/// The folder in `root` that holds `database`'s backups, or `None` for a
/// profile whose name can't be a folder.
#[must_use]
pub fn database_dir(root: &Path, database: &BackupDatabase) -> Option<PathBuf> {
    match database {
        BackupDatabase::Config => Some(root.join(CONFIG_DIR)),
        BackupDatabase::Library { profile } => {
            is_safe_profile_dir(profile).then(|| root.join(LIBRARY_DIR).join(profile))
        }
    }
}

/// The file name of a backup made at `created` milliseconds for `kind`.
fn file_name(created: u64, kind: BackupKind) -> String {
    format!("{created}-{}.{EXTENSION}", kind.file_tag())
}

/// When a backup named `name` was made and why, if it's a backup's name.
fn parse_file_name(name: &str) -> Option<(u64, BackupKind)> {
    let stem = name.strip_suffix(EXTENSION)?.strip_suffix('.')?;
    let (created, tag) = stem.split_once('-')?;
    Some((created.parse().ok()?, BackupKind::from_file_tag(tag)?))
}

/// The id of a backup named `name` of `database`.
fn id(database: &BackupDatabase, name: &str) -> String {
    match database {
        BackupDatabase::Config => format!("{CONFIG_DIR}/{name}"),
        BackupDatabase::Library { profile } => format!("{LIBRARY_DIR}/{profile}/{name}"),
    }
}

/// Picks where a new backup of `database`, made at `created` milliseconds
/// for `kind`, goes, creating its folder. Two backups made in the same
/// millisecond get the next free one.
///
/// # Errors
///
/// * If `database` is a profile whose name can't be a folder
/// * If the folder can't be created
pub fn new_backup(
    root: &Path,
    database: &BackupDatabase,
    kind: BackupKind,
    created: u64,
) -> std::io::Result<(PathBuf, u64)> {
    let dir = database_dir(root, database).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("Can't keep backups of {database:?}: its name can't be a folder"),
        )
    })?;
    std::fs::create_dir_all(&dir)?;

    let mut created = created;
    loop {
        let path = dir.join(file_name(created, kind));
        if !path.exists() {
            return Ok((path, created));
        }
        created += 1;
    }
}

/// Deletes what's left of `database`'s backups that were interrupted. None
/// can be on its way meanwhile.
///
/// # Errors
///
/// * If the folder can't be read
/// * If a file can't be deleted
pub fn remove_partial(root: &Path, database: &BackupDatabase) -> std::io::Result<()> {
    let Some(dir) = database_dir(root, database).filter(|dir| dir.exists()) else {
        return Ok(());
    };
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|x| {
            // SQLite can have a journal next to it
            x == PARTIAL_EXTENSION || x.to_str() == Some(PARTIAL_JOURNAL_EXTENSION)
        }) {
            log::info!("Deleting the unfinished backup {}", path.display());
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Describes the finished backup at `path`.
///
/// # Errors
///
/// * If the file can't be read
/// * If `path` isn't named like a backup
pub fn describe(database: &BackupDatabase, path: &Path) -> std::io::Result<StoredBackup> {
    let name = path
        .file_name()
        .and_then(|x| x.to_str())
        .ok_or_else(|| std::io::Error::other(format!("Not a backup: {}", path.display())))?;
    let (created, kind) = parse_file_name(name)
        .ok_or_else(|| std::io::Error::other(format!("Not a backup: {}", path.display())))?;
    let size = std::fs::metadata(path)?.len();

    Ok(StoredBackup {
        info: ApiBackup {
            id: id(database, name),
            database: database.clone(),
            kind,
            created,
            size,
        },
        path: path.to_path_buf(),
    })
}

/// Lists the backups of `database` in `dir`.
fn list_dir(database: &BackupDatabase, dir: &Path) -> std::io::Result<Vec<StoredBackup>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };

    let mut backups = vec![];
    for entry in entries {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let is_backup = path
            .file_name()
            .and_then(|x| x.to_str())
            .is_some_and(|name| parse_file_name(name).is_some());
        if is_backup {
            backups.push(describe(database, &path)?);
        }
    }
    Ok(backups)
}

/// Lists every backup in `root`, newest first.
///
/// # Errors
///
/// * If a folder or file in `root` can't be read
pub fn list(root: &Path) -> std::io::Result<Vec<StoredBackup>> {
    let mut backups = list_dir(&BackupDatabase::Config, &root.join(CONFIG_DIR))?;

    let libraries = match std::fs::read_dir(root.join(LIBRARY_DIR)) {
        Ok(entries) => entries.collect::<Result<Vec<_>, _>>()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e),
    };
    for entry in libraries {
        let Some(profile) = entry.file_name().to_str().map(ToString::to_string) else {
            continue;
        };
        if !is_safe_profile_dir(&profile) || !entry.path().is_dir() {
            continue;
        }
        let database = BackupDatabase::Library { profile };
        backups.extend(list_dir(&database, &entry.path())?);
    }

    sort_newest_first(&mut backups);
    Ok(backups)
}

/// Lists `database`'s backups in `root`, newest first.
///
/// # Errors
///
/// * If the database's folder can't be read
pub fn list_database(root: &Path, database: &BackupDatabase) -> std::io::Result<Vec<StoredBackup>> {
    let Some(dir) = database_dir(root, database) else {
        return Ok(vec![]);
    };
    let mut backups = list_dir(database, &dir)?;
    sort_newest_first(&mut backups);
    Ok(backups)
}

fn sort_newest_first(backups: &mut [StoredBackup]) {
    backups.sort_by(|a, b| {
        b.info
            .created
            .cmp(&a.info.created)
            .then_with(|| a.info.id.cmp(&b.info.id))
    });
}

/// Finds the backup in `root` with `id`. Only listed backups are found, so
/// an id can't name a file elsewhere.
///
/// # Errors
///
/// * If the backups can't be listed
pub fn find(root: &Path, id: &str) -> std::io::Result<Option<StoredBackup>> {
    Ok(list(root)?.into_iter().find(|x| x.info.id == id))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn library(profile: &str) -> BackupDatabase {
        BackupDatabase::Library {
            profile: profile.to_string(),
        }
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"backup").unwrap();
    }

    #[test]
    fn file_names_say_when_and_why() {
        assert_eq!(
            parse_file_name("1700000000000-pre-restore.db"),
            Some((1_700_000_000_000, BackupKind::PreRestore))
        );
        assert_eq!(
            parse_file_name(&file_name(5, BackupKind::Scheduled)),
            Some((5, BackupKind::Scheduled))
        );
        assert_eq!(parse_file_name("1700000000000-manual.db.partial"), None);
        assert_eq!(parse_file_name("notes.db"), None);
        assert_eq!(parse_file_name("12-weekly.db"), None);
    }

    #[test]
    fn profiles_that_could_leave_the_folder_get_none() {
        let root = Path::new("/backups");
        assert_eq!(
            database_dir(root, &library("master")),
            Some(root.join("library").join("master"))
        );
        for name in ["", ".", "..", "../etc", "a/b", "a\\b"] {
            assert_eq!(database_dir(root, &library(name)), None, "{name:?}");
        }
    }

    #[test]
    fn lists_every_database_newest_first_and_skips_strays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(&root.join("config").join("100-scheduled.db"));
        touch(&root.join("config").join("300-manual.db"));
        touch(&root.join("config").join("400-manual.db.partial"));
        touch(&root.join("config").join("readme.txt"));
        touch(
            &root
                .join("library")
                .join("master")
                .join("200-pre-restore.db"),
        );

        let ids = list(root)
            .unwrap()
            .into_iter()
            .map(|x| x.info.id)
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![
                "config/300-manual.db",
                "library/master/200-pre-restore.db",
                "config/100-scheduled.db",
            ]
        );

        let found = find(root, "library/master/200-pre-restore.db")
            .unwrap()
            .unwrap();
        assert_eq!(found.info.database, library("master"));
        assert_eq!(found.info.kind, BackupKind::PreRestore);
        assert_eq!(found.info.size, 6);
        assert_eq!(find(root, "../config/100-scheduled.db").unwrap(), None);
    }

    #[test]
    fn backups_made_in_the_same_millisecond_get_their_own_files() {
        let dir = tempfile::tempdir().unwrap();
        let (first, created) =
            new_backup(dir.path(), &BackupDatabase::Config, BackupKind::Manual, 7).unwrap();
        assert_eq!(created, 7);
        touch(&first);
        let (second, created) =
            new_backup(dir.path(), &BackupDatabase::Config, BackupKind::Manual, 7).unwrap();
        assert_eq!(created, 8);
        assert_ne!(first, second);
    }
}
