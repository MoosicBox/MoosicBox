//! Findings-first terminal presentation and stable coverage categories.
use super::semantic::{Document, Role};
use super::{BoxError, DependencyStatus, MacheteReport};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
};

#[derive(Serialize)]
pub(super) struct CoverageGroup {
    pub code: &'static str,
    pub description: &'static str,
    pub occurrences: usize,
    pub packages: BTreeSet<String>,
}

pub(super) fn coverage_groups(report: &MacheteReport) -> Vec<CoverageGroup> {
    // Each package directory (with a trailing separator) once, not per declaration.
    let mut directories: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for dependency in &report.dependencies {
        if let Some(parent) = dependency.manifest_path.parent() {
            directories
                .entry(format!("{}/", parent.display()))
                .or_default()
                .insert(dependency.package.as_str());
        }
    }
    let mut groups = BTreeMap::new();
    for diagnostic in &report.diagnostics {
        let (code, description) = if diagnostic.starts_with("advisory:") {
            ("ADVISORY", "Additional source-analysis context")
        } else if diagnostic.contains("glob import")
            || diagnostic.contains("namespace")
            || diagnostic.contains("imported alias")
        {
            (
                "SOURCE_RESOLUTION",
                "Source names could not be resolved without compiler coverage",
            )
        } else if diagnostic.contains("macro") || diagnostic.contains("attribute") {
            (
                "MACRO_COVERAGE",
                "Macro-generated references remain unresolved",
            )
        } else if diagnostic.contains("inventory") || diagnostic.contains("invalidated") {
            (
                "INPUT_PROVENANCE",
                "Input provenance changed or could not be verified",
            )
        } else if diagnostic.contains("compiler")
            || diagnostic.contains("Compiler")
            || diagnostic.contains("wrapper")
            || diagnostic.contains("metadata")
        {
            (
                "COMPILER_COVERAGE",
                "Compiler capture was unsuccessful or incomplete",
            )
        } else {
            (
                "OTHER_LIMITATION",
                "Other analysis limitations; inspect the original diagnostics",
            )
        };
        let group = groups.entry(code).or_insert_with(|| CoverageGroup {
            code,
            description,
            occurrences: 0,
            packages: BTreeSet::new(),
        });
        group.occurrences += 1;
        for (directory, packages) in &directories {
            if diagnostic.contains(directory.as_str()) {
                group
                    .packages
                    .extend(packages.iter().map(|package| (*package).to_owned()));
            }
        }
    }
    groups.into_values().collect()
}

pub(super) fn render(out: &mut impl Write, report: &MacheteReport) -> Result<(), BoxError> {
    document(report)?.render(out, false)?;
    Ok(())
}

pub(super) fn document(report: &MacheteReport) -> Result<Document, BoxError> {
    let mut out = Document::default();
    compose(&mut out, report)?;
    Ok(out)
}

