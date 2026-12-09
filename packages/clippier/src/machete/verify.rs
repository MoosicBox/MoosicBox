//! Compiler checks in disposable complete project copies.
//!
//! The workspace backend prepares one copy and sanitized offline Cargo cache per
//! invocation. Copies are not an OS sandbox: build scripts and proc macros run
//! with caller privileges. Finite compiler coverage never authorizes global removal.

mod externs;
mod invocations;
pub use invocations::{CompilerInvocation, FAILED_INVOCATION_REASON, RejectedCompilerInvocation};
mod workspace;
use super::{
    BoxError, MacheteOptions, MachetePlan,
    apply::{validate_evidence, validate_plan},
    discover::plan_machete_candidates,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
pub use workspace::{
    CompilerBlocker, CompilerSysrootExtern, ScopeReduction, WorkspaceCompilerOptions,
    WorkspaceCompilerReport, WorkspaceCompilerUnit, WorkspaceDependencyDeclaration,
    WorkspaceRequiredUnit, capture_workspace_dependencies,
    capture_workspace_dependencies_with_progress,
};

/// Directory, inside the isolation directory, of per-unit evidence records kept
/// for replay when Cargo reports a workspace unit fresh.
pub(super) const RECORD_STORE: &str = "records-v1";

/// Declared Cargo operations; no shell or caller-supplied command-line fragments.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VerificationOperation {
    /// Type check without linking.
    #[default]
    Check,
    /// Compile selected targets without running tests.
    TestNoRun,
    /// Compile selected targets.
    Build,
}

/// One finite compiler configuration. It is not universal dependency absence proof.
#[allow(clippy::struct_excessive_bools)] // Independent Cargo command switches, not mutually exclusive states.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VerificationProfile {
    /// Unique human-readable coverage label.
    pub name: String,
    /// Declared Cargo operation.
    pub operation: VerificationOperation,
    /// Exact Cargo package names; empty selects workspace defaults.
    pub packages: Vec<String>,
    /// Exact feature names.
    pub features: Vec<String>,
    /// Disable default features.
    pub no_default_features: bool,
    /// Enable all features (mutually exclusive with explicit features).
    pub all_features: bool,
    /// Include all Cargo target kinds.
    pub all_targets: bool,
    /// Explicit installed target triple, if any; never installs one.
    pub target: Option<String>,
    /// Use Cargo's release profile.
    pub release: bool,
}

/// Isolation directory reuse for workspace capture.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceCache {
    /// Keep the isolated Cargo home and target directory in a private
    /// per-checkout directory under the system temporary directory
    /// (`clippier-machete-<hash>`) so dependency builds are reused across runs.
    /// Workspace members always recompile; compiler evidence is never reused.
    #[default]
    Persistent,
    /// Use a fresh temporary directory for every run.
    Temporary,
}

/// Execution policy. Default is non-executing and must be deliberately changed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VerificationOptions {
    /// Acknowledge execution of untrusted project build scripts/proc macros.
    pub allow_execution: bool,
    /// Absolute real Cargo binary, not a rustup proxy or shell wrapper.
    pub cargo_path: PathBuf,
    /// Absolute real rustc binary from the same selected installed toolchain.
    pub rustc_path: PathBuf,
    /// Optional explicitly selected native linker for build scripts and proc macros.
    /// Passed as a single encoded rustc option alongside caller compiler flags.
    pub linker_path: Option<PathBuf>,
    /// Native build utilities, including C/C++ tools, make, Perl, shell,
    /// coreutils, awk, sed, Python, Git and JavaScript tools; values are canonical executables.
    pub native_tools: BTreeMap<String, PathBuf>,
    /// Selected finite configurations; at least one is required.
    pub profiles: Vec<VerificationProfile>,
    /// Check the complete removal set.
    pub combined: bool,
    /// Also check each manifest change in isolation (not each dependency in a manifest).
    pub individual: bool,
    /// Per-command deadline in milliseconds.
    pub timeout_ms: u64,
    /// Workspace capture only: where the isolated Cargo home and target live.
    pub cache: WorkspaceCache,
    /// Optional stall deadline: stop a command once Cargo reports no completed
    /// artifact for this many milliseconds, independent of total elapsed time.
    pub idle_timeout_ms: Option<u64>,
    /// Retained bytes per output stream; excess bytes are drained and discarded.
    pub max_output_bytes: usize,
    /// Retained metadata JSON bytes; independent of compiler diagnostic streams.
    pub max_metadata_bytes: usize,
    /// Optional per-process virtual-memory ceiling in bytes (Linux only).
    /// Applied before Cargo starts and inherited by compiler/build-script children.
    pub max_memory_bytes: Option<u64>,
    /// Optional compiler recursion limit injected into compilation units (nightly).
    /// Conflicting source attributes are compiler errors, not silently rewritten.
    pub macro_recursion_limit: Option<usize>,
    /// Bounded input provenance for compiler expansion captures.
    pub expansion_limits: MacroExpansionLimits,
}
impl Default for VerificationOptions {
    fn default() -> Self {
        Self {
            allow_execution: false,
            cargo_path: PathBuf::new(),
            rustc_path: PathBuf::new(),
            linker_path: None,
            native_tools: BTreeMap::new(),
            profiles: Vec::new(),
            combined: true,
            individual: false,
            timeout_ms: 120_000,
            cache: WorkspaceCache::Persistent,
            idle_timeout_ms: None,
            max_output_bytes: 64 * 1024,
            max_metadata_bytes: 16 * 1024 * 1024,
            max_memory_bytes: None,
            macro_recursion_limit: None,
            expansion_limits: MacroExpansionLimits::default(),
        }
    }
}

/// Outcome of a command, separate from the inference made from a baseline.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VerificationStatus {
    /// Cargo exited successfully.
    Passed,
    /// Cargo returned a nonzero exit code.
    Failed,
    /// Caller cancelled execution; the child process group was killed.
    Cancelled,
    /// A deadline expired; the process group was killed.
    TimedOut,
    /// Spawning, waiting or capturing failed.
    EnvironmentFailure,
    /// Candidate deliberately not executed because its baseline failed.
    NotRun,
}

static CANCEL_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Request cooperative cancellation of supervised compiler commands. Completed
/// evidence is retained, and the active child process group is terminated.
pub fn cancel_compiler_commands() {
    CANCEL_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Whether this process has received a compiler cancellation request.
#[must_use]
pub fn compiler_cancellation_requested() -> bool {
    CANCEL_REQUESTED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Bounded execution record.
#[derive(Debug, Clone, Serialize)]
pub struct VerificationCommandReport {
    /// Exact argument vector (without a shell).
    pub arguments: Vec<String>,
    /// Command outcome.
    pub status: VerificationStatus,
    /// Exit status if available.
    pub exit_code: Option<i32>,
    /// Bounded stdout; invalid UTF-8 is replaced.
    pub stdout: String,
    /// Bounded stderr or environment error.
    pub stderr: String,
    /// True when either captured stream exceeded its bound.
    pub output_truncated: bool,
}

/// Finite scoped inference, never source usage or permission to apply.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VerificationOutcome {
    /// Baseline passed and the selected manifest replacements compiled.
    CandidateCompiled,
    /// Baseline passed and the selected candidate compiler command failed.
    /// This is not proof that a dependency is used.
    CandidateFailed,
    /// Baseline/preparation/environment prevented a compiler comparison.
    Unknown,
}

/// Baseline and selected candidate for one profile.
#[derive(Debug, Clone, Serialize)]
pub struct VerificationProfileReport {
    /// Exact finite configuration.
    pub profile: VerificationProfile,
    /// Candidate scope: combined or individual manifest path.
    pub candidate: String,
    /// Exact absolute manifests replaced by this scope; individual means manifest,
    /// not one dependency declaration.
    pub manifests: Vec<PathBuf>,
    /// Scoped compiler comparison; never global removal authorization.
    pub outcome: VerificationOutcome,
    /// Unmodified copied project.
    pub baseline: VerificationCommandReport,
    /// Scratch-only offline lockfile refresh after a successful locked baseline.
    /// None means the baseline failed and candidate preparation was not attempted.
    pub candidate_preparation: Option<VerificationCommandReport>,
    /// Same selected locked compile command and environment after scratch preparation.
    pub candidate_result: VerificationCommandReport,
}

/// Serializable finite verification results, never an instruction to apply a plan.
#[derive(Debug, Clone, Default, Serialize)]
pub struct VerificationReport {
    /// Per-profile baseline/candidate observations.
    pub profiles: Vec<VerificationProfileReport>,
    /// Explicit coverage and environmental limitations.
    pub diagnostics: Vec<String>,
}

/// Verify a sealed, current plan using isolated complete project copies.
///
/// Baseline and candidate get separate copies, empty Cargo homes and dedicated
/// target directories; all compile commands use `--offline --locked`. Candidate
/// preparation explicitly runs `generate-lockfile --offline` only in its disposable
/// copy, and is reported separately; compilation is skipped if preparation fails.
/// No user tree manifest or lockfile is changed. Copies are NOT an OS security sandbox.
///
/// # Errors
/// * Missing deliberate execution consent, empty/invalid profiles, invalid tool paths.
/// * Stale/incomplete/tampered plans, symlinks or filesystem errors.
/// * Local paths outside the copied root, project Cargo config/toolchain ambiguity.
/// * Unsupported process-group supervision platform (only Unix is supported).
///
/// Command failures are returned as observations, not successful verification.
pub fn verify_machete_plan(
    plan: &MachetePlan,
    options: &VerificationOptions,
) -> Result<VerificationReport, BoxError> {
    validate_plan(plan)?;
    verify_candidates(plan, options)
}

/// Verify privately sealed removal proposals, including uncertain source candidates.
///
/// Results describe only the declared finite profiles and manifest scopes. Neither
/// successful compilation nor failure upgrades source evidence or permits global apply.
/// No candidate plan is exposed to callers.
///
/// # Errors
/// * Invalid analysis inputs, stale/tampered snapshots or unsafe project copies.
/// * Missing execution consent or invalid verification policy/toolchain paths.
pub fn verify_machete(
    options: &MacheteOptions,
    policy: &VerificationOptions,
) -> Result<VerificationReport, BoxError> {
    validate_options(policy)?;
    let plan = plan_machete_candidates(options)?;
    verify_candidates(&plan, policy)
}

fn verify_candidates(
    plan: &MachetePlan,
    options: &VerificationOptions,
) -> Result<VerificationReport, BoxError> {
    validate_evidence(plan)?;
    validate_options(options)?;
    if plan.changes.is_empty() {
        return Ok(VerificationReport {
            profiles: Vec::new(),
            diagnostics: vec![
                "No removal proposals; no comparisons, project copies or compiler baselines were performed. No publication is authorized.".into(),
            ],
        });
    }
    let root = plan.report.root.canonicalize()?;
    if root != plan.report.root {
        return Err("verification root must be canonical".into());
    }
    // Retain ignored/generated inputs except explicit artifact/VCS directories.
    validate_pruned_inputs(plan, &root)?;
    let staging = tempfile::tempdir()?;
    let pristine = staging.path().join("pristine");
    copy_project(&root, &pristine, &root)?;
    validate_evidence(plan)?;
    validate_copied_evidence(plan, &root, &pristine)?;
    let scopes = verification_scopes(plan, options);
    let mut report = VerificationReport { profiles: Vec::new(), diagnostics: vec![
        "Finite profiles are not universal dependency-absence or compiler-name-resolution proof. Candidate compilation failure is not usage proof; no verification outcome authorizes global apply.".into(),
        "Copies prune target/.git before traversal and reject sealed inputs under those directories; other ignored/generated inputs are retained.".into(),
        "Temporary copies are not a security sandbox: build scripts and proc macros run with caller privileges.".into(),
        "Empty isolated Cargo home; offline missing dependencies/toolchains are baseline environment failures. Candidate lockfiles are explicitly refreshed offline only in the disposable copy before locked compilation; preparation failures are reported separately and prevent candidate compilation. Individual scope is a manifest replacement, not a single declaration.".into(),
    ] };
    let cargo_identity = bounded_identity(&options.cargo_path)?;
    let rustc_identity = bounded_identity(&options.rustc_path)?;
    report.diagnostics.push(format!(
        "Selected executable identities: cargo SHA-256 {cargo_identity}; rustc SHA-256 {rustc_identity}. These identify executables, not the full sysroot or external input closure."
    ));
    // Profiles differing only in labels or selector ordering compile the same
    // unit group. Reuse the pristine baseline, never candidate build state.
    let mut baselines = BTreeMap::new();
    for profile in &options.profiles {
        if scopes.is_empty() {
            break;
        }
        let args = arguments(profile);
        let key = baseline_key(profile);
        validate_evidence(plan)?;
        let baseline = if let Some(baseline) = baselines.get(&key) {
            VerificationCommandReport::clone(baseline)
        } else {
            let baseline_dir = tempfile::tempdir()?;
            let baseline_project = baseline_dir.path().join("project");
            copy_project(&pristine, &baseline_project, &pristine)?;
            let baseline = execute(&baseline_project, baseline_dir.path(), &args, options)?;
            baselines.insert(key, baseline.clone());
            baseline
        };
        for (scope, indices) in &scopes {
            let candidate_dir = tempfile::tempdir()?;
            let candidate_project = candidate_dir.path().join("project");
            copy_project(&pristine, &candidate_project, &pristine)?;
            for &index in indices {
                let change = &plan.changes[index];
                fs::write(
                    candidate_project.join(change.path.strip_prefix(&root)?),
                    &change.after,
                )?;
            }
            validate_evidence(plan)?;
            let (candidate_preparation, candidate_result) = candidate_commands(
                plan,
                &baseline,
                &candidate_project,
                candidate_dir.path(),
                &args,
                options,
            )?;
            report.profiles.push(VerificationProfileReport {
                profile: profile.clone(),
                candidate: scope.clone(),
                manifests: indices
                    .iter()
                    .map(|&index| plan.changes[index].path.clone())
                    .collect(),
                outcome: match (&baseline.status, &candidate_result.status) {
                    (VerificationStatus::Passed, VerificationStatus::Passed) => {
                        VerificationOutcome::CandidateCompiled
                    }
                    (VerificationStatus::Passed, VerificationStatus::Failed) => {
                        VerificationOutcome::CandidateFailed
                    }
                    _ => VerificationOutcome::Unknown,
                },
                baseline: baseline.clone(),
                candidate_preparation,
                candidate_result,
            });
        }
    }
    validate_evidence(plan)?;
    if bounded_identity(&options.cargo_path)? != cargo_identity
        || bounded_identity(&options.rustc_path)? != rustc_identity
    {
        return Err("toolchain changed during compiler verification".into());
    }
    Ok(report)
}

fn verification_scopes(
    plan: &MachetePlan,
    options: &VerificationOptions,
) -> Vec<(String, Vec<usize>)> {
    let mut scopes = Vec::new();
    if options.combined && !plan.changes.is_empty() {
        scopes.push(("combined".to_owned(), (0..plan.changes.len()).collect()));
    }
    if options.individual {
        scopes.extend(
            plan.changes
                .iter()
                .enumerate()
                .map(|(index, change)| (change.path.display().to_string(), vec![index])),
        );
    }
    scopes
}

/// The only unlocked Cargo operation in verification; always scratch-only.
#[derive(Clone, Copy)]
enum CandidatePreparation {
    RefreshOfflineLockfile,
}
impl CandidatePreparation {
    fn arguments(self) -> Vec<String> {
        match self {
            Self::RefreshOfflineLockfile => vec!["generate-lockfile".into(), "--offline".into()],
        }
    }
}

fn not_run(arguments: &[String], reason: &str) -> VerificationCommandReport {
    VerificationCommandReport {
        arguments: arguments.to_vec(),
        status: VerificationStatus::NotRun,
        exit_code: None,
        stdout: String::new(),
        stderr: reason.into(),
        output_truncated: false,
    }
}

fn candidate_commands(
    plan: &MachetePlan,
    baseline: &VerificationCommandReport,
    project: &Path,
    isolation: &Path,
    arguments: &[String],
    options: &VerificationOptions,
) -> Result<(Option<VerificationCommandReport>, VerificationCommandReport), BoxError> {
    if !matches!(baseline.status, VerificationStatus::Passed) {
        return Ok((
            None,
            not_run(
                arguments,
                "baseline failed; candidate inference unavailable",
            ),
        ));
    }
    validate_evidence(plan)?;
    let preparation = execute(
        project,
        isolation,
        &CandidatePreparation::RefreshOfflineLockfile.arguments(),
        options,
    )?;
    if !matches!(preparation.status, VerificationStatus::Passed) {
        return Ok((
            Some(preparation),
            not_run(
                arguments,
                "scratch offline lockfile preparation failed; candidate compilation not attempted",
            ),
        ));
    }
    validate_evidence(plan)?;
    let candidate = execute(project, isolation, arguments, options)?;
    validate_evidence(plan)?;
    Ok((Some(preparation), candidate))
}

// A skipped artifact directory must never silently erase sealed source or generated
// evidence. Refuse even negative snapshots: absence inside a pruned tree is not
// represented faithfully by a copy which omits that entire tree.
fn validate_pruned_inputs(plan: &MachetePlan, root: &Path) -> Result<(), BoxError> {
    for path in plan.snapshots.keys().chain(plan.directories.keys()) {
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        if relative.components().any(|part| {
            let name = part.as_os_str();
            name == "target" || name == ".git"
        }) {
            return Err(format!(
                "verification refuses required input under pruned target/.git directory: {}",
                path.display()
            )
            .into());
        }
    }
    Ok(())
}

fn validate_copied_evidence(
    plan: &MachetePlan,
    root: &Path,
    pristine: &Path,
) -> Result<(), BoxError> {
    for (path, expected) in &plan.snapshots {
        if let Ok(relative) = path.strip_prefix(root) {
            let current = match fs::read(pristine.join(relative)) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            if &current != expected {
                return Err(format!(
                    "copied evidence differs from sealed plan: {}",
                    path.display()
                )
                .into());
            }
        }
    }
    for change in &plan.changes {
        if fs::read(pristine.join(change.path.strip_prefix(root)?))? != change.before.as_bytes() {
            return Err("copied manifest differs from sealed plan".into());
        }
    }
    Ok(())
}

fn validate_native_tools(options: &VerificationOptions) -> Result<(), BoxError> {
    for (name, path) in &options.native_tools {
        if !matches!(
            name.as_str(),
            "CC" | "CXX"
                | "AR"
                | "PKG_CONFIG"
                | "CMAKE"
                | "MAKE"
                | "PERL"
                | "RANLIB"
                | "BASH"
                | "COREUTILS"
                | "AWK"
                | "SED"
                | "PYTHON"
                | "GIT"
                | "NODE"
                | "NPM"
                | "PNPM"
                | "BUN"
        ) || !path.is_absolute()
            || path.canonicalize()? != *path
            || !path.is_file()
        {
            return Err(
                "native tools require recognized keys and canonical installed executable paths"
                    .into(),
            );
        }
    }
    if options.max_metadata_bytes == 0 || options.max_metadata_bytes > 64 * 1024 * 1024 {
        return Err("max_metadata_bytes must be between 1 and 67108864".into());
    }
    Ok(())
}

fn validate_options(options: &VerificationOptions) -> Result<(), BoxError> {
    options.expansion_limits.validate()?;
    validate_native_tools(options)?;
    if options.macro_recursion_limit == Some(0) {
        return Err("macro_recursion_limit must be positive when configured".into());
    }
    if let Some(bytes) = options.max_memory_bytes
        && (!cfg!(target_os = "linux") || bytes < 1024)
    {
        return Err("max_memory_bytes requires Linux and at least 1024 bytes".into());
    }
    if !options.allow_execution {
        return Err("compiler verification requires explicit allow_execution (build scripts/proc macros may execute)".into());
    }
    if !cfg!(unix) {
        return Err("verification process-group supervision requires Unix".into());
    }
    if options.profiles.is_empty()
        || (!options.combined && !options.individual)
        || options.timeout_ms == 0
        || options.idle_timeout_ms == Some(0)
        || options.max_output_bytes == 0
        || options.max_output_bytes > 16 * 1024 * 1024
    {
        return Err("verification requires profiles, a candidate scope, positive timeout and 1..=16 MiB output limit".into());
    }
    for (path, name) in [
        (&options.cargo_path, "cargo"),
        (&options.rustc_path, "rustc"),
    ] {
        if !path.is_absolute()
            || !path.is_file()
            || path.canonicalize()? != *path
            || path.file_name().is_none_or(|file| file != name)
        {
            return Err(format!(
                "select an absolute canonical installed {name} binary (not rustup proxy)"
            )
            .into());
        }
    }
    if let Some(linker) = &options.linker_path {
        if !linker.is_absolute() || !linker.is_file() || linker.canonicalize()? != *linker {
            return Err("select an absolute canonical installed linker".into());
        }
        if linker
            .to_str()
            .is_none_or(|value| value.contains('\u{001f}'))
        {
            return Err("linker path must be UTF-8 without the Cargo flag separator".into());
        }
    }
    if options.cargo_path.parent() != options.rustc_path.parent() {
        return Err("Cargo and rustc must belong to the same installed toolchain directory".into());
    }
    let mut names = std::collections::BTreeSet::new();
    for profile in &options.profiles {
        if profile.name.trim().is_empty()
            || !names.insert(&profile.name)
            || (profile.all_features && !profile.features.is_empty())
        {
            return Err(
                "profile names must be nonempty/unique and feature selectors compatible".into(),
            );
        }
        for value in profile
            .packages
            .iter()
            .chain(&profile.features)
            .chain(profile.target.iter())
        {
            if value.is_empty()
                || !value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-/.:".contains(&c))
                || value.starts_with('-')
            {
                return Err("invalid Cargo selector".into());
            }
        }
    }
    Ok(())
}

/// Limits for copied-file provenance enumeration. Input contents are streamed
/// into digests rather than retained, so no byte budget applies.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MacroExpansionLimits {
    /// Maximum copied files and maximum total enumerated directory entries.
    pub max_input_files: usize,
    /// Maximum directory nesting below the selected root.
    pub max_directory_depth: usize,
}

