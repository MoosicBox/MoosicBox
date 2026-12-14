//! apt and rpm repositories: adding packages to a local copy of the
//! repository tree and regenerating its signed metadata.
//!
//! The tree is meant to be synchronized from and back to a static package
//! host. Each channel has its own repositories:
//!
//! ```text
//! <repo>/<channel>/apt/pool/main/<prefix>/<package>/*.deb
//! <repo>/<channel>/apt/dists/<channel>/main/binary-{amd64,arm64}/Packages{,.gz}
//! <repo>/<channel>/apt/dists/<channel>/{Release,InRelease,Release.gpg}
//! <repo>/<channel>/rpm/packages/*.rpm
//! <repo>/<channel>/rpm/repodata/{repomd.xml,repomd.xml.asc,...}
//! ```
//!
//! Packages are only ever added: a file already in the repository is kept,
//! and adding a different file under the same name fails, since published
//! versions are immutable. The metadata is regenerated over every package
//! in the repository.
//!
//! Regenerating needs `dpkg-scanpackages`, `dpkg-deb` and `apt-ftparchive`
//! (apt) or `createrepo_c` (rpm), and `gpg` to sign. With a GPG key, the
//! apt `Release` file is signed as `InRelease` and `Release.gpg`, and the
//! rpm `repomd.xml` as `repomd.xml.asc`; the key's passphrase, if any, is
//! read from [`GPG_PASSPHRASE_ENV`]. The public key is not written into the
//! tree; publish it next to it so users can configure the repositories:
//!
//! ```text
//! deb [signed-by=/usr/share/keyrings/<origin>.gpg] <url>/<channel>/apt <channel> main
//! ```
//!
//! ```ini
//! [<origin>]
//! baseurl=<url>/<channel>/rpm
//! repo_gpgcheck=1
//! gpgkey=<url>/<key>.asc
//! ```

use std::{
    ffi::OsStr,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::dist::{
    DistDir, DistError, Result,
    config::is_safe_file_name,
    error::IoContext as _,
    inventory::refuse_links,
    util::{create_dir_all, display_command, file_identity, output, run, write_file},
};

/// Environment variable holding the passphrase of the signing key.
pub const GPG_PASSPHRASE_ENV: &str = "GPG_PASSPHRASE";

/// The Debian architectures an apt repository indexes.
const APT_ARCHITECTURES: [&str; 2] = ["amd64", "arm64"];

/// The apt component packages are published in.
const APT_COMPONENT: &str = "main";

/// How to build a repository.
#[derive(Debug, Clone, Default)]
pub struct RepoOptions {
    /// The repository channel (suite), such as `stable`.
    pub channel: String,
    /// Origin and label of the repository.
    pub origin: String,
    /// GPG key id that signs the metadata; unsigned without one.
    pub gpg_key: Option<String>,
}

/// The kind of repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum RepoKind {
    /// An apt repository of `.deb` packages.
    Apt,
    /// A yum/dnf repository of `.rpm` packages.
    Rpm,
}

impl RepoKind {
    /// The repository's directory name inside a channel.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Rpm => "rpm",
        }
    }

    /// The extension of the package files the repository holds.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Apt => "deb",
            Self::Rpm => "rpm",
        }
    }
}

/// Adds the packages of `dists` to the repository at `repo_dir` and
/// regenerates its metadata.
///
/// # Errors
///
/// * [`DistError::Config`] if the channel or origin is unusable
/// * [`DistError::Payload`] if `dists` hold no packages of `kind`, or a
///   package differs from the repository's file of the same name
/// * [`DistError::Spawn`] or [`DistError::Command`] if an indexing or
///   signing tool fails
/// * [`DistError::Io`] if a file operation fails
pub fn update(
    kind: RepoKind,
    dists: &[DistDir],
    repo_dir: &Path,
    options: &RepoOptions,
) -> Result<()> {
    if !is_safe_file_name(&options.channel) {
        return Err(DistError::Config(format!(
            "repository channel `{}` must be a plain name such as `stable`",
            options.channel
        )));
    }
    if options.origin.trim().is_empty() || options.origin.contains('\n') {
        return Err(DistError::Config(
            "the repository origin must be one non-empty line".into(),
        ));
    }
    let packages = packages(dists, kind)?;
    let root = repo_dir.join(&options.channel).join(kind.name());
    refuse_links(&root)?;
    create_dir_all(&root)?;
    match kind {
        RepoKind::Apt => update_apt(&root, &packages, options),
        RepoKind::Rpm => update_rpm(&root, &packages, options),
    }
}

