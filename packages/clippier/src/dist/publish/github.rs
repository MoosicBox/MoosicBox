//! Publishing to GitHub Releases with the `gh` CLI.
//!
//! The release of the plan's tag gets every file of the artifacts
//! directory. A missing release is created (with generated notes, marked as
//! a prerelease for prerelease versions); an existing one only gets the
//! assets it lacks. An existing asset whose size or digest differs from
//! the local file is an error: published assets are never replaced.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::Deserialize;

use super::PublishOptions;
use crate::dist::{
    CHECKSUMS_FILE, DistDir, DistError, Result,
    error::IoContext as _,
    plan::Release,
    util::{display_command, file_identity, output, run},
};

/// An asset of an existing release, as the GitHub API reports it.
#[derive(Debug, Deserialize)]
struct RemoteAsset {
    name: String,
    size: u64,
    /// `sha256:<hex>`, reported for assets uploaded since mid 2025.
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RemoteRelease {
    #[serde(default)]
    assets: Vec<RemoteAsset>,
}

/// A local release asset.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalAsset {
    path: PathBuf,
    size: u64,
    sha256: String,
}

/// What publishing a release has to do.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    /// Create the release with these assets.
    Create(Vec<PathBuf>),
    /// Upload the assets the existing release lacks.
    Upload(Vec<PathBuf>),
    /// The release already has every asset.
    Nothing,
}

/// The release assets in `dir`, by file name.
fn local_assets(dir: &Path) -> Result<BTreeMap<String, LocalAsset>> {
    if !dir.join(CHECKSUMS_FILE).is_file() {
        return Err(DistError::Payload(format!(
            "{} has no {CHECKSUMS_FILE}; run `clippier dist package --format checksums` first",
            dir.display()
        )));
    }
    let mut assets = BTreeMap::new();
    for entry in fs::read_dir(dir).context(|| format!("reading {}", dir.display()))? {
        let entry = entry.context(|| format!("reading {}", dir.display()))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().into_string().map_err(|name| {
            DistError::Payload(format!("non-UTF-8 asset {}", name.to_string_lossy()))
        })?;
        let (size, sha256) = file_identity(&path)?;
        assets.insert(name, LocalAsset { path, size, sha256 });
    }
    Ok(assets)
}

/// Decides what to do given the local assets and the existing release.
fn action(local: &BTreeMap<String, LocalAsset>, remote: Option<&RemoteRelease>) -> Result<Action> {
    let Some(remote) = remote else {
        return Ok(Action::Create(
            local.values().map(|asset| asset.path.clone()).collect(),
        ));
    };
    let mut missing = Vec::new();
    for (name, asset) in local {
        match remote.assets.iter().find(|remote| &remote.name == name) {
            None => missing.push(asset.path.clone()),
            Some(existing) => {
                let digest_differs = existing
                    .digest
                    .as_deref()
                    .and_then(|digest| digest.strip_prefix("sha256:"))
                    .is_some_and(|digest| !digest.eq_ignore_ascii_case(&asset.sha256));
                if existing.size != asset.size || digest_differs {
                    return Err(DistError::Payload(format!(
                        "the published asset `{name}` differs from {}; published assets are never replaced",
                        asset.path.display()
                    )));
                }
            }
        }
    }
    Ok(if missing.is_empty() {
        Action::Nothing
    } else {
        Action::Upload(missing)
    })
}

/// Reads the release of `tag`, or `None` if it does not exist.
fn remote_release(repository: &str, tag: &str) -> Result<Option<RemoteRelease>> {
    let mut command = Command::new("gh");
    command.args(["api", &format!("repos/{repository}/releases/tags/{tag}")]);
    match output(&mut command) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|source| DistError::json(format!("the release {tag}"), source)),
        Err(DistError::Command { stderr, .. }) if stderr.contains("HTTP 404") => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether `repository` has the tag `tag`.
fn tag_exists(repository: &str, tag: &str) -> Result<bool> {
    let mut command = Command::new("gh");
    command.args(["api", &format!("repos/{repository}/git/ref/tags/{tag}")]);
    match output(&mut command) {
        Ok(_) => Ok(true),
        Err(DistError::Command { stderr, .. }) if stderr.contains("HTTP 404") => Ok(false),
        Err(error) => Err(error),
    }
}

/// The `gh release create` command of `release` with `assets`. `target` is
/// the commit a missing tag is created at.
///
/// Leave `target` out when the tag exists: GitHub ignores it then, yet still
/// refuses it (HTTP 403) from a workflow's own token once the default branch's
/// workflow files differ from that commit's.
fn create_command(release: &Release, assets: &[PathBuf], target: Option<&str>) -> Command {
    let plan = &release.plan;
    let mut command = Command::new("gh");
    command
        .args(["release", "create", &plan.tag])
        .args(["--repo", &release.config.repository])
        .args(["--title", &format!("{} {}", plan.product, plan.version)])
        .arg("--generate-notes");
    if plan.prerelease {
        command.arg("--prerelease");
    }
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    command.args(assets);
    command
}

