//! Staged release payloads and their `artifacts.json` inventory.
//!
//! A payload is a flat directory: the product's executables, its license and
//! extra files, and `artifacts.json`, which records each member's size and
//! SHA-256 digest. Every later step (archives, packages, npm, installs)
//! starts by verifying the payload against its inventory, so nothing is
//! packaged that was not staged from the build.
//!
//! The digests establish artifact identity, not publisher authenticity:
//! verify a downloaded archive against a trusted checksum or signature
//! before installing it.

use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    DistError, Result,
    config::is_safe_file_name,
    error::IoContext as _,
    plan::Release,
    target::Target,
    util::{file_identity, set_mode},
};

/// The inventory file name inside a payload.
pub const INVENTORY_FILE: &str = "artifacts.json";
/// The inventory schema written by this version.
pub const SCHEMA_VERSION: u32 = 1;

/// Payload member names reserved for pipeline metadata.
const RESERVED: &[&str] = &[INVENTORY_FILE, "installation.json"];

/// One member of a payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// The member's file name.
    pub relative_path: String,
    /// Lowercase hex SHA-256 digest.
    pub sha256: String,
    /// Length in bytes.
    pub bytes: u64,
    /// Whether it is one of the product's executables.
    #[serde(default)]
    pub executable: bool,
}

/// The `artifacts.json` inventory of a payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    /// Inventory schema version.
    pub schema_version: u32,
    /// The product id.
    pub product: String,
    /// The release version.
    pub version: String,
    /// The target the executables were built for.
    pub target: Target,
    /// Every member except the inventory itself.
    pub artifacts: Vec<Artifact>,
}

impl Inventory {
    /// The executables of the payload.
    pub fn executables(&self) -> impl Iterator<Item = &Artifact> {
        self.artifacts.iter().filter(|artifact| artifact.executable)
    }

    /// The other files of the payload (licenses, documentation).
    pub fn files(&self) -> impl Iterator<Item = &Artifact> {
        self.artifacts
            .iter()
            .filter(|artifact| !artifact.executable)
    }
}

/// Refuses `path` if any existing component of it is a symbolic link (or a
/// Windows reparse point), not only the final file.
///
/// # Errors
///
/// * [`DistError::Payload`] naming the linked component
/// * [`DistError::Io`] if a component cannot be inspected
pub fn refuse_links(path: &Path) -> Result<()> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context(|| "reading the current directory".to_string())?
            .join(path)
    };
    let mut cursor = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                cursor.pop();
                continue;
            }
            Component::CurDir => continue,
            Component::Prefix(_) => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::RootDir | Component::Normal(_) => cursor.push(component.as_os_str()),
        }
        match fs::symlink_metadata(&cursor) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(DistError::Payload(format!(
                    "linked path refused: {}",
                    cursor.display()
                )));
            }
            #[cfg(windows)]
            Ok(metadata) => {
                use std::os::windows::fs::MetadataExt as _;
                // FILE_ATTRIBUTE_REPARSE_POINT covers junctions too.
                if metadata.file_attributes() & 0x400 != 0 {
                    return Err(DistError::Payload(format!(
                        "reparse point refused: {}",
                        cursor.display()
                    )));
                }
            }
            #[cfg(not(windows))]
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(DistError::io(
                    format!("inspecting {}", cursor.display()),
                    error,
                ));
            }
        }
    }
    Ok(())
}

/// Refuses anything but an existing regular file at `path`, reached
/// without links.
fn regular_file(path: &Path) -> Result<()> {
    refuse_links(path)?;
    let metadata =
        fs::symlink_metadata(path).context(|| format!("inspecting {}", path.display()))?;
    if metadata.is_file() {
        Ok(())
    } else {
        Err(DistError::Payload(format!(
            "{} is not a regular file",
            path.display()
        )))
    }
}

fn is_executable(path: &Path) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(path)
            .context(|| format!("inspecting {}", path.display()))?
            .permissions()
            .mode();
        Ok(mode & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(true)
    }
}

