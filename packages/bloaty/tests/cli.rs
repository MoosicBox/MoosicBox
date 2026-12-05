use std::{fs, path::Path, process::Command};

use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use tempfile::TempDir;

fn workspace(files: &[(&str, &str)]) -> TempDir {
    let directory = tempfile::tempdir().unwrap();
    for (path, contents) in files {
        let path = directory.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    directory
}

fn run(directory: &Path, args: &[&str]) -> std::process::Output {
    cargo_bin_cmd!("bloaty")
        .current_dir(directory)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn analyzes_dev_release_and_custom_profiles() {
    let workspace = workspace(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers=[\"app\"]\nresolver=\"2\"\n\n[profile.small]\ninherits=\"release\"\nopt-level=\"z\"\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname=\"profiles-app\"\nversion=\"0.1.0\"\nedition=\"2024\"\n\n[features]\nalpha=[]\n",
        ),
        ("app/src/main.rs", "fn main() {}"),
    ]);
    for profile in ["dev", "release", "small"] {
        let report = workspace.path().join(format!("report-{profile}"));
        let output = run(
            workspace.path(),
            &[
                "--package",
                "profiles-app",
                "--profile",
                profile,
                "--baseline",
                "none",
                "--feature",
                "alpha",
                "--output-format",
                "json",
                "--report-file",
                report.to_str().unwrap(),
            ],
        );
        assert!(
            output.status.success(),
            "profile {profile}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value =
            serde_json::from_slice(&fs::read(report.with_extension("json")).unwrap()).unwrap();
        assert_eq!(value["profile"], profile);
        assert_eq!(value["baseline"]["status"], "success");
    }
}

#[test]
fn analyzes_binary_features_combinations_and_custom_profiles() {
    let workspace = workspace(&[
        (
            "Cargo.toml",
            r#"[workspace]
members = ["app"]
resolver = "2"

[profile.small]
inherits = "release"
opt-level = "z"
"#,
        ),
        (
            "app/Cargo.toml",
            r#"[package]
name = "fixture-app"
version = "0.1.0"
edition = "2024"

[[bin]]
name = "different-bin-name"
path = "src/main.rs"

[features]
default = ["alpha"]
alpha = []
beta = []
"#,
        ),
        (
            "app/src/main.rs",
            r#"fn main() {
    #[cfg(feature = "alpha")]
    println!("alpha {}", include_str!("alpha.txt"));
    #[cfg(feature = "beta")]
    println!("beta {}", include_str!("beta.txt"));
}
"#,
        ),
        ("app/src/alpha.txt", &"a".repeat(2_000)),
        ("app/src/beta.txt", &"b".repeat(3_000)),
    ]);
    let report = workspace.path().join("report");
    let output = run(
        workspace.path(),
        &[
            "--package",
            "fixture-app",
            "--target",
            "different-bin-name",
            "--profile",
            "small",
            "--baseline",
            "none",
            "--feature",
            "alpha",
            "--scenario",
            "both=alpha,beta",
            "--output-format",
            "json",
            "--report-file",
            report.to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let report: Value =
        serde_json::from_slice(&fs::read(report.with_extension("json")).unwrap()).unwrap();
    assert_eq!(report["profile"], "small");
    assert_eq!(report["target_name"], "different-bin-name");
    assert_eq!(report["baseline"]["status"], "success");
    assert_eq!(report["comparisons"][0]["status"], "success");
    assert_eq!(report["comparisons"][1]["status"], "success");
    assert!(
        report["comparisons"][1]["scenario"]["config"]["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|feature| feature == "beta")
    );
}

#[test]
fn incomplete_analysis_publishes_summary_and_reports_before_failing() {
    let workspace = workspace(&[
        (
            "Cargo.toml",
            "[package]\nname=\"broken\"\nversion=\"0.1.0\"\nedition=\"2024\"\n",
        ),
        (
            "src/main.rs",
            "compile_error!(\"intentional failure\"); fn main() {}",
        ),
    ]);
    let summary = workspace.path().join("summary.md");
    let output = cargo_bin_cmd!("bloaty")
        .current_dir(workspace.path())
        .env("GITHUB_STEP_SUMMARY", &summary)
        .args([
            "--package",
            "broken",
            "--output-format",
            "all",
            "--report-file",
            "report",
            "--github-summary",
            "--fail-on-incomplete",
            "--scenario",
            "defaults=default",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        summary.exists(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(fs::read_to_string(summary).unwrap().contains("FAILED"));
    assert!(workspace.path().join("report.json").exists());
    assert!(workspace.path().join("report.jsonl").exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("analysis incomplete"));
}

#[test]
fn merges_cli_reports_and_rejects_missing_coverage() {
    let workspace = workspace(&[
        (
            "Cargo.toml",
            "[package]\nname=\"merge-app\"\nversion=\"0.1.0\"\nedition=\"2024\"\n[features]\na=[]\nb=[]\n",
        ),
        ("src/main.rs", "fn main() {}"),
    ]);
    for feature in ["a", "b"] {
        let output = run(
            workspace.path(),
            &[
                "--package",
                "merge-app",
                "--feature",
                feature,
                "--output-format",
                "json",
                "--report-file",
                feature,
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = run(
        workspace.path(),
        &[
            "--merge-reports",
            "a.json",
            "b.json",
            "--expected-scenarios",
            "a,b",
            "--output-format",
            "all",
            "--report-file",
            "merged",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value =
        serde_json::from_slice(&fs::read(workspace.path().join("merged.json")).unwrap()).unwrap();
    assert_eq!(report["comparisons"].as_array().unwrap().len(), 2);
    let output = run(
        workspace.path(),
        &["--merge-reports", "a.json", "--expected-scenarios", "a,b"],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("coverage mismatch"));
}

#[test]
fn rejects_packages_without_supported_final_artifacts() {
    let workspace = workspace(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"library\"]\nresolver = \"2\"\n",
        ),
        (
            "library/Cargo.toml",
            "[package]\nname = \"library-only\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[features]\nalpha = []\n",
        ),
        ("library/src/lib.rs", "pub fn value() -> u8 { 1 }"),
    ]);
    let output = run(
        workspace.path(),
        &["--package", "library-only", "--feature", "alpha"],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("supported target"));
}

#[test]
fn reports_ambiguous_targets() {
    let workspace = workspace(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
        ),
        (
            "app/Cargo.toml",
            r#"[package]
name = "multi-bin"
version = "0.1.0"
edition = "2024"

[[bin]]
name = "one"
path = "src/one.rs"

[[bin]]
name = "two"
path = "src/two.rs"

[features]
alpha = []
"#,
        ),
        ("app/src/one.rs", "fn main() {}"),
        ("app/src/two.rs", "fn main() {}"),
    ]);
    let output = run(
        workspace.path(),
        &["--package", "multi-bin", "--feature", "alpha"],
    );
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("multiple supported targets"));
    assert!(error.contains("one, two"));
}

#[test]
fn preserves_build_failures_without_stale_measurements() {
    let workspace = workspace(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
        ),
        (
            "app/Cargo.toml",
            r#"[package]
name = "failing-app"
version = "0.1.0"
edition = "2024"

[features]
broken = []
"#,
        ),
        (
            "app/src/main.rs",
            r#"fn main() {
    #[cfg(feature = "broken")]
    compile_error!("requested failure");
}
"#,
        ),
    ]);
    let report = workspace.path().join("failure");
    let output = run(
        workspace.path(),
        &[
            "--package",
            "failing-app",
            "--baseline",
            "none",
            "--feature",
            "broken",
            "--output-format",
            "json",
            "--report-file",
            report.to_str().unwrap(),
        ],
    );
    assert!(output.status.success());
    let report: Value =
        serde_json::from_slice(&fs::read(report.with_extension("json")).unwrap()).unwrap();
    assert_eq!(report["baseline"]["status"], "success");
    assert_eq!(report["comparisons"][0]["status"], "failed");
    assert!(report["comparisons"][0].get("measurement").is_none());
    assert!(
        report["comparisons"][0]["error"]
            .as_str()
            .unwrap()
            .contains("Cargo build failed")
    );
}

#[test]
fn honors_target_required_features_through_cargo() {
    let workspace = workspace(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
        ),
        (
            "app/Cargo.toml",
            r#"[package]
name = "required-app"
version = "0.1.0"
edition = "2024"

[[bin]]
name = "required-app"
path = "src/main.rs"
required-features = ["runtime"]

[features]
runtime = []
extra = []
"#,
        ),
        ("app/src/main.rs", "fn main() {}"),
    ]);
    let report = workspace.path().join("required");
    let output = run(
        workspace.path(),
        &[
            "--package",
            "required-app",
            "--baseline",
            "runtime",
            "--feature",
            "extra",
            "--output-format",
            "json",
            "--report-file",
            report.to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value =
        serde_json::from_slice(&fs::read(report.with_extension("json")).unwrap()).unwrap();
    assert_eq!(report["baseline"]["status"], "success");
    assert_eq!(report["comparisons"][0]["status"], "success");
}

#[test]
fn enforces_explicit_report_thresholds() {
    let workspace = workspace(&[]);
    let baseline = workspace.path().join("baseline.json");
    let candidate = workspace.path().join("candidate.json");
    let report = |size: u64| {
        serde_json::json!({
            "schema_version": 1, "started_at": 0, "package": "app", "target_name": "app",
            "target_kind": "binary", "profile": "release", "compilation_target": null,
            "environment": {"rustc":"rustc 1","cargo":"cargo 1","host_os":"linux","host_arch":"x86_64","git_revision":null,"git_dirty":null},
            "baseline": {"scenario":{"name":"baseline","config":{"default_features":false,"features":[]}},"status":"success","measurement":{"artifact_path":"app","size_bytes":size,"delta_bytes":null,"delta_percent":null,"fresh":false}},
            "comparisons": []
        })
    };
    fs::write(&baseline, serde_json::to_vec(&report(100)).unwrap()).unwrap();
    fs::write(&candidate, serde_json::to_vec(&report(125)).unwrap()).unwrap();
    let output = run(
        workspace.path(),
        &[
            "--compare-reports",
            baseline.to_str().unwrap(),
            candidate.to_str().unwrap(),
            "--max-increase-bytes",
            "20",
        ],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("exceeding 20 B"));
}

#[test]
fn rejects_incompatible_saved_reports() {
    let workspace = workspace(&[]);
    let release = workspace.path().join("release.json");
    let dev = workspace.path().join("dev.json");
    let report = |profile: &str| {
        serde_json::json!({
            "schema_version": 1,
            "started_at": 0,
            "package": "app",
            "target_name": "app",
            "target_kind": "binary",
            "profile": profile,
            "compilation_target": null,
            "environment": {
                "rustc": "rustc 1",
                "cargo": "cargo 1",
                "host_os": "linux",
                "host_arch": "x86_64",
                "git_revision": null,
                "git_dirty": null
            },
            "baseline": {
                "scenario": {"name": "baseline", "config": {"default_features": false, "features": []}},
                "status": "success",
                "measurement": {"artifact_path": "app", "size_bytes": 1, "delta_bytes": null, "delta_percent": null, "fresh": false}
            },
            "comparisons": []
        })
    };
    fs::write(&release, serde_json::to_vec(&report("release")).unwrap()).unwrap();
    fs::write(&dev, serde_json::to_vec(&report("dev")).unwrap()).unwrap();

    let output = run(
        workspace.path(),
        &[
            "--compare-reports",
            release.to_str().unwrap(),
            dev.to_str().unwrap(),
        ],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("reports are incompatible"));
}

#[test]
fn cargo_is_available_for_fixture_tests() {
    assert!(
        Command::new("cargo")
            .arg("--version")
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn records_and_reports_sizes_from_an_existing_build() {
    let workspace = workspace(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers=[\"app\",\"core\"]\nresolver=\"2\"\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname=\"size-app\"\nversion=\"0.1.0\"\nedition=\"2024\"\n\n[dependencies]\nsize-core={path=\"../core\"}\n",
        ),
        ("app/src/main.rs", "fn main() { size_core::hello(); }"),
        (
            "core/Cargo.toml",
            "[package]\nname=\"size-core\"\nversion=\"0.1.0\"\nedition=\"2024\"\n",
        ),
        ("core/src/lib.rs", "pub fn hello() { println!(\"hello\"); }"),
    ]);
    let build = Command::new("cargo")
        .current_dir(workspace.path())
        .args([
            "build",
            "--release",
            "--package",
            "size-app",
            "--message-format=json-render-diagnostics",
        ])
        .env("CARGO_TARGET_DIR", workspace.path().join("target"))
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let messages = workspace.path().join("app.jsonl");
    fs::write(&messages, &build.stdout).unwrap();
    let sizes = workspace.path().join("sizes.json");

    let output = run(
        workspace.path(),
        &[
            "size-snapshot",
            "--build",
            &format!("app={}", messages.to_str().unwrap()),
            "--revision",
            "abc123",
            "--output",
            sizes.to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snapshot: Value = serde_json::from_slice(&fs::read(&sizes).unwrap()).unwrap();
    assert_eq!(snapshot["git_revision"], "abc123");
    let build = &snapshot["builds"][0];
    assert_eq!(build["name"], "app");
    assert_eq!(build["binaries"][0]["name"], "size-app");
    assert_eq!(build["binaries"][0]["package"], "size-app");
    assert!(build["binaries"][0]["size_bytes"].as_u64().unwrap() > 0);
    assert!(build["crates"]["size_core"].as_u64().unwrap() > 0);

    let report = run(
        workspace.path(),
        &[
            "size-report",
            "--base",
            sizes.to_str().unwrap(),
            "--head",
            sizes.to_str().unwrap(),
        ],
    );
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let report = String::from_utf8(report.stdout).unwrap();
    assert!(report.starts_with("<!-- bloaty-size-report -->"));
    assert!(report.contains("| app | `size-app` |"));
    assert!(report.contains("no change"));
    assert!(report.contains("No crate changed by 1.0 KiB or more."));
}
