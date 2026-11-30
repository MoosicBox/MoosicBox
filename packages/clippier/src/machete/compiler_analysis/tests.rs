//! Regression for selected profiles that never yielded a metadata inventory.
use super::*;
use crate::machete::verify::{
    CompilerExternUsage, CompilerInvocation, WorkspaceCompilerUnit, WorkspaceDependencyDeclaration,
};
use std::{collections::BTreeMap, fs};

#[test]
fn failed_profile_inventory_blocks_absence_but_preserves_positive_usage() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("src")).unwrap();
    fs::write(root.path().join("src/lib.rs"), "pub fn value() {}\n").unwrap();
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname='consumer'\nversion='0.1.0'\n[dependencies]\ndep='1.0.0'\n",
    )
    .unwrap();
    let report = super::super::analyze_machete(&MacheteOptions {
        manifest_path: Some(root.path().join("Cargo.toml")),
        ..Default::default()
    })
    .unwrap();
    let sources = report.source_availability.clone();
    let scope = WorkspaceRequiredUnit {
        package_id: "consumer-id".into(),
        package: "consumer".into(),
        owner_manifest: "Cargo.toml".into(),
        source_path: "src/lib.rs".into(),
        target_name: "consumer".into(),
        target_kinds: BTreeSet::from(["lib".into()]),
        profile: "working".into(),
        test: false,
    };
    let unit = WorkspaceCompilerUnit {
        scope: scope.clone(),
        invocation: CompilerInvocation {
            identity: "fixture".into(),
            cwd: root.path().to_owned(),
            arguments: Vec::new(),
            arguments_truncated: false,
        },
        features: BTreeSet::new(),
        source_files: BTreeSet::from(["src/lib.rs".into()]),
        sysroot_externs: Vec::new(),
        externs: vec![CompilerExternUsage {
            alias: "dep".into(),
            package_id: "dep-id".into(),
            artifact: "dep.rmeta".into(),
            artifact_identity: "fixture-artifact".into(),
            used: false,
        }],
    };
    let mut capture = WorkspaceCompilerReport {
        requested_profiles: BTreeSet::from(["working".into(), "unavailable".into()]),
        enumerated_profiles: BTreeSet::from(["working".into()]),
        cargo_identity: String::new(),
        rustc_identity: String::new(),
        source_changed: false,
        inputs_valid: true,
        inputs: Vec::new(),
        generated_inputs: Vec::new(),
        source_availability: sources.clone(),
        copied_source_availability: sources,
        excluded_directories: Vec::new(),
        file_links: BTreeMap::new(),
        required_units: vec![scope],
        units: vec![unit.clone()],
        invocation_variants: vec![unit],
        rejected_invocations: Vec::new(),
        declarations: vec![WorkspaceDependencyDeclaration {
            owner_package_id: "consumer-id".into(),
            package: "dep".into(),
            alias: "dep".into(),
            kind: "normal".into(),
            target: None,
            optional: false,
            resolved_edges: vec![
                serde_json::json!({"name":"dep", "pkg":"dep-id", "dep_kinds":[{"kind":null,"target":null}]}),
            ],
            profile: "working".into(),
            features: Vec::new(),
            enables_default_features: false,
        }],
        commands: Vec::new(),
        blockers: Vec::new(),
        target_cfgs: std::collections::BTreeMap::new(),
        host_target: None,
        scope_reductions: Vec::new(),
        cache_directory: None,
        diagnostics: vec!["unavailable: metadata failed".into()],
        complete: false,
    };
    let incomplete = reconcile(report.clone(), capture.clone());
    assert_eq!(
        incomplete.dependencies[0].status,
        DependencyStatus::Incomplete
    );
    capture.enumerated_profiles.insert("unavailable".into());
    let covered = reconcile(report.clone(), capture.clone());
    assert_eq!(covered.dependencies[0].status, DependencyStatus::Unused);
    capture.enumerated_profiles.remove("unavailable");
    capture.units[0].externs[0].used = true;
    capture.invocation_variants[0].externs[0].used = true;
    let positive = reconcile(report, capture);
    assert_eq!(positive.dependencies[0].status, DependencyStatus::Used);
}