impl Default for MacroExpansionLimits {
    fn default() -> Self {
        Self {
            max_input_files: 100_000,
            max_directory_depth: 128,
        }
    }
}

/// Root-relative copied input identity: exact length plus SHA-256 of its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InputDigest {
    /// Root-relative path.
    pub path: PathBuf,
    /// Exact byte length.
    pub len: u64,
    /// Lowercase SHA-256 of the exact bytes.
    pub sha256: String,
}

impl InputDigest {
    /// Stream one regular file into its identity without retaining its contents.
    ///
    /// # Errors
    /// * Paths outside `root` and filesystem read failures.
    pub fn capture(root: &Path, path: &Path) -> Result<Self, BoxError> {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        let mut reader = fs::File::open(path)?;
        let mut digest = Sha256::new();
        let mut len = 0_u64;
        let mut buffer = vec![0_u8; 64 * 1024];
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            len += count as u64;
            digest.update(&buffer[..count]);
        }
        let mut sha256 = String::with_capacity(64);
        for byte in digest.finalize() {
            write!(sha256, "{byte:02x}")?;
        }
        Ok(Self {
            path: path.strip_prefix(root)?.to_owned(),
            len,
            sha256,
        })
    }
}

impl MacroExpansionLimits {
    fn validate(&self) -> Result<(), BoxError> {
        if self.max_input_files == 0
            || self.max_directory_depth == 0
            || self.max_input_files > 1_000_000
            || self.max_directory_depth > 256
        {
            return Err("invalid expansion limits: positive file count/depth values required (files <= 1000000, depth <= 256)".into());
        }
        Ok(())
    }
}

/// Explicit unit expansion, retaining selected target ownership separately from text.
/// Expanded text is not a hygiene/name-resolution certificate.
#[derive(Debug, Clone, Serialize)]
pub struct UnitExpansionReport {
    /// Root-relative owner selected before execution.
    pub owner_manifest: PathBuf,
    /// Exact selected unit role/name.
    pub target: super::generated::GeneratedTargetRole,
    /// Applied input capture bounds; timeout/output limits are in execution policy.
    pub limits: MacroExpansionLimits,
    /// Actual compiler command, output and declared-file provenance.
    pub expansion: ExpansionReport,
}

/// Expand one explicitly selected unit using installed compiler capabilities.
///
/// Executes actual build scripts and proc macros only with explicit consent.
/// Library, binary, test, example and bench selectors use one general pipeline;
/// no dependency-specific token parser is involved. Stable rejection of the
/// nightly expansion flag is returned honestly as unavailable output. Every call
/// starts fresh; Cargo fingerprints and file snapshots do not establish external
/// input closure and are never treated as a reusable semantic cache certificate.
///
/// # Errors
/// * Invalid policy, target, ownership or limits; unsafe or changing inputs/tools.
/// * Filesystem/provenance bounds. Compiler failure is represented in the report.
pub fn expand_machete_unit(
    root: &Path,
    options: &CompilerDependencyOptions,
    limits: &MacroExpansionLimits,
) -> Result<UnitExpansionReport, BoxError> {
    limits.validate()?;
    let (policy, profile, mut args) = compiler_dependency_command(options)?;
    args.retain(|arg| arg != "--message-format=json");
    let last = args.last_mut().ok_or("missing compiler argument")?;
    *last = "-Zunpretty=expanded".into();
    let root = root.canonicalize()?;
    let owner: toml::Value =
        toml::from_str(&fs::read_to_string(root.join(&options.owner_manifest))?)?;
    if owner
        .get("package")
        .and_then(|value| value.get("name"))
        .and_then(toml::Value::as_str)
        != Some(options.package.as_str())
    {
        return Err(
            "expansion owner manifest does not declare the selected exact package name".into(),
        );
    }
    let expansion = execute_expansion(&root, profile, policy, &args, limits)?;
    Ok(UnitExpansionReport {
        owner_manifest: options.owner_manifest.clone(),
        target: options.target.clone(),
        limits: limits.clone(),
        expansion,
    })
}

/// Explicit selected-toolchain expansion request. No automatic nightly selection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpansionOptions {
    /// Execution consent, installed toolchain binaries, timeout and output policy.
    pub verification: VerificationOptions,
    /// One library configuration (all-targets is not supported for expansion).
    pub profile: VerificationProfile,
    /// Exact package name, required for workspaces with multiple library packages.
    pub package: Option<String>,
}

/// Bounded compiler-specific expansion transport and generation-time provenance.
#[derive(Debug, Clone, Serialize)]
pub struct ExpansionReport {
    /// Exact configuration; finite and compiler-specific.
    pub profile: VerificationProfile,
    /// Caller-selected installed Cargo binary (never automatically replaced).
    pub cargo_path: PathBuf,
    /// Caller-selected installed rustc binary (never automatically replaced).
    pub rustc_path: PathBuf,
    /// Lowercase SHA-256 of the selected Cargo binary (streamed, at most 128 MiB).
    pub cargo_identity: String,
    /// Lowercase SHA-256 of the selected rustc binary (streamed, at most 128 MiB).
    pub rustc_identity: String,
    /// Root-relative project inputs snapshotted before execution.
    pub inputs: Vec<InputDigest>,
    /// Command status and bounded output. Stable rejection is an explicit failure.
    pub command: VerificationCommandReport,
    /// Expanded Rust only on successful, untruncated output; no global absence proof.
    pub expanded_rust: Option<String>,
    /// Capability and trust limitations, including actionable unsupported diagnostics.
    pub diagnostics: Vec<String>,
}

/// Expand one library using an explicitly selected installed nightly-capable compiler.
///
/// Executes `cargo rustc --offline --locked --lib ... -- -Zunpretty=expanded` in a
/// disposable complete copy. It does not set `RUSTC_BOOTSTRAP`, install toolchains,
/// choose nightly, run rustup, or mutate the source tree. Stable compilers reject
/// the unstable flag and their diagnostic is preserved as an unsuccessful report.
/// This is compiler-specific macro expansion, not name resolution or absence proof.
///
/// # Errors
/// * Missing execution consent or invalid toolchain/profile/options.
/// * Unsafe copies/configuration/paths, excessive input/output identity size or I/O errors.
/// * Input bytes changed while preparing the copy.
///
/// Compiler/environment failures are retained in the returned command observation.
pub fn expand_machete_project(
    root: &Path,
    options: &ExpansionOptions,
) -> Result<ExpansionReport, BoxError> {
    let mut policy = options.verification.clone();
    policy.profiles = vec![options.profile.clone()];
    validate_options(&policy)?;
    if options.profile.all_targets
        || !matches!(options.profile.operation, VerificationOperation::Check)
    {
        return Err(
            "expansion selects one library with operation CHECK; all-targets is unsupported".into(),
        );
    }
    let mut profile = options.profile.clone();
    if let Some(package) = &options.package {
        if !profile.packages.is_empty() && profile.packages != [package.clone()] {
            return Err("conflicting expansion package selectors".into());
        }
        profile.packages = vec![package.clone()];
        policy.profiles = vec![profile.clone()];
        validate_options(&policy)?;
    }
    if profile.packages.len() > 1 {
        return Err("expansion requires a single library package".into());
    }
    if matches!(profile.operation, VerificationOperation::TestNoRun) {
        return Err("library expansion does not support test-no-run profiles".into());
    }
    let mut args = arguments(&profile);
    args[0] = "rustc".into();
    args.extend(["--lib".into(), "--".into(), "-Zunpretty=expanded".into()]);
    execute_expansion(
        root,
        profile,
        policy,
        &args,
        &options.verification.expansion_limits,
    )
}