/// The `kind` packages in the artifacts directories of `dists`.
fn packages(dists: &[DistDir], kind: RepoKind) -> Result<Vec<PathBuf>> {
    let mut packages = Vec::new();
    for dist in dists {
        let dir = dist.artifacts();
        if !dir.is_dir() {
            continue;
        }
        let mut found = Vec::new();
        for entry in fs::read_dir(&dir).context(|| format!("reading {}", dir.display()))? {
            let path = entry
                .context(|| format!("reading {}", dir.display()))?
                .path();
            if path.extension() == Some(OsStr::new(kind.extension())) && path.is_file() {
                found.push(path);
            }
        }
        found.sort();
        packages.extend(found);
    }
    if packages.is_empty() {
        return Err(DistError::Payload(format!(
            "no .{} packages in the artifacts of the given dist directories",
            kind.extension()
        )));
    }
    Ok(packages)
}

/// Adds each `(package, pool directory)` pair to the repository and
/// returns how many files were new.
///
/// A package whose file is already published with the same bytes is
/// skipped. Every package is checked before any is copied, so a package
/// that differs from its published file adds nothing.
fn add_to_pool(entries: &[(PathBuf, PathBuf)]) -> Result<usize> {
    let mut pending: Vec<(&Path, PathBuf)> = Vec::new();
    for (package, dir) in entries {
        let name = package
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|name| !name.starts_with('.') && !name.contains(char::is_whitespace))
            .ok_or_else(|| {
                DistError::Payload(format!("{} has no usable file name", package.display()))
            })?;
        let destination = dir.join(name);
        refuse_links(&destination)?;
        let published = if destination.exists() {
            Some(file_identity(&destination)?)
        } else if let Some((other, _)) = pending.iter().find(|(_, d)| *d == destination) {
            Some(file_identity(other)?)
        } else {
            None
        };
        match published {
            None => pending.push((package, destination)),
            Some(identity) if identity == file_identity(package)? => {
                log::info!("{} is already published", destination.display());
            }
            Some(_) => {
                return Err(DistError::Payload(format!(
                    "{} is already published with different contents; published versions are immutable",
                    destination.display()
                )));
            }
        }
    }
    for (package, destination) in &pending {
        copy_new(package, destination)?;
    }
    Ok(pending.len())
}

/// Copies `package` to the new file `destination` through a temporary
/// file, so a partial copy is never published.
fn copy_new(package: &Path, destination: &Path) -> Result<()> {
    let dir = destination.parent().unwrap_or_else(|| Path::new("."));
    create_dir_all(dir)?;
    let temporary = tempfile::Builder::new()
        .prefix(".clippier-repo-")
        .tempfile_in(dir)
        .context(|| format!("creating a temporary file in {}", dir.display()))?;
    fs::copy(package, temporary.path()).context(|| {
        format!(
            "copying {} to {}",
            package.display(),
            temporary.path().display()
        )
    })?;
    temporary
        .persist_noclobber(destination)
        .map_err(|error| DistError::io(format!("adding {}", destination.display()), error.error))?;
    Ok(())
}

/// Whether `name` is a valid Debian package name.
fn is_debian_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+.-".contains(&b))
}

/// The pool directory prefix of a Debian source or binary package name:
/// `libfoo` lives under `libf`, everything else under its first letter.
fn pool_prefix(name: &str) -> &str {
    let length = if name.starts_with("lib") && name.len() > 3 {
        4
    } else {
        1
    };
    name.get(..length).unwrap_or(name)
}

fn update_apt(root: &Path, packages: &[PathBuf], options: &RepoOptions) -> Result<()> {
    let mut entries = Vec::new();
    for package in packages {
        let name = output(
            Command::new("dpkg-deb")
                .arg("--field")
                .arg(package)
                .arg("Package"),
        )?;
        let name = name.trim();
        if !is_debian_name(name) {
            return Err(DistError::Payload(format!(
                "{} has an invalid package name `{name}`",
                package.display()
            )));
        }
        let pool = root
            .join("pool")
            .join(APT_COMPONENT)
            .join(pool_prefix(name))
            .join(name);
        entries.push((package.clone(), pool));
    }
    add_to_pool(&entries)?;

    let dists = root.join("dists").join(&options.channel);
    for arch in APT_ARCHITECTURES {
        let index = output(Command::new("dpkg-scanpackages").current_dir(root).args([
            "--multiversion",
            "--arch",
            arch,
            "pool",
            "/dev/null",
        ]))?;
        let dir = dists.join(APT_COMPONENT).join(format!("binary-{arch}"));
        write_file(&dir.join("Packages"), &index)?;
        write_file(&dir.join("Packages.gz"), gzip(index.as_bytes())?)?;
    }

    let release = dists.join("Release");
    let in_release = dists.join("InRelease");
    let signature = dists.join("Release.gpg");
    for stale in [&release, &in_release, &signature] {
        remove_if_exists(stale)?;
    }
    let field = |name: &str, value: &str| format!("APT::FTPArchive::Release::{name}={value}");
    let text = output(
        Command::new("apt-ftparchive")
            .current_dir(&dists)
            .arg("-o")
            .arg(field("Origin", &options.origin))
            .arg("-o")
            .arg(field("Label", &options.origin))
            .arg("-o")
            .arg(field("Suite", &options.channel))
            .arg("-o")
            .arg(field("Codename", &options.channel))
            .arg("-o")
            .arg(field("Architectures", &APT_ARCHITECTURES.join(" ")))
            .arg("-o")
            .arg(field("Components", APT_COMPONENT))
            .args(["release", "."]),
    )?;
    write_file(&release, text)?;

    if let Some(key) = &options.gpg_key {
        gpg(key, &["--clearsign"], &release, &in_release)?;
        gpg(key, &["--detach-sign", "--armor"], &release, &signature)?;
    }
    Ok(())
}

