//! Single-copy, finite-configuration workspace compiler capture.
mod blockers;
mod carry;
mod isolation;
mod scope;
pub use blockers::CompilerBlocker;
pub use scope::ScopeReduction;

/// Resolved name-only extern from the selected toolchain, not a Cargo package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompilerSysrootExtern {
    /// Exact extern alias.
    pub alias: String,
    /// Canonical selected sysroot artifact.
    pub artifact: PathBuf,
    /// SHA-256 of the selected artifact.
    pub artifact_identity: String,
}

use super::{
    BoxError, CompilerExternUsage, InputDigest, MacroExpansionLimits, VerificationCommandReport,
    VerificationOptions, VerificationProfile, VerificationStatus, arguments, bounded_identity,
    execute, execute_wrapped_observed, nul_fields, validate_manifest, validate_options,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// Explicit installed-toolchain policy and optional offline cache source.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceCompilerOptions {
    /// Execution limits and named configurations; empty profiles means default/all targets.
    pub verification: VerificationOptions,
    /// Exact workspace package names; empty selects all workspace members.
    pub packages: Vec<String>,
    /// Canonical Cargo home whose registry/git data is copied, never modified.
    /// Configuration, credentials and global cache databases are not imported.
    pub cargo_cache_root: Option<PathBuf>,
}

/// A metadata-enumerated compilation requirement in one finite configuration.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct WorkspaceRequiredUnit {
    /// Opaque Cargo package identity.
    pub package_id: String,
    /// Cargo package name.
    pub package: String,
    /// Root-relative owning manifest.
    pub owner_manifest: PathBuf,
    /// Root-relative compiler entry source.
    pub source_path: PathBuf,
    /// Cargo target name.
    pub target_name: String,
    /// Target roles, including custom-build.
    pub target_kinds: BTreeSet<String>,
    /// Named finite configuration.
    pub profile: String,
    /// Whether rustc compiles a test harness.
    pub test: bool,
}

/// Declaration identity, without assuming a crate alias is a package name.
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceDependencyDeclaration {
    /// Declaring package identity.
    pub owner_package_id: String,
    /// Declared package name.
    pub package: String,
    /// Exact source spelling of the dependency alias.
    pub alias: String,
    /// normal, dev or build.
    pub kind: String,
    /// Conditional target expression, if any.
    pub target: Option<String>,
    /// Optional dependency gate.
    pub optional: bool,
    /// Resolve graph edges, retaining target/kind and resolved package identity.
    pub resolved_edges: Vec<serde_json::Value>,
    /// Finite metadata configuration.
    pub profile: String,
    /// Features this declaration requests on the dependency (inheritance resolved).
    pub features: Vec<String>,
    /// The declaration requests default features and the resolved package
    /// defines a non-empty `default` feature.
    pub enables_default_features: bool,
}

/// One successful actual rustc invocation with an exhaustive extern protocol.
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceCompilerUnit {
    /// Actual ordered compiler invocation identity; distinct from metadata scope.
    pub invocation: super::CompilerInvocation,
    /// Metadata identity and actual test mode.
    pub scope: WorkspaceRequiredUnit,
    /// Actual rustc --cfg feature names.
    pub features: BTreeSet<String>,
    /// Exact project-relative compiler inputs from this invocation's dep-info.
    /// Does not include inactive module files or imply other cfg coverage.
    pub source_files: BTreeSet<PathBuf>,
    /// Exact passed extern artifacts and compiler-owned classifications.
    pub externs: Vec<CompilerExternUsage>,
    /// Provenance of resolved sysroot externs, excluded from Cargo declaration joins.
    pub sysroot_externs: Vec<CompilerSysrootExtern>,
}

/// Finite compiler coverage. Never a universal dependency-removal certificate.
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceCompilerReport {
    /// All finite profile names requested, including profiles whose metadata failed.
    pub requested_profiles: BTreeSet<String>,
    /// Profiles with successfully validated metadata and enumerated units/declarations.
    /// Missing requested profiles prohibit absence conclusions, not positive usage.
    pub enumerated_profiles: BTreeSet<String>,
    /// Selected executable identity.
    pub cargo_identity: String,
    /// Selected executable identity.
    pub rustc_identity: String,
    /// Whether checkout inputs changed while compilation ran. Compiler facts
    /// are invalidated; callers must refresh source findings before presenting them.
    pub source_changed: bool,
    /// False when some post-execution provenance could not be verified.
    /// Affected units are removed; independently valid units may remain.
    pub inputs_valid: bool,
    /// Copied project input provenance, including sanitized configuration.
    pub inputs: Vec<InputDigest>,
    /// Files created inside the disposable project by build scripts. These are
    /// captured as run provenance, never copied back to the checkout.
    pub generated_inputs: Vec<InputDigest>,
    /// Original local source observations, independent of Cargo metadata success.
    pub source_availability: super::super::source_availability::SourceAvailabilityReport,
    /// Availability observed in the isolated copy; Git metadata may be omitted.
    pub copied_source_availability: super::super::source_availability::SourceAvailabilityReport,
    /// Operational directories omitted from copied input provenance. Active
    /// metadata manifests/targets and dep-info cannot reference these paths.
    pub excluded_directories: Vec<PathBuf>,
    /// Root-relative file links and their unchanged relative link text.
    pub file_links: BTreeMap<PathBuf, PathBuf>,
    /// Required active metadata targets, including test harnesses/build scripts.
    pub required_units: Vec<WorkspaceRequiredUnit>,
    /// Successfully accepted actual invocations.
    pub units: Vec<WorkspaceCompilerUnit>,
    /// Actual accepted invocations before conservative scope reconciliation.
    pub invocation_variants: Vec<WorkspaceCompilerUnit>,
    /// Bounded inspectable failures; never interpreted as absent dependencies.
    pub rejected_invocations: Vec<super::RejectedCompilerInvocation>,
    /// Metadata declaration identities, conditional kinds and resolve edges.
    pub declarations: Vec<WorkspaceDependencyDeclaration>,
    /// Bounded metadata and compiler process results.
    pub commands: Vec<VerificationCommandReport>,
    /// Root build failures, independent of routine progress and coverage gaps.
    pub blockers: Vec<CompilerBlocker>,
    /// Selected rustc's built-in cfgs per compilation target (`rustc --print cfg`).
    /// Unit cfg sets add the `--cfg` arguments Cargo actually passed.
    pub target_cfgs: BTreeMap<String, Vec<String>>,
    /// Compiler host triple; units compiled without `--target` use its cfgs.
    pub host_target: Option<String>,
    /// Persistent isolation directory reused across runs, if any (delete it to
    /// discard cached dependency builds).
    pub cache_directory: Option<PathBuf>,
    /// Members removed from the scratch workspace because they (or a path
    /// dependency) live in unavailable local sources; never compiled.
    pub scope_reductions: Vec<ScopeReduction>,
    /// Explicit failures and missing-coverage explanations.
    pub diagnostics: Vec<String>,
    /// All requested finite targets captured successfully, not all possible cfgs.
    pub complete: bool,
}

/// Compile all selected workspace targets once per named configuration.
///
/// Uses one disposable project, sanitized Cargo home and shared target directory.
/// Offline cache data is copied once; active source/cache/lockfile are not written.
/// Build scripts and proc macros execute with caller OS privileges, not a sandbox.
/// No persistent cache-validity or global removal inference is made.
///
/// # Errors
/// * Invalid execution policy, unsafe paths/configuration or unavailable cache.
/// * Copy/provenance/toolchain failures or unsupported process supervision.
///
/// Compiler, metadata and structured-protocol failures are retained in the report.
#[cfg(unix)]
#[allow(clippy::too_many_lines)]
pub fn capture_workspace_dependencies(
    root: &Path,
    options: &WorkspaceCompilerOptions,
) -> Result<WorkspaceCompilerReport, BoxError> {
    capture_workspace_dependencies_with_progress(root, options, &mut |_| {})
}

