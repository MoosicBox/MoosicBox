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
        }],
        commands: Vec::new(),
        blockers: Vec::new(),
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
