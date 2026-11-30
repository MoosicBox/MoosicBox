//! Native dependency analysis CLI; mutation is explicit and confirmation stays here.
mod presentation;
mod retained;
mod semantic;

use std::fmt::Write as _;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

use clap::{Args, Subcommand, ValueEnum};
#[cfg(feature = "machete-verify")]
use clippier::machete::analyze_machete;
use clippier::machete::{
    DependencyKind, DependencyStatus, MacheteOptions, MacheteReport, apply_machete_plan,
};
use serde::Serialize;

use super::BoxError;

#[derive(Args)]
pub struct MacheteCli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    flags: Flags,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect a saved run without invoking Cargo or analyzing source again
    Inspect {
        /// Path printed by the original run
        report: PathBuf,
        #[arg(long, value_enum, default_value = "summary")]
        view: retained::View,
        #[arg(long)]
        package: Option<String>,
        #[arg(long)]
        dependency: Option<String>,
    },
    /// Analyze dependencies in an isolated offline compiler capture (use --static-only to avoid execution)
    Analyze,
    /// Fail when unused dependency candidates are found (read-only)
    Check,
    /// Preview exact manifest removals without modifying files
    Plan,
    /// Plan removals, then explicitly confirm before applying
    Apply,
    /// Audit suppressions and report advisory dependency-hygiene recommendations
    Audit,
    /// Explicitly execute isolated baseline and candidate Cargo verification
    #[cfg(feature = "machete-verify")]
    Verify,
    /// Explicitly expand macros for a selected compilation unit in an isolated copy
    #[cfg(feature = "machete-verify")]
    Expand {
        /// Select a compilation unit; omission retains legacy library selection
        #[arg(long, value_enum)]
        unit: Option<CompilerUnit>,
        /// Target name, required for non-library units
        #[arg(long)]
        target_name: Option<String>,
    },
    /// Capture rustc's unused-extern observations for one explicit compilation unit
    #[cfg(feature = "machete-verify")]
    CompilerDependencies {
        /// Use exhaustive compiler extern JSON plus captured artifact identities (nightly)
        #[arg(long)]
        resolved: bool,
        /// Exact target kind (library, binary, test, example or bench)
        #[arg(long, value_enum)]
        unit: CompilerUnit,
        /// Target name; required except for a library
        #[arg(long)]
        target_name: Option<String>,
    },
}