/// Capture with synchronous preparation milestones and live command heartbeats.
///
/// # Errors
/// * All policy, provenance and execution errors of [`capture_workspace_dependencies`].
#[cfg(unix)]
#[allow(clippy::too_many_lines)]
pub fn capture_workspace_dependencies_with_progress(
    root: &Path,
    options: &WorkspaceCompilerOptions,
    progress: &mut dyn FnMut(super::super::MacheteProgress),
) -> Result<WorkspaceCompilerReport, BoxError> {
    use std::os::unix::fs::PermissionsExt;
    progress(super::super::MacheteProgress::Compiler {
        phase: "Preparing isolated workspace and offline cache".into(),
    });
    let root = root.canonicalize()?;
    let mut policy = options.verification.clone();
    if policy.profiles.is_empty() {
        policy.profiles.push(VerificationProfile {
            name: "default".into(),
            all_targets: true,
            ..VerificationProfile::default()
        });
    }
    validate_options(&policy)?;
    let isolation = isolation::Isolation::open(
        (policy.cache == super::WorkspaceCache::Persistent)
            .then(|| isolation::Isolation::persistent_path(&root))
            .as_deref(),
        progress,
    )?;
    let project = isolation.path().join("project");
    let source_availability = super::super::source_availability::discover(&root);
    let mut excluded_directories = Vec::new();
    copy_workspace(&root, &project, &root, &mut excluded_directories)?;
    let copied_source_availability =
        super::super::source_availability::discover_with_reference(&project, &source_availability);
    validate_manifest(&project.join("Cargo.toml"), &project)?;
    let mut inputs = Vec::new();
    workspace_fingerprint(&project, &project, &mut inputs, &policy.expansion_limits)?;
    let file_links = workspace_file_links(&root, &inputs)?;
    if workspace_file_links(&project, &inputs)? != file_links {
        return Err("copied file-link mapping changed".into());
    }
    validate_workspace_inputs(&root, &inputs, &policy.expansion_limits)?;
    // Edit only the scratch copy, after checkout provenance is recorded. The
    // scratch side is compared against digests of what clippier itself wrote.
    let scope_reductions = scope::reduce(
        &project,
        &super::super::source_availability::discover(&root),
    )?;
    let mut scratch_inputs = inputs.clone();
    if !scope_reductions.is_empty() {
        refresh_digest(&project, &mut scratch_inputs, Path::new("Cargo.toml"))?;
    }
    // Build-script outputs from the previous run stay generated, not inputs.
    if isolation.persistent().is_some() {
        carry::restore(isolation.path(), &project, &root)?;
    }
    if let Some(cache) = &options.cargo_cache_root {
        if !cache.is_absolute() || cache.canonicalize()? != *cache || !cache.is_dir() {
            return Err("offline Cargo cache root must be a canonical absolute directory".into());
        }
        let destination = isolation.path().join("cargo-home");
        fs::create_dir_all(&destination)?;
        prepare_cache(cache, &destination, &project.join("Cargo.lock"))?;
    }
    let invocations = isolation.path().join("invocations");
    fs::create_dir(&invocations)?;
    let mut report = WorkspaceCompilerReport {
        requested_profiles: policy
            .profiles
            .iter()
            .map(|profile| profile.name.clone())
            .collect(),
        enumerated_profiles: BTreeSet::new(),
        source_changed: false,
        inputs_valid: true,
        cargo_identity: bounded_identity(&policy.cargo_path)?,
        rustc_identity: bounded_identity(&policy.rustc_path)?,
        inputs,
        generated_inputs: Vec::new(),
        excluded_directories,
        file_links,
        required_units: Vec::new(),
        units: Vec::new(),
        source_availability,
        copied_source_availability,
        invocation_variants: Vec::new(),
        rejected_invocations: Vec::new(),
        declarations: Vec::new(),
        commands: Vec::new(),
        blockers: Vec::new(),
        target_cfgs: BTreeMap::new(),
        host_target: None,
        cache_directory: isolation.persistent().map(Path::to_owned),
        diagnostics: scope_reductions
            .iter()
            .map(|reduction| {
                format!(
                    "Source unavailable: {} excluded from compiler capture ({})",
                    reduction.path.display(),
                    reduction.reason
                )
            })
            .collect(),
        scope_reductions,
        complete: false,
    };
    let mut compiler_policy = policy.clone();
    compiler_policy.cargo_path.clone_from(&policy.rustc_path);
    let identity_command = execute(
        &project,
        isolation.path(),
        &["-vV".into()],
        &compiler_policy,
    )?;
    let host = if matches!(identity_command.status, VerificationStatus::Passed)
        && !identity_command.output_truncated
    {
        identity_command
            .stdout
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .map(str::to_owned)
    } else {
        None
    };
    report.commands.push(identity_command);
    let Some(host) = host else {
        report
            .diagnostics
            .push("cannot establish compiler host target for filtered metadata".into());
        return Ok(report);
    };
    report.host_target = Some(host.clone());
    let targets = std::iter::once(host.clone())
        .chain(
            policy
                .profiles
                .iter()
                .filter_map(|profile| profile.target.clone()),
        )
        .collect::<BTreeSet<_>>();
    for target in targets {
        let command = execute(
            &project,
            isolation.path(),
            &[
                "--print".into(),
                "cfg".into(),
                "--target".into(),
                target.clone(),
            ],
            &compiler_policy,
        )?;
        if matches!(command.status, VerificationStatus::Passed) && !command.output_truncated {
            report.target_cfgs.insert(
                target,
                command
                    .stdout
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect(),
            );
        }
        // Without built-ins, target-gated references stay undecided in reconciliation.
    }
    let wrapper_script = workspace_wrapper_script()?;
    // The wrapper path is part of Cargo's fingerprint for workspace members. It
    // is stable per profile and script version, so unchanged members stay fresh
    // in a persistent target directory and their recorded evidence is replayed;
    // a new script version recompiles everything.
    let script_id = {
        use sha2::{Digest, Sha256};
        Sha256::digest(wrapper_script.as_bytes())
            .iter()
            .take(8)
            .fold(String::new(), |mut id, byte| {
                use std::fmt::Write as _;
                let _ = write!(id, "{byte:02x}");
                id
            })
    };
    let wrappers = (0..policy.profiles.len())
        .map(|index| format!("capture-rustc-{script_id}-{index}"))
        .collect::<BTreeSet<_>>();
    for entry in fs::read_dir(isolation.path())? {
        let name = entry?.file_name();
        if let Some(name) = name.to_str()
            && name.starts_with("capture-rustc-")
            && !wrappers.contains(name)
        {
            fs::remove_file(isolation.path().join(name))?;
        }
    }
    let store = isolation.path().join(super::RECORD_STORE);
    let mut replay_keys = BTreeSet::new();
    for (profile_index, profile) in policy.profiles.iter().enumerate() {
        let wrapper = isolation
            .path()
            .join(format!("capture-rustc-{script_id}-{profile_index}"));
        // Rewriting an identical wrapper would change its timestamp; keep it.
        if fs::read(&wrapper).ok().as_deref() != Some(wrapper_script.as_bytes()) {
            fs::write(&wrapper, &wrapper_script)?;
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
        }
        // A finite profile owns its actual package selection. All targets include
        // build scripts, integration tests and harness variants; never all-features.
        let mut profile = profile.clone();
        if !options.packages.is_empty() {
            profile.packages.clone_from(&options.packages);
        }
        // Packages removed from the scratch workspace cannot be selected.
        if !profile.packages.is_empty() && !report.scope_reductions.is_empty() {
            profile.packages.retain(|name| {
                !report
                    .scope_reductions
                    .iter()
                    .any(|reduction| reduction.package.as_ref() == Some(name))
            });
            if profile.packages.is_empty() {
                report.diagnostics.push(format!(
                    "{}: every selected package needs unavailable local sources; nothing compiled",
                    profile.name
                ));
                continue;
            }
        }
        profile.all_targets = true;
        let mut metadata_profile = profile.clone();
        if metadata_profile.target.is_none() {
            metadata_profile.target = Some(host.clone());
        }
        let mut metadata_args = metadata_arguments(&metadata_profile);
        // With no input lockfile, Cargo may resolve only inside the disposable
        // project. Never generate or update the caller's lockfile.
        // A reduced scope must prune the scratch lockfile (offline, versions kept).
        if !project.join("Cargo.lock").exists() || !report.scope_reductions.is_empty() {
            metadata_args.retain(|arg| arg != "--locked");
        }
        let mut metadata_policy = policy.clone();
        metadata_policy.max_output_bytes = policy.max_metadata_bytes;
        let metadata_command = execute_wrapped_observed(
            &project,
            isolation.path(),
            &metadata_args,
            &metadata_policy,
            None,
            progress,
        )?;
        let metadata = if matches!(metadata_command.status, VerificationStatus::Passed)
            && !metadata_command.output_truncated
        {
            serde_json::from_str::<serde_json::Value>(&metadata_command.stdout).ok()
        } else {
            None
        };
        report.commands.push(metadata_command);
        if !report.scope_reductions.is_empty() && project.join("Cargo.lock").is_file() {
            refresh_digest(&project, &mut scratch_inputs, Path::new("Cargo.lock"))?;
        }
        let Some(metadata) = metadata else {
            if let Some(command) = report.commands.last() {
                report
                    .blockers
                    .extend(blockers::collect(command, &profile.name, &[]));
            }
            report.diagnostics.push(format!(
                "{}: offline metadata unavailable or truncated; {:?}: {}",
                profile.name,
                report.commands.last().map(|command| &command.status),
                report
                    .commands
                    .last()
                    .map_or_else(String::new, command_failure)
            ));
            continue;
        };
        validate_metadata_manifests(&metadata, &project, isolation.path())?;
        let (required, declarations) = metadata_units(
            &metadata,
            &project,
            &profile,
            &mut report.enumerated_profiles,
        )?;
        report.required_units.extend(required.clone());
        report.declarations.extend(declarations);
        if super::compiler_cancellation_requested() {
            break;
        }
        let mut args = arguments(&profile);
        args[0] = "check".into();
        if profile.packages.is_empty() {
            args.push("--workspace".into());
        }
        args.push("--keep-going".into());
        args.push("--message-format=json".into());
        // Separate capture directories prevent one profile's facts from serving another.
        for entry in fs::read_dir(&invocations)? {
            fs::remove_file(entry?.path())?;
        }
        let mut compiler_policy = policy.clone();
        compiler_policy.max_output_bytes = policy.max_metadata_bytes;
        let members = required
            .iter()
            .map(|unit| unit.package_id.as_str())
            .collect::<BTreeSet<_>>();
        let mut retried = false;
        let command = loop {
            let command = execute_wrapped_observed(
                &project,
                isolation.path(),
                &args,
                &compiler_policy,
                Some(&wrapper),
                progress,
            )?;
            let (replayed, missing) =
                replay_fresh_records(&command, &invocations, &store, &members)?;
            replay_keys.extend(replayed);
            if missing.is_empty() || retried {
                break command;
            }
            // A fresh member without a stored record (e.g. the store was
            // removed): drop exactly those units' Cargo fingerprints and rerun,
            // so Cargo recompiles them and the wrapper records their evidence.
            retried = true;
            invalidate_fingerprints(&isolation.path().join("target"), &missing)?;
            for entry in fs::read_dir(&invocations)? {
                fs::remove_file(entry?.path())?;
            }
        };
        replay_keys.extend(record_keys(&invocations)?);
        report
            .blockers
            .extend(blockers::collect(&command, &profile.name, &required));
        if !matches!(command.status, VerificationStatus::Passed) || command.output_truncated {
            report.diagnostics.push(format!(
                "{}: compiler {:?} (exit {:?}, truncated={}); {}",
                profile.name,
                command.status,
                command.exit_code,
                command.output_truncated,
                command_failure(&command)
            ));
        }
        let mut record_errors = Vec::new();
        match workspace_capture_partial(
            &command,
            &project,
            &invocations,
            &required,
            &policy.rustc_path,
            &mut record_errors,
            &mut report.rejected_invocations,
        ) {
            Ok(units) => report.units.extend(units),
            Err(error) => report
                .diagnostics
                .push(format!("{}: {error}", profile.name)),
        }
        report.diagnostics.extend(
            record_errors
                .into_iter()
                .map(|error| format!("{}: {error}", profile.name)),
        );
        report.commands.push(command);
    }
    prune_record_store(&store, &replay_keys)?;
    report.invocation_variants.clone_from(&report.units);
    for (label, directory) in [("checkout", &root), ("scratch workspace", &project)] {
        let validation = workspace_file_links(directory, &report.inputs).and_then(|links| {
            if links != report.file_links {
                return Err("file-link mapping changed".into());
            }
            Ok(())
        });
        if let Err(error) = validation {
            invalidate_inputs(&mut report, label, label == "checkout", &*error);
        }
    }
    if let Err(error) = validate_workspace_inputs(&root, &report.inputs, &policy.expansion_limits) {
        invalidate_inputs(&mut report, "checkout", true, &*error);
    }
    match generated_workspace_inputs(&project, &scratch_inputs, &policy.expansion_limits) {
        Ok((generated, changed)) => {
            if isolation.persistent().is_some() {
                carry::save(isolation.path(), &project, &generated)?;
            }
            report.generated_inputs = generated;
            if !changed.is_empty() {
                invalidate_changed_packages(&mut report, &changed);
            }
        }
        Err(error) => invalidate_inputs(&mut report, "scratch workspace", false, &*error),
    }
    let toolchain = bounded_identity(&policy.cargo_path).and_then(|cargo| {
        let rustc = bounded_identity(&policy.rustc_path)?;
        if cargo != report.cargo_identity || rustc != report.rustc_identity {
            return Err("toolchain changed during workspace capture".into());
        }
        Ok(())
    });
    if let Err(error) = toolchain {
        invalidate_inputs(&mut report, "toolchain", false, &*error);
    }
    blockers::annotate(
        &mut report.blockers,
        &report.copied_source_availability,
        &project,
    );
    blockers::relate_unavailable_sources(
        &mut report.blockers,
        &report.required_units,
        &report.source_availability,
    );
    let final_sources = super::super::source_availability::discover(&root);
    if !super::super::source_availability::compare(&report.source_availability, &final_sources)
        .is_empty()
    {
        invalidate_inputs(
            &mut report,
            "source availability",
            true,
            &std::io::Error::other("local source inventory changed"),
        );
    }
    report.units = super::invocations::reconcile(
        std::mem::take(&mut report.units),
        &report.rejected_invocations,
        &mut report.diagnostics,
    );
    append_coverage_summary(
        &report.required_units,
        &report.units,
        &mut report.diagnostics,
    );
    for blocker in &mut report.blockers {
        let mut affected: BTreeSet<_> = report
            .required_units
            .iter()
            .filter(|unit| {
                blocker
                    .package_id
                    .as_ref()
                    .is_some_and(|id| id == &unit.package_id)
                    || blocker
                        .package
                        .as_ref()
                        .is_some_and(|name| name == &unit.package)
            })
            .map(|unit| unit.package_id.clone())
            .collect();
        loop {
            let before = affected.len();
            for declaration in &report.declarations {
                if declaration.resolved_edges.iter().any(|edge| {
                    edge.get("pkg")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| affected.contains(id))
                }) {
                    affected.insert(declaration.owner_package_id.clone());
                }
            }
            if affected.len() == before {
                break;
            }
        }
        blocker.affected_packages.extend(
            report
                .required_units
                .iter()
                .filter(|unit| affected.contains(&unit.package_id))
                .map(|unit| unit.package.clone()),
        );
    }
    report.complete = report.diagnostics.is_empty()
        && !report.required_units.is_empty()
        && report.requested_profiles == report.enumerated_profiles;
    Ok(report)
}

/// Workspace compiler capture requires Unix process supervision.
/// # Errors
/// * Always on unsupported platforms.
#[cfg(not(unix))]
pub fn capture_workspace_dependencies(
    _: &Path,
    _: &WorkspaceCompilerOptions,
) -> Result<WorkspaceCompilerReport, BoxError> {
    Err("workspace compiler capture requires Unix".into())
}

/// Observe unsupported-platform capture without invoking any tools.
/// # Errors
/// * Always on platforms without Unix process supervision.
#[cfg(not(unix))]
pub fn capture_workspace_dependencies_with_progress(
    root: &Path,
    options: &WorkspaceCompilerOptions,
    _: &mut dyn FnMut(super::super::MacheteProgress),
) -> Result<WorkspaceCompilerReport, BoxError> {
    capture_workspace_dependencies(root, options)
}

// Preserve argument boundaries, merge rather than duplicate rustc's --json,
// capture stderr independently of Cargo's message translation, and retain status.
const WORKSPACE_WRAPPER: &str = r#"#!/bin/sh
set -eu
umask 077
compiler=$1
shift
n=$#
while [ "$n" -gt 0 ]; do
  arg=$1; shift; n=$((n - 1))
  case "$arg" in --json=*) arg="$arg,unused-externs";; esac
  set -- "$@" "$arg"
done
record="$CLIPPIER_CAPTURE_DIR/$$"
set -- "$@" --force-warn=unused-crate-dependencies
{ printf '%s\000' "${CARGO_MANIFEST_DIR-}" "${CARGO_PKG_NAME-}" "$compiler"; printf '%s\000' "$@"; } > "$record.args"
pwd -P > "$record.cwd"
output_dir=
crate_name=
extra=
previous=
for arg in "$@"; do
  case "$previous" in
    --out-dir) output_dir=$arg;;
    --crate-name) crate_name=$arg;;
    -C) case "$arg" in extra-filename=*) extra=${arg#extra-filename=};; esac;;
  esac
  previous=$arg
done
# The unit's Cargo output identity, used to replay evidence for fresh units:
# the crate name plus `extra-filename`, or, in Cargo's per-unit build-dir layout
# (`build/<package>/<hash>/out`) where build scripts get no `extra-filename`,
# plus the unit directory's hash.
key=
if [ -n "$crate_name" ]; then
  suffix=$extra
  if [ -z "$suffix" ]; then
    case "$output_dir" in */?*/out) unit=${output_dir%/out}; suffix="-${unit##*/}";; esac
  fi
  key="$crate_name$suffix"
  printf '%s' "$key" > "$record.key"
fi
# Keep only the small structured exhaustiveness event in the capture. Cargo
# still receives every diagnostic through the bounded supervised stderr pipe.
@MKFIFO@ "$record.pipe"
@AWK@ -v output="$record.stderr" '
  { print; if (index($0, "\"$message_type\":\"unused_extern\"") || index($0, "\"$message_type\": \"unused_extern\"")) {
      if (length($0) <= 1048576 && ++events <= 2) print > output;
    }
  }
' < "$record.pipe" >&2 &
reader=$!
# An explicit empty file lets absence remain a protocol error, not an IO guess.
: > "$record.stderr"
set +e
"$compiler" "$@" 2> "$record.pipe"
status=$?
wait "$reader"
reader_status=$?
set -e
if [ "$reader_status" -ne 0 ]; then status=125; fi
if [ "$status" -eq 0 ] && [ -n "$output_dir" ] && [ -n "$crate_name" ]; then
  depfile="$output_dir/$crate_name$extra.d"
  if [ -f "$depfile" ] && [ ! -L "$depfile" ]; then
    @HEAD@ -c 16777217 "$depfile" > "$record.dep-info"
  fi
fi
printf '%s\n' "$status" > "$record.status"
@RM@ -f "$record.pipe"
# Keep this unit's evidence before Cargo can record the unit as fresh, so a
# later run that finds it fresh can replay exactly this record.
if [ "$status" -eq 0 ] && [ -n "$key" ] && [ -n "${CLIPPIER_RECORD_STORE-}" ]; then
  stored="$CLIPPIER_RECORD_STORE/$key"
  staging="$stored.staging.$$"
  @RM@ -rf "$staging"
  @MKDIR@ -p "$staging"
  for part in args cwd stderr status dep-info key; do
    if [ -f "$record.$part" ]; then @CP@ "$record.$part" "$staging/$part"; fi
  done
  @RM@ -rf "$stored"
  @MV@ "$staging" "$stored"
fi
exit "$status"
"#;

// Discover only these fixed utilities from the caller's selection. The build
// keeps its sanitized PATH; no caller PATH or Cargo configuration is inherited.
#[cfg(unix)]
fn workspace_wrapper_script() -> Result<String, BoxError> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")
        .ok_or("PATH unavailable for compiler capture utility discovery")?;
    let mut script = WORKSPACE_WRAPPER.to_owned();
    for (name, marker) in [
        ("mkfifo", "@MKFIFO@"),
        ("awk", "@AWK@"),
        ("head", "@HEAD@"),
        ("rm", "@RM@"),
        ("mkdir", "@MKDIR@"),
        ("cp", "@CP@"),
        ("mv", "@MV@"),
    ] {
        let mut selected = None;
        for directory in std::env::split_paths(&path).filter(|directory| directory.is_absolute()) {
            let candidate = directory.join(name);
            let Ok(canonical) = candidate.canonicalize() else {
                continue;
            };
            let metadata = fs::metadata(&canonical)?;
            if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 {
                selected = Some(canonical);
                break;
            }
        }
        let selected = selected.ok_or_else(|| {
            format!("compiler capture requires installed utility {name} in caller PATH")
        })?;
        let text = selected
            .to_str()
            .ok_or("compiler capture utility path is not UTF-8")?;
        if text.chars().any(char::is_control) {
            return Err("compiler capture utility path contains control characters".into());
        }
        script = script.replace(marker, &utility_command(text, name));
    }
    Ok(script)
}