fn execute_expansion(
    root: &Path,
    profile: VerificationProfile,
    policy: VerificationOptions,
    args: &[String],
    limits: &MacroExpansionLimits,
) -> Result<ExpansionReport, BoxError> {
    let root = root.canonicalize()?;
    // Validate bounded inventory before copying or running a producer.
    let mut inputs = Vec::new();
    fingerprint_with_limits(&root, &root, &mut inputs, limits)?;
    let isolation = tempfile::tempdir()?;
    let project = isolation.path().join("project");
    copy_project(&root, &project, &root)?;
    validate_capture_inputs_with_limits(&project, &inputs, limits)?;
    validate_capture_inputs_with_limits(&root, &inputs, limits)?;
    let cargo_identity = bounded_identity(&policy.cargo_path)?;
    let rustc_identity = bounded_identity(&policy.rustc_path)?;
    let command = execute(&project, isolation.path(), args, &policy)?;
    validate_capture_inputs_with_limits(&root, &inputs, limits)?;
    validate_capture_inputs_with_limits(&project, &inputs, limits)?;
    if bounded_identity(&policy.cargo_path)? != cargo_identity
        || bounded_identity(&policy.rustc_path)? != rustc_identity
    {
        return Err("toolchain changed during expansion capture".into());
    }
    let expanded_rust = if matches!(command.status, VerificationStatus::Passed)
        && !command.output_truncated
        && !command.stdout.trim().is_empty()
        && syn::parse_file(&command.stdout).is_ok()
    {
        Some(command.stdout.clone())
    } else {
        None
    };
    let mut diagnostics = vec!["Expansion is compiler-specific positive text evidence for one selected unit/profile only, not hygiene-preserving name resolution. Generation snapshots cover copied files, not undeclared environment/system inputs. No persistent cache reuse is authorized. Temporary copies are not a security sandbox.".into()];
    if expanded_rust.is_none() {
        diagnostics.push("Expansion unavailable: explicitly select an already installed nightly-capable Cargo/rustc pair and a locally available offline dependency set; stable rustc does not support -Zunpretty=expanded. No toolchain was selected, installed or bootstrapped automatically. Check command status/output; raise the bounded output limit for truncated output.".into());
    }
    Ok(ExpansionReport {
        profile,
        cargo_path: policy.cargo_path,
        rustc_path: policy.rustc_path,
        cargo_identity,
        rustc_identity,
        inputs,
        command,
        expanded_rust,
        diagnostics,
    })
}

/// One explicit compilation unit for compiler dependency observations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompilerDependencyOptions {
    /// Explicit execution consent, installed toolchain and resource limits.
    pub verification: VerificationOptions,
    /// Finite feature/target/build configuration; all-targets is not supported.
    pub profile: VerificationProfile,
    /// Exact Cargo package selector for this unit.
    pub package: String,
    /// Root-relative owning Cargo.toml, independently established by discovery.
    pub owner_manifest: PathBuf,
    /// Exact Cargo target role/name. Build-script targets are unsupported.
    pub target: super::generated::GeneratedTargetRole,
}

/// Rustc's explicit unused-extern observations for one successful compilation.
/// An empty set is not evidence that any dependency is used or removable.
#[derive(Debug, Clone, Serialize)]
pub struct CompilerUnitObservation {
    /// Cargo's opaque resolved package identity.
    pub package_id: String,
    /// Compiler target crate name as reported by Cargo.
    pub target_name: String,
    /// Cargo target kinds, including proc-macro when applicable.
    pub target_kinds: BTreeSet<String>,
    /// Root-relative source file for the selected unit.
    pub source_path: PathBuf,
    /// Enabled unit features from the compiler artifact event.
    pub features: BTreeSet<String>,
    /// Extern-prelude names explicitly diagnosed by `unused_crate_dependencies`.
    pub unused_externs: BTreeSet<String>,
}

/// Compiler-derived observations, not a full reference graph or apply certificate.
#[derive(Debug, Clone, Serialize)]
pub struct CompilerDependencyReport {
    /// Exact selected unit and execution policy.
    pub options: CompilerDependencyOptions,
    /// Executable identities, not a claim to hash the complete sysroot.
    pub cargo_identity: String,
    /// Selected compiler executable SHA-256.
    pub rustc_identity: String,
    /// Declared copied-file inventory; arbitrary external input closure is not proven.
    pub inputs: Vec<InputDigest>,
    /// Bounded command transport, including failures.
    pub command: VerificationCommandReport,
    /// Present only after successful, untruncated, recognized compiler protocol.
    pub units: Vec<CompilerUnitObservation>,
    /// Explicit protocol, configuration and semantic limitations.
    pub diagnostics: Vec<String>,
}

/// One actual compiler-supplied extern and its resolved artifact/package identity.
#[derive(Debug, Clone, Serialize)]
pub struct CompilerExternUsage {
    /// Exact alias passed to rustc, not an inferred package spelling.
    pub alias: String,
    /// Cargo package identity associated with the supplied artifact.
    pub package_id: String,
    /// Supplied artifact path within the disposable target directory.
    pub artifact: PathBuf,
    /// SHA-256 of the exact supplied artifact bytes.
    pub artifact_identity: String,
    /// Compiler-owned exhaustive unused-extern protocol classified this alias used.
    pub used: bool,
}

/// Unit-scoped semantic extern facts, never global dependency-removal permission.
#[derive(Debug, Clone, Serialize)]
pub struct CompilerResolvedReport {
    /// Exact requested unit and execution policy.
    pub options: CompilerDependencyOptions,
    /// Selected Cargo executable identity.
    pub cargo_identity: String,
    /// Selected compiler executable identity.
    pub rustc_identity: String,
    /// Copied project inputs; external input closure is not asserted.
    pub inputs: Vec<InputDigest>,
    /// Actual bounded execution result.
    pub command: VerificationCommandReport,
    /// Present only when the complete selected-unit protocol was accepted.
    pub unit: Option<CompilerUnitObservation>,
    /// Exact extern inventory classified by an explicit structured compiler event.
    pub externs: Vec<CompilerExternUsage>,
    /// Capture limitations or protocol rejection explanations.
    pub diagnostics: Vec<String>,
}

/// Capture compiler-resolved extern usage for one explicitly selected unit.
///
/// Requires an installed compiler supporting structured `unused-externs` JSON.
/// An explicit event, even with an empty unused array, is joined to the captured
/// rustc extern inventory. Missing events never imply usage. Actual macro/build
/// execution requires consent. Each call executes fresh; no output-cache/input
/// closure or global removability claim is made.
///
/// # Errors
/// * Invalid policy, unsafe paths, changed inputs/tools or provenance bounds.
/// * Filesystem/wrapper errors. Unsupported compiler protocol yields no facts.
#[cfg(unix)]
pub fn capture_resolved_dependencies(
    root: &Path,
    options: &CompilerDependencyOptions,
) -> Result<CompilerResolvedReport, BoxError> {
    use std::os::unix::fs::PermissionsExt;
    let (policy, profile, mut args) = compiler_dependency_command(options)?;
    let flag = args.pop().ok_or("missing compiler lint argument")?;
    args.extend([
        "-Zunstable-options".into(),
        "--json=unused-externs".into(),
        flag,
    ]);
    let root = root.canonicalize()?;
    let isolation = tempfile::tempdir()?;
    let project = isolation.path().join("project");
    copy_project(&root, &project, &root)?;
    let mut inputs = Vec::new();
    fingerprint_copy(&project, &project, &mut inputs)?;
    validate_capture_inputs(&root, &inputs)?;
    let invocations = isolation.path().join("invocations");
    fs::create_dir(&invocations)?;
    let wrapper = isolation.path().join("capture-rustc");
    fs::write(
        &wrapper,
        "#!/bin/sh\nset -eu\numask 077\n{ printf '%s\\000' \"${CARGO_MANIFEST_DIR-}\" \"${CARGO_PKG_NAME-}\"; printf '%s\\000' \"$@\"; } > \"$CLIPPIER_CAPTURE_DIR/$$.args\"\npwd -P > \"$CLIPPIER_CAPTURE_DIR/$$.cwd\"\nexec \"$@\"\n",
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
    let cargo_identity = bounded_identity(&policy.cargo_path)?;
    let rustc_identity = bounded_identity(&policy.rustc_path)?;
    let command = execute_wrapped(&project, isolation.path(), &args, &policy, Some(&wrapper))?;
    validate_capture_inputs(&root, &inputs)?;
    validate_capture_inputs(&project, &inputs)?;
    if bounded_identity(&policy.cargo_path)? != cargo_identity
        || bounded_identity(&policy.rustc_path)? != rustc_identity
    {
        return Err("toolchain changed during resolved capture".into());
    }
    let mut diagnostics = vec!["Compiler extern usage is scoped to this unit/configuration only; build/feature/link effects and arbitrary external input closure remain separate. No global apply or persistent cache reuse is authorized.".into()];
    let (unit, externs) = match resolved_capture(&command, &project, &invocations, options) {
        Ok((unit, externs)) => (Some(unit), externs),
        Err(reason) => {
            diagnostics.push(reason);
            (None, Vec::new())
        }
    };
    let mut options = options.clone();
    options.profile = profile;
    Ok(CompilerResolvedReport {
        options,
        cargo_identity,
        rustc_identity,
        inputs,
        command,
        unit,
        externs,
        diagnostics,
    })
}

/// Capture compiler-resolved extern usage (requires Unix supervision).
///
/// # Errors
/// * Always: this platform does not support the required invocation wrapper.
#[cfg(not(unix))]
pub fn capture_resolved_dependencies(
    _: &Path,
    _: &CompilerDependencyOptions,
) -> Result<CompilerResolvedReport, BoxError> {
    Err("resolved compiler capture requires Unix".into())
}

fn resolved_capture(
    command: &VerificationCommandReport,
    project: &Path,
    invocations: &Path,
    options: &CompilerDependencyOptions,
) -> Result<(CompilerUnitObservation, Vec<CompilerExternUsage>), String> {
    let mut unit = compiler_dependency_observations(command, project, options)?;
    let mut unused = None;
    let mut artifacts: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for line in command
        .stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let event: serde_json::Value =
            serde_json::from_str(line).map_err(|error| error.to_string())?;
        if event["reason"] == "compiler-artifact" {
            let package = event["package_id"]
                .as_str()
                .ok_or("artifact package identity missing")?;
            for filename in event["filenames"]
                .as_array()
                .ok_or("artifact filenames missing")?
            {
                artifacts
                    .entry(PathBuf::from(
                        filename.as_str().ok_or("invalid artifact filename")?,
                    ))
                    .or_default()
                    .insert(package.to_owned());
            }
        }
        let message = &event["message"];
        if event["reason"] == "compiler-message"
            && event["package_id"].as_str() == Some(&unit.package_id)
            && selected_compiler_target(&event["target"], &options.target)
            && event["target"]["name"].as_str() == Some(&unit.target_name)
            && event["target"]["src_path"]
                .as_str()
                .is_some_and(|path| Path::new(path) == project.join(&unit.source_path))
            && message["$message_type"] == "unused_extern"
        {
            if unused.is_some() || message["lint_level"] != "force-warn" {
                return Err("duplicate or non-forced structured unused-extern event".into());
            }
            let mut names = BTreeSet::new();
            for name in message["unused_extern_names"]
                .as_array()
                .ok_or("unused-extern list missing")?
            {
                if !names.insert(
                    name.as_str()
                        .ok_or("invalid unused extern name")?
                        .to_owned(),
                ) {
                    return Err("duplicate unused extern name".into());
                }
            }
            unused = Some(names);
        }
    }
    let unused =
        unused.ok_or("missing explicit exhaustive unused-extern event; no usage facts accepted")?;
    let inventory = selected_extern_inventory(invocations, project, options, &unit)?;
    if !unused
        .iter()
        .all(|name| inventory.iter().any(|argument| &argument.alias == name))
    {
        return Err("compiler unused names are outside captured extern inventory".into());
    }
    unit.unused_externs.clone_from(&unused);
    let externs = resolved_cargo_externs(inventory, &unused, &artifacts, project)?;
    Ok((unit, externs))
}

fn resolved_cargo_externs(
    inventory: Vec<externs::ResolvedExtern>,
    unused: &BTreeSet<String>,
    artifacts: &BTreeMap<PathBuf, BTreeSet<String>>,
    project: &Path,
) -> Result<Vec<CompilerExternUsage>, String> {
    let mut externs = Vec::new();
    for argument in inventory {
        let externs::ResolvedExtern {
            alias,
            artifact,
            sysroot,
        } = argument;
        if sysroot {
            bounded_identity(&artifact).map_err(|error| error.to_string())?;
            continue;
        }
        let packages = artifacts
            .get(&artifact)
            .ok_or("extern artifact has no Cargo package identity")?;
        if packages.len() != 1
            || !artifact.starts_with(
                project
                    .parent()
                    .ok_or("isolation root missing")?
                    .join("target"),
            )
        {
            return Err("ambiguous or escaping extern artifact identity".into());
        }
        let package_id = packages.first().ok_or("extern package missing")?.clone();
        let metadata = fs::symlink_metadata(&artifact).map_err(|error| error.to_string())?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || artifact.canonicalize().map_err(|error| error.to_string())? != artifact
        {
            return Err("extern artifact is not a canonical regular file".into());
        }
        let artifact_identity = bounded_identity(&artifact).map_err(|error| error.to_string())?;
        externs.push(CompilerExternUsage {
            used: !unused.contains(&alias),
            alias,
            package_id,
            artifact,
            artifact_identity,
        });
    }
    Ok(externs)
}

fn selected_extern_inventory(
    directory: &Path,
    project: &Path,
    options: &CompilerDependencyOptions,
    unit: &CompilerUnitObservation,
) -> Result<Vec<externs::ResolvedExtern>, String> {
    let mut selected = None;
    let mut total = 0_usize;
    for (index, entry) in fs::read_dir(directory)
        .map_err(|error| error.to_string())?
        .enumerate()
    {
        if index >= 10_000 {
            return Err("compiler invocation count bound exceeded".into());
        }
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.extension().is_none_or(|extension| extension != "args") {
            continue;
        }
        let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err("unsafe invocation capture file".into());
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .map_err(|error| error.to_string())?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        total = total.saturating_add(bytes.len());
        if bytes.len() > 1024 * 1024 || total > 16 * 1024 * 1024 {
            return Err("compiler invocation byte bound exceeded".into());
        }
        let fields = nul_fields(&bytes)?;
        if fields.len() < 3 {
            return Err("incomplete invocation capture".into());
        }
        if Path::new(&fields[0])
            != project
                .join(&options.owner_manifest)
                .parent()
                .ok_or("owner parent missing")?
            || fields[1] != options.package
        {
            continue;
        }
        if fields[2] != options.verification.rustc_path.to_string_lossy() {
            return Err("captured compiler executable differs from selected toolchain".into());
        }
        let args = &fields[3..];
        if !args
            .windows(2)
            .any(|pair| pair[0] == "--crate-name" && pair[1] == unit.target_name.replace('-', "_"))
        {
            continue;
        }
        if !args.iter().any(|arg| {
            Path::new(arg) == unit.source_path || Path::new(arg) == project.join(&unit.source_path)
        }) {
            continue;
        }
        if selected.is_some() {
            return Err("multiple selected compiler invocations".into());
        }
        let required = [
            "-Zunstable-options",
            "--json=unused-externs",
            "--force-warn=unused-crate-dependencies",
        ];
        if !required
            .iter()
            .all(|flag| args.iter().any(|arg| arg == flag))
        {
            return Err(
                "selected invocation lacks required compiler semantic protocol flags".into(),
            );
        }
        let cwd_path = path.with_extension("cwd");
        let cwd_bytes = workspace::bounded_record_for_capture(&cwd_path)?;
        let cwd = Path::new(
            std::str::from_utf8(&cwd_bytes)
                .map_err(|error| error.to_string())?
                .trim_end_matches('\n'),
        );
        if !cwd.is_absolute() || !cwd.starts_with(project) {
            return Err("selected compiler cwd escapes isolated project".into());
        }
        selected = Some(externs::resolve(
            args,
            cwd,
            &options.verification.rustc_path,
        )?);
    }
    selected.ok_or_else(|| "no exact selected-unit compiler invocation captured".into())
}