#[cfg(feature = "machete-verify")]
#[derive(Clone, Copy, ValueEnum)]
enum CompilerUnit {
    Library,
    Binary,
    Test,
    Example,
    Bench,
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum Output {
    #[default]
    Text,
    Json,
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Normal,
    Dev,
    Build,
}

impl From<Kind> for DependencyKind {
    fn from(value: Kind) -> Self {
        match value {
            Kind::Normal => Self::Normal,
            Kind::Dev => Self::Dev,
            Kind::Build => Self::Build,
        }
    }
}

#[derive(Args, Clone)]
#[allow(clippy::struct_excessive_bools)] // Independent CLI switches, not mutually exclusive state.
struct Flags {
    /// For check only: allow incomplete analysis, without treating unknowns as unused
    #[arg(long, global = true)]
    allow_incomplete: bool,
    /// Cargo.toml path or package/workspace directory
    #[arg(long, global = true)]
    manifest_path: Option<PathBuf>,
    /// Explicit clippier.toml configuration
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Package name glob selectors (comma-separated)
    #[arg(long, global = true, value_delimiter = ',')]
    packages: Vec<String>,
    /// Dependency name/alias glob selectors (comma-separated)
    #[arg(long, global = true, value_delimiter = ',')]
    dependencies: Vec<String>,
    /// Dependency exclusions (comma-separated)
    #[arg(long, global = true, value_delimiter = ',')]
    exclude: Vec<String>,
    /// Dependency sections: normal, dev, build
    #[arg(long, global = true, value_enum, value_delimiter = ',')]
    kinds: Vec<Kind>,
    #[arg(long, global = true, value_enum, default_value = "text")]
    output: Output,
    /// Include exact manifest differences in plan/apply output
    #[arg(long, global = true)]
    diff: bool,
    /// Disable live package progress on interactive terminals
    #[arg(long, global = true)]
    no_progress: bool,
    /// Color output automatically, always, or never (JSON is always unstyled)
    #[arg(long, global = true, value_enum, default_value_t = clippier::ColorMode::Auto)]
    color: clippier::ColorMode,
    /// Show every declaration and diagnostic instead of the concise summary
    #[arg(long, global = true)]
    verbose: bool,
    /// Resolve dependency library names through explicitly requested, offline locked Cargo metadata
    #[arg(long, global = true)]
    with_metadata: bool,
    /// Include files normally excluded by .gitignore/.ignore (explicit machete exclusions still apply)
    #[arg(long, global = true)]
    no_ignore: bool,
    /// Accept the displayed removal plan without prompting (apply only)
    #[arg(long, global = true)]
    yes: bool,
    /// Compatibility flag: structural scope analysis is always enabled
    #[arg(long, global = true)]
    precision: bool,
    /// Named analysis profile from clippier.toml (scoped findings are not global removal proof)
    #[arg(long = "profile", global = true)]
    analysis_profile: Option<String>,
    /// Show structured source evidence in text output (JSON always includes it)
    #[arg(long, global = true)]
    explain: bool,
    /// Explicit YYYY-MM-DD review date for suppression deadlines; never reads the clock
    #[arg(long, global = true)]
    review_date: Option<String>,
    /// Explicit JSON generated/expanded-source evidence with current-input fingerprints
    #[arg(long, global = true)]
    generated_evidence: Option<PathBuf>,
    /// Restrict this run to non-executing source analysis (compiler analysis is the default)
    #[arg(long, global = true)]
    static_only: bool,
    /// Authorize execution-backed verification (legacy; ordinary analysis already uses the compiler)
    #[cfg(feature = "machete-verify")]
    #[arg(long, global = true)]
    allow_execution: bool,
}

impl Flags {
    fn options(&self) -> MacheteOptions {
        MacheteOptions {
            manifest_path: self.manifest_path.clone(),
            config_path: self.config.clone(),
            packages: self.packages.clone(),
            dependencies: self.dependencies.clone(),
            exclude: self.exclude.clone(),
            kinds: self.kinds.iter().copied().map(Into::into).collect(),
            no_ignore: self.no_ignore.then_some(true),
            precision: true,
            review_date: self.review_date.clone(),
            profile: self.analysis_profile.clone(),
            ..MacheteOptions::default()
        }
    }
}

#[derive(Serialize)]
struct Envelope<'a> {
    schema_version: u32,
    outcome: &'a str,
    report: Option<&'a MacheteReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<&'a [clippier::machete::MacheteChange]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

fn emit(flags: &Flags, result: &Envelope<'_>) -> Result<(), BoxError> {
    let mut out = io::stdout().lock();
    match flags.output {
        Output::Json => {
            serde_json::to_writer(&mut out, result)?;
            writeln!(out)?;
        }
        Output::Text => {
            if let Some(report) = result.report
                && !matches!(result.outcome, "PLANNED" | "APPLIED" | "CANCELLED")
                && result.diff.is_none()
                && result.error.is_none()
            {
                semantic_report(flags, report)?.render(&mut out, use_color(flags.color))?;
                return Ok(());
            }
            let mut text = Vec::new();
            if let Some(report) = result.report {
                render_analysis(&mut text, flags, result.outcome, report)?;
            }
            if let Some(diff) = result.diff {
                write!(text, "{diff}")?;
            }
            if let Some(error) = result.error {
                writeln!(text, "Error: {error}")?;
            }
            let color = use_color(flags.color);
            if color {
                render_styled(&mut out, std::str::from_utf8(&text)?)?;
            } else {
                out.write_all(&text)?;
            }
        }
    }
    Ok(())
}

fn use_color(mode: clippier::ColorMode) -> bool {
    use_color_on(mode, io::stdout().is_terminal())
}

fn use_color_on(mode: clippier::ColorMode, terminal: bool) -> bool {
    match mode {
        clippier::ColorMode::Always => true,
        clippier::ColorMode::Never => false,
        clippier::ColorMode::Auto => {
            terminal
                && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
                && std::env::var_os("TERM").is_none_or(|term| term != "dumb")
        }
    }
}

// Reuse BMUX's styled text, Unicode cell measurement and inline ANSI backend.
// No raw mode, alternate screen, cursor hiding, event loop, or terminal ownership.
fn render_styled(out: &mut impl Write, text: &str) -> Result<(), BoxError> {
    use bmux_tui::{ansi::write_ansi_inline_frame, buffer::Buffer, geometry::Rect};
    for raw in text.lines() {
        let line = style_report_line(raw);
        // Render one row at a time: verbose reports never allocate a whole screen.
        // Extremely long detail lines remain intact rather than getting clipped.
        let Ok(width) = u16::try_from(line.width().max(1)) else {
            writeln!(out, "{raw}")?;
            continue;
        };
        let area = Rect::new(0, 0, width, 1);
        let mut buffer = Buffer::empty(area);
        buffer.write_line(area, &line);
        write_ansi_inline_frame(out, &buffer)?;
    }
    Ok(())
}

fn style_report_line(raw: &str) -> bmux_tui::text::Line {
    use bmux_tui::{
        style::{Color, Modifier, Style},
        text::{Line, Span},
    };
    let accent = Style::new().fg(Color::Rgb(110, 205, 235));
    let success = Style::new().fg(Color::Rgb(120, 210, 155));
    let warning = Style::new().fg(Color::Rgb(240, 195, 105));
    let danger = Style::new().fg(Color::Rgb(245, 125, 140));
    let muted = Style::new().fg(Color::Rgb(150, 160, 180));
    let bold = |style: Style| style.add_modifier(Modifier::BOLD);
    if let Some(outcome) = raw.strip_prefix("Machete | ") {
        let status = match outcome {
            "CLEAN" | "APPLIED" => success,
            "FAILED" | "FINDINGS" => danger,
            "INCOMPLETE" | "NOT_APPLIED" => warning,
            _ => accent,
        };
        return Line::from_spans(vec![
            Span::styled("Machete", bold(accent)),
            Span::styled(" | ", muted),
            Span::styled(outcome, bold(status)),
        ]);
    }
    if raw.contains(" unused, ") {
        let parts = raw.split(", ").collect::<Vec<_>>();
        let mut spans = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            if index != 0 {
                spans.push(Span::styled(", ", muted));
            }
            let zero = part.starts_with("0 ");
            let style = if zero {
                muted
            } else if part.ends_with(" unused") {
                bold(danger)
            } else if part.ends_with(" unverified") {
                bold(warning)
            } else if part.ends_with(" used") {
                success
            } else {
                muted
            };
            spans.push(Span::styled(*part, style));
        }
        return Line::from_spans(spans);
    }
    let style = if raw.starts_with("--- ") || raw.starts_with("+++ ") || raw.starts_with("@@ ") {
        bold(accent)
    } else if raw.starts_with('+') {
        success
    } else if raw.starts_with('-') {
        danger
    } else if raw.starts_with("Error:") || raw.starts_with("Unused dependencies:") {
        bold(danger)
    } else if raw.starts_with("Unverified dependencies")
        || raw.starts_with("Analysis is incomplete")
        || raw.starts_with("Apply is blocked")
    {
        warning
    } else if raw.starts_with("No unused dependencies") {
        if raw.contains("incomplete") {
            warning
        } else {
            success
        }
    } else if raw.starts_with("Coverage diagnostics:") || raw.ends_with(':') {
        bold(accent)
    } else if raw.starts_with("  ") && !raw.starts_with("    ") {
        accent
    } else if raw.starts_with("    ") && raw.contains(" [") {
        if let Some((name, reason)) = raw.split_once(" - ") {
            return Line::from_spans(vec![
                Span::styled(name, bold(accent)),
                Span::styled(format!(" - {reason}"), muted),
            ]);
        }
        muted
    } else {
        muted
    };
    Line::from_spans(vec![Span::styled(raw, style)])
}

