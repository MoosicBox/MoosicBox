//! npm packages: one package per platform holding the executables, and a
//! main package whose launchers run the installed platform's executables.
//!
//! The main package lists every platform package as an exact-version
//! optional dependency. npm installs only the ones whose `os`, `cpu` and
//! `libc` match the machine, and the main package's launchers resolve the
//! executable from that package. There is deliberately no fallback to an
//! executable found on `PATH`: a launcher runs the version it was published
//! with, or fails with an error saying which package is missing.
//!
//! Packages are written to `<dist>/npm/<dir>`, where `<dir>` is the package
//! name made filesystem-safe by [`package_dir_name`]: `@acme/tool-linux-x64`
//! becomes `acme__tool-linux-x64`, an unscoped name is kept as it is.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value, json};

use crate::dist::{
    DistDir, DistError, Result,
    error::IoContext as _,
    inventory::{Inventory, refuse_links, verify},
    plan::Release,
    target::{Libc, Target},
    util::{create_dir_all, file_identity, set_mode, write_file},
};

/// The lowest Node.js version the launchers support.
const NODE_ENGINE: &str = ">=18";

/// The directory name of npm package `name` inside the npm directory:
/// `@scope/name` becomes `scope__name`; unscoped names are unchanged.
#[must_use]
pub fn package_dir_name(name: &str) -> String {
    name.strip_prefix('@')
        .map_or_else(|| name.to_string(), |scoped| scoped.replacen('/', "__", 1))
}

/// The environment variable that overrides the executable `bin` runs, such
/// as `TOOL_HELPER_BINARY_PATH` for `tool-helper`.
#[must_use]
pub fn binary_path_env(bin: &str) -> String {
    let mut name: String = bin
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    name.push_str("_BINARY_PATH");
    name
}

/// Fields every package of `release` shares, in npm's conventional order.
fn common_fields(release: &Release, name: &str, description: &str) -> Map<String, Value> {
    let plan = &release.plan;
    let mut fields = Map::new();
    fields.insert("name".into(), json!(name));
    fields.insert("version".into(), json!(plan.version));
    fields.insert("description".into(), json!(description));
    if !plan.license.is_empty() {
        fields.insert("license".into(), json!(plan.license));
    }
    fields.insert(
        "repository".into(),
        json!({
            "type": "git",
            "url": format!("git+{}.git", release.config.repository_url()),
        }),
    );
    fields.insert("homepage".into(), json!(plan.homepage));
    fields
}

fn publish_config() -> Value {
    json!({ "access": "public" })
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|source| DistError::json(path.display().to_string(), source))?;
    text.push('\n');
    write_file(path, text)
}

/// Builds a package directory with `fill` in a temporary sibling of `dir`
/// and then moves it into place, replacing an earlier build.
fn replace_dir(dir: &Path, fill: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    refuse_links(dir)?;
    let parent = dir
        .parent()
        .ok_or_else(|| DistError::Payload(format!("{} has no parent", dir.display())))?;
    create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".clippier-npm-")
        .tempdir_in(parent)
        .context(|| format!("creating a temporary directory in {}", parent.display()))?;
    let package = staging.path().join("package");
    create_dir_all(&package)?;
    fill(&package)?;
    if fs::symlink_metadata(dir).is_ok() {
        fs::remove_dir_all(dir).context(|| format!("removing {}", dir.display()))?;
    }
    fs::rename(&package, dir).context(|| format!("moving into {}", dir.display()))
}