fn nul_fields(bytes: &[u8]) -> Result<Vec<String>, String> {
    if bytes.last() != Some(&0) {
        return Err("unterminated invocation capture".into());
    }
    bytes[..bytes.len() - 1]
        .split(|byte| *byte == 0)
        .map(|field| {
            String::from_utf8(field.to_vec()).map_err(|_| "non-UTF8 invocation unsupported".into())
        })
        .collect()
}

#[cfg(test)]
fn extern_arguments(args: &[String]) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut result = BTreeMap::new();
    for argument in externs::parse(args)? {
        let path = argument.path.ok_or_else(|| {
            format!(
                "name-only extern {} needs sysroot resolution",
                argument.alias
            )
        })?;
        if !path.is_absolute() {
            return Err(format!(
                "relative extern {} needs invocation cwd",
                argument.alias
            ));
        }
        if let Some(previous) = result.insert(argument.alias.clone(), path.clone())
            && previous != path
        {
            return Err(format!(
                "extern {} has distinct repeated artifacts; invocation-aware resolution required",
                argument.alias
            ));
        }
    }
    Ok(result)
}

/// Capture actual compiler unused-extern observations after macro expansion.
///
/// Uses a single offline, locked Cargo compilation for the selected unit, not
/// per-dependency removal builds. Forced lint warnings cannot be hidden by source
/// allow attributes. Only explicit compiler diagnostics are observations: silence
/// never proves usage. Build/feature/link effects and other configurations remain
/// outside this result, which never authorizes global apply or closes static gaps.
/// Copies are not an OS sandbox. No process starts without execution consent.
///
/// # Errors
/// * Missing consent, ambiguous/unsupported target selection or invalid policy.
/// * Unsafe project/configuration, changed copied inputs or tool executable identity.
/// * Filesystem errors or bounded provenance limits. Compiler failures are reports.
pub fn capture_unused_crate_dependencies(
    root: &Path,
    options: &CompilerDependencyOptions,
) -> Result<CompilerDependencyReport, BoxError> {
    let (policy, profile, args) = compiler_dependency_command(options)?;
    let root = root.canonicalize()?;
    let isolation = tempfile::tempdir()?;
    let project = isolation.path().join("project");
    copy_project(&root, &project, &root)?;
    if !project.join(&options.owner_manifest).is_file() {
        return Err("compiler dependency owner manifest is missing".into());
    }
    let mut inputs = Vec::new();
    fingerprint_copy(&project, &project, &mut inputs)?;
    validate_capture_inputs(&root, &inputs)?;
    let cargo_identity = bounded_identity(&policy.cargo_path)?;
    let rustc_identity = bounded_identity(&policy.rustc_path)?;
    let command = execute(&project, isolation.path(), &args, &policy)?;
    validate_capture_inputs(&root, &inputs)?;
    validate_capture_inputs(&project, &inputs)?;
    if bounded_identity(&policy.cargo_path)? != cargo_identity
        || bounded_identity(&policy.rustc_path)? != rustc_identity
    {
        return Err("toolchain changed during compiler dependency capture".into());
    }
    let mut diagnostics = vec![
        "Compiler unused-extern observations apply only to the selected unit/configuration; silence is not usage proof. No global apply is authorized.".into(),
        "Copied file snapshots and executable hashes do not establish arbitrary proc-macro/build-script external input closure or full sysroot identity.".into(),
    ];
    let units = match compiler_dependency_observations(&command, &project, options) {
        Ok(unit) => vec![unit],
        Err(reason) => {
            diagnostics.push(reason);
            Vec::new()
        }
    };
    let mut captured_options = options.clone();
    captured_options.profile = profile;
    Ok(CompilerDependencyReport {
        options: captured_options,
        cargo_identity,
        rustc_identity,
        inputs,
        command,
        units,
        diagnostics,
    })
}

fn compiler_dependency_command(
    options: &CompilerDependencyOptions,
) -> Result<(VerificationOptions, VerificationProfile, Vec<String>), BoxError> {
    use super::generated::GeneratedTargetRole;
    let mut profile = options.profile.clone();
    if options.package.trim().is_empty()
        || options.package.starts_with('-')
        || options.package.chars().any(char::is_control)
        || (!profile.packages.is_empty() && profile.packages != [options.package.clone()])
        || profile.all_targets
        || matches!(profile.operation, VerificationOperation::TestNoRun)
    {
        return Err("compiler dependency capture requires one explicit package and non-test-no-run unit profile".into());
    }
    if options
        .owner_manifest
        .file_name()
        .is_none_or(|name| name != "Cargo.toml")
        || options
            .owner_manifest
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err("compiler dependency owner must be a normal root-relative Cargo.toml".into());
    }
    profile.packages = vec![options.package.clone()];
    let mut policy = options.verification.clone();
    policy.profiles = vec![profile.clone()];
    validate_options(&policy)?;
    let mut args = arguments(&profile);
    args[0] = "rustc".into();
    args.push("--message-format=json".into());
    match &options.target {
        GeneratedTargetRole::Library => args.push("--lib".into()),
        GeneratedTargetRole::Binary(name)
        | GeneratedTargetRole::Test(name)
        | GeneratedTargetRole::Example(name)
        | GeneratedTargetRole::Bench(name) => {
            if name.trim().is_empty() || name.starts_with('-') || name.chars().any(char::is_control)
            {
                return Err(
                    "compiler dependency target requires an explicit valid target name".into(),
                );
            }
            let flag = match &options.target {
                GeneratedTargetRole::Binary(_) => "--bin",
                GeneratedTargetRole::Test(_) => "--test",
                GeneratedTargetRole::Example(_) => "--example",
                _ => "--bench",
            };
            args.extend([flag.into(), name.clone()]);
        }
        GeneratedTargetRole::BuildScript => {
            return Err("direct build-script semantic capture is unsupported".into());
        }
    }
    args.extend(["--".into(), "--force-warn=unused-crate-dependencies".into()]);
    Ok((policy, profile, args))
}

fn selected_compiler_target(
    target: &serde_json::Value,
    role: &super::generated::GeneratedTargetRole,
) -> bool {
    use super::generated::GeneratedTargetRole;
    let Some(kinds) = target.get("kind").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let has = |kind: &str| kinds.iter().any(|value| value.as_str() == Some(kind));
    match role {
        GeneratedTargetRole::Library => {
            has("lib")
                || has("rlib")
                || has("proc-macro")
                || has("dylib")
                || has("staticlib")
                || has("cdylib")
        }
        GeneratedTargetRole::Binary(name) => has("bin") && target["name"].as_str() == Some(name),
        GeneratedTargetRole::Test(name) => has("test") && target["name"].as_str() == Some(name),
        GeneratedTargetRole::Example(name) => {
            has("example") && target["name"].as_str() == Some(name)
        }
        GeneratedTargetRole::Bench(name) => has("bench") && target["name"].as_str() == Some(name),
        GeneratedTargetRole::BuildScript => false,
    }
}

fn compiler_dependency_observations(
    command: &VerificationCommandReport,
    project: &Path,
    options: &CompilerDependencyOptions,
) -> Result<CompilerUnitObservation, String> {
    if !matches!(command.status, VerificationStatus::Passed) || command.output_truncated {
        return Err("Compiler dependency capture failed or was truncated; no semantic observations accepted.".into());
    }
    let mut artifacts = Vec::new();
    let mut messages = Vec::new();
    let mut finished = false;
    for line in command
        .stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let event: serde_json::Value = serde_json::from_str(line)
            .map_err(|_| "Unrecognized Cargo JSON output; no semantic observations accepted.")?;
        match event["reason"].as_str() {
            Some("build-finished") => finished = event["success"].as_bool() == Some(true),
            Some("compiler-message") => messages.push(event),
            Some("compiler-artifact") => {
                if event["manifest_path"]
                    .as_str()
                    .is_some_and(|path| Path::new(path) == project.join(&options.owner_manifest))
                    && selected_compiler_target(&event["target"], &options.target)
                {
                    artifacts.push(event);
                }
            }
            Some("build-script-executed") => (),
            _ => {
                return Err(
                    "Unsupported Cargo message protocol; no semantic observations accepted.".into(),
                );
            }
        }
    }
    if !finished || artifacts.len() != 1 || artifacts[0]["fresh"].as_bool() != Some(false) {
        return Err("Expected one freshly compiled selected unit and successful build-finished event; capture is incomplete.".into());
    }
    let artifact = &artifacts[0];
    let string = |value: &serde_json::Value| {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Incomplete compiler artifact identity".to_owned())
    };
    let package_id = string(&artifact["package_id"])?;
    let target_name = string(&artifact["target"]["name"])?;
    let source = string(&artifact["target"]["src_path"])?;
    let source_path = Path::new(&source)
        .strip_prefix(project)
        .map_err(|_| "Compiler unit source escapes copied project")?
        .to_owned();
    let strings = |value: &serde_json::Value| -> Result<BTreeSet<String>, String> {
        value
            .as_array()
            .ok_or_else(|| "Incomplete compiler artifact values".to_owned())?
            .iter()
            .map(&string)
            .collect()
    };
    let unused_externs = compiler_unused_diagnostics(&messages, artifact, &target_name)?;
    Ok(CompilerUnitObservation {
        package_id,
        target_name,
        source_path,
        target_kinds: strings(&artifact["target"]["kind"])?,
        features: strings(&artifact["features"])?,
        unused_externs,
    })
}

fn compiler_unused_diagnostics(
    messages: &[serde_json::Value],
    artifact: &serde_json::Value,
    target_name: &str,
) -> Result<BTreeSet<String>, String> {
    let mut unused_externs = BTreeSet::new();
    for message in messages {
        let diagnostic = &message["message"];
        if diagnostic["code"]["code"].as_str() == Some("unknown_lints") {
            return Err(
                "Compiler reported an unknown lint; no dependency observations accepted.".into(),
            );
        }
        if message["package_id"] != artifact["package_id"]
            || message["target"] != artifact["target"]
            || diagnostic["code"]["code"].as_str() != Some("unused_crate_dependencies")
        {
            continue;
        }
        let text = diagnostic["message"]
            .as_str()
            .ok_or("Missing compiler dependency diagnostic text")?;
        let (name, owner) = text
            .strip_prefix("extern crate `")
            .and_then(|rest| rest.split_once("` is unused in crate `"))
            .ok_or("Unsupported unused-crate diagnostic format; no observations accepted")?;
        let valid_name = |name: &str| {
            !name.is_empty() && name.chars().all(|ch| ch == '_' || ch.is_alphanumeric())
        };
        if !valid_name(name)
            || owner.strip_suffix('`') != Some(target_name.replace('-', "_").as_str())
        {
            return Err("Invalid unused-crate diagnostic names; no observations accepted".into());
        }
        unused_externs.insert(name.to_owned());
    }
    Ok(unused_externs)
}

/// Revalidate a library expansion capture against the selected profile and tools.
///
/// This performs file I/O only: no Cargo, compiler, macro or build script executes.
/// Passing establishes declared copied-file freshness and tool executable identity,
/// not semantic resolution, input closure, or permission to remove dependencies.
///
/// # Errors
/// * Profile/tool mismatch, failed/truncated/empty capture or malformed expanded Rust.
/// * Changed, added or removed copied inputs; unsafe paths or copy/identity errors.
pub fn validate_expansion_report(
    root: &Path,
    report: &ExpansionReport,
    expected_profile: &VerificationProfile,
    cargo_path: &Path,
    rustc_path: &Path,
) -> Result<(), BoxError> {
    if serde_json::to_vec(&report.profile)? != serde_json::to_vec(expected_profile)?
        || report.cargo_path != cargo_path
        || report.rustc_path != rustc_path
        || bounded_identity(cargo_path)? != report.cargo_identity
        || bounded_identity(rustc_path)? != report.rustc_identity
    {
        return Err("expansion capture profile/toolchain mismatch".into());
    }
    let mut expected_arguments = arguments(expected_profile);
    expected_arguments[0] = "rustc".into();
    expected_arguments.extend(["--lib".into(), "--".into(), "-Zunpretty=expanded".into()]);
    if report.command.arguments != expected_arguments {
        return Err("expansion command differs from the selected library profile".into());
    }
    if !matches!(report.command.status, VerificationStatus::Passed)
        || report.command.output_truncated
    {
        return Err("expansion capture is failed or truncated".into());
    }
    let text = report
        .expanded_rust
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .ok_or("expansion capture has no complete output")?;
    if text != report.command.stdout {
        return Err("expansion text differs from captured compiler output".into());
    }
    syn::parse_file(text)?;
    validate_capture_inputs(&root.canonicalize()?, &report.inputs)
}

fn validate_capture_inputs(root: &Path, expected: &[InputDigest]) -> Result<(), BoxError> {
    validate_capture_inputs_with_limits(root, expected, &MacroExpansionLimits::default())
}

fn validate_capture_inputs_with_limits(
    root: &Path,
    expected: &[InputDigest],
    limits: &MacroExpansionLimits,
) -> Result<(), BoxError> {
    // Reapply the copy policy without copying bytes or executing producers.
    // Additions/deletions matter; pruned artifact trees deliberately do not.
    let mut actual = Vec::new();
    fingerprint_with_limits(root, root, &mut actual, limits)?;
    if actual.len() != expected.len()
        || actual
            .iter()
            .zip(expected)
            .any(|(actual, expected)| actual != expected)
    {
        return Err("expansion capture copied input inventory changed".into());
    }
    Ok(())
}

fn bounded_identity(path: &Path) -> Result<String, BoxError> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    const MAX_BYTES: u64 = 128 * 1024 * 1024;
    let mut reader = fs::File::open(path)?.take(MAX_BYTES + 1);
    let mut digest = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0_u8; 8192];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > MAX_BYTES {
            return Err("toolchain executable exceeds identity size limit".into());
        }
        digest.update(&buffer[..count]);
    }
    let mut identity = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(identity, "{byte:02x}")?;
    }
    Ok(identity)
}

fn fingerprint_copy(
    root: &Path,
    directory: &Path,
    result: &mut Vec<InputDigest>,
) -> Result<(), BoxError> {
    fingerprint_with_limits(root, directory, result, &MacroExpansionLimits::default())
}

fn fingerprint_with_limits(
    root: &Path,
    directory: &Path,
    result: &mut Vec<InputDigest>,
    limits: &MacroExpansionLimits,
) -> Result<(), BoxError> {
    fingerprint_directory(root, directory, result, limits, &mut 0)
}