// Render one coherent terminal report without duplicating output accounting.
#[allow(clippy::too_many_lines)]
fn render_analysis(
    out: &mut impl Write,
    flags: &Flags,
    outcome: &str,
    report: &MacheteReport,
) -> Result<(), BoxError> {
    if !flags.verbose && !flags.explain && !matches!(outcome, "PLANNED" | "APPLIED" | "CANCELLED") {
        return presentation::render(out, report);
    }
    let count = |status| {
        report
            .dependencies
            .iter()
            .filter(|d| d.status == status)
            .count()
    };
    let packages = report
        .dependencies
        .iter()
        .map(|d| &d.manifest_path)
        .collect::<BTreeSet<_>>()
        .len();
    let unused = count(DependencyStatus::Unused);
    let uncertain = count(DependencyStatus::Incomplete);
    writeln!(
        out,
        "Machete | {}",
        if report.applied { "APPLIED" } else { outcome }
    )?;
    writeln!(
        out,
        "{packages} packages, {} dependency declarations",
        report.dependencies.len()
    )?;
    writeln!(
        out,
        "{unused} unused, {uncertain} unverified, {} used, {} ignored, {} not selected",
        count(DependencyStatus::Used),
        count(DependencyStatus::Ignored),
        count(DependencyStatus::Skipped)
    )?;
    writeln!(
        out,
        "{} inactive in selected configurations",
        count(DependencyStatus::Inactive)
    )?;
    #[cfg(feature = "machete-verify")]
    render_compiler_scope(out, report)?;
    writeln!(out)?;
    if unused == 0 {
        writeln!(
            out,
            "No unused dependencies identified{}",
            if report.complete {
                "."
            } else {
                " (analysis incomplete)."
            }
        )?;
    }
    #[cfg(feature = "machete-verify")]
    if let Some(compiler) = &report.compiler
        && !compiler.capture.complete
    {
        writeln!(
            out,
            "Compiler verification did not finish; source usage below is retained:"
        )?;
        for diagnostic in &compiler.capture.diagnostics {
            if diagnostic.contains(": compiler ")
                || diagnostic.starts_with("Compiler evidence invalidated (")
                || diagnostic.starts_with("Compiler coverage incomplete:")
                || diagnostic.contains("offline metadata unavailable")
            {
                writeln!(out, "  {diagnostic}")?;
            }
        }
        writeln!(out)?;
    }
    render_findings(out, report)?;
    render_diagnostics(out, report)?;
    if !report.complete {
        writeln!(
            out,
            "\nAnalysis is incomplete: this is not proof that the workspace has no unused dependencies."
        )?;
        writeln!(
            out,
            "Apply is blocked for incomplete analysis; check exits with status 2 unless --allow-incomplete is explicitly selected."
        )?;
    }
    if report.applied {
        writeln!(
            out,
            "\nManifest changes applied; Cargo.lock preserved: {}.",
            report.lockfile_preserved
        )?;
    }
    if !report.diagnostics.is_empty() || !report.complete {
        writeln!(
            out,
            "\nDetails: --verbose for full diagnostics; --explain for source evidence; --output json for structured results."
        )?;
        writeln!(out, "Use --packages <name> to focus on a package.")?;
    }
    render_supplement(out, flags, report)?;
    Ok(())
}

fn semantic_report(flags: &Flags, report: &MacheteReport) -> Result<semantic::Document, BoxError> {
    let mut document = presentation::document(report)?;
    document.role(semantic::Role::Context);
    render_supplement(&mut document, flags, report)?;
    Ok(document)
}

fn render_supplement(
    out: &mut impl Write,
    flags: &Flags,
    report: &MacheteReport,
) -> Result<(), BoxError> {
    if flags.verbose {
        writeln!(out, "\nAll declarations:")?;
        for dep in &report.dependencies {
            writeln!(
                out,
                "  {} / {} ({:?}): {:?}: {}",
                dep.package, dep.dependency, dep.kind, dep.status, dep.reason
            )?;
        }
        writeln!(out, "\nFull diagnostics:")?;
        for diagnostic in &report.diagnostics {
            writeln!(
                out,
                "  {}",
                diagnostic.replace(&format!("{}/", report.root.display()), "")
            )?;
        }
    }
    if flags.explain {
        writeln!(
            out,
            "\nCoverage: {}",
            serde_json::to_string(&report.coverage)?
        )?;
        for evidence in &report.evidence {
            writeln!(out, "Evidence: {}", serde_json::to_string(evidence)?)?;
        }
    }
    Ok(())
}

#[cfg(feature = "machete-verify")]
fn render_compiler_scope(out: &mut impl Write, report: &MacheteReport) -> Result<(), BoxError> {
    #[cfg(feature = "machete-verify")]
    if let Some(compiler) = &report.compiler {
        writeln!(
            out,
            "Compiler coverage: {} / {} units; profiles: {} (configuration-scoped, not global removal authority)",
            // Count required units, not invocations: one target can compile
            // several times (feature sets, test harness variants).
            compiler
                .unit_coverage
                .iter()
                .filter(|unit| {
                    matches!(unit.state, clippier::machete::UnitCoverageState::Captured)
                })
                .count(),
            compiler.unit_coverage.len(),
            compiler
                .profiles
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )?;
    }
    #[cfg(not(feature = "machete-verify"))]
    let _ = (out, report);
    Ok(())
}

fn render_findings(out: &mut impl Write, report: &MacheteReport) -> Result<(), BoxError> {
    for (status, heading) in [
        (DependencyStatus::Unused, "Unused dependencies"),
        (
            DependencyStatus::Incomplete,
            "Unverified dependencies (not removable)",
        ),
    ] {
        if !report.dependencies.iter().any(|dep| dep.status == status) {
            continue;
        }
        writeln!(out, "{heading}:")?;
        let mut previous = None;
        for dep in report
            .dependencies
            .iter()
            .filter(|dep| dep.status == status)
        {
            if previous != Some(&dep.manifest_path) {
                let relative = dep
                    .manifest_path
                    .strip_prefix(&report.root)
                    .unwrap_or(&dep.manifest_path);
                writeln!(out, "  {} ({})", dep.package, relative.display())?;
                previous = Some(&dep.manifest_path);
            }
            let kind = match dep.kind {
                DependencyKind::Normal => "normal",
                DependencyKind::Build => "build",
                DependencyKind::Dev => "dev",
            };
            write!(out, "    {} [{kind}]", dep.dependency)?;
            if let Some(target) = &dep.target {
                write!(out, " [{target}]")?;
            }
            writeln!(out, " - {}", dep.reason)?;
        }
    }
    Ok(())
}