// Canonicalizing a multicall symlink loses argv[0]. Select the known applet
// explicitly as a separate argument rather than relying on the symlink name.
fn utility_command(path: &str, name: &str) -> String {
    let command = shell_path(path);
    match Path::new(path).file_name().and_then(|value| value.to_str()) {
        Some("coreutils") => format!(
            "{command} {}",
            shell_path(&format!("--coreutils-prog={name}"))
        ),
        Some("busybox") => format!("{command} {}", shell_path(name)),
        _ => command,
    }
}

fn shell_path(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

fn validate_metadata_manifests(
    metadata: &serde_json::Value,
    project: &Path,
    isolation: &Path,
) -> Result<(), BoxError> {
    let packages = metadata["packages"]
        .as_array()
        .ok_or("metadata package inventory missing")?;
    for package in packages {
        let manifest = Path::new(
            package["manifest_path"]
                .as_str()
                .ok_or("metadata package manifest missing")?,
        );
        let canonical = manifest.canonicalize()?;
        if canonical != manifest {
            return Err("metadata manifest is not canonical".into());
        }
        if package["source"].is_null() {
            if !manifest.starts_with(project) {
                return Err(format!(
                    "local package manifest escapes isolated project: {}",
                    manifest.display()
                )
                .into());
            }
            let relative = manifest.strip_prefix(project)?;
            if omitted_input(relative) {
                return Err(
                    "local package manifest is inside an omitted operational directory".into(),
                );
            }
            validate_manifest(manifest, project)?;
        } else if !manifest.starts_with(isolation.join("cargo-home")) {
            return Err(
                "resolved registry/git package manifest escapes sanitized Cargo home".into(),
            );
        }
    }
    Ok(())
}

fn command_failure(command: &VerificationCommandReport) -> String {
    // Cargo --message-format=json puts rustc errors on stdout, while native
    // build-script failures and Cargo errors remain on stderr. Show both.
    let mut errors = Vec::new();
    for line in command.stdout.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if event["reason"] == "compiler-message"
            && event["message"]["level"] == "error"
            && let Some(message) = event["message"]["rendered"]
                .as_str()
                .or_else(|| event["message"]["message"].as_str())
        {
            errors.push(message.chars().take(2000).collect::<String>());
            if errors.len() == 4 {
                break;
            }
        }
    }
    errors.push(
        command
            .stderr
            .lines()
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n"),
    );
    errors.join("\n")
}

fn metadata_arguments(profile: &VerificationProfile) -> Vec<String> {
    let mut args = vec![
        "metadata".into(),
        "--format-version=1".into(),
        "--offline".into(),
        "--locked".into(),
    ];
    if profile.no_default_features {
        args.push("--no-default-features".into());
    }
    if profile.all_features {
        args.push("--all-features".into());
    }
    if !profile.features.is_empty() {
        args.extend(["--features".into(), profile.features.join(",")]);
    }
    if let Some(target) = &profile.target {
        args.extend(["--filter-platform".into(), target.clone()]);
    }
    args
}

fn strings(value: &serde_json::Value) -> BTreeSet<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

#[allow(clippy::too_many_lines)]
fn metadata_units(
    metadata: &serde_json::Value,
    project: &Path,
    profile: &VerificationProfile,
    enumerated_profiles: &mut BTreeSet<String>,
) -> Result<
    (
        Vec<WorkspaceRequiredUnit>,
        Vec<WorkspaceDependencyDeclaration>,
    ),
    BoxError,
> {
    let members = strings(&metadata["workspace_members"]);
    let packages = metadata["packages"]
        .as_array()
        .ok_or("metadata packages missing")?;
    let nodes = metadata["resolve"]["nodes"]
        .as_array()
        .ok_or("metadata resolve nodes missing")?;
    let mut required = Vec::new();
    let mut declarations = Vec::new();
    let mut selected_names = BTreeSet::new();
    for package in packages {
        let id = package["id"]
            .as_str()
            .ok_or("metadata package id missing")?;
        let name = package["name"]
            .as_str()
            .ok_or("metadata package name missing")?;
        if !members.contains(id)
            || (!profile.packages.is_empty() && !profile.packages.iter().any(|p| p == name))
        {
            continue;
        }
        selected_names.insert(name.to_owned());
        let manifest = Path::new(
            package["manifest_path"]
                .as_str()
                .ok_or("manifest missing")?,
        )
        .strip_prefix(project)?
        .to_owned();
        if omitted_input(&manifest) {
            return Err("metadata manifest references an excluded operational directory".into());
        }
        let node = nodes
            .iter()
            .find(|node| node["id"] == id)
            .ok_or("selected resolve node missing")?;
        let features = strings(&node["features"]);
        for target in package["targets"]
            .as_array()
            .ok_or("metadata targets missing")?
        {
            let gates = strings(&target["required-features"]);
            if !gates.is_subset(&features) {
                continue;
            }
            let kinds = strings(&target["kind"]);
            let source = Path::new(target["src_path"].as_str().ok_or("target source missing")?)
                .strip_prefix(project)?
                .to_owned();
            if omitted_input(&source) {
                return Err("metadata target references an excluded operational directory".into());
            }
            let base = WorkspaceRequiredUnit {
                package_id: id.into(),
                package: name.into(),
                owner_manifest: manifest.clone(),
                source_path: source,
                target_name: target["name"].as_str().ok_or("target name missing")?.into(),
                target_kinds: kinds.clone(),
                profile: profile.name.clone(),
                test: kinds.contains("test") || kinds.contains("bench"),
            };
            required.push(base.clone());
            if target["test"] == true
                && !base.test
                && !kinds.contains("custom-build")
                && !kinds.contains("example")
            {
                required.push(WorkspaceRequiredUnit { test: true, ..base });
            }
        }
        for dependency in package["dependencies"]
            .as_array()
            .ok_or("metadata dependencies missing")?
        {
            let dependency_name = dependency["name"]
                .as_str()
                .ok_or("dependency name missing")?;
            let alias = dependency["rename"].as_str().unwrap_or(dependency_name);
            let declaration_kind = dependency["kind"].as_str().unwrap_or("normal");
            let declaration_target = dependency["target"].as_str();
            let resolve_edges = node["deps"]
                .as_array()
                .ok_or("metadata resolve edges missing")?;
            let select = |strict_source: bool| -> Vec<serde_json::Value> {
                resolve_edges
                    .iter()
                    .filter(|edge| {
                        declaration_edge_matches(edge, dependency, packages, strict_source)
                    })
                    .filter_map(|edge| {
                        let kinds: Vec<_> = edge["dep_kinds"]
                            .as_array()?
                            .iter()
                            .filter(|kind| {
                                kind["kind"].as_str().unwrap_or("normal") == declaration_kind
                                    && kind["target"].as_str() == declaration_target
                            })
                            .cloned()
                            .collect();
                        if kinds.is_empty() {
                            return None;
                        }
                        let mut edge = edge.clone();
                        edge["dep_kinds"] = serde_json::Value::Array(kinds);
                        Some(edge)
                    })
                    .collect()
            };
            // `[patch]`, `[replace]` and Cargo source replacement resolve a
            // declaration to a package from another source. Fall back to the
            // source-agnostic match only when it is unique for this kind/target.
            let mut edges = select(true);
            if edges.is_empty() {
                let relaxed = select(false);
                if relaxed.len() == 1 {
                    edges = relaxed;
                }
            }
            if edges.len() > 1 {
                return Err(format!("ambiguous resolved package identity for {name} dependency {alias} ({declaration_kind})").into());
            }
            let enables_default_features = dependency["uses_default_features"]
                .as_bool()
                .unwrap_or(true)
                && edges.iter().any(|edge| {
                    packages
                        .iter()
                        .find(|package| package["id"] == edge["pkg"])
                        .and_then(|package| package["features"]["default"].as_array())
                        .is_some_and(|default| !default.is_empty())
                });
            declarations.push(WorkspaceDependencyDeclaration {
                owner_package_id: id.into(),
                package: dependency_name.into(),
                alias: alias.into(),
                kind: dependency["kind"].as_str().unwrap_or("normal").into(),
                target: dependency["target"].as_str().map(str::to_owned),
                optional: dependency["optional"].as_bool().unwrap_or(false),
                resolved_edges: edges,
                profile: profile.name.clone(),
                features: dependency["features"]
                    .as_array()
                    .map_or_default(|features| {
                        features
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    }),
                enables_default_features,
            });
        }
    }
    if profile
        .packages
        .iter()
        .any(|name| !selected_names.contains(name))
    {
        return Err("selected package is not a workspace member".into());
    }
    enumerated_profiles.insert(profile.name.clone());
    Ok((required, declarations))
}

fn declaration_edge_matches(
    edge: &serde_json::Value,
    dependency: &serde_json::Value,
    packages: &[serde_json::Value],
    strict_source: bool,
) -> bool {
    let Some(edge_name) = edge["name"].as_str() else {
        return false;
    };
    let Some(package_name) = dependency["name"].as_str() else {
        return false;
    };
    if let Some(rename) = dependency["rename"].as_str() {
        return edge_name == rename.replace('-', "_");
    }
    // Cargo can expose the package's explicit [lib] name instead of its package
    // name. Resolve through the exact edge package ID, never parse ID strings.
    let Some(resolved) = packages.iter().find(|package| package["id"] == edge["pkg"]) else {
        return false;
    };
    if resolved["name"].as_str() != Some(package_name) {
        return false;
    }
    if let Some(path) = dependency["path"].as_str() {
        if resolved["source"].as_str().is_some()
            || resolved["manifest_path"]
                .as_str()
                .map(Path::new)
                .and_then(Path::parent)
                != Some(Path::new(path))
        {
            return false;
        }
    } else if strict_source && dependency["source"] != resolved["source"] {
        return false;
    }
    edge_name == package_name.replace('-', "_")
        || resolved["targets"].as_array().is_some_and(|targets| {
            targets.iter().any(|target| {
                target["name"]
                    .as_str()
                    .is_some_and(|name| edge_name == name.replace('-', "_"))
                    && target["kind"].as_array().is_some_and(|kinds| {
                        kinds.iter().any(|kind| {
                            matches!(
                                kind.as_str(),
                                Some(
                                    "lib"
                                        | "rlib"
                                        | "proc-macro"
                                        | "dylib"
                                        | "staticlib"
                                        | "cdylib"
                                )
                            )
                        })
                    })
            })
        })
}

#[allow(clippy::too_many_lines)]
#[cfg(test)]
fn workspace_capture(
    command: &VerificationCommandReport,
    project: &Path,
    directory: &Path,
    required: &[WorkspaceRequiredUnit],
    rustc: &Path,
) -> Result<Vec<WorkspaceCompilerUnit>, String> {
    let mut errors = Vec::new();
    let units = workspace_capture_partial(
        command,
        project,
        directory,
        required,
        rustc,
        &mut errors,
        &mut Vec::new(),
    )?;
    if let Some(error) = errors.first() {
        return Err(error.clone());
    }
    Ok(units)
}

fn workspace_capture_partial(
    command: &VerificationCommandReport,
    project: &Path,
    directory: &Path,
    required: &[WorkspaceRequiredUnit],
    rustc: &Path,
    errors: &mut Vec<String>,
    rejected: &mut Vec<super::RejectedCompilerInvocation>,
) -> Result<Vec<WorkspaceCompilerUnit>, String> {
    use rayon::prelude::*;
    const BUDGET: u64 = 256 * 1024 * 1024;
    if command.output_truncated {
        return Err("truncated Cargo protocol".into());
    }
    let mut artifacts: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for line in command.stdout.lines().filter(|l| !l.trim().is_empty()) {
        let event: serde_json::Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        if event["reason"] == "compiler-artifact" {
            let id = event["package_id"]
                .as_str()
                .ok_or("artifact package missing")?;
            for filename in event["filenames"]
                .as_array()
                .ok_or("artifact filenames missing")?
            {
                artifacts
                    .entry(PathBuf::from(
                        filename.as_str().ok_or("artifact filename invalid")?,
                    ))
                    .or_default()
                    .insert(id.into());
            }
        }
    }
    let mut paths = Vec::new();
    for (index, entry) in fs::read_dir(directory)
        .map_err(|e| e.to_string())?
        .enumerate()
    {
        if index >= 40_000 {
            return Err("compiler capture record count bound exceeded".into());
        }
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|ext| ext == "args") {
            paths.push(path);
        }
    }
    // Records are independent; process them in parallel, keeping their order.
    let total = std::sync::atomic::AtomicU64::new(0);
    let identities = std::sync::Mutex::new(BTreeMap::new());
    let results = paths
        .par_iter()
        .map(|path| {
            let mut used = 0_u64;
            let record = capture_record(
                path,
                project,
                required,
                rustc,
                &artifacts,
                &mut used,
                &identities,
            );
            let spent = total.fetch_add(used, std::sync::atomic::Ordering::Relaxed) + used;
            let record = if spent > BUDGET {
                Err("wrapper capture exceeds bounded protocol budget".to_owned())
            } else {
                record
            };
            let fields = if record.is_err() {
                bounded_record(path, &mut 0)
                    .ok()
                    .and_then(|bytes| nul_fields(&bytes).ok())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            (record, fields)
        })
        .collect::<Vec<_>>();
    let mut units = Vec::new();
    for (path, (record, fields)) in paths.into_iter().zip(results) {
        match record {
            Ok(Some(unit)) => units.push(unit),
            Ok(None) => (),
            Err(error) => {
                let affected_scopes = rejected_scopes(&fields, project, required);
                let (fields, fields_truncated) = super::invocations::bounded_fields(&fields);
                rejected.push(super::RejectedCompilerInvocation {
                    record: path.clone(),
                    fields,
                    fields_truncated,
                    reason: error.clone(),
                    affected_scopes,
                });
                errors.push(format!("wrapper record {}: {error}", path.display()));
            }
        }
    }
    Ok(units)
}

// Cargo's test/bench role is distinct from rustc's built-in test harness.
// harness=false targets are ordinary binaries with an explicit test cfg.
fn invocation_test_mode(args: &[String], kinds: &BTreeSet<String>) -> bool {
    args.iter().any(|arg| arg == "--test")
        || ((kinds.contains("test") || kinds.contains("bench"))
            && (args
                .windows(2)
                .any(|pair| pair[0] == "--cfg" && pair[1] == "test")
                || args.iter().any(|arg| arg == "--cfg=test")))
}