fn update_rpm(root: &Path, packages: &[PathBuf], options: &RepoOptions) -> Result<()> {
    let pool = root.join("packages");
    let entries: Vec<_> = packages
        .iter()
        .map(|package| (package.clone(), pool.clone()))
        .collect();
    add_to_pool(&entries)?;
    let update = root.join("repodata").join("repomd.xml").is_file();
    let mut command = Command::new("createrepo_c");
    if update {
        command.arg("--update");
    }
    run(command.arg(root))?;

    let repomd = root.join("repodata").join("repomd.xml");
    let signature = root.join("repodata").join("repomd.xml.asc");
    remove_if_exists(&signature)?;
    if let Some(key) = &options.gpg_key {
        gpg(key, &["--detach-sign", "--armor"], &repomd, &signature)?;
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(DistError::io(format!("removing {}", path.display()), error))
        }
        _ => Ok(()),
    }
}

/// gzip-compresses `bytes` reproducibly.
fn gzip(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = flate2::GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), flate2::Compression::best());
    encoder
        .write_all(bytes)
        .context(|| "compressing an index".to_string())?;
    encoder
        .finish()
        .context(|| "compressing an index".to_string())
}

/// Signs `input` into `output` as `key` with the signing `mode` options,
/// passing the passphrase from [`GPG_PASSPHRASE_ENV`] on standard input so
/// it never appears on a command line.
fn gpg(key: &str, mode: &[&str], input: &Path, output: &Path) -> Result<()> {
    let passphrase = std::env::var(GPG_PASSPHRASE_ENV)
        .ok()
        .filter(|passphrase| !passphrase.is_empty());
    let mut command = Command::new("gpg");
    command.args(["--batch", "--yes", "--local-user", key]);
    if passphrase.is_some() {
        command.args(["--pinentry-mode", "loopback", "--passphrase-fd", "0"]);
    }
    command.arg("--output").arg(output).args(mode).arg(input);
    command.stdin(if passphrase.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let display = display_command(&command);
    log::info!("running {display}");
    let spawn_error = |source| DistError::Spawn {
        program: "gpg".to_string(),
        source,
    };
    let mut child = command.spawn().map_err(spawn_error)?;
    if let (Some(passphrase), Some(mut stdin)) = (passphrase, child.stdin.take()) {
        writeln!(stdin, "{passphrase}").context(|| "passing the passphrase to gpg".to_string())?;
    }
    let status = child.wait().map_err(spawn_error)?;
    if status.success() {
        Ok(())
    } else {
        Err(DistError::Command {
            command: display,
            status,
            stderr: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dist_with(root: &Path, name: &str, files: &[(&str, &str)]) -> DistDir {
        let dist = DistDir::new(root.join(name));
        for (file, contents) in files {
            write_file(&dist.artifacts().join(file), contents).unwrap();
        }
        dist
    }

    #[test]
    fn collects_packages_of_one_kind() {
        let root = tempfile::tempdir().unwrap();
        let a = dist_with(
            root.path(),
            "a",
            &[
                ("b_1_amd64.deb", "b"),
                ("a_1_amd64.deb", "a"),
                ("a-1-1.x86_64.rpm", "r"),
            ],
        );
        let empty = DistDir::new(root.path().join("missing"));
        let debs = packages(&[a.clone(), empty.clone()], RepoKind::Apt).unwrap();
        let names: Vec<_> = debs.iter().map(|p| p.file_name().unwrap()).collect();
        assert_eq!(names, ["a_1_amd64.deb", "b_1_amd64.deb"]);
        assert_eq!(packages(&[a], RepoKind::Rpm).unwrap().len(), 1);
        assert!(packages(&[empty], RepoKind::Rpm).is_err());
    }

    #[test]
    fn pool_keeps_published_files_and_refuses_changes() {
        let root = tempfile::tempdir().unwrap();
        let a = dist_with(root.path(), "a", &[("tool_1_amd64.deb", "one")]).artifacts();
        let b = dist_with(root.path(), "b", &[("tool_1_arm64.deb", "arm")]).artifacts();
        let pool = root.path().join("pool/main/t/tool");
        let entry = |dir: &Path, name: &str| (dir.join(name), pool.clone());
        let amd64 = entry(&a, "tool_1_amd64.deb");
        let arm64 = entry(&b, "tool_1_arm64.deb");
        assert_eq!(add_to_pool(std::slice::from_ref(&amd64)).unwrap(), 1);
        assert_eq!(
            fs::read_to_string(pool.join("tool_1_amd64.deb")).unwrap(),
            "one"
        );
        assert_eq!(
            add_to_pool(&[amd64.clone(), amd64.clone()]).unwrap(),
            0,
            "same bytes are skipped"
        );

        fs::write(&amd64.0, "rebuilt").unwrap();
        let error = add_to_pool(&[arm64.clone(), amd64]).unwrap_err();
        assert!(error.to_string().contains("immutable"), "{error}");
        assert_eq!(
            fs::read_to_string(pool.join("tool_1_amd64.deb")).unwrap(),
            "one"
        );
        assert_eq!(
            fs::read_dir(&pool).unwrap().count(),
            1,
            "a conflict adds nothing and leaves no temporary files"
        );

        let twin = dist_with(root.path(), "c", &[("tool_1_arm64.deb", "other")]).artifacts();
        let error = add_to_pool(&[arm64.clone(), entry(&twin, "tool_1_arm64.deb")]).unwrap_err();
        assert!(error.to_string().contains("immutable"), "{error}");
        assert_eq!(add_to_pool(&[arm64]).unwrap(), 1);
    }

    #[test]
    fn debian_names() {
        assert!(is_debian_name("tool"));
        assert!(is_debian_name("libstdc++6"));
        assert!(!is_debian_name("../tool"));
        assert!(!is_debian_name("Tool"));
        assert!(!is_debian_name(""));
    }

    #[test]
    fn pool_prefixes() {
        assert_eq!(pool_prefix("tool"), "t");
        assert_eq!(pool_prefix("libasound2"), "liba");
        assert_eq!(pool_prefix("lib"), "l");
    }

    #[test]
    fn refuses_unusable_channels() {
        let root = tempfile::tempdir().unwrap();
        let options = RepoOptions {
            channel: "../escape".into(),
            origin: "Acme".into(),
            gpg_key: None,
        };
        let error = update(RepoKind::Apt, &[], root.path(), &options).unwrap_err();
        assert!(matches!(error, DistError::Config(_)), "{error}");
    }

    #[test]
    fn gzip_is_reproducible() {
        let first = gzip(b"Package: tool\n").unwrap();
        assert_eq!(first, gzip(b"Package: tool\n").unwrap());
        let mut text = String::new();
        std::io::Read::read_to_string(
            &mut flate2::read::GzDecoder::new(first.as_slice()),
            &mut text,
        )
        .unwrap();
        assert_eq!(text, "Package: tool\n");
    }

    /// Builds real repositories from the packages under
    /// `CLIPPIER_DIST_REPO_DIST` into `CLIPPIER_DIST_REPO_OUT`, signed with
    /// `CLIPPIER_DIST_REPO_KEY` when set. Needs dpkg, apt, `createrepo_c` and
    /// gnupg on `PATH`.
    #[test]
    #[ignore = "needs dpkg, apt-ftparchive, createrepo_c and gpg"]
    fn builds_real_repositories() {
        let dist = DistDir::new(std::env::var_os("CLIPPIER_DIST_REPO_DIST").unwrap());
        let out = PathBuf::from(std::env::var_os("CLIPPIER_DIST_REPO_OUT").unwrap());
        let options = RepoOptions {
            channel: "stable".into(),
            origin: "Acme".into(),
            gpg_key: std::env::var("CLIPPIER_DIST_REPO_KEY").ok(),
        };
        for kind in [RepoKind::Apt, RepoKind::Rpm] {
            update(kind, std::slice::from_ref(&dist), &out, &options).unwrap();
            // Publishing the same packages again changes nothing.
            update(kind, std::slice::from_ref(&dist), &out, &options).unwrap();
        }
    }
}
