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
        let mut identity_missing = declarations.is_empty();
        let mut all_inactive = !declarations.is_empty();
        for declaration in declarations {
            all_inactive &= declaration.resolved_edges.is_empty()
                && (declaration.optional || declaration.target.is_some());
            let units = capture.units.iter().filter(|unit| {
                unit.scope.owner_manifest == owner
                    && unit.scope.profile == declaration.profile
                    && match dependency.kind {
                        DependencyKind::Build => unit.scope.target_kinds.contains("custom-build"),
                        DependencyKind::Dev => {
                            unit.scope.test
                                || unit.scope.target_kinds.iter().any(|role| {
                                    matches!(role.as_str(), "test" | "example" | "bench")
                                })
                        }
                        DependencyKind::Normal => !unit.scope.target_kinds.contains("custom-build"),
                    }
            });
            for unit in units {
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
        } else if observed {
            dependency.status = if used {
                DependencyStatus::Used
            } else {
                DependencyStatus::Unused
            };
            dependency.reason = if used { "compiler-resolved extern usage in the selected finite configurations" } else { "compiler explicitly reported this extern unused in every covered applicable unit; finite configurations only" }.into();
        } else {
            // No extern observation is never absence proof. Optional/target gates
            // require exact activation evidence before they can be called inactive.
            dependency.status = DependencyStatus::Incomplete;
            dependency.reason = "declaration has no applicable compiler extern observation in the selected configurations".into();
        }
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
