//! Actual default compiler pipeline, without opt-in execution flags.
#![cfg(feature = "machete-verify")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
use std::{fs, path::Path, process::Command};
fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
#[test]
fn default_command_resolves_external_globs_macros_and_build_units() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[package]\nname='consumer'\nversion='0.1.0'\nedition='2021'\n[workspace]\nmembers=['dep','unused','emitter']\n[dependencies]\nrenamed={package='dep',path='dep'}\nunused={path='unused'}\nemitter={path='emitter'}\n[build-dependencies]\nrenamed={package='dep',path='dep'}\n",
    );
    write(
        root.path(),
        "dep/Cargo.toml",
        "[package]\nname='dep'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(
        root.path(),
        "dep/src/lib.rs",
        "pub struct Thing; pub fn answer()->u8{42}\n",
    );
    write(
        root.path(),
        "unused/Cargo.toml",
        "[package]\nname='unused'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(root.path(), "unused/src/lib.rs", "pub struct Unused;\n");
    write(
        root.path(),
        "emitter/Cargo.toml",
        "[package]\nname='emitter'\nversion='0.1.0'\nedition='2021'\n[lib]\nproc-macro=true\n",
    );
    write(
        root.path(),
        "emitter/src/lib.rs",
        "extern crate proc_macro; #[proc_macro] pub fn emit(_:proc_macro::TokenStream)->proc_macro::TokenStream{\"pub fn generated()->u8 { renamed::answer() }\".parse().unwrap()}\n",
    );
    write(
        root.path(),
        "src/lib.rs",
        "use renamed::*; emitter::emit!(); pub fn use_glob()->Thing{Thing}\n",
    );
    write(
        root.path(),
        "build.rs",
        "fn main(){let _=renamed::answer();}\n",
    );
    // Empty cache: fixture is entirely local, proving default needs no network/config.
    let cache = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .current_dir(root.path())
        .env("CARGO_HOME", cache.path())
        .args([
            "machete",
            "--packages",
            "consumer",
            "--output",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{error} stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert!(
        output.status.success(),
        "{}",
        serde_json::to_string_pretty(&json).unwrap()
    );
    let report = &json["report"];
    assert_eq!(report["complete"], true, "{report}");
    let compiler = &report["compiler"];
    assert_eq!(compiler["capture"]["complete"], true);
    assert_eq!(compiler["removal_authorized"], false);
    assert_ne!(compiler["source_diagnostics"].as_array().unwrap().len(), 0);
    for dependency in report["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|dependency| dependency["package"] == "consumer")
    {
        let expected = if dependency["dependency"] == "unused" {
            "UNUSED"
        } else {
            "USED"
        };
        assert_eq!(dependency["status"], expected, "{dependency}");
    }
    assert!(!root.path().join("target").exists());
    assert!(!root.path().join("Cargo.lock").exists());
}
