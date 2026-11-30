//! Structured compiler failures, separate from build chatter and coverage gaps.
use super::super::super::source_availability::{SourceAvailabilityReport, match_missing_path};
use super::{VerificationCommandReport, VerificationStatus, WorkspaceRequiredUnit};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;

/// One root build failure in a named finite configuration.
#[derive(Debug, Clone, Serialize)]
pub struct CompilerBlocker {
    /// Stable classification, not a diagnostic string used as a key.
    pub code: &'static str,
    /// Named configuration that failed.
    pub profile: String,
    /// Cargo package identity, when Cargo supplied one.
    pub package_id: Option<String>,
    /// Human-readable package name, when available.
    pub package: Option<String>,
    /// Cargo target name, when supplied by the compiler event.
    pub target: Option<String>,
    /// Actual root message, excluding routine Cargo progress.
    pub message: String,
    /// Root-relative source location, when available.
    pub location: Option<String>,
    /// Direct unavailable input paths named by this failing command. Path matches
    /// do not imply dependency chains for other packages or targets.
    pub unavailable_inputs: Vec<super::super::super::source_availability::SourcePathMatch>,
    /// Absent or empty local sources inside the failing package's directory when
    /// the error names no input. Location alone is not proof: these are a likely
    /// cause shown beside the unchanged raw error, never a reclassification.
    pub possibly_related_sources: Vec<std::path::PathBuf>,
    /// Root package and dependency consumers potentially affected by this error.
    /// Actual uncovered units are listed separately; these are not extra errors.
    pub affected_packages: BTreeSet<String>,
}

/// Note unavailable sources located inside an unexplained failing package.
///
/// Applies only to blockers the explicit-input annotation could not attribute.
/// A package rooted at the workspace root is skipped: every source is inside it.
pub(super) fn relate_unavailable_sources(
    blockers: &mut [CompilerBlocker],
    required: &[WorkspaceRequiredUnit],
    report: &SourceAvailabilityReport,
) {
    use super::super::super::source_availability::SourceContentState;
    for blocker in blockers {
        if blocker.code == "SOURCE_UNAVAILABLE" {
            continue;
        }
        // Build-script failures may name only the package.
        let directories = required
            .iter()
            .filter(|unit| match &blocker.package_id {
                Some(package_id) => &unit.package_id == package_id,
                None => blocker.package.as_ref() == Some(&unit.package),
            })
            .filter_map(|unit| unit.owner_manifest.parent())
            .filter(|directory| !directory.as_os_str().is_empty())
            .collect::<BTreeSet<_>>();
        for entry in &report.entries {
            if matches!(
                entry.content,
                SourceContentState::Absent | SourceContentState::Empty
            ) && directories
                .iter()
                .any(|directory| entry.path.starts_with(directory))
                && !blocker.possibly_related_sources.contains(&entry.path)
            {
                blocker.possibly_related_sources.push(entry.path.clone());
            }
        }
    }
}

/// Attribute only explicit required-input failures to observed absent/empty sources.
///
/// `project_root` is the root used in diagnostic absolute paths (for example the
/// isolated build copy), not necessarily `report.root`. Relative inputs are
/// interpreted under that root; callers must not supply a guessed working root.
/// The raw message and all package/location evidence remain unchanged. Unknown
/// diagnostic formats deliberately retain their original failure classification.
/// No location, command argument, directory proximity or nearby error is evidence.
/// Repeated calls deduplicate matches; this is annotation of a fixed capture, not
/// a refresh of previously attributed observations.
pub(super) fn annotate(
    blockers: &mut [CompilerBlocker],
    report: &SourceAvailabilityReport,
    project_root: &Path,
) {
    for blocker in blockers {
        // Capture/coverage failures themselves cannot be source-attributed.
        if !matches!(
            blocker.code,
            "CARGO_ERROR"
                | "BUILD_FAILED"
                | "BUILD_SCRIPT_FAILED"
                | "COMPILER_ERROR"
                | "SOURCE_UNAVAILABLE"
        ) {
            continue;
        }
        for input in explicit_missing_inputs(&blocker.message) {
            let path = Path::new(input);
            let relative = if path.is_absolute() {
                let Ok(relative) = path.strip_prefix(project_root) else {
                    continue;
                };
                relative
            } else {
                path
            };
            // Pass only a lexical root-relative path: report.root may refer to
            // the original while the diagnostic names the isolated copy.
            if let Some(found) = match_missing_path(report, relative)
                && !blocker.unavailable_inputs.contains(&found)
            {
                blocker.unavailable_inputs.push(found);
            }
        }
        if !blocker.unavailable_inputs.is_empty() {
            blocker.code = "SOURCE_UNAVAILABLE";
        }
    }
}