fn rejected_scopes(
    fields: &[String],
    project: &Path,
    required: &[WorkspaceRequiredUnit],
) -> Vec<WorkspaceRequiredUnit> {
    let package_scopes: Vec<_> = required
        .iter()
        .filter(|scope| {
            fields
                .get(1)
                .is_none_or(|package| package == &scope.package)
        })
        .cloned()
        .collect();
    let Some(args) = fields.get(3..) else {
        return package_scopes;
    };
    let crate_name = args
        .windows(2)
        .find(|pair| pair[0] == "--crate-name")
        .map(|pair| pair[1].as_str());
    let has_source = args.iter().any(|arg| {
        Path::new(arg)
            .extension()
            .is_some_and(|extension| extension == "rs")
    });
    if !has_source || crate_name.is_none() {
        return package_scopes;
    }
    let exact: Vec<_> = package_scopes
        .iter()
        .filter(|scope| {
            let owner = project.join(
                scope
                    .owner_manifest
                    .parent()
                    .unwrap_or_else(|| Path::new("")),
            );
            scope.test == invocation_test_mode(args, &scope.target_kinds)
                && (scope.target_kinds.contains("custom-build")
                    || crate_name == Some(scope.target_name.replace('-', "_").as_str()))
                && args.iter().any(|arg| {
                    let path = Path::new(arg);
                    path == project.join(&scope.source_path)
                        || project.join(path) == project.join(&scope.source_path)
                        || owner.join(path) == project.join(&scope.source_path)
                })
        })
        .cloned()
        .collect();
    if exact.is_empty() {
        package_scopes
    } else {
        exact
    }
}

fn append_coverage_summary(
    required: &[WorkspaceRequiredUnit],
    units: &[WorkspaceCompilerUnit],
    diagnostics: &mut Vec<String>,
) {
    let accepted: BTreeSet<_> = units.iter().map(|unit| &unit.scope).collect();
    let required: BTreeSet<_> = required.iter().collect();
    let missing = required.difference(&accepted).count();
    if missing > 0 {
        diagnostics.push(format!("Compiler coverage incomplete: {missing}/{} required units were not captured; exact identities are in compiler.capture.required_units (compare compiler.capture.units). No absence conclusion is available for those units.", required.len()));
    }
}

// One record is validated independently, so an unsupported sibling cannot
// erase already verified compiler facts.
#[allow(clippy::too_many_lines)]
fn capture_record(
    path: &Path,
    project: &Path,
    required: &[WorkspaceRequiredUnit],
    rustc: &Path,
    artifacts: &BTreeMap<PathBuf, BTreeSet<String>>,
    total: &mut u64,
    identities: &std::sync::Mutex<BTreeMap<PathBuf, String>>,
) -> Result<Option<WorkspaceCompilerUnit>, String> {
    // Artifacts are complete and unchanging once Cargo has finished; hash each
    // once (records are processed in parallel, so the memo is shared).
    let identity = |artifact: &Path| -> Result<String, String> {
        let lock = || {
            identities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if let Some(known) = lock().get(artifact) {
            return Ok(known.clone());
        }
        let digest = bounded_identity(artifact).map_err(|e| e.to_string())?;
        lock().insert(artifact.to_owned(), digest.clone());
        Ok(digest)
    };
    let bytes = bounded_record(path, total)?;
    let fields = nul_fields(&bytes)?;
    if fields.len() < 4 {
        return Err("short wrapper record".into());
    }
    // Cargo metadata emits absolute package source paths; compare the actual
    // invocation against both Cargo's workspace cwd and manifest-relative input.
    if Path::new(&fields[2]) != rustc {
        return Err("invalid compiler invocation identity".into());
    }
    let cwd_bytes = bounded_record(&path.with_extension("cwd"), total)?;
    let cwd = Path::new(
        std::str::from_utf8(&cwd_bytes)
            .map_err(|e| e.to_string())?
            .trim_end_matches('\n'),
    );
    if !cwd.is_absolute() || !cwd.starts_with(project) {
        return Err("compiler cwd escapes isolated project".into());
    }
    let args = &fields[3..];
    let source = args
        .iter()
        .filter(|arg| !arg.starts_with('-'))
        .map(Path::new)
        .find_map(|path| {
            required
                .iter()
                .find(|unit| {
                    let absolute = project.join(&unit.source_path);
                    absolute == path || absolute == project.join(path) || absolute == cwd.join(path)
                })
                .map(|unit| unit.source_path.clone())
        });
    let Some(source) = source else {
        if required.iter().any(|unit| unit.package == fields[1])
            && args.iter().any(|arg| {
                Path::new(arg)
                    .extension()
                    .is_some_and(|extension| extension == "rs")
            })
        {
            return Err(
                "selected package invocation has no supported metadata source scope".into(),
            );
        }
        return Ok(None);
    };
    let crate_name = args
        .windows(2)
        .find(|pair| pair[0] == "--crate-name")
        .map(|pair| pair[1].as_str());
    let candidates: Vec<_> = required
        .iter()
        .filter(|unit| {
            unit.source_path == source
                && (unit.target_kinds.contains("custom-build")
                    || crate_name == Some(unit.target_name.replace('-', "_").as_str()))
                && unit.test == invocation_test_mode(args, &unit.target_kinds)
                && Path::new(&fields[0])
                    == project.join(
                        unit.owner_manifest
                            .parent()
                            .unwrap_or_else(|| Path::new("")),
                    )
                && fields[1] == unit.package
        })
        .collect();
    if candidates.len() != 1 {
        return Err("ambiguous compiler invocation scope".into());
    }
    let status = bounded_record(&path.with_extension("status"), total)?;
    if std::str::from_utf8(&status)
        .map_err(|e| e.to_string())?
        .trim()
        != "0"
    {
        return Err(super::FAILED_INVOCATION_REASON.into());
    }
    let stderr = bounded_record(&path.with_extension("stderr"), total)?;
    let unused = explicit_unused(&stderr)?;
    let inventory = super::externs::resolve(args, cwd, rustc)?;
    if !unused
        .iter()
        .all(|alias| inventory.iter().any(|argument| &argument.alias == alias))
    {
        return Err("unused name absent from exact extern inventory".into());
    }
    let mut externs = Vec::new();
    let mut classified = BTreeMap::new();
    let mut sysroot_externs = Vec::new();
    for argument in inventory {
        let super::externs::ResolvedExtern {
            alias,
            artifact,
            sysroot,
        } = argument;
        if sysroot {
            sysroot_externs.push(CompilerSysrootExtern {
                alias,
                artifact_identity: identity(&artifact)?,
                artifact,
            });
            continue; // Sysroot identity is not a Cargo declaration/package identity.
        }
        let ids = artifacts.get(&artifact).ok_or_else(|| {
            format!(
                "extern {} artifact {} missing Cargo identity",
                alias,
                artifact.display()
            )
        })?;
        if ids.len() != 1
            || !artifact.starts_with(project.parent().ok_or("isolation missing")?.join("target"))
        {
            return Err(format!(
                "extern {alias} artifact ambiguous or escapes isolated target"
            ));
        }
        if !artifact.is_file() {
            return Err(format!("extern {alias} artifact is not a regular file"));
        }
        let package_id = ids.first().ok_or("artifact identity missing")?.clone();
        if let Some(previous) = classified.insert(alias.clone(), package_id.clone())
            && previous != package_id
        {
            return Err(format!(
                "extern {alias} resolves to multiple Cargo packages"
            ));
        }
        externs.push(CompilerExternUsage {
            used: !unused.contains(&alias),
            alias,
            package_id,
            artifact_identity: identity(&artifact)?,
            artifact,
        });
    }
    let features = args
        .windows(2)
        .filter(|pair| pair[0] == "--cfg")
        .filter_map(|pair| {
            pair[1]
                .strip_prefix("feature=\"")
                .and_then(|s| s.strip_suffix('"'))
                .map(str::to_owned)
        })
        .collect();
    let source_files = invocation_sources(
        &path.with_extension("dep-info"),
        project,
        cwd,
        &source,
        total,
    )?;
    Ok(Some(WorkspaceCompilerUnit {
        invocation: super::CompilerInvocation::new(cwd.to_owned(), &fields[2], args),
        scope: candidates[0].clone(),
        features,
        source_files,
        externs,
        sysroot_externs,
    }))
}

fn invocation_sources(
    depfile: &Path,
    project: &Path,
    cwd: &Path,
    source: &Path,
    total: &mut u64,
) -> Result<BTreeSet<PathBuf>, String> {
    let bytes = bounded_record(depfile, total)?;
    let paths = dep_info_inputs(&bytes)?;
    let mut files = BTreeSet::from([source.to_owned()]);
    let mut entry_seen = false;
    for path in paths {
        // Resolve relative Make inputs only against the recorded actual rustc cwd.
        let candidates = if path.is_absolute() {
            vec![path]
        } else {
            vec![cwd.join(path)]
        };
        let mut matches = BTreeSet::new();
        for candidate in candidates {
            if candidate.is_file() {
                let canonical = candidate.canonicalize().map_err(|e| e.to_string())?;
                if let Ok(relative) = canonical.strip_prefix(project) {
                    if omitted_input(relative) {
                        return Err("dep-info references an excluded operational input".into());
                    }
                    matches.insert(relative.to_owned());
                }
            }
        }
        if matches.len() > 1 {
            return Err("ambiguous relative dep-info source path".into());
        }
        for path in matches {
            entry_seen |= path == source;
            files.insert(path);
        }
    }
    if !entry_seen {
        return Err("dep-info does not identify the compiled entry source".into());
    }
    Ok(files)
}

// Parse rustc's Make dep-info, not a shell command. Only unambiguous Make path
// escaping is accepted; variables, recipes and unsupported escapes are errors.
fn dep_info_inputs(bytes: &[u8]) -> Result<BTreeSet<PathBuf>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let text = text.replace("\\\r\n", "").replace("\\\n", "");
    let mut result = BTreeSet::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut tokens = Vec::new();
        let mut token = String::new();
        let mut chars = line.chars();
        let mut separator = None;
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    let escaped = chars.next().ok_or("trailing Make dep-info escape")?;
                    if !matches!(escaped, ' ' | '\t' | '#' | ':' | '\\') {
                        return Err("unsupported Make dep-info escape".into());
                    }
                    token.push(escaped);
                }
                '$' => {
                    if chars.next() != Some('$') {
                        return Err("Make dep-info variables are unsupported".into());
                    }
                    token.push('$');
                }
                ':' if separator.is_none() => {
                    if !token.is_empty() {
                        tokens.push(std::mem::take(&mut token));
                    }
                    separator = Some(tokens.len());
                }
                '#' => break,
                ' ' | '\t' => {
                    if !token.is_empty() {
                        tokens.push(std::mem::take(&mut token));
                    }
                }
                _ => token.push(ch),
            }
        }
        if !token.is_empty() {
            tokens.push(token);
        }
        let separator = separator.ok_or("Make dep-info rule separator missing")?;
        if separator == 0 {
            return Err("Make dep-info rule target missing".into());
        }
        result.extend(tokens.into_iter().skip(separator).map(PathBuf::from));
    }
    Ok(result)
}

pub(super) fn bounded_record_for_capture(path: &Path) -> Result<Vec<u8>, String> {
    bounded_record(path, &mut 0)
}

fn bounded_record(path: &Path, total: &mut u64) -> Result<Vec<u8>, String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    *total = total
        .checked_add(metadata.len())
        .ok_or("capture size overflow")?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() > 16 * 1024 * 1024
        || *total > 256 * 1024 * 1024
    {
        return Err("wrapper capture is unsafe or exceeds bounded protocol budget".into());
    }
    fs::read(path).map_err(|e| e.to_string())
}

fn explicit_unused(stderr: &[u8]) -> Result<BTreeSet<String>, String> {
    let text = std::str::from_utf8(stderr).map_err(|e| e.to_string())?;
    let mut result = None;
    for line in text.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if event["$message_type"] != "unused_extern" {
            continue;
        }
        if result.is_some() || event["lint_level"] != "force-warn" {
            return Err("duplicate or non-forced exhaustive extern event".into());
        }
        let mut names = BTreeSet::new();
        for name in event["unused_extern_names"]
            .as_array()
            .ok_or("missing unused extern names")?
        {
            if !names.insert(name.as_str().ok_or("invalid unused alias")?.to_owned()) {
                return Err("duplicate unused alias".into());
            }
        }
        result = Some(names);
    }
    result.ok_or_else(|| "missing explicit exhaustive unused-extern event".into())
}

/// Additive build outputs belong to this run's provenance, not the checkout's
/// immutable input inventory. Existing input changes are returned for scoped
/// invalidation rather than mistaken for additive build outputs.
fn generated_workspace_inputs(
    root: &Path,
    expected: &[InputDigest],
    limits: &MacroExpansionLimits,
) -> Result<(Vec<InputDigest>, BTreeSet<PathBuf>), BoxError> {
    let mut actual = Vec::new();
    workspace_fingerprint(root, root, &mut actual, limits)?;
    let actual_by_path: BTreeMap<_, _> = actual.iter().map(|input| (&input.path, input)).collect();
    let mut changed: BTreeSet<PathBuf> = expected
        .iter()
        .filter(|input| {
            actual_by_path
                .get(&input.path)
                .is_none_or(|actual| *actual != *input)
        })
        .map(|input| input.path.clone())
        .collect();
    let expected_paths: BTreeSet<_> = expected.iter().map(|input| &input.path).collect();
    let generated: Vec<_> = actual
        .into_iter()
        .filter(|input| !expected_paths.contains(&input.path))
        .collect();
    for input in &generated {
        if input
            .path
            .file_name()
            .is_some_and(|name| name == "Cargo.toml")
            || input
                .path
                .components()
                .any(|part| part.as_os_str() == ".cargo")
        {
            changed.insert(input.path.clone());
        }
    }
    Ok((generated, changed))
}

/// Record parts the wrapper keeps per unit, by file extension.
const RECORD_PARTS: [&str; 6] = ["args", "cwd", "stderr", "status", "dep-info", "key"];

fn valid_record_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Unit keys of the records captured in `directory`.
fn record_keys(directory: &Path) -> Result<BTreeSet<String>, BoxError> {
    let mut keys = BTreeSet::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "key") {
            let key = fs::read_to_string(&path)?;
            if valid_record_key(&key) {
                keys.insert(key);
            }
        }
    }
    Ok(keys)
}

/// Copy the stored evidence of every workspace unit Cargo reported fresh (not
/// recompiled) into the capture directory, as if the wrapper had just run.
///
/// Only Cargo's own `fresh: true` artifact events select records; a unit is
/// matched by its output identity (crate name plus `extra-filename`). Returns
/// the replayed keys and the fresh member artifacts lacking a stored record.
fn replay_fresh_records(
    command: &VerificationCommandReport,
    invocations: &Path,
    store: &Path,
    members: &BTreeSet<&str>,
) -> Result<(BTreeSet<String>, BTreeSet<String>), BoxError> {
    let current = record_keys(invocations)?;
    let mut replayed = BTreeSet::new();
    let mut missing = BTreeSet::new();
    for line in command.stdout.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if event["reason"] != "compiler-artifact"
            || event["fresh"] != true
            || !event["package_id"]
                .as_str()
                .is_some_and(|id| members.contains(id))
        {
            continue;
        }
        let candidates = event["filenames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .flat_map(|file| artifact_keys(Path::new(file)))
            .filter(|key| valid_record_key(key))
            .collect::<Vec<_>>();
        if candidates.iter().any(|key| current.contains(key)) {
            continue;
        }
        let Some(key) = candidates
            .iter()
            .find(|key| store.join(key).join("args").is_file())
        else {
            missing.extend(candidates.first().cloned());
            continue;
        };
        if !replayed.insert(key.clone()) {
            continue;
        }
        for part in RECORD_PARTS {
            let stored = store.join(key).join(part);
            if stored.is_file() {
                fs::copy(&stored, invocations.join(format!("replay-{key}.{part}")))?;
            }
        }
    }
    Ok((replayed, missing))
}