/// Copies regular file `source` to the new file `destination` and returns
/// the copy's identity.
fn copy_member(source: &Path, destination: &Path, executable: bool) -> Result<(u64, String)> {
    regular_file(source)?;
    if destination.exists() {
        return Err(DistError::Payload(format!(
            "duplicate payload member {}",
            destination.display()
        )));
    }
    fs::copy(source, destination)
        .context(|| format!("copying {} to {}", source.display(), destination.display()))?;
    set_mode(destination, if executable { 0o755 } else { 0o644 })?;
    file_identity(destination)
}

fn write_inventory(path: &Path, inventory: &Inventory) -> Result<()> {
    let mut text = serde_json::to_string_pretty(inventory)
        .map_err(|source| DistError::json("serializing the inventory", source))?;
    text.push('\n');
    fs::write(path, text).context(|| format!("writing {}", path.display()))
}

/// A temporary sibling of `destination` on the same filesystem, so the
/// finished payload can be renamed into place atomically.
fn sibling_tempdir(destination: &Path) -> Result<tempfile::TempDir> {
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).context(|| format!("creating {}", parent.display()))?;
    tempfile::Builder::new()
        .prefix(".clippier-dist-")
        .tempdir_in(parent)
        .context(|| format!("creating a temporary directory in {}", parent.display()))
}

/// Moves the finished `payload` to `destination`, which must be absent or
/// an empty directory.
fn publish_dir(payload: &Path, destination: &Path) -> Result<()> {
    refuse_links(destination)?;
    if destination.exists() {
        let empty = destination.is_dir()
            && fs::read_dir(destination)
                .context(|| format!("reading {}", destination.display()))?
                .next()
                .is_none();
        if !empty {
            return Err(DistError::Payload(format!(
                "{} must be absent or an empty directory",
                destination.display()
            )));
        }
        fs::remove_dir(destination).context(|| format!("removing {}", destination.display()))?;
    }
    fs::rename(payload, destination).context(|| format!("moving into {}", destination.display()))
}

/// Stages the release payload of `release` for `target` from the build
/// outputs in `artifact_dir` into `destination`.
///
/// # Errors
///
/// * [`DistError::Payload`] if an executable or file is missing, linked,
///   not executable, or two members share a name
/// * [`DistError::Payload`] if `destination` exists and is not empty
/// * [`DistError::Io`] if copying fails
pub fn stage(
    release: &Release,
    target: &Target,
    artifact_dir: &Path,
    destination: &Path,
) -> Result<Inventory> {
    let mut members: Vec<(PathBuf, String, bool)> = Vec::new();
    for bin in &release.plan.bins {
        let name = target.exe_name(bin);
        let source = artifact_dir.join(&name);
        regular_file(&source)?;
        if target.is_unix() && cfg!(unix) && !is_executable(&source)? {
            return Err(DistError::Payload(format!(
                "{} is not executable",
                source.display()
            )));
        }
        if target.os() == super::target::Os::Linux {
            super::portability::check_linux_executable(&source)?;
        }
        members.push((source, name, true));
    }
    let product = release.product();
    for file in release
        .config
        .license_files
        .iter()
        .chain(&product.extra_files)
    {
        let source = release.workspace_root.join(file);
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| is_safe_file_name(name))
            .ok_or_else(|| DistError::Payload(format!("{} has no safe file name", file.display())))?
            .to_string();
        members.push((source, name, false));
    }

    let mut names = BTreeSet::new();
    for (_, name, _) in &members {
        if RESERVED.iter().any(|r| name.eq_ignore_ascii_case(r))
            || !names.insert(name.to_ascii_lowercase())
        {
            return Err(DistError::Payload(format!(
                "payload member `{name}` is reserved or duplicated"
            )));
        }
    }

    refuse_links(destination)?;
    let staging = sibling_tempdir(destination)?;
    let payload = staging.path().join("payload");
    fs::create_dir(&payload).context(|| format!("creating {}", payload.display()))?;
    let mut inventory = Inventory {
        schema_version: SCHEMA_VERSION,
        product: release.plan.product.clone(),
        version: release.plan.version.clone(),
        target: *target,
        artifacts: Vec::new(),
    };
    for (source, name, executable) in members {
        let (bytes, sha256) = copy_member(&source, &payload.join(&name), executable)?;
        inventory.artifacts.push(Artifact {
            relative_path: name,
            sha256,
            bytes,
            executable,
        });
    }
    write_inventory(&payload.join(INVENTORY_FILE), &inventory)?;
    verify(&payload)?;
    publish_dir(&payload, destination)?;
    Ok(inventory)
}