/// The `gh release upload` command adding `assets` to the release.
fn upload_command(release: &Release, assets: &[PathBuf]) -> Command {
    let mut command = Command::new("gh");
    command
        .args(["release", "upload", &release.plan.tag])
        .args(["--repo", &release.config.repository])
        .args(assets);
    command
}

/// Publishes the release assets of `dist` to the GitHub release of the
/// plan's tag.
///
/// # Errors
///
/// * [`DistError::Payload`] if the artifacts lack `SHA256SUMS` or a
///   published asset differs from the local one
/// * [`DistError::Command`] or [`DistError::Spawn`] if `gh` fails
pub fn publish(release: &Release, dist: &DistDir, options: PublishOptions) -> Result<()> {
    let local = local_assets(&dist.artifacts())?;
    let remote = remote_release(&release.config.repository, &release.plan.tag)?;
    let mut command = match action(&local, remote.as_ref())? {
        Action::Nothing => {
            println!(
                "GitHub release {} already has all {} assets",
                release.plan.tag,
                local.len()
            );
            return Ok(());
        }
        Action::Create(assets) => {
            // Creates a nightly tag at the built commit, not the branch head.
            let target = match std::env::var("GITHUB_SHA") {
                Ok(sha) if !tag_exists(&release.config.repository, &release.plan.tag)? => Some(sha),
                _ => None,
            };
            create_command(release, &assets, target.as_deref())
        }
        Action::Upload(assets) => upload_command(release, &assets),
    };
    if options.dry_run {
        println!("would run: {}", display_command(&command));
        Ok(())
    } else {
        run(&mut command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(name: &str, size: u64, sha256: &str) -> (String, LocalAsset) {
        (
            name.to_string(),
            LocalAsset {
                path: PathBuf::from(name),
                size,
                sha256: sha256.to_string(),
            },
        )
    }

    fn remote(assets: &[(&str, u64, Option<&str>)]) -> RemoteRelease {
        RemoteRelease {
            assets: assets
                .iter()
                .map(|(name, size, digest)| RemoteAsset {
                    name: (*name).to_string(),
                    size: *size,
                    digest: digest.map(str::to_string),
                })
                .collect(),
        }
    }

    #[test]
    fn creates_missing_releases_and_uploads_missing_assets() {
        let assets: BTreeMap<_, _> = [local("a.tar.gz", 3, "aa"), local("SHA256SUMS", 5, "bb")]
            .into_iter()
            .collect();
        assert_eq!(
            action(&assets, None).unwrap(),
            Action::Create(vec![PathBuf::from("SHA256SUMS"), PathBuf::from("a.tar.gz")])
        );
        let partial = remote(&[("SHA256SUMS", 5, Some("sha256:BB"))]);
        assert_eq!(
            action(&assets, Some(&partial)).unwrap(),
            Action::Upload(vec![PathBuf::from("a.tar.gz")])
        );
        let complete = remote(&[("SHA256SUMS", 5, None), ("a.tar.gz", 3, Some("sha256:aa"))]);
        assert_eq!(action(&assets, Some(&complete)).unwrap(), Action::Nothing);
    }

    #[test]
    fn refuses_to_replace_different_assets() {
        let assets: BTreeMap<_, _> = std::iter::once(local("a.tar.gz", 3, "aa")).collect();
        for differing in [
            remote(&[("a.tar.gz", 4, None)]),
            remote(&[("a.tar.gz", 3, Some("sha256:ff"))]),
        ] {
            let error = action(&assets, Some(&differing)).unwrap_err();
            assert!(error.to_string().contains("never replaced"), "{error}");
        }
    }

    #[test]
    fn commands_name_the_tag_repository_and_prerelease() {
        let root = tempfile::tempdir().unwrap();
        let mut release = crate::dist::fixtures::release(root.path());
        release.plan.prerelease = true;
        let assets = [PathBuf::from("x.zip")];
        assert_eq!(
            display_command(&create_command(&release, &assets, None)),
            "gh release create tool-v1.2.3 --repo acme/tool --title 'tool 1.2.3' \
             --generate-notes --prerelease x.zip"
        );
        assert_eq!(
            display_command(&create_command(&release, &assets, Some("abc123"))),
            "gh release create tool-v1.2.3 --repo acme/tool --title 'tool 1.2.3' \
             --generate-notes --prerelease --target abc123 x.zip"
        );
        assert_eq!(
            display_command(&upload_command(&release, &[PathBuf::from("y.deb")])),
            "gh release upload tool-v1.2.3 --repo acme/tool y.deb"
        );
    }

    #[test]
    fn local_assets_require_checksums() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.tar.gz"), "abc").unwrap();
        assert!(local_assets(dir.path()).is_err());
        crate::dist::archive::write_checksums(dir.path()).unwrap();
        let assets = local_assets(dir.path()).unwrap();
        assert_eq!(assets.len(), 2);
        assert_eq!(assets["a.tar.gz"].size, 3);
    }
}