/// Analyze a one-dependency crate and reconcile it with one compiled library unit
/// whose compiler reported `dep` unused under the given `--cfg` arguments.
fn reconcile_gated(
    source: &str,
    features: &str,
    arguments: &[&str],
    target_cfgs: Option<&[&str]>,
    compiled: &[&str],
) -> crate::machete::MacheteDependency {
    let (_root, report, capture) =
        gated_fixture(source, features, arguments, target_cfgs, compiled);
    dependency_after(report, capture)
}

fn dependency_after(
    report: MacheteReport,
    capture: WorkspaceCompilerReport,
) -> crate::machete::MacheteDependency {
    reconcile(report, capture)
        .dependencies
        .into_iter()
        .find(|dependency| dependency.dependency == "dep")
        .unwrap()
}

fn gated_fixture(
    source: &str,
    features: &str,
    arguments: &[&str],
    target_cfgs: Option<&[&str]>,
    compiled: &[&str],
) -> (tempfile::TempDir, MacheteReport, WorkspaceCompilerReport) {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("src")).unwrap();
    fs::write(root.path().join("src/lib.rs"), source).unwrap();
    fs::write(
        root.path().join("src/extra.rs"),
        "pub fn extra() { dep::call(); }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("Cargo.toml"),
        format!("[package]\nname='consumer'\nversion='0.1.0'\n[features]\nnative=[]\nother=[]\n{features}[dependencies]\ndep={{ version = '1.0.0', optional = true }}\n"),
    )
    .unwrap();
    let report = super::super::analyze_machete(&MacheteOptions {
        manifest_path: Some(root.path().join("Cargo.toml")),
        ..Default::default()
    })
    .unwrap();
    let scope = WorkspaceRequiredUnit {
        package_id: "consumer-id".into(),
        package: "consumer".into(),
        owner_manifest: "Cargo.toml".into(),
        source_path: "src/lib.rs".into(),
        target_name: "consumer".into(),
        target_kinds: BTreeSet::from(["lib".into()]),
        profile: "default".into(),
        test: false,
    };
    let unit = WorkspaceCompilerUnit {
        scope: scope.clone(),
        invocation: CompilerInvocation {
            identity: "fixture".into(),
            cwd: root.path().to_owned(),
            arguments: arguments
                .iter()
                .map(|argument| (*argument).into())
                .collect(),
            arguments_truncated: false,
        },
        features: BTreeSet::new(),
        source_files: compiled.iter().map(Into::into).collect(),
        sysroot_externs: Vec::new(),
        externs: vec![CompilerExternUsage {
            alias: "dep".into(),
            package_id: "dep-id".into(),
            artifact: "dep.rmeta".into(),
            artifact_identity: "fixture-artifact".into(),
            used: false,
        }],
    };
    let sources = report.source_availability.clone();
    let capture = WorkspaceCompilerReport {
        requested_profiles: BTreeSet::from(["default".into()]),
        enumerated_profiles: BTreeSet::from(["default".into()]),
        cargo_identity: String::new(),
        rustc_identity: String::new(),
        source_changed: false,
        inputs_valid: true,
        inputs: Vec::new(),
        generated_inputs: Vec::new(),
        source_availability: sources.clone(),
        copied_source_availability: sources,
        excluded_directories: Vec::new(),
        file_links: BTreeMap::new(),
        required_units: vec![scope],
        units: vec![unit.clone()],
        invocation_variants: vec![unit],
        rejected_invocations: Vec::new(),
        declarations: vec![WorkspaceDependencyDeclaration {
            owner_package_id: "consumer-id".into(),
            package: "dep".into(),
            alias: "dep".into(),
            kind: "normal".into(),
            target: None,
            optional: false,
            resolved_edges: vec![
                serde_json::json!({"name":"dep", "pkg":"dep-id", "dep_kinds":[{"kind":null,"target":null}]}),
            ],
            profile: "default".into(),
            features: Vec::new(),
            enables_default_features: false,
        }],
        commands: Vec::new(),
        blockers: Vec::new(),
        target_cfgs: target_cfgs
            .map(|cfgs| {
                BTreeMap::from([(
                    "host-triple".to_owned(),
                    cfgs.iter().map(|cfg| (*cfg).to_owned()).collect(),
                )])
            })
            .unwrap_or_default(),
        host_target: Some("host-triple".into()),
        scope_reductions: Vec::new(),
        cache_directory: None,
        diagnostics: Vec::new(),
        complete: true,
    };
    (root, report, capture)
}