/// Deliberately small diagnostic grammar, not a quoted-path search. Whitespace
/// between `CMake` words may wrap across lines; whitespace inside quotes is kept.
fn explicit_missing_inputs(message: &str) -> Vec<&str> {
    let mut inputs = Vec::new();
    for (offset, _) in message.match_indices("CMake Error:") {
        // Require a diagnostic header at a line boundary, not a quoted example
        // or a command argument containing an error-like substring.
        let line_start = message[..offset].rfind('\n').map_or(0, |index| index + 1);
        if !message[line_start..offset].trim().is_empty() {
            continue;
        }
        let text = &message[offset + "CMake Error:".len()..];
        let Some(text) = consume_words(text, &["The", "source", "directory"]) else {
            continue;
        };
        let Some((path, tail)) = quoted_input(text) else {
            continue;
        };
        if consume_words(tail, &["does", "not", "exist."]).is_some()
            || consume_words(
                tail,
                &["does", "not", "appear", "to", "contain", "CMakeLists.txt."],
            )
            .is_some()
        {
            inputs.push(path);
        }
    }
    for line in message.lines() {
        // Rust include!/include_str! missing-input messages name the exact file.
        // Do not inspect span locations or match arbitrary 'No such file' text.
        let line = line.trim();
        let line = line.strip_prefix("error: ").unwrap_or(line);
        let Some(text) = line.strip_prefix("couldn't read ") else {
            continue;
        };
        let Some((path, tail)) = quoted_input(text) else {
            continue;
        };
        if matches!(
            tail.trim(),
            ": No such file or directory (os error 2)" | ": No such file or directory"
        ) {
            inputs.push(path);
        }
    }
    inputs
}

fn quoted_input(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let quote = text.chars().next()?;
    if !matches!(quote, '"' | '`') {
        return None;
    }
    let text = &text[quote.len_utf8()..];
    let end = text.find(quote)?;
    let path = &text[..end];
    if path.is_empty() || path.len() > 4096 || path.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some((path, &text[end + quote.len_utf8()..]))
}

fn consume_words<'a>(mut text: &'a str, words: &[&str]) -> Option<&'a str> {
    for word in words {
        text = text.trim_start();
        text = text.strip_prefix(word)?;
        // A complete word, not e.g. 'directory_backup' or 'exist.maybe'.
        if text.chars().next().is_some_and(|ch| !ch.is_whitespace()) {
            return None;
        }
    }
    Some(text)
}

pub(super) fn collect(
    command: &VerificationCommandReport,
    profile: &str,
    required: &[WorkspaceRequiredUnit],
) -> Vec<CompilerBlocker> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for line in command.stdout.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if event["reason"] != "compiler-message" || event["message"]["level"] != "error" {
            continue;
        }
        let message = event["message"]["message"]
            .as_str()
            .unwrap_or("Compiler error");
        let id = event["package_id"].as_str();
        let location = event["message"]["spans"]
            .as_array()
            .and_then(|spans| spans.iter().find(|span| span["is_primary"] == true))
            .and_then(|span| {
                Some(format!(
                    "{}:{}:{}",
                    span["file_name"].as_str()?,
                    span["line_start"].as_u64()?,
                    span["column_start"].as_u64()?
                ))
            });
        if !seen.insert((id.map(str::to_owned), message.to_owned(), location.clone())) {
            continue;
        }
        let package = required
            .iter()
            .find(|unit| Some(unit.package_id.as_str()) == id)
            .map(|unit| unit.package.clone());
        result.push(CompilerBlocker {
            code: "COMPILER_ERROR",
            unavailable_inputs: Vec::new(),
            possibly_related_sources: Vec::new(),
            profile: profile.into(),
            package_id: id.map(str::to_owned),
            affected_packages: package.iter().cloned().collect(),
            package,
            target: event["target"]["name"].as_str().map(str::to_owned),
            message: message.chars().take(2000).collect(),
            location,
        });
    }
    // Native/build-script errors are emitted on stderr, not compiler-message.
    let lines: Vec<_> = command.stderr.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if !trimmed.starts_with("error:") || trimmed.starts_with("error: could not compile") {
            continue;
        }
        let context = native_context(&lines, index);
        let package = trimmed
            .split('`')
            .nth(1)
            .and_then(|name| name.split_whitespace().next())
            .map(str::to_owned);
        if !seen.insert((None, trimmed.to_owned(), None)) {
            continue;
        }
        result.push(CompilerBlocker {
            code: "CARGO_ERROR",
            unavailable_inputs: Vec::new(),
            possibly_related_sources: Vec::new(),
            profile: profile.into(),
            package_id: None,
            affected_packages: package.iter().cloned().collect(),
            package,
            target: None,
            message: context,
            location: None,
        });
    }
    if !matches!(command.status, VerificationStatus::Passed) && result.is_empty() {
        result.push(CompilerBlocker {
            code: if matches!(command.status, VerificationStatus::Cancelled) { "CANCELLED" } else if matches!(command.status, VerificationStatus::TimedOut) { "TIMEOUT" } else { "BUILD_FAILED" },
            profile: profile.into(), package_id: None, package: None, target: None,
            message: format!("Cargo {:?} (exit {:?}); no root error was captured. Inspect the retained build log.", command.status, command.exit_code),
            location: None, affected_packages: BTreeSet::new(), unavailable_inputs: Vec::new(),
            possibly_related_sources: Vec::new(),
        });
    }
    if command.output_truncated {
        result.push(CompilerBlocker {
            code: "OUTPUT_LIMIT",
            unavailable_inputs: Vec::new(),
            possibly_related_sources: Vec::new(),
            profile: profile.into(),
            package_id: None,
            package: None,
            target: None,
            message: "Build output exceeded the capture limit; the retained log is partial.".into(),
            location: None,
            affected_packages: BTreeSet::new(),
        });
    }
    result
}