// Presentation-only grouping; JSON retains every original diagnostic unchanged.
fn render_diagnostics(out: &mut impl Write, report: &MacheteReport) -> Result<(), BoxError> {
    if report.diagnostics.is_empty() {
        return Ok(());
    }
    let mut groups = BTreeMap::<(bool, String), usize>::new();
    let advisory_count = report
        .diagnostics
        .iter()
        .filter(|d| d.starts_with("advisory:"))
        .count();
    for diagnostic in &report.diagnostics {
        let advisory = diagnostic.starts_with("advisory:");
        let text = diagnostic.strip_prefix("advisory: ").unwrap_or(diagnostic);
        let reason = text.split_once(": ").map_or(text, |(_, reason)| reason);
        let category = if reason.contains("unexpanded Rust macro") {
            "Unexpanded macros/attributes; generated references are unknown"
        } else if reason.starts_with("imported alias ") {
            "Import aliases with unresolved type/value namespaces"
        } else {
            reason
        };
        *groups.entry((advisory, category.to_owned())).or_default() += 1;
    }
    let mut groups = groups.into_iter().collect::<Vec<_>>();
    // Inventory failures precede advisories; frequent causes precede rare ones.
    groups.sort_by(
        |((a_advisory, a_reason), a_count), ((b_advisory, b_reason), b_count)| {
            a_advisory
                .cmp(b_advisory)
                .then_with(|| b_count.cmp(a_count))
                .then_with(|| a_reason.cmp(b_reason))
        },
    );
    writeln!(
        out,
        "\nCoverage diagnostics: {} ({} limitations, {advisory_count} advisories)",
        report.diagnostics.len(),
        report.diagnostics.len() - advisory_count
    )?;
    for ((advisory, reason), count) in groups.iter().take(5) {
        writeln!(
            out,
            "  {count:>5}  {}{reason}",
            if *advisory { "[advisory] " } else { "" }
        )?;
    }
    if groups.len() > 5 {
        writeln!(
            out,
            "  ... {} more diagnostic categories; see --verbose",
            groups.len() - 5
        )?;
    }
    Ok(())
}

fn exact_diff(changes: &[clippier::machete::MacheteChange]) -> String {
    let mut result = String::new();
    for change in changes {
        writeln!(
            result,
            "--- {}\n+++ {}",
            change.path.display(),
            change.path.display()
        )
        .expect("writing to a String cannot fail");
        // Whole-file unified hunks are intentionally exact, including unchanged lines.
        writeln!(
            result,
            "@@ -1,{} +1,{} @@",
            change.before.lines().count(),
            change.after.lines().count()
        )
        .expect("writing to a String cannot fail");
        for line in change.before.lines() {
            result.push('-');
            result.push_str(line);
            result.push('\n');
        }
        if !change.before.is_empty() && !change.before.ends_with('\n') {
            result.push_str("\\ No newline at end of file\n");
        }
        for line in change.after.lines() {
            result.push('+');
            result.push_str(line);
            result.push('\n');
        }
        if !change.after.is_empty() && !change.after.ends_with('\n') {
            result.push_str("\\ No newline at end of file\n");
        }
    }
    result
}

fn has_unused(report: &MacheteReport) -> bool {
    report
        .dependencies
        .iter()
        .any(|dependency| dependency.status == DependencyStatus::Unused)
}

fn confirm(flags: &Flags, plan: &clippier::machete::MachetePlan) -> Result<bool, BoxError> {
    if flags.yes {
        return Ok(true);
    }
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Ok(false);
    }
    eprintln!(
        "Proposed manifest removals (Cargo.lock is preserved):\n{}",
        exact_diff(&plan.changes)
    );
    eprint!("Apply dependency removals? [y/N] ");
    io::stderr().flush()?;
    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(matches!(
        response.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn validate_flags(cli: &MacheteCli) -> Result<(bool, bool), BoxError> {
    #[cfg(feature = "machete-verify")]
    if cli.flags.allow_incomplete && cli.flags.allow_execution {
        return Err("--allow-incomplete is only supported for read-only source checks".into());
    }
    if cli.flags.allow_incomplete && !matches!(cli.command, Some(Command::Check)) {
        return Err(
            "--allow-incomplete requires machete check; it never permits incomplete apply".into(),
        );
    }
    let applying = matches!(cli.command, Some(Command::Apply));
    let planning = applying || matches!(cli.command, Some(Command::Plan));
    if cli.flags.yes && !applying {
        return Err("--yes requires machete apply".into());
    }
    if cli.flags.diff && !planning {
        return Err("--diff requires machete plan or apply".into());
    }
    #[cfg(feature = "machete-verify")]
    if cli.flags.allow_execution && (planning || matches!(cli.command, Some(Command::Audit))) {
        return Err("--allow-execution is supported for analyze/check/verify/expand; incomplete plans cannot be applied, even after finite compiler checks".into());
    }
    Ok((applying, planning))
}

fn emit_extra<T: Serialize>(flags: &Flags, field: &str, report: &T) -> Result<(), BoxError> {
    let value = serde_json::json!({"schema_version": 1, "outcome": "ANALYZED", field: report});
    let stdout = io::stdout();
    let mut output = stdout.lock();
    match flags.output {
        Output::Json => serde_json::to_writer_pretty(&mut output, &value)?,
        Output::Text => writeln!(output, "{}", serde_json::to_string_pretty(&value)?)?,
    }
    writeln!(output)?;
    Ok(())
}

fn report_outcome(report: &MacheteReport, planning: bool) -> &'static str {
    if !report.complete {
        "INCOMPLETE"
    } else if planning {
        "PLANNED"
    } else if has_unused(report) {
        "FINDINGS"
    } else {
        "CLEAN"
    }
}

fn collect_metadata(options: &mut MacheteOptions) -> Result<(), BoxError> {
    let path = options
        .manifest_path
        .clone()
        .unwrap_or(std::env::current_dir()?);
    let manifest = if path.is_dir() {
        path.join("Cargo.toml")
    } else {
        path
    };
    let manifest = std::fs::canonicalize(manifest)?;
    // Explicitly opted in: locked/offline metadata cannot update project manifests or lockfile.
    let output = std::process::Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--offline",
            "--locked",
            "--manifest-path",
        ])
        .arg(manifest)
        .output()?;
    if !output.status.success() {
        return Err(format!("explicit Cargo metadata failed (requires an existing up-to-date lockfile and cached dependencies): {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    options.metadata = Some(clippier::machete::MacheteMetadata::from_cargo_json(
        std::str::from_utf8(&output.stdout)?,
    )?);
    Ok(())
}

