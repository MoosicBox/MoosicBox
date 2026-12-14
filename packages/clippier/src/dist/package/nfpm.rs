//! deb, rpm and apk packages built with nFPM.
//!
//! Each package installs the verified payload of one target:
//!
//! * executables as `/usr/bin/<name>` (mode 0755)
//! * license and extra files as `/usr/share/doc/<id>/<name>`
//! * the payload inventory as `/usr/share/<id>/artifacts.json`
//! * for [`ProductKind::Service`] deb and rpm packages, the systemd unit,
//!   sysusers.d and tmpfiles.d files of [`super::service`] and scripts that
//!   create the service user without enabling the service
//!
//! The nFPM configuration and the generated service files are written to
//! `<dist>/nfpm/<packager>-<target>/`. Every file carries a fixed
//! modification time so the same payload packages to the same bytes.
//!
//! # Signing
//!
//! When the environment variable [`SIGNING_KEY_ENV`] names an armored GPG
//! private key file, deb and rpm packages are signed with it. nFPM reads the
//! key's passphrase from its own environment variables: `NFPM_PASSPHRASE`,
//! or the packager-specific `NFPM_DEB_PASSPHRASE` and `NFPM_RPM_PASSPHRASE`.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use serde::Serialize;

use super::{LinuxPackager, service};
use crate::dist::{
    DistDir, DistError, ProductKind, Result,
    error::IoContext as _,
    inventory::{INVENTORY_FILE, Inventory, verify},
    plan::Release,
    target::{Os, Target},
    util::{create_dir_all, run, write_file},
};

/// Environment variable naming the GPG private key file that signs deb and
/// rpm packages.
pub const SIGNING_KEY_ENV: &str = "CLIPPIER_DIST_SIGNING_KEY_FILE";

/// Subdirectory of a dist directory holding nFPM configurations.
pub const NFPM_DIR: &str = "nfpm";

/// The modification time of every packaged file, matching release archives.
const MTIME: &str = "1980-01-01T00:00:00Z";

/// The configuration file name inside a work directory.
const CONFIG_FILE: &str = "nfpm.yaml";

/// An nFPM configuration file.
#[derive(Debug, Serialize)]
struct NfpmConfig {
    name: String,
    arch: &'static str,
    platform: &'static str,
    version: String,
    version_schema: &'static str,
    section: &'static str,
    priority: &'static str,
    maintainer: String,
    vendor: String,
    homepage: String,
    license: String,
    description: String,
    mtime: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    depends: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    recommends: Vec<String>,
    contents: Vec<Content>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scripts: Option<Scripts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deb: Option<Signed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rpm: Option<Signed>,
}

/// One file installed by the package.
#[derive(Debug, Serialize)]
struct Content {
    src: String,
    dst: String,
    file_info: FileInfo,
}

#[derive(Debug, Serialize)]
struct FileInfo {
    mode: u32,
}

/// Package maintainer scripts.
#[derive(Debug, Serialize)]
struct Scripts {
    postinstall: String,
    postremove: String,
}

/// Packager-specific settings: only the signature is used.
#[derive(Debug, Serialize)]
struct Signed {
    signature: Signature,
}

#[derive(Debug, Serialize)]
struct Signature {
    key_file: String,
}

/// The directory holding the nFPM configuration and generated files of
/// `packager` for `target`.
#[must_use]
pub fn work_dir(dist: &DistDir, target: &Target, packager: LinuxPackager) -> PathBuf {
    dist.root()
        .join(NFPM_DIR)
        .join(format!("{}-{}", packager.name(), target.triple()))
}

/// The architecture name `packager` uses for `target`.
fn arch(target: Target, packager: LinuxPackager) -> Result<&'static str> {
    let arch = match packager {
        LinuxPackager::Deb => target.deb_arch(),
        LinuxPackager::Rpm | LinuxPackager::Apk => target.linux_arch(),
    };
    arch.ok_or_else(|| DistError::UnsupportedTarget(format!("{target} has no Linux packages")))
}

