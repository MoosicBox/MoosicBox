//! Building the app's Rust library for a platform target.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result};

use crate::{files, project::Project};

/// An Android ABI and the Rust target it is.
pub const ANDROID_ABIS: &[(&str, &str)] = &[
    ("arm64-v8a", "aarch64-linux-android"),
    ("armeabi-v7a", "armv7-linux-androideabi"),
    ("x86_64", "x86_64-linux-android"),
    ("x86", "i686-linux-android"),
];

fn cargo_build(project: &Project, target: &str, release: bool, features: &[String]) -> Command {
    let mut command = Command::new("cargo");
    command.current_dir(&project.workspace).args([
        "build",
        "-p",
        &project.package,
        "--target",
        target,
    ]);
    if release {
        command.arg("--release");
    }
    if !features.is_empty() {
        command.args(["--features", &features.join(",")]);
    }
    command
}

fn artifact(project: &Project, target: &str, release: bool, file: &str) -> PathBuf {
    project
        .target
        .join(target)
        .join(if release { "release" } else { "debug" })
        .join(file)
}

/// Builds the app's shared library for each of `abis` with the NDK
/// (`ANDROID_NDK_ROOT`) and puts it in `jni_libs/<abi>/`.
pub fn android(
    project: &Project,
    abis: &[String],
    release: bool,
    features: &[String],
    jni_libs: &Path,
) -> Result<()> {
    let ndk = std::env::var("ANDROID_NDK_ROOT")
        .context("ANDROID_NDK_ROOT is not set: build in an Android environment")?;
    let host = if cfg!(target_os = "macos") {
        "darwin-x86_64"
    } else {
        "linux-x86_64"
    };
    let bin = Path::new(&ndk)
        .join("toolchains/llvm/prebuilt")
        .join(host)
        .join("bin");
    // Only the ABIs asked for: a library left from another build never ships.
    let _ = std::fs::remove_dir_all(jni_libs);
    for abi in abis {
        let (_, triple) = ANDROID_ABIS
            .iter()
            .find(|(name, _)| name == abi)
            .with_context(|| format!("unknown ABI {abi}"))?;
        let underscored = triple.replace('-', "_");
        let clang_triple = if *triple == "armv7-linux-androideabi" {
            "armv7a-linux-androideabi"
        } else {
            triple
        };
        let clang = bin.join(format!("{clang_triple}26-clang"));
        let mut command = cargo_build(project, triple, release, features);
        command
            .env(
                format!("CARGO_TARGET_{}_LINKER", underscored.to_uppercase()),
                &clang,
            )
            .env(format!("CC_{underscored}"), &clang)
            .env(
                format!("CXX_{underscored}"),
                bin.join(format!("{clang_triple}26-clang++")),
            )
            .env(format!("AR_{underscored}"), bin.join("llvm-ar"));
        files::run(&mut command)?;
        let library = format!("lib{}.so", project.library);
        files::write(
            &jni_libs.join(abi).join(&library),
            std::fs::read(artifact(project, triple, release, &library))
                .with_context(|| format!("reading the built {library}"))?,
        )?;
    }
    Ok(())
}

/// Builds the app's static library for iOS (`device`, or the simulator) with
/// Xcode's tools, and returns where it is.
pub fn ios(
    project: &Project,
    device: bool,
    release: bool,
    features: &[String],
    min_version: &str,
) -> Result<PathBuf> {
    let target = if device {
        "aarch64-apple-ios"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64-apple-ios-sim"
    } else {
        "x86_64-apple-ios"
    };
    let mut command = cargo_build(project, target, release, features);
    // Xcode's tools, not a C toolchain an outer shell exported; C code in the
    // library targets the same iOS as the app.
    for variable in [
        "CC",
        "CXX",
        "LD",
        "AR",
        "SDKROOT",
        "NIX_CFLAGS_COMPILE",
        "NIX_LDFLAGS",
    ] {
        command.env_remove(variable);
    }
    command.env("IPHONEOS_DEPLOYMENT_TARGET", min_version);
    files::run(&mut command)?;
    Ok(artifact(
        project,
        target,
        release,
        &format!("lib{}.a", project.library),
    ))
}
