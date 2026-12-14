//! Building one product for one target.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use super::{Result, plan::Release, target::Target, util::run};

/// How to build a product.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    /// The Cargo profile.
    pub profile: String,
    /// The program that runs the build: `cargo`, or a drop-in such as
    /// `cross` or `cargo-zigbuild`.
    pub cargo: String,
    /// Extra arguments passed after the generated ones.
    pub extra_args: Vec<String>,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            profile: "release".to_string(),
            cargo: "cargo".to_string(),
            extra_args: Vec::new(),
        }
    }
}

/// The `cargo build` command for `release` on `target`.
#[must_use]
pub fn build_command(release: &Release, target: &Target, options: &BuildOptions) -> Command {
    let product = release.product();
    let mut command = Command::new(&options.cargo);
    if options.cargo == "cargo-zigbuild" {
        command.arg("zigbuild");
    } else {
        command.arg("build");
    }
    command
        .current_dir(&release.workspace_root)
        .args(["--locked", "--profile", &options.profile])
        .args(["--target", target.triple()])
        .args(["--package", &product.package]);
    for bin in &release.plan.bins {
        command.args(["--bin", bin]);
    }
    if product.no_default_features {
        command.arg("--no-default-features");
    }
    if !release.plan.features.is_empty() {
        command.args(["--features", &release.plan.features.join(",")]);
    }
    command.args(&options.extra_args);
    command
}

/// The directory Cargo writes `profile` outputs of `target` to.
#[must_use]
pub fn artifact_dir(target_dir: &Path, target: &Target, profile: &str) -> PathBuf {
    let profile_dir = match profile {
        "dev" | "test" => "debug",
        "release" | "bench" => "release",
        other => other,
    };
    target_dir.join(target.triple()).join(profile_dir)
}

/// Builds `release` for `target` and returns the directory holding its
/// executables.
///
/// # Errors
///
/// * [`super::DistError::Metadata`] if the target directory cannot be found
/// * [`super::DistError::Command`] if the build fails
pub fn build(release: &Release, target: &Target, options: &BuildOptions) -> Result<PathBuf> {
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(release.workspace_root.join("Cargo.toml"))
        .no_deps()
        .exec()?;
    run(&mut build_command(release, target, options))?;
    Ok(artifact_dir(
        metadata.target_directory.as_std_path(),
        target,
        &options.profile,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::util::display_command;

    #[test]
    fn build_command_selects_package_bins_and_target() {
        let root = tempfile::tempdir().unwrap();
        let release = crate::dist::fixtures::release(root.path());
        let target: Target = "aarch64-unknown-linux-gnu".parse().unwrap();
        let command = build_command(&release, &target, &BuildOptions::default());
        assert_eq!(
            display_command(&command),
            "cargo build --locked --profile release --target aarch64-unknown-linux-gnu \
             --package tool --bin tool --bin tool-helper"
        );
        let zig = build_command(
            &release,
            &target,
            &BuildOptions {
                cargo: "cargo-zigbuild".into(),
                ..BuildOptions::default()
            },
        );
        assert!(display_command(&zig).starts_with("cargo-zigbuild zigbuild --locked"));
    }

    #[test]
    fn artifact_dirs_follow_cargo_profiles() {
        let target: Target = "x86_64-pc-windows-msvc".parse().unwrap();
        assert_eq!(
            artifact_dir(Path::new("t"), &target, "dev"),
            Path::new("t/x86_64-pc-windows-msvc/debug")
        );
        assert_eq!(
            artifact_dir(Path::new("t"), &target, "dist"),
            Path::new("t/x86_64-pc-windows-msvc/dist")
        );
    }
}
