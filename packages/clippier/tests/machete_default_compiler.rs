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
fn compiler_environment_is_inherited_by_rustc_and_build_scripts() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[package]\nname='env_fixture'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    );
    write(
        root.path(),
        "src/lib.rs",
        "pub const TOKEN: &str = env!(\"MACHETE_TEST_BUILD_TOKEN\");\n#[cfg(not(machete_inherited_env))] compile_error!(\"caller RUSTFLAGS missing\");\n",
    );
    write(
        root.path(),
        "build.rs",
        "fn main(){assert!(std::env::var_os(\"MACHETE_TEST_BUILD_TOKEN\").is_some());}\n",
    );
    let forwarded = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .env("MACHETE_TEST_BUILD_TOKEN", "fixture-value-not-a-credential")
        .env("RUSTFLAGS", "--cfg machete_inherited_env")
        .args(["machete", "--output", "json"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&forwarded.stdout).unwrap();
    assert_eq!(
        json["report"]["compiler"]["capture"]["complete"], true,
        "{json}"
    );
    assert!(!String::from_utf8_lossy(&forwarded.stdout).contains("fixture-value-not-a-credential"));
    assert!(!String::from_utf8_lossy(&forwarded.stderr).contains("fixture-value-not-a-credential"));
}

#[test]
#[cfg(unix)]
fn cancellation_retains_a_report_and_stops_compiler_work() {
    use std::time::{Duration, Instant};
    let root = tempfile::tempdir().unwrap();
    let marker = tempfile::tempdir().unwrap();
    let marker = marker.path().join("started");
    write(
        root.path(),
        "Cargo.toml",
        "[package]\nname='cancel_fixture'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    );
    write(root.path(), "src/lib.rs", "pub fn value(){}\n");
    write(
        root.path(),
        "build.rs",
        &format!(
            "fn main(){{ std::fs::write({:?}, \"started\").unwrap(); std::thread::sleep(std::time::Duration::from_secs(60)); }}",
            marker.to_str().unwrap()
        ),
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .args(["machete", "--no-progress"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if !marker.exists() {
        child.kill().unwrap();
        panic!("fixture never entered its build script");
    }
    assert!(
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if child.try_wait().unwrap().is_none() {
        child.kill().unwrap();
        panic!("cancellation failed to stop compilation promptly");
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("Saved report:"));
}

#[test]
fn build_failures_have_semantic_red_styles_and_plain_error_labels() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[package]\nname='severity_fixture'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    );
    write(
        root.path(),
        "src/lib.rs",
        "compile_error!(\"arbitrary root failure wording\");\n",
    );
    let run = |mode: &str, verbose: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_clippier"));
        command.env("CLIPPIER_MACHETE_CACHE", "temporary");
        command.current_dir(root.path()).env("NO_COLOR", "1").args([
            "machete",
            "--color",
            mode,
            "--no-progress",
        ]);
        if verbose {
            command.arg("--verbose");
        }
        command.output().unwrap()
    };
    for verbose in [false, true] {
        let colored = run("always", verbose);
        assert_eq!(colored.status.code(), Some(2));
        let text = String::from_utf8(colored.stdout).unwrap();
        for fragment in [
            "Machete — ERROR",
            "ERROR: Build blockers",
            "arbitrary root failure wording",
        ] {
            let line = text.lines().find(|line| line.contains(fragment)).unwrap();
            assert!(
                line.contains("38;2;245;125;140"),
                "expected red failure: {line:?}"
            );
            assert!(line.contains("1;"), "expected bold failure: {line:?}");
        }
        let stderr = String::from_utf8(colored.stderr).unwrap();
        let path = stderr
            .lines()
            .find_map(|line| line.strip_prefix("Saved report: "))
            .unwrap();
        for view in ["summary", "details"] {
            let inspected = Command::new(env!("CARGO_BIN_EXE_clippier"))
                .env("CLIPPIER_MACHETE_CACHE", "temporary")
                .args([
                    "machete", "inspect", path, "--view", view, "--color", "always",
                ])
                .output()
                .unwrap();
            assert!(inspected.status.success());
            let text = String::from_utf8(inspected.stdout).unwrap();
            let line = text
                .lines()
                .find(|line| line.contains("arbitrary root failure wording"))
                .unwrap();
            assert!(line.contains("38;2;245;125;140"), "{line:?}");
        }
    }
    for mode in ["never", "auto"] {
        let plain = run(mode, false);
        assert!(!plain.stdout.contains(&0x1b));
        let text = String::from_utf8(plain.stdout).unwrap();
        assert!(text.contains("Machete — ERROR"));
        assert!(text.contains("ERROR: Build blockers"));
        assert!(text.contains("arbitrary root failure wording"));
    }
}

#[test]
fn scratch_generated_outputs_retain_compiler_evidence() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[package]\nname='mutation'\nversion='0.1.0'\nedition='2021'\n[workspace]\nmembers=['dep']\n[dependencies]\ndep={path='dep'}\n",
    );
    write(
        root.path(),
        "src/lib.rs",
        "pub fn value()->dep::Thing{dep::Thing}\n",
    );
    write(
        root.path(),
        "dep/Cargo.toml",
        "[package]\nname='dep'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(root.path(), "dep/src/lib.rs", "pub struct Thing;\n");
    write(
        root.path(),
        "build.rs",
        "fn main(){assert!(std::process::Command::new(\"git\").arg(\"--version\").status().unwrap().success());std::fs::write(\"generated.txt\", \"build output\").unwrap();}\n",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .args(["machete", "--packages", "mutation", "--output", "json"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    let report = &json["report"];
    let capture = &report["compiler"]["capture"];
    assert_eq!(capture["inputs_valid"], true, "{report}");
    assert_eq!(capture["source_changed"], false);
    assert_ne!(capture["units"].as_array().unwrap().len(), 0, "{capture}");
    assert!(
        capture["generated_inputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|input| input["path"] == "generated.txt")
    );
    assert!(
        report["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|dependency| {
                dependency["dependency"] == "dep" && dependency["status"] == "USED"
            }),
        "{report}"
    );
    assert!(!root.path().join("generated.txt").exists());
}

#[test]
fn build_failure_retains_independent_package_capture() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[workspace]\nmembers=['good','bad','dep']\nresolver='2'\n",
    );
    for name in ["good", "bad"] {
        write(
            root.path(),
            &format!("{name}/Cargo.toml"),
            &format!(
                "[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n[dependencies]\ndep={{path='../dep'}}\n"
            ),
        );
        write(
            root.path(),
            &format!("{name}/src/lib.rs"),
            "pub fn value()->dep::Thing{dep::Thing}\n",
        );
    }
    write(
        root.path(),
        "dep/Cargo.toml",
        "[package]\nname='dep'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(root.path(), "dep/src/lib.rs", "pub struct Thing;\n");
    write(
        root.path(),
        "bad/build.rs",
        "fn main(){std::fs::write(\"src/lib.rs\", \"// changed\").unwrap();panic!(\"intentional build failure\");}\n",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .args(["machete", "--output", "json"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let capture = &json["report"]["compiler"]["capture"];
    assert_eq!(capture["complete"], false);
    assert_eq!(capture["inputs_valid"], false);
    let units = capture["units"].as_array().unwrap();
    assert!(
        units.iter().any(|unit| unit["scope"]["package"] == "good"),
        "{capture}"
    );
    assert!(
        units.iter().all(|unit| unit["scope"]["package"] != "bad"),
        "{capture}"
    );
}

#[test]
fn shared_entry_source_uses_exact_target_name() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[package]\nname='shared'\nversion='0.1.0'\nedition='2021'\n[workspace]\n[lib]\npath='src/shared.rs'\n[[bin]]\nname='runner'\npath='src/shared.rs'\n",
    );
    write(root.path(), "src/shared.rs", "pub fn main(){}\n");
    let output = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .args(["machete", "--output", "json"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let capture = &json["report"]["compiler"]["capture"];
    assert_eq!(capture["complete"], true, "{capture}");
    let units = capture["units"].as_array().unwrap();
    for name in ["shared", "runner"] {
        assert!(
            units
                .iter()
                .any(|unit| unit["scope"]["target_name"] == name),
            "{capture}"
        );
    }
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
        "[package]\nname='emitter'\nversion='0.1.0'\nedition='2021'\n[lib]\nproc-macro=true\n[dependencies]\ndep={path='../dep'}\n",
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
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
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
    assert_all_workspace_macro_units(root.path(), cache.path());
}

fn assert_all_workspace_macro_units(root: &Path, cache: &Path) {
    let all = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root)
        .env("CARGO_HOME", cache)
        .args(["machete", "--output", "json", "--no-progress"])
        .output()
        .unwrap();
    let all: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    let units = all["report"]["compiler"]["capture"]["units"]
        .as_array()
        .unwrap();
    assert!(
        units
            .iter()
            .any(|unit| unit["scope"]["package"] == "emitter"),
        "{all}"
    );
    assert_eq!(
        all["report"]["compiler"]["capture"]["complete"], true,
        "{all}"
    );
}

fn partial_fixture(root: &Path) {
    write(
        root,
        "Cargo.toml",
        "[package]\nname='partial'\nversion='0.1.0'\nedition='2021'\n[workspace]\nmembers=['dep','unused','genonly','emitter']\n[dependencies]\ndep={path='dep'}\nunused={path='unused'}\ngenonly={path='genonly'}\nemitter={path='emitter'}\n",
    );
    write(
        root,
        "dep/Cargo.toml",
        "[package]\nname='dep'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(root, "dep/src/lib.rs", "pub struct Thing;\n");
    write(
        root,
        "src/lib.rs",
        "pub use dep::Thing; emitter::emit!(); #[cfg(test)] compile_error!(\"deliberate test target failure\");\n",
    );
    write(
        root,
        "unused/Cargo.toml",
        "[package]\nname='unused'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(root, "unused/src/lib.rs", "pub struct Unused;\n");
    write(
        root,
        "genonly/Cargo.toml",
        "[package]\nname='genonly'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(root, "genonly/src/lib.rs", "pub struct Generated;\n");
    write(
        root,
        "emitter/Cargo.toml",
        "[package]\nname='emitter'\nversion='0.1.0'\nedition='2021'\n[lib]\nproc-macro=true\n",
    );
    write(
        root,
        "emitter/src/lib.rs",
        "extern crate proc_macro; #[proc_macro] pub fn emit(_:proc_macro::TokenStream)->proc_macro::TokenStream{\"pub fn generated()->genonly::Generated{genonly::Generated}\".parse().unwrap()}\n",
    );
}

#[test]
fn checkout_mutation_refreshes_source_findings() {
    let root = tempfile::tempdir().unwrap();
    partial_fixture(root.path());
    let source = root.path().join("src/lib.rs");
    write(
        root.path(),
        "src/lib.rs",
        "pub fn value()->dep::Thing{dep::Thing}\n",
    );
    write(
        root.path(),
        "build.rs",
        &format!(
            "fn main(){{std::fs::write({:?}, \"// source changed during capture\\n\").unwrap();}}",
            source.to_str().unwrap()
        ),
    );
    let output = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .args(["machete", "--packages", "partial", "--output", "json"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    let report = &json["report"];
    assert_eq!(
        report["compiler"]["capture"]["source_changed"], true,
        "{report}"
    );
    assert_eq!(report["compiler"]["capture"]["inputs_valid"], false);
    assert_eq!(
        report["compiler"]["capture"]["units"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(
        report["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .all(|dependency| {
                dependency["package"] != "partial"
                    || dependency["dependency"] != "dep"
                    || dependency["status"] != "USED"
            }),
        "stale source use survived: {report}"
    );
}

#[test]
fn failed_test_unit_preserves_source_usage_and_reports_real_failure() {
    let root = tempfile::tempdir().unwrap();
    partial_fixture(root.path());
    let output = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .args(["machete", "--packages", "partial", "--output", "json"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report = &json["report"];
    assert_eq!(report["complete"], false);
    let dependency = report["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dependency| dependency["package"] == "partial" && dependency["dependency"] == "dep")
        .unwrap();
    assert_eq!(dependency["status"], "USED", "{report}");
    assert!(
        !dependency["reason"]
            .as_str()
            .unwrap()
            .contains("coverage is missing")
    );
    let unused = report["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dependency| {
            dependency["package"] == "partial" && dependency["dependency"] == "unused"
        })
        .unwrap();
    assert_eq!(
        unused["status"], "INCOMPLETE",
        "absence in one unit must not become global unused"
    );
    let generated = report["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dependency| {
            dependency["package"] == "partial" && dependency["dependency"] == "genonly"
        })
        .unwrap();
    assert_eq!(
        generated["status"], "USED",
        "positive compiler facts survive sibling test failure: {report}"
    );
    let diagnostics = report["diagnostics"].as_array().unwrap();
    assert!(
        diagnostics.iter().any(|value| value
            .as_str()
            .unwrap()
            .contains("deliberate test target failure")),
        "{report}"
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|value| value
                .as_str()
                .unwrap()
                .starts_with("Compiler coverage incomplete:"))
            .count(),
        1
    );
    let text = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .args(["machete", "--packages", "partial", "--no-progress"])
        .output()
        .unwrap();
    assert_eq!(text.status.code(), Some(2));
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("deliberate test target failure"), "{text}");
    assert!(text.contains("Compiler coverage: 1 / 2"), "{text}");
    assert!(
        report["compiler"]["capture"]["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .any(|argument| argument == "--keep-going"))
    );
    assert!(!root.path().join("target").exists());
    assert!(!root.path().join("Cargo.lock").exists());
}

#[test]
fn resolver_two_host_and_target_feature_variants_keep_distinct_evidence() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[workspace]\nmembers=['app','shared','dep']\nresolver='2'\n",
    );
    write(
        root.path(),
        "dep/Cargo.toml",
        "[package]\nname='variant_dep'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(root.path(), "dep/src/lib.rs", "pub fn value()->u8 { 1 }\n");
    write(
        root.path(),
        "shared/Cargo.toml",
        "[package]\nname='variant_shared'\nversion='0.1.0'\nedition='2021'\n[features]\nhost=[]\n[dependencies]\nvariant_dep={path='../dep'}\n",
    );
    write(
        root.path(),
        "shared/src/lib.rs",
        "pub fn value()->u8 { #[cfg(feature=\"host\")] { variant_dep::value() } #[cfg(not(feature=\"host\"))] { 0 } }\n",
    );
    write(
        root.path(),
        "app/Cargo.toml",
        "[package]\nname='variant_app'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nvariant_shared={path='../shared'}\n[build-dependencies]\nvariant_shared={path='../shared',features=['host']}\n",
    );
    write(
        root.path(),
        "app/src/lib.rs",
        "pub fn value()->u8 { variant_shared::value() }\n",
    );
    write(
        root.path(),
        "app/build.rs",
        "fn main(){assert_eq!(variant_shared::value(),1); }\n",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .args(["machete", "--output", "json", "--no-progress"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let report = &json["report"];
    let capture = &report["compiler"]["capture"];
    let variants: Vec<_> = capture["invocation_variants"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|unit| {
            unit["scope"]["package"] == "variant_shared" && unit["scope"]["test"] == false
        })
        .collect();
    assert!(
        variants.iter().any(|unit| unit["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|feature| feature == "host")),
        "{json}"
    );
    assert!(
        variants
            .iter()
            .any(|unit| unit["features"].as_array().unwrap().is_empty()),
        "{json}"
    );
    let identities: std::collections::BTreeSet<_> = variants
        .iter()
        .map(|unit| unit["invocation"]["identity"].as_str().unwrap())
        .collect();
    assert!(identities.len() >= 2, "{json}");
    let facts: Vec<_> = variants
        .iter()
        .flat_map(|unit| unit["externs"].as_array().unwrap())
        .filter(|fact| fact["alias"] == "variant_dep")
        .collect();
    assert!(facts.iter().any(|fact| fact["used"] == true), "{json}");
    assert!(facts.iter().any(|fact| fact["used"] == false), "{json}");
    assert!(
        report["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|dependency| dependency["package"] == "variant_shared"
                && dependency["dependency"] == "variant_dep"
                && dependency["status"] == "USED"),
        "{json}"
    );
    assert!(
        !capture["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic.as_str().unwrap().contains("Conflicting")),
        "{json}"
    );
}

#[test]
fn harness_free_integration_test_and_benchmark_are_captured_without_running() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[package]\nname='harness_free'\nversion='0.1.0'\nedition='2021'\n[workspace]\n[[test]]\nname='custom_test'\nharness=false\n[[bench]]\nname='custom_bench'\nharness=false\n",
    );
    write(root.path(), "src/lib.rs", "pub fn value() {}\n");
    for file in ["tests/custom_test.rs", "benches/custom_bench.rs"] {
        write(
            root.path(),
            file,
            "#[cfg(not(test))] compile_error!(\"missing test cfg\");\nfn main(){ panic!(\"capture must not execute targets\"); }\n",
        );
    }
    let output = Command::new(env!("CARGO_BIN_EXE_clippier"))
        .env("CLIPPIER_MACHETE_CACHE", "temporary")
        .current_dir(root.path())
        .args(["machete", "--output", "json", "--no-progress"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let capture = &json["report"]["compiler"]["capture"];
    assert_eq!(capture["complete"], true, "{json}");
    assert_eq!(
        capture["rejected_invocations"].as_array().unwrap().len(),
        0,
        "{json}"
    );
    for (name, kind) in [("custom_test", "test"), ("custom_bench", "bench")] {
        let unit = capture["units"]
            .as_array()
            .unwrap()
            .iter()
            .find(|unit| unit["scope"]["target_name"] == name)
            .unwrap();
        assert_eq!(unit["scope"]["test"], true, "{json}");
        assert!(
            unit["scope"]["target_kinds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == kind)
        );
        let args = unit["invocation"]["arguments"].as_array().unwrap();
        assert!(!args.iter().any(|arg| arg == "--test"));
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--cfg" && pair[1] == "test")
                || args.iter().any(|arg| arg == "--cfg=test")
        );
    }
}

/// Two members: `app` declares `helper` without using it, and its build script
/// watches a directory and a file it writes into its own package directory.
fn replay_fixture(root: &Path) {
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers=['app','helper']\nresolver='2'\n",
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nhelper={path='../helper'}\n",
    );
    write(root, "app/src/lib.rs", "pub fn app() {}\n");
    write(
        root,
        "app/build.rs",
        "fn main() {\n    let generated = std::path::Path::new(&std::env::var(\"CARGO_MANIFEST_DIR\").unwrap()).join(\"generated\");\n    std::fs::create_dir_all(&generated).unwrap();\n    let stamp = generated.join(\"stamp\");\n    if !stamp.exists() { std::fs::write(&stamp, \"built\").unwrap(); }\n    println!(\"cargo:rerun-if-changed=assets\");\n    println!(\"cargo:rerun-if-changed={}\", stamp.display());\n}\n",
    );
    write(root, "app/assets/data.txt", "data\n");
    write(
        root,
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2021'\n",
    );
    write(root, "helper/src/lib.rs", "pub fn helper() {}\n");
}

/// The persistent isolation directory reuses Cargo's builds across runs: an
/// unchanged member stays fresh and its recorded compiler evidence is replayed,
/// while an edited member recompiles and yields new evidence.
#[test]
fn persistent_cache_replays_unchanged_members_and_recompiles_changed_ones() {
    let root = tempfile::tempdir().unwrap();
    replay_fixture(root.path());
    // Whether Cargo itself reported app's artifacts as fresh (not recompiled).
    let app_fresh = |capture: &serde_json::Value| {
        capture["commands"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|command| command["stdout"].as_str())
            .flat_map(str::lines)
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|event| {
                event["reason"] == "compiler-artifact" && event["target"]["name"] == "app"
            })
            .all(|event| event["fresh"] == true)
    };
    let run = |expected: &str, fresh: Option<bool>| {
        let output = Command::new(env!("CARGO_BIN_EXE_clippier"))
            .env("CLIPPIER_MACHETE_CACHE", "persistent")
            .current_dir(root.path())
            .args(["machete", "--output", "json", "--no-progress"])
            .output()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let capture = &json["report"]["compiler"]["capture"];
        assert_eq!(capture["complete"], true, "{json}");
        for unit in json["report"]["compiler"]["unit_coverage"]
            .as_array()
            .unwrap()
        {
            assert_eq!(unit["state"], "CAPTURED", "{unit}");
        }
        assert!(
            capture["units"]
                .as_array()
                .unwrap()
                .iter()
                .any(|unit| unit["scope"]["package"] == "app"),
            "every run must yield evidence for app: {json}"
        );
        let helper = json["report"]["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .find(|dependency| dependency["dependency"] == "helper")
            .unwrap()
            .clone();
        assert_eq!(helper["status"], expected, "{helper}");
        assert!(
            helper["reason"].as_str().unwrap().contains("compiler"),
            "{helper}"
        );
        if let Some(fresh) = fresh {
            assert_eq!(app_fresh(capture), fresh, "Cargo freshness of app");
        }
        Path::new(capture["cache_directory"].as_str().unwrap()).to_owned()
    };
    let cache = run("UNUSED", Some(false));
    assert!(cache.join("target").is_dir());
    fs::write(cache.join("target/persisted-marker"), "kept").unwrap();
    fs::write(cache.join("project/per-run-marker"), "reset").unwrap();
    // The build script's own output is newer than its first invocation, so
    // Cargo reruns it once (as in a checkout); the carried output keeps it
    // settled after that.
    assert_eq!(run("UNUSED", None), cache);
    // Unchanged: app is fresh in Cargo's eyes and its evidence is replayed.
    assert_eq!(run("UNUSED", Some(true)), cache);
    assert!(cache.join("target/persisted-marker").is_file());
    assert!(!cache.join("project/per-run-marker").exists());
    assert!(
        fs::read_dir(cache.join("records-v1"))
            .unwrap()
            .next()
            .is_some()
    );
    // Edited: app recompiles and the new evidence wins over the stored record.
    write(
        root.path(),
        "app/src/lib.rs",
        "pub fn app() { helper::helper(); }\n",
    );
    run("USED", Some(false));
    write(root.path(), "app/src/lib.rs", "pub fn app() {}\n");
    run("UNUSED", Some(false));
    // A removed store is rebuilt by recompiling instead of losing evidence.
    fs::remove_dir_all(cache.join("records-v1")).unwrap();
    run("UNUSED", Some(false));
    // The checkout is untouched and the cache is outside it.
    assert!(!root.path().join("target").exists());
    assert!(!root.path().join("app/generated").exists());
    assert!(!cache.starts_with(root.path()));
    fs::remove_dir_all(cache).unwrap();
}