/// Record keys an artifact path may correspond to: the file stem (crate name
/// plus `extra-filename`), without a `lib` prefix, or for a compiled build
/// script (hardlinked as `build/<package>-<hash>/build-script-build`) the
/// `build_script_build-<hash>` binary it was linked from.
///
/// In Cargo's per-unit build-dir layout (`build/<package>/<hash>/out/<file>`)
/// a build script has no `extra-filename`, so the stem is also suffixed with
/// the unit directory's hash, matching the key the wrapper records.
fn artifact_keys(file: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    if file
        .file_name()
        .is_some_and(|name| name == "build-script-build")
    {
        if let Some((_, hash)) = file
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .and_then(|name| name.rsplit_once('-'))
        {
            keys.push(format!("build_script_build-{hash}"));
        }
        return keys;
    }
    if let Some(stem) = file.file_stem().and_then(|stem| stem.to_str()) {
        let unit_hash = file
            .parent()
            .filter(|parent| parent.file_name().is_some_and(|name| name == "out"))
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str());
        // An unsuffixed stem (e.g. `build_script_build`) is shared by every
        // package's unit, so it is only a key together with its unit hash.
        let stem = match unit_hash {
            Some(hash) if !stem.ends_with(&format!("-{hash}")) => format!("{stem}-{hash}"),
            _ => stem.to_owned(),
        };
        let unprefixed = stem.strip_prefix("lib").map(str::to_owned);
        keys.push(stem);
        keys.extend(unprefixed);
    }
    keys
}

/// Delete Cargo fingerprints of the units whose record keys end in their
/// metadata hash, so the next build recompiles exactly those units.
///
/// Covers both Cargo's flat layout (`<profile>/.fingerprint/<name>-<hash>`)
/// and its per-unit build-dir layout
/// (`<profile>/build/<package>/<hash>/fingerprint`).
fn invalidate_fingerprints(target: &Path, keys: &BTreeSet<String>) -> Result<(), BoxError> {
    let unit_hashes = keys
        .iter()
        .filter_map(|key| key.rsplit_once('-').map(|(_, hash)| hash))
        .collect::<BTreeSet<_>>();
    let hashes = unit_hashes
        .iter()
        .map(|hash| format!("-{hash}"))
        .collect::<BTreeSet<_>>();
    let mut pending = vec![(target.to_owned(), 0_usize)];
    while let Some((directory, depth)) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let path = entry.path();
            if entry.file_name() == ".fingerprint" {
                for unit in fs::read_dir(&path)? {
                    let unit = unit?;
                    if unit
                        .file_name()
                        .to_str()
                        .is_some_and(|name| hashes.iter().any(|hash| name.ends_with(hash.as_str())))
                    {
                        fs::remove_dir_all(unit.path())?;
                    }
                }
            } else if entry.file_name() == "build" {
                for package in fs::read_dir(&path)? {
                    let package = package?;
                    if !package.file_type()?.is_dir() {
                        continue;
                    }
                    for unit in fs::read_dir(package.path())? {
                        let unit = unit?;
                        let fingerprint = unit.path().join("fingerprint");
                        if unit
                            .file_name()
                            .to_str()
                            .is_some_and(|name| unit_hashes.contains(name))
                            && fingerprint.is_dir()
                        {
                            fs::remove_dir_all(fingerprint)?;
                        }
                    }
                }
            } else if depth < 2 {
                pending.push((path, depth + 1));
            }
        }
    }
    Ok(())
}

/// Remove stored records (and interrupted staging directories) for units not
/// compiled or replayed in this run.
fn prune_record_store(store: &Path, keep: &BTreeSet<String>) -> Result<(), BoxError> {
    let Ok(entries) = fs::read_dir(store) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_str().is_some_and(|name| keep.contains(name)) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Replace (or add) the scratch-side digest of a file clippier itself rewrote.
fn refresh_digest(
    project: &Path,
    inputs: &mut Vec<InputDigest>,
    relative: &Path,
) -> Result<(), BoxError> {
    let digest = InputDigest::capture(project, &project.join(relative))?;
    inputs.retain(|input| input.path != relative);
    inputs.push(digest);
    Ok(())
}

fn invalidate_changed_packages(report: &mut WorkspaceCompilerReport, changed: &BTreeSet<PathBuf>) {
    let mut affected = BTreeSet::new();
    for path in changed {
        // Workspace-wide manifests, locks, toolchain/config and build files
        // cannot be scoped merely by their nearest package manifest.
        if path.components().count() == 1 {
            invalidate_inputs(
                report,
                "scratch workspace",
                false,
                &std::io::Error::other(format!("shared input changed: {}", path.display())),
            );
            return;
        }
        let owner = report
            .required_units
            .iter()
            .filter(|unit| {
                unit.owner_manifest
                    .parent()
                    .is_some_and(|parent| path.starts_with(parent))
            })
            .max_by_key(|unit| unit.owner_manifest.components().count());
        let Some(owner) = owner else {
            invalidate_inputs(
                report,
                "scratch workspace",
                false,
                &std::io::Error::other(format!("shared input changed: {}", path.display())),
            );
            return;
        };
        // Root-level inputs and Cargo configuration may affect every package.
        if owner
            .owner_manifest
            .parent()
            .is_none_or(|parent| parent.as_os_str().is_empty())
            || path.components().any(|part| part.as_os_str() == ".cargo")
        {
            invalidate_inputs(
                report,
                "scratch workspace",
                false,
                &std::io::Error::other(format!("shared input changed: {}", path.display())),
            );
            return;
        }
        affected.insert(owner.package_id.clone());
        for unit in &report.units {
            if unit.source_files.contains(path) {
                affected.insert(unit.scope.package_id.clone());
            }
        }
    }
    loop {
        let before = affected.len();
        for declaration in &report.declarations {
            if declaration.resolved_edges.iter().any(|edge| {
                edge.get("pkg")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|id| affected.contains(id))
            }) {
                affected.insert(declaration.owner_package_id.clone());
            }
        }
        if affected.len() == before {
            break;
        }
    }
    report
        .units
        .retain(|unit| !affected.contains(&unit.scope.package_id));
    report.inputs_valid = false;
    report.diagnostics.push(format!("Compiler evidence invalidated (scratch workspace): {} changed input(s), {} affected package(s); independent units retained. Paths: {}", changed.len(), affected.len(), changed.iter().take(16).map(|path| path.display().to_string()).collect::<Vec<_>>().join("; ")));
}

fn invalidate_inputs(
    report: &mut WorkspaceCompilerReport,
    location: &str,
    source_changed: bool,
    error: &dyn std::error::Error,
) {
    report.inputs_valid = false;
    report.source_changed |= source_changed;
    report.units.clear();
    report.diagnostics.push(format!(
        "Compiler evidence invalidated ({location}): {error}. Source analysis is retained; no compiler usage or absence conclusions are accepted."
    ));
}

fn validate_workspace_inputs(
    root: &Path,
    expected: &[InputDigest],
    limits: &MacroExpansionLimits,
) -> Result<(), BoxError> {
    let mut actual = Vec::new();
    workspace_fingerprint(root, root, &mut actual, limits)?;
    // Compare file identities rather than relying on caller enumeration order.
    let actual: BTreeMap<_, _> = actual.iter().map(|input| (&input.path, input)).collect();
    let expected: BTreeMap<_, _> = expected.iter().map(|input| (&input.path, input)).collect();
    let mut changes = Vec::new();
    let mut count = 0;
    let paths = actual
        .keys()
        .chain(expected.keys())
        .collect::<BTreeSet<_>>();
    for path in paths {
        let change = match (expected.get(path), actual.get(path)) {
            (None, Some(_)) => Some("added"),
            (Some(_), None) => Some("removed"),
            (Some(before), Some(after)) if before != after => Some("modified"),
            _ => None,
        };
        if let Some(change) = change {
            count += 1;
            if changes.len() < 16 {
                changes.push(format!("{change} {}", path.display()));
            }
        }
    }
    if count > 0 {
        return Err(format!(
            "workspace compiler input inventory changed ({count} files): {}{}",
            changes.join("; "),
            if count > changes.len() {
                "; further changes omitted"
            } else {
                ""
            }
        )
        .into());
    }
    Ok(())
}

fn workspace_fingerprint(
    root: &Path,
    directory: &Path,
    result: &mut Vec<InputDigest>,
    limits: &MacroExpansionLimits,
) -> Result<(), BoxError> {
    use rayon::prelude::*;
    let mut files = Vec::new();
    workspace_files(root, directory, &mut files, limits)?;
    if result.len() + files.len() > limits.max_input_files {
        return Err("workspace provenance file limit exceeded".into());
    }
    // Hash in parallel; the walk fixed the (sorted) order.
    let digests = files
        .par_iter()
        .map(|path| InputDigest::capture(root, path).map_err(|error| error.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    result.extend(digests);
    Ok(())
}

/// Provenance input files under `directory`, in sorted walk order.
fn workspace_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<PathBuf>,
    limits: &MacroExpansionLimits,
) -> Result<(), BoxError> {
    if directory.strip_prefix(root)?.components().count() > limits.max_directory_depth {
        return Err("workspace provenance depth exceeded".into());
    }
    let mut paths = Vec::new();
    for entry in fs::read_dir(directory)? {
        if paths.len() >= limits.max_input_files {
            return Err("workspace provenance entry limit exceeded".into());
        }
        paths.push(entry?.path());
    }
    paths.sort();
    for path in paths {
        let name = path.file_name().ok_or("input name missing")?;
        if omitted_operational_name(name)
            || name == "rust-toolchain"
            || name == "rust-toolchain.toml"
        {
            continue;
        }
        if directory.file_name().is_some_and(|n| n == ".cargo")
            && name != "config"
            && name != "config.toml"
        {
            continue;
        }
        let mut metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            safe_file_link(&path, root)?;
            metadata = fs::metadata(&path)?;
        }
        if metadata.is_dir() {
            workspace_files(root, &path, files, limits)?;
        } else if metadata.is_file() {
            if files.len() >= limits.max_input_files {
                return Err("workspace provenance file limit exceeded".into());
            }
            files.push(path);
        } else {
            return Err("workspace provenance nonregular input".into());
        }
    }
    Ok(())
}

// Keep the lockfile-selected source/index/cache copy policy together for auditing.
#[allow(clippy::too_many_lines)]
fn prepare_cache(source: &Path, destination: &Path, lockfile: &Path) -> Result<(), BoxError> {
    // The lockfile gives an exact finite cache population without copying the
    // user's entire registry (or reading Cargo credentials/configuration).
    // A local-only project need not have a lockfile yet. Offline metadata can
    // create one in the scratch copy; uncached registry resolution is an explicit
    // metadata failure rather than a reason to touch the active Cargo home.
    if !lockfile.exists() {
        return Ok(());
    }
    let lock: toml::Value = toml::from_str(&fs::read_to_string(lockfile)?)?;
    let packages = lock["package"]
        .as_array()
        .ok_or("lockfile packages missing")?;
    let mut bytes = 0;
    let mut names = BTreeSet::new();
    let mut versions = BTreeSet::new();
    let mut git_sources = BTreeSet::new();
    for package in packages {
        let source_kind = package
            .get("source")
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        if let Some(locked) = source_kind.strip_prefix("git+") {
            git_sources.insert(locked_git_source(locked)?);
        }
        if !source_kind.starts_with("registry+") {
            continue;
        }
        let name = package["name"]
            .as_str()
            .ok_or("lockfile package name missing")?;
        let version = package["version"]
            .as_str()
            .ok_or("lockfile package version missing")?;
        if !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
            || !version
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".+-_".contains(&c))
        {
            return Err("unsafe lockfile cache component".into());
        }
        names.insert(name.to_owned());
        versions.insert(format!("{name}-{version}"));
    }
    for kind in ["cache", "src", "index"] {
        let directory = source.join("registry").join(kind);
        if !directory.is_dir() {
            continue;
        }
        for registry in fs::read_dir(&directory)? {
            let registry = registry?;
            if !registry.file_type()?.is_dir() {
                return Err("registry cache entry is not a directory".into());
            }
            let output = destination
                .join("registry")
                .join(kind)
                .join(registry.file_name());
            fs::create_dir_all(&output)?;
            if kind == "index" {
                let config = registry.path().join("config.json");
                if config.exists() {
                    copy_cache(
                        &config,
                        &output.join("config.json"),
                        &mut bytes,
                        CacheCopy::Sync,
                    )?;
                }
                for name in &names {
                    let relative = match name.len() {
                        1 => format!("1/{name}"),
                        2 => format!("2/{name}"),
                        3 => format!("3/{}/{name}", &name[..1]),
                        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
                    };
                    let relative = Path::new(".cache").join(relative);
                    let input = registry.path().join(&relative);
                    if input.exists() {
                        let output = output.join(relative);
                        fs::create_dir_all(output.parent().ok_or("cache parent missing")?)?;
                        copy_cache(&input, &output, &mut bytes, CacheCopy::Sync)?;
                    }
                }
            } else {
                for version in &versions {
                    if kind == "src"
                        && destination
                            .join("registry")
                            .join("cache")
                            .join(registry.file_name())
                            .join(format!("{version}.crate"))
                            .is_file()
                    {
                        continue;
                    }
                    let name = if kind == "cache" {
                        format!("{version}.crate")
                    } else {
                        version.clone()
                    };
                    let input = registry.path().join(&name);
                    if input.exists() {
                        copy_cache(&input, &output.join(name), &mut bytes, CacheCopy::Immutable)?;
                    }
                }
            }
        }
    }
    copy_git_sources(source, destination, &git_sources, &mut bytes)
}

/// Cargo's cache directory name for a git URL (its last path segment without
/// `.git`) and the exact locked revision.
fn locked_git_source(locked: &str) -> Result<(String, String), BoxError> {
    let (url, revision) = locked
        .rsplit_once('#')
        .ok_or("locked git source lacks a revision")?;
    if revision.len() < 7 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("locked git revision is not a commit id: {revision}").into());
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let name = name.strip_suffix(".git").unwrap_or(name);
    let name = if name.is_empty() { "_empty" } else { name };
    Ok((name.to_owned(), revision.to_owned()))
}