fn compose(out: &mut Document, report: &MacheteReport) -> Result<(), BoxError> {
    let candidates: Vec<_> = report
        .dependencies
        .iter()
        .filter(|d| d.status == DependencyStatus::Unused)
        .collect();
    let packages = candidates
        .iter()
        .map(|d| &d.package)
        .collect::<BTreeSet<_>>()
        .len();
    let unresolved = report
        .dependencies
        .iter()
        .filter(|d| d.status == DependencyStatus::Incomplete)
        .count();
    render_status(out, report)?;
    out.role(Role::Candidate);
    writeln!(
        out,
        "{} dependency candidates across {packages} packages · {unresolved} declarations unresolved",
        candidates.len()
    )?;
    out.role(Role::Context);
    #[cfg(feature = "machete-verify")]
    super::render_compiler_scope(out, report)?;
    if !report.applied {
        writeln!(
            out,
            "No files changed. Candidates are not validated removal edits."
        )?;
    }
    render_source_availability(out, report)?;
    render_candidates(out, report)?;
    #[cfg(feature = "machete-verify")]
    render_blockers(out, report)?;
    out.role(Role::Warning);
    if unresolved > 0 {
        writeln!(out, "\nWARNING: Unverified dependencies (not removable):")?;
        for dependency in report
            .dependencies
            .iter()
            .filter(|d| d.status == DependencyStatus::Incomplete)
        {
            writeln!(
                out,
                "  {} / {} — {}",
                dependency.package, dependency.dependency, dependency.reason
            )?;
        }
    }
    if !report.diagnostics.is_empty() {
        writeln!(
            out,
            "\nCoverage: {} recorded limitations/context entries (not additional unused dependencies).",
            report.diagnostics.len()
        )?;
        for group in coverage_groups(report) {
            writeln!(
                out,
                "  {}: {} — {}{}",
                group.code,
                group.occurrences,
                group.description,
                if group.packages.is_empty() {
                    String::new()
                } else {
                    format!(" ({} packages)", group.packages.len())
                }
            )?;
        }
        writeln!(
            out,
            "  These gaps constrain absence conclusions; original diagnostics are retained."
        )?;
    }
    out.role(Role::Context);
    writeln!(
        out,
        "\nNext: inspect a candidate's evidence and uncovered targets in the saved report."
    )?;
    if !report.complete {
        out.role(Role::Warning);
        writeln!(
            out,
            "Incomplete coverage blocks apply. Exit 2 reports incomplete analysis, not a clean workspace."
        )?;
    }
    out.role(Role::Context);
    writeln!(
        out,
        "Compiler findings cover selected configurations only; they do not authorize global removal."
    )?;
    Ok(())
}

fn render_candidates(out: &mut Document, report: &MacheteReport) -> Result<(), BoxError> {
    let candidates: Vec<_> = report
        .dependencies
        .iter()
        .filter(|d| d.status == DependencyStatus::Unused)
        .collect();
    out.role(if candidates.is_empty() {
        if report.complete {
            Role::Success
        } else {
            Role::Warning
        }
    } else {
        Role::Candidate
    });
    if candidates.is_empty() {
        writeln!(
            out,
            "\nNo unused dependencies identified{}",
            if report.complete {
                "."
            } else {
                " (analysis incomplete)."
            }
        )?;
    } else {
        let compiler = {
            #[cfg(feature = "machete-verify")]
            {
                report.compiler.is_some()
            }
            #[cfg(not(feature = "machete-verify"))]
            {
                false
            }
        };
        if compiler {
            writeln!(
                out,
                "\nUnused in checked configuration (review before removal):"
            )?;
        } else {
            writeln!(out, "\nSource-analysis candidates (review before removal):")?;
        }
        let mut manifests: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for dependency in candidates {
            manifests
                .entry(&dependency.manifest_path)
                .or_default()
                .push(dependency);
        }
        for (manifest, dependencies) in manifests {
            writeln!(
                out,
                "  {} — {}",
                manifest
                    .strip_prefix(&report.root)
                    .unwrap_or(manifest)
                    .display(),
                dependencies[0].package
            )?;
            let mut row = String::from("    ");
            for dependency in dependencies {
                let kind = match dependency.kind {
                    super::DependencyKind::Normal => "dependencies",
                    super::DependencyKind::Dev => "dev",
                    super::DependencyKind::Build => "build",
                };
                let label = format!(
                    "{} [{kind}]{}",
                    dependency.dependency,
                    dependency
                        .target
                        .as_ref()
                        .map_or(String::new(), |target| format!(" ({target})"))
                );
                if row.len() > 4 && row.len() + label.len() + 2 > 96 {
                    writeln!(out, "{row}")?;
                    row = String::from("    ");
                }
                if row.len() > 4 {
                    row.push_str(", ");
                }
                row.push_str(&label);
            }
            if row.len() > 4 {
                writeln!(out, "{row}")?;
            }
        }
    }
    Ok(())
}