fn native_context(lines: &[&str], index: usize) -> String {
    let trimmed = lines[index].trim();
    let end = lines[index + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with("error:"))
        .map_or(lines.len(), |offset| index + 1 + offset);
    let section = &lines[index..end];
    // Keep the root header and actual native tool/panic diagnostics, not
    // environment dumps preceding the cause or trailing Cargo progress.
    let mut context = vec![trimmed.to_owned()];
    let mut selected = BTreeSet::new();
    for (offset, line) in section.iter().enumerate().skip(1) {
        let lower = line.to_ascii_lowercase();
        if [
            "cmake error",
            "error:",
            "panicked at",
            "command did not",
            "no such file",
            "not found",
            "caused by:",
            "missing tool",
            "failed to",
            "fatal:",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            for position in offset..(offset + 3).min(section.len()) {
                selected.insert(position);
            }
        }
    }
    for offset in selected.into_iter().take(15) {
        let line = section[offset].trim();
        if !line.is_empty() && !line.starts_with("Checking ") && !line.starts_with("Compiling ") {
            context.push(line.to_owned());
        }
    }
    context.join("\n")
}

#[cfg(test)]
mod tests {
    use super::super::super::super::source_availability::{
        SourceAvailabilityEntry, SourceCheckoutState, SourceContentState,
    };
    use super::*;

    fn source_report(root: &Path, state: SourceContentState) -> SourceAvailabilityReport {
        SourceAvailabilityReport {
            root: root.into(),
            checkout: SourceCheckoutState::NoMetadata,
            entries: vec![SourceAvailabilityEntry {
                path: "vendor/arbitrary source name".into(),
                declared: true,
                gitlink: false,
                pinned_revision: None,
                reference_candidate: false,
                content: state,
                checkout: SourceCheckoutState::NoMetadata,
            }],
            issues: Vec::new(),
        }
    }

    fn blocker(message: &str) -> CompilerBlocker {
        CompilerBlocker {
            code: "CARGO_ERROR",
            profile: "default".into(),
            package_id: Some("fixture-id".into()),
            package: Some("fixture".into()),
            target: Some("build-script-build".into()),
            message: message.into(),
            location: Some("unrelated/build.rs:1:1".into()),
            unavailable_inputs: Vec::new(),
            possibly_related_sources: Vec::new(),
            affected_packages: BTreeSet::from(["fixture".into()]),
        }
    }

