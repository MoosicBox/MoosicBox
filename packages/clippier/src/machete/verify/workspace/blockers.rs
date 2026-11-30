//! Structured compiler failures, separate from build chatter and coverage gaps.
use super::{VerificationCommandReport, VerificationStatus, WorkspaceRequiredUnit};
use serde::Serialize;
use std::collections::BTreeSet;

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
    /// Root package and dependency consumers potentially affected by this error.
    /// Actual uncovered units are listed separately; these are not extra errors.
    pub affected_packages: BTreeSet<String>,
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
            location: None, affected_packages: BTreeSet::new(),
        });
    }
    if command.output_truncated {
        result.push(CompilerBlocker {
            code: "OUTPUT_LIMIT",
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
    use super::*;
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