/// Verifies the payload in `source` against its inventory: every member is
/// listed, flat, uniquely named, a regular file with the recorded size and
/// digest, and nothing unlisted is present.
///
/// # Errors
///
/// * [`DistError::Payload`] describing the first mismatch
/// * [`DistError::Json`] if the inventory cannot be parsed
pub fn verify(source: &Path) -> Result<Inventory> {
    let path = source.join(INVENTORY_FILE);
    regular_file(&path)?;
    let text = fs::read_to_string(&path).context(|| format!("reading {}", path.display()))?;
    let inventory: Inventory =
        serde_json::from_str(&text).map_err(|e| DistError::json(path.display().to_string(), e))?;
    if inventory.schema_version != SCHEMA_VERSION {
        return Err(DistError::Payload(format!(
            "unsupported inventory schema {}",
            inventory.schema_version
        )));
    }
    let mut names = BTreeSet::new();
    for artifact in &inventory.artifacts {
        let name = &artifact.relative_path;
        if !is_safe_file_name(name)
            || RESERVED.iter().any(|r| name.eq_ignore_ascii_case(r))
            || !names.insert(name.to_ascii_lowercase())
        {
            return Err(DistError::Payload(format!(
                "unsafe or duplicate member `{name}`"
            )));
        }
        if artifact.sha256.len() != 64
            || !artifact
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(DistError::Payload(format!("invalid SHA-256 for `{name}`")));
        }
        let member = source.join(name);
        regular_file(&member)?;
        if file_identity(&member)? != (artifact.bytes, artifact.sha256.clone()) {
            return Err(DistError::Payload(format!(
                "`{name}` does not match its inventory entry"
            )));
        }
        if artifact.executable
            && inventory.target.is_unix()
            && cfg!(unix)
            && !is_executable(&member)?
        {
            return Err(DistError::Payload(format!("`{name}` is not executable")));
        }
    }
    if inventory.executables().next().is_none() {
        return Err(DistError::Payload(
            "the inventory lists no executable".into(),
        ));
    }
    for executable in inventory.executables() {
        let suffix = inventory.target.exe_suffix();
        let matches_target = if suffix.is_empty() {
            !executable
                .relative_path
                .to_ascii_lowercase()
                .ends_with(".exe")
        } else {
            executable.relative_path.ends_with(suffix)
        };
        if !matches_target {
            return Err(DistError::Payload(format!(
                "`{}` does not match target {}",
                executable.relative_path, inventory.target
            )));
        }
    }
    for entry in fs::read_dir(source).context(|| format!("reading {}", source.display()))? {
        let entry = entry.context(|| format!("reading {}", source.display()))?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| {
            DistError::Payload(format!("non-UTF-8 member in {}", source.display()))
        })?;
        if name != INVENTORY_FILE
            && !inventory
                .artifacts
                .iter()
                .any(|artifact| artifact.relative_path == name)
        {
            return Err(DistError::Payload(format!(
                "unlisted payload member `{name}`"
            )));
        }
    }
    Ok(inventory)
}

/// Copies the verified payload in `source` into the new, empty directory
/// `destination`, checking every copy against the inventory.
///
/// # Errors
///
/// * Any error of [`verify`]
/// * [`DistError::Payload`] if `destination` is not empty or a copy differs
pub fn copy_payload(source: &Path, destination: &Path) -> Result<Inventory> {
    let inventory = verify(source)?;
    refuse_links(destination)?;
    let staging = sibling_tempdir(destination)?;
    let payload = staging.path().join("payload");
    fs::create_dir(&payload).context(|| format!("creating {}", payload.display()))?;
    for artifact in &inventory.artifacts {
        let identity = copy_member(
            &source.join(&artifact.relative_path),
            &payload.join(&artifact.relative_path),
            artifact.executable,
        )?;
        if identity != (artifact.bytes, artifact.sha256.clone()) {
            return Err(DistError::Payload(format!(
                "`{}` changed while copying",
                artifact.relative_path
            )));
        }
    }
    write_inventory(&payload.join(INVENTORY_FILE), &inventory)?;
    publish_dir(&payload, destination)?;
    Ok(inventory)
}