/// Whether payload file `name` is a license notice npm should ship.
fn is_license(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["LICENSE", "LICENCE", "COPYING"]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

/// Verifies the staged payload of `target` and checks it belongs to
/// `release`.
fn verified_stage(release: &Release, dist: &DistDir, target: Target) -> Result<Inventory> {
    let stage = dist.stage(&target);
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
    Ok(inventory)
}

/// Writes the npm platform package of `release` for `target` under the npm
/// directory and returns it.
///
/// The package holds the target's executables (and license notices),
/// copied from the verified staged payload and checked against its
/// inventory. An earlier build of the package is replaced.
///
/// # Errors
///
/// * Any error of [`verify`] on the staged payload
/// * [`DistError::Payload`] if the payload is for another product, version
///   or target, or a copy does not match the inventory
/// * [`DistError::Io`] or [`DistError::Json`] if writing fails
pub fn platform_package(release: &Release, dist: &DistDir, target: &Target) -> Result<PathBuf> {
    let inventory = verified_stage(release, dist, *target)?;
    let stage = dist.stage(target);
    let product = release.product();
    let name = product.npm_platform_package(&release.config, target);
    let dir = dist.npm().join(package_dir_name(&name));

    let members: Vec<_> = inventory
        .executables()
        .chain(
            inventory
                .files()
                .filter(|file| is_license(&file.relative_path)),
        )
        .collect();

    let mut manifest = common_fields(
        release,
        &name,
        &format!(
            "{} ({} binaries)",
            release.plan.description,
            target.npm_platform()
        ),
    );
    manifest.insert("os".into(), json!([target.npm_os()]));
    manifest.insert("cpu".into(), json!([target.npm_cpu()]));
    if let Some(libc) = target.libc() {
        let libc = match libc {
            Libc::Gnu => "glibc",
            Libc::Musl => "musl",
        };
        manifest.insert("libc".into(), json!([libc]));
    }
    manifest.insert(
        "files".into(),
        json!(
            members
                .iter()
                .map(|member| member.relative_path.as_str())
                .collect::<Vec<_>>()
        ),
    );
    manifest.insert("preferUnplugged".into(), json!(true));
    manifest.insert("publishConfig".into(), publish_config());

    replace_dir(&dir, |package| {
        for member in &members {
            let source = stage.join(&member.relative_path);
            let destination = package.join(&member.relative_path);
            fs::copy(&source, &destination)
                .context(|| format!("copying {} to {}", source.display(), destination.display()))?;
            set_mode(&destination, if member.executable { 0o755 } else { 0o644 })?;
            if file_identity(&destination)? != (member.bytes, member.sha256.clone()) {
                return Err(DistError::Payload(format!(
                    "`{}` changed while copying it into {name}",
                    member.relative_path
                )));
            }
        }
        write_json(&package.join("package.json"), &Value::Object(manifest))
    })?;
    Ok(dir)
}

/// Writes the main npm package of `release` under the npm directory, once
/// per name it is published under (see [`crate::dist::ProductConfig::npm_main_names`]),
/// and returns the package directories.
///
/// The package has one launcher per executable (`bin/<bin>.js`), the
/// shared resolver `lib/resolve.js`, the README of the plan if the
/// workspace has it, and every platform package of the release as an
/// optional dependency at exactly the release version. An earlier build of
/// the package is replaced.
///
/// # Errors
///
/// * [`DistError::Io`] or [`DistError::Json`] if reading the README or
///   writing the package fails
pub fn main_packages(release: &Release, dist: &DistDir) -> Result<Vec<PathBuf>> {
    release
        .product()
        .npm_main_names(&release.config)
        .iter()
        .map(|name| main_package(release, dist, name))
        .collect()
}

/// Writes the main npm package of `release` named `name`.
fn main_package(release: &Release, dist: &DistDir, name: &str) -> Result<PathBuf> {
    let plan = &release.plan;
    let product = release.product();
    let dir = dist.npm().join(package_dir_name(name));

    let readme = plan
        .readme
        .as_ref()
        .map(|readme| release.workspace_root.join(readme))
        .filter(|path| path.is_file());

    let mut manifest = common_fields(release, name, &plan.description);
    let mut bins = Map::new();
    for bin in &plan.bins {
        bins.insert(bin.clone(), json!(format!("bin/{bin}.js")));
    }
    manifest.insert("bin".into(), Value::Object(bins));
    let mut files = vec!["bin", "lib"];
    if readme.is_some() {
        files.push("README.md");
    }
    manifest.insert("files".into(), json!(files));
    manifest.insert("engines".into(), json!({ "node": NODE_ENGINE }));
    let mut dependencies = std::collections::BTreeMap::new();
    for target in release.targets() {
        dependencies.insert(
            product.npm_platform_package(&release.config, &target),
            plan.version.clone(),
        );
    }
    manifest.insert("optionalDependencies".into(), json!(dependencies));
    manifest.insert("publishConfig".into(), publish_config());

    let resolver = resolve_js(release, name)?;
    replace_dir(&dir, |package| {
        write_json(&package.join("package.json"), &Value::Object(manifest))?;
        write_file(&package.join("lib").join("resolve.js"), &resolver)?;
        for bin in &plan.bins {
            let path = package.join("bin").join(format!("{bin}.js"));
            write_file(&path, launcher_js(bin)?)?;
            set_mode(&path, 0o755)?;
        }
        if let Some(readme) = &readme {
            let destination = package.join("README.md");
            fs::copy(readme, &destination)
                .context(|| format!("copying {} to {}", readme.display(), destination.display()))?;
            set_mode(&destination, 0o644)?;
        }
        Ok(())
    })?;
    Ok(dir)
}

/// A JavaScript literal of `value`.
fn js(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string_pretty(value)
        .map_err(|source| DistError::json("rendering npm launcher", source))
}

/// The shared resolver of the main package.
fn resolve_js(release: &Release, main_name: &str) -> Result<String> {
    let product = release.product();
    let packages: std::collections::BTreeMap<String, String> = release
        .targets()
        .iter()
        .map(|target| {
            (
                target.npm_platform(),
                product.npm_platform_package(&release.config, target),
            )
        })
        .collect();
    let overrides: std::collections::BTreeMap<&str, String> = release
        .plan
        .bins
        .iter()
        .map(|bin| (bin.as_str(), binary_path_env(bin)))
        .collect();
    Ok(RESOLVE_JS
        .replace("@MAIN_PACKAGE@", &js(&main_name)?)
        .replace("@VERSION@", &js(&release.plan.version)?)
        .replace("@PACKAGES@", &js(&packages)?)
        .replace("@OVERRIDES@", &js(&overrides)?))
}

/// The launcher of executable `bin`.
fn launcher_js(bin: &str) -> Result<String> {
    Ok(LAUNCHER_JS.replace("@BIN@", &js(&bin)?))
}

/// `lib/resolve.js`. Placeholders are JavaScript literals.
const RESOLVE_JS: &str = r#""use strict";
// Generated by `clippier dist`; do not edit.
//
// Finds the executables of this package in the platform package npm
// installed for this machine (one of the optional dependencies).

const { execFileSync } = require("child_process");

const MAIN_PACKAGE = @MAIN_PACKAGE@;
const VERSION = @VERSION@;

// npm platform key (`process.platform-process.arch`, plus `-musl` for musl
// Linux) => the package holding that platform's executables.
const PACKAGES = @PACKAGES@;

// Executable => the environment variable that overrides its path.
const OVERRIDES = @OVERRIDES@;

// Whether this Linux system uses musl rather than glibc.
function isMusl() {
  try {
    const report = process.report && process.report.getReport();
    const header = report && (typeof report === "string" ? JSON.parse(report) : report).header;
    if (header) {
      return !header.glibcVersionRuntime;
    }
  } catch {
    // Fall back to asking the dynamic linker.
  }
  try {
    const output = execFileSync("ldd", ["--version"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    return output.includes("musl");
  } catch (error) {
    // musl's ldd prints its version to stderr and exits with status 1.
    return `${error.stdout || ""}${error.stderr || ""}`.includes("musl");
  }
}

// Platform keys to try, best first. glibc systems fall back to static musl
// builds, which run anywhere; musl systems cannot run glibc builds.
function platformKeys() {
  const key = `${process.platform}-${process.arch}`;
  if (process.platform !== "linux") {
    return [key];
  }
  return isMusl() ? [`${key}-musl`] : [key, `${key}-musl`];
}

// The path of executable `bin` for this machine.
function binaryPath(bin) {
  const variable = OVERRIDES[bin];
  if (variable && process.env[variable]) {
    return process.env[variable];
  }
  const keys = platformKeys();
  const exe = process.platform === "win32" ? `${bin}.exe` : bin;
  const expected = [];
  for (const key of keys) {
    const pkg = PACKAGES[key];
    if (!pkg) {
      continue;
    }
    expected.push(pkg);
    let manifest;
    try {
      manifest = require(`${pkg}/package.json`);
    } catch {
      continue;
    }
    if (manifest.version !== VERSION) {
      throw new Error(
        `${MAIN_PACKAGE} ${VERSION} needs ${pkg}@${VERSION}, but ${manifest.version} is installed. ` +
          `Reinstall ${MAIN_PACKAGE}.`,
      );
    }
    return require.resolve(`${pkg}/${exe}`);
  }
  if (expected.length === 0) {
    throw new Error(
      `${MAIN_PACKAGE} has no prebuilt executables for ${keys[0]}; ` +
        `available: ${Object.keys(PACKAGES).join(", ")}. ` +
        `Set ${variable} to the path of a ${bin} executable to use your own.`,
    );
  }
  throw new Error(
    `${MAIN_PACKAGE} could not find its executables: ${expected.join(" or ")} is not installed. ` +
      "npm skips optional dependencies when installing with --omit=optional or --no-optional " +
      `(yarn: --ignore-optional); reinstall ${MAIN_PACKAGE} without that option. ` +
      `Set ${variable} to the path of a ${bin} executable to use your own.`,
  );
}

module.exports = { binaryPath };
"#;

/// `bin/<bin>.js`. `@BIN@` is a JavaScript literal.
const LAUNCHER_JS: &str = r#"#!/usr/bin/env node
"use strict";
// Generated by `clippier dist`; do not edit.
//
// Runs the executable of this machine's platform package with the given
// arguments, and exits the way it did.

const { spawnSync } = require("child_process");
const { constants } = require("os");
const { binaryPath } = require("../lib/resolve.js");

const BIN = @BIN@;

let binary;
try {
  binary = binaryPath(BIN);
} catch (error) {
  console.error(`${BIN}: ${error.message}`);
  process.exit(1);
}

// Terminal interrupts reach the whole process group: let the child decide
// what to do with them and report how it ended.
const ignore = () => {};
const forwarded = ["SIGINT", "SIGQUIT"].filter((signal) => signal in constants.signals);
for (const signal of forwarded) {
  process.on(signal, ignore);
}

const result = spawnSync(binary, process.argv.slice(2), { stdio: "inherit" });

for (const signal of forwarded) {
  process.off(signal, ignore);
}
if (result.error) {
  console.error(`${BIN}: failed to run ${binary}: ${result.error.message}`);
  process.exit(1);
}
if (result.signal) {
  // End the same way the child did, so callers see the signal.
  process.kill(process.pid, result.signal);
  process.exit(128 + (constants.signals[result.signal] || 0));
}
process.exit(result.status === null ? 1 : result.status);
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::fixtures::{HOST_TARGET, release, stage_all};

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn package_dir_names_are_filesystem_safe() {
        assert_eq!(
            package_dir_name("@acme/tool-linux-x64"),
            "acme__tool-linux-x64"
        );
        assert_eq!(package_dir_name("tool"), "tool");
        assert_eq!(binary_path_env("tool-helper"), "TOOL_HELPER_BINARY_PATH");
    }

    #[test]
    fn platform_packages_hold_the_verified_executables() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        stage_all(&release, &dist);

        let musl: Target = "x86_64-unknown-linux-musl".parse().unwrap();
        let dir = platform_package(&release, &dist, &musl).unwrap();
        assert_eq!(dir, dist.npm().join("acme__tool-linux-x64-musl"));
        let manifest = read_json(&dir.join("package.json"));
        let keys: Vec<_> = manifest.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "name",
                "version",
                "description",
                "license",
                "repository",
                "homepage",
                "os",
                "cpu",
                "libc",
                "files",
                "preferUnplugged",
                "publishConfig"
            ]
        );
        assert_eq!(manifest["name"], "@acme/tool-linux-x64-musl");
        assert_eq!(manifest["version"], "1.2.3");
        assert_eq!(
            manifest["description"],
            "A tool for tests (linux-x64-musl binaries)"
        );
        assert_eq!(
            manifest["repository"]["url"],
            "git+https://github.com/acme/tool.git"
        );
        assert_eq!(manifest["libc"], json!(["musl"]));
        assert_eq!(manifest["files"], json!(["tool", "tool-helper", "LICENSE"]));
        assert_eq!(manifest["publishConfig"]["access"], "public");
        assert!(
            fs::read_to_string(dir.join("tool"))
                .unwrap()
                .contains("x86_64-unknown-linux-musl")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.join("tool")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }

        let windows: Target = "x86_64-pc-windows-msvc".parse().unwrap();
        let dir = platform_package(&release, &dist, &windows).unwrap();
        let manifest = read_json(&dir.join("package.json"));
        assert_eq!(manifest["os"], json!(["win32"]));
        assert!(manifest.get("libc").is_none());
        assert_eq!(
            manifest["files"],
            json!(["tool.exe", "tool-helper.exe", "LICENSE"])
        );

        // Rebuilding replaces the package.
        fs::write(dir.join("stale"), "x").unwrap();
        platform_package(&release, &dist, &windows).unwrap();
        assert!(!dir.join("stale").exists());
    }

    #[test]
    fn platform_packages_refuse_tampered_payloads() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        stage_all(&release, &dist);
        let target: Target = HOST_TARGET.parse().unwrap();
        fs::write(dist.stage(&target).join(target.exe_name("tool")), "evil").unwrap();
        let error = platform_package(&release, &dist, &target).unwrap_err();
        assert!(error.to_string().contains("does not match"), "{error}");
    }

    #[test]
    fn aliases_publish_the_same_launchers_under_more_names() {
        let root = tempfile::tempdir().unwrap();
        let mut release = release(root.path());
        release.config.products[0].npm.name = Some("tool".into());
        release.config.products[0].npm.aliases = vec!["@acme/cli".into()];
        let dist = DistDir::new(root.path().join("dist"));

        let dirs = main_packages(&release, &dist).unwrap();
        assert_eq!(
            dirs,
            [dist.npm().join("tool"), dist.npm().join("acme__cli")]
        );
        let main = read_json(&dirs[0].join("package.json"));
        let alias = read_json(&dirs[1].join("package.json"));
        assert_eq!(alias["name"], "@acme/cli");
        assert_eq!(alias["bin"], main["bin"]);
        assert_eq!(alias["optionalDependencies"], main["optionalDependencies"]);
        let resolver = fs::read_to_string(dirs[1].join("lib/resolve.js")).unwrap();
        assert!(
            resolver.contains(r#"const MAIN_PACKAGE = "@acme/cli";"#),
            "{resolver}"
        );
    }

    #[test]
    fn main_package_depends_on_every_platform() {
        let root = tempfile::tempdir().unwrap();
        let mut release = release(root.path());
        fs::write(root.path().join("README.md"), "# tool\n").unwrap();
        release.plan.readme = Some("README.md".into());
        let dist = DistDir::new(root.path().join("dist"));

        let dir = main_packages(&release, &dist).unwrap().remove(0);
        assert_eq!(dir, dist.npm().join("acme__tool"));
        let manifest = read_json(&dir.join("package.json"));
        assert_eq!(manifest["name"], "@acme/tool");
        assert_eq!(
            manifest["bin"],
            json!({"tool": "bin/tool.js", "tool-helper": "bin/tool-helper.js"})
        );
        assert_eq!(manifest["files"], json!(["bin", "lib", "README.md"]));
        assert_eq!(manifest["engines"]["node"], ">=18");
        let dependencies = manifest["optionalDependencies"].as_object().unwrap();
        assert_eq!(dependencies.len(), 6);
        assert_eq!(dependencies["@acme/tool-darwin-arm64"], "1.2.3");
        assert_eq!(dependencies["@acme/tool-linux-x64-musl"], "1.2.3");
        assert_eq!(
            fs::read_to_string(dir.join("README.md")).unwrap(),
            "# tool\n"
        );

        let resolver = fs::read_to_string(dir.join("lib/resolve.js")).unwrap();
        assert!(resolver.contains(r#""linux-arm64": "@acme/tool-linux-arm64""#));
        assert!(resolver.contains(r#""tool-helper": "TOOL_HELPER_BINARY_PATH""#));
        for placeholder in ["@MAIN_PACKAGE@", "@VERSION@", "@PACKAGES@", "@OVERRIDES@"] {
            assert!(!resolver.contains(placeholder), "{placeholder}");
        }
        let launcher = fs::read_to_string(dir.join("bin/tool-helper.js")).unwrap();
        assert!(launcher.starts_with("#!/usr/bin/env node\n"));
        assert!(launcher.contains(r#"const BIN = "tool-helper";"#));

        // Generated JavaScript parses, when Node.js is available.
        if crate::dist::fixtures::has_program("node") {
            for file in ["lib/resolve.js", "bin/tool.js", "bin/tool-helper.js"] {
                let status = std::process::Command::new("node")
                    .arg("--check")
                    .arg(dir.join(file))
                    .status()
                    .unwrap();
                assert!(status.success(), "node --check {file}");
            }
        } else {
            eprintln!("node is not installed; skipping node --check");
        }
    }

    /// Packs the host's platform package and the main package, installs
    /// them offline into a fresh project and runs the launchers.
    #[cfg(unix)]
    #[test]
    #[ignore = "needs npm"]
    fn npm_install_runs_the_platform_executable() {
        use std::process::Command;

        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        stage_all(&release, &dist);
        let target: Target = HOST_TARGET.parse().unwrap();
        let platform = platform_package(&release, &dist, &target).unwrap();
        let main = main_packages(&release, &dist).unwrap().remove(0);

        let packs = root.path().join("packs");
        fs::create_dir(&packs).unwrap();
        let cache = root.path().join("npm-cache");
        let npm = |dir: &Path| {
            let mut command = Command::new("npm");
            command
                .current_dir(dir)
                .env("npm_config_cache", &cache)
                .env("npm_config_registry", "http://127.0.0.1:9/")
                .env("npm_config_fetch_retries", "0")
                .env("npm_config_audit", "false")
                .env("npm_config_fund", "false")
                .env("npm_config_update_notifier", "false");
            command
        };
        // npm accepts both manifests for publishing.
        for package in [&platform, &main] {
            let output = npm(root.path())
                .args(crate::dist::publish::npm::publish_args(
                    package,
                    &release.plan,
                    true,
                    false,
                ))
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }

        let mut tarballs = Vec::new();
        for package in [&platform, &main] {
            let output = npm(package)
                .args(["pack", "--pack-destination"])
                .arg(&packs)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let name = String::from_utf8(output.stdout).unwrap();
            tarballs.push(packs.join(name.trim().lines().last().unwrap()));
        }

        let project = root.path().join("project");
        fs::create_dir(&project).unwrap();
        fs::write(
            project.join("package.json"),
            r#"{"name":"e2e","private":true}"#,
        )
        .unwrap();
        let output = npm(&project)
            .args(["install", "--offline", "--no-package-lock"])
            .args(tarballs.iter().rev())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");

        let bin_dir = project.join("node_modules/.bin");
        let output = Command::new(bin_dir.join("tool-helper"))
            .arg("ignored")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("tool-helper {target}\n")
        );

        // The exit status of the executable is passed through.
        let failing = project.join("fail.sh");
        fs::write(&failing, "#!/bin/sh\nexit 7\n").unwrap();
        set_mode(&failing, 0o755).unwrap();
        let output = Command::new(bin_dir.join("tool"))
            .env("TOOL_BINARY_PATH", &failing)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(7), "{output:?}");

        // So is the signal that ended it.
        let killed = project.join("killed.sh");
        fs::write(&killed, "#!/bin/sh\nkill -TERM $$\n").unwrap();
        set_mode(&killed, 0o755).unwrap();
        let output = Command::new(bin_dir.join("tool"))
            .env("TOOL_BINARY_PATH", &killed)
            .output()
            .unwrap();
        {
            use std::os::unix::process::ExitStatusExt as _;
            assert_eq!(output.status.signal(), Some(15), "{output:?}");
        }

        // Without the platform package the launcher names what is missing.
        fs::remove_dir_all(
            project.join(format!("node_modules/@acme/tool-{}", target.npm_platform())),
        )
        .unwrap();
        let output = Command::new(bin_dir.join("tool")).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("@acme/tool-{}", target.npm_platform()))
                && stderr.contains("--omit=optional"),
            "{stderr}"
        );
    }
}