fn fingerprint_directory(
    root: &Path,
    directory: &Path,
    result: &mut Vec<InputDigest>,
    limits: &MacroExpansionLimits,
    entries_seen: &mut usize,
) -> Result<(), BoxError> {
    if directory.strip_prefix(root)?.components().count() > limits.max_directory_depth {
        return Err("expansion provenance directory depth limit exceeded".into());
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        if *entries_seen >= limits.max_input_files {
            return Err("expansion provenance directory entry count limit exceeded".into());
        }
        *entries_seen += 1;
        entries.push(entry?.path());
    }
    entries.sort();
    for path in entries {
        let name = path.file_name().ok_or("input filename missing")?;
        if name == "target" || name == ".git" {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() || (!metadata.is_file() && !metadata.is_dir()) {
            return Err("expansion provenance rejects symlinks and non-regular inputs".into());
        }
        if name == ".cargo" || name == "rust-toolchain" || name == "rust-toolchain.toml" {
            return Err(
                "expansion provenance refuses ambiguous Cargo/toolchain configuration".into(),
            );
        }
        if metadata.is_dir() {
            fingerprint_directory(root, &path, result, limits, entries_seen)?;
        } else {
            if name == "Cargo.toml" {
                validate_manifest(&path, root)?;
            }
            if result.len() >= limits.max_input_files {
                return Err("expansion provenance input count limit exceeded".into());
            }
            result.push(InputDigest::capture(root, &path)?);
        }
    }
    Ok(())
}

fn baseline_key(profile: &VerificationProfile) -> Vec<String> {
    let mut canonical = profile.clone();
    canonical.packages.sort();
    canonical.packages.dedup();
    canonical.features.sort();
    canonical.features.dedup();
    arguments(&canonical)
}

fn arguments(profile: &VerificationProfile) -> Vec<String> {
    let mut args = vec![
        match profile.operation {
            VerificationOperation::Check => "check",
            VerificationOperation::TestNoRun => "test",
            VerificationOperation::Build => "build",
        }
        .into(),
        "--offline".into(),
        "--locked".into(),
    ];
    if matches!(profile.operation, VerificationOperation::TestNoRun) {
        args.push("--no-run".into());
    }
    if profile.no_default_features {
        args.push("--no-default-features".into());
    }
    if profile.all_features {
        args.push("--all-features".into());
    }
    if profile.all_targets {
        args.push("--all-targets".into());
    }
    if profile.release {
        args.push("--release".into());
    }
    for package in &profile.packages {
        args.extend(["--package".into(), package.clone()]);
    }
    for feature in &profile.features {
        args.extend(["--features".into(), feature.clone()]);
    }
    if let Some(target) = &profile.target {
        args.extend(["--target".into(), target.clone()]);
    }
    args
}

// Reject configuration rather than trying to partially interpret its ability to
// redirect targets, runners, rustc wrappers, credential helpers or source caches.
fn copy_project(source: &Path, destination: &Path, root: &Path) -> Result<(), BoxError> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        // Prune before metadata/traversal: artifacts can contain huge trees,
        // stale symlinks, sockets, and unreadable files irrelevant to this copy.
        if name == "target" || name == ".git" {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(format!("verification rejects symlink {}", path.display()).into());
        }
        if name == ".cargo" || name == "rust-toolchain" || name == "rust-toolchain.toml" {
            return Err(format!(
                "verification refuses ambiguous Cargo/toolchain configuration: {}",
                path.display()
            )
            .into());
        }
        let output = destination.join(name);
        if metadata.is_dir() {
            copy_project(&path, &output, root)?;
        } else if metadata.is_file() {
            if path.file_name().is_some_and(|name| name == "Cargo.toml") {
                validate_manifest(&path, root)?;
            }
            fs::copy(&path, output)?;
        } else {
            return Err("verification rejects non-regular files".into());
        }
    }
    Ok(())
}

fn validate_manifest(path: &Path, root: &Path) -> Result<(), BoxError> {
    let mut value: toml::Value = toml::from_str(&fs::read_to_string(path)?)?;
    // Package include/exclude are gitignore-style packaging patterns, not input
    // paths. A leading slash anchors to the package, not the OS filesystem.
    if let Some(package) = value.get_mut("package").and_then(toml::Value::as_table_mut) {
        package.remove("include");
        package.remove("exclude");
    }
    inspect_paths(
        &value,
        path.parent().ok_or("manifest parent missing")?,
        root,
        None,
    )
}
fn inspect_paths(
    value: &toml::Value,
    parent: &Path,
    root: &Path,
    key: Option<&str>,
) -> Result<(), BoxError> {
    match value {
        toml::Value::Table(table) => {
            for (key, value) in table {
                inspect_paths(value, parent, root, Some(key))?;
            }
        }
        toml::Value::Array(array) => {
            for value in array {
                inspect_paths(value, parent, root, key)?;
            }
        }
        toml::Value::String(value)
            if matches!(
                key,
                Some(
                    "path"
                        | "workspace"
                        | "readme"
                        | "license-file"
                        | "build"
                        | "members"
                        | "exclude"
                        | "default-members"
                )
            ) =>
        {
            let relative = Path::new(value);
            if relative.is_absolute() {
                return Err(format!("absolute manifest path is unsafe: {value}").into());
            }
            let mut resolved = parent.to_owned();
            for component in relative.components() {
                match component {
                    std::path::Component::ParentDir => {
                        resolved.pop();
                    }
                    std::path::Component::Normal(part) => resolved.push(part),
                    std::path::Component::CurDir => (),
                    _ => return Err("unsupported manifest path".into()),
                }
                if !resolved.starts_with(root) {
                    return Err(format!("manifest path escapes copied project: {value}").into());
                }
            }
        }
        _ => (),
    }
    Ok(())
}

/// Caller variables never passed to an isolated build. A rustc wrapper
/// (sccache, cargo-llvm-cov's instrumenting wrapper, ...) would sit between
/// Cargo and the selected compiler, outside the isolation, and
/// `RUSTC_BOOTSTRAP` would silently unlock nightly flags on a stable compiler.
/// Caller rustflags are folded into one encoded value instead of being passed
/// twice.
#[cfg(unix)]
const SCRUBBED_CALLER_VARIABLES: [&str; 7] = [
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    "RUSTC_BOOTSTRAP",
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
];

#[cfg(unix)]
fn isolated_command(
    project: &Path,
    isolation: &Path,
    args: &[String],
    options: &VerificationOptions,
) -> Result<Command, BoxError> {
    use std::os::unix::process::CommandExt;
    let tool_directory = options.rustc_path.parent().ok_or("rustc has no parent")?;
    let mut tool_directories = vec![tool_directory.to_owned()];
    for path in options.native_tools.values() {
        if let Some(parent) = path.parent() {
            tool_directories.push(parent.to_owned());
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        tool_directories.extend(std::env::split_paths(&path));
    }
    tool_directories.extend([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
    let tool_path = std::env::join_paths(tool_directories)?;
    let mut command = options.max_memory_bytes.map_or_else(
        || Command::new(&options.cargo_path),
        |bytes| {
            let mut command = Command::new("/bin/sh");
            // Numeric positional arguments and exec preserve argument boundaries;
            // never interpolate caller paths/arguments into shell source.
            command
                .args([
                    "-c",
                    "ulimit -v \"$1\" || exit 125; shift; exec \"$@\"",
                    "clippier-memory-limit",
                ])
                .arg((bytes / 1024).to_string())
                .arg(&options.cargo_path);
            command
        },
    );
    command
        .args(args)
        .current_dir(project)
        // Inherit caller build variables; override only disposable-build controls.
        .env("PATH", tool_path)
        .env("HOME", isolation.join("home"))
        .env("CARGO_HOME", isolation.join("cargo-home"))
        .env("CARGO_TARGET_DIR", isolation.join("target"))
        .env("TMPDIR", isolation.join("tmp"))
        .env("RUSTC", &options.rustc_path)
        .env("CARGO_NET_OFFLINE", "true")
        // Cargo's stderr is captured, parsed for root errors and stored in
        // reports; a caller's CARGO_TERM_COLOR=always (common in CI) would
        // prefix `error:` with escape codes and hide every root error.
        .env("CARGO_TERM_COLOR", "never")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for name in SCRUBBED_CALLER_VARIABLES {
        command.env_remove(name);
    }
    for (name, path) in &options.native_tools {
        command.env(name, path);
        if name == "MAKE" {
            command.env("CMAKE_MAKE_PROGRAM", path);
        }
    }
    let mut rustflags = Vec::new();
    if let Some(linker) = &options.linker_path {
        rustflags.push(format!("-Clinker={}", linker.display()));
    }
    if let Some(limit) = options.macro_recursion_limit {
        rustflags.push(format!("-Zcrate-attr=recursion_limit=\"{limit}\""));
    }
    // Workspace config is validated before copying; retain its declarative cfg
    // flags when the isolated linker/recursion policy supplies encoded flags.
    for name in ["config", "config.toml"] {
        let config = project.join(".cargo").join(name);
        if config.is_file() {
            let value: toml::Value = toml::from_str(&fs::read_to_string(config)?)?;
            if let Some(flags) = value
                .get("build")
                .and_then(|v| v.get("rustflags"))
                .and_then(toml::Value::as_array)
            {
                for flag in flags {
                    rustflags.push(
                        flag.as_str()
                            .ok_or("invalid configured rustflag")?
                            .to_owned(),
                    );
                }
            }
        }
    }
    // Preserve Cargo's environment flag precedence when adding explicit policy flags.
    if let Some(flags) = std::env::var_os("CARGO_ENCODED_RUSTFLAGS") {
        rustflags.extend(
            flags
                .to_str()
                .ok_or("non-UTF-8 encoded rustflags")?
                .split('\x1f')
                .filter(|flag| !flag.is_empty())
                .map(str::to_owned),
        );
    } else if let Some(flags) = std::env::var_os("RUSTFLAGS") {
        rustflags.extend(
            flags
                .to_str()
                .ok_or("non-UTF-8 rustflags")?
                .split_whitespace()
                .map(str::to_owned),
        );
    }
    if !rustflags.is_empty() {
        command.env("CARGO_ENCODED_RUSTFLAGS", rustflags.join("\x1f"));
    }
    Ok(command)
}

#[cfg(unix)]
fn execute(
    project: &Path,
    isolation: &Path,
    args: &[String],
    options: &VerificationOptions,
) -> Result<VerificationCommandReport, BoxError> {
    execute_wrapped(project, isolation, args, options, None)
}

#[cfg(unix)]
fn execute_wrapped(
    project: &Path,
    isolation: &Path,
    args: &[String],
    options: &VerificationOptions,
    wrapper: Option<&Path>,
) -> Result<VerificationCommandReport, BoxError> {
    execute_wrapped_observed(project, isolation, args, options, wrapper, &mut |_| {})
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
fn execute_wrapped_observed(
    project: &Path,
    isolation: &Path,
    args: &[String],
    options: &VerificationOptions,
    wrapper: Option<&Path>,
    progress: &mut dyn FnMut(super::MacheteProgress),
) -> Result<VerificationCommandReport, BoxError> {
    reject_ancestor_configuration(project)?;
    let home = isolation.join("home");
    let cargo_home = isolation.join("cargo-home");
    let target = isolation.join("target");
    let tmp = isolation.join("tmp");
    for path in [&home, &cargo_home, &target, &tmp] {
        fs::create_dir_all(path)?;
    }
    let mut report = VerificationCommandReport {
        arguments: args.to_vec(),
        status: VerificationStatus::EnvironmentFailure,
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        output_truncated: false,
    };
    let mut command = isolated_command(project, isolation, args, options)?;
    if let Some(wrapper) = wrapper {
        command
            .env("RUSTC_WORKSPACE_WRAPPER", wrapper)
            .env("CLIPPIER_CAPTURE_DIR", isolation.join("invocations"))
            .env("CLIPPIER_RECORD_STORE", isolation.join(RECORD_STORE));
    }
    let deadline = Instant::now()
        .checked_add(Duration::from_millis(options.timeout_ms))
        .ok_or("verification deadline overflows monotonic clock")?;
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            report.stderr = error.to_string();
            return Ok(report);
        }
    };
    let stdout = child.stdout.take().ok_or("missing child stdout")?;
    let stderr = child.stderr.take().ok_or("missing child stderr")?;
    let (updates, live) = std::sync::mpsc::sync_channel(32);
    let out = capture_live(stdout, options.max_output_bytes, Some(updates));
    let err = capture(stderr, options.max_output_bytes);
    let started = Instant::now();
    let mut next_heartbeat = started;
    let mut latest = String::new();
    let mut last_activity = started;
    let mut observed = 0_usize;
    let idle_limit = options.idle_timeout_ms.map(Duration::from_millis);
    let mut stalled = false;
    // Long native builds (build scripts compiling C/C++) report nothing to Cargo
    // until they finish; CPU use by the command's process group is progress too.
    let cpu_interval = idle_limit.map_or(Duration::from_secs(5), |limit| {
        (limit / 3).clamp(Duration::from_millis(50), Duration::from_secs(5))
    });
    let mut cpu_ticks = idle_limit.and_then(|_| process_group_cpu_ticks(child.id()));
    let mut next_cpu_sample = started + cpu_interval;
    loop {
        if compiler_cancellation_requested() {
            report.status = VerificationStatus::Cancelled;
            break;
        }
        for message in live.try_iter() {
            latest = message;
            observed += 1;
            last_activity = Instant::now();
        }
        if idle_limit.is_some() && Instant::now() >= next_cpu_sample {
            let sample = process_group_cpu_ticks(child.id());
            if sample.is_some_and(|ticks| cpu_ticks.is_none_or(|before| ticks > before)) {
                last_activity = Instant::now();
            }
            cpu_ticks = sample.or(cpu_ticks);
            next_cpu_sample = Instant::now() + cpu_interval;
        }
        if Instant::now() >= next_heartbeat {
            progress(super::MacheteProgress::Compiler {
                phase: format!(
                    "{} · {}m {:02}s elapsed · {} artifacts observed (not accepted coverage) · {}s since artifact · {}s remaining · latest: {}",
                    args.first().map_or("Cargo", String::as_str),
                    started.elapsed().as_secs() / 60,
                    started.elapsed().as_secs() % 60,
                    observed,
                    last_activity.elapsed().as_secs(),
                    deadline.saturating_duration_since(Instant::now()).as_secs(),
                    latest
                ),
            });
            next_heartbeat = Instant::now() + Duration::from_secs(1);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                report.exit_code = status.code();
                report.status = if status.success() {
                    VerificationStatus::Passed
                } else {
                    VerificationStatus::Failed
                };
                break;
            }
            Ok(None) if idle_limit.is_some_and(|limit| last_activity.elapsed() >= limit) => {
                report.status = VerificationStatus::TimedOut;
                stalled = true;
                break;
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                report.status = VerificationStatus::TimedOut;
                break;
            }
            Err(error) => {
                report.stderr = error.to_string();
                break;
            }
        }
    }
    // Fixed infrastructure script: only the numeric process-group ID is passed
    // as data. Use POSIX `-s KILL --`: dash rejects `-KILL --`, while the
    // builtin also works on Nix without /bin/kill.
    let cleanup = Command::new("/bin/sh")
        .env_clear()
        .args([
            "-c",
            "kill -s KILL -- \"$1\"",
            "clippier-process-cleanup",
            &format!("-{}", child.id()),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if cleanup.is_err() {
        report.status = VerificationStatus::EnvironmentFailure;
    }
    let _ = child.kill();
    let _ = child.wait();
    for (receiver, destination) in [(out, &mut report.stdout), (err, &mut report.stderr)] {
        match receiver.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok((bytes, truncated))) => {
                *destination = String::from_utf8_lossy(&bytes).into_owned();
                report.output_truncated |= truncated;
            }
            Ok(Err(error)) => {
                *destination = error.to_string();
                report.status = VerificationStatus::EnvironmentFailure;
            }
            Err(error) => {
                *destination = format!("output capture failed: {error}");
                report.status = VerificationStatus::EnvironmentFailure;
            }
        }
    }
    if stalled {
        use std::fmt::Write as _;
        let _ = writeln!(
            report.stderr,
            "\n[clippier] stopped after {}s without a completed Cargo artifact or CPU use (idle_timeout_ms)",
            last_activity.elapsed().as_secs()
        );
    }
    Ok(report)
}

/// Total CPU time consumed by live members of a process group, from `/proc`.
/// Values are only compared for growth; `None` where unavailable.
#[cfg(target_os = "linux")]
fn process_group_cpu_ticks(group: u32) -> Option<u64> {
    let mut total = 0_u64;
    let mut members = 0_usize;
    for entry in fs::read_dir("/proc").ok()? {
        let Ok(entry) = entry else { continue };
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
        {
            continue;
        }
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // Fields after the parenthesized command name: state, ppid, pgrp, ...,
        // utime (index 11), stime, cutime, cstime.
        let Some((_, fields)) = stat.rsplit_once(')') else {
            continue;
        };
        let fields = fields.split_whitespace().collect::<Vec<_>>();
        if fields.get(2).and_then(|pgrp| pgrp.parse::<u32>().ok()) != Some(group) {
            continue;
        }
        members += 1;
        for index in 11..=14 {
            total = total.saturating_add(
                fields
                    .get(index)
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0),
            );
        }
    }
    (members > 0).then_some(total)
}

