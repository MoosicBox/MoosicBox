//! Compiler-backed analysis of finite configurations, separate from removal plans.
mod coverage;
#[cfg(test)]
mod tests;
use super::verify::{WorkspaceCompilerOptions, WorkspaceCompilerReport, WorkspaceRequiredUnit};
use super::{BoxError, DependencyKind, DependencyStatus, MacheteOptions, MacheteReport};
pub use coverage::{UnitCoverage, UnitCoverageState};
use serde::Serialize;
use std::collections::BTreeSet;

/// Compiler evidence and the source gaps it superseded for the selected configurations.
#[derive(Debug, Clone, Serialize)]
pub struct CompilerAnalysis {
    /// Full unit inventory and exact compiler observations, including failures.
    pub capture: WorkspaceCompilerReport,
    /// Source-only diagnostics retained verbatim for provenance, not discarded.
    pub source_diagnostics: Vec<String>,
    /// Original lexical gaps, retained alongside the finite compiler coverage.
    pub source_gaps: Vec<String>,
    /// Finite named profiles; no inference about unselected configurations is made.
    pub profiles: BTreeSet<String>,
    /// Disposition and explicit associations for every metadata-enumerated unit.
    pub unit_coverage: Vec<UnitCoverage>,
    /// This report is not a universal removal certificate.
    pub removal_authorized: bool,
}

/// Analyze dependencies using actual compiler extern resolution in finite configurations.
///
/// The source-only API and removal plans remain non-executing. This API executes
/// build scripts/procedural macros under the supplied policy. Successful unit
/// coverage can supersede lexical namespace gaps only inside its owning package
/// and configuration; source diagnostics are retained in the compiler provenance.
///
/// # Errors
/// * Source discovery/configuration failures.
/// * Invalid execution policy, unavailable tools, unsafe paths or copy failures.
///
/// Compiler/metadata/protocol failures remain explicit incomplete report evidence.
pub fn analyze_machete_with_compiler(
    options: &MacheteOptions,
    compiler: &WorkspaceCompilerOptions,
) -> Result<MacheteReport, BoxError> {
    analyze_machete_with_compiler_progress(options, compiler, &mut |_| {})
}

