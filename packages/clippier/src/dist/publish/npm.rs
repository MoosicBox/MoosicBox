//! Publishing to npm.
//!
//! Every package directory under `<dist>/npm` is published, platform
//! packages first and the main package last, so the main package never
//! points at platform packages that do not exist yet. A package whose
//! version is already on the registry is skipped.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use super::PublishOptions;
use crate::dist::{
    DistDir, DistError, Result,
    error::IoContext as _,
    plan::{Channel, Release, ReleasePlan},
    util::{output, run},
};

/// The npm program.
const NPM: &str = if cfg!(windows) { "npm.cmd" } else { "npm" };

/// One package directory ready for `npm publish`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpmPackage {
    /// The package directory.
    pub dir: PathBuf,
    /// The package name.
    pub name: String,
    /// The package version.
    pub version: String,
    /// Optional dependencies of the package.
    pub optional_dependencies: BTreeSet<String>,
}

/// Reads the npm packages of `release` from the npm directory, in publish
/// order: platform packages sorted by name, then the main package and its
/// aliases.
///
/// # Errors
///
/// * [`DistError::Io`] or [`DistError::Json`] if a `package.json` cannot be read
/// * [`DistError::Payload`] if a package has another version than the
///   release, the main package is missing, or one of its platform packages is
pub fn packages(release: &Release, dist: &DistDir) -> Result<Vec<NpmPackage>> {
    let npm_dir = dist.npm();
    let mut packages = Vec::new();
    for entry in fs::read_dir(&npm_dir).context(|| format!("reading {}", npm_dir.display()))? {
        let entry = entry.context(|| format!("reading {}", npm_dir.display()))?;
        let dir = entry.path();
        let manifest = dir.join("package.json");
        if !entry
            .file_type()
            .context(|| format!("inspecting {}", dir.display()))?
            .is_dir()
            || !manifest.is_file()
        {
            continue;
        }
        packages.push(read_package(&dir, &manifest)?);
    }

    let main_names = release.product().npm_main_names(&release.config);
    for package in &packages {
        if package.version != release.plan.version {
            return Err(DistError::Payload(format!(
                "{} is {} {}, not version {}; rebuild the npm packages",
                package.dir.display(),
                package.name,
                package.version,
                release.plan.version
            )));
        }
    }
    let (mut ordered, mut mains): (Vec<_>, Vec<_>) = packages
        .into_iter()
        .partition(|package| !main_names.contains(&package.name));
    for name in &main_names {
        if !mains.iter().any(|main| &main.name == name) {
            return Err(DistError::Payload(format!(
                "the main npm package {name} is missing from {}",
                npm_dir.display()
            )));
        }
    }
    let local: BTreeSet<&str> = ordered
        .iter()
        .map(|package| package.name.as_str())
        .collect();
    for main in &mains {
        if let Some(missing) = main
            .optional_dependencies
            .iter()
            .find(|dependency| !local.contains(dependency.as_str()))
        {
            return Err(DistError::Payload(format!(
                "{} depends on {missing}, which is not in {}; package every target first",
                main.name,
                npm_dir.display()
            )));
        }
    }
    ordered.sort_by(|a, b| a.name.cmp(&b.name));
    mains.sort_by_key(|main| main_names.iter().position(|name| *name == main.name));
    ordered.extend(mains);
    Ok(ordered)
}

fn read_package(dir: &Path, manifest: &Path) -> Result<NpmPackage> {
    let text =
        fs::read_to_string(manifest).context(|| format!("reading {}", manifest.display()))?;
    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|source| DistError::json(manifest.display().to_string(), source))?;
    let field = |key: &str| {
        json[key]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| DistError::Payload(format!("{} has no `{key}`", manifest.display())))
    };
    Ok(NpmPackage {
        dir: dir.to_path_buf(),
        name: field("name")?,
        version: field("version")?,
        optional_dependencies: json["optionalDependencies"]
            .as_object()
            .map_or_else(BTreeSet::new, |dependencies| {
                dependencies.keys().cloned().collect()
            }),
    })
}

/// The dist-tag a release of `plan` is published under, if not `latest`.
#[must_use]
pub const fn dist_tag(plan: &ReleasePlan) -> Option<&'static str> {
    match plan.channel {
        Channel::Nightly => Some("nightly"),
        Channel::Stable if plan.prerelease => Some("next"),
        Channel::Stable => None,
    }
}