/// The file name of the `packager` package of `release` for `target`.
///
/// Names follow nFPM's conventions: a semantic prerelease (`1.2.3-rc.1`)
/// becomes `1.2.3~rc.1` for deb and rpm, which sorts before `1.2.3`, and
/// `1.2.3_rc.1` for apk.
///
/// # Errors
///
/// * [`DistError::UnsupportedTarget`] if `target` is not a Linux target
pub fn file_name(release: &Release, target: &Target, packager: LinuxPackager) -> Result<String> {
    let id = &release.plan.product;
    let version = &release.plan.version;
    let arch = arch(*target, packager)?;
    Ok(match packager {
        LinuxPackager::Deb => format!("{id}_{}_{arch}.deb", version.replacen('-', "~", 1)),
        LinuxPackager::Rpm => format!("{id}-{}-1.{arch}.rpm", version.replacen('-', "~", 1)),
        LinuxPackager::Apk => format!("{id}_{}_{arch}.apk", version.replacen('-', "_", 1)),
    })
}

/// Makes `path` absolute against the current directory.
fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).context(|| format!("resolving {}", path.display()))
}

/// `path` as a string for the configuration.
fn utf8(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| DistError::Payload(format!("{} is not UTF-8", path.display())))
}

impl Content {
    fn new(src: &Path, dst: String, mode: u32) -> Result<Self> {
        Ok(Self {
            src: utf8(src)?,
            dst,
            file_info: FileInfo { mode },
        })
    }
}

/// Verifies the staged payload of `target` and that it belongs to `release`.
fn verified_stage(
    release: &Release,
    dist: &DistDir,
    target: Target,
) -> Result<(PathBuf, Inventory)> {
    if target.os() != Os::Linux {
        return Err(DistError::UnsupportedTarget(format!(
            "{target} has no Linux packages"
        )));
    }
    let stage = absolute(&dist.stage(&target))?;
    let inventory = verify(&stage)?;
    if inventory.product != release.plan.product
        || inventory.version != release.plan.version
        || inventory.target != target
    {
        return Err(DistError::Payload(format!(
            "{} holds {} {} for {}, not {} {} for {target}",
            stage.display(),
            inventory.product,
            inventory.version,
            inventory.target,
            release.plan.product,
            release.plan.version,
        )));
    }
    Ok((stage, inventory))
}

/// The payload members installed by every package.
fn payload_contents(id: &str, stage: &Path, inventory: &Inventory) -> Result<Vec<Content>> {
    let mut contents = Vec::new();
    for executable in inventory.executables() {
        let name = &executable.relative_path;
        contents.push(Content::new(
            &stage.join(name),
            format!("/usr/bin/{name}"),
            0o755,
        )?);
    }
    for doc in inventory.files() {
        let name = &doc.relative_path;
        contents.push(Content::new(
            &stage.join(name),
            format!("/usr/share/doc/{id}/{name}"),
            0o644,
        )?);
    }
    contents.push(Content::new(
        &stage.join(INVENTORY_FILE),
        format!("/usr/share/{id}/{INVENTORY_FILE}"),
        0o644,
    )?);
    Ok(contents)
}

/// Writes the systemd, sysusers.d and tmpfiles.d files and the maintainer
/// scripts of a service into `work`, adding the files to `contents`.
fn service_files(release: &Release, work: &Path, contents: &mut Vec<Content>) -> Result<Scripts> {
    for (name, text, dst) in [
        (
            "unit.service",
            service::systemd_unit(release),
            service::unit_path(release),
        ),
        (
            "sysusers.conf",
            service::sysusers(release),
            service::sysusers_path(release),
        ),
        (
            "tmpfiles.conf",
            service::tmpfiles(release),
            service::tmpfiles_path(release),
        ),
    ] {
        let path = work.join(name);
        write_file(&path, text)?;
        contents.push(Content::new(&path, dst, 0o644)?);
    }
    let postinstall = work.join("postinstall.sh");
    let postremove = work.join("postremove.sh");
    write_file(&postinstall, service::postinstall_script(release))?;
    write_file(&postremove, service::postremove_script())?;
    Ok(Scripts {
        postinstall: utf8(&postinstall)?,
        postremove: utf8(&postremove)?,
    })
}

