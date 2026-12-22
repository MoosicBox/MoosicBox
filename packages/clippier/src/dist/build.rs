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

/// The `cargo build` commands for `release` on `target`, one per package.
///
/// The product's own package comes first. They are separate so that no package's features reach another's
/// executables.
#[must_use]
pub fn build_commands(release: &Release, target: &Target, options: &BuildOptions) -> Vec<Command> {
    let plan = &release.plan;
    let own_bins: Vec<&String> = plan
        .bins
        .iter()
        .filter(|bin| {
            !plan
                .other_packages
                .iter()
                .any(|other| other.bins.contains(bin))
        })
        .collect();
    let mut own = build_command(release, *target, options, &plan.package, &own_bins);
    if release.product().no_default_features {
        own.arg("--no-default-features");
    }
    let mut commands = vec![finish(own, &plan.features, options)];
    for other in &plan.other_packages {
        let bins: Vec<&String> = other.bins.iter().collect();
        let command = build_command(release, *target, options, &other.package, &bins);
        commands.push(finish(command, &other.features, options));
    }
    commands
}

fn finish(mut command: Command, features: &[String], options: &BuildOptions) -> Command {
    if !features.is_empty() {
        command.args(["--features", &features.join(",")]);
    }
    command.args(&options.extra_args);
    command
}

fn build_command(
    release: &Release,
    target: Target,
    options: &BuildOptions,
    package: &str,
    bins: &[&String],
) -> Command {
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
        .args(["--package", package]);
    for bin in bins {
        command.args(["--bin", bin]);
    }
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
    for mut command in build_commands(release, target, options) {
        run(&mut command)?;
    }
    Ok(artifact_dir(
        metadata.target_directory.as_std_path(),
        target,
        &options.profile,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::{plan::PlannedPackage, util::display_command};

    #[test]
    fn build_command_selects_package_bins_and_target() {
        let root = tempfile::tempdir().unwrap();
        let release = crate::dist::fixtures::release(root.path());
        let target: Target = "aarch64-unknown-linux-gnu".parse().unwrap();
        let commands = build_commands(&release, &target, &BuildOptions::default());
        assert_eq!(commands.len(), 1);
        assert_eq!(
            display_command(&commands[0]),
            "cargo build --locked --profile release --target aarch64-unknown-linux-gnu \
             --package tool --bin tool --bin tool-helper"
        );
        let zig = build_commands(
            &release,
            &target,
            &BuildOptions {
                cargo: "cargo-zigbuild".into(),
                ..BuildOptions::default()
            },
        );
        assert!(display_command(&zig[0]).starts_with("cargo-zigbuild zigbuild --locked"));
    }

    #[test]
    fn other_packages_build_apart_with_only_their_own_features() {
        let root = tempfile::tempdir().unwrap();
        let mut release = crate::dist::fixtures::release(root.path());
        release.config.products[0].no_default_features = true;
        release.plan.features = vec!["cli".into()];
        release.plan.other_packages = vec![PlannedPackage {
            package: "tool_helper".into(),
            bins: vec!["tool-helper".into()],
            features: vec!["gpu".into()],
        }];
        let target: Target = "x86_64-unknown-linux-gnu".parse().unwrap();
        let options = BuildOptions {
            extra_args: vec!["--verbose".into()],
            ..BuildOptions::default()
        };
        let commands: Vec<String> = build_commands(&release, &target, &options)
            .iter()
            .map(display_command)
            .collect();
        assert_eq!(
            commands,
            [
                "cargo build --locked --profile release --target x86_64-unknown-linux-gnu \
                 --package tool --bin tool --no-default-features --features cli --verbose",
                "cargo build --locked --profile release --target x86_64-unknown-linux-gnu \
                 --package tool_helper --bin tool-helper --features gpu --verbose",
            ]
        );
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