    #[test]
    fn unexplained_failures_note_unavailable_sources_inside_their_package() {
        let root = Path::new("/checkout");
        let mut report = source_report(root, SourceContentState::Empty);
        report.entries[0].path = "packages/native/vendor".into();
        let unit = |package_id: &str, manifest: &str| WorkspaceRequiredUnit {
            package_id: package_id.into(),
            package: package_id.into(),
            owner_manifest: manifest.into(),
            source_path: "src/lib.rs".into(),
            target_name: "lib".into(),
            target_kinds: BTreeSet::from(["lib".into()]),
            profile: "default".into(),
            test: false,
        };
        let required = [
            unit("fixture-id", "packages/native/Cargo.toml"),
            unit("root-id", "Cargo.toml"),
        ];
        let mut blockers = vec![blocker("assertion failed: revision.status.success()")];
        relate_unavailable_sources(&mut blockers, &required, &report);
        assert_eq!(blockers[0].code, "CARGO_ERROR");
        assert_eq!(
            blockers[0].possibly_related_sources,
            [std::path::PathBuf::from("packages/native/vendor")]
        );
        // Build-script failures may carry only the package name.
        let mut named = blocker("assertion failed");
        named.package_id = None;
        named.package = Some("fixture-id".into());
        let mut blockers = vec![named];
        relate_unavailable_sources(&mut blockers, &required, &report);
        assert_eq!(blockers[0].possibly_related_sources.len(), 1);
        // A root-level package contains every path; location says nothing there.
        let mut root_blocker = blocker("error");
        root_blocker.package_id = Some("root-id".into());
        let mut blockers = vec![root_blocker];
        relate_unavailable_sources(&mut blockers, &required, &report);
        assert_eq!(
            blockers[0].possibly_related_sources,
            Vec::<std::path::PathBuf>::new()
        );
        // Populated sources are not candidates.
        report.entries[0].content = SourceContentState::Populated;
        let mut blockers = vec![blocker("error")];
        relate_unavailable_sources(&mut blockers, &required, &report);
        assert_eq!(
            blockers[0].possibly_related_sources,
            Vec::<std::path::PathBuf>::new()
        );
    }

    #[test]
    fn direct_cmake_input_with_spaces_maps_copy_to_original_and_preserves_message() {
        let original = tempfile::tempdir().unwrap();
        let copy = tempfile::tempdir().unwrap();
        let report = source_report(original.path(), SourceContentState::Empty);
        let input = copy.path().join("vendor/arbitrary source name");
        let message = format!(
            "error: failed to run custom build command for `fixture`\nCMake Error: The source directory \"{}\" does not appear to contain CMakeLists.txt.\nthread 'main' panicked at build.rs:1:1",
            input.display()
        );
        let mut blockers = vec![blocker(&message)];
        annotate(&mut blockers, &report, copy.path());
        annotate(&mut blockers, &report, copy.path());
        assert_eq!(blockers[0].code, "SOURCE_UNAVAILABLE");
        assert_eq!(blockers[0].message, message);
        assert_eq!(blockers[0].unavailable_inputs.len(), 1);
        assert_eq!(
            blockers[0].unavailable_inputs[0].source_path,
            Path::new("vendor/arbitrary source name")
        );
        assert_eq!(blockers[0].package_id.as_deref(), Some("fixture-id"));
        assert_eq!(
            blockers[0].location.as_deref(),
            Some("unrelated/build.rs:1:1")
        );
    }

    #[test]
    fn wrapped_cmake_and_exact_rust_missing_inputs_are_causal() {
        let root = tempfile::tempdir().unwrap();
        let report = source_report(root.path(), SourceContentState::Absent);
        for message in [
            "CMake Error: The source directory\n  \"vendor/arbitrary source name\"\n  does not exist.\n",
            "error: couldn't read `vendor/arbitrary source name/src/generated.rs`: No such file or directory (os error 2)",
            "couldn't read \"vendor/arbitrary source name/input data.txt\": No such file or directory",
        ] {
            let mut blockers = vec![blocker(message)];
            annotate(&mut blockers, &report, root.path());
            assert_eq!(blockers[0].code, "SOURCE_UNAVAILABLE", "{message}");
            assert_eq!(blockers[0].unavailable_inputs.len(), 1);
        }
    }

    #[test]
    fn unrelated_genuine_errors_and_path_cooccurrence_remain_errors() {
        let root = tempfile::tempdir().unwrap();
        let report = source_report(root.path(), SourceContentState::Absent);
        for message in [
            "error[E0308]: mismatched types\n  --> vendor/arbitrary source name/src/lib.rs:1:1",
            "running: cmake -S \"vendor/arbitrary source name\"\nCMake Error: No CMAKE_C_COMPILER could be found.",
            "CMake Error at vendor/arbitrary source name/CMakeLists.txt:1 (project):\n  Unknown CMake command.",
            "CMake Error: The source directory \"vendor/arbitrary source name-other\" does not exist.",
            "CMake Error: The source directory \"../vendor/arbitrary source name\" does not exist.",
            "CMake Error: The source directory \"/outside/vendor/arbitrary source name\" does not exist.",
            "example: CMake Error: The source directory \"vendor/arbitrary source name\" does not exist.",
            "CMake Error: The source directory \"vendor/arbitrary source name\"\nUnknown CMake command.\nfile does not exist.",
            "error: couldn't read `vendor/arbitrary source name/input`: Permission denied (os error 13)",
            "missing source near vendor/arbitrary source name: No such file or directory",
        ] {
            let mut blockers = vec![blocker(message)];
            annotate(&mut blockers, &report, root.path());
            assert_eq!(blockers[0].code, "CARGO_ERROR", "{message}");
            assert_eq!(blockers[0].unavailable_inputs, [], "{message}");
            assert_eq!(blockers[0].message, message);
        }
    }