/// Removes the install lock directory when dropped.
struct InstallLock(PathBuf);

impl Drop for InstallLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

/// Where [`install`] put a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Installation {
    /// The immutable version directory.
    pub version_dir: PathBuf,
    /// The activated commands.
    pub commands: Vec<PathBuf>,
}

/// Installs the verified payload in `source` under `prefix` and activates
/// it.
///
/// The payload is copied into the immutable directory
/// `<prefix>/lib/<product>/versions/<version>-<target>`, which must not
/// exist yet. Each executable is then activated as `<prefix>/bin/<name>`:
/// on Unix by atomically replacing a symbolic link to the version's copy,
/// on Windows by copying (running executables are renamed aside first,
/// since they cannot be replaced). Running older versions keep their files.
/// Concurrent installs into one prefix fail on an exclusive lock.
///
/// # Errors
///
/// * Any error of [`verify`]
/// * [`DistError::Payload`] if the payload is for another operating system
///   family, the version is already installed, or another install holds the lock
/// * [`DistError::Io`] if a file operation fails
pub fn install(source: &Path, prefix: &Path) -> Result<Installation> {
    let inventory = verify(source)?;
    if inventory.target.is_unix() != cfg!(unix) {
        return Err(DistError::Payload(format!(
            "a {} payload cannot be installed on this system",
            inventory.target
        )));
    }
    refuse_links(prefix)?;
    fs::create_dir_all(prefix).context(|| format!("creating {}", prefix.display()))?;
    let prefix = fs::canonicalize(prefix).context(|| format!("resolving {}", prefix.display()))?;
    let versions = prefix.join("lib").join(&inventory.product).join("versions");
    let bin = prefix.join("bin");
    for dir in [&versions, &bin] {
        refuse_links(dir)?;
        fs::create_dir_all(dir).context(|| format!("creating {}", dir.display()))?;
    }
    let lock_path = versions.join(".install-lock");
    fs::create_dir(&lock_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            DistError::Payload(format!(
                "another install holds {}; remove it if no install is running",
                lock_path.display()
            ))
        } else {
            DistError::io(format!("creating {}", lock_path.display()), error)
        }
    })?;
    let _lock = InstallLock(lock_path);

    let version_dir = versions.join(format!("{}-{}", inventory.version, inventory.target));
    if fs::symlink_metadata(&version_dir).is_ok() {
        return Err(DistError::Payload(format!(
            "{} is already installed; installed versions are never replaced",
            version_dir.display()
        )));
    }
    copy_payload(source, &version_dir)?;

    let mut commands = Vec::new();
    for executable in inventory.executables() {
        commands.push(activate(&version_dir, &bin, executable)?);
    }
    Ok(Installation {
        version_dir,
        commands,
    })
}

#[cfg(unix)]
fn activate(version_dir: &Path, bin: &Path, executable: &Artifact) -> Result<PathBuf> {
    let link_dir = tempfile::Builder::new()
        .prefix(".clippier-link-")
        .tempdir_in(bin)
        .context(|| format!("creating a temporary directory in {}", bin.display()))?;
    let link = link_dir.path().join(&executable.relative_path);
    std::os::unix::fs::symlink(version_dir.join(&executable.relative_path), &link)
        .context(|| format!("linking {}", link.display()))?;
    let active = bin.join(&executable.relative_path);
    // rename(2) replaces the old link atomically and never follows it.
    fs::rename(&link, &active).context(|| format!("activating {}", active.display()))?;
    Ok(active)
}

