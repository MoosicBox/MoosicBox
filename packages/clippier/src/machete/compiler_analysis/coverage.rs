//! Explicit finite-unit coverage, separate from dependency-usage conclusions.
use super::super::verify::{VerificationStatus, WorkspaceCompilerReport, WorkspaceRequiredUnit};
use serde::Serialize;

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
            let state = if !capture.inputs_valid {
                UnitCoverageState::EvidenceInvalidated
            } else if capture.units.iter().any(|unit| unit.scope == *scope) {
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
            UnitCoverage {
                scope: scope.clone(),
                state,
                blocker_indices,
                rejected_invocation_indices,
            }
        })
        .collect()
}