fn render_source_availability(out: &mut Document, report: &MacheteReport) -> Result<(), BoxError> {
    use clippier::machete::source_availability::SourceContentState;
    let unavailable: Vec<_> = report
        .source_availability
        .entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.content,
                SourceContentState::Absent
                    | SourceContentState::Empty
                    | SourceContentState::Broken
                    | SourceContentState::UnsafePath
            )
        })
        .collect();
    if !unavailable.is_empty() {
        out.role(Role::Warning);
        writeln!(
            out,
            "\nWARNING: Local source availability (no submodules fetched):"
        )?;
        for entry in unavailable.iter().take(8) {
            writeln!(out, "  {} — {:?}", entry.path.display(), entry.content)?;
        }
        writeln!(
            out,
            "  Available sources and independent compiler units are still analyzed."
        )?;
        writeln!(
            out,
            "  These paths alone do not prove which packages require them; exact build associations are recorded separately."
        )?;
    }
    #[cfg(feature = "machete-verify")]
    if let Some(compiler) = &report.compiler
        && !compiler.capture.scope_reductions.is_empty()
    {
        out.role(Role::Warning);
        writeln!(
            out,
            "  Excluded from compiler capture (sources unavailable; scratch workspace only):"
        )?;
        for reduction in &compiler.capture.scope_reductions {
            writeln!(
                out,
                "    {} — {}",
                reduction.path.display(),
                reduction.reason
            )?;
        }
    }
    #[cfg(feature = "machete-verify")]
    if let Some(compiler) = &report.compiler {
        let mut counts = BTreeMap::new();
        for unit in &compiler.unit_coverage {
            *counts.entry(format!("{:?}", unit.state)).or_insert(0usize) += 1;
        }
        out.role(Role::Context);
        for (state, count) in counts {
            writeln!(out, "  Compiler units {state}: {count}")?;
        }
        // Failed compilations are already reported as build blockers.
        let (failed, uninterpreted): (Vec<_>, Vec<_>) = compiler
            .capture
            .rejected_invocations
            .iter()
            .partition(|rejected| {
                rejected.reason == clippier::machete::verify::FAILED_INVOCATION_REASON
            });
        if !uninterpreted.is_empty() {
            out.role(Role::Warning);
            writeln!(
                out,
                "WARNING: {} compiler captures could not be interpreted; exact affected units and bounded invocation evidence are in the saved report.",
                uninterpreted.len()
            )?;
        }
        if !failed.is_empty() {
            writeln!(
                out,
                "  {} compiler invocations failed; see the build blockers below.",
                failed.len()
            )?;
        }
    }
    Ok(())
}

/// A blocker attributed (explicitly or by location) to unavailable local source.
#[cfg(feature = "machete-verify")]
fn source_related(blocker: &clippier::machete::verify::CompilerBlocker) -> bool {
    blocker.code == "SOURCE_UNAVAILABLE" || !blocker.possibly_related_sources.is_empty()
}

/// Packages whose units could not compile, and declarations owned by them.
#[cfg(feature = "machete-verify")]
fn blocked_packages(report: &MacheteReport) -> (BTreeSet<String>, usize) {
    use clippier::machete::UnitCoverageState;
    let Some(compiler) = &report.compiler else {
        return (BTreeSet::new(), 0);
    };
    let packages = compiler
        .unit_coverage
        .iter()
        .filter(|unit| {
            matches!(
                unit.state,
                UnitCoverageState::BuildFailed
                    | UnitCoverageState::DependencyBlocked
                    | UnitCoverageState::SourceUnavailable
            )
        })
        .map(|unit| unit.scope.package.clone())
        .collect::<BTreeSet<_>>();
    let declarations = report
        .dependencies
        .iter()
        .filter(|dependency| {
            packages.contains(&dependency.package)
                && !matches!(
                    dependency.status,
                    DependencyStatus::Ignored | DependencyStatus::Skipped
                )
        })
        .count();
    (packages, declarations)
}