/// Cargo names git cache entries `<name>-<16 hex digit URL hash>`.
fn git_cache_entry_matches(entry: &std::ffi::OsStr, name: &str) -> bool {
    entry
        .to_str()
        .and_then(|entry| entry.strip_prefix(name))
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Copy only the cache entries for locked git revisions: each ready checkout of
/// the exact revision (including its Git metadata, which Cargo uses to confirm
/// freshness) and the databases they were cloned from. When no checkout exists,
/// every same-named database is copied so Cargo can check the revision out offline.
fn copy_git_sources(
    source: &Path,
    destination: &Path,
    sources: &BTreeSet<(String, String)>,
    bytes: &mut u64,
) -> Result<(), BoxError> {
    let checkouts = source.join("git").join("checkouts");
    let databases = source.join("git").join("db");
    for (name, revision) in sources {
        let mut checked_out = BTreeSet::new();
        if checkouts.is_dir() {
            for repository in fs::read_dir(&checkouts)? {
                let repository = repository?;
                if !repository.file_type()?.is_dir()
                    || !git_cache_entry_matches(&repository.file_name(), name)
                {
                    continue;
                }
                for checkout in fs::read_dir(repository.path())? {
                    let checkout = checkout?;
                    let short = checkout.file_name();
                    let ready = short
                        .to_str()
                        .is_some_and(|short| short.len() >= 7 && revision.starts_with(short))
                        && checkout.path().join(".cargo-ok").is_file();
                    let copied = destination
                        .join("git")
                        .join("checkouts")
                        .join(repository.file_name())
                        .join(&short);
                    // A checkout of one revision never changes; keep an existing copy.
                    if ready && !copied.exists() {
                        copy_checkout(
                            &checkout.path(),
                            &destination
                                .join("git")
                                .join("checkouts")
                                .join(repository.file_name())
                                .join(&short),
                            bytes,
                        )?;
                        checked_out.insert(repository.file_name());
                    }
                }
            }
        }
        if databases.is_dir() {
            for database in fs::read_dir(&databases)? {
                let database = database?;
                let entry = database.file_name();
                if database.file_type()?.is_dir()
                    && git_cache_entry_matches(&entry, name)
                    && (checked_out.is_empty() || checked_out.contains(&entry))
                {
                    copy_cache(
                        &database.path(),
                        &destination.join("git").join("db").join(&entry),
                        bytes,
                        CacheCopy::Sync,
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Copy a git dependency's working tree as Cargo left it: Git metadata included
/// and symlinks recreated with their exact link text rather than followed.
fn copy_checkout(source: &Path, destination: &Path, bytes: &mut u64) -> Result<(), BoxError> {
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        let link = fs::read_link(source)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(link, destination)?;
        #[cfg(not(unix))]
        return Err(format!("git checkout symlink unsupported: {}", link.display()).into());
    } else if metadata.is_dir() {
        fs::create_dir_all(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_checkout(&entry.path(), &destination.join(entry.file_name()), bytes)?;
        }
    } else if metadata.is_file() {
        add_cache_bytes(bytes, metadata.len())?;
        fs::copy(source, destination)?;
    } else {
        return Err("git checkout contains non-regular input".into());
    }
    Ok(())
}

fn add_cache_bytes(bytes: &mut u64, size: u64) -> Result<(), BoxError> {
    *bytes = bytes.checked_add(size).ok_or("cache byte overflow")?;
    if *bytes > 2 * 1024 * 1024 * 1024 {
        return Err("selected offline cache exceeds 2 GiB copy budget".into());
    }
    Ok(())
}

/// How an offline cache entry is brought into a (possibly persistent) Cargo home.
#[derive(Clone, Copy)]
enum CacheCopy {
    /// Content-addressed or versioned entries (crate archives, extracted
    /// sources) never change: an existing copy is kept untouched, so its
    /// timestamps never trigger build-script reruns.
    Immutable,
    /// Mutable entries (index files, git databases): files are rewritten only
    /// when their bytes differ.
    Sync,
}

fn copy_cache(
    source: &Path,
    destination: &Path,
    bytes: &mut u64,
    mode: CacheCopy,
) -> Result<(), BoxError> {
    if matches!(mode, CacheCopy::Immutable) && fs::symlink_metadata(destination).is_ok() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        return Err("offline cache contains symlink".into());
    }
    if metadata.is_dir() {
        fs::create_dir_all(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            // Cache mutation/credential state is not an input.
            if entry.file_name() == ".git" {
                continue;
            }
            copy_cache(
                &entry.path(),
                &destination.join(entry.file_name()),
                bytes,
                mode,
            )?;
        }
    } else if metadata.is_file() {
        if let Ok(existing) = fs::metadata(destination)
            && existing.len() == metadata.len()
        {
            // Copies keep the source timestamp: equal size and time is unchanged;
            // otherwise (e.g. copies from older versions) compare the bytes.
            if existing.modified().ok().is_some()
                && existing.modified().ok() == metadata.modified().ok()
            {
                return Ok(());
            }
            if fs::read(destination)? == fs::read(source)? {
                fs::File::open(destination)?.set_modified(metadata.modified()?)?;
                return Ok(());
            }
        }
        add_cache_bytes(bytes, metadata.len())?;
        copy_preserving_mtime(source, destination, &metadata)?;
    } else {
        return Err("offline cache contains non-regular input".into());
    }
    Ok(())
}

/// Copy a file keeping its modification time, so Cargo's mtime-based freshness
/// in a persistent target directory sees unchanged sources as unchanged.
fn copy_preserving_mtime(
    source: &Path,
    destination: &Path,
    metadata: &fs::Metadata,
) -> Result<(), BoxError> {
    fs::copy(source, destination)?;
    // Setting times needs ownership, not write access (copies may be read-only).
    fs::File::open(destination)?.set_modified(metadata.modified()?)?;
    Ok(())
}

fn copy_workspace(
    source: &Path,
    destination: &Path,
    root: &Path,
    exclusions: &mut Vec<PathBuf>,
) -> Result<(), BoxError> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if omitted_operational_name(&name) {
            exclusions.push(entry.path().strip_prefix(root)?.to_owned());
            continue;
        }
        if name == "rust-toolchain" || name == "rust-toolchain.toml" {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            let target = safe_file_link(&path, root)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, destination.join(&name))?;
            #[cfg(not(unix))]
            return Err("file-link workspace copies require Unix".into());
            continue;
        }
        let output = destination.join(&name);
        if name == ".cargo" {
            fs::create_dir(&output)?;
            for config_name in ["config", "config.toml"] {
                let config = path.join(config_name);
                if config.exists() {
                    let metadata = fs::symlink_metadata(&config)?;
                    if metadata.file_type().is_symlink() || !metadata.is_file() {
                        return Err(format!(
                            "Cargo configuration must be a regular file: {}",
                            config.display()
                        )
                        .into());
                    }
                    // Cargo is always invoked at the project root; descendant
                    // configs are inactive fixture/input bytes, not policy.
                    if source == root {
                        let value: toml::Value = toml::from_str(&fs::read_to_string(&config)?)
                            .map_err(|error| {
                                format!("active Cargo configuration {}: {error}", config.display())
                            })?;
                        validate_workspace_config(&value).map_err(|error| {
                            format!("active Cargo configuration {}: {error}", config.display())
                        })?;
                    }
                    copy_preserving_mtime(
                        &config,
                        &output.join(config_name),
                        &fs::metadata(&config)?,
                    )?;
                }
            }
        } else if metadata.is_dir() {
            copy_workspace(&path, &output, root, exclusions)?;
        } else if metadata.is_file() {
            // Unrelated manifests may intentionally be invalid test fixtures.
            copy_preserving_mtime(&path, &output, &metadata)?;
        } else {
            return Err("workspace copy rejects non-regular file".into());
        }
    }
    // Build scripts may watch directories (`rerun-if-changed=<dir>`); keep the
    // directory's own timestamp once its entries are in place.
    fs::File::open(destination)?.set_modified(fs::metadata(source)?.modified()?)?;
    Ok(())
}

fn safe_file_link(path: &Path, root: &Path) -> Result<PathBuf, BoxError> {
    let target = fs::read_link(path)?;
    let canonical = path.canonicalize()?;
    if target.is_absolute()
        || !canonical.starts_with(root)
        || !fs::symlink_metadata(&canonical)?.is_file()
        || omitted_input(canonical.strip_prefix(root)?)
    {
        return Err(format!(
            "workspace file link escapes root, targets omitted input or is not a regular file: {}",
            path.display()
        )
        .into());
    }
    Ok(target)
}

fn workspace_file_links(
    root: &Path,
    inputs: &[InputDigest],
) -> Result<BTreeMap<PathBuf, PathBuf>, BoxError> {
    let mut links = BTreeMap::new();
    for input in inputs {
        let path = root.join(&input.path);
        if fs::symlink_metadata(&path)?.file_type().is_symlink() {
            links.insert(input.path.clone(), safe_file_link(&path, root)?);
        }
    }
    Ok(links)
}

fn omitted_operational_name(name: &std::ffi::OsStr) -> bool {
    name == ".git" || name == "target" || name == ".direnv" || name == "node_modules"
}

fn omitted_input(path: &Path) -> bool {
    path.components()
        .any(|component| omitted_operational_name(component.as_os_str()))
}

fn safe_target_directory(value: &str) -> bool {
    // This declaration is never used for output placement: isolated_command
    // always supplies an absolute CARGO_TARGET_DIR. Preserve ordinary nested
    // ../../target spellings byte-for-byte rather than interpreting them as
    // compiler input paths or changing config provenance.
    !value.is_empty()
        && !value.chars().any(char::is_control)
        && !value.contains('\\')
        && Path::new(value).components().all(|component| {
            matches!(
                component,
                std::path::Component::Normal(_)
                    | std::path::Component::ParentDir
                    | std::path::Component::CurDir
            )
        })
}

fn validate_workspace_config(value: &toml::Value) -> Result<(), BoxError> {
    let table = value.as_table().ok_or("Cargo config is not a table")?;
    for (section, value) in table {
        match section.as_str() {
            "alias" => { /* Explicit check/metadata commands never invoke aliases. */ }
            "build" => {
                for (key, value) in value.as_table().ok_or("invalid build config")? {
                    match key.as_str() {
                        "rustflags" => {
                            let flags = value.as_array().ok_or("rustflags must be an array")?;
                            // Declarative cfg only; codegen/extern/link/sysroot injection is not safe to inherit.
                            let flags: Vec<_> = flags
                                .iter()
                                .map(|v| v.as_str().ok_or("invalid rustflag"))
                                .collect::<Result<_, _>>()?;
                            let mut i = 0;
                            while i < flags.len() {
                                if flags[i] == "--cfg"
                                    && i + 1 < flags.len()
                                    && !flags[i + 1].starts_with('-')
                                {
                                    i += 2;
                                } else if flags[i].starts_with("--cfg=") {
                                    i += 1;
                                } else {
                                    return Err(
                                        "workspace config permits only declarative --cfg rustflags"
                                            .into(),
                                    );
                                }
                            }
                        }
                        // CARGO_TARGET_DIR pins actual outputs to the isolated
                        // target cache. Retain safe declarative project spelling
                        // byte-for-byte so original/copy provenance stays exact.
                        "target-dir" if value.as_str().is_some_and(safe_target_directory) => (),
                        "jobs" if value.as_integer().is_some_and(|n| n > 0) => (),
                        _ => {
                            return Err(
                                format!("unsafe/unsupported Cargo build config: {key}").into()
                            );
                        }
                    }
                }
            }
            "env" => {
                for (key, value) in value.as_table().ok_or("invalid env config")? {
                    if key != "RUST_LOG" || !value.is_str() {
                        return Err("unsupported Cargo environment override".into());
                    }
                }
            }
            "http" => {
                for (key, value) in value.as_table().ok_or("invalid HTTP config")? {
                    if key != "timeout" || !value.is_integer() {
                        return Err("unsupported Cargo HTTP config".into());
                    }
                }
            }
            "net" => {
                for (key, value) in value.as_table().ok_or("invalid network config")? {
                    if key != "git-fetch-with-cli" || !value.is_bool() {
                        return Err("unsupported Cargo network config".into());
                    }
                }
            }
            _ => {
                return Err(
                    format!("unsafe/unsupported Cargo configuration section: {section}").into(),
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exhaustive_protocol_requires_an_explicit_event() {
        assert!(explicit_unused(b"").is_err());
        assert!(explicit_unused(br#"{"$message_type":"unused_extern","lint_level":"force-warn","unused_extern_names":[]}"#).unwrap().is_empty());
        assert!(explicit_unused(br#"{"$message_type":"unused_extern","lint_level":"warn","unused_extern_names":[]}"#).is_err());
        assert!(explicit_unused(br#"{"$message_type":"unused_extern","lint_level":"force-warn","unused_extern_names":["a","a"]}"#).is_err());
    }
    fn assert_precise_rejection_and_coverage(
        units: &[WorkspaceCompilerUnit],
        required: &WorkspaceRequiredUnit,
        args: &[&str],
        project: &Path,
    ) {
        let test_scope = WorkspaceRequiredUnit {
            test: true,
            ..required.clone()
        };
        let all_scopes = [required.clone(), test_scope.clone()];
        let mut rejected_fields: Vec<_> = args.iter().map(|value| (*value).to_owned()).collect();
        rejected_fields.push("--test".into());
        assert_eq!(
            rejected_scopes(&rejected_fields, project, &all_scopes),
            [test_scope]
        );
        let mut diagnostics = Vec::new();
        append_coverage_summary(
            &all_scopes,
            &[units[0].clone(), units[0].clone()],
            &mut diagnostics,
        );
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].starts_with("Compiler coverage incomplete: 1/2 required units"));
        diagnostics.clear();
        append_coverage_summary(std::slice::from_ref(required), units, &mut diagnostics);
        assert_eq!(diagnostics, Vec::<String>::new());
    }

    #[test]
    fn harness_free_test_and_bench_roles_preserve_exact_capture_scope() {
        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path().join("project");
        let captures = temporary.path().join("captures");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::create_dir(&captures).unwrap();
        fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
        let compiler = Path::new("/installed/bin/rustc");
        for role in ["test", "bench"] {
            let required = WorkspaceRequiredUnit {
                package_id: "package-id".into(),
                package: "sample".into(),
                owner_manifest: "Cargo.toml".into(),
                source_path: "src/main.rs".into(),
                target_name: "custom_target".into(),
                target_kinds: BTreeSet::from([role.into()]),
                profile: "default".into(),
                test: true,
            };
            let sibling = WorkspaceRequiredUnit {
                target_name: "sibling".into(),
                source_path: "src/sibling.rs".into(),
                ..required.clone()
            };
            for cfg in [vec!["--cfg", "test"], vec!["--cfg=test"]] {
                let mut fields = vec![
                    project.to_str().unwrap(),
                    "sample",
                    compiler.to_str().unwrap(),
                    "--crate-name",
                    "custom_target",
                    "src/main.rs",
                ];
                fields.extend(cfg);
                let fields: Vec<String> = fields.into_iter().map(str::to_owned).collect();
                assert_eq!(
                    rejected_scopes(&fields, &project, &[required.clone(), sibling.clone()])
                        .as_slice(),
                    std::slice::from_ref(&required)
                );
                let record = captures.join("1.args");
                fs::write(
                    &record,
                    fields
                        .iter()
                        .flat_map(|field| field.as_bytes().iter().copied().chain([0]))
                        .collect::<Vec<_>>(),
                )
                .unwrap();
                fs::write(
                    record.with_extension("cwd"),
                    format!("{}\n", project.display()),
                )
                .unwrap();
                fs::write(record.with_extension("status"), "0\n").unwrap();
                fs::write(record.with_extension("stderr"), br#"{"$message_type":"unused_extern","lint_level":"force-warn","unused_extern_names":[]}"#).unwrap();
                fs::write(record.with_extension("dep-info"), "target: src/main.rs\n").unwrap();
                let unit = capture_record(
                    &record,
                    &project,
                    &[required.clone(), sibling.clone()],
                    compiler,
                    &BTreeMap::new(),
                    &mut 0,
                    &std::sync::Mutex::new(BTreeMap::new()),
                )
                .unwrap()
                .unwrap();
                assert_eq!(unit.scope, required);
                assert_eq!(unit.invocation.arguments, fields[3..]);
                fs::write(record.with_extension("status"), "1\n").unwrap();
                assert!(
                    capture_record(
                        &record,
                        &project,
                        &[required.clone(), sibling.clone()],
                        compiler,
                        &BTreeMap::new(),
                        &mut 0,
                        &std::sync::Mutex::new(BTreeMap::new())
                    )
                    .is_err()
                );
            }
        }
        let args = vec!["--cfg".into(), "test".into()];
        assert!(!invocation_test_mode(
            &args,
            &BTreeSet::from(["lib".into()])
        ));
    }

    fn assert_captured_sources(unit: &WorkspaceCompilerUnit) {
        assert!(unit.externs.is_empty());
        assert_eq!(
            unit.source_files,
            BTreeSet::from([PathBuf::from("src/main.rs"), PathBuf::from("src/active.rs")])
        );
        assert!(!unit.source_files.contains(Path::new("src/inactive.rs")));
    }

    fn assert_distinct_wrapper_variants(
        command: &VerificationCommandReport,
        project: &Path,
        captures: &Path,
        required: &WorkspaceRequiredUnit,
        compiler: &Path,
    ) {
        // An actual host/target/codegen variant retains its own invocation.
        let mut variant_bytes = fs::read(captures.join("1.args")).unwrap();
        variant_bytes.extend_from_slice(b"--cfg\0host_variant\0-Cmetadata=host\0");
        fs::write(captures.join("2.args"), variant_bytes).unwrap();
        for extension in ["cwd", "status", "stderr", "dep-info"] {
            fs::copy(
                captures.join(format!("1.{extension}")),
                captures.join(format!("2.{extension}")),
            )
            .unwrap();
        }
        let variants = workspace_capture(
            command,
            project,
            captures,
            std::slice::from_ref(required),
            compiler,
        )
        .unwrap();
        assert_eq!(variants.len(), 2);
        assert_ne!(
            variants[0].invocation.identity,
            variants[1].invocation.identity
        );
        assert_eq!(
            super::super::invocations::reconcile(variants, &[], &mut Vec::new()).len(),
            2
        );
    }

    #[test]
    fn wrapper_protocol_captures_zero_extern_units_without_silence_inference() {
        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path().join("project");
        let captures = temporary.path().join("captures");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&captures).unwrap();
        fs::create_dir(project.join("src")).unwrap();
        fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(project.join("src/active.rs"), "").unwrap();
        fs::write(project.join("src/inactive.rs"), "").unwrap();
        fs::write(
            captures.join("1.dep-info"),
            "sample: src/main.rs src/active.rs\n",
        )
        .unwrap();
        fs::write(captures.join("1.cwd"), format!("{}\n", project.display())).unwrap();
        let compiler = Path::new("/installed/bin/rustc");
        let args = [
            project.to_str().unwrap(),
            "sample",
            compiler.to_str().unwrap(),
            "--crate-name",
            "sample",
            "src/main.rs",
            "--out-dir",
            captures.to_str().unwrap(),
            "--json=diagnostic-rendered-ansi,unused-externs",
        ];
        let bytes: Vec<u8> = args
            .iter()
            .flat_map(|arg| arg.as_bytes().iter().copied().chain([0]))
            .collect();
        fs::write(captures.join("1.args"), bytes).unwrap();
        fs::write(captures.join("1.status"), "0\n").unwrap();
        fs::write(captures.join("1.stderr"), br#"{"$message_type":"unused_extern","lint_level":"force-warn","unused_extern_names":[]}"#).unwrap();
        let required = WorkspaceRequiredUnit {
            package_id: "sample-id".into(),
            package: "sample".into(),
            owner_manifest: "Cargo.toml".into(),
            source_path: "src/main.rs".into(),
            target_name: "sample".into(),
            target_kinds: BTreeSet::from(["bin".into()]),
            profile: "default".into(),
            test: false,
        };
        let command = VerificationCommandReport {
            arguments: Vec::new(),
            status: VerificationStatus::Passed,
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            output_truncated: false,
        };
        let units = workspace_capture(
            &command,
            &project,
            &captures,
            std::slice::from_ref(&required),
            compiler,
        )
        .unwrap();
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].scope, required);
        assert_precise_rejection_and_coverage(&units, &required, &args, &project);
        // An invalid sibling is isolated rather than erasing this accepted unit.
        fs::write(captures.join("broken.args"), b"short\0").unwrap();
        let mut errors = Vec::new();
        let mut rejected = Vec::new();
        let partial = workspace_capture_partial(
            &command,
            &project,
            &captures,
            std::slice::from_ref(&required),
            compiler,
            &mut errors,
            &mut rejected,
        )
        .unwrap();
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].fields, ["short"]);
        assert_eq!(
            rejected[0].affected_scopes.as_slice(),
            std::slice::from_ref(&required)
        );
        assert!(
            super::super::invocations::reconcile(partial.clone(), &rejected, &mut Vec::new())
                .is_empty()
        );
        assert_eq!(partial.len(), 1);
        assert_eq!(errors.len(), 1);
        fs::remove_file(captures.join("broken.args")).unwrap();
        assert_captured_sources(&units[0]);
        assert_distinct_wrapper_variants(&command, &project, &captures, &required, compiler);
        fs::write(captures.join("1.stderr"), "").unwrap();
        assert!(workspace_capture(&command, &project, &captures, &[required], compiler).is_err());
    }

    #[test]
    fn input_inventory_is_order_independent_and_reports_exact_changes() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir(root.join("a")).unwrap();
        fs::write(root.join("a/x"), "nested").unwrap();
        fs::write(root.join("a.txt"), "sibling").unwrap();
        let limits = MacroExpansionLimits::default();
        let mut inputs = Vec::new();
        workspace_fingerprint(root, root, &mut inputs, &limits).unwrap();
        // Inventory equality must not depend on caller enumeration order.
        inputs.reverse();
        validate_workspace_inputs(root, &inputs, &limits).unwrap();
        fs::write(root.join("a/x"), "changed").unwrap();
        fs::remove_file(root.join("a.txt")).unwrap();
        fs::write(root.join("new.txt"), "new").unwrap();
        let error = validate_workspace_inputs(root, &inputs, &limits)
            .unwrap_err()
            .to_string();
        assert!(error.contains("modified a/x"), "{error}");
        assert!(error.contains("removed a.txt"), "{error}");
        assert!(error.contains("added new.txt"), "{error}");
    }

    #[test]
    fn canonical_multicall_utilities_retain_explicit_applet_dispatch() {
        for name in ["mkfifo", "head", "rm"] {
            assert_eq!(
                utility_command("/nix/store/core/bin/coreutils", name),
                format!("'/nix/store/core/bin/coreutils' '--coreutils-prog={name}'")
            );
            assert_eq!(
                utility_command("/usr/bin/busybox", name),
                format!("'/usr/bin/busybox' '{name}'")
            );
        }
        assert_eq!(
            utility_command("/nix/store/awk/bin/gawk", "awk"),
            "'/nix/store/awk/bin/gawk'"
        );
    }

    #[test]
    fn utility_paths_are_shell_quoted_without_argument_injection() {
        assert_eq!(shell_path("/store/tool name"), "'/store/tool name'");
        assert_eq!(shell_path("/store/a'b"), "'/store/a'\\''b'");
    }

    #[test]
    fn absent_lockfile_skips_cache_population_without_writing_source() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("cache");
        let destination = temporary.path().join("isolated-home");
        let lockfile = temporary.path().join("Cargo.lock");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&destination).unwrap();
        prepare_cache(&source, &destination, &lockfile).unwrap();
        assert!(!lockfile.exists());
        assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
    }

    #[test]
    fn artifact_paths_map_to_their_unit_record_keys() {
        assert_eq!(
            artifact_keys(Path::new("/t/debug/deps/libapp-0123abcd.rmeta")),
            ["libapp-0123abcd", "app-0123abcd"]
        );
        assert_eq!(
            artifact_keys(Path::new("/t/debug/build/app-0123abcd/build-script-build")),
            ["build_script_build-0123abcd"]
        );
        assert_eq!(
            artifact_keys(Path::new("/t/debug/deps/tool-0123abcd")),
            ["tool-0123abcd"]
        );
        // Cargo's per-unit build-dir layout: the unit directory names the hash.
        assert_eq!(
            artifact_keys(Path::new(
                "/t/debug/build/app/0123abcd/out/libapp-0123abcd.rmeta"
            )),
            ["libapp-0123abcd", "app-0123abcd"]
        );
        assert_eq!(
            artifact_keys(Path::new(
                "/t/debug/build/app/0123abcd/out/build_script_build"
            )),
            ["build_script_build-0123abcd"]
        );
        assert!(valid_record_key("app-0123abcd"));
        assert!(!valid_record_key("../escape"));
        assert!(!valid_record_key(""));
    }

    #[test]
    fn fingerprints_are_invalidated_in_both_cargo_layouts() {
        let target = tempfile::tempdir().unwrap();
        let flat = target.path().join("debug/.fingerprint");
        let unit = target.path().join("debug/build/app");
        for directory in [
            flat.join("app-0123abcd"),
            flat.join("app-ffff0000"),
            unit.join("0123abcd/fingerprint"),
            unit.join("0123abcd/out"),
            unit.join("ffff0000/fingerprint"),
        ] {
            fs::create_dir_all(directory).unwrap();
        }
        let keys = BTreeSet::from(["build_script_build-0123abcd".to_owned()]);
        invalidate_fingerprints(target.path(), &keys).unwrap();
        assert!(!flat.join("app-0123abcd").exists());
        assert!(flat.join("app-ffff0000").is_dir());
        assert!(!unit.join("0123abcd/fingerprint").exists());
        assert!(unit.join("0123abcd/out").is_dir());
        assert!(unit.join("ffff0000/fingerprint").is_dir());
    }

    #[test]
    fn locked_git_sources_name_cargo_cache_entries() {
        assert_eq!(
            locked_git_source("https://github.com/owner/tool.git?branch=main#0123456789abcdef")
                .unwrap(),
            ("tool".into(), "0123456789abcdef".into())
        );
        assert_eq!(
            locked_git_source("ssh://git@host/group/tool/#abcdef0")
                .unwrap()
                .0,
            "tool"
        );
        assert!(locked_git_source("https://host/tool.git").is_err());
        assert!(locked_git_source("https://host/tool.git#main").is_err());
        assert!(git_cache_entry_matches(
            "tool-0123456789abcdef".as_ref(),
            "tool"
        ));
        assert!(!git_cache_entry_matches(
            "tool-extra-0123456789abcdef".as_ref(),
            "tool"
        ));
        assert!(!git_cache_entry_matches(
            "toolbox-0123456789abcdef".as_ref(),
            "tool"
        ));
    }

    #[test]
    fn git_cache_copies_only_locked_checkouts_with_metadata_and_links() {
        use std::os::unix::fs::symlink;
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("cache");
        let destination = temporary.path().join("isolated-home");
        let checkouts = source.join("git/checkouts");
        let locked = checkouts.join("tool-0123456789abcdef/abcdef0");
        fs::create_dir_all(locked.join(".git")).unwrap();
        fs::create_dir_all(locked.join("docs")).unwrap();
        fs::write(locked.join(".cargo-ok"), "").unwrap();
        fs::write(locked.join(".git/HEAD"), "abcdef0123\n").unwrap();
        fs::write(locked.join("docs/real.md"), "text").unwrap();
        symlink("real.md", locked.join("docs/link.md")).unwrap();
        symlink("/outside/of/checkout", locked.join("absolute-link")).unwrap();
        // Other revisions, URL variants and unrelated repositories stay behind.
        for other in [
            "tool-0123456789abcdef/1111111",
            "tool-fedcba9876543210/2222222",
            "unrelated-0123456789abcdef/abcdef0",
        ] {
            fs::create_dir_all(checkouts.join(other)).unwrap();
            fs::write(checkouts.join(other).join(".cargo-ok"), "").unwrap();
            symlink("/elsewhere", checkouts.join(other).join("link")).unwrap();
        }
        for database in [
            "tool-0123456789abcdef",
            "tool-fedcba9876543210",
            "unrelated-0123456789abcdef",
        ] {
            fs::create_dir_all(source.join("git/db").join(database)).unwrap();
            fs::write(source.join("git/db").join(database).join("HEAD"), "ref").unwrap();
        }
        let sources = BTreeSet::from([("tool".to_owned(), "abcdef0123456789".to_owned())]);
        copy_git_sources(&source, &destination, &sources, &mut 0).unwrap();
        let copied = destination.join("git/checkouts/tool-0123456789abcdef/abcdef0");
        assert_eq!(
            fs::read_to_string(copied.join(".git/HEAD")).unwrap(),
            "abcdef0123\n"
        );
        assert!(copied.join(".cargo-ok").is_file());
        assert_eq!(
            fs::read_link(copied.join("docs/link.md")).unwrap(),
            Path::new("real.md")
        );
        assert_eq!(
            fs::read_to_string(copied.join("docs/link.md")).unwrap(),
            "text"
        );
        assert_eq!(
            fs::read_link(copied.join("absolute-link")).unwrap(),
            Path::new("/outside/of/checkout")
        );
        let entries = |path: &Path| {
            fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(
            entries(&destination.join("git/checkouts")),
            BTreeSet::from(["tool-0123456789abcdef".to_owned()])
        );
        assert_eq!(
            entries(&destination.join("git/checkouts/tool-0123456789abcdef")),
            BTreeSet::from(["abcdef0".to_owned()])
        );
        assert_eq!(
            entries(&destination.join("git/db")),
            BTreeSet::from(["tool-0123456789abcdef".to_owned()])
        );

        // Without a ready checkout, every same-named database is a candidate.
        fs::remove_file(locked.join(".cargo-ok")).unwrap();
        let destination = temporary.path().join("database-only");
        copy_git_sources(&source, &destination, &sources, &mut 0).unwrap();
        assert!(!destination.join("git/checkouts").exists());
        assert_eq!(
            entries(&destination.join("git/db")),
            BTreeSet::from([
                "tool-0123456789abcdef".to_owned(),
                "tool-fedcba9876543210".to_owned()
            ])
        );
    }

    #[test]
    fn dep_info_paths_are_exact_and_make_escaped() {
        let paths = dep_info_inputs(b"target: src/main.rs src/a\\ b.rs src/hash\\#name.rs \\\n src/dollar$$.rs\nsrc/main.rs:\n# env-dep:IGNORED=value\n").unwrap();
        assert_eq!(
            paths,
            BTreeSet::from([
                PathBuf::from("src/main.rs"),
                PathBuf::from("src/a b.rs"),
                PathBuf::from("src/hash#name.rs"),
                PathBuf::from("src/dollar$.rs"),
            ])
        );
        assert!(dep_info_inputs(b"target: $(wildcard src/*)\n").is_err());
        assert!(dep_info_inputs(b"target: src/bad\\q.rs\n").is_err());
        assert!(dep_info_inputs(b"not a dep-info rule\n").is_err());
    }

    #[test]
    fn resolve_edges_are_filtered_by_declaration_kind_and_target() {
        let metadata = serde_json::json!({
            "workspace_members": ["owner-id"],
            "packages": [{"id": "owner-id", "name": "owner", "manifest_path": "/project/Cargo.toml", "targets": [],
                "dependencies": [
                    {"name": "dependency", "rename": "alias", "kind": null, "target": "cfg(unix)", "optional": false},
                    {"name": "dependency", "rename": "alias", "kind": "build", "target": null, "optional": false}
                ]}],
            "resolve": {"nodes": [{"id": "owner-id", "features": [], "deps": [
                {"name": "alias", "pkg": "normal-id", "dep_kinds": [{"kind": null, "target": "cfg(unix)"}, {"kind": "dev", "target": null}]},
                {"name": "alias", "pkg": "build-id", "dep_kinds": [{"kind": "build", "target": null}]}
            ]}]}
        });
        let profile = VerificationProfile {
            name: "default".into(),
            ..VerificationProfile::default()
        };
        let (_, declarations) = metadata_units(
            &metadata,
            Path::new("/project"),
            &profile,
            &mut BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(declarations[0].resolved_edges.len(), 1);
        assert_eq!(declarations[0].resolved_edges[0]["pkg"], "normal-id");
        assert_eq!(
            declarations[0].resolved_edges[0]["dep_kinds"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(declarations[1].resolved_edges.len(), 1);
        assert_eq!(declarations[1].resolved_edges[0]["pkg"], "build-id");
    }

    #[test]
    fn patched_registry_declarations_join_their_replacement_package() {
        let metadata = serde_json::json!({
            "workspace_members": ["owner-id"],
            "packages": [
                {"id": "owner-id", "name": "owner", "manifest_path": "/project/Cargo.toml", "targets": [],
                    "dependencies": [{"name": "tool", "rename": null, "kind": null, "target": null, "optional": false,
                        "source": "registry+https://github.com/rust-lang/crates.io-index"}]},
                {"id": "tool-git-id", "name": "tool", "manifest_path": "/cache/tool/Cargo.toml",
                    "source": "git+https://example.com/tool.git?branch=main#0123456789abcdef",
                    "targets": [{"name": "tool", "kind": ["lib"]}]}
            ],
            "resolve": {"nodes": [{"id": "owner-id", "features": [], "deps": [
                {"name": "tool", "pkg": "tool-git-id", "dep_kinds": [{"kind": null, "target": null}]}
            ]}]}
        });
        let profile = VerificationProfile {
            name: "default".into(),
            ..VerificationProfile::default()
        };
        let (_, declarations) = metadata_units(
            &metadata,
            Path::new("/project"),
            &profile,
            &mut BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(declarations[0].resolved_edges.len(), 1);
        assert_eq!(declarations[0].resolved_edges[0]["pkg"], "tool-git-id");
    }

    #[cfg(unix)]
    #[test]
    fn relative_internal_file_links_preserve_text_and_content() {
        use std::os::unix::fs::symlink;
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("source");
        let destination = temporary.path().join("copy");
        fs::create_dir_all(root.join("spec/original")).unwrap();
        fs::create_dir_all(root.join("spec/native")).unwrap();
        fs::write(root.join("spec/original/input.txt"), "compiler input").unwrap();
        symlink("../original/input.txt", root.join("spec/native/input.txt")).unwrap();
        copy_workspace(&root, &destination, &root, &mut Vec::new()).unwrap();
        assert_eq!(
            fs::read_link(destination.join("spec/native/input.txt")).unwrap(),
            Path::new("../original/input.txt")
        );
        let mut inputs = Vec::new();
        workspace_fingerprint(
            &destination,
            &destination,
            &mut inputs,
            &MacroExpansionLimits::default(),
        )
        .unwrap();
        validate_workspace_inputs(&root, &inputs, &MacroExpansionLimits::default()).unwrap();
        assert_eq!(
            workspace_file_links(&root, &inputs).unwrap(),
            workspace_file_links(&destination, &inputs).unwrap()
        );
        assert!(inputs.iter().any(|input| *input
            == InputDigest::capture(&root, &root.join("spec/native/input.txt")).unwrap()));
        symlink(temporary.path(), root.join("directory-link")).unwrap();
        assert!(safe_file_link(&root.join("directory-link"), &root).is_err());
        symlink(
            "../../../outside.txt",
            root.join("spec/native/external.txt"),
        )
        .unwrap();
        fs::write(temporary.path().join("outside.txt"), "external").unwrap();
        assert!(safe_file_link(&root.join("spec/native/external.txt"), &root).is_err());
        symlink("missing.txt", root.join("dangling.txt")).unwrap();
        assert!(safe_file_link(&root.join("dangling.txt"), &root).is_err());
    }

    #[test]
    fn failed_profile_metadata_does_not_disappear_from_requested_coverage() {
        let successful = VerificationProfile {
            name: "successful".into(),
            ..VerificationProfile::default()
        };
        let failed = VerificationProfile {
            name: "failed".into(),
            ..VerificationProfile::default()
        };
        let requested: BTreeSet<_> = [&successful, &failed]
            .into_iter()
            .map(|profile| profile.name.clone())
            .collect();
        let mut enumerated = BTreeSet::new();
        let metadata = serde_json::json!({
            "workspace_members": ["owner-id"],
            "packages": [{"id": "owner-id", "name": "owner", "manifest_path": "/project/Cargo.toml", "targets": [], "dependencies": []}],
            "resolve": {"nodes": [{"id": "owner-id", "features": [], "deps": []}]}
        });
        metadata_units(
            &metadata,
            Path::new("/project"),
            &successful,
            &mut enumerated,
        )
        .unwrap();
        assert_eq!(enumerated, BTreeSet::from(["successful".into()]));
        assert!(
            metadata_units(
                &serde_json::json!({}),
                Path::new("/project"),
                &failed,
                &mut enumerated
            )
            .is_err()
        );
        assert_ne!(requested, enumerated);
        assert_eq!(
            requested
                .difference(&enumerated)
                .cloned()
                .collect::<Vec<_>>(),
            ["failed"]
        );
        metadata_units(&metadata, Path::new("/project"), &failed, &mut enumerated).unwrap();
        assert_eq!(requested, enumerated);
    }

    #[test]
    fn custom_library_names_use_exact_resolved_package_identity() {
        let dependency = serde_json::json!({"name": "library-package", "rename": null, "path": "/project/library", "source": null});
        let package = serde_json::json!({"id": "library-id", "name": "library-package", "manifest_path": "/project/library/Cargo.toml", "source": null,
            "targets": [{"name": "custom_library", "kind": ["lib"]}]});
        let edge = serde_json::json!({"name": "custom_library", "pkg": "library-id"});
        assert!(declaration_edge_matches(
            &edge,
            &dependency,
            std::slice::from_ref(&package),
            true
        ));
        let mut other_path = dependency.clone();
        other_path["path"] = serde_json::json!("/project/another-version");
        assert!(!declaration_edge_matches(
            &edge,
            &other_path,
            std::slice::from_ref(&package),
            true
        ));
        let mut other_source = dependency.clone();
        other_source.as_object_mut().unwrap().remove("path");
        other_source["source"] = serde_json::json!("registry+another-source");
        assert!(!declaration_edge_matches(
            &edge,
            &other_source,
            std::slice::from_ref(&package),
            true
        ));
        // `[patch]`/source replacement: only the source-agnostic match accepts it.
        assert!(declaration_edge_matches(
            &edge,
            &other_source,
            std::slice::from_ref(&package),
            false
        ));
        let mut renamed = dependency;
        renamed["rename"] = serde_json::json!("renamed-lib");
        assert!(!declaration_edge_matches(
            &edge,
            &renamed,
            std::slice::from_ref(&package),
            true
        ));
        let renamed_edge = serde_json::json!({"name": "renamed_lib", "pkg": "library-id"});
        assert!(declaration_edge_matches(
            &renamed_edge,
            &renamed,
            &[package],
            true
        ));
    }

    #[test]
    fn only_root_cargo_configuration_is_active_policy() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("source");
        let destination = temporary.path().join("copy");
        fs::create_dir_all(root.join("tests/fixtures/.cargo")).unwrap();
        let nested_config = "[build]\nrustflags = ['-C', 'opt-level=2']\n";
        fs::write(
            root.join("tests/fixtures/.cargo/config.toml"),
            nested_config,
        )
        .unwrap();
        copy_workspace(&root, &destination, &root, &mut Vec::new()).unwrap();
        assert_eq!(
            fs::read_to_string(destination.join("tests/fixtures/.cargo/config.toml")).unwrap(),
            nested_config
        );
        let mut inputs = Vec::new();
        workspace_fingerprint(
            &destination,
            &destination,
            &mut inputs,
            &MacroExpansionLimits::default(),
        )
        .unwrap();
        let expected =
            InputDigest::capture(&root, &root.join("tests/fixtures/.cargo/config.toml")).unwrap();
        assert!(inputs.contains(&expected));
        fs::create_dir(root.join(".cargo")).unwrap();
        fs::write(root.join(".cargo/config.toml"), nested_config).unwrap();
        let error = copy_workspace(
            &root,
            &temporary.path().join("rejected"),
            &root,
            &mut Vec::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("active Cargo configuration"));
        assert!(error.contains(".cargo/config.toml"));
    }

    #[test]
    fn unrelated_invalid_manifest_is_copied_as_input_not_parsed_as_workspace() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("project");
        let copied = temporary.path().join("copy");
        fs::create_dir_all(root.join("tests/fixtures/invalid")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='sample'\nversion='0.1.0'\n",
        )
        .unwrap();
        fs::write(
            root.join("tests/fixtures/invalid/Cargo.toml"),
            "This is clearly not a valid Cargo.toml.",
        )
        .unwrap();
        copy_workspace(&root, &copied, &root, &mut Vec::new()).unwrap();
        let mut inputs = Vec::new();
        workspace_fingerprint(
            &copied,
            &copied,
            &mut inputs,
            &MacroExpansionLimits::default(),
        )
        .unwrap();
        assert!(
            inputs
                .iter()
                .any(|input| input.path == Path::new("tests/fixtures/invalid/Cargo.toml"))
        );
        let metadata = serde_json::json!({"packages": [{"manifest_path": copied.join("Cargo.toml"), "source": null}]});
        validate_metadata_manifests(&metadata, &copied, temporary.path()).unwrap();
        let invalid = serde_json::json!({"packages": [{"manifest_path": copied.join("tests/fixtures/invalid/Cargo.toml"), "source": null}]});
        assert!(validate_metadata_manifests(&invalid, &copied, temporary.path()).is_err());
    }

    #[test]
    fn nested_config_preserves_parent_target_spelling_and_reports_runtime_exclusions() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("source");
        let destination = temporary.path().join("copy");
        fs::create_dir_all(root.join("packages/nested/.cargo")).unwrap();
        fs::create_dir_all(root.join(".direnv")).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        let config = "[build]\ntarget-dir = '../../target'\n";
        fs::write(root.join("packages/nested/.cargo/config.toml"), config).unwrap();
        let mut excluded = Vec::new();
        copy_workspace(&root, &destination, &root, &mut excluded).unwrap();
        assert_eq!(
            fs::read_to_string(destination.join("packages/nested/.cargo/config.toml")).unwrap(),
            config
        );
        assert!(excluded.contains(&PathBuf::from(".direnv")));
        assert!(excluded.contains(&PathBuf::from("node_modules")));
        assert!(!destination.join(".direnv").exists());
        assert!(omitted_input(Path::new(
            "packages/nested/node_modules/source.rs"
        )));
        assert!(!omitted_input(Path::new("packages/nested/src/lib.rs")));
    }

    #[test]
    fn target_directory_is_relative_and_overridden_by_isolation() {
        for value in [
            "target",
            "build/target",
            "cache/compiler-output",
            "../../target",
            "../../../target",
            "./target",
        ] {
            assert!(safe_target_directory(value));
            let config = format!("[build]\ntarget-dir = '{value}'\n");
            assert!(
                validate_workspace_config(&toml::from_str::<toml::Value>(&config).unwrap()).is_ok()
            );
        }
        for value in ["", "/tmp/target", "target\n", "..\\target"] {
            assert!(!safe_target_directory(value));
        }
    }

    #[test]
    fn declarative_project_config_does_not_enable_execution_overrides() {
        let accepted: toml::Value = toml::from_str("[build]\nrustflags = ['--cfg', 'tokio_unstable']\ntarget-dir = 'target'\n[alias]\nx = 'run'\n").unwrap();
        assert!(validate_workspace_config(&accepted).is_ok());
        for config in [
            "[build]\nrustc-wrapper = '/bad'",
            "[target.x]\nrunner = '/bad'",
            "[source.crates-io]\nreplace-with = 'bad'",
            "[env]\nRUSTC_WRAPPER = '/bad'",
        ] {
            assert!(
                validate_workspace_config(&toml::from_str::<toml::Value>(config).unwrap()).is_err()
            );
        }
    }
}
