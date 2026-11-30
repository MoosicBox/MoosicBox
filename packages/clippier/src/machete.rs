//! Native, conservative unused-dependency analysis.
//!
//! Source discovery and removal planning never invoke Cargo or access the network.
//! The explicit compiler-backed API executes an isolated offline capture. A plan
//! owns its evidence; apply rechecks that evidence and preserves the lockfile.
mod apply;
pub mod audit;
#[cfg(feature = "machete-verify")]
mod compiler_analysis;
#[cfg(feature = "machete-verify")]
pub use compiler_analysis::{
    CompilerAnalysis, UnitCoverage, UnitCoverageState, analyze_machete_with_compiler,
    analyze_machete_with_compiler_progress,
};
mod conditions;
mod discover;
mod evidence;
pub mod generated;
mod metadata;
mod module_graph;
mod resolution;
mod source;
pub mod source_availability;
#[cfg(feature = "machete-verify")]
pub mod verify;
pub use conditions::{
    AnalysisProfile, ConditionValue, evaluate_condition, evaluate_in_compilation,
};
pub use evidence::{AnalysisCoverage, DependencyEvidence, EvidenceKind};
pub use metadata::MacheteMetadata;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

pub use apply::apply_machete_plan;
#[cfg(feature = "machete-verify")]
pub use discover::load_verification_options;
pub use discover::{analyze_machete, audit_machete, plan_machete, plan_machete_with_progress};

/// Error returned by discovery, planning and checked publication.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Cargo dependency section, including target-specific occurrences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DependencyKind {
    /// Available to production and development targets.
    Normal,
    /// Available to tests, examples and benchmarks.
    Dev,
    /// Available to the build script.
    Build,
}
impl DependencyKind {
    const fn section(self) -> &'static str {
        match self {
            Self::Normal => "dependencies",
            Self::Dev => "dev-dependencies",
            Self::Build => "build-dependencies",
        }
    }
}

/// Read-only analysis milestones, emitted synchronously as actual work completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacheteProgress {
    /// Directory and manifest discovery is starting.
    Discovering,
    /// Discovery completed; count includes packages later excluded by selectors.
    Discovered {
        /// Number of discovered package manifests.
        packages: usize,
    },
    /// Compiler preparation or command observation, including periodic heartbeats.
    Compiler {
        /// Current execution stage; not a claim that compilation succeeded.
        phase: String,
    },
    /// A selected package has finished analysis, before global plan validation.
    PackageAnalyzed {
        /// Cargo package name.
        package: String,
        /// Number of selected declarations classified unused.
        unused: usize,
        /// Whether this package has no unresolved analysis limitations.
        complete: bool,
    },
}

/// Resource budgets for non-executing declarative macro analysis.
/// Exhaustion retains an explicit coverage gap, never a proof of absence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct MacroExpansionLimits {
    /// Maximum nested expansion depth.
    pub max_depth: usize,
    /// Maximum cumulative emitted token-tree nodes per source analysis.
    pub max_tokens: usize,
    /// Maximum expansion attempts per source analysis.
    pub max_expansions: usize,
}

impl Default for MacroExpansionLimits {
    fn default() -> Self {
        Self {
            max_depth: 32,
            max_tokens: 1_000_000,
            max_expansions: 10_000,
        }
    }
}

/// Read-only selectors. Empty lists select all; strings are glob patterns.
#[derive(Debug, Clone)]
pub struct MacheteOptions {
    /// Cargo.toml or its directory; defaults to the current directory.
    pub manifest_path: Option<PathBuf>,
    /// Explicit clippier.toml layer; relative paths resolve from the current directory.
    pub config_path: Option<PathBuf>,
    /// Explicitly supplied Cargo metadata; never invokes Cargo in the engine.
    pub metadata: Option<MacheteMetadata>,
    /// Explicitly captured generated source; never runs generators during analysis.
    pub generated: Option<generated::GeneratedEvidence>,
    /// Named finite profile from layered configuration.
    pub profile: Option<String>,
    /// Structural scope analysis; enabled by default. Disabling it cannot authorize removal.
    pub precision: bool,
    /// Optional deterministic audit review date in YYYY-MM-DD format; no clock is read.
    pub review_date: Option<String>,
    /// Override ignore-file traversal; config directory exclusions still apply.
    pub no_ignore: Option<bool>,
    /// Package-name patterns.
    pub packages: Vec<String>,
    /// Dependency-key or actual package-name patterns.
    pub dependencies: Vec<String>,
    /// Package-name patterns to exclude.
    pub exclude: Vec<String>,
    /// Dependency kinds to inspect; empty defaults to NORMAL and BUILD.
    pub kinds: Vec<DependencyKind>,
}