/// Analyze with synchronous source milestones and live compiler heartbeats.
///
/// # Errors
/// * The discovery, policy and execution errors of [`analyze_machete_with_compiler`].
pub fn analyze_machete_with_compiler_progress(
    options: &MacheteOptions,
    compiler: &WorkspaceCompilerOptions,
    progress: &mut dyn FnMut(super::MacheteProgress),
) -> Result<MacheteReport, BoxError> {
    let report = super::plan_machete_with_progress(options, &mut |event| progress(event))?.report;
    let mut compiler = compiler.clone();
    if compiler.packages.is_empty() {
        compiler.packages = report
            .dependencies
            .iter()
            .filter(|dependency| dependency.status != DependencyStatus::Skipped)
            .map(|dependency| dependency.package.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    let capture = super::verify::capture_workspace_dependencies_with_progress(
        &report.root,
        &compiler,
        progress,
    )?;
    let report = if capture.source_changed {
        super::plan_machete_with_progress(options, &mut |event| progress(event))?.report
    } else {
        report
    };
    progress(super::MacheteProgress::Compiler {
        phase: "reconciling captured evidence and uncovered targets".into(),
    });
    Ok(reconcile(report, capture))
}

fn covered(capture: &WorkspaceCompilerReport, required: &WorkspaceRequiredUnit) -> bool {
    capture.units.iter().any(|unit| unit.scope == *required)
}

/// Reconcile actual, exact-unit compiler facts without granting plan/apply authority.
fn reconcile(mut report: MacheteReport, capture: WorkspaceCompilerReport) -> MacheteReport {
    let source_diagnostics = std::mem::take(&mut report.diagnostics);
    let source_gaps = std::mem::take(&mut report.coverage.gaps);
    let profiles = capture
        .required_units
        .iter()
        .map(|unit| unit.profile.clone())
        .collect::<BTreeSet<_>>();
    reconcile_declarations(&mut report, &capture);
    protect_unique_feature_requests(&mut report, &capture);
    let mut covered_sources = BTreeSet::new();
    for unit in &capture.units {
        if capture
            .required_units
            .iter()
            .filter(|required| required.owner_manifest == unit.scope.owner_manifest)
            .all(|required| covered(&capture, required))
        {
            covered_sources.extend(unit.source_files.iter().map(|file| report.root.join(file)));
        }
    }
    for diagnostic in &source_diagnostics {
        if diagnostic.starts_with("advisory:") {
            continue;
        }
        let namespace_gap = diagnostic
            .contains("import target namespace requires module graph resolution")
            || diagnostic.contains("glob import requires cross-file namespace resolution");
        let covered_owner = covered_sources
            .iter()
            .any(|file| diagnostic.starts_with(&format!("{}: ", file.display())));
        if !namespace_gap || !covered_owner {
            report.diagnostics.push(diagnostic.clone());
        }
    }
    report
        .diagnostics
        .extend(capture.diagnostics.iter().cloned());
    report.coverage.profile_limited = true;
    report.coverage.gaps.clone_from(&report.diagnostics);
    report.complete = capture.complete
        && report.diagnostics.is_empty()
        && !report
            .dependencies
            .iter()
            .any(|dependency| dependency.status == DependencyStatus::Incomplete);
    let unit_coverage = coverage::inventory(&capture, &report.source_availability);
    report.compiler = Some(Box::new(CompilerAnalysis {
        unit_coverage,
        capture,
        source_diagnostics,
        source_gaps,
        profiles,
        removal_authorized: false,
    }));
    report
}

fn has_compiler_use(
    dependency: &super::MacheteDependency,
    owner: &std::path::Path,
    capture: &WorkspaceCompilerReport,
) -> bool {
    let kind = match dependency.kind {
        DependencyKind::Normal => "normal",
        DependencyKind::Dev => "dev",
        DependencyKind::Build => "build",
    };
    if !capture.inputs_valid {
        return false;
    }
    capture
        .invocation_variants
        .iter()
        .filter(|unit| {
            unit.scope.owner_manifest == owner
                && match dependency.kind {
                    DependencyKind::Build => unit.scope.target_kinds.contains("custom-build"),
                    DependencyKind::Normal => !unit.scope.target_kinds.contains("custom-build"),
                    DependencyKind::Dev => {
                        unit.scope.test
                            || unit
                                .scope
                                .target_kinds
                                .iter()
                                .any(|kind| matches!(kind.as_str(), "test" | "example" | "bench"))
                    }
                }
        })
        .any(|unit| {
            capture
                .declarations
                .iter()
                .filter(|decl| {
                    decl.owner_package_id == unit.scope.package_id
                        && decl.profile == unit.scope.profile
                        && decl.alias == dependency.dependency
                        && decl.kind == kind
                        && decl.target == dependency.target
                })
                .any(|decl| {
                    unit.externs.iter().any(|fact| {
                        fact.used
                            && decl.resolved_edges.iter().any(|edge| {
                                edge["name"].as_str() == Some(fact.alias.as_str())
                                    && edge["pkg"].as_str() == Some(fact.package_id.as_str())
                            })
                    })
                })
        })
}

fn reconcile_declarations(report: &mut MacheteReport, capture: &WorkspaceCompilerReport) {
    let root = report.root.clone();
    let evidence = &report.evidence;
    for dependency in &mut report.dependencies {
        if matches!(
            dependency.status,
            DependencyStatus::Skipped | DependencyStatus::Ignored
        ) {
            continue;
        }
        let Ok(owner) = dependency.manifest_path.strip_prefix(&report.root) else {
            continue;
        };
        let required = capture
            .required_units
            .iter()
            .filter(|unit| unit.owner_manifest == owner)
            .collect::<Vec<_>>();
        if capture.requested_profiles != capture.enumerated_profiles
            || required.is_empty()
            || required.iter().any(|unit| !covered(capture, unit))
        {
            let owner = owner.to_owned();
            retain_partial_usage(dependency, &owner, capture);
            continue;
        }
        let kind = match dependency.kind {
            DependencyKind::Normal => "normal",
            DependencyKind::Dev => "dev",
            DependencyKind::Build => "build",
        };
        let declarations = capture
            .declarations
            .iter()
            .filter(|decl| {
                decl.owner_package_id == required[0].package_id
                    && decl.alias == dependency.dependency
                    && decl.kind == kind
                    && decl.target == dependency.target
            })
            .collect::<Vec<_>>();
        let mut observed = false;
        let mut used = false;
        let mut checked_units = Vec::new();
        let mut identity_missing = declarations.is_empty();
        let mut all_inactive = !declarations.is_empty();
        let gated = !declarations.is_empty()
            && declarations
                .iter()
                .all(|declaration| declaration.optional || declaration.target.is_some());
        for declaration in declarations {
            all_inactive &= declaration.resolved_edges.is_empty()
                && (declaration.optional || declaration.target.is_some());
            for unit in applicable_units(capture, owner, &declaration.profile, dependency.kind) {
                checked_units.push(unit);
                for fact in &unit.externs {
                    // Cargo's resolve edge name is the actual extern spelling;
                    // an unrenamed package may customize its library target name.
                    let matches = declaration.resolved_edges.iter().any(|edge| {
                        edge.get("name").and_then(serde_json::Value::as_str)
                            == Some(fact.alias.as_str())
                            && edge.get("pkg").and_then(serde_json::Value::as_str)
                                == Some(fact.package_id.as_str())
                    });
                    if matches {
                        observed = true;
                        used |= fact.used;
                    }
                }
            }
            if !declaration.optional
                && declaration.target.is_none()
                && declaration.resolved_edges.is_empty()
            {
                identity_missing = true;
            }
        }
        if identity_missing {
            dependency.status = DependencyStatus::Incomplete;
            dependency.reason =
                "compiler extern could not be joined to an exact declaration/package identity"
                    .into();
        } else if all_inactive {
            dependency.status = DependencyStatus::Inactive;
            dependency.reason = "Cargo resolve metadata does not activate this optional/target declaration in the selected configurations".into();
        } else if observed && used {
            dependency.status = DependencyStatus::Used;
            dependency.reason =
                "compiler-resolved extern usage in the selected finite configurations".into();
        } else if observed {
            let activity = source_activity(dependency, &root, evidence, &checked_units, capture);
            classify_compiler_unused(dependency, activity);
        } else if gated && !checked_units.is_empty() {
            // Cargo passes `--extern` for exactly the dependencies it activated in
            // a compilation. `cargo metadata` unifies features workspace-wide, so
            // its resolve graph can list an optional/target dependency that the
            // actual (resolver 2) compilations never activated.
            dependency.status = DependencyStatus::Inactive;
            dependency.reason = "Cargo did not pass this optional/target dependency to any checked compilation; it is not activated in the selected configurations".into();
        } else {
            // An unconditional declaration absent from every compilation is an
            // unexplained gap, never absence proof.
            dependency.status = DependencyStatus::Incomplete;
            dependency.reason = "declaration has no applicable compiler extern observation in the selected configurations".into();
        }
    }
}

/// Keep compiler-unused declarations that are the only request for some feature
/// (or default features) of their resolved package: under Cargo's feature
/// unification, removing them would change the resolved build.
fn protect_unique_feature_requests(report: &mut MacheteReport, capture: &WorkspaceCompilerReport) {
    use super::verify::WorkspaceDependencyDeclaration;
    use std::collections::BTreeMap;
    let manifests = capture
        .required_units
        .iter()
        .map(|unit| {
            (
                unit.package_id.as_str(),
                report.root.join(&unit.owner_manifest),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let owns = |dependency: &super::MacheteDependency,
                declaration: &WorkspaceDependencyDeclaration| {
        let kind = match dependency.kind {
            DependencyKind::Normal => "normal",
            DependencyKind::Dev => "dev",
            DependencyKind::Build => "build",
        };
        manifests.get(declaration.owner_package_id.as_str()) == Some(&dependency.manifest_path)
            && declaration.alias == dependency.dependency
            && declaration.kind == kind
            && declaration.target == dependency.target
    };
    let unused = |declaration: &WorkspaceDependencyDeclaration| {
        report.dependencies.iter().any(|dependency| {
            dependency.status == DependencyStatus::Unused && owns(dependency, declaration)
        })
    };
    // Feature requests per (profile, resolved package) from declarations that stay.
    let mut requested: BTreeMap<(&str, &str), (BTreeSet<&str>, bool)> = BTreeMap::new();
    for declaration in capture.declarations.iter().filter(|d| !unused(d)) {
        for edge in &declaration.resolved_edges {
            if let Some(package) = edge["pkg"].as_str() {
                let entry = requested
                    .entry((declaration.profile.as_str(), package))
                    .or_default();
                entry
                    .0
                    .extend(declaration.features.iter().map(String::as_str));
                entry.1 |= declaration.enables_default_features;
            }
        }
    }
    let mut protected = Vec::new();
    for (index, dependency) in report.dependencies.iter().enumerate() {
        if dependency.status != DependencyStatus::Unused {
            continue;
        }
        let mut unique = BTreeSet::new();
        for declaration in capture.declarations.iter().filter(|d| owns(dependency, d)) {
            for edge in &declaration.resolved_edges {
                let Some(package) = edge["pkg"].as_str() else {
                    continue;
                };
                let empty = (BTreeSet::new(), false);
                let (features, default) = requested
                    .get(&(declaration.profile.as_str(), package))
                    .unwrap_or(&empty);
                unique.extend(
                    declaration
                        .features
                        .iter()
                        .filter(|feature| !features.contains(feature.as_str()))
                        .cloned(),
                );
                if declaration.enables_default_features && !default {
                    unique.insert("default".to_owned());
                }
            }
        }
        if !unique.is_empty() {
            protected.push((index, unique));
        }
    }
    for (index, unique) in protected {
        let dependency = &mut report.dependencies[index];
        dependency.status = DependencyStatus::Used;
        dependency.reason = format!(
            "only declaration requesting features {} of {}; removing it would change the resolved build even though no source uses it",
            unique.into_iter().collect::<Vec<_>>().join(", "),
            dependency.dependency_package
        );
    }
}

fn applicable_units<'a>(
    capture: &'a WorkspaceCompilerReport,
    owner: &'a std::path::Path,
    profile: &'a str,
    kind: DependencyKind,
) -> impl Iterator<Item = &'a super::verify::WorkspaceCompilerUnit> {
    capture.units.iter().filter(move |unit| {
        unit.scope.owner_manifest == owner
            && unit.scope.profile == profile
            && match kind {
                DependencyKind::Build => unit.scope.target_kinds.contains("custom-build"),
                DependencyKind::Dev => {
                    unit.scope.test
                        || unit
                            .scope
                            .target_kinds
                            .iter()
                            .any(|role| matches!(role.as_str(), "test" | "example" | "bench"))
                }
                DependencyKind::Normal => !unit.scope.target_kinds.contains("custom-build"),
            }
    })
}

fn classify_compiler_unused(dependency: &mut super::MacheteDependency, activity: SourceActivity) {
    match activity {
        SourceActivity::Exercised => {
            dependency.status = DependencyStatus::Unused;
            dependency.reason = "compiler explicitly reported this extern unused in every covered applicable unit; finite configurations only".into();
        }
        SourceActivity::ForwardsFeatures => {
            dependency.status = DependencyStatus::Used;
            dependency.reason = "manifest forwards Cargo features into this dependency; removing it would change the resolved build even though no source uses it".into();
        }
        SourceActivity::Inactive(condition) => {
            dependency.status = DependencyStatus::Inactive;
            dependency.reason = format!(
                "source references are compiled out of every checked unit ({condition}); used only in other configurations"
            );
        }
        SourceActivity::Undecided(condition) => {
            dependency.status = DependencyStatus::Incomplete;
            dependency.reason = format!(
                "compiler reported this extern unused, but source references under {condition} could not be decided for the checked units"
            );
        }
    }
}

/// Whether the declaration's source references were part of the checked compilations.
enum SourceActivity {
    /// Some reference was compiled with its cfg active (or no reference exists).
    Exercised,
    /// An active owner feature forwards features into the dependency (`name/feature`).
    ForwardsFeatures,
    /// Every reference was compiled out: its file or its cfg was inactive.
    Inactive(String),
    /// Some reference's cfg could not be decided for a compilation that included it.
    Undecided(String),
}

// Codegen-dependent built-ins whose values `rustc --print cfg` alone cannot settle.
const UNDECIDED_CFG_NAMES: &[&str] = &[
    "debug_assertions",
    "target_feature",
    "panic",
    "overflow_checks",
    "ub_checks",
    "relocation_model",
    "sanitize",
    "fmt_debug",
    "contract_checks",
];

/// The `--cfg` arguments (including `test` for harness builds) and `--target`
/// Cargo actually passed to one compilation.
fn cfg_arguments(
    unit: &super::verify::WorkspaceCompilerUnit,
) -> Option<(BTreeSet<String>, Option<String>)> {
    if unit.invocation.arguments_truncated {
        return None;
    }
    let mut active = BTreeSet::new();
    let mut target = None;
    let mut arguments = unit.invocation.arguments.iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--cfg" => {
                active.insert(arguments.next()?.clone());
            }
            "--target" => target = Some(arguments.next()?.clone()),
            "--test" => {
                active.insert("test".into());
            }
            other => {
                if let Some(value) = other.strip_prefix("--cfg=") {
                    active.insert(value.into());
                } else if let Some(value) = other.strip_prefix("--target=") {
                    target = Some(value.into());
                }
            }
        }
    }
    Some((active, target))
}

