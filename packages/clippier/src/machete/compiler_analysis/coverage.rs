//! Explicit finite-unit coverage, separate from dependency-usage conclusions.
use super::super::verify::{VerificationStatus, WorkspaceCompilerReport, WorkspaceRequiredUnit};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Why a selected compilation requirement does or does not have accepted evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UnitCoverageState {
    /// Accepted compiler evidence exists for the requirement.
    Captured,
    /// A required compiler entry source is unavailable locally.
    SourceUnavailable,
    /// Compiler invocation evidence could not be interpreted safely.
    CaptureUnsupported,
    /// Cargo reported an error for this package in this configuration.
    BuildFailed,
    /// A package this unit's package depends on (directly or transitively, per
    /// the resolve graph) failed to build in this configuration.
    DependencyBlocked,
    /// Relevant input provenance was invalidated.
    EvidenceInvalidated,
    /// Capture exceeded a configured resource limit.
    ResourceLimited,
    /// Execution was cancelled before this requirement was captured.
    Cancelled,
    /// No accepted invocation or established cause exists for this requirement.
    NotReached,
}

/// A requirement and its exact observed coverage outcome, not an absence certificate.
#[derive(Debug, Clone, Serialize)]
pub struct UnitCoverage {
    /// Metadata-enumerated requirement; never removed merely because it failed.
    pub scope: WorkspaceRequiredUnit,
    /// Observed coverage disposition.
    pub state: UnitCoverageState,
    /// Indices into capture.blockers for same-package, same-profile failures.
    /// These are package-level associations, not proven target dependency chains.
    pub blocker_indices: Vec<usize>,
    /// Indices into `capture.rejected_invocations` with an explicit affected scope.
    pub rejected_invocation_indices: Vec<usize>,
    /// Failed packages this unit's package depends on, for `DependencyBlocked`.
    pub blocked_by: BTreeSet<String>,
}

/// Failed packages reachable from `package_id` through resolved dependency edges.
fn failed_dependencies(
    capture: &WorkspaceCompilerReport,
    profile: &str,
    package_id: &str,
) -> BTreeSet<String> {
    // Build-script failures may name only the package; resolve it by name.
    let failed = capture
        .blockers
        .iter()
        .filter(|blocker| blocker.profile == profile)
        .flat_map(|blocker| {
            let name = blocker.package.clone().unwrap_or_default();
            let ids = blocker.package_id.as_ref().map_or_else(
                || {
                    capture
                        .required_units
                        .iter()
                        .filter(|unit| Some(&unit.package) == blocker.package.as_ref())
                        .map(|unit| unit.package_id.clone())
                        .collect::<Vec<_>>()
                },
                |id| vec![id.clone()],
            );
            ids.into_iter().map(move |id| (id, name.clone()))
        })
        .collect::<BTreeMap<_, _>>();
    let mut edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for declaration in capture.declarations.iter().filter(|d| d.profile == profile) {
        for edge in &declaration.resolved_edges {
            if let Some(target) = edge["pkg"].as_str() {
                edges
                    .entry(declaration.owner_package_id.as_str())
                    .or_default()
                    .insert(target);
            }
        }
    }
    let mut seen = BTreeSet::from([package_id]);
    let mut pending = vec![package_id];
    let mut blocked = BTreeSet::new();
    while let Some(current) = pending.pop() {
        for next in edges.get(current).into_iter().flatten() {
            if seen.insert(next) {
                if let Some(name) = failed.get(*next) {
                    blocked.insert(if name.is_empty() {
                        (*next).to_owned()
                    } else {
                        name.clone()
                    });
                }
                pending.push(next);
            }
        }
    }
    blocked
}

pub(super) fn inventory(
    capture: &WorkspaceCompilerReport,
    sources: &super::super::source_availability::SourceAvailabilityReport,
) -> Vec<UnitCoverage> {
    capture
        .required_units
        .iter()
        .map(|scope| {
            let blocker_indices: Vec<_> = capture
                .blockers
                .iter()
                .enumerate()
                .filter(|(_, blocker)| {
                    blocker.profile == scope.profile
                        && (blocker.package_id.as_ref() == Some(&scope.package_id)
                            || (blocker.package_id.is_none()
                                && blocker.package.as_ref() == Some(&scope.package)))
                })
                .map(|(index, _)| index)
                .collect();
            let rejected_invocation_indices: Vec<_> = capture
                .rejected_invocations
                .iter()
                .enumerate()
                .filter(|(_, rejected)| rejected.affected_scopes.contains(scope))
                .map(|(index, _)| index)
                .collect();
            let captured = capture.units.iter().any(|unit| unit.scope == *scope);
            let mut blocked_by = if captured {
                BTreeSet::new()
            } else {
                failed_dependencies(capture, &scope.profile, &scope.package_id)
            };
            let state = if !capture.inputs_valid {
                UnitCoverageState::EvidenceInvalidated
            } else if captured {
                UnitCoverageState::Captured
            } else if super::super::source_availability::match_missing_path(
                sources,
                &scope.source_path,
            )
            .is_some()
                || blocker_indices
                    .iter()
                    .any(|index| capture.blockers[*index].code == "SOURCE_UNAVAILABLE")
            {
                UnitCoverageState::SourceUnavailable
            } else if !blocker_indices.is_empty() {
                UnitCoverageState::BuildFailed
            } else if !blocked_by.is_empty() {
                UnitCoverageState::DependencyBlocked
            } else if !rejected_invocation_indices.is_empty() {
                UnitCoverageState::CaptureUnsupported
            } else if capture
                .commands
                .iter()
                .any(|command| matches!(command.status, VerificationStatus::Cancelled))
            {
                UnitCoverageState::Cancelled
            } else if capture.commands.iter().any(|command| {
                matches!(command.status, VerificationStatus::TimedOut) || command.output_truncated
            }) {
                UnitCoverageState::ResourceLimited
            } else {
                UnitCoverageState::NotReached
            };
            if state != UnitCoverageState::DependencyBlocked {
                blocked_by.clear();
            }
            UnitCoverage {
                scope: scope.clone(),
                state,
                blocker_indices,
                rejected_invocation_indices,
                blocked_by,
            }
        })
        .collect()
}