impl Default for MacheteOptions {
    fn default() -> Self {
        Self {
            manifest_path: None,
            config_path: None,
            metadata: None,
            generated: None,
            profile: None,
            precision: true,
            review_date: None,
            no_ignore: None,
            packages: Vec::new(),
            dependencies: Vec::new(),
            exclude: Vec::new(),
            kinds: Vec::new(),
        }
    }
}

/// Configuration read exclusively from the `machete` table in clippier.toml.
///
/// Layers accumulate ignored names/directories and rules; nonempty child selectors
/// replace parent selectors. Directory patterns are relative to their declaring file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct MacheteConfig {
    /// Disable .gitignore/.ignore filtering; None inherits the parent policy.
    pub no_ignore: Option<bool>,
    /// Dependency-key or package-name ignore patterns.
    pub ignored: Vec<String>,
    /// Declaring-directory-relative subtree paths or glob patterns.
    pub ignored_dirs: Vec<String>,
    /// Package-name selection patterns.
    pub packages: Vec<String>,
    /// Dependency-name selection patterns.
    pub dependencies: Vec<String>,
    /// Package-name exclusion patterns.
    pub exclude: Vec<String>,
    /// Selected dependency kinds; empty defaults to NORMAL and BUILD.
    pub kinds: Vec<DependencyKind>,
    /// Additional scoped ignore rules.
    pub rules: Vec<MacheteRule>,
    /// Named finite environments, selected explicitly with analysis options.
    pub profiles: BTreeMap<String, AnalysisProfile>,
    /// Nearest-layer resource budgets for static macro analysis.
    pub macro_expansion: Option<MacroExpansionLimits>,
    /// Generated evidence JSON, relative to the declaring config file's directory.
    /// Explicit analysis evidence overrides this path; missing captures add no usage.
    /// The capture and producer fingerprints are snapshotted without executing them.
    pub evidence_path: Option<PathBuf>,
    /// Optional explicit-execution verification policy, inherited by nearest layer.
    #[cfg(feature = "machete-verify")]
    pub verification: Option<verify::VerificationOptions>,
}

/// A rule applies when both nonempty selectors match; it only adds ignores.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct MacheteRule {
    /// Package-name patterns (empty means all).
    pub packages: Vec<String>,
    /// Dependency-name patterns (empty means all).
    pub dependencies: Vec<String>,
    /// Additional ignored dependency patterns.
    pub ignored: Vec<String>,
    /// Additional declaring-directory-relative ignored subtrees.
    pub ignored_dirs: Vec<String>,
    /// Human-maintained justification for this scoped suppression.
    pub reason: Option<String>,
    /// Optional YYYY-MM-DD review deadline (auditing never consults the clock).
    pub review_after: Option<String>,
}

/// Conservative classification; only `Unused` occurrences may be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DependencyStatus {
    /// A source, feature, or implicit tool reference exists.
    Used,
    /// No reference was found in the inspected source inventory.
    Unused,
    /// Explicitly ignored by configuration.
    Ignored,
    /// Excluded by a selector.
    Skipped,
    /// Declared but not activated in any selected compiler configuration.
    /// This is not evidence that it is removable in other configurations.
    Inactive,
    /// Source evidence cannot justify a removal.
    Incomplete,
}