/// The arguments of `npm` that publish the package in `dir`.
///
/// `provenance` adds `--provenance`, which needs the OIDC token of a
/// GitHub Actions job.
#[must_use]
pub fn publish_args(
    dir: &Path,
    plan: &ReleasePlan,
    dry_run: bool,
    provenance: bool,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "publish".into(),
        dir.into(),
        "--access".into(),
        "public".into(),
    ];
    if let Some(tag) = dist_tag(plan) {
        args.push("--tag".into());
        args.push(tag.into());
    }
    if provenance {
        args.push("--provenance".into());
    }
    if dry_run {
        args.push("--dry-run".into());
    }
    args
}

/// Whether `name@version` is already on the registry.
///
/// # Errors
///
/// * [`DistError::Spawn`] if npm cannot be run
/// * [`DistError::Command`] if npm fails for another reason than the
///   package or version not existing
pub fn is_published(name: &str, version: &str) -> Result<bool> {
    let result = output(
        Command::new(NPM)
            .arg("view")
            .arg(format!("{name}@{version}"))
            .arg("version"),
    );
    match result {
        // An existing package without that version prints nothing.
        Ok(stdout) => Ok(stdout.trim() == version),
        Err(DistError::Command { stderr, .. }) if stderr.contains("E404") => Ok(false),
        Err(error) => Err(error),
    }
}

/// Publishes the npm packages of `release`: platform packages first, the
/// main package last, skipping versions already on the registry.
///
/// Packages are published with public access, under the `nightly` dist-tag
/// for the nightly channel or `next` for prereleases, and with provenance
/// when running in GitHub Actions.
///
/// # Errors
///
/// * Any error of [`packages`] or [`is_published`]
/// * [`DistError::Command`] if `npm publish` fails
pub fn publish(release: &Release, dist: &DistDir, options: PublishOptions) -> Result<()> {
    let provenance = std::env::var("GITHUB_ACTIONS").is_ok_and(|value| value == "true");
    for package in packages(release, dist)? {
        if is_published(&package.name, &package.version)? {
            log::info!(
                "{}@{} is already published; skipping",
                package.name,
                package.version
            );
            continue;
        }
        run(Command::new(NPM).args(publish_args(
            &package.dir,
            &release.plan,
            options.dry_run,
            provenance,
        )))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::{
        fixtures::{release, stage_all},
        package::npm::{main_packages, platform_package},
    };

    fn strings(args: &[OsString]) -> Vec<&str> {
        args.iter().map(|arg| arg.to_str().unwrap()).collect()
    }

    #[test]
    fn publish_arguments_follow_the_channel() {
        let root = tempfile::tempdir().unwrap();
        let mut plan = release(root.path()).plan;
        let dir = Path::new("dist/npm/tool");
        assert_eq!(
            strings(&publish_args(dir, &plan, false, false)),
            ["publish", "dist/npm/tool", "--access", "public"]
        );

        plan.prerelease = true;
        assert_eq!(
            strings(&publish_args(dir, &plan, true, true)),
            [
                "publish",
                "dist/npm/tool",
                "--access",
                "public",
                "--tag",
                "next",
                "--provenance",
                "--dry-run"
            ]
        );

        plan.channel = Channel::Nightly;
        assert_eq!(dist_tag(&plan), Some("nightly"));
    }

    #[test]
    fn packages_are_ordered_platforms_first() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        stage_all(&release, &dist);
        main_packages(&release, &dist).unwrap();
        let mut targets = release.targets();
        let last = targets.pop().unwrap();
        for target in &targets {
            platform_package(&release, &dist, target).unwrap();
        }

        let error = packages(&release, &dist).unwrap_err().to_string();
        assert!(
            error.contains(
                &release
                    .product()
                    .npm_platform_package(&release.config, &last)
            ),
            "{error}"
        );

        platform_package(&release, &dist, &last).unwrap();
        let names: Vec<_> = packages(&release, &dist)
            .unwrap()
            .into_iter()
            .map(|package| package.name)
            .collect();
        assert_eq!(
            names,
            [
                "@acme/tool-darwin-arm64",
                "@acme/tool-darwin-x64",
                "@acme/tool-linux-arm64",
                "@acme/tool-linux-x64",
                "@acme/tool-linux-x64-musl",
                "@acme/tool-win32-x64",
                "@acme/tool"
            ]
        );
    }

    #[test]
    #[ignore = "needs npm and the public registry"]
    fn published_versions_are_detected_on_the_registry() {
        assert!(is_published("left-pad", "1.3.0").unwrap());
        assert!(!is_published("left-pad", "99.0.0").unwrap());
        assert!(!is_published("@clippier-dist-test/no-such-package", "1.0.0").unwrap());
    }

    #[test]
    fn packages_of_another_version_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let mut release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        main_packages(&release, &dist).unwrap();
        release.plan.version = "1.2.4".into();
        let error = packages(&release, &dist).unwrap_err().to_string();
        assert!(error.contains("not version 1.2.4"), "{error}");
    }
}
