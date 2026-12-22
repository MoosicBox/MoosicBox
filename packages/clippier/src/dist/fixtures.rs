//! Test fixtures shared by the dist modules: a configured release of a
//! fake two-executable product and fake build outputs.

use std::{fs, path::Path};

use crate::dist::{
    DistConfig, DistDir,
    inventory::stage,
    plan::{Channel, PlannedTarget, Release, ReleasePlan},
    target::Target,
    util::set_mode,
};

pub const HOST_TARGET: &str = if cfg!(windows) {
    "x86_64-pc-windows-msvc"
} else if cfg!(target_os = "macos") {
    "aarch64-apple-darwin"
} else {
    "x86_64-unknown-linux-gnu"
};

/// A release of product `tool` (bins `tool` and `tool-helper`) rooted
/// at `root`, with a LICENSE file.
pub fn release(root: &Path) -> Release {
    fs::write(root.join("LICENSE"), "license text\n").unwrap();
    let config = DistConfig::parse(
            r#"
[dist]
repository = "acme/tool"
maintainer = "Acme <dev@acme.test>"
license-files = ["LICENSE"]

[dist.npm]
scope = "@acme"

[dist.homebrew]
tap = "acme/homebrew-tap"

[dist.scoop]
bucket = "acme/scoop-bucket"

[dist.winget]
publisher = "Acme"

[[dist.products]]
id = "tool"
package = "tool"
bins = ["tool", "tool-helper"]
kind = "service"
formats = ["archive", "deb", "rpm", "apk", "npm", "homebrew", "scoop", "winget", "aur", "nix", "oci", "binstall", "installer"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-musl", "aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc"]

[dist.products.linux]
deb-depends = ["libasound2"]

[dist.products.service]
args = ["--port", "8001"]
environment = { TOOL_DATA = "{state_dir}" }
"#,
            Path::new("clippier.toml"),
        )
        .unwrap();
    let targets = config.products[0].targets(&config).to_vec();
    Release {
        workspace_root: root.to_path_buf(),
        plan: ReleasePlan {
            product: "tool".into(),
            package: "tool".into(),
            bins: vec!["tool".into(), "tool-helper".into()],
            features: Vec::new(),
            other_packages: Vec::new(),
            version: "1.2.3".into(),
            tag: "tool-v1.2.3".into(),
            channel: Channel::Stable,
            prerelease: false,
            description: "A tool for tests".into(),
            license: "MPL-2.0".into(),
            homepage: "https://github.com/acme/tool".into(),
            readme: None,
            formats: config.products[0]
                .formats
                .iter()
                .map(|f| crate::dist::config::format_name(*f).to_string())
                .collect(),
            targets: targets
                .iter()
                .map(|target| PlannedTarget {
                    target: *target,
                    runner: target.runner().into(),
                    archive: crate::dist::plan::archive_name("tool", "1.2.3", target),
                })
                .collect(),
        },
        config,
    }
}

/// Writes fake build outputs for `target` into `dir`.
pub fn build_outputs(dir: &Path, target: Target) {
    fs::create_dir_all(dir).unwrap();
    for bin in ["tool", "tool-helper"] {
        let path = dir.join(target.exe_name(bin));
        fs::write(&path, format!("#!/bin/sh\necho {bin} {target}\n")).unwrap();
        set_mode(&path, 0o755).unwrap();
    }
}

/// Whether `program` can be run (it answers `--version`).
pub fn has_program(program: &str) -> bool {
    std::process::Command::new(program)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Stages every target of `release` under `<root>/dist/stage`.
pub fn stage_all(release: &Release, dist: &DistDir) {
    for target in release.targets() {
        let build = release.workspace_root.join("build").join(target.triple());
        build_outputs(&build, target);
        stage(release, &target, &build, &dist.stage(&target)).unwrap();
    }
}

/// A release of `tool` with every target staged and archived, and
/// `SHA256SUMS` written, as the manifest renderers expect.
pub fn archived(root: &Path) -> (Release, DistDir) {
    let release = release(root);
    let dist = DistDir::new(root.join("dist"));
    stage_all(&release, &dist);
    for target in release.targets() {
        crate::dist::archive::write_archive(&dist.stage(&target), &dist.artifacts()).unwrap();
    }
    crate::dist::archive::write_checksums(&dist.artifacts()).unwrap();
    (release, dist)
}