fn run_special(cli: &MacheteCli, options: &MacheteOptions) -> Result<Option<u8>, BoxError> {
    if matches!(cli.command, Some(Command::Audit)) {
        emit_extra(
            &cli.flags,
            "audit",
            &clippier::machete::audit_machete(options)?,
        )?;
        return Ok(Some(0));
    }
    #[cfg(feature = "machete-verify")]
    if matches!(
        cli.command,
        Some(Command::Verify | Command::Expand { .. } | Command::CompilerDependencies { .. })
    ) {
        return run_execution(cli, options).map(Some);
    }
    Ok(None)
}

#[cfg(feature = "machete-verify")]
fn run_execution(cli: &MacheteCli, options: &MacheteOptions) -> Result<u8, BoxError> {
    use clippier::machete::verify::{
        ExpansionOptions, VerificationStatus, expand_machete_project, verify_machete,
    };
    if !cli.flags.allow_execution {
        return Err("verification/expansion requires --allow-execution; build scripts and procedural macros may execute".into());
    }
    let mut policy = clippier::machete::load_verification_options(options)?
        .ok_or("execution requires [machete.verification] in clippier.toml")?;
    policy.allow_execution = true;
    if let Some(Command::CompilerDependencies {
        unit,
        target_name,
        resolved,
    }) = &cli.command
    {
        return run_compiler_dependencies(
            cli,
            options,
            policy,
            *unit,
            target_name.as_deref(),
            *resolved,
        );
    }
    if let Some(Command::Expand { unit, target_name }) = &cli.command {
        if let Some(unit) = unit {
            return run_compiler_dependencies(
                cli,
                options,
                policy,
                *unit,
                target_name.as_deref(),
                false,
            );
        }
        if target_name.is_some() {
            return Err("--target-name requires --unit".into());
        }
        let profile = policy
            .profiles
            .first()
            .cloned()
            .ok_or("expansion requires one configured verification profile")?;
        if policy.profiles.len() != 1 || options.packages.len() > 1 {
            return Err(
                "expansion requires one profile and at most one exact package selector".into(),
            );
        }
        let report = analyze_machete(options)?;
        let expansion = expand_machete_project(
            &report.root,
            &ExpansionOptions {
                verification: policy,
                profile,
                package: options.packages.first().cloned(),
            },
        )?;
        let code = u8::from(expansion.expanded_rust.is_none());
        emit_extra(&cli.flags, "expansion", &expansion)?;
        return Ok(code);
    }
    let report = verify_machete(options, &policy)?;
    let code = u8::from(
        report.profiles.is_empty()
            || !report.profiles.iter().all(|profile| {
                matches!(profile.baseline.status, VerificationStatus::Passed)
                    && matches!(profile.candidate_result.status, VerificationStatus::Passed)
            }),
    );
    emit_extra(&cli.flags, "verification", &report)?;
    Ok(code)
}

#[cfg(feature = "machete-verify")]
fn run_compiler_dependencies(
    cli: &MacheteCli,
    options: &MacheteOptions,
    policy: clippier::machete::verify::VerificationOptions,
    unit: CompilerUnit,
    target_name: Option<&str>,
    resolved: bool,
) -> Result<u8, BoxError> {
    use clippier::machete::{
        generated::GeneratedTargetRole,
        verify::{CompilerDependencyOptions, capture_unused_crate_dependencies},
    };
    if policy.profiles.len() != 1 || options.packages.len() != 1 {
        return Err(format!("compiler-dependencies requires one configured verification profile and one exact --packages selector (got {} profiles, {} package selectors)", policy.profiles.len(), options.packages.len()).into());
    }
    let target = match unit {
        CompilerUnit::Library if target_name.is_none() => GeneratedTargetRole::Library,
        CompilerUnit::Library => return Err("library unit does not take --target-name".into()),
        CompilerUnit::Binary => {
            GeneratedTargetRole::Binary(target_name.ok_or("binary requires --target-name")?.into())
        }
        CompilerUnit::Test => {
            GeneratedTargetRole::Test(target_name.ok_or("test requires --target-name")?.into())
        }
        CompilerUnit::Example => GeneratedTargetRole::Example(
            target_name.ok_or("example requires --target-name")?.into(),
        ),
        CompilerUnit::Bench => {
            GeneratedTargetRole::Bench(target_name.ok_or("bench requires --target-name")?.into())
        }
    };
    let analysis = analyze_machete(options)?;
    let manifests = analysis
        .dependencies
        .iter()
        .filter(|dependency| dependency.package == options.packages[0])
        .map(|dependency| dependency.manifest_path.clone())
        .collect::<BTreeSet<_>>();
    if manifests.len() != 1 {
        return Err("compiler-dependencies package must identify exactly one discovered manifest with dependencies".into());
    }
    let owner_manifest = manifests
        .first()
        .ok_or("missing owner manifest")?
        .strip_prefix(&analysis.root)?
        .to_owned();
    let profile = policy.profiles[0].clone();
    let capture_options = CompilerDependencyOptions {
        verification: policy,
        profile,
        package: options.packages[0].clone(),
        owner_manifest,
        target,
    };
    if matches!(cli.command, Some(Command::Expand { .. })) {
        let capture = clippier::machete::verify::expand_machete_unit(
            &analysis.root,
            &capture_options,
            &capture_options.verification.expansion_limits,
        )?;
        emit_extra(&cli.flags, "expansion", &capture)?;
        return Ok(u8::from(capture.expansion.expanded_rust.is_none()));
    }
    if resolved {
        let capture = clippier::machete::verify::capture_resolved_dependencies(
            &analysis.root,
            &capture_options,
        )?;
        emit_extra(&cli.flags, "resolved_dependencies", &capture)?;
        return Ok(u8::from(capture.unit.is_none()));
    }
    let capture = capture_unused_crate_dependencies(&analysis.root, &capture_options)?;
    emit_extra(&cli.flags, "compiler_dependencies", &capture)?;
    Ok(u8::from(capture.units.is_empty()))
}

// A transient, bounded inline region. No raw mode or alternate screen is needed.
struct PackageProgress {
    enabled: bool,
    color: bool,
    marks: Vec<bmux_tui::text::Span>,
    phase: Option<String>,
    discovered: Option<usize>,
    error: Option<io::Error>,
    rows: usize,
    logging: bool,
    last_log: Option<std::time::Instant>,
}

