//! Partial-checkout behavior belongs to Machete, not to analyzed package conventions.
#![cfg(feature = "machete-verify")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
fn run(root: &Path, source_only: bool) -> (std::process::Output, Value) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_clippier"));
    command.env("CLIPPIER_MACHETE_CACHE", "temporary");
    command
        .current_dir(root)
        .args(["machete", "--output", "json", "--no-progress"]);
    if source_only {
        command.arg("--static-only");
    }
    let output = command.output().unwrap();
    let value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    (output, value)
}

#[test]
fn unavailable_member_preserves_independent_source_report_without_fabricating_metadata() {
    let root = tempfile::tempdir().unwrap();
    let manifest = "[workspace]\nmembers=['healthy','vendor/missing crate']\nresolver='2'\n";
    write(root.path(), "Cargo.toml", manifest);
    write(
        root.path(),
        ".gitmodules",
        "[submodule \"arbitrary name\"]\npath = vendor/missing crate\nurl = https://invalid.example/never-fetch\n",
    );
    write(
        root.path(),
        "healthy/Cargo.toml",
        "[package]\nname='healthy'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(root.path(), "healthy/src/lib.rs", "pub fn healthy() {}\n");
    for source_only in [true, false] {
        let (output, report) = run(root.path(), source_only);
        assert_eq!(output.status.code(), Some(2), "{report}");
        assert!(report["report"].is_object(), "{report}");
        assert_eq!(report["report"]["complete"], false);
        assert_eq!(
            report["report"]["source_availability"]["entries"][0]["content"],
            "ABSENT"
        );
        assert!(
            report["report"]["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d
                    .as_str()
                    .unwrap()
                    .contains("Source unavailable: workspace member"))
        );
    }
    assert_eq!(
        fs::read_to_string(root.path().join("Cargo.toml")).unwrap(),
        manifest
    );
    assert!(!root.path().join("Cargo.lock").exists());
    assert!(!root.path().join("vendor/missing crate").exists());
}

#[test]
fn missing_native_source_does_not_erase_independent_units_or_require_consumer_changes() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[workspace]\nmembers=['native','healthy']\nresolver='2'\n",
    );
    write(
        root.path(),
        ".gitmodules",
        "[submodule \"arbitrary native inputs\"]\npath = vendor/native source\nurl = https://invalid.example/never-fetch\n",
    );
    for package in ["healthy", "native"] {
        write(
            root.path(),
            &format!("{package}/Cargo.toml"),
            &format!("[package]\nname='{package}'\nversion='0.1.0'\nedition='2021'\n"),
        );
        write(
            root.path(),
            &format!("{package}/src/lib.rs"),
            "pub fn value() {}\n",
        );
    }
    let build = r#"fn main() {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("vendor/native source");
        if !source.join("CMakeLists.txt").exists() {
            eprintln!("CMake Error: The source directory \"{}\" does not appear to contain CMakeLists.txt.", source.display());
            panic!("required native input unavailable");
        }
    }"#;
    write(root.path(), "native/build.rs", build);
    let (output, value) = run(root.path(), false);
    assert_eq!(output.status.code(), Some(2), "{value}");
    let capture = &value["report"]["compiler"]["capture"];
    assert!(
        capture["units"]
            .as_array()
            .unwrap()
            .iter()
            .any(|unit| unit["scope"]["package"] == "healthy")
    );
    let blockers = capture["blockers"].as_array().unwrap();
    assert!(
        blockers
            .iter()
            .any(|blocker| blocker["code"] == "SOURCE_UNAVAILABLE"
                && blocker["unavailable_inputs"][0]["source_path"] == "vendor/native source"),
        "{blockers:?}"
    );
    assert!(!root.path().join("vendor/native source").exists());
    assert!(!root.path().join("Cargo.lock").exists());
    assert_eq!(
        fs::read_to_string(root.path().join("native/build.rs")).unwrap(),
        build
    );
    write(
        root.path(),
        "vendor/native source/CMakeLists.txt",
        "# local fixture, no native build required\n",
    );
    let (_, value) = run(root.path(), false);
    assert_eq!(
        value["report"]["compiler"]["capture"]["complete"], true,
        "{value}"
    );
    assert_eq!(
        value["report"]["source_availability"]["entries"][0]["content"],
        "POPULATED"
    );
}

/// Regression: a workspace member (and a member path-depending on it) whose
/// manifest lives in a submodule that is not checked out must not cost the rest
/// of the workspace its compiler evidence. The lockfile predates the partial
/// checkout, as in a clone made without `--recurse-submodules`.
#[test]
fn unavailable_member_manifests_leave_the_rest_of_the_workspace_compiler_checked() {
    let root = tempfile::tempdir().unwrap();
    let manifest = "[workspace]\nmembers=['healthy','helper','crates/*','vendor/missing crate']\nresolver='2'\n\
                    [workspace.dependencies]\nhelper={path='helper'}\nmissing={path='vendor/missing crate'}\n";
    write(root.path(), "Cargo.toml", manifest);
    write(
        root.path(),
        ".gitmodules",
        "[submodule \"arbitrary name\"]\npath = vendor/missing crate\nurl = https://invalid.example/never-fetch\n",
    );
    let package = |directory: &str, name: &str, dependencies: &str, source: &str| {
        write(
            root.path(),
            &format!("{directory}/Cargo.toml"),
            &format!(
                "[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n[dependencies]\n{dependencies}"
            ),
        );
        write(root.path(), &format!("{directory}/src/lib.rs"), source);
    };
    package(
        "healthy",
        "healthy",
        "helper={workspace=true}\n",
        "pub fn healthy() {}\n",
    );
    package("helper", "helper", "", "pub fn helper() {}\n");
    package(
        "crates/consumer",
        "consumer",
        "missing={workspace=true}\n",
        "pub fn consume() { missing::value(); }\n",
    );
    package("vendor/missing crate", "missing", "", "pub fn value() {}\n");
    let generated = Command::new("cargo")
        .current_dir(root.path())
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(generated.status.success(), "{generated:?}");
    fs::remove_dir_all(root.path().join("vendor/missing crate")).unwrap();
    let lockfile = fs::read_to_string(root.path().join("Cargo.lock")).unwrap();

    let (output, value) = run(root.path(), false);
    assert_eq!(output.status.code(), Some(2), "{value}");
    let report = &value["report"];
    let capture = &report["compiler"]["capture"];
    let reductions = capture["scope_reductions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|reduction| reduction["path"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        reductions,
        ["crates/consumer", "vendor/missing crate"],
        "{value}"
    );
    // `healthy` declares dependencies, so the reduced workspace compiles it.
    assert!(
        capture["units"]
            .as_array()
            .unwrap()
            .iter()
            .any(|unit| unit["scope"]["package"] == "healthy"),
        "healthy was not compiled: {value}"
    );
    let helper = report["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dependency| {
            dependency["package"] == "healthy" && dependency["dependency"] == "helper"
        })
        .unwrap();
    assert_eq!(helper["status"], "UNUSED", "{helper}");
    assert!(
        helper["reason"].as_str().unwrap().contains("compiler"),
        "{helper}"
    );
    assert_eq!(report["complete"], false);

    // Only the scratch copy was reduced.
    assert_eq!(
        fs::read_to_string(root.path().join("Cargo.toml")).unwrap(),
        manifest
    );
    assert_eq!(
        fs::read_to_string(root.path().join("Cargo.lock")).unwrap(),
        lockfile
    );
    assert!(!root.path().join("vendor/missing crate").exists());
}