#[cfg(not(target_os = "linux"))]
const fn process_group_cpu_ticks(_group: u32) -> Option<u64> {
    None
}

fn reject_ancestor_configuration(project: &Path) -> Result<(), BoxError> {
    for ancestor in project.ancestors().skip(1) {
        if ancestor.join(".cargo").exists() || ancestor.join("Cargo.toml").exists() {
            return Err(format!(
                "temporary project has ambiguous ancestor Cargo configuration: {}",
                ancestor.display()
            )
            .into());
        }
    }
    Ok(())
}

// Display-only bounded protocol observation. Never contributes semantic evidence
// and never blocks draining the supervised child output.
fn observe_cargo_lines(
    bytes: &[u8],
    line: &mut Vec<u8>,
    oversized: &mut bool,
    updates: &std::sync::mpsc::SyncSender<String>,
) {
    for byte in bytes {
        if *byte == b'\n' {
            if !*oversized
                && let Ok(event) = serde_json::from_slice::<serde_json::Value>(line)
                && event["reason"] == "compiler-artifact"
                && let Some(name) = event["target"]["name"].as_str()
            {
                let _ = updates.try_send(format!(
                    "last Cargo artifact: {}",
                    name.chars()
                        .filter(|ch| !ch.is_control())
                        .take(100)
                        .collect::<String>()
                ));
            }
            line.clear();
            *oversized = false;
        } else if !*oversized {
            if line.len() < 64 * 1024 {
                line.push(*byte);
            } else {
                line.clear();
                *oversized = true;
            }
        }
    }
}

fn capture(
    reader: impl Read + Send + 'static,
    maximum: usize,
) -> std::sync::mpsc::Receiver<std::io::Result<(Vec<u8>, bool)>> {
    capture_live(reader, maximum, None)
}