impl PackageProgress {
    fn new(flags: &Flags) -> Self {
        Self {
            enabled: matches!(flags.output, Output::Text)
                && !flags.no_progress
                && io::stdout().is_terminal()
                && io::stderr().is_terminal()
                && std::env::var_os("TERM").is_none_or(|term| term != "dumb"),
            color: use_color_on(flags.color, io::stderr().is_terminal()),
            marks: Vec::new(),
            phase: None,
            discovered: None,
            error: None,
            rows: 0,
            logging: matches!(flags.output, Output::Text) && !flags.no_progress,
            last_log: None,
        }
    }

    fn observe(&mut self, event: &clippier::machete::MacheteProgress) {
        if !self.enabled && self.logging {
            let now = std::time::Instant::now();
            let milestone = match event {
                clippier::machete::MacheteProgress::Discovering => {
                    Some("Discovering workspace".to_owned())
                }
                clippier::machete::MacheteProgress::Discovered { packages } => {
                    Some(format!("Source analysis: {packages} packages discovered"))
                }
                clippier::machete::MacheteProgress::Compiler { phase }
                    if self
                        .last_log
                        .is_none_or(|last| now.duration_since(last).as_secs() >= 30) =>
                {
                    Some(format!("Compiler: {phase}"))
                }
                _ => None,
            };
            if let Some(message) = milestone {
                eprintln!("{message}");
                self.last_log = Some(now);
            }
        }
        if self.enabled
            && self.error.is_none()
            && let Err(error) = self.update(event)
        {
            self.error = Some(error);
        }
    }

    fn update(&mut self, event: &clippier::machete::MacheteProgress) -> io::Result<()> {
        use bmux_tui::{
            style::{Color, Style},
            text::Span,
        };
        use clippier::machete::MacheteProgress;
        match event {
            MacheteProgress::Compiler { phase } => self.phase = Some(phase.clone()),
            MacheteProgress::Discovering => {}
            MacheteProgress::Discovered { packages } => self.discovered = Some(*packages),
            MacheteProgress::PackageAnalyzed {
                unused, complete, ..
            } => {
                let (symbol, color) = if *unused > 0 {
                    ("!", Color::Rgb(245, 125, 140))
                } else if *complete {
                    (".", Color::Rgb(120, 210, 155))
                } else {
                    ("?", Color::Rgb(240, 195, 105))
                };
                self.marks
                    .push(Span::styled(symbol, Style::new().fg(color)));
            }
        }
        let size =
            bmux_tui::terminal_io::terminal_size().unwrap_or(bmux_tui::geometry::Size::new(80, 24));
        let size = if size.width < 10 || size.height < 2 {
            bmux_tui::geometry::Size::new(80, 24)
        } else {
            size
        };
        let lines = self.lines(size);
        let mut out = io::stderr().lock();
        self.clear(&mut out)?;
        let width = size.width.saturating_sub(1).max(1);
        for line in &lines {
            if self.color {
                use bmux_tui::{ansi::write_ansi_inline_frame, buffer::Buffer, geometry::Rect};
                let area = Rect::new(0, 0, width, 1);
                let mut buffer = Buffer::empty(area);
                buffer.write_line(area, line);
                write_ansi_inline_frame(&mut out, &buffer)?;
            } else {
                writeln!(out, "\r{}", line.plain_text())?;
            }
            self.rows += 1;
        }
        out.flush()
    }

    fn lines(&self, size: bmux_tui::geometry::Size) -> Vec<bmux_tui::text::Line> {
        use bmux_tui::text::Line;
        // Leave one column to avoid terminal auto-wrap and one row for the cursor.
        let width = usize::from(size.width.saturating_sub(1).max(1));
        let max_rows = usize::from(size.height.saturating_sub(2).max(1));
        let header = self.discovered.map_or_else(
            || "Discovering Cargo packages...".into(),
            |packages| {
                format!(
                    "Source analysis: {}/{} packages",
                    self.marks.len(),
                    packages
                )
            },
        );
        let mut lines = vec![Line::raw(header.chars().take(width).collect::<String>())];
        if let Some(phase) = &self.phase {
            let phase = phase.split_once(" · latest: ").map_or_else(
                || phase.clone(),
                |(status, target)| format!("{target} · {status}"),
            );
            lines.push(Line::raw(
                format!("Compiler: {phase}")
                    .chars()
                    .take(width)
                    .collect::<String>(),
            ));
            if max_rows == 1 {
                lines.remove(0);
            } else {
                lines.truncate(max_rows);
            }
            return lines;
        }
        // On short terminals show the latest marks, rather than scrolling progress
        // into history that cannot be removed when the final report arrives.
        let capacity = width.saturating_mul(max_rows.saturating_sub(1));
        let start = self.marks.len().saturating_sub(capacity);
        for row in self.marks[start..].chunks(width) {
            lines.push(Line::from_spans(row.to_vec()));
        }
        lines
    }

    fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.rows > 0 {
            write!(out, "\r\x1b[{}A", self.rows)?;
            for index in 0..self.rows {
                write!(out, "\x1b[2K")?;
                if index + 1 < self.rows {
                    write!(out, "\x1b[1B\r")?;
                }
            }
            if self.rows > 1 {
                write!(out, "\x1b[{}A", self.rows - 1)?;
            }
            write!(out, "\r")?;
            self.rows = 0;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), BoxError> {
        let mut out = io::stderr().lock();
        self.clear(&mut out)?;
        out.flush()?;
        if let Some(error) = self.error.take() {
            return Err(error.into());
        }
        Ok(())
    }
}

impl Drop for PackageProgress {
    fn drop(&mut self) {
        // Also remove the region when unwinding before normal finish.
        let mut out = io::stderr().lock();
        let _ = self.clear(&mut out).and_then(|()| out.flush());
    }
}