#[cfg(feature = "machete-verify")]
fn render_blockers(out: &mut Document, report: &MacheteReport) -> Result<(), BoxError> {
    #[cfg(feature = "machete-verify")]
    if let Some(compiler) = &report.compiler {
        let has_errors = compiler
            .capture
            .blockers
            .iter()
            .any(|blocker| !source_related(blocker));
        out.role(if has_errors {
            Role::Error
        } else {
            Role::Warning
        });
        if !compiler.capture.blockers.is_empty() {
            writeln!(
                out,
                "\n{}: Build blockers (independent completed units retained):",
                if has_errors { "ERROR" } else { "WARNING" }
            )?;
            for blocker in compiler.capture.blockers.iter().take(5) {
                out.role(if source_related(blocker) {
                    Role::Warning
                } else {
                    Role::Error
                });
                writeln!(
                    out,
                    "  {} · {} · {}",
                    blocker.code,
                    blocker.package.as_deref().unwrap_or("Cargo/build script"),
                    blocker.profile
                )?;
                if let Some(location) = &blocker.location {
                    writeln!(out, "    {location}")?;
                }
                if !blocker.possibly_related_sources.is_empty() {
                    writeln!(
                        out,
                        "    Likely cause: unavailable local source {} inside this package (inferred from location; raw error below)",
                        blocker
                            .possibly_related_sources
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )?;
                }
                for line in blocker.message.lines().take(9) {
                    writeln!(out, "    {line}")?;
                }
            }
            if compiler.capture.blockers.len() > 5 {
                writeln!(
                    out,
                    "  {} additional blockers in the saved report.",
                    compiler.capture.blockers.len() - 5
                )?;
            }
            let (packages, declarations) = blocked_packages(report);
            if !packages.is_empty() {
                out.role(Role::Context);
                let blocked = compiler
                    .unit_coverage
                    .iter()
                    .flat_map(|unit| unit.blocked_by.iter())
                    .collect::<BTreeSet<_>>();
                writeln!(
                    out,
                    "  Not compiled: {} ({} declarations keep source-only verdicts){}",
                    packages.iter().cloned().collect::<Vec<_>>().join(", "),
                    declarations,
                    if blocked.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; dependents blocked by {}",
                            blocked
                                .iter()
                                .map(|name| name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                )?;
            }
        }
        out.role(Role::Warning);
        for diagnostic in compiler
            .capture
            .diagnostics
            .iter()
            .filter(|d| d.starts_with("Compiler evidence invalidated"))
        {
            writeln!(out, "  {diagnostic}")?;
        }
    }
    Ok(())
}

fn render_status(out: &mut Document, report: &MacheteReport) -> Result<(), BoxError> {
    let failed = {
        #[cfg(feature = "machete-verify")]
        {
            report.compiler.as_ref().is_some_and(|compiler| {
                compiler
                    .capture
                    .blockers
                    .iter()
                    .any(|blocker| !source_related(blocker))
            })
        }
        #[cfg(not(feature = "machete-verify"))]
        {
            false
        }
    };
    out.role(if failed {
        Role::Error
    } else if !report.complete {
        Role::Warning
    } else if report
        .dependencies
        .iter()
        .any(|d| d.status == DependencyStatus::Unused)
    {
        Role::Candidate
    } else {
        Role::Success
    });
    let source_blocked = {
        #[cfg(feature = "machete-verify")]
        {
            blocked_packages(report).0.len()
                + report
                    .compiler
                    .as_ref()
                    .map_or(0, |compiler| compiler.capture.scope_reductions.len())
        }
        #[cfg(not(feature = "machete-verify"))]
        {
            0
        }
    };
    let incomplete = if source_blocked > 0 {
        format!(
            "INCOMPLETE — {source_blocked} package(s) could not compile without unavailable local source; all other findings are compiler-checked"
        )
    } else {
        "WARNING — findings with incomplete coverage".to_owned()
    };
    writeln!(
        out,
        "Machete — {}",
        if failed {
            "ERROR — compiler verification failed; partial findings retained"
        } else if report.applied {
            "changes applied"
        } else if report.complete {
            "analysis complete"
        } else {
            incomplete.as_str()
        }
    )?;
    Ok(())
}