#[cfg(not(unix))]
fn activate(version_dir: &Path, bin: &Path, executable: &Artifact) -> Result<PathBuf> {
    let staging = tempfile::Builder::new()
        .prefix(".clippier-new-")
        .tempdir_in(bin)
        .context(|| format!("creating a temporary directory in {}", bin.display()))?;
    let staged = staging.path().join(&executable.relative_path);
    if copy_member(&version_dir.join(&executable.relative_path), &staged, true)?
        != (executable.bytes, executable.sha256.clone())
    {
        return Err(DistError::Payload(format!(
            "`{}` changed while copying",
            executable.relative_path
        )));
    }
    let active = bin.join(&executable.relative_path);
    let retired = bin.join(format!(
        ".{}-retired-{}",
        executable.relative_path,
        std::process::id()
    ));
    let had_active = active.exists();
    if had_active {
        fs::rename(&active, &retired).context(|| format!("retiring {}", active.display()))?;
    }
    if let Err(error) = fs::rename(&staged, &active) {
        if had_active {
            let _ = fs::rename(&retired, &active);
        }
        return Err(DistError::io(
            format!("activating {}", active.display()),
            error,
        ));
    }
    let prefix = format!(".{}-retired-", executable.relative_path);
    for entry in fs::read_dir(bin).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            // A copy that is still running stays until a later activation.
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::fixtures::{HOST_TARGET, build_outputs, release};

    #[test]
    fn stage_writes_a_verifiable_inventory() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let target: Target = HOST_TARGET.parse().unwrap();
        build_outputs(&root.path().join("build"), target);
        let destination = root.path().join("stage");
        let inventory = stage(&release, &target, &root.path().join("build"), &destination).unwrap();
        assert_eq!(inventory.executables().count(), 2);
        assert_eq!(
            inventory
                .files()
                .map(|f| f.relative_path.as_str())
                .collect::<Vec<_>>(),
            ["LICENSE"]
        );
        assert_eq!(verify(&destination).unwrap(), inventory);
    }

    #[test]
    fn verify_refuses_tampering_and_extra_members() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let target: Target = HOST_TARGET.parse().unwrap();
        build_outputs(&root.path().join("build"), target);
        let destination = root.path().join("stage");
        stage(&release, &target, &root.path().join("build"), &destination).unwrap();

        fs::write(destination.join("extra"), "x").unwrap();
        assert!(
            verify(&destination)
                .unwrap_err()
                .to_string()
                .contains("unlisted")
        );
        fs::remove_file(destination.join("extra")).unwrap();

        fs::write(destination.join("LICENSE"), "changed").unwrap();
        assert!(
            verify(&destination)
                .unwrap_err()
                .to_string()
                .contains("does not match")
        );
    }

    #[test]
    fn stage_refuses_missing_outputs_and_nonempty_destinations() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let target: Target = HOST_TARGET.parse().unwrap();
        let empty = root.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert!(stage(&release, &target, &empty, &root.path().join("out")).is_err());

        build_outputs(&root.path().join("build"), target);
        let occupied = root.path().join("occupied");
        fs::create_dir(&occupied).unwrap();
        fs::write(occupied.join("file"), "x").unwrap();
        assert!(stage(&release, &target, &root.path().join("build"), &occupied).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn stage_refuses_linked_outputs() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let target: Target = HOST_TARGET.parse().unwrap();
        let build = root.path().join("build");
        build_outputs(&build, target);
        fs::remove_file(build.join("tool")).unwrap();
        std::os::unix::fs::symlink(build.join("tool-helper"), build.join("tool")).unwrap();
        let error = stage(&release, &target, &build, &root.path().join("stage")).unwrap_err();
        assert!(error.to_string().contains("linked"), "{error}");
    }

    #[test]
    fn install_is_immutable_and_activates_commands() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let target: Target = HOST_TARGET.parse().unwrap();
        build_outputs(&root.path().join("build"), target);
        let payload = root.path().join("stage");
        stage(&release, &target, &root.path().join("build"), &payload).unwrap();

        let prefix = root.path().join("prefix");
        let installation = install(&payload, &prefix).unwrap();
        assert_eq!(installation.commands.len(), 2);
        for command in &installation.commands {
            assert!(command.exists(), "{}", command.display());
        }
        assert!(verify(&installation.version_dir).is_ok());
        let again = install(&payload, &prefix).unwrap_err();
        assert!(again.to_string().contains("already installed"), "{again}");
        assert!(!prefix.join("lib/tool/versions/.install-lock").exists());
    }
}