#[cfg(feature = "machete-verify")]
fn default_compiler_policy(
    options: &MacheteOptions,
) -> Result<clippier::machete::verify::WorkspaceCompilerOptions, BoxError> {
    fn tool(name: &str) -> Result<PathBuf, BoxError> {
        // Cargo itself injects CARGO/RUSTC into child test processes. Default
        // discovery follows the selected PATH/toolchain; explicit policy paths
        // remain the authoritative override instead of incidental build env.
        let directories =
            std::env::var_os("PATH").ok_or("PATH unavailable for installed toolchain discovery")?;
        for directory in std::env::split_paths(&directories) {
            let path = directory.join(name);
            if !path.is_file() {
                continue;
            }
            let path = std::fs::canonicalize(path)?;
            if path.file_name().is_some_and(|name| name == "rustup") {
                let output = std::process::Command::new(&path)
                    .args(["which", name])
                    .output()?;
                if !output.status.success() {
                    return Err("selected rustup toolchain is not installed; nothing was installed automatically".into());
                }
                return Ok(std::fs::canonicalize(
                    std::str::from_utf8(&output.stdout)?.trim(),
                )?);
            }
            return Ok(path);
        }
        Err(format!("installed {name} executable not found").into())
    }
    let configured = clippier::machete::load_verification_options(options)?;
    let mut verification = configured.clone().unwrap_or_default();
    if configured.is_none() {
        // A cold workspace build is not a two-minute candidate-removal probe,
        // and its duration scales with the workspace and machine load. Stop a
        // stalled build, not a slow one. Explicit project policy always wins.
        verification.timeout_ms = 24 * 60 * 60 * 1000;
        verification.idle_timeout_ms = Some(15 * 60 * 1000);
    }
    // Environment override for the isolation cache (e.g. CI or tests).
    if let Some(value) = std::env::var_os("CLIPPIER_MACHETE_CACHE") {
        verification.cache = match value.to_str() {
            Some("persistent") => clippier::machete::verify::WorkspaceCache::Persistent,
            Some("temporary") => clippier::machete::verify::WorkspaceCache::Temporary,
            _ => {
                return Err(
                    "CLIPPIER_MACHETE_CACHE must be \"persistent\" or \"temporary\"".into(),
                );
            }
        };
    }
    if verification.cargo_path.as_os_str().is_empty() {
        verification.cargo_path = tool("cargo")?;
    }
    if verification.rustc_path.as_os_str().is_empty() {
        verification.rustc_path = tool("rustc")?;
    }
    if verification.linker_path.is_none() {
        verification.linker_path = tool("cc").ok();
    }
    for (key, executable) in [
        ("CC", "cc"),
        ("CXX", "c++"),
        ("AR", "ar"),
        ("PKG_CONFIG", "pkg-config"),
        ("CMAKE", "cmake"),
        ("MAKE", "make"),
        ("PERL", "perl"),
        ("RANLIB", "ranlib"),
        ("BASH", "bash"),
        ("COREUTILS", "rm"),
        ("AWK", "awk"),
        ("SED", "sed"),
        ("PYTHON", "python3"),
        ("GIT", "git"),
        ("NODE", "node"),
        ("NPM", "npm"),
        ("PNPM", "pnpm"),
        ("BUN", "bun"),
    ] {
        if !verification.native_tools.contains_key(key)
            && let Ok(path) = tool(executable)
        {
            verification.native_tools.insert(key.into(), path);
        }
    }
    verification.allow_execution = true;
    let packages = Vec::new();
    let cache = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")));
    let cargo_cache_root = cache
        .filter(|path| path.is_dir())
        .map(std::fs::canonicalize)
        .transpose()?;
    Ok(clippier::machete::verify::WorkspaceCompilerOptions {
        verification,
        packages,
        cargo_cache_root,
    })
}

type AnalysisResult = Result<(MacheteReport, Option<clippier::machete::MachetePlan>), u8>;

fn prepare(cli: &MacheteCli, planning: bool) -> Result<AnalysisResult, BoxError> {
    let flags = &cli.flags;
    let mut options = flags.options();
    (|| -> Result<_, BoxError> {
        if let Some(path) = &flags.generated_evidence {
            options.generated = Some(serde_json::from_slice(&std::fs::read(path)?)?);
        }
        if flags.with_metadata {
            collect_metadata(&mut options)?;
        }
        if let Some(code) = run_special(cli, &options)? {
            return Ok(Err(code));
        }
        #[cfg(feature = "machete-verify")]
        if !flags.static_only && !planning && !matches!(cli.command, Some(Command::Audit)) {
            let compiler = default_compiler_policy(&options)?;
            let mut progress = PackageProgress::new(flags);
            let report = clippier::machete::analyze_machete_with_compiler_progress(
                &options,
                &compiler,
                &mut |event| progress.observe(&event),
            );
            progress.finish()?;
            return Ok(Ok((report?, None)));
        }
        #[cfg(feature = "machete-verify")]
        if flags.allow_execution {
            // Compiler observations supplement, never promote, global source findings.
            let mut policy = clippier::machete::load_verification_options(&options)?
                .ok_or("--allow-execution requires [machete.verification] in clippier.toml")?;
            policy.allow_execution = true;
            let analysis = analyze_machete(&options)?;
            let verification = clippier::machete::verify::verify_machete(&options, &policy)?;
            emit_extra(
                flags,
                "analysis",
                &serde_json::json!({
                    "report": analysis, "verification": verification,
                    "publication_authorized": false,
                    "note": "Finite compiler results do not resolve global uncertainty; apply remains blocked for incomplete reports."
                }),
            )?;
            let compiler_complete = verification.profiles.iter().all(|profile| {
                matches!(
                    profile.outcome,
                    clippier::machete::verify::VerificationOutcome::CandidateCompiled
                )
            });
            let code = if analysis.complete && compiler_complete {
                u8::from(matches!(cli.command, Some(Command::Check)) && has_unused(&analysis))
            } else {
                2
            };
            return Ok(Err(code));
        }
        let mut progress = PackageProgress::new(flags);
        let plan = clippier::machete::plan_machete_with_progress(&options, &mut |event| {
            progress.observe(&event);
        });
        progress.finish()?;
        let plan = plan?;
        let report = plan.report.clone();
        Ok(Ok((report, planning.then_some(plan))))
    })()
}

fn retain_report(flags: &Flags, report: &MacheteReport) {
    // Retention failures must not turn useful findings into a fatal error.
    let saved = match retained::save(flags, report) {
        Ok(path) => Some(path),
        Err(error) => {
            eprintln!("Warning: could not retain inspection report: {error}");
            None
        }
    };
    if let Some(path) = &saved {
        eprintln!("Saved report: {}", path.display());
        eprintln!(
            "Inspect: clippier machete inspect '{}' --view findings",
            path.display()
        );
        eprintln!(
            "Details: clippier machete inspect '{}' --view details",
            path.display()
        );
    }
}

pub fn run(cli: &MacheteCli) -> Result<u8, BoxError> {
    if let Some(Command::Inspect {
        report,
        view,
        package,
        dependency,
    }) = &cli.command
    {
        retained::inspect(
            report,
            *view,
            package.as_deref(),
            dependency.as_deref(),
            use_color(cli.flags.color),
        )?;
        return Ok(0);
    }
    #[cfg(feature = "machete-verify")]
    ctrlc::set_handler(clippier::machete::verify::cancel_compiler_commands)?;
    run_analysis_or_inspection(cli)
}