    #[test]
    fn populated_broken_and_unsafe_sources_do_not_prove_unavailability() {
        let root = tempfile::tempdir().unwrap();
        for state in [
            SourceContentState::Populated,
            SourceContentState::Broken,
            SourceContentState::UnsafePath,
        ] {
            let report = source_report(root.path(), state);
            let mut blockers = vec![blocker(
                "CMake Error: The source directory \"vendor/arbitrary source name\" does not exist.",
            )];
            annotate(&mut blockers, &report, root.path());
            assert_eq!(blockers[0].code, "CARGO_ERROR");
            assert_eq!(blockers[0].unavailable_inputs, []);
        }
    }

    #[test]
    fn annotation_does_not_spread_between_blockers_or_change_capture_failures() {
        let root = tempfile::tempdir().unwrap();
        let report = source_report(root.path(), SourceContentState::Absent);
        let message =
            "CMake Error: The source directory \"vendor/arbitrary source name\" does not exist.";
        let mut blockers = vec![
            blocker(message),
            blocker("error: expected `;`, found `}`"),
            blocker(message),
        ];
        blockers[2].code = "TIMEOUT";
        annotate(&mut blockers, &report, root.path());
        assert_eq!(blockers[0].code, "SOURCE_UNAVAILABLE");
        assert_eq!(blockers[1].code, "CARGO_ERROR");
        assert_eq!(blockers[1].unavailable_inputs, []);
        assert_eq!(blockers[2].code, "TIMEOUT");
        assert_eq!(blockers[2].unavailable_inputs, []);
    }

    #[test]
    fn collected_native_failure_can_be_annotated_without_replacing_raw_error() {
        let root = tempfile::tempdir().unwrap();
        let report = source_report(root.path(), SourceContentState::Absent);
        let command = VerificationCommandReport {
            arguments: Vec::new(),
            status: VerificationStatus::Failed,
            exit_code: Some(101),
            stdout: String::new(),
            stderr: "error: failed to run custom build command for `fixture`\nCMake Error: The source directory \"vendor/arbitrary source name\" does not exist.\nthread 'main' panicked at build.rs:1:1\n".into(),
            output_truncated: false,
        };
        let mut blockers = collect(&command, "default", &[]);
        assert_eq!(blockers.len(), 1);
        let raw = blockers[0].message.clone();
        annotate(&mut blockers, &report, root.path());
        assert_eq!(blockers[0].code, "SOURCE_UNAVAILABLE");
        assert_eq!(blockers[0].message, raw);
        assert_eq!(blockers[0].unavailable_inputs.len(), 1);
    }

    #[test]
    fn native_failure_cause_is_not_hidden_by_environment_dump() {
        let lines = format!(
            "error: failed to run custom build command for `fixture v1.0.0`\n{}\nthread 'main' panicked at build.rs:1:1\ncommand did not execute successfully, got: exit status: 1\n{}",
            "CMAKE_OPTION = None\n".repeat(40),
            "    Checking unrelated\n".repeat(30)
        );
        let context = native_context(&lines.lines().collect::<Vec<_>>(), 0);
        assert!(context.contains("command did not execute successfully"));
        assert!(!context.contains("CMAKE_OPTION"));
        assert!(!context.contains("Checking unrelated"));
    }

    #[test]
    fn build_error_survives_trailing_progress() {
        let command = VerificationCommandReport {
            arguments: Vec::new(),
            status: VerificationStatus::Failed,
            exit_code: Some(101),
            stdout: String::new(),
            stderr: format!(
                "error: failed to run custom build command for `fixture`\nCaused by: missing tool\n{}",
                "    Checking unrelated\n".repeat(30)
            ),
            output_truncated: false,
        };
        let blockers = collect(&command, "default", &[]);
        assert_eq!(blockers.len(), 1);
        assert!(blockers[0].message.contains("missing tool"));
        assert!(!blockers[0].message.contains("Checking unrelated"));
    }
}