#[test]
fn dependencies_cargo_never_passed_are_inactive_only_when_gated() {
    let (_root, report, mut capture) =
        gated_fixture("pub fn f() {}\n", "", &[], None, &["src/lib.rs"]);
    capture.units[0].externs.clear();
    capture.invocation_variants[0].externs.clear();
    let unconditional = dependency_after(report.clone(), capture.clone());
    assert_eq!(unconditional.status, DependencyStatus::Incomplete);
    capture.declarations[0].optional = true;
    let optional = dependency_after(report, capture);
    assert_eq!(
        optional.status,
        DependencyStatus::Inactive,
        "{}",
        optional.reason
    );
}

#[test]
fn compiler_unused_respects_cfg_gated_source_references() {
    const LINUX: &[&str] = &["unix", "target_os=\"linux\"", "debug_assertions"];
    let lib = &["src/lib.rs"];
    let feature = "#[cfg(feature = \"native\")]\npub fn f() { dep::call(); }\n";
    // Feature off: the reference is compiled out, so the verdict is configuration-scoped.
    let off = reconcile_gated(
        feature,
        "",
        &["--cfg", "feature=\"other\""],
        Some(LINUX),
        lib,
    );
    assert_eq!(off.status, DependencyStatus::Inactive, "{}", off.reason);
    assert!(off.reason.contains("native"), "{}", off.reason);
    // Feature on: the compiler saw the reference and still found it unused.
    let on = reconcile_gated(
        feature,
        "",
        &["--cfg", "feature=\"native\""],
        Some(LINUX),
        lib,
    );
    assert_eq!(on.status, DependencyStatus::Unused, "{}", on.reason);
    // Unconditional references keep the compiler verdict.
    let plain = reconcile_gated("pub fn f() { dep::call(); }\n", "", &[], Some(LINUX), lib);
    assert_eq!(plain.status, DependencyStatus::Unused, "{}", plain.reason);
    // Target cfgs come from rustc's built-ins for the unit's target.
    let windows = "#[cfg(windows)]\npub fn f() { dep::call(); }\n";
    let unix = "#[cfg(unix)]\npub fn f() { dep::call(); }\n";
    assert_eq!(
        reconcile_gated(windows, "", &[], Some(LINUX), lib).status,
        DependencyStatus::Inactive
    );
    assert_eq!(
        reconcile_gated(unix, "", &[], Some(LINUX), lib).status,
        DependencyStatus::Unused
    );
    // Without built-ins, or for codegen-dependent cfgs, the verdict stays open.
    assert_eq!(
        reconcile_gated(unix, "", &[], None, lib).status,
        DependencyStatus::Incomplete
    );
    let assertions = "#[cfg(debug_assertions)]\npub fn f() { dep::call(); }\n";
    assert_eq!(
        reconcile_gated(assertions, "", &[], Some(LINUX), lib).status,
        DependencyStatus::Incomplete
    );
    // A module file the unit never compiled is inactive, whatever its gate.
    let module = "#[cfg(feature = \"native\")]\nmod extra;\n";
    assert_eq!(
        reconcile_gated(
            module,
            "",
            &["--cfg", "feature=\"other\""],
            Some(LINUX),
            lib
        )
        .status,
        DependencyStatus::Inactive
    );

    // Forwarding features into the dependency is a manifest-level use, but only
    // when the forwarding owner feature is active in a checked compilation.
    let plain = "pub fn f() {}\n";
    let fwd = "fwd=['dep/extra']\n";
    let on = &["--cfg", "feature=\"fwd\""];
    let forwarded = reconcile_gated(plain, fwd, on, Some(LINUX), lib);
    assert_eq!(
        forwarded.status,
        DependencyStatus::Used,
        "{}",
        forwarded.reason
    );
    // Owner features need no target built-ins.
    let forwarded = reconcile_gated(plain, fwd, on, None, lib);
    assert_eq!(
        forwarded.status,
        DependencyStatus::Used,
        "{}",
        forwarded.reason
    );
    let dormant = reconcile_gated(plain, fwd, &[], Some(LINUX), lib);
    assert_eq!(
        dormant.status,
        DependencyStatus::Unused,
        "{}",
        dormant.reason
    );
    // Plain optional activation is not.
    let activated = reconcile_gated(plain, "act=['dep:dep']\n", &[], Some(LINUX), lib);
    assert_eq!(
        activated.status,
        DependencyStatus::Unused,
        "{}",
        activated.reason
    );
}