fn run_analysis_or_inspection(cli: &MacheteCli) -> Result<u8, BoxError> {
    let flags = &cli.flags;
    let (applying, planning) = validate_flags(cli)?;
    let (report, plan) = match prepare(cli, planning) {
        Ok(Ok(value)) => value,
        Ok(Err(code)) => return Ok(code),
        Err(error) => {
            emit(
                flags,
                &Envelope {
                    schema_version: 1,
                    outcome: "FAILED",
                    report: None,
                    changes: None,
                    diff: None,
                    error: Some(&error.to_string()),
                },
            )?;
            return Ok(2);
        }
    };
    let diff = plan
        .as_ref()
        .filter(|_| flags.diff)
        .map(|plan| exact_diff(&plan.changes));
    if applying && report.complete && plan.as_ref().is_some_and(|p| !p.changes.is_empty()) {
        let plan = plan.as_ref().expect("apply always constructs a plan");
        let accepted = confirm(flags, plan)?;
        if !accepted {
            emit(
                flags,
                &Envelope {
                    schema_version: 1,
                    outcome: "CANCELLED",
                    report: Some(&report),
                    changes: Some(&plan.changes),
                    diff: diff.as_deref(),
                    error: None,
                },
            )?;
            retain_report(flags, &report);
            return Ok(1);
        }
        match apply_machete_plan(plan) {
            Ok(applied) => {
                emit(
                    flags,
                    &Envelope {
                        schema_version: 1,
                        outcome: "APPLIED",
                        report: Some(&applied),
                        changes: Some(&plan.changes),
                        diff: diff.as_deref(),
                        error: None,
                    },
                )?;
                retain_report(flags, &applied);
                return Ok(0);
            }
            Err(error) => {
                emit(
                    flags,
                    &Envelope {
                        schema_version: 1,
                        outcome: "FAILED",
                        report: Some(&report),
                        changes: Some(&plan.changes),
                        diff: diff.as_deref(),
                        error: Some(&error.to_string()),
                    },
                )?;
                return Ok(2);
            }
        }
    }
    let outcome = report_outcome(&report, planning);
    emit(
        flags,
        &Envelope {
            schema_version: 1,
            outcome,
            report: Some(&report),
            changes: plan.as_ref().map(|plan| plan.changes.as_slice()),
            diff: diff.as_deref(),
            error: None,
        },
    )?;
    retain_report(flags, &report);
    #[cfg(feature = "machete-verify")]
    if clippier::machete::verify::compiler_cancellation_requested() {
        eprintln!("Cancelled: completed evidence retained in the saved report.");
        return Ok(130);
    }
    Ok(if report.complete || flags.allow_incomplete {
        u8::from(matches!(cli.command, Some(Command::Check)) && has_unused(&report))
    } else {
        2
    })
}

#[cfg(test)]
mod progress_tests {
    use super::PackageProgress;
    use bmux_tui::{geometry::Size, text::Span};

    fn progress(count: usize) -> PackageProgress {
        PackageProgress {
            enabled: false,
            color: true,
            marks: (0..count).map(|_| Span::raw(".")).collect(),
            discovered: Some(count),
            phase: None,
            error: None,
            rows: 0,
            logging: false,
            last_log: None,
        }
    }

    #[test]
    fn compiler_phase_hides_source_marks_and_keeps_phase_separate() {
        let mut p = progress(0);
        p.update(&clippier::machete::MacheteProgress::PackageAnalyzed {
            package: "fixture".into(),
            unused: 0,
            complete: true,
        })
        .unwrap();
        p.update(&clippier::machete::MacheteProgress::Compiler {
            phase: "check: running (1s) fixture compiled".into(),
        })
        .unwrap();
        let lines = p.lines(Size::new(120, 24));
        assert!(lines[0].plain_text().contains("Source analysis"));
        assert!(lines[1].plain_text().contains("Compiler: check: running"));
        assert_ne!(p.marks[0], Span::raw("."));
    }

    #[test]
    fn compiler_phase_keeps_target_visible_on_short_narrow_terminals() {
        let mut progress = progress(179);
        progress.phase = Some("check · 1m 20s elapsed · latest: fixture_target".into());
        let lines = progress.lines(Size::new(35, 3));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].plain_text().contains("fixture_target"));
        let zero = progress.lines(Size::new(0, 0));
        assert_eq!(zero.len(), 1);
    }

    #[test]
    fn progress_uses_available_width_and_reflows_for_new_dimensions() {
        let p = progress(300);
        for width in [20, 80, 160, 240] {
            let lines = p.lines(Size::new(width, 24));
            let usable = usize::from(width - 1);
            assert_eq!(lines[1].width(), usable);
            assert_eq!(lines.len(), 1 + 300_usize.div_ceil(usable));
            assert!(lines.iter().all(|line| line.width() <= usable));
        }
    }

    #[test]
    fn progress_stays_on_screen_even_on_tiny_terminals() {
        let p = progress(1000);
        for (width, height) in [(0, 0), (1, 1), (3, 3), (40, 6)] {
            let lines = p.lines(Size::new(width, height));
            assert!(lines.len() <= usize::from(height.saturating_sub(2).max(1)));
            assert!(
                lines
                    .iter()
                    .all(|line| line.width() <= usize::from(width.saturating_sub(1).max(1)))
            );
        }
    }

    #[test]
    fn cleanup_erases_only_owned_rows_and_is_idempotent() {
        let mut p = progress(300);
        p.rows = 3;
        let mut bytes = Vec::new();
        p.clear(&mut bytes).unwrap();
        assert_eq!(
            String::from_utf8(bytes.clone()).unwrap(),
            "\r\x1b[3A\x1b[2K\x1b[1B\r\x1b[2K\x1b[1B\r\x1b[2K\x1b[2A\r"
        );
        assert_eq!(p.rows, 0);
        p.clear(&mut bytes).unwrap();
        assert_eq!(
            bytes,
            b"\r\x1b[3A\x1b[2K\x1b[1B\r\x1b[2K\x1b[1B\r\x1b[2K\x1b[2A\r"
        );
        assert!(!bytes.windows(3).any(|w| w == b"[2J"));
    }
}