/// An exact Cargo dependency declaration.
#[derive(Debug, Clone, Serialize)]
pub struct MacheteDependency {
    /// Owning package name.
    pub package: String,
    /// Absolute package manifest.
    pub manifest_path: PathBuf,
    /// Dependency key (possibly an alias).
    pub dependency: String,
    /// Actual dependency package name.
    pub dependency_package: String,
    /// Cargo dependency kind.
    pub kind: DependencyKind,
    /// Cargo target predicate, if any.
    pub target: Option<String>,
    /// Whether this occurrence inherits workspace ownership.
    pub workspace: bool,
    /// Classification.
    pub status: DependencyStatus,
    /// Human-readable evidence or exclusion explanation.
    pub reason: String,
}

/// Per-source macro expansion coverage, including unresolved invocation origins.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct MacroExpansionCoverage {
    /// Source file containing the invocation.
    pub file: PathBuf,
    /// Lexical scope identity within this source parse.
    pub scope: usize,
    /// One-based source line.
    pub line: usize,
    /// One-based source column.
    pub column: usize,
    /// Macro path as written at the invocation.
    pub name: String,
    /// Whether supported language semantics were resolved without expansion gaps.
    pub resolved: bool,
    /// Explanation of the supported semantics or remaining blocker.
    pub reason: String,
}

/// Stable, serializable analysis/application result.
#[derive(Debug, Clone, Serialize)]
pub struct MacheteReport {
    /// Workspace or standalone package directory.
    pub root: PathBuf,
    /// Deterministically ordered declarations.
    pub dependencies: Vec<MacheteDependency>,
    /// Structured observations, owned by individual dependency declarations.
    pub evidence: Vec<DependencyEvidence>,
    /// Macro coverage with exact origins; unresolved expansions are not inferred usage.
    pub macro_coverage: Vec<MacroExpansionCoverage>,
    /// Local submodule source observations, not a completeness or usage verdict.
    pub source_availability: source_availability::SourceAvailabilityReport,
    /// Scope and explicit limitations of this analysis.
    pub coverage: AnalysisCoverage,
    /// Finite compiler evidence, separate from universal source/removal coverage.
    #[cfg(feature = "machete-verify")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compiler: Option<Box<CompilerAnalysis>>,
    /// Ordered diagnostics explaining incomplete evidence.
    pub diagnostics: Vec<String>,
    /// False for hard inventory failures or selected candidates with uncertain evidence.
    /// Deferred expansion alone is advisory when every declaration is used/ignored.
    pub complete: bool,
    /// True only after successful checked publication.
    pub applied: bool,
    /// This engine always preserves Cargo.lock without running resolution.
    pub lockfile_preserved: bool,
}

impl MacheteReport {
    /// Keep one copy of each exact fact, retaining distinct owners, contexts and provenance.
    pub(super) fn canonicalize_evidence(&mut self) {
        self.evidence.sort_unstable();
        self.evidence.dedup();
    }

    /// Whether any selected declaration has no observed reference.
    #[must_use]
    pub fn has_unused(&self) -> bool {
        self.dependencies
            .iter()
            .any(|dependency| dependency.status == DependencyStatus::Unused)
    }
}

/// A formatting-preserving exact file replacement.
#[derive(Debug, Clone, Serialize)]
pub struct MacheteChange {
    /// Absolute manifest path.
    pub path: PathBuf,
    /// Expected original bytes (UTF-8).
    pub before: String,
    /// Exact planned bytes (UTF-8).
    pub after: String,
}

/// Immutable removal plan. Construct only through [`plan_machete`].
#[derive(Debug, Clone, Serialize)]
pub struct MachetePlan {
    /// Analysis that justifies these changes.
    pub report: MacheteReport,
    /// Exact replacements, sorted by path.
    pub changes: Vec<MacheteChange>,
    #[serde(skip)]
    pub(crate) snapshots: BTreeMap<PathBuf, Option<Vec<u8>>>,
    #[serde(skip)]
    pub(crate) directories: BTreeMap<PathBuf, Vec<PathBuf>>,
    #[serde(skip)]
    pub(crate) sealed_changes: Vec<(PathBuf, String, String)>,
    #[serde(skip)]
    pub(crate) complete: bool,
}