#[test]
fn units_behind_a_failed_dependency_are_dependency_blocked() {
    let (_root, report, mut capture) =
        gated_fixture("pub fn f() {}\n", "", &[], None, &["src/lib.rs"]);
    capture.units.clear();
    capture.invocation_variants.clear();
    capture
        .blockers
        .push(crate::machete::verify::CompilerBlocker {
            code: "CARGO_ERROR",
            profile: "default".into(),
            package_id: Some("dep-id".into()),
            package: Some("dep".into()),
            target: None,
            message: "build script failed".into(),
            location: None,
            unavailable_inputs: Vec::new(),
            possibly_related_sources: Vec::new(),
            affected_packages: BTreeSet::from(["dep".into()]),
        });
    let reconciled = reconcile(report.clone(), capture.clone());
    let coverage = &reconciled.compiler.unwrap().unit_coverage[0];
    assert_eq!(coverage.state, UnitCoverageState::DependencyBlocked);
    assert_eq!(coverage.blocked_by, BTreeSet::from(["dep".to_owned()]));
    // Build-script failures may name only the package; resolve it by name.
    let mut dependency_unit = capture.required_units[0].clone();
    dependency_unit.package_id = "dep-id".into();
    dependency_unit.package = "dep".into();
    dependency_unit.owner_manifest = "dep/Cargo.toml".into();
    capture.required_units.push(dependency_unit);
    capture.blockers[0].package_id = None;
    let reconciled = reconcile(report, capture);
    let coverage = &reconciled.compiler.unwrap().unit_coverage[0];
    assert_eq!(coverage.state, UnitCoverageState::DependencyBlocked);
}

#[test]
fn unused_declarations_that_alone_request_dependency_features_stay_used() {
    let (_root, report, mut capture) =
        gated_fixture("pub fn f() {}\n", "", &[], None, &["src/lib.rs"]);
    capture.declarations[0].features = vec!["extra".into()];
    let alone = dependency_after(report.clone(), capture.clone());
    assert_eq!(alone.status, DependencyStatus::Used, "{}", alone.reason);
    assert!(alone.reason.contains("extra"), "{}", alone.reason);
    // Another remaining declaration of the same package requests it too.
    let mut other = capture.declarations[0].clone();
    other.owner_package_id = "other-id".into();
    capture.declarations.push(other);
    let shared = dependency_after(report.clone(), capture.clone());
    assert_eq!(shared.status, DependencyStatus::Unused, "{}", shared.reason);
    // Default features count only when this declaration alone enables them.
    capture.declarations[0].enables_default_features = true;
    let default = dependency_after(report, capture);
    assert_eq!(default.status, DependencyStatus::Used, "{}", default.reason);
}