fn capture_live(
    mut reader: impl Read + Send + 'static,
    maximum: usize,
    updates: Option<std::sync::mpsc::SyncSender<String>>,
) -> std::sync::mpsc::Receiver<std::io::Result<(Vec<u8>, bool)>> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = (|| {
            let mut bytes = Vec::new();
            let mut truncated = false;
            let mut buffer = [0; 8192];
            let mut line = Vec::new();
            let mut oversized = false;
            loop {
                let count = reader.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                if let Some(updates) = &updates {
                    observe_cargo_lines(&buffer[..count], &mut line, &mut oversized, updates);
                }
                let retain = count.min(maximum.saturating_sub(bytes.len()));
                bytes.extend_from_slice(&buffer[..retain]);
                truncated |= retain < count;
            }
            Ok((bytes, truncated))
        })();
        let _ = sender.send(result);
    });
    receiver
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn toolchain(root: &Path, script: &str) -> VerificationOptions {
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        for (name, contents) in [("cargo", script), ("rustc", "#!/bin/sh\nexit 0\n")] {
            let path = bin.join(name);
            fs::write(&path, contents).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        VerificationOptions {
            allow_execution: true,
            cargo_path: bin.join("cargo"),
            rustc_path: bin.join("rustc"),
            profiles: vec![VerificationProfile {
                name: "fixture".into(),
                ..VerificationProfile::default()
            }],
            ..VerificationOptions::default()
        }
    }

    fn compiler_dependency_fixture() -> (CompilerDependencyOptions, VerificationCommandReport) {
        let options = CompilerDependencyOptions {
            verification: VerificationOptions::default(),
            profile: VerificationProfile {
                name: "unit".into(),
                ..Default::default()
            },
            package: "consumer".into(),
            owner_manifest: "Cargo.toml".into(),
            target: super::super::generated::GeneratedTargetRole::Library,
        };
        let target = serde_json::json!({"name":"consumer", "kind":["lib"], "src_path":"/project/src/lib.rs"});
        let artifact = serde_json::json!({"reason":"compiler-artifact", "package_id":"consumer-id", "target":target, "manifest_path":"/project/Cargo.toml", "features":["enabled"], "fresh":false});
        let message = serde_json::json!({"reason":"compiler-message", "package_id":"consumer-id", "target":target, "message":{"code":{"code":"unused_crate_dependencies"}, "message":"extern crate `unused_alias` is unused in crate `consumer`"}});
        let finished = serde_json::json!({"reason":"build-finished", "success":true});
        let command = VerificationCommandReport {
            arguments: Vec::new(),
            status: VerificationStatus::Passed,
            exit_code: Some(0),
            stdout: format!("{message}\n{artifact}\n{finished}\n"),
            stderr: String::new(),
            output_truncated: false,
        };
        (options, command)
    }

    #[test]
    fn resolved_protocol_requires_explicit_event_and_exact_artifact_inventory() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let invocations = root.path().join("invocations");
        let target_dir = root.path().join("target");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&invocations).unwrap();
        fs::create_dir(&target_dir).unwrap();
        let dependency = target_dir.join("libdependency.rlib");
        fs::write(&dependency, "artifact bytes").unwrap();
        let (mut options, mut command) = compiler_dependency_fixture();
        options.verification.rustc_path = "/tools/rustc".into();
        command.stdout = command
            .stdout
            .replace("/project", project.to_str().unwrap());
        // Protocol fixtures add complete Cargo artifact filenames and a structured
        // empty list: this is a positive exhaustive event, not inferred silence.
        let mut events: Vec<serde_json::Value> = command
            .stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        events.remove(0);
        events[0]["filenames"] = serde_json::json!([]);
        let target = events[0]["target"].clone();
        let structured = serde_json::json!({"reason":"compiler-message", "package_id":"consumer-id", "target":target,
            "message":{"$message_type":"unused_extern", "lint_level":"force-warn", "unused_extern_names":[]}});
        events.insert(0, structured);
        events.insert(0, serde_json::json!({"reason":"compiler-artifact", "package_id":"dep-id", "filenames":[dependency], "target":{"name":"dependency","kind":["lib"]}}));
        command.stdout = events
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let fields = [
            project.to_string_lossy().into_owned(),
            "consumer".into(),
            "/tools/rustc".into(),
            "--crate-name".into(),
            "consumer".into(),
            "src/lib.rs".into(),
            "-Zunstable-options".into(),
            "--json=unused-externs".into(),
            "--force-warn=unused-crate-dependencies".into(),
            "--extern".into(),
            format!("dependency={}", dependency.display()),
        ];
        let bytes = fields
            .iter()
            .flat_map(|field| field.as_bytes().iter().copied().chain(std::iter::once(0)))
            .collect::<Vec<_>>();
        fs::write(invocations.join("1.args"), bytes).unwrap();
        fs::write(
            invocations.join("1.cwd"),
            format!("{}\n", project.display()),
        )
        .unwrap();
        let (_, facts) = resolved_capture(&command, &project, &invocations, &options).unwrap();
        assert_eq!(facts.len(), 1);
        assert!(facts[0].used);
        assert_eq!(facts[0].package_id, "dep-id");
        assert_eq!(
            facts[0].artifact_identity,
            bounded_identity(&dependency).unwrap()
        );
        events[1]["message"]["unused_extern_names"] = serde_json::json!(["dependency"]);
        events[1]["message"]["lint_level"] = serde_json::json!("warn");
        command.stdout = events
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(resolved_capture(&command, &project, &invocations, &options).is_err());
        events[1]["message"]["lint_level"] = serde_json::json!("force-warn");
        command.stdout = events
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !resolved_capture(&command, &project, &invocations, &options)
                .unwrap()
                .1[0]
                .used
        );
        events[1]["message"]["unused_extern_names"] = serde_json::json!(["outside_inventory"]);
        command.stdout = events
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(resolved_capture(&command, &project, &invocations, &options).is_err());
        events.remove(1);
        command.stdout = events
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(resolved_capture(&command, &project, &invocations, &options).is_err());
    }

    #[test]
    fn extern_inventory_rejects_unsupported_modifiers_duplicates_and_truncation() {
        for args in [
            vec!["--extern", "unknown:dep=/tmp/a"],
            vec!["--extern", "dep"],
            vec!["--extern=dep=/tmp/a", "--extern=dep=/tmp/b"],
            vec!["--extern=dep=relative"],
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(extern_arguments(&args).is_err());
        }
        assert!(nul_fields(b"not-terminated").is_err());
        let args = vec!["--extern=alias=/tmp/with space/artifact".to_owned()];
        assert_eq!(
            extern_arguments(&args).unwrap()["alias"],
            Path::new("/tmp/with space/artifact")
        );
    }

    #[test]
    fn compiler_dependency_protocol_accepts_only_explicit_scoped_observations() {
        let (options, mut command) = compiler_dependency_fixture();
        let unrelated = command
            .stdout
            .lines()
            .next()
            .unwrap()
            .replace("consumer-id", "other-package");
        command.stdout = format!("{unrelated}\n{}", command.stdout);
        let observation =
            compiler_dependency_observations(&command, Path::new("/project"), &options).unwrap();
        assert_eq!(
            observation.unused_externs,
            BTreeSet::from(["unused_alias".into()])
        );
        assert_eq!(observation.features, BTreeSet::from(["enabled".into()]));
        command.stdout = command
            .stdout
            .lines()
            .filter(|line| !line.contains("compiler-message"))
            .collect::<Vec<_>>()
            .join("\n");
        let observation =
            compiler_dependency_observations(&command, Path::new("/project"), &options).unwrap();
        assert!(observation.unused_externs.is_empty());
        let mut wrong = options;
        wrong.owner_manifest = "other/Cargo.toml".into();
        assert!(compiler_dependency_observations(&command, Path::new("/project"), &wrong).is_err());
    }

    #[test]
    fn compiler_dependency_protocol_rejects_incomplete_or_unrecognized_capture() {
        let (options, command) = compiler_dependency_fixture();
        for (old, new) in [
            ("\"fresh\":false", "\"fresh\":true"),
            ("\"success\":true", "\"success\":false"),
            ("unused_crate_dependencies", "unknown_lints"),
            (
                "extern crate `unused_alias` is unused in crate `consumer`",
                "changed diagnostic format",
            ),
            ("/project/src/lib.rs", "/outside/lib.rs"),
            ("crate `consumer`", "crate `wrong`"),
        ] {
            let mut changed = command.clone();
            assert!(changed.stdout.contains(old));
            changed.stdout = changed.stdout.replace(old, new);
            assert!(
                compiler_dependency_observations(&changed, Path::new("/project"), &options)
                    .is_err()
            );
        }
        let mut changed = command.clone();
        changed.output_truncated = true;
        assert!(
            compiler_dependency_observations(&changed, Path::new("/project"), &options).is_err()
        );
        changed = command;
        changed.status = VerificationStatus::Failed;
        assert!(
            compiler_dependency_observations(&changed, Path::new("/project"), &options).is_err()
        );
    }

    #[test]
    fn compiler_dependency_command_is_consent_gated_and_selects_one_unit() {
        let tool = tempfile::tempdir().unwrap();
        let (mut options, _) = compiler_dependency_fixture();
        assert!(compiler_dependency_command(&options).is_err());
        options.verification = toolchain(tool.path(), "#!/bin/sh\nexit 0\n");
        let (_, _, args) = compiler_dependency_command(&options).unwrap();
        assert_eq!(args[0], "rustc");
        for flag in [
            "--offline",
            "--locked",
            "--lib",
            "--message-format=json",
            "--force-warn=unused-crate-dependencies",
        ] {
            assert!(args.iter().any(|arg| arg == flag));
        }
        options.target = super::super::generated::GeneratedTargetRole::Binary("tool".into());
        assert!(
            compiler_dependency_command(&options)
                .unwrap()
                .2
                .windows(2)
                .any(|pair| pair == ["--bin", "tool"])
        );
        options.target = super::super::generated::GeneratedTargetRole::BuildScript;
        assert!(compiler_dependency_command(&options).is_err());
    }

    #[test]
    fn expansion_input_limits_cover_count_and_depth() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("nested")).unwrap();
        fs::write(root.path().join("nested/a"), "1234").unwrap();
        fs::write(root.path().join("b"), "5678").unwrap();
        let limits = MacroExpansionLimits {
            max_input_files: 1,
            ..Default::default()
        };
        limits.validate().unwrap();
        assert!(
            fingerprint_with_limits(root.path(), root.path(), &mut Vec::new(), &limits).is_err()
        );
        fs::create_dir(root.path().join("nested/deeper")).unwrap();
        let limits = MacroExpansionLimits {
            max_directory_depth: 1,
            ..Default::default()
        };
        assert!(
            fingerprint_with_limits(root.path(), root.path(), &mut Vec::new(), &limits).is_err()
        );
        assert!(
            MacroExpansionLimits {
                max_input_files: 0,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn general_expansion_selects_binary_and_never_reuses_prior_output() {
        let tools = tempfile::tempdir().unwrap();
        let log = tools.path().join("calls");
        let policy = toolchain(
            tools.path(),
            &format!(
                "#!/bin/sh\nprintf 'called\\n' >> '{}'\ncase \"$*\" in *'--bin tool -- -Zunpretty=expanded'*) ;; *) exit 9;; esac\nprintf 'pub fn expanded() {{}}\\n'\n",
                log.display()
            ),
        );
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname='capture'\nversion='0.1.0'\n",
        )
        .unwrap();
        let options = CompilerDependencyOptions {
            verification: policy,
            profile: VerificationProfile {
                name: "binary".into(),
                ..Default::default()
            },
            package: "capture".into(),
            owner_manifest: "Cargo.toml".into(),
            target: super::super::generated::GeneratedTargetRole::Binary("tool".into()),
        };
        for expected in 1..=2 {
            let report =
                expand_machete_unit(root.path(), &options, &MacroExpansionLimits::default())
                    .unwrap();
            assert!(report.expansion.expanded_rust.is_some());
            assert_eq!(report.target, options.target);
            assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), expected);
        }
        fs::write(root.path().join("extra"), "").unwrap();
        let limits = MacroExpansionLimits {
            max_input_files: 1,
            ..Default::default()
        };
        assert!(expand_machete_unit(root.path(), &options, &limits).is_err());
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);
    }

    #[test]
    fn expansion_transport_is_typed_offline_locked_and_fingerprinted() {
        let tool = tempfile::tempdir().unwrap();
        let policy = toolchain(
            tool.path(),
            "#!/bin/sh\n[ \"$1\" = rustc ] && [ \"$2\" = --offline ] && [ \"$3\" = --locked ] && [ \"$4\" = --lib ] && [ \"$5\" = -- ] && [ \"$6\" = -Zunpretty=expanded ] || exit 9\n[ -z \"$RUSTC_BOOTSTRAP\" ] && [ -z \"$RUSTC_WRAPPER\" ] || exit 8\nprintf 'pub fn expanded() { alias::call(); }\\n'\n",
        );
        let source = tempfile::tempdir().unwrap();
        fs::write(
            source.path().join("Cargo.toml"),
            "[package]\nname='expansion'\nversion='0.1.0'\n",
        )
        .unwrap();
        let options = ExpansionOptions {
            profile: policy.profiles[0].clone(),
            verification: policy,
            package: None,
        };
        let report = expand_machete_project(source.path(), &options).unwrap();
        assert!(report.expanded_rust.unwrap().contains("alias::call"));
        assert_eq!(report.inputs.len(), 1);
        assert_eq!(report.inputs[0].path, Path::new("Cargo.toml"));
        assert!(!source.path().join("target").exists());
        for identity in [&report.cargo_identity, &report.rustc_identity] {
            assert_eq!(identity.len(), 64);
            assert!(
                identity
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            );
        }
        assert_eq!(
            report.cargo_identity,
            bounded_identity(&options.verification.cargo_path).unwrap()
        );
        assert_eq!(
            report.rustc_identity,
            bounded_identity(&options.verification.rustc_path).unwrap()
        );
    }

    #[test]
    fn executable_identity_is_streamed_sha256_and_rejects_oversized_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("identity");
        fs::write(&path, b"abc").unwrap();
        assert_eq!(
            bounded_identity(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let file = fs::File::create(&path).unwrap();
        file.set_len(128 * 1024 * 1024 + 1).unwrap();
        assert!(
            bounded_identity(&path)
                .unwrap_err()
                .to_string()
                .contains("identity size limit")
        );
    }

    #[test]
    fn deadline_and_output_limits_are_observations_not_proof() {
        let tool = tempfile::tempdir().unwrap();
        let mut options = toolchain(
            tool.path(),
            "#!/bin/sh\nprintf '0123456789'\nwhile :; do :; done\n",
        );
        // Long enough for the script to print under parallel test load.
        options.timeout_ms = 2_000;
        options.max_output_bytes = 3;
        let isolation = tempfile::tempdir().unwrap();
        let project = isolation.path().join("project");
        fs::create_dir(&project).unwrap();
        let report = execute(&project, isolation.path(), &[], &options).unwrap();
        assert!(matches!(report.status, VerificationStatus::TimedOut));
        assert_eq!(report.stdout, "012");
        assert!(report.output_truncated);
    }

    #[test]
    fn idle_timeout_stops_stalled_commands_but_not_progressing_ones() {
        let tool = tempfile::tempdir().unwrap();
        let isolation = tempfile::tempdir().unwrap();
        let project = isolation.path().join("project");
        fs::create_dir(&project).unwrap();
        let mut stalled = toolchain(tool.path(), "#!/bin/sh\nwhile :; do sleep 1; done\n");
        stalled.timeout_ms = 60_000;
        stalled.idle_timeout_ms = Some(300);
        let started = Instant::now();
        let report = execute(&project, isolation.path(), &[], &stalled).unwrap();
        assert!(matches!(report.status, VerificationStatus::TimedOut));
        assert!(
            report.stderr.contains("idle_timeout_ms"),
            "{}",
            report.stderr
        );
        assert!(started.elapsed() < Duration::from_secs(30));

        let artifact = r#"{"reason":"compiler-artifact","target":{"name":"unit"}}"#;
        let tool = tempfile::tempdir().unwrap();
        let mut progressing = toolchain(
            tool.path(),
            &format!("#!/bin/sh\nfor i in 1 2 3 4 5 6; do echo '{artifact}'; sleep 0.2; done\n"),
        );
        progressing.timeout_ms = 60_000;
        progressing.idle_timeout_ms = Some(800);
        let report = execute(&project, isolation.path(), &[], &progressing).unwrap();
        assert!(
            matches!(report.status, VerificationStatus::Passed),
            "{report:?}"
        );

        // A silent but CPU-busy command (a native build script) is not stalled.
        if cfg!(target_os = "linux") {
            let tool = tempfile::tempdir().unwrap();
            let mut busy = toolchain(tool.path(), "#!/bin/sh\nwhile :; do :; done\n");
            busy.timeout_ms = 3_000;
            busy.idle_timeout_ms = Some(600);
            let started = Instant::now();
            let report = execute(&project, isolation.path(), &[], &busy).unwrap();
            assert!(matches!(report.status, VerificationStatus::TimedOut));
            assert!(
                !report.stderr.contains("idle_timeout_ms"),
                "{}",
                report.stderr
            );
            assert!(started.elapsed() >= Duration::from_millis(2_900));
        }
    }

    fn plan_fixture() -> (tempfile::TempDir, MachetePlan) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("src")).unwrap();
        fs::write(root.path().join("Cargo.toml"), "[package]\nname='verification'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nunused='1.0.0'\n").unwrap();
        fs::write(root.path().join("src/lib.rs"), "pub fn library() {}\n").unwrap();
        let plan = super::super::plan_machete(&super::super::MacheteOptions {
            manifest_path: Some(root.path().join("Cargo.toml")),
            ..super::super::MacheteOptions::default()
        })
        .unwrap();
        assert_eq!(plan.changes.len(), 1);
        (root, plan)
    }

    #[test]
    fn no_proposals_skip_project_copy_and_all_compiler_commands() {
        let tool = tempfile::tempdir().unwrap();
        let marker = tool.path().join("executed");
        let policy = toolchain(
            tool.path(),
            &format!("#!/bin/sh\ntouch '{}'\nexit 0\n", marker.display()),
        );
        let (root, _) = plan_fixture();
        fs::write(root.path().join("src/lib.rs"), "pub use unused::Thing;\n").unwrap();
        // Copying would reject this directory, so success also proves no copy.
        fs::create_dir(root.path().join(".cargo")).unwrap();
        let options = MacheteOptions {
            manifest_path: Some(root.path().to_owned()),
            ..Default::default()
        };
        let plan = super::super::plan_machete(&options).unwrap();
        assert!(plan.changes.is_empty());
        for report in [
            verify_machete_plan(&plan, &policy).unwrap(),
            verify_machete(&options, &policy).unwrap(),
        ] {
            assert!(report.profiles.is_empty());
            assert!(
                report
                    .diagnostics
                    .iter()
                    .any(|message| message.contains("no comparisons"))
            );
        }
        assert!(!marker.exists());
        assert!(!root.path().join("target").exists());
    }

    #[test]
    fn uncertain_candidates_are_verified_without_global_apply_authority() {
        let tool = tempfile::tempdir().unwrap();
        let policy = toolchain(tool.path(), "#!/bin/sh\nexit 0\n");
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("src")).unwrap();
        fs::write(root.path().join("Cargo.toml"), "[package]\nname='verification'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nunused='1.0.0'\n").unwrap();
        fs::write(root.path().join("src/lib.rs"), "opaque!();\n").unwrap();
        let options = MacheteOptions {
            manifest_path: Some(root.path().to_owned()),
            ..Default::default()
        };
        let public_plan = super::super::plan_machete(&options).unwrap();
        assert!(!public_plan.report.complete);
        assert!(public_plan.changes.is_empty());
        assert!(verify_machete_plan(&public_plan, &policy).is_err());
        assert!(super::super::apply_machete_plan(&public_plan).is_err());
        let private_plan = plan_machete_candidates(&options).unwrap();
        assert!(!private_plan.complete);
        assert_eq!(private_plan.changes.len(), 1);
        assert!(super::super::apply_machete_plan(&private_plan).is_err());
        let before = fs::read(root.path().join("Cargo.toml")).unwrap();
        let report = verify_machete(&options, &policy).unwrap();
        assert!(matches!(
            report.profiles[0].outcome,
            VerificationOutcome::CandidateCompiled
        ));
        assert_eq!(fs::read(root.path().join("Cargo.toml")).unwrap(), before);
        assert!(
            !super::super::plan_machete(&options)
                .unwrap()
                .report
                .complete
        );
    }

    #[test]
    fn baselines_are_reused_per_equivalent_unit_group_but_not_between_calls() {
        let tool = tempfile::tempdir().unwrap();
        let log = tool.path().join("commands");
        let mut options = toolchain(
            tool.path(),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\nexit 0\n",
                log.display()
            ),
        );
        options.individual = true;
        options.profiles.push(VerificationProfile {
            name: "second".into(),
            ..Default::default()
        });
        let (_root, plan) = plan_fixture();
        for expected in [9, 18] {
            let report = verify_machete_plan(&plan, &options).unwrap();
            assert_eq!(report.profiles.len(), 4);
            // Equivalent profile labels share one baseline, with four preparations
            // and four independent candidates. A new call must rerun its baseline.
            assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), expected);
            assert!(
                report.profiles.iter().all(|profile| matches!(
                    profile.outcome,
                    VerificationOutcome::CandidateCompiled
                ))
            );
            assert!(
                report
                    .profiles
                    .iter()
                    .all(|profile| profile.manifests == [plan.changes[0].path.clone()])
            );
        }
    }

    #[test]
    fn artifact_trees_are_pruned_without_traversing_but_generated_inputs_survive() {
        let root = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir().unwrap();
        for directory in ["target/debug", ".git/objects", "generated"] {
            fs::create_dir_all(root.path().join(directory)).unwrap();
        }
        for directory in ["target/debug", ".git/objects"] {
            std::os::unix::fs::symlink("/missing", root.path().join(directory).join("unreadable"))
                .unwrap();
        }
        fs::write(
            root.path().join("generated/source.rs"),
            "pub fn generated() {}\n",
        )
        .unwrap();
        let copy = output.path().join("project");
        copy_project(root.path(), &copy, root.path()).unwrap();
        assert!(!copy.join("target").exists());
        assert!(!copy.join(".git").exists());
        assert_eq!(
            fs::read(copy.join("generated/source.rs")).unwrap(),
            fs::read(root.path().join("generated/source.rs")).unwrap()
        );
    }

    #[test]
    fn required_pruned_inputs_fail_instead_of_silently_disappearing() {
        let (root, mut plan) = plan_fixture();
        for directory in ["target", ".git"] {
            let path = root.path().join(directory).join("generated.rs");
            plan.snapshots
                .insert(path.clone(), Some(b"generated".to_vec()));
            assert!(
                validate_pruned_inputs(&plan, root.path())
                    .unwrap_err()
                    .to_string()
                    .contains("required input")
            );
            plan.snapshots.remove(&path);
            plan.snapshots.insert(path.clone(), None);
            assert!(validate_pruned_inputs(&plan, root.path()).is_err());
            plan.snapshots.remove(&path);
        }
        let path = root.path().join("generated.rs");
        plan.snapshots.insert(path, Some(b"generated".to_vec()));
        assert!(validate_pruned_inputs(&plan, root.path()).is_ok());
    }

    #[test]
    fn baseline_candidate_success_failure_and_not_run_are_distinguished() {
        for (script, expected_baseline, expected_candidate) in [
            ("#!/bin/sh\nexit 0\n", "PASSED", "PASSED"),
            (
                "#!/bin/sh\n[ \"$1\" = generate-lockfile ] && exit 0\nfound=false\nwhile IFS= read -r line; do case \"$line\" in *unused*) found=true;; esac; done < Cargo.toml\n[ \"$found\" = true ] && exit 0\nexit 7\n",
                "PASSED",
                "FAILED",
            ),
            ("#!/bin/sh\nexit 6\n", "FAILED", "NOT_RUN"),
        ] {
            let tool = tempfile::tempdir().unwrap();
            let options = toolchain(tool.path(), script);
            let (root, plan) = plan_fixture();
            let before = fs::read(root.path().join("Cargo.toml")).unwrap();
            let report = verify_machete_plan(&plan, &options).unwrap();
            assert_eq!(report.profiles.len(), 1);
            let profile = &report.profiles[0];
            assert_eq!(
                serde_json::to_value(&profile.baseline.status).unwrap(),
                expected_baseline
            );
            assert_eq!(
                serde_json::to_value(&profile.candidate_result.status).unwrap(),
                expected_candidate
            );
            assert_eq!(
                serde_json::to_value(profile.outcome).unwrap(),
                match expected_candidate {
                    "PASSED" => "CANDIDATE_COMPILED",
                    "FAILED" => "CANDIDATE_FAILED",
                    _ => "UNKNOWN",
                }
            );
            assert_eq!(fs::read(root.path().join("Cargo.toml")).unwrap(), before);
            assert!(!root.path().join("target").exists());
            assert!(!root.path().join("Cargo.lock").exists());
        }
    }

    #[test]
    fn scratch_preparation_is_offline_shared_and_failures_skip_compile() {
        for fail_preparation in [false, true] {
            let tool = tempfile::tempdir().unwrap();
            let options = toolchain(
                tool.path(),
                &format!(
                    "#!/bin/sh\nif [ \"$1\" = generate-lockfile ]; then\n [ \"$2\" = --offline ] && [ \"$#\" = 2 ] || exit 8\n {}\n printf scratch-lock > Cargo.lock\n printf ready > \"$CARGO_HOME/prepared\"\n exit 0\nfi\n[ \"$1\" = check ] && [ \"$2\" = --offline ] && [ \"$3\" = --locked ] || exit 7\nfound=false\nwhile IFS= read -r line; do case \"$line\" in *unused*) found=true;; esac; done < Cargo.toml\nif [ \"$found\" = false ]; then [ -f \"$CARGO_HOME/prepared\" ] && [ -f Cargo.lock ] || exit 6; fi\nexit 0\n",
                    if fail_preparation { "exit 5" } else { ":" }
                ),
            );
            let (root, plan) = plan_fixture();
            let report = verify_machete_plan(&plan, &options).unwrap();
            let observed = &report.profiles[0];
            assert!(matches!(
                observed.baseline.status,
                VerificationStatus::Passed
            ));
            let preparation = observed.candidate_preparation.as_ref().unwrap();
            assert_eq!(preparation.arguments, ["generate-lockfile", "--offline"]);
            if fail_preparation {
                assert!(matches!(preparation.status, VerificationStatus::Failed));
                assert!(matches!(
                    observed.candidate_result.status,
                    VerificationStatus::NotRun
                ));
            } else {
                assert!(matches!(preparation.status, VerificationStatus::Passed));
                assert!(matches!(
                    observed.candidate_result.status,
                    VerificationStatus::Passed
                ));
            }
            assert!(!root.path().join("Cargo.lock").exists());
        }
    }

    #[test]
    fn compiler_resource_limits_are_applied_and_invalid_limits_fail_closed() {
        let tools = tempfile::tempdir().unwrap();
        let mut policy = toolchain(
            tools.path(),
            "#!/bin/sh\nulimit -v\nprintf '%s' \"$CARGO_ENCODED_RUSTFLAGS\"\n",
        );
        policy.max_memory_bytes = Some(512 * 1024 * 1024);
        policy.macro_recursion_limit = Some(73);
        let isolation = tempfile::tempdir().unwrap();
        let project = isolation.path().join("project");
        fs::create_dir(&project).unwrap();
        validate_options(&policy).unwrap();
        let command = execute(&project, isolation.path(), &["check".into()], &policy).unwrap();
        assert!(
            matches!(command.status, VerificationStatus::Passed),
            "{command:?}"
        );
        assert!(command.stdout.starts_with("524288\n"), "{}", command.stdout);
        assert!(command.stdout.contains("recursion_limit=\"73\""));
        policy.max_memory_bytes = Some(1);
        assert!(validate_options(&policy).is_err());
        policy.max_memory_bytes = None;
        policy.macro_recursion_limit = Some(0);
        assert!(validate_options(&policy).is_err());
    }

    #[test]
    fn compiler_heartbeat_arrives_while_process_is_still_running() {
        let tool = tempfile::tempdir().unwrap();
        let directories = std::env::var_os("PATH").unwrap();
        let sleep = std::env::split_paths(&directories)
            .map(|directory| directory.join("sleep"))
            .find(|path| path.is_file())
            .unwrap();
        let options = toolchain(
            tool.path(),
            &format!(
                "#!/bin/sh\n'{}' 1 || exit 9\nprintf finished\n",
                sleep.display()
            ),
        );
        let project = tempfile::tempdir().unwrap();
        let isolation = tempfile::tempdir().unwrap();
        let mut events = 0;
        let started = Instant::now();
        let mut first = None;
        let result = execute_wrapped_observed(
            project.path(),
            isolation.path(),
            &["check".into()],
            &options,
            None,
            &mut |event| {
                if matches!(event, super::super::MacheteProgress::Compiler { .. }) {
                    events += 1;
                    first.get_or_insert_with(|| started.elapsed());
                }
            },
        )
        .unwrap();
        assert!(matches!(result.status, VerificationStatus::Passed));
        assert!(events >= 2);
        assert!(first.unwrap() < Duration::from_millis(500));
        assert_eq!(result.stdout, "finished");
    }

    #[test]
    fn execution_is_copied_and_environment_is_scrubbed() {
        let tool = tempfile::tempdir().unwrap();
        let options = toolchain(
            tool.path(),
            "#!/bin/sh\nif [ \"$1\" = generate-lockfile ]; then [ \"$2\" = --offline ] || exit 9; printf prepared > \"$CARGO_HOME/prepared\"; exit 0; fi\n[ \"$1\" = check ] && [ \"$2\" = --offline ] && [ \"$3\" = --locked ] || exit 9\n[ -z \"$RUSTC_WRAPPER\" ] && [ -z \"$RUSTFLAGS\" ] || exit 8\n[ -d \"$CARGO_HOME\" ] && [ -d \"$CARGO_TARGET_DIR\" ] && [ -d \"$HOME\" ] || exit 7\nprintf changed > Cargo.toml\nprintf lock > Cargo.lock\nprintf build > \"$CARGO_TARGET_DIR/artifact\"\n",
        );
        let (root, plan) = plan_fixture();
        let before = fs::read(root.path().join("Cargo.toml")).unwrap();
        let report = verify_machete_plan(&plan, &options).unwrap();
        assert!(matches!(
            report.profiles[0].baseline.status,
            VerificationStatus::Passed
        ));
        assert!(matches!(
            report.profiles[0].candidate_result.status,
            VerificationStatus::Passed
        ));
        assert_eq!(fs::read(root.path().join("Cargo.toml")).unwrap(), before);
        assert!(!root.path().join("Cargo.lock").exists());
    }

    #[test]
    fn stale_and_tampered_plans_fail_before_any_command() {
        let tool = tempfile::tempdir().unwrap();
        let marker = tool.path().join("executed");
        let options = toolchain(
            tool.path(),
            &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        );
        let (root, mut plan) = plan_fixture();
        plan.changes[0].after.push_str("# tampered\n");
        assert!(verify_machete_plan(&plan, &options).is_err());
        assert!(!marker.exists());
        let (_, plan) = plan_fixture();
        fs::write(root.path().join("src/lib.rs"), "changed").unwrap();
        // The dropped fixture above is stale through deletion as well.
        assert!(verify_machete_plan(&plan, &options).is_err());
        let (root, plan) = plan_fixture();
        fs::write(root.path().join("src/lib.rs"), "pub fn changed() {}\n").unwrap();
        assert!(verify_machete_plan(&plan, &options).is_err());
        assert!(!marker.exists());
    }

    #[test]
    fn project_configuration_and_symlinks_are_rejected_without_execution() {
        let tool = tempfile::tempdir().unwrap();
        let marker = tool.path().join("executed");
        let options = toolchain(
            tool.path(),
            &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        );
        for name in [".cargo", "rust-toolchain", "rust-toolchain.toml", "linked"] {
            let (root, _) = plan_fixture();
            if name == ".cargo" {
                fs::create_dir(root.path().join(name)).unwrap();
            } else if name == "linked" {
                std::os::unix::fs::symlink("src/lib.rs", root.path().join(name)).unwrap();
            } else {
                fs::write(root.path().join(name), "nightly").unwrap();
            }
            // Use expansion to inspect a full project without discovery rejecting the fixture first.
            let expanded = expand_machete_project(
                root.path(),
                &ExpansionOptions {
                    profile: options.profiles[0].clone(),
                    verification: options.clone(),
                    package: None,
                },
            );
            assert!(expanded.is_err(), "{name}");
            assert!(!marker.exists());
        }
    }

    #[test]
    fn selected_profile_arguments_are_declared_and_injection_is_rejected() {
        let profile = VerificationProfile {
            name: "coverage".into(),
            operation: VerificationOperation::TestNoRun,
            packages: vec!["fixture".into()],
            features: vec!["optional".into()],
            no_default_features: true,
            all_targets: true,
            release: true,
            target: Some("x86_64-unknown-linux-gnu".into()),
            ..VerificationProfile::default()
        };
        assert_eq!(
            arguments(&profile),
            [
                "test",
                "--offline",
                "--locked",
                "--no-run",
                "--no-default-features",
                "--all-targets",
                "--release",
                "--package",
                "fixture",
                "--features",
                "optional",
                "--target",
                "x86_64-unknown-linux-gnu"
            ]
        );
        let tool = tempfile::tempdir().unwrap();
        let mut options = toolchain(tool.path(), "#!/bin/sh\nexit 0\n");
        options.profiles[0].features = vec!["x;touch /tmp/injected".into()];
        assert!(validate_options(&options).is_err());
    }

    #[test]
    fn successful_parent_does_not_leave_background_processes_holding_pipes() {
        let tool = tempfile::tempdir().unwrap();
        let options = toolchain(
            tool.path(),
            "#!/bin/sh\n(while :; do :; done) &\nprintf complete\nexit 0\n",
        );
        let isolation = tempfile::tempdir().unwrap();
        let project = isolation.path().join("project");
        fs::create_dir(&project).unwrap();
        let started = Instant::now();
        let report = execute(&project, isolation.path(), &[], &options).unwrap();
        assert!(matches!(report.status, VerificationStatus::Passed));
        assert_eq!(report.stdout, "complete");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn unsupported_stable_like_expansion_is_actionable_not_evidence() {
        let tool = tempfile::tempdir().unwrap();
        let options = toolchain(
            tool.path(),
            "#!/bin/sh\nprintf 'unstable option requires nightly' >&2\nexit 1\n",
        );
        let (root, _) = plan_fixture();
        let report = expand_machete_project(
            root.path(),
            &ExpansionOptions {
                profile: options.profiles[0].clone(),
                verification: options,
                package: None,
            },
        )
        .unwrap();
        assert!(report.expanded_rust.is_none());
        assert!(
            report
                .diagnostics
                .iter()
                .any(|text| text.contains("already installed nightly"))
        );
        assert!(report.command.stderr.contains("requires nightly"));
    }

    #[test]
    fn explicit_linker_is_one_encoded_option_and_invalid_paths_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let mut options = toolchain(root.path(), "#!/bin/sh\nexit 0\n");
        let linker = root.path().join("linker with spaces");
        fs::write(&linker, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&linker, fs::Permissions::from_mode(0o755)).unwrap();
        options.linker_path = Some(linker.clone());
        validate_options(&options).unwrap();
        let command = isolated_command(root.path(), root.path(), &[], &options).unwrap();
        let flags = command
            .get_envs()
            .find(|(key, _)| *key == "CARGO_ENCODED_RUSTFLAGS")
            .unwrap()
            .1
            .unwrap();
        assert_eq!(
            flags,
            std::ffi::OsStr::new(&format!("-Clinker={}", linker.display()))
        );
        // Caller wrappers and bootstrap overrides never reach the isolated
        // build, whatever the test runner (e.g. cargo-llvm-cov) exported.
        for name in [
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC_WRAPPER",
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
            "RUSTC_BOOTSTRAP",
            "RUSTFLAGS",
        ] {
            assert!(
                command
                    .get_envs()
                    .any(|(key, value)| key == name && value.is_none()),
                "{name} must be removed"
            );
        }
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == "CARGO_TERM_COLOR"
                    && value == Some(std::ffi::OsStr::new("never")))
        );
        options.linker_path = Some("relative-linker".into());
        assert!(validate_options(&options).is_err());
        let separated = root.path().join("bad\u{001f}linker");
        fs::write(&separated, "").unwrap();
        options.linker_path = Some(separated);
        assert!(validate_options(&options).is_err());
    }

    #[test]
    fn expansion_report_validation_is_nonexecuting_and_checks_integrity() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname='capture'\nversion='0.1.0'\n",
        )
        .unwrap();
        let tools = tempfile::tempdir().unwrap();
        let cargo = tools.path().join("cargo");
        let rustc = tools.path().join("rustc");
        // Not executable: validation must only read the selected artifacts.
        fs::write(&cargo, "cargo artifact").unwrap();
        fs::write(&rustc, "rustc artifact").unwrap();
        let mut inputs = Vec::new();
        fingerprint_copy(root.path(), root.path(), &mut inputs).unwrap();
        let profile = VerificationProfile {
            name: "captured".into(),
            ..Default::default()
        };
        let text = "pub fn expanded() {}\n";
        let mut report = ExpansionReport {
            profile: profile.clone(),
            cargo_path: cargo.clone(),
            rustc_path: rustc.clone(),
            cargo_identity: bounded_identity(&cargo).unwrap(),
            rustc_identity: bounded_identity(&rustc).unwrap(),
            inputs,
            command: VerificationCommandReport {
                arguments: vec![
                    "rustc".into(),
                    "--offline".into(),
                    "--locked".into(),
                    "--lib".into(),
                    "--".into(),
                    "-Zunpretty=expanded".into(),
                ],
                status: VerificationStatus::Passed,
                exit_code: Some(0),
                stdout: text.into(),
                stderr: String::new(),
                output_truncated: false,
            },
            expanded_rust: Some(text.into()),
            diagnostics: Vec::new(),
        };
        validate_expansion_report(root.path(), &report, &profile, &cargo, &rustc).unwrap();
        report.command.output_truncated = true;
        assert!(validate_expansion_report(root.path(), &report, &profile, &cargo, &rustc).is_err());
        report.command.output_truncated = false;
        report.expanded_rust = Some("pub fn forged() {}".into());
        assert!(validate_expansion_report(root.path(), &report, &profile, &cargo, &rustc).is_err());
        report.expanded_rust = Some(text.into());
        fs::write(&rustc, "changed compiler").unwrap();
        assert!(validate_expansion_report(root.path(), &report, &profile, &cargo, &rustc).is_err());
    }

    #[test]
    fn equivalent_profile_labels_and_selector_order_share_baselines() {
        let first = VerificationProfile {
            name: "first".into(),
            packages: vec!["b".into(), "a".into()],
            features: vec!["two".into(), "one".into()],
            ..Default::default()
        };
        let mut second = first.clone();
        second.name = "second".into();
        second.packages.reverse();
        second.features.reverse();
        second.features.push("one".into());
        assert_eq!(baseline_key(&first), baseline_key(&second));
        second.release = true;
        assert_ne!(baseline_key(&first), baseline_key(&second));
        second.release = false;
        second.target = Some("other-target".into());
        assert_ne!(baseline_key(&first), baseline_key(&second));
    }

    #[test]
    fn expansion_inventory_detects_added_removed_and_changed_inputs() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("src")).unwrap();
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname='capture'\nversion='0.1.0'\n",
        )
        .unwrap();
        fs::write(root.path().join("src/lib.rs"), "pub fn item() {}\n").unwrap();
        let mut inputs = Vec::new();
        fingerprint_copy(root.path(), root.path(), &mut inputs).unwrap();
        validate_capture_inputs(root.path(), &inputs).unwrap();
        // Build artifacts are deliberately outside the copied source inventory.
        fs::create_dir(root.path().join("target")).unwrap();
        fs::write(root.path().join("target/artifact"), "ignored").unwrap();
        validate_capture_inputs(root.path(), &inputs).unwrap();
        fs::write(root.path().join("src/added.rs"), "pub fn added() {}\n").unwrap();
        assert!(validate_capture_inputs(root.path(), &inputs).is_err());
        let mut added = inputs.clone();
        added.push(InputDigest {
            path: "missing.rs".into(),
            len: 0,
            sha256: String::new(),
        });
        assert!(validate_capture_inputs(root.path(), &added).is_err());
        fs::write(root.path().join("src/lib.rs"), "pub fn changed() {}\n").unwrap();
        assert!(validate_capture_inputs(root.path(), &inputs).is_err());
    }

    #[test]
    fn external_workspace_and_dependency_paths_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        for contents in [
            "[dependencies]\nx={path='../outside'}",
            "[workspace]\nmembers=['../outside']",
            "[lib]\npath='/outside/lib.rs'",
        ] {
            let manifest = root.path().join("Cargo.toml");
            fs::write(&manifest, contents).unwrap();
            assert!(validate_manifest(&manifest, root.path()).is_err());
        }
    }
}

#[cfg(not(unix))]
fn execute(
    _: &Path,
    _: &Path,
    _: &[String],
    _: &VerificationOptions,
) -> Result<VerificationCommandReport, BoxError> {
    Err("verification requires Unix process supervision".into())
}