/// Writes the nFPM configuration of `release` for `target` and returns its
/// YAML text.
///
/// The configuration and the service files it installs are written to
/// [`work_dir`]; `src` paths point into the verified stage directory. The
/// deb and rpm packages are signed when [`SIGNING_KEY_ENV`] is set.
///
/// # Errors
///
/// * [`DistError::UnsupportedTarget`] if `target` is not a Linux target
/// * Any error of [`verify`] on the staged payload
/// * [`DistError::Payload`] if the payload belongs to another release or a
///   path is not UTF-8
/// * [`DistError::Io`] if a file cannot be written
pub fn config(
    release: &Release,
    dist: &DistDir,
    target: &Target,
    packager: LinuxPackager,
) -> Result<String> {
    let signing_key = std::env::var_os(SIGNING_KEY_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    write_config(release, dist, *target, packager, signing_key.as_deref())
}

fn write_config(
    release: &Release,
    dist: &DistDir,
    target: Target,
    packager: LinuxPackager,
    signing_key: Option<&Path>,
) -> Result<String> {
    let (stage, inventory) = verified_stage(release, dist, target)?;
    let work = absolute(&work_dir(dist, &target, packager))?;
    create_dir_all(&work)?;
    let product = release.product();
    let id = &release.plan.product;

    let mut contents = payload_contents(id, &stage, &inventory)?;
    let scripts = if product.kind == ProductKind::Service && packager != LinuxPackager::Apk {
        Some(service_files(release, &work, &mut contents)?)
    } else {
        None
    };

    let linux = &product.linux;
    let (depends, recommends) = match packager {
        LinuxPackager::Deb => (&linux.deb_depends, linux.deb_recommends.clone()),
        LinuxPackager::Rpm => (&linux.rpm_depends, linux.rpm_recommends.clone()),
        LinuxPackager::Apk => (&linux.apk_depends, Vec::new()),
    };
    let signed = signing_key
        .map(|key| -> Result<Signed> {
            Ok(Signed {
                signature: Signature {
                    key_file: utf8(&absolute(key)?)?,
                },
            })
        })
        .transpose()?;
    let (deb, rpm) = match packager {
        LinuxPackager::Deb => (signed, None),
        LinuxPackager::Rpm => (None, signed),
        LinuxPackager::Apk => (None, None),
    };

    let config = NfpmConfig {
        name: id.clone(),
        arch: arch(target, packager)?,
        platform: "linux",
        version: release.plan.version.clone(),
        version_schema: "semver",
        section: "utils",
        priority: "optional",
        maintainer: release.config.maintainer.clone(),
        vendor: release.config.vendor(),
        homepage: release.plan.homepage.clone(),
        license: release.plan.license.clone(),
        description: release.plan.description.clone(),
        mtime: MTIME,
        depends: depends.clone(),
        recommends,
        contents,
        scripts,
        deb,
        rpm,
    };
    let yaml = serde_yaml::to_string(&config).map_err(|error| {
        DistError::Config(format!("serializing the nFPM configuration: {error}"))
    })?;
    write_file(&work.join(CONFIG_FILE), &yaml)?;
    Ok(yaml)
}

/// Builds the `packager` package of `release` for `target` into the
/// artifacts directory with the `nfpm` program, returning its path.
///
/// The package is named by [`file_name`]; an existing file of that name is
/// replaced.
///
/// # Errors
///
/// * Any error of [`config`]
/// * [`DistError::Spawn`] or [`DistError::Command`] if `nfpm` fails
/// * [`DistError::Io`] if the artifacts directory cannot be created
pub fn package(
    release: &Release,
    dist: &DistDir,
    target: &Target,
    packager: LinuxPackager,
    nfpm: &str,
) -> Result<PathBuf> {
    config(release, dist, target, packager)?;
    let config_path = absolute(&work_dir(dist, target, packager))?.join(CONFIG_FILE);
    let artifacts = absolute(&dist.artifacts())?;
    create_dir_all(&artifacts)?;
    let output = artifacts.join(file_name(release, target, packager)?);
    run(Command::new(nfpm)
        .arg("package")
        .arg("--packager")
        .arg(packager.name())
        .arg("--config")
        .arg(&config_path)
        .arg("--target")
        .arg(&output))?;
    if !output.is_file() {
        return Err(DistError::Payload(format!(
            "nfpm did not write {}",
            output.display()
        )));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::fixtures::{release, stage_all};

    fn target(triple: &str) -> Target {
        triple.parse().unwrap()
    }

    fn setup() -> (tempfile::TempDir, Release, DistDir) {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        stage_all(&release, &dist);
        (root, release, dist)
    }

    #[test]
    fn deb_config_installs_the_payload_and_service() {
        let (root, release, dist) = setup();
        let gnu = target("x86_64-unknown-linux-gnu");
        let yaml = write_config(&release, &dist, gnu, LinuxPackager::Deb, None).unwrap();
        let root = root.path().to_str().unwrap();
        let stage = format!("{root}/dist/stage/x86_64-unknown-linux-gnu");
        let work = format!("{root}/dist/nfpm/deb-x86_64-unknown-linux-gnu");
        assert_eq!(
            yaml.replace(&stage, "<stage>").replace(&work, "<work>"),
            "\
name: tool
arch: amd64
platform: linux
version: 1.2.3
version_schema: semver
section: utils
priority: optional
maintainer: Acme <dev@acme.test>
vendor: Acme
homepage: https://github.com/acme/tool
license: MPL-2.0
description: A tool for tests
mtime: 1980-01-01T00:00:00Z
depends:
- libasound2
contents:
- src: <stage>/tool
  dst: /usr/bin/tool
  file_info:
    mode: 493
- src: <stage>/tool-helper
  dst: /usr/bin/tool-helper
  file_info:
    mode: 493
- src: <stage>/LICENSE
  dst: /usr/share/doc/tool/LICENSE
  file_info:
    mode: 420
- src: <stage>/artifacts.json
  dst: /usr/share/tool/artifacts.json
  file_info:
    mode: 420
- src: <work>/unit.service
  dst: /usr/lib/systemd/system/tool.service
  file_info:
    mode: 420
- src: <work>/sysusers.conf
  dst: /usr/lib/sysusers.d/tool.conf
  file_info:
    mode: 420
- src: <work>/tmpfiles.conf
  dst: /usr/lib/tmpfiles.d/tool.conf
  file_info:
    mode: 420
scripts:
  postinstall: <work>/postinstall.sh
  postremove: <work>/postremove.sh
"
        );
        let work = Path::new(&work);
        assert_eq!(
            std::fs::read_to_string(work.join(CONFIG_FILE)).unwrap(),
            yaml
        );
        assert_eq!(
            std::fs::read_to_string(work.join("unit.service")).unwrap(),
            service::systemd_unit(&release)
        );
    }

    #[test]
    fn apk_config_has_no_service_files() {
        let (_root, release, dist) = setup();
        let musl = target("x86_64-unknown-linux-musl");
        let yaml = write_config(&release, &dist, musl, LinuxPackager::Apk, None).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(value["arch"], "x86_64");
        assert!(value.get("scripts").is_none());
        assert!(value.get("depends").is_none(), "{yaml}");
        let destinations: Vec<_> = value["contents"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|content| content["dst"].as_str().unwrap())
            .collect();
        assert_eq!(
            destinations,
            [
                "/usr/bin/tool",
                "/usr/bin/tool-helper",
                "/usr/share/doc/tool/LICENSE",
                "/usr/share/tool/artifacts.json"
            ]
        );
    }

    #[test]
    fn rpm_config_is_signed_with_the_key() {
        let (root, release, dist) = setup();
        let gnu = target("aarch64-unknown-linux-gnu");
        let key = root.path().join("key.asc");
        let yaml = write_config(&release, &dist, gnu, LinuxPackager::Rpm, Some(&key)).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(value["arch"], "aarch64");
        assert_eq!(value["rpm"]["signature"]["key_file"], key.to_str().unwrap());
        assert!(value.get("deb").is_none());
        assert!(value.get("depends").is_none(), "deb depends are not rpm's");
        let deb = write_config(&release, &dist, gnu, LinuxPackager::Deb, Some(&key)).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&deb).unwrap();
        assert_eq!(value["arch"], "arm64");
        assert_eq!(value["deb"]["signature"]["key_file"], key.to_str().unwrap());
    }

    #[test]
    fn file_names_follow_nfpm_conventions() {
        let root = tempfile::tempdir().unwrap();
        let mut release = release(root.path());
        let gnu = target("x86_64-unknown-linux-gnu");
        assert_eq!(
            file_name(&release, &gnu, LinuxPackager::Deb).unwrap(),
            "tool_1.2.3_amd64.deb"
        );
        release.plan.version = "1.2.3-nightly.20261214.1".into();
        assert_eq!(
            file_name(&release, &gnu, LinuxPackager::Deb).unwrap(),
            "tool_1.2.3~nightly.20261214.1_amd64.deb"
        );
        assert_eq!(
            file_name(&release, &gnu, LinuxPackager::Rpm).unwrap(),
            "tool-1.2.3~nightly.20261214.1-1.x86_64.rpm"
        );
        assert_eq!(
            file_name(&release, &gnu, LinuxPackager::Apk).unwrap(),
            "tool_1.2.3_nightly.20261214.1_x86_64.apk"
        );
        let mac = target("aarch64-apple-darwin");
        assert!(file_name(&release, &mac, LinuxPackager::Deb).is_err());
    }

    #[test]
    fn refuses_foreign_and_tampered_payloads() {
        let (_root, mut release, dist) = setup();
        let mac = target("aarch64-apple-darwin");
        assert!(matches!(
            write_config(&release, &dist, mac, LinuxPackager::Deb, None),
            Err(DistError::UnsupportedTarget(_))
        ));
        let gnu = target("x86_64-unknown-linux-gnu");
        release.plan.version = "9.9.9".into();
        let error = write_config(&release, &dist, gnu, LinuxPackager::Deb, None).unwrap_err();
        assert!(error.to_string().contains("not tool 9.9.9"), "{error}");
        release.plan.version = "1.2.3".into();
        std::fs::write(dist.stage(&gnu).join("tool"), "changed").unwrap();
        assert!(write_config(&release, &dist, gnu, LinuxPackager::Deb, None).is_err());
    }

    /// Builds real packages with nFPM. Run with
    /// `cargo test -p clippier --lib -- --ignored builds_real_packages`; the
    /// `NFPM` variable names the program and `CLIPPIER_DIST_NFPM_OUT` keeps
    /// the dist directory for inspection.
    #[test]
    #[ignore = "needs nfpm"]
    fn builds_real_packages() {
        let (_root, release, mut dist) = setup();
        if let Some(out) = std::env::var_os("CLIPPIER_DIST_NFPM_OUT") {
            dist = DistDir::new(out);
            let _ = std::fs::remove_dir_all(dist.root());
            stage_all(&release, &dist);
        }
        let nfpm = std::env::var("NFPM").unwrap_or_else(|_| "nfpm".into());
        for (triple, packager) in [
            ("x86_64-unknown-linux-gnu", LinuxPackager::Deb),
            ("x86_64-unknown-linux-gnu", LinuxPackager::Rpm),
            ("aarch64-unknown-linux-gnu", LinuxPackager::Deb),
            ("aarch64-unknown-linux-gnu", LinuxPackager::Rpm),
            ("x86_64-unknown-linux-musl", LinuxPackager::Apk),
        ] {
            let path = package(&release, &dist, &target(triple), packager, &nfpm).unwrap();
            assert!(path.is_file(), "{}", path.display());
        }
    }
}