/// Exact cfg set of one compilation: rustc built-ins for its target plus the
/// `--cfg` arguments and test harness flag Cargo actually passed.
fn unit_cfgs(
    unit: &super::verify::WorkspaceCompilerUnit,
    capture: &WorkspaceCompilerReport,
) -> Option<BTreeSet<String>> {
    let (mut active, target) = cfg_arguments(unit)?;
    let target = target.or_else(|| capture.host_target.clone())?;
    // `--print cfg` reports default codegen settings, not this unit's.
    active.extend(
        capture
            .target_cfgs
            .get(&target)?
            .iter()
            .filter(|cfg| {
                let name = cfg.split('=').next().unwrap_or(cfg).trim();
                !UNDECIDED_CFG_NAMES.contains(&name)
            })
            .cloned(),
    );
    Some(active)
}

fn source_activity(
    dependency: &super::MacheteDependency,
    root: &std::path::Path,
    evidence: &[super::DependencyEvidence],
    units: &[&super::verify::WorkspaceCompilerUnit],
    capture: &WorkspaceCompilerReport,
) -> SourceActivity {
    use super::{ConditionValue, EvidenceKind, evaluate_in_compilation};
    let alias = &dependency.dependency;
    let owned = |item: &&super::DependencyEvidence| {
        item.manifest_path == dependency.manifest_path
            && item.alias == *alias
            && item.dependency_kind == dependency.kind
            && item.target == dependency.target
    };
    // Forwarding into the dependency's features changes the checked build
    // only when a forwarding owner feature is active in a checked compilation.
    let decided = |name: &str| !UNDECIDED_CFG_NAMES.contains(&name);
    let forwarding_active = evidence
        .iter()
        .filter(owned)
        .filter(|item| item.kind == EvidenceKind::FeatureForwarding)
        .any(|item| {
            units.iter().any(|unit| {
                // Owner features are decided by Cargo's `--cfg` arguments alone.
                let active = unit_cfgs(unit, capture)
                    .or_else(|| cfg_arguments(unit).map(|(active, _)| active));
                active.is_some_and(|active| {
                    item.conditions.iter().all(|condition| {
                        evaluate_in_compilation(condition, &active, &decided)
                            == ConditionValue::True
                    })
                })
            })
        });
    if forwarding_active {
        return SourceActivity::ForwardsFeatures;
    }
    let references = evidence
        .iter()
        .filter(owned)
        .filter(|item| {
            !matches!(
                item.kind,
                EvidenceKind::Feature | EvidenceKind::FeatureForwarding | EvidenceKind::Implicit
            )
        })
        .collect::<Vec<_>>();
    if references.is_empty() || units.is_empty() {
        return SourceActivity::Exercised;
    }
    let mut inactive = None;
    let mut undecided = None;
    for reference in references {
        let condition = if reference.conditions.is_empty() {
            "an unconditional reference".to_owned()
        } else {
            format!("cfg({})", reference.conditions.join(") + cfg("))
        };
        for unit in units {
            let compiled = unit
                .source_files
                .iter()
                .any(|file| root.join(file) == reference.file);
            if !compiled {
                inactive.get_or_insert_with(|| condition.clone());
                continue;
            }
            let Some(active) = unit_cfgs(unit, capture) else {
                undecided.get_or_insert_with(|| condition.clone());
                continue;
            };
            let value = reference
                .conditions
                .iter()
                .fold(ConditionValue::True, |value, condition| {
                    value.and(evaluate_in_compilation(condition, &active, &decided))
                });
            match value {
                ConditionValue::True => return SourceActivity::Exercised,
                ConditionValue::False => {
                    inactive.get_or_insert_with(|| condition.clone());
                }
                ConditionValue::Unknown => {
                    undecided.get_or_insert_with(|| condition.clone());
                }
            }
        }
    }
    match (undecided, inactive) {
        (Some(condition), _) => SourceActivity::Undecided(condition),
        (None, Some(condition)) => SourceActivity::Inactive(condition),
        (None, None) => SourceActivity::Exercised,
    }
}

fn retain_partial_usage(
    dependency: &mut super::MacheteDependency,
    owner: &std::path::Path,
    capture: &WorkspaceCompilerReport,
) {
    // Positive source usage remains valid even if another target never
    // compiled. Missing compiler absence proof cannot negate a use.
    if dependency.status != DependencyStatus::Used && !has_compiler_use(dependency, owner, capture)
    {
        dependency.status = DependencyStatus::Incomplete;
        dependency.reason = "compiler verification unfinished; see compiler coverage diagnostics (source evidence retained)".into();
    } else if dependency.status != DependencyStatus::Used {
        dependency.status = DependencyStatus::Used;
        dependency.reason =
            "compiler-resolved usage in a captured unit; other units remain unverified".into();
    }
}
