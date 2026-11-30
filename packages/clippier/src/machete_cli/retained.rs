//! Retained, data-only run reports. Inspection never invokes Cargo or applies edits.
use super::{BoxError, Flags, MacheteReport};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub(super) fn save(flags: &Flags, report: &MacheteReport) -> Result<PathBuf, BoxError> {
    let directory = tempfile::Builder::new()
        .prefix("clippier-machete-report-")
        .tempdir()?;
    let summary = super::presentation::document(report)?;
    let mut text = Vec::new();
    summary.render(&mut text, false)?;
    let mut details = Vec::new();
    let mut detail_flags = flags.clone();
    detail_flags.verbose = true;
    detail_flags.explain = false;
    let detail_document = super::semantic_report(&detail_flags, report)?;
    detail_document.render(&mut details, false)?;
    let snapshot = json!({
        "schema_version": 1, "root": report.root, "complete": report.complete,
        "applied": report.applied, "dependencies": report.dependencies,
        "source_availability": report.source_availability,
        "evidence": report.evidence, "diagnostics": report.diagnostics,
        "coverage_groups": super::presentation::coverage_groups(report),
        "summary_rows": summary.rows,
        "details_rows": detail_document.rows,
        "summary": String::from_utf8(text)?, "details": String::from_utf8(details)?,
        "compiler": null,
    });
    #[cfg(feature = "machete-verify")]
    let mut snapshot = snapshot;
    #[cfg(feature = "machete-verify")]
    if let Some(compiler) = &report.compiler {
        // Select fields explicitly: never serialize input file bytes, generated
        // bytes, environment values or whole command stdout into the snapshot.
        snapshot["compiler"] = json!({
            "profiles": compiler.profiles, "blockers": compiler.capture.blockers,
            "requested_profiles": compiler.capture.requested_profiles,
            "enumerated_profiles": compiler.capture.enumerated_profiles,
            "unit_coverage": compiler.unit_coverage,
            "invocation_variants": compiler.capture.invocation_variants,
            "rejected_invocations": compiler.capture.rejected_invocations,
            "required_units": compiler.capture.required_units, "units": compiler.capture.units,
            "diagnostics": compiler.capture.diagnostics,
            "source_diagnostics": compiler.source_diagnostics,
            "complete": compiler.capture.complete,
            "inputs_valid": compiler.capture.inputs_valid,
            "source_availability": compiler.capture.source_availability,
            "copied_source_availability": compiler.capture.copied_source_availability,
            "source_changed": compiler.capture.source_changed,
        });
        for (index, command) in compiler.capture.commands.iter().enumerate() {
            let mut file = fs::File::create(directory.path().join(format!("command-{index}.log")))?;
            writeln!(
                file,
                "Status: {:?}; exit: {:?}; truncated: {}\nArguments: {:?}\n\nSTDOUT\n{}\nSTDERR\n{}",
                command.status,
                command.exit_code,
                command.output_truncated,
                command.arguments,
                command.stdout,
                command.stderr
            )?;
        }
    }
    let path = directory.path().join("report.json");
    let mut file = std::io::BufWriter::new(fs::File::create(&path)?);
    serde_json::to_writer(&mut file, &snapshot)?;
    file.flush()?;
    let _ = directory.keep();
    Ok(path)
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub(super) enum View {
    Summary,
    Findings,
    Evidence,
    Blockers,
    Coverage,
    Details,
    Logs,
    Json,
}

pub(super) fn inspect(
    path: &Path,
    view: View,
    package: Option<&str>,
    dependency: Option<&str>,
    color: bool,
) -> Result<(), BoxError> {
    let report = load(path)?;
    let mut out = std::io::stdout().lock();
    if matches!(view, View::Summary | View::Details) {
        writeln!(
            out,
            "Saved run: historical evidence; inputs have not been revalidated."
        )?;
    }
    match view {
        View::Summary if report.get("summary_rows").is_some() => {
            let rows: Vec<super::semantic::Row> =
                serde_json::from_value(report["summary_rows"].clone())?;
            super::semantic::render_rows(&mut out, &rows, color)?;
        }
        View::Details if report.get("details_rows").is_some() => {
            let rows: Vec<super::semantic::Row> =
                serde_json::from_value(report["details_rows"].clone())?;
            super::semantic::render_rows(&mut out, &rows, color)?;
        }
        View::Summary | View::Details => {
            let field = if matches!(view, View::Summary) {
                "summary"
            } else {
                "details"
            };
            writeln!(
                out,
                "{}",
                report[field].as_str().ok_or("missing saved text")?
            )?;
        }
        View::Findings => {
            let filtered: Vec<_> = report["dependencies"]
                .as_array()
                .ok_or("missing findings")?
                .iter()
                .filter(|value| {
                    package.is_none_or(|name| value["package"] == name)
                        && dependency.is_none_or(|name| value["dependency"] == name)
                        && (value["status"] == "UNUSED" || value["status"] == "INCOMPLETE")
                })
                .collect();
            serde_json::to_writer_pretty(&mut out, &filtered)?;
        }
        View::Evidence => {
            let declarations: Vec<_> = report["dependencies"]
                .as_array()
                .ok_or("missing declarations")?
                .iter()
                .filter(|value| {
                    package.is_none_or(|name| value["package"] == name)
                        && dependency.is_none_or(|name| value["dependency"] == name)
                })
                .collect();
            let source: Vec<_> = report["evidence"]
                .as_array()
                .ok_or("missing evidence")?
                .iter()
                .filter(|value| {
                    declarations.iter().any(|decl| {
                        decl["manifest_path"] == value["manifest_path"]
                            && decl["dependency"] == value["alias"]
                    })
                })
                .collect();
            let units: Vec<_> = report["compiler"]["units"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|unit| package.is_none_or(|name| unit["scope"]["package"] == name))
                .collect();
            serde_json::to_writer_pretty(
                &mut out,
                &json!({"declarations": declarations, "source_evidence": source, "compiler_units": units, "scope": "selected configurations only; not removal authority"}),
            )?;
        }
        View::Blockers => serde_json::to_writer_pretty(&mut out, &report["compiler"]["blockers"])?,
        View::Coverage => {
            let mut coverage = json!({"groups": report["coverage_groups"], "diagnostics": report["diagnostics"], "source_availability": report["source_availability"], "unit_coverage": report["compiler"]["unit_coverage"], "rejected_invocations": report["compiler"]["rejected_invocations"], "uncovered_units": []});
            if let (Some(required), Some(units)) = (
                report["compiler"]["required_units"].as_array(),
                report["compiler"]["units"].as_array(),
            ) {
                coverage["uncovered_units"] = json!(
                    required
                        .iter()
                        .filter(|required| !units.iter().any(|unit| unit["scope"] == **required))
                        .filter(|unit| package.is_none_or(|name| unit["package"] == name))
                        .collect::<Vec<_>>()
                );
            }
            serde_json::to_writer_pretty(&mut out, &coverage)?;
        }
        View::Json => serde_json::to_writer_pretty(&mut out, &report)?,
        View::Logs => {
            list_logs(path, &mut out)?;
        }
    }
    writeln!(out)?;
    Ok(())
}

fn load(path: &Path) -> Result<Value, BoxError> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(64 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err("saved report exceeds 64 MiB inspection limit".into());
    }
    let report: Value = serde_json::from_slice(&bytes)?;
    if report["schema_version"] != 1 || !report["dependencies"].is_array() {
        return Err("unsupported saved machete report".into());
    }
    Ok(report)
}

fn list_logs(path: &Path, out: &mut impl Write) -> Result<(), BoxError> {
    // List only colocated log files. Never execute saved commands or
    // follow arbitrary paths embedded in report data.
    let parent = path.parent().ok_or("report has no directory")?;
    let mut logs = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| {
            name.starts_with("command-")
                && Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("log"))
        }) && entry.file_type()?.is_file()
        {
            logs.push(entry.path());
        }
    }
    logs.sort();
    for log in logs {
        writeln!(out, "{}", log.display())?;
    }
    Ok(())
}
