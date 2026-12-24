//! Tool execution and result aggregation.

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;
#[cfg(feature = "format")]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(feature = "tools-tui")]
use std::io::Read;
#[cfg(feature = "tools-tui")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "tools-tui")]
use std::sync::{Arc, Mutex, OnceLock, mpsc};
#[cfg(feature = "tools-tui")]
use std::thread;

use rayon::prelude::*;

use crate::ColorMode;
use crate::tools::registry::{ToolError, ToolRegistry};
use crate::tools::scope::{EffectiveScope, ScopeMatcher};
#[cfg(feature = "tools-tui")]
use crate::tools::tui;
use crate::tools::types::{Tool, ToolKind};
use crate::tools::{
    FormatSelection, ToolAdapter, ToolPlan, default_extensions_for_tool, tool_catalog_entry,
};

/// Live tool execution events used by the TUI.
#[cfg(feature = "tools-tui")]
#[derive(Debug, Clone)]
pub enum ToolEvent {
    Started {
        tool_name: String,
        display_name: String,
    },
    StdoutLine {
        tool_name: String,
        line: String,
        overwrite: bool,
    },
    StderrLine {
        tool_name: String,
        line: String,
        overwrite: bool,
    },
    Finished {
        tool_name: String,
        success: bool,
    },
}

#[cfg(feature = "tools-tui")]
static POST_TUI_INTERRUPT_REQUESTED: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "tools-tui")]
static POST_TUI_INTERRUPT_ENABLED: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "tools-tui")]
static POST_TUI_INTERRUPT_HANDLER_INIT: OnceLock<()> = OnceLock::new();

/// Result of running a single tool
#[derive(Debug, Clone)]
pub struct ToolResult {
    /// Name of the tool
    pub tool_name: String,
    /// Display name of the tool
    pub display_name: String,
    /// Whether the tool succeeded (exit code 0)
    pub success: bool,
    /// Exit code from the tool
    pub exit_code: Option<i32>,
    /// Standard output from the tool
    pub stdout: String,
    /// Standard error from the tool
    pub stderr: String,
    /// How long the tool took to run
    pub duration: Duration,
}

impl ToolResult {
    /// Creates a new successful result
    #[must_use]
    pub const fn success(tool_name: String, display_name: String, duration: Duration) -> Self {
        Self {
            tool_name,
            display_name,
            success: true,
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            duration,
        }
    }

    /// Creates a new failed result
    #[must_use]
    pub const fn failure(
        tool_name: String,
        display_name: String,
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
        duration: Duration,
    ) -> Self {
        Self {
            tool_name,
            display_name,
            success: false,
            exit_code,
            stdout,
            stderr,
            duration,
        }
    }
}

/// Aggregated results from running multiple tools
#[derive(Debug, Clone)]
pub struct AggregatedResults {
    /// Tool output already committed by the inline presentation.
    pub output_presented: bool,
    /// Results from each tool
    pub results: Vec<ToolResult>,
    /// Total duration
    pub total_duration: Duration,
    /// Number of tools that succeeded
    pub success_count: usize,
    /// Number of tools that failed
    pub failure_count: usize,
    /// Number of files selected before per-tool extension filtering.
    pub selected_file_count: Option<usize>,
    /// Whether Git-aware selection fell back to all files.
    pub selection_fallback: bool,
    /// Effective execution mode by selected tool.
    pub execution_modes: BTreeMap<String, String>,
    /// Selection evidence by automatically planned tool.
    pub selection_evidence: BTreeMap<String, String>,
    /// Formatter ownership extensions by tool.
    pub formatter_ownership: BTreeMap<String, BTreeSet<String>>,
    /// Explicit formatter pipeline order by tool.
    pub format_order: BTreeMap<String, i32>,
    /// Number of planned files per selected tool.
    pub planned_file_counts: BTreeMap<String, usize>,
    /// Deterministic command-scoped inventory/planning diagnostics.
    pub inventory_diagnostics: crate::tools::InventoryDiagnostics,
    /// Effective automatic exclusion patterns.
    pub automatic_exclusions: Vec<String>,
    /// Relevant tools which were unavailable during automatic planning.
    pub unavailable_tools: Vec<String>,
    /// Formatter overlap decisions which still require user attention.
    pub overlap_warnings: Vec<String>,
}

impl AggregatedResults {
    /// Returns true if all tools succeeded
    #[must_use]
    pub const fn all_success(&self) -> bool {
        self.failure_count == 0
    }

    /// Returns the overall exit code (0 if all succeeded, 1 otherwise)
    #[must_use]
    pub const fn exit_code(&self) -> i32 {
        if self.failure_count == 0 { 0 } else { 1 }
    }
}

#[derive(Debug, Clone, Default)]
struct ResultPlanMetadata {
    execution_modes: BTreeMap<String, String>,
    selection_evidence: BTreeMap<String, String>,
    formatter_ownership: BTreeMap<String, BTreeSet<String>>,
    format_order: BTreeMap<String, i32>,
    planned_file_counts: BTreeMap<String, usize>,
    inventory_diagnostics: crate::tools::InventoryDiagnostics,
    automatic_exclusions: Vec<String>,
    unavailable_tools: Vec<String>,
    overlap_warnings: Vec<String>,
}

/// Runs tools and aggregates results
#[derive(Debug, Clone)]
pub struct ToolRunner<'a> {
    registry: &'a ToolRegistry,
    /// Working directory to run tools in
    working_dir: Option<&'a Path>,
    /// Explicit workspace/package scope for native dependency analysis.
    #[cfg(feature = "machete")]
    machete_options: Option<crate::machete::MacheteOptions>,
    /// Whether to stream output in real-time (only used in sequential mode)
    stream_output: bool,
    /// Whether to run tools in parallel
    parallel: bool,
    /// Color mode for child tool output
    color_mode: ColorMode,
    /// Global repository scope shared by file-oriented tools.
    scope: Option<ScopeMatcher>,
    /// Per-tool include and exclusion scopes.
    tool_scopes: BTreeMap<String, ScopeMatcher>,
    /// Resolved formatter file selection.
    format_selection: FormatSelection,
    /// Automatic formatter ownership by tool.
    formatter_ownership: Option<BTreeMap<String, BTreeSet<String>>>,
    /// Effective extensions resolved by planning for each selected tool.
    effective_extensions: BTreeMap<String, BTreeSet<String>>,
    /// Selection evidence by automatically planned tool.
    selection_evidence: BTreeMap<String, String>,
    /// Explicit formatter pipeline order by tool.
    format_order: BTreeMap<String, i32>,
    /// Actual repository-relative files planned per tool.
    planned_files: BTreeMap<String, BTreeSet<PathBuf>>,
    capability_files: BTreeMap<String, BTreeSet<PathBuf>>,
    native_selection: Option<super::discovery::NativeSelection>,
    execution_capability: Option<crate::tools::ToolCapability>,
    /// Deterministic command-scoped inventory/planning diagnostics.
    inventory_diagnostics: crate::tools::InventoryDiagnostics,
    /// Effective automatic exclusion patterns.
    automatic_exclusions: Vec<String>,
    /// Relevant tools unavailable during automatic planning.
    unavailable_tools: Vec<String>,
    /// Formatter overlap decisions emitted for the execution plan.
    overlap_warnings: Vec<String>,
    /// Whether Git-aware selection fell back to all files.
    selection_fallback: bool,
}

impl<'a> ToolRunner<'a> {
    /// Creates a new tool runner (parallel by default)
    #[must_use]
    pub fn new(registry: &'a ToolRegistry) -> Self {
        let scope_root = registry
            .config()
            .scope_base
            .as_deref()
            .unwrap_or_else(|| registry.working_dir());
        let effective_scope =
            EffectiveScope::resolve(scope_root, registry.config().effective_scope());
        let scope = if effective_scope.exclusions.is_empty() {
            None
        } else {
            effective_scope
                .matcher(scope_root)
                .map_err(|error| log::error!("failed to build runner scope: {error}"))
                .ok()
        };
        let tool_scopes = registry
            .config()
            .tools
            .iter()
            .filter(|(_, policy)| !policy.include.is_empty() || !policy.exclude.is_empty())
            .filter_map(|(name, policy)| {
                ScopeMatcher::with_patterns(scope_root, &policy.include, &policy.exclude)
                    .map(|matcher| (name.clone(), matcher))
                    .map_err(|error| {
                        log::error!("failed to build scope for tool '{name}': {error}");
                    })
                    .ok()
            })
            .collect();
        Self {
            registry,
            working_dir: None,
            #[cfg(feature = "machete")]
            machete_options: None,
            stream_output: true,
            parallel: true,
            color_mode: ColorMode::Auto,
            scope,
            tool_scopes,
            format_selection: FormatSelection::All,
            formatter_ownership: None,
            effective_extensions: BTreeMap::new(),
            selection_evidence: BTreeMap::new(),
            format_order: BTreeMap::new(),
            planned_files: BTreeMap::new(),
            capability_files: BTreeMap::new(),
            native_selection: None,
            execution_capability: None,
            inventory_diagnostics: crate::tools::InventoryDiagnostics::default(),
            automatic_exclusions: effective_scope.exclusions,
            unavailable_tools: Vec::new(),
            overlap_warnings: Vec::new(),
            selection_fallback: false,
        }
    }

    /// Sets the workspace manifest and package filters for native dependency analysis.
    /// The caller should select this tool only once per workspace scope.
    #[cfg(feature = "machete")]
    #[must_use]
    pub fn with_machete_options(mut self, options: crate::machete::MacheteOptions) -> Self {
        self.machete_options = Some(options);
        self
    }

    /// Sets the working directory for tool execution
    #[must_use]
    pub const fn with_working_dir(mut self, dir: &'a Path) -> Self {
        self.working_dir = Some(dir);
        self
    }

    /// Sets the resolved formatter file selection.
    #[must_use]
    pub fn with_format_selection(mut self, selection: FormatSelection) -> Self {
        self.format_selection = selection;
        self
    }

    /// Sets formatter ownership from an automatic tool plan.
    #[must_use]
    pub fn with_tool_plan(mut self, plan: &ToolPlan) -> Self {
        self.formatter_ownership = Some(
            plan.tools
                .iter()
                .map(|tool| (tool.name.clone(), tool.format_extensions.clone()))
                .collect(),
        );
        self.effective_extensions
            .clone_from(&plan.effective_extensions);
        self.selection_evidence = plan
            .tools
            .iter()
            .map(|tool| {
                (
                    tool.name.clone(),
                    format!("{:?}:{}", tool.evidence.kind, tool.evidence.path.display()),
                )
            })
            .collect();
        self.format_order = plan
            .tools
            .iter()
            .filter_map(|tool| tool.format_order.map(|order| (tool.name.clone(), order)))
            .collect();
        self.planned_files = plan
            .tools
            .iter()
            .map(|tool| (tool.name.clone(), tool.files.clone()))
            .collect();
        self.capability_files.clone_from(&plan.capability_files);
        self.native_selection.clone_from(&plan.native_selection);
        self.inventory_diagnostics = plan.diagnostics.clone();
        self.automatic_exclusions
            .clone_from(&plan.automatic_exclusions);
        self.unavailable_tools.clone_from(&plan.unavailable);
        self
    }

    /// Sets actual planned files independently of automatic selection metadata.
    #[must_use]
    pub fn with_planned_files(mut self, files: BTreeMap<String, BTreeSet<PathBuf>>) -> Self {
        self.planned_files = files;
        self
    }

    /// Sets overlap decisions for machine-readable execution reporting.
    #[must_use]
    pub fn with_overlap_warnings(mut self, warnings: Vec<String>) -> Self {
        self.overlap_warnings = warnings;
        self
    }

    /// Records that Git-aware formatting fell back to all-files selection.
    #[must_use]
    pub const fn with_selection_fallback(mut self, fallback: bool) -> Self {
        self.selection_fallback = fallback;
        self
    }

    /// Sets whether to stream output in real-time (only applies in sequential mode)
    #[must_use]
    pub const fn with_stream_output(mut self, stream: bool) -> Self {
        self.stream_output = stream;
        self
    }

    /// Sets whether to run tools in parallel (default: true)
    #[must_use]
    pub const fn with_parallel(mut self, parallel: bool) -> Self {
        self.parallel = parallel;
        self
    }

    /// Sets color mode for child tool execution
    #[must_use]
    pub const fn with_color_mode(mut self, color_mode: ColorMode) -> Self {
        self.color_mode = color_mode;
        self
    }

    const fn selected_file_count(&self) -> Option<usize> {
        match &self.format_selection {
            FormatSelection::Files(files) => Some(files.len()),
            FormatSelection::All | FormatSelection::NoRepository => None,
        }
    }

    fn result_metadata(&self, tools: &[&Tool]) -> ResultPlanMetadata {
        let execution_modes = tools
            .iter()
            .filter_map(|tool| {
                self.registry
                    .execution_mode(&tool.name)
                    .map(|mode| (tool.name.clone(), mode))
            })
            .collect();
        ResultPlanMetadata {
            execution_modes,
            selection_evidence: self.selection_evidence.clone(),
            formatter_ownership: self.formatter_ownership.clone().unwrap_or_default(),
            format_order: self.format_order.clone(),
            planned_file_counts: self
                .planned_files
                .iter()
                .map(|(name, files)| (name.clone(), files.len()))
                .collect(),
            inventory_diagnostics: self.inventory_diagnostics.clone(),
            automatic_exclusions: self.automatic_exclusions.clone(),
            unavailable_tools: self.unavailable_tools.clone(),
            overlap_warnings: self.overlap_warnings.clone(),
        }
    }

    fn aggregate_results(
        &self,
        tools: &[&Tool],
        results: Vec<ToolResult>,
        total_duration: Duration,
    ) -> AggregatedResults {
        let success_count = results.iter().filter(|result| result.success).count();
        let failure_count = results.len() - success_count;
        let metadata = self.result_metadata(tools);
        AggregatedResults {
            output_presented: false,
            results,
            total_duration,
            success_count,
            failure_count,
            selected_file_count: self.selected_file_count(),
            selection_fallback: self.selection_fallback,
            execution_modes: metadata.execution_modes,
            selection_evidence: metadata.selection_evidence,
            formatter_ownership: metadata.formatter_ownership,
            format_order: metadata.format_order,
            planned_file_counts: metadata.planned_file_counts,
            inventory_diagnostics: metadata.inventory_diagnostics,
            automatic_exclusions: metadata.automatic_exclusions,
            unavailable_tools: metadata.unavailable_tools,
            overlap_warnings: metadata.overlap_warnings,
        }
    }

    fn empty_results(&self) -> AggregatedResults {
        self.aggregate_results(&[], Vec::new(), Duration::ZERO)
    }

    fn working_dir_path(&self) -> PathBuf {
        self.working_dir.map_or_else(
            || self.registry.working_dir().to_path_buf(),
            Path::to_path_buf,
        )
    }

    /// Produces successful empty results for an automatic plan with no installed
    /// selected tools.
    #[must_use]
    pub fn automatic_noop_results(&self) -> AggregatedResults {
        self.empty_results()
    }

    /// Returns the scoped file arguments that would be passed to a tool.
    #[must_use]
    pub fn scoped_files_for(&self, tool: &Tool) -> Option<Vec<String>> {
        self.scoped_file_args(tool)
    }

    fn scoped_file_args(&self, tool: &Tool) -> Option<Vec<String>> {
        if let Some(planned) = self.planned_files.get(&tool.name) {
            let working_dir = self.working_dir_path();
            let tool_scope = self.tool_scopes.get(&tool.name);
            return Some(
                planned
                    .iter()
                    .filter(|path| match &self.format_selection {
                        FormatSelection::Files(selected) => selected.contains(*path),
                        FormatSelection::All | FormatSelection::NoRepository => true,
                    })
                    .filter(|path| {
                        let absolute = working_dir.join(path);
                        self.scope
                            .as_ref()
                            .is_none_or(|scope| !scope.is_excluded(&absolute))
                            && tool_scope.is_none_or(|scope| !scope.is_excluded(&absolute))
                    })
                    .map(|path| path.to_string_lossy().to_string())
                    .collect(),
            );
        }
        if matches!(tool.kind, ToolKind::Cargo)
            && !matches!(
                tool_catalog_entry(&tool.name).map(|entry| entry.adapter()),
                Some(ToolAdapter::ClippierMarkdown | ToolAdapter::Rustfmt)
            )
        {
            return None;
        }
        let mut extensions = self
            .effective_extensions
            .get(&tool.name)
            .cloned()
            .or_else(|| {
                self.formatter_ownership
                    .as_ref()
                    .and_then(|ownership| ownership.get(&tool.name))
                    .cloned()
            })
            .unwrap_or_default();
        for capability in &tool.capabilities {
            if *capability == crate::tools::ToolCapability::Format
                && self.formatter_ownership.is_some()
            {
                continue;
            }
            extensions.extend(default_extensions_for_tool(&tool.name, *capability));
        }
        if extensions.is_empty() {
            return None;
        }
        let working_dir = self.working_dir_path();
        let tool_scope = self.tool_scopes.get(&tool.name);
        let is_excluded = |path: &Path| {
            self.scope
                .as_ref()
                .is_some_and(|scope| scope.is_excluded(path))
                || tool_scope.is_some_and(|scope| scope.is_excluded(path))
        };
        let paths = match &self.format_selection {
            FormatSelection::Files(files) => files
                .iter()
                .filter(|path| {
                    extensions
                        .iter()
                        .any(|key| crate::tools::catalog::matches_format(path, key))
                })
                .filter(|path| !is_excluded(&working_dir.join(path)))
                .map(|path| path.to_string_lossy().to_string())
                .collect(),
            FormatSelection::All | FormatSelection::NoRepository => {
                let default_scope;
                let collection_scope = if let Some(tool_scope) = tool_scope {
                    tool_scope
                } else if let Some(scope) = self.scope.as_ref() {
                    scope
                } else {
                    default_scope = ScopeMatcher::new(&working_dir, &[]).ok()?;
                    &default_scope
                };
                collection_scope
                    .collect_files(std::slice::from_ref(&working_dir), &extensions)
                    .into_iter()
                    .filter(|path| !is_excluded(path))
                    .filter_map(|path| {
                        path.strip_prefix(&working_dir)
                            .ok()
                            .map(|relative| relative.to_string_lossy().to_string())
                    })
                    .collect()
            }
        };
        Some(paths)
    }

    fn replace_default_path_args(tool: &Tool, args: &mut Vec<String>, files: &[String]) {
        if files.is_empty()
            || !tool_catalog_entry(&tool.name)
                .is_some_and(|entry| entry.uses_scoped_file_arguments())
        {
            return;
        }

        let entry = tool_catalog_entry(&tool.name).expect("catalog scoped tool");
        Self::append_file_arguments(entry.file_arguments, args, files);
    }

    fn append_file_arguments(
        policy: crate::tools::catalog::FileArguments,
        args: &mut Vec<String>,
        files: &[String],
    ) {
        use crate::tools::catalog::FileArguments;
        match policy {
            FileArguments::None => {}
            FileArguments::Positional { replace } => {
                args.retain(|arg| !replace.contains(&arg.as_str()));
                args.extend(files.iter().cloned());
            }
            FileArguments::List(flag) => {
                args.push(flag.to_owned());
                args.extend(files.iter().cloned());
            }
            FileArguments::Repeated(flag) => {
                for file in files {
                    args.extend([flag.to_owned(), file.clone()]);
                }
            }
        }
    }

    /// Captures both pipes concurrently and always reaps a cancelled child.
    fn capture_process(
        command: &mut Command,
        cancelled: &dyn Fn() -> bool,
    ) -> std::io::Result<std::process::Output> {
        Self::execute_process(command, cancelled, &|_, _| {})
    }

    fn execute_process(
        command: &mut Command,
        cancelled: &dyn Fn() -> bool,
        output: &(dyn Fn(bool, &[u8]) + Sync),
    ) -> std::io::Result<std::process::Output> {
        Self::execute_process_with_readers(
            command,
            cancelled,
            |pipe| Self::drain_process_pipe(pipe, false, output),
            |pipe| Self::drain_process_pipe(pipe, true, output),
        )
    }

    fn execute_process_with_readers(
        command: &mut Command,
        cancelled: &dyn Fn() -> bool,
        stdout_reader: impl FnOnce(std::process::ChildStdout) -> std::io::Result<Vec<u8>> + Send,
        stderr_reader: impl FnOnce(std::process::ChildStderr) -> std::io::Result<Vec<u8>> + Send,
    ) -> std::io::Result<std::process::Output> {
        if cancelled() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "Execution cancelled",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        std::thread::scope(|scope| {
            let stdout = child.stdout.take().expect("piped stdout");
            let stderr = child.stderr.take().expect("piped stderr");
            let mut out = Some(scope.spawn(move || stdout_reader(stdout)));
            let mut err = Some(scope.spawn(move || stderr_reader(stderr)));
            let mut stdout = None;
            let mut stderr = None;
            let mut reader_error = None;
            let mut exited = None;
            let status = loop {
                for (handle, captured, label) in [
                    (&mut out, &mut stdout, "stdout"),
                    (&mut err, &mut stderr, "stderr"),
                ] {
                    if handle
                        .as_ref()
                        .is_some_and(std::thread::ScopedJoinHandle::is_finished)
                    {
                        match handle.take().expect("finished reader").join() {
                            Ok(Ok(bytes)) => *captured = Some(bytes),
                            Ok(Err(error)) => {
                                reader_error.get_or_insert(error);
                            }
                            Err(_) => {
                                reader_error.get_or_insert_with(|| {
                                    std::io::Error::other(format!("{label} reader panicked"))
                                });
                            }
                        }
                    }
                }
                if let Some(error) = reader_error.take() {
                    Self::terminate_process_tree(&mut child);
                    break Err(error);
                }
                if cancelled() {
                    Self::terminate_process_tree(&mut child);
                    break Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "Execution cancelled",
                    ));
                }
                if let Some(status) = exited {
                    if out.is_none() && err.is_none() {
                        break Ok(status);
                    }
                    std::thread::sleep(Duration::from_millis(25));
                    continue;
                }
                match child.try_wait() {
                    Ok(Some(status)) => exited = Some(status),
                    Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                    Err(error) => {
                        Self::terminate_process_tree(&mut child);
                        break Err(error);
                    }
                }
            };
            // Join both readers even on failure; do not let a second panic escape scope.
            for handle in [out, err].into_iter().flatten() {
                let _ = handle.join();
            }
            Ok(std::process::Output {
                status: status?,
                stdout: stdout.expect("successful stdout reader"),
                stderr: stderr.expect("successful stderr reader"),
            })
        })
    }

    fn terminate_process_tree(child: &mut std::process::Child) {
        // Use OS utilities without a shell; the ID is generated by spawn, never input.
        #[cfg(unix)]
        // Resolve the utility through PATH: Unix systems such as NixOS do not
        // necessarily provide /bin/kill. No shell interprets the generated ID.
        let result = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        #[cfg(windows)]
        let result = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        #[cfg(any(unix, windows))]
        if !result.is_ok_and(|status| status.success()) {
            log::warn!("Could not terminate the entire tool process tree; killing direct child");
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn drain_process_pipe(
        mut pipe: impl std::io::Read,
        stderr: bool,
        output: &(dyn Fn(bool, &[u8]) + Sync),
    ) -> std::io::Result<Vec<u8>> {
        let mut data = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let count = match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            output(stderr, &chunk[..count]);
            data.extend_from_slice(&chunk[..count]);
        }
        Ok(data)
    }

    fn directory_groups(files: &[String], filename_filter: &str) -> BTreeMap<PathBuf, Vec<String>> {
        let mut modules = BTreeMap::<PathBuf, Vec<String>>::new();
        for file in files {
            let path = Path::new(file);
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                modules
                    .entry(path.parent().unwrap_or_else(|| Path::new("")).to_path_buf())
                    .or_default()
                    .push(format!("{filename_filter}{name}"));
            }
        }
        modules
    }

    fn run_directory_scoped(
        &self,
        tool: &Tool,
        filename_filter: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> ToolResult {
        use std::fmt::Write as _;
        let start = Instant::now();
        let files = self.scoped_file_args(tool).unwrap_or_default();
        let mut stdout = String::new();
        let mut stderr = String::new();
        let mut success = true;
        let mut exit_code = Some(0);
        let entry = tool_catalog_entry(&tool.name).expect("catalog directory-scoped tool");
        for (directory, filters) in Self::directory_groups(&files, filename_filter) {
            if cancelled() {
                success = false;
                exit_code = None;
                stderr.push_str("Execution cancelled\n");
                break;
            }
            let mut command = Command::new(
                tool.detected_path
                    .as_deref()
                    .unwrap_or_else(|| Path::new(&tool.binary)),
            );
            command.current_dir(self.working_dir_path().join(&directory));
            let mut args = tool.check_args.clone();
            Self::append_file_arguments(entry.file_arguments, &mut args, &filters);
            command.args(args);
            match Self::capture_process(&mut command, cancelled) {
                Ok(output) => {
                    let _ = write!(
                        stdout,
                        "Module: {}\n{}",
                        directory.display(),
                        String::from_utf8_lossy(&output.stdout)
                    );
                    stderr.push_str(&String::from_utf8_lossy(&output.stderr));
                    if !output.status.success() {
                        success = false;
                        exit_code = output.status.code();
                    }
                }
                Err(error) => {
                    success = false;
                    exit_code = None;
                    let _ = writeln!(stderr, "Module {}: {error}", directory.display());
                }
            }
        }
        ToolResult {
            tool_name: tool.name.clone(),
            display_name: tool.display_name.clone(),
            success,
            exit_code,
            stdout,
            stderr,
            duration: start.elapsed(),
        }
    }

    fn command_succeeded(tool: &Tool, check_mode: bool, status_ok: bool, stdout: &str) -> bool {
        status_ok
            && !(check_mode
                && tool_catalog_entry(&tool.name).is_some_and(|entry| entry.check_uses_stdout())
                && !stdout.trim().is_empty())
    }

    fn should_use_color_auto() -> bool {
        std::io::stdout().is_terminal() || std::io::stderr().is_terminal()
    }

    const fn effective_color_mode_for_terminals(
        requested: ColorMode,
        stdout_is_terminal: bool,
        stderr_is_terminal: bool,
    ) -> ColorMode {
        match requested {
            ColorMode::Auto => {
                if stdout_is_terminal || stderr_is_terminal {
                    ColorMode::Always
                } else {
                    ColorMode::Never
                }
            }
            ColorMode::Always => ColorMode::Always,
            ColorMode::Never => ColorMode::Never,
        }
    }

    fn effective_color_mode(&self) -> ColorMode {
        Self::effective_color_mode_for_terminals(
            self.color_mode,
            std::io::stdout().is_terminal(),
            std::io::stderr().is_terminal(),
        )
    }

    fn apply_color_env(command: &mut Command, mode: ColorMode) {
        match mode {
            ColorMode::Always => {
                command.env("CLICOLOR_FORCE", "1");
                command.env("FORCE_COLOR", "1");
                command.env("CARGO_TERM_COLOR", "always");
                command.env("PY_COLORS", "1");
                command.env_remove("NO_COLOR");
                command.env_remove("CLICOLOR");
            }
            ColorMode::Never => {
                command.env("NO_COLOR", "1");
                command.env("CLICOLOR", "0");
                command.env("CARGO_TERM_COLOR", "never");
                command.env_remove("CLICOLOR_FORCE");
                command.env_remove("FORCE_COLOR");
                command.env_remove("PY_COLORS");
            }
            ColorMode::Auto => {
                if Self::should_use_color_auto() {
                    Self::apply_color_env(command, ColorMode::Always);
                } else {
                    Self::apply_color_env(command, ColorMode::Never);
                }
            }
        }
    }

    /// Runs all available formatters
    ///
    /// # Errors
    ///
    /// Returns an error if no formatters are available.
    pub fn run_formatters(&self, paths: &[&str]) -> Result<AggregatedResults, ToolError> {
        let formatters = self.registry.formatters();
        if formatters.is_empty() {
            return Err(ToolError::NoToolsAvailable);
        }

        Ok(self
            .prepare_execution_for(&formatters, crate::tools::ToolCapability::Format)?
            .run_tools(&formatters, paths, false))
    }

    /// Runs all available linters/checkers
    ///
    /// # Errors
    ///
    /// Returns an error if no linters are available.
    pub fn run_linters(&self, paths: &[&str]) -> Result<AggregatedResults, ToolError> {
        let linters = self.registry.linters();
        if linters.is_empty() {
            return Err(ToolError::NoToolsAvailable);
        }

        Ok(self
            .prepare_execution_for(&linters, crate::tools::ToolCapability::Lint)?
            .run_tools(&linters, paths, true))
    }

    /// Runs format check (--check mode) for all formatters
    ///
    /// # Errors
    ///
    /// Returns an error if no formatters are available.
    pub fn run_format_check(&self, paths: &[&str]) -> Result<AggregatedResults, ToolError> {
        let formatters = self.registry.formatters();
        if formatters.is_empty() {
            return Err(ToolError::NoToolsAvailable);
        }

        Ok(self
            .prepare_execution_for(&formatters, crate::tools::ToolCapability::Format)?
            .run_tools(&formatters, paths, true))
    }

    #[cfg(test)]
    fn prepare_execution(&self, tools: &[&Tool]) -> Result<Self, ToolError> {
        self.prepare_execution_for(tools, crate::tools::ToolCapability::Format)
    }

    #[allow(clippy::too_many_lines)]
    fn prepare_execution_for(
        &self,
        tools: &[&Tool],
        capability: crate::tools::ToolCapability,
    ) -> Result<Self, ToolError> {
        if tools.iter().any(|tool| {
            super::tool_catalog_entry(&tool.name)
                .is_some_and(super::discovery::native_file_consumer)
                && !self.planned_files.contains_key(&tool.name)
        }) {
            let names = tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect::<Vec<_>>();
            let capabilities = if capability == crate::tools::ToolCapability::Lint {
                vec![crate::tools::ToolCapability::Format, capability]
            } else {
                vec![capability]
            };
            let mut inventory = super::RepositoryDiscovery::explicit_inventory(
                self.registry,
                &capabilities,
                &names,
            )
            .map_err(|error| {
                ToolError::DetectionFailed("native scope".into(), error.to_string())
            })?;
            let plan = super::RepositoryDiscovery::explicit_plan(
                self.registry,
                &capabilities,
                &names,
                &mut inventory,
            )
            .map_err(|error| {
                ToolError::DetectionFailed("native scope".into(), error.to_string())
            })?;
            return self
                .clone()
                .with_tool_plan(&plan)
                .prepare_execution_for(tools, capability);
        }
        let mut prepared = self.clone();
        prepared.execution_capability = Some(capability);
        let native = self
            .native_selection
            .clone()
            .map_or_else(
                || {
                    super::discovery::NativeSelection::resolve(
                        self.registry,
                        &[capability],
                        &tools
                            .iter()
                            .map(|tool| tool.name.clone())
                            .collect::<Vec<_>>(),
                    )
                },
                Ok,
            )
            .map_err(|error| {
                ToolError::DetectionFailed("native scope".into(), error.to_string())
            })?;
        let mut candidates = BTreeSet::new();
        for tool in tools {
            let capability = if tool.capabilities.contains(&capability) {
                capability
            } else {
                crate::tools::ToolCapability::Format
            };
            if let Some(files) = self.scoped_file_args(tool) {
                let files = files
                    .into_iter()
                    .map(PathBuf::from)
                    .collect::<BTreeSet<_>>();
                let files = self
                    .capability_files
                    .get(&super::discovery::native_key(&tool.name, capability))
                    .map_or_else(
                        || files.clone(),
                        |eligible| eligible.intersection(&files).cloned().collect(),
                    );
                let files = native
                    .filter(&tool.name, capability, &files)
                    .map_err(|error| {
                        ToolError::DetectionFailed("native scope".into(), error.to_string())
                    })?;
                candidates.extend(files.iter().cloned());
                prepared.planned_files.insert(tool.name.clone(), files);
            }
        }
        native
            .record(&mut prepared.inventory_diagnostics)
            .map_err(|error| {
                ToolError::DetectionFailed("native scope".into(), error.to_string())
            })?;
        prepared.native_selection = Some(native);
        if !self.registry.config().scope.exclude_binary {
            prepared.validate_native_batches(tools, capability)?;
            return Ok(prepared);
        }
        let start = Instant::now();
        let mut excluded = BTreeSet::new();
        for path in candidates {
            let (binary, bytes) = super::discovery::file_is_binary(
                &self.working_dir_path().join(&path),
            )
            .map_err(|error| {
                ToolError::DetectionFailed(
                    "binary classification".into(),
                    format!("{}: {error}", path.display()),
                )
            })?;
            prepared.inventory_diagnostics.binary_files_probed += 1;
            prepared.inventory_diagnostics.binary_bytes_read += bytes;
            if binary {
                excluded.insert(path);
            }
        }
        prepared.inventory_diagnostics.binary_files_excluded = excluded.len();
        prepared.inventory_diagnostics.binary_probe_micros = start.elapsed().as_micros();
        for files in prepared.planned_files.values_mut() {
            files.retain(|path| !excluded.contains(path));
        }
        prepared.validate_native_batches(tools, capability)?;
        Ok(prepared)
    }

    fn validate_native_batches(
        &self,
        tools: &[&Tool],
        capability: crate::tools::ToolCapability,
    ) -> Result<(), ToolError> {
        let Some(native) = &self.native_selection else {
            return Ok(());
        };
        for tool in tools {
            let capability = if tool.capabilities.contains(&capability) {
                capability
            } else {
                crate::tools::ToolCapability::Format
            };
            if let Some(files) = self.planned_files.get(&tool.name) {
                native
                    .validate_files(
                        &tool.name,
                        capability,
                        &files.iter().cloned().collect::<Vec<_>>(),
                    )
                    .map_err(|error| {
                        ToolError::DetectionFailed("native scope".into(), error.to_string())
                    })?;
            }
        }
        native
            .validate()
            .map_err(|error| ToolError::DetectionFailed("native scope".into(), error.to_string()))
    }

    fn prepare_specific(&self, tools: &[&Tool], check_mode: bool) -> Result<Self, ToolError> {
        let capability = if check_mode
            && self
                .capability_files
                .keys()
                .any(|key| key.ends_with(":lint"))
        {
            crate::tools::ToolCapability::Lint
        } else {
            crate::tools::ToolCapability::Format
        };
        self.prepare_execution_for(tools, capability)
    }

    /// Runs specific tools by name
    ///
    /// # Errors
    ///
    /// Returns an error if no matching tools are found.
    pub fn run_specific(
        &self,
        tool_names: &[&str],
        paths: &[&str],
        check_mode: bool,
    ) -> Result<AggregatedResults, ToolError> {
        let tools: Vec<&Tool> = tool_names
            .iter()
            .filter_map(|name| self.registry.get(name))
            .collect();

        if tools.is_empty() {
            return Err(ToolError::NoToolsAvailable);
        }

        Ok(self
            .prepare_specific(&tools, check_mode)?
            .run_tools(&tools, paths, check_mode))
    }

    /// Runs specific tools by name and renders live pane output in a TUI.
    ///
    /// # Errors
    ///
    /// Returns an error if no matching tools are found.
    pub fn run_specific_with_tui(
        &self,
        tool_names: &[&str],
        paths: &[&str],
        check_mode: bool,
    ) -> Result<AggregatedResults, ToolError> {
        let tools: Vec<&Tool> = tool_names
            .iter()
            .filter_map(|name| self.registry.get(name))
            .collect();

        if tools.is_empty() {
            return Err(ToolError::NoToolsAvailable);
        }

        #[cfg(feature = "tools-tui")]
        {
            Ok(self
                .prepare_specific(&tools, check_mode)?
                .run_tools_with_tui(&tools, paths, check_mode))
        }

        #[cfg(not(feature = "tools-tui"))]
        {
            Ok(self
                .prepare_specific(&tools, check_mode)?
                .run_tools(&tools, paths, check_mode))
        }
    }

    /// Runs a collection of tools and aggregates results
    fn run_tools(&self, tools: &[&Tool], _paths: &[&str], check_mode: bool) -> AggregatedResults {
        if matches!(&self.format_selection, FormatSelection::Files(files) if files.is_empty()) {
            return self.empty_results();
        }
        let start_time = Instant::now();

        let results: Vec<ToolResult> = if self.parallel {
            // Run tools in parallel with buffered output
            tools
                .par_iter()
                .map(|tool| self.run_single_tool_buffered(tool, check_mode))
                .collect()
        } else {
            // Run tools sequentially (can stream output)
            tools
                .iter()
                .map(|tool| self.run_single_tool(tool, check_mode))
                .collect()
        };

        self.aggregate_results(tools, results, start_time.elapsed())
    }

    #[cfg(feature = "tools-tui")]
    fn tui_tool_metadata(&self, tools: &[&Tool]) -> Vec<(String, String)> {
        tools
            .iter()
            .filter(|tool| {
                // Reuse known assignments/selection without introducing a repository scan
                // for presentation. Native tools with unknown counts remain visible.
                let known = self.planned_files.contains_key(&tool.name)
                    || matches!(self.format_selection, FormatSelection::Files(_));
                !known
                    || self
                        .scoped_file_args(tool)
                        .is_none_or(|files| !files.is_empty())
            })
            .map(|tool| (tool.name.clone(), tool.display_name.clone()))
            .collect()
    }

    #[cfg(feature = "tools-tui")]
    fn run_tools_with_tui(
        &self,
        tools: &[&Tool],
        _paths: &[&str],
        check_mode: bool,
    ) -> AggregatedResults {
        if matches!(&self.format_selection, FormatSelection::Files(files) if files.is_empty()) {
            return self.empty_results();
        }
        let start_time = Instant::now();
        let (tx, rx) = mpsc::channel::<ToolEvent>();
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let tool_meta = self.tui_tool_metadata(tools);

        let results: Vec<ToolResult> = thread::scope(|scope| {
            let mut handles = Vec::new();
            for tool in tools {
                let tx = tx.clone();
                let cancel = Arc::clone(&cancel_requested);
                handles.push(scope.spawn(move || {
                    self.run_single_tool_with_events(tool, check_mode, &tx, &cancel)
                }));
            }
            drop(tx);

            let tui_exit = match if tool_meta.is_empty() {
                Ok(tui::TuiExit::Completed)
            } else if self.registry.config().tui_fullscreen {
                tui::run_live_tui(&tool_meta, rx, start_time)
            } else {
                tui::run_inline_tui(&tool_meta, rx)
            } {
                Ok(exit) => exit,
                Err(e) => {
                    log::warn!("failed to start tool TUI, continuing without live panes: {e}");
                    tui::TuiExit::Completed
                }
            };

            if tui_exit == tui::TuiExit::UserClosed {
                if let Err(e) = Self::install_post_tui_interrupt_handler() {
                    log::warn!("failed to install Ctrl-C handler for post-TUI mode: {e}");
                }
                POST_TUI_INTERRUPT_REQUESTED.store(false, Ordering::SeqCst);
                POST_TUI_INTERRUPT_ENABLED.store(true, Ordering::SeqCst);
            } else {
                POST_TUI_INTERRUPT_ENABLED.store(false, Ordering::SeqCst);
            }

            let results = Self::wait_for_tool_threads(handles, &cancel_requested, tui_exit);
            POST_TUI_INTERRUPT_ENABLED.store(false, Ordering::SeqCst);
            results
        });

        let mut aggregated = self.aggregate_results(tools, results, start_time.elapsed());
        if !self.registry.config().tui_fullscreen && !tool_meta.is_empty() {
            match tui::write_inline_results(
                &mut std::io::stdout().lock(),
                &tool_meta,
                &aggregated.results,
                self.effective_color_mode() == ColorMode::Always,
            ) {
                Ok(()) => aggregated.output_presented = true,
                Err(error) => log::warn!("failed to present final tool output: {error}"),
            }
        }
        aggregated
    }

    #[cfg(feature = "tools-tui")]
    fn install_post_tui_interrupt_handler() -> Result<(), ctrlc::Error> {
        if POST_TUI_INTERRUPT_HANDLER_INIT.get().is_some() {
            return Ok(());
        }

        ctrlc::set_handler(|| {
            if POST_TUI_INTERRUPT_ENABLED.load(Ordering::SeqCst) {
                POST_TUI_INTERRUPT_REQUESTED.store(true, Ordering::SeqCst);
            }
        })?;

        let _ = POST_TUI_INTERRUPT_HANDLER_INIT.set(());
        Ok(())
    }

    #[cfg(feature = "tools-tui")]
    fn wait_for_tool_threads(
        mut handles: Vec<std::thread::ScopedJoinHandle<'_, ToolResult>>,
        cancel_requested: &Arc<AtomicBool>,
        tui_exit: tui::TuiExit,
    ) -> Vec<ToolResult> {
        let mut results = Vec::with_capacity(handles.len());

        while !handles.is_empty() {
            if tui_exit == tui::TuiExit::UserClosed
                && POST_TUI_INTERRUPT_REQUESTED.load(Ordering::SeqCst)
            {
                cancel_requested.store(true, Ordering::SeqCst);
            }

            let mut index = 0_usize;
            while index < handles.len() {
                if handles[index].is_finished() {
                    let handle = handles.swap_remove(index);
                    results.push(handle.join().unwrap_or_else(|_panic| {
                        ToolResult::failure(
                            "unknown".to_string(),
                            "unknown".to_string(),
                            None,
                            String::new(),
                            "Tool execution thread panicked".to_string(),
                            Duration::ZERO,
                        )
                    }));
                } else {
                    index += 1;
                }
            }

            if !handles.is_empty() {
                thread::sleep(Duration::from_millis(50));
            }
        }

        if tui_exit == tui::TuiExit::UserClosed
            && POST_TUI_INTERRUPT_REQUESTED.load(Ordering::SeqCst)
        {
            std::process::exit(130);
        }

        results
    }

    fn build_command_parts(
        &self,
        tool: &Tool,
        check_mode: bool,
        working_dir: Option<&Path>,
    ) -> Option<(String, Vec<String>, Vec<String>)> {
        // Formatter verification must not turn into a different native operation.
        // Ruff's catalog check_args are lint-only (`check`), whereas formatter
        // verification is `format --check`, with formatter-specific selectors.
        let format_check_args;
        let args = if check_mode
            && tool.name == "ruff"
            && self.execution_capability == Some(crate::tools::ToolCapability::Format)
        {
            format_check_args = {
                let mut args = tool.format_args.clone();
                if !args.iter().any(|arg| arg == "--check") {
                    args.push("--check".into());
                }
                args
            };
            &format_check_args
        } else if check_mode {
            &tool.check_args
        } else {
            &tool.format_args
        };

        if args.is_empty() {
            return None;
        }

        let (mut parts, args_start_index) = match &tool.kind {
            ToolKind::BuiltinMachete => return None,
            #[cfg(feature = "md")]
            ToolKind::BuiltinMarkdown => return None,
            ToolKind::Cargo => (("cargo".to_string(), args.clone()), 0),
            ToolKind::Binary => {
                let binary = tool
                    .detected_path
                    .as_ref()
                    .map_or_else(|| tool.binary.clone(), |p| p.display().to_string());
                ((binary, args.clone()), 0)
            }
            ToolKind::Runner {
                runner,
                runner_args,
            } => {
                let mut all_args = runner_args.clone();
                all_args.push(tool.binary.clone());
                all_args.extend(args.clone());
                ((runner.clone(), all_args), runner_args.len() + 1)
            }
        };

        if let Some(files) = self.scoped_file_args(tool) {
            if files.is_empty() {
                return None;
            }
            Self::replace_default_path_args(tool, &mut parts.1, &files);
        }
        Self::append_prettier_ignore_path_arg(tool, &mut parts.1, working_dir, args_start_index);
        let warnings =
            Self::append_mdformat_extension_args(tool, &mut parts.1, working_dir, args_start_index);

        Some((parts.0, parts.1, warnings))
    }

    #[cfg(feature = "format")]
    fn find_file_in_ancestors(base_dir: &Path, names: &[&str]) -> Option<PathBuf> {
        let mut current = Some(base_dir);
        while let Some(dir) = current {
            for name in names {
                let candidate = dir.join(name);
                if candidate.exists() {
                    return Some(candidate);
                }
            }
            current = dir.parent();
        }
        None
    }

    fn mdformat_runtime_label(tool: &Tool) -> String {
        match &tool.kind {
            ToolKind::Binary => tool
                .detected_path
                .as_ref()
                .map_or_else(|| tool.binary.clone(), |path| path.display().to_string()),
            ToolKind::Runner {
                runner,
                runner_args,
            } => {
                let mut parts = vec![runner.clone()];
                parts.extend(runner_args.clone());
                parts.push(tool.binary.clone());
                parts.join(" ")
            }
            #[cfg(feature = "md")]
            ToolKind::BuiltinMarkdown => "builtin".to_string(),
            ToolKind::BuiltinMachete => "builtin".to_string(),
            ToolKind::Cargo => "cargo".to_string(),
        }
    }

    fn append_mdformat_extension_args(
        tool: &Tool,
        args: &mut Vec<String>,
        _working_dir: Option<&Path>,
        args_start_index: usize,
    ) -> Vec<String> {
        if tool_catalog_entry(&tool.name).map(|entry| entry.adapter())
            != Some(ToolAdapter::Mdformat)
        {
            return Vec::new();
        }

        let insert_index = args
            .iter()
            .enumerate()
            .skip(args_start_index)
            .find_map(|(index, arg)| {
                if arg.starts_with('-') {
                    None
                } else {
                    Some(index)
                }
            })
            .unwrap_or(args.len());

        let requested_extensions = &tool.native_requested_extensions;
        if requested_extensions.is_empty() {
            return Vec::new();
        }

        let mut extension_args = Vec::new();
        let mut missing_extensions = Vec::new();
        for extension in requested_extensions {
            if tool.native_supported_extensions.contains(extension) {
                extension_args.push("--extensions".to_string());
                extension_args.push(extension.clone());
            } else {
                missing_extensions.push(extension.clone());
            }
        }

        if !extension_args.is_empty() {
            args.splice(insert_index..insert_index, extension_args);
        }

        if missing_extensions.is_empty() {
            return Vec::new();
        }

        let enabled_extensions = requested_extensions
            .iter()
            .filter(|extension| !missing_extensions.contains(extension))
            .cloned()
            .collect::<Vec<_>>();

        vec![format!(
            "WARNING: mdformat requested extensions unavailable in resolved runtime ({runtime}): {missing}. Continuing with available extensions: {enabled}.",
            runtime = Self::mdformat_runtime_label(tool),
            missing = missing_extensions.join(", "),
            enabled = if enabled_extensions.is_empty() {
                "none".to_string()
            } else {
                enabled_extensions.join(", ")
            }
        )]
    }

    fn append_prettier_ignore_path_arg(
        tool: &Tool,
        args: &mut Vec<String>,
        _working_dir: Option<&Path>,
        args_start_index: usize,
    ) {
        if tool_catalog_entry(&tool.name).map(|entry| entry.adapter())
            != Some(ToolAdapter::Prettier)
            || args.iter().any(|arg| arg == "--ignore-path")
        {
            return;
        }

        if let Some(ignore_path) = &tool.native_ignore_path {
            let insert_index = args
                .iter()
                .enumerate()
                .skip(args_start_index)
                .position(|(_, arg)| !arg.starts_with('-') && arg != "--")
                .map_or(args.len(), |idx| idx + args_start_index);
            args.insert(insert_index, "--ignore-path".to_string());
            args.insert(insert_index + 1, ignore_path.display().to_string());
        }
    }

    fn remark_check_output_dir() -> Result<PathBuf, std::io::Error> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "clippier-remark-check-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn collect_remark_markdown_outputs(
        root: &Path,
        current: &Path,
        outputs: &mut Vec<PathBuf>,
    ) -> Result<(), std::io::Error> {
        for entry in std::fs::read_dir(current)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                Self::collect_remark_markdown_outputs(root, &path, outputs)?;
                continue;
            }

            let Some(extension) = crate::tools::catalog::file_format(&path) else {
                continue;
            };
            if extension != "md" && extension != "mdx" {
                continue;
            }

            if let Ok(relative) = path.strip_prefix(root) {
                outputs.push(relative.to_path_buf());
            }
        }

        Ok(())
    }

    fn append_or_replace_remark_output_arg(args: &mut Vec<String>, output_dir: &Path) {
        let output_value = output_dir.display().to_string();
        if let Some(index) = args.iter().position(|arg| arg == "--output" || arg == "-o") {
            if args.get(index + 1).is_none_or(|next| next.starts_with('-')) {
                args.insert(index + 1, output_value);
            } else {
                args[index + 1] = output_value;
            }
            return;
        }

        args.push("--output".to_string());
        args.push(output_value);
    }

    #[allow(clippy::too_many_lines)]
    fn run_remark_strict_check(
        &self,
        tool: &Tool,
        start_time: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> ToolResult {
        let args = &tool.format_args;
        if args.is_empty() {
            return ToolResult::success(
                tool.name.clone(),
                tool.display_name.clone(),
                Duration::ZERO,
            );
        }

        let working_dir = self.working_dir.map_or_else(
            || std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf()),
            Path::to_path_buf,
        );

        let output_dir = match Self::remark_check_output_dir() {
            Ok(path) => path,
            Err(error) => {
                return ToolResult::failure(
                    tool.name.clone(),
                    tool.display_name.clone(),
                    None,
                    String::new(),
                    format!("Failed to create temporary directory for remark check: {error}"),
                    start_time.elapsed(),
                );
            }
        };

        let (program, mut final_args) = match &tool.kind {
            #[cfg(feature = "md")]
            ToolKind::BuiltinMarkdown => unreachable!("remark is not a bundled tool"),
            ToolKind::BuiltinMachete => unreachable!("remark is not a bundled tool"),
            ToolKind::Cargo => ("cargo".to_string(), args.clone()),
            ToolKind::Binary => {
                let binary = tool
                    .detected_path
                    .as_ref()
                    .map_or_else(|| tool.binary.clone(), |p| p.display().to_string());
                (binary, args.clone())
            }
            ToolKind::Runner {
                runner,
                runner_args,
            } => {
                let mut all_args = runner_args.clone();
                all_args.push(tool.binary.clone());
                all_args.extend(args.clone());
                (runner.clone(), all_args)
            }
        };

        if let Some(files) = self.scoped_file_args(tool) {
            if files.is_empty() {
                let _ = std::fs::remove_dir_all(&output_dir);
                return ToolResult::success(
                    tool.name.clone(),
                    tool.display_name.clone(),
                    start_time.elapsed(),
                );
            }
            Self::replace_default_path_args(tool, &mut final_args, &files);
        }
        Self::append_or_replace_remark_output_arg(&mut final_args, &output_dir);

        let mut command = Command::new(&program);
        command.args(&final_args);
        command.current_dir(&working_dir);
        Self::apply_color_env(&mut command, self.effective_color_mode());

        let output = match Self::capture_process(&mut command, cancelled) {
            Ok(output) => output,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&output_dir);
                return ToolResult::failure(
                    tool.name.clone(),
                    tool.display_name.clone(),
                    None,
                    String::new(),
                    format!("Failed to execute strict remark check: {error}"),
                    start_time.elapsed(),
                );
            }
        };

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if !output.status.success() {
            let _ = std::fs::remove_dir_all(&output_dir);
            return ToolResult::failure(
                tool.name.clone(),
                tool.display_name.clone(),
                output.status.code(),
                stdout,
                stderr,
                start_time.elapsed(),
            );
        }

        let mut generated = Vec::new();
        if let Err(error) =
            Self::collect_remark_markdown_outputs(&output_dir, &output_dir, &mut generated)
        {
            let _ = std::fs::remove_dir_all(&output_dir);
            return ToolResult::failure(
                tool.name.clone(),
                tool.display_name.clone(),
                None,
                stdout,
                format!("Failed to inspect strict remark output: {error}"),
                start_time.elapsed(),
            );
        }

        generated.sort();

        let mut changed = Vec::new();
        for relative in &generated {
            let formatted_path = output_dir.join(relative);
            let source_path = working_dir.join(relative);

            let formatted = std::fs::read(&formatted_path).ok();
            let source = std::fs::read(&source_path).ok();
            if formatted.as_deref() != source.as_deref() {
                changed.push(relative.display().to_string());
            }
        }

        let _ = std::fs::remove_dir_all(&output_dir);

        if changed.is_empty() {
            return ToolResult::success(
                tool.name.clone(),
                tool.display_name.clone(),
                start_time.elapsed(),
            );
        }

        let sample = changed
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n  - ");
        let extra = if changed.len() > 10 {
            format!("\n  ... and {} more", changed.len() - 10)
        } else {
            String::new()
        };

        ToolResult::failure(
            tool.name.clone(),
            tool.display_name.clone(),
            Some(1),
            stdout,
            format!(
                "remark strict check found {} file(s) requiring formatting:\n  - {sample}{extra}",
                changed.len()
            ),
            start_time.elapsed(),
        )
    }

    #[cfg(feature = "tools-tui")]
    fn emit_tool_line_event(
        tx: &mpsc::Sender<ToolEvent>,
        tool_name: &str,
        is_stderr: bool,
        bytes: &[u8],
        overwrite: bool,
    ) {
        let line = String::from_utf8_lossy(bytes).to_string();
        let event = if is_stderr {
            ToolEvent::StderrLine {
                tool_name: tool_name.to_string(),
                line,
                overwrite,
            }
        } else {
            ToolEvent::StdoutLine {
                tool_name: tool_name.to_string(),
                line,
                overwrite,
            }
        };
        let _ = tx.send(event);
    }

    #[cfg(feature = "tools-tui")]
    fn pump_stream_events<R: Read>(
        mut reader: R,
        tx: &mpsc::Sender<ToolEvent>,
        tool_name: &str,
        is_stderr: bool,
        output: &Arc<Mutex<Vec<u8>>>,
    ) -> std::io::Result<()> {
        let mut buffer = [0_u8; 4096];
        let mut line = Vec::new();
        let mut overwrite_next = false;
        let mut pending_cr = false;

        loop {
            let read_count = match reader.read(&mut buffer) {
                Ok(0) => break,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
                Ok(count) => count,
            };

            if let Ok(mut captured) = output.lock() {
                captured.extend_from_slice(&buffer[..read_count]);
            }

            for byte in &buffer[..read_count] {
                if pending_cr {
                    if *byte == b'\n' {
                        Self::emit_tool_line_event(tx, tool_name, is_stderr, &line, false);
                        line.clear();
                        overwrite_next = false;
                        pending_cr = false;
                        continue;
                    }

                    Self::emit_tool_line_event(tx, tool_name, is_stderr, &line, true);
                    line.clear();
                    overwrite_next = true;
                    pending_cr = false;
                }

                match *byte {
                    b'\r' => {
                        pending_cr = true;
                    }
                    b'\n' => {
                        Self::emit_tool_line_event(tx, tool_name, is_stderr, &line, overwrite_next);
                        line.clear();
                        overwrite_next = false;
                    }
                    value => {
                        line.push(value);
                    }
                }
            }
        }

        if pending_cr {
            Self::emit_tool_line_event(tx, tool_name, is_stderr, &line, true);
            line.clear();
            overwrite_next = true;
        }

        if !line.is_empty() {
            Self::emit_tool_line_event(tx, tool_name, is_stderr, &line, overwrite_next);
        }
        Ok(())
    }

    #[cfg(feature = "tools-tui")]
    #[allow(clippy::too_many_lines)]
    fn run_single_tool_with_events(
        &self,
        tool: &Tool,
        check_mode: bool,
        tx: &mpsc::Sender<ToolEvent>,
        cancel_requested: &Arc<AtomicBool>,
    ) -> ToolResult {
        let start_time = Instant::now();
        if let Some(result) = self.run_special_adapter(
            tool,
            check_mode,
            &|| cancel_requested.load(Ordering::SeqCst),
            &|| {
                let _ = tx.send(ToolEvent::Started {
                    tool_name: tool.name.clone(),
                    display_name: tool.display_name.clone(),
                });
            },
        ) {
            for (is_stderr, text) in [(false, &result.stdout), (true, &result.stderr)] {
                for line in text.lines() {
                    Self::emit_tool_line_event(tx, &tool.name, is_stderr, line.as_bytes(), false);
                }
            }
            let _ = tx.send(ToolEvent::Finished {
                tool_name: tool.name.clone(),
                success: result.success,
            });
            return result;
        }

        let Some((program, final_args, warnings)) =
            self.build_command_parts(tool, check_mode, self.working_dir)
        else {
            let result =
                ToolResult::success(tool.name.clone(), tool.display_name.clone(), Duration::ZERO);
            let _ = tx.send(ToolEvent::Finished {
                tool_name: tool.name.clone(),
                success: true,
            });
            return result;
        };

        let _ = tx.send(ToolEvent::Started {
            tool_name: tool.name.clone(),
            display_name: tool.display_name.clone(),
        });
        for warning in &warnings {
            let _ = tx.send(ToolEvent::StderrLine {
                tool_name: tool.name.clone(),
                line: warning.clone(),
                overwrite: false,
            });
        }

        let mut command = Command::new(&program);
        command.args(&final_args);
        Self::apply_color_env(&mut command, self.effective_color_mode());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        if let Some(dir) = self.working_dir {
            command.current_dir(dir);
        }

        let stdout_content = Arc::new(Mutex::new(Vec::new()));
        let stderr_content = Arc::new(Mutex::new(Vec::new()));
        let output = Self::execute_process_with_readers(
            &mut command,
            &|| cancel_requested.load(Ordering::SeqCst),
            |pipe| {
                Self::pump_stream_events(pipe, tx, &tool.name, false, &stdout_content)?;
                Ok(std::mem::take(&mut *stdout_content.lock().map_err(
                    |_| std::io::Error::other("stdout capture poisoned"),
                )?))
            },
            |pipe| {
                Self::pump_stream_events(pipe, tx, &tool.name, true, &stderr_content)?;
                Ok(std::mem::take(&mut *stderr_content.lock().map_err(
                    |_| std::io::Error::other("stderr capture poisoned"),
                )?))
            },
        );
        let result = match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                if Self::command_succeeded(tool, check_mode, output.status.success(), &stdout) {
                    ToolResult::success(
                        tool.name.clone(),
                        tool.display_name.clone(),
                        start_time.elapsed(),
                    )
                } else {
                    ToolResult::failure(
                        tool.name.clone(),
                        tool.display_name.clone(),
                        output.status.code(),
                        stdout,
                        format!("{}\n{stderr}", warnings.join("\n")),
                        start_time.elapsed(),
                    )
                }
            }
            Err(error) => ToolResult::failure(
                tool.name.clone(),
                tool.display_name.clone(),
                None,
                String::new(),
                format!("Failed to execute: {error}"),
                start_time.elapsed(),
            ),
        };
        let _ = tx.send(ToolEvent::Finished {
            tool_name: tool.name.clone(),
            success: result.success,
        });
        result
    }

    #[cfg(feature = "format")]
    fn cargo_metadata(
        working_dir: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<cargo_metadata::Metadata, String> {
        Self::cargo_metadata_with(
            cargo_metadata::MetadataCommand::new().current_dir(working_dir),
            cancelled,
        )
    }

    /// Cargo metadata for the workspace `manifest` belongs to, which may be one the working
    /// directory's workspace excludes (a separate workspace nested below it).
    #[cfg(feature = "format")]
    fn cargo_metadata_for_manifest(
        manifest: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<cargo_metadata::Metadata, String> {
        let mut command = cargo_metadata::MetadataCommand::new();
        command.manifest_path(manifest);
        if let Some(dir) = manifest.parent() {
            command.current_dir(dir);
        }
        Self::cargo_metadata_with(&mut command, cancelled)
    }

    #[cfg(feature = "format")]
    fn cargo_metadata_with(
        command: &mut cargo_metadata::MetadataCommand,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<cargo_metadata::Metadata, String> {
        let mut command = command.no_deps().cargo_command();
        let output =
            Self::capture_process(&mut command, cancelled).map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned());
        }
        let stdout = std::str::from_utf8(&output.stdout).map_err(|error| error.to_string())?;
        let json = stdout
            .lines()
            .find(|line| line.starts_with('{'))
            .ok_or_else(|| "Cargo metadata returned no JSON".to_owned())?;
        cargo_metadata::MetadataCommand::parse(json).map_err(|error| error.to_string())
    }

    /// The edition of the innermost package in `metadata` whose directory holds `file`.
    #[cfg(feature = "format")]
    fn owning_package_edition(metadata: &cargo_metadata::Metadata, file: &Path) -> Option<String> {
        metadata
            .packages
            .iter()
            .filter(|package| {
                package
                    .manifest_path
                    .parent()
                    .is_some_and(|root| file.starts_with(root.as_std_path()))
            })
            .max_by_key(|package| package.manifest_path.as_str().len())
            .map(|package| package.edition.to_string())
    }

    /// The edition of the package owning `file` in the workspace of its nearest `Cargo.toml`,
    /// for a file the working directory's workspace does not cover (one it excludes, such as a
    /// separate workspace nested below it). Each workspace's metadata is read once, through
    /// `cache`; a manifest whose metadata cannot be read owns nothing.
    #[cfg(feature = "format")]
    fn nested_workspace_edition(
        file: &Path,
        cache: &mut BTreeMap<PathBuf, Option<cargo_metadata::Metadata>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<String> {
        let manifest = Self::find_file_in_ancestors(file.parent()?, &["Cargo.toml"])?;
        cache
            .entry(manifest)
            .or_insert_with_key(|manifest| {
                Self::cargo_metadata_for_manifest(manifest, cancelled).ok()
            })
            .as_ref()
            .and_then(|metadata| Self::owning_package_edition(metadata, file))
    }

    #[cfg(feature = "format")]
    fn resolve_rustfmt() -> Result<PathBuf, String> {
        if let Some(value) = std::env::var_os("RUSTFMT") {
            let configured = PathBuf::from(value);
            return if configured.is_file() {
                Ok(configured)
            } else {
                which::which(&configured).map_err(|error| {
                    format!(
                        "RUSTFMT points to '{}', but it could not be executed: {error}",
                        configured.display()
                    )
                })
            };
        }

        which::which("rustfmt").map_err(|error| {
            format!("rustfmt was not found; install the rustfmt component or set RUSTFMT: {error}")
        })
    }

    #[cfg(feature = "format")]
    fn write_formatted_source_atomically(path: &Path, source: &[u8]) -> std::io::Result<()> {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let permissions = std::fs::metadata(path)?.permissions();
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(source)?;
        temporary.as_file().sync_all()?;
        temporary.as_file().set_permissions(permissions)?;
        temporary
            .persist(path)
            .map_err(|error| error.error)
            .map(|_| ())
    }

    #[cfg(feature = "format")]
    #[allow(clippy::too_many_lines)]
    fn run_selected_rustfmt(
        &self,
        tool: &Tool,
        files: &[String],
        check_mode: bool,
        start_time: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> ToolResult {
        let working_dir = self.working_dir_path();
        let metadata = Self::cargo_metadata(&working_dir, cancelled);
        let metadata = match metadata {
            Ok(metadata) => metadata,
            Err(error) => {
                return ToolResult::failure(
                    tool.name.clone(),
                    tool.display_name.clone(),
                    None,
                    String::new(),
                    format!("Failed to resolve Cargo metadata for selected Rust files: {error}"),
                    start_time.elapsed(),
                );
            }
        };

        if cancelled() {
            return ToolResult::failure(
                tool.name.clone(),
                tool.display_name.clone(),
                None,
                String::new(),
                "Execution cancelled".to_owned(),
                start_time.elapsed(),
            );
        }
        let rustfmt = match Self::resolve_rustfmt() {
            Ok(rustfmt) => rustfmt,
            Err(error) => {
                return ToolResult::failure(
                    tool.name.clone(),
                    tool.display_name.clone(),
                    None,
                    String::new(),
                    error,
                    start_time.elapsed(),
                );
            }
        };
        let mut mismatched = Vec::new();
        let mut errors = Vec::new();
        // Metadata of workspaces the working directory's excludes, by the manifest asked.
        let mut nested_workspaces = BTreeMap::new();

        for relative in files {
            if cancelled() {
                errors.push("Execution cancelled".to_owned());
                break;
            }
            let path = working_dir.join(relative);
            let source = match std::fs::read(&path) {
                Ok(source) => source,
                Err(error) => {
                    errors.push(format!("{relative}: failed to read file: {error}"));
                    continue;
                }
            };
            let absolute = path.canonicalize().unwrap_or_else(|_| path.clone());
            let edition = Self::owning_package_edition(&metadata, &absolute).or_else(|| {
                Self::nested_workspace_edition(&absolute, &mut nested_workspaces, cancelled)
            });

            let mut command = Command::new(&rustfmt);
            command.arg("--emit").arg("stdout");
            // A file no package owns keeps rustfmt's own edition (its configuration's, or the
            // default): a command-line edition would override the configuration's.
            if let Some(edition) = &edition {
                command.arg("--edition").arg(edition);
            }
            if let Some(config_path) = Self::find_file_in_ancestors(
                path.parent().unwrap_or(&working_dir),
                &["rustfmt.toml", ".rustfmt.toml"],
            ) {
                command.arg("--config-path").arg(config_path);
            }
            // A seekable input avoids blocking on stdin while the formatter emits output.
            let input = (|| -> std::io::Result<std::fs::File> {
                let mut input = tempfile::tempfile()?;
                input.write_all(&source)?;
                std::io::Seek::rewind(&mut input)?;
                Ok(input)
            })();
            let input = match input {
                Ok(input) => input,
                Err(error) => {
                    errors.push(format!(
                        "{relative}: failed to prepare rustfmt input: {error}"
                    ));
                    continue;
                }
            };
            command.stdin(Stdio::from(input));
            let output = match Self::capture_process(&mut command, cancelled) {
                Ok(output) => output,
                Err(error) => {
                    errors.push(format!("{relative}: failed to wait for rustfmt: {error}"));
                    continue;
                }
            };
            if !output.status.success() {
                errors.push(format!(
                    "{relative}: rustfmt failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
                continue;
            }
            if output.stdout != source {
                if check_mode {
                    mismatched.push(relative.clone());
                } else if let Err(error) =
                    Self::write_formatted_source_atomically(&path, &output.stdout)
                {
                    errors.push(format!(
                        "{relative}: failed to atomically replace formatted source: {error}"
                    ));
                }
            }
        }

        if errors.is_empty() && mismatched.is_empty() {
            ToolResult::success(
                tool.name.clone(),
                tool.display_name.clone(),
                start_time.elapsed(),
            )
        } else {
            if !mismatched.is_empty() {
                errors.push(format!(
                    "Rust formatting required for:\n  - {}",
                    mismatched.join("\n  - ")
                ));
            }
            ToolResult::failure(
                tool.name.clone(),
                tool.display_name.clone(),
                Some(1),
                String::new(),
                errors.join("\n"),
                start_time.elapsed(),
            )
        }
    }

    #[cfg(feature = "format")]
    fn selected_rust_files(&self, tool: &Tool) -> Option<Vec<String>> {
        if tool_catalog_entry(&tool.name).map(|entry| entry.adapter()) != Some(ToolAdapter::Rustfmt)
        {
            return None;
        }
        self.scoped_file_args(tool)
    }

    #[cfg(feature = "md")]
    fn run_bundled_markdown(
        &self,
        tool: &Tool,
        check_mode: bool,
        start: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> ToolResult {
        let result = (|| -> anyhow::Result<(bool, String)> {
            if cancelled() {
                anyhow::bail!("Markdown formatting cancelled");
            }
            let working_dir = self.working_dir_path();
            let files = self.scoped_file_args(tool).unwrap_or_default();
            if files.is_empty() {
                return Ok((true, String::new()));
            }
            let paths = files
                .iter()
                .map(|file| working_dir.join(file))
                .collect::<Vec<_>>();
            let config = clippier_md::load_config(&working_dir, None)?;
            let summary = clippier_md::run_fmt_in(&working_dir, &paths, check_mode, true, &config)?;
            let output = clippier_md::summary_to_output(
                &summary,
                clippier_md::OutputFormat::Text,
                check_mode,
                clippier_md::ColorMode::Never,
            );
            Ok((!check_mode || summary.changed.is_empty(), output))
        })();
        let (success, stdout, stderr) = match result {
            Ok((success, output)) => (success, output, String::new()),
            Err(error) => (false, String::new(), error.to_string()),
        };
        ToolResult {
            tool_name: tool.name.clone(),
            display_name: tool.display_name.clone(),
            success,
            exit_code: Some(i32::from(!success)),
            stdout,
            stderr,
            duration: start.elapsed(),
        }
    }

    #[cfg(feature = "machete")]
    fn cancelled_machete_result(tool: &Tool, start: Instant) -> ToolResult {
        ToolResult::failure(
            tool.name.clone(),
            tool.display_name.clone(),
            Some(130),
            String::new(),
            "Dependency analysis cancelled".to_string(),
            start.elapsed(),
        )
    }

    #[cfg(feature = "machete")]
    fn run_bundled_machete(
        &self,
        tool: &Tool,
        start: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> ToolResult {
        use std::fmt::Write as _;

        if cancelled() {
            return Self::cancelled_machete_result(tool, start);
        }
        let mut options = self.machete_options.clone().unwrap_or_default();
        if options.manifest_path.is_none() {
            options.manifest_path = Some(self.working_dir_path().join("Cargo.toml"));
        }
        let result = crate::machete::analyze_machete(&options);
        if cancelled() {
            return Self::cancelled_machete_result(tool, start);
        }
        match result {
            Ok(report) => {
                let success = report.complete && !report.has_unused();
                let mut stdout = String::new();
                for dependency in &report.dependencies {
                    if matches!(
                        dependency.status,
                        crate::machete::DependencyStatus::Unused
                            | crate::machete::DependencyStatus::Incomplete
                    ) {
                        let _ = writeln!(
                            stdout,
                            "{}: {} ({:?}, {:?}) at {}: {}",
                            dependency.package,
                            dependency.dependency,
                            dependency.kind,
                            dependency.status,
                            dependency.manifest_path.display(),
                            dependency.reason,
                        );
                    }
                }
                if success {
                    stdout.push_str("No unused dependencies found.\n");
                } else if !report.complete {
                    stdout.push_str("Dependency analysis is incomplete.\n");
                }
                ToolResult {
                    tool_name: tool.name.clone(),
                    display_name: tool.display_name.clone(),
                    success,
                    exit_code: Some(i32::from(!success)),
                    stdout,
                    stderr: report.diagnostics.join("\n"),
                    duration: start.elapsed(),
                }
            }
            Err(error) => ToolResult::failure(
                tool.name.clone(),
                tool.display_name.clone(),
                Some(1),
                String::new(),
                error.to_string(),
                start.elapsed(),
            ),
        }
    }

    fn run_special_adapter(
        &self,
        tool: &Tool,
        check_mode: bool,
        cancelled: &dyn Fn() -> bool,
        started: &dyn Fn(),
    ) -> Option<ToolResult> {
        let start_time = Instant::now();
        let entry = tool_catalog_entry(&tool.name)?;
        if tool.kind == ToolKind::BuiltinMachete {
            started();
            #[cfg(feature = "machete")]
            return Some(self.run_bundled_machete(tool, start_time, cancelled));
            #[cfg(not(feature = "machete"))]
            return Some(ToolResult::failure(
                tool.name.clone(),
                tool.display_name.clone(),
                Some(1),
                String::new(),
                "Native machete analysis requires the 'machete' feature".to_string(),
                start_time.elapsed(),
            ));
        }
        #[cfg(feature = "md")]
        if tool.kind == ToolKind::BuiltinMarkdown {
            started();
            return Some(self.run_bundled_markdown(tool, check_mode, start_time, cancelled));
        }
        if check_mode
            && let crate::tools::catalog::ExecutionScope::Directory { filename_filter } =
                entry.execution_scope
        {
            started();
            return Some(self.run_directory_scoped(tool, filename_filter, cancelled));
        }
        #[cfg(feature = "format")]
        if let Some(files) = self.selected_rust_files(tool) {
            started();
            return Some(
                self.run_selected_rustfmt(tool, &files, check_mode, start_time, cancelled),
            );
        }
        if check_mode && entry.adapter() == ToolAdapter::Remark {
            started();
            return Some(self.run_remark_strict_check(tool, start_time, cancelled));
        }
        None
    }

    /// Runs a single tool.
    #[allow(clippy::too_many_lines)]
    fn run_single_tool(&self, tool: &Tool, check_mode: bool) -> ToolResult {
        self.run_tool_process(tool, check_mode, self.stream_output, false)
    }

    #[allow(clippy::too_many_lines)]
    fn run_tool_process(
        &self,
        tool: &Tool,
        check_mode: bool,
        stream_output: bool,
        retain_output: bool,
    ) -> ToolResult {
        let start_time = Instant::now();
        if let Some(result) = self.run_special_adapter(tool, check_mode, &|| false, &|| {}) {
            return result;
        }

        let Some((program, final_args, warnings)) =
            self.build_command_parts(tool, check_mode, self.working_dir)
        else {
            return ToolResult::success(
                tool.name.clone(),
                tool.display_name.clone(),
                Duration::ZERO,
            );
        };
        let warning_text = if warnings.is_empty() {
            String::new()
        } else {
            format!("{}\n", warnings.join("\n"))
        };

        log::info!("Running {} ({})...", tool.display_name, tool.name);
        log::debug!("Command: {program} {final_args:?}");

        let mut command = Command::new(&program);
        command.args(&final_args);
        Self::apply_color_env(&mut command, self.effective_color_mode());

        if let Some(dir) = self.working_dir {
            command.current_dir(dir);
        }

        let sink = |stderr: bool, bytes: &[u8]| {
            use std::io::Write as _;
            if stream_output {
                if stderr {
                    let mut output = std::io::stderr().lock();
                    let _ = output.write_all(bytes);
                    let _ = output.flush();
                } else {
                    let mut output = std::io::stdout().lock();
                    let _ = output.write_all(bytes);
                    let _ = output.flush();
                }
            }
        };
        // Capture all output at once
        match Self::execute_process(&mut command, &|| false, &sink) {
            Ok(output) => {
                let duration = start_time.elapsed();
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr = format!("{warning_text}{}", String::from_utf8_lossy(&output.stderr));
                let exit_code = output.status.code();

                if Self::command_succeeded(tool, check_mode, output.status.success(), &stdout) {
                    if retain_output {
                        ToolResult {
                            tool_name: tool.name.clone(),
                            display_name: tool.display_name.clone(),
                            success: true,
                            exit_code,
                            stdout,
                            stderr,
                            duration,
                        }
                    } else {
                        ToolResult::success(tool.name.clone(), tool.display_name.clone(), duration)
                    }
                } else {
                    ToolResult::failure(
                        tool.name.clone(),
                        tool.display_name.clone(),
                        exit_code,
                        stdout,
                        stderr,
                        duration,
                    )
                }
            }
            Err(e) => ToolResult::failure(
                tool.name.clone(),
                tool.display_name.clone(),
                None,
                String::new(),
                format!("Failed to execute: {e}"),
                start_time.elapsed(),
            ),
        }
    }

    /// Runs a single tool with buffered output (for parallel execution)
    #[allow(clippy::too_many_lines)]
    fn run_single_tool_buffered(&self, tool: &Tool, check_mode: bool) -> ToolResult {
        self.run_tool_process(tool, check_mode, false, true)
    }
}

/// Prints a summary of results, including buffered output from each tool
pub fn print_summary(results: &AggregatedResults) {
    // First, print buffered output unless the inline view already committed it.
    for result in results.results.iter().filter(|_| !results.output_presented) {
        // Print a header for each tool's output
        let has_output = !result.stdout.is_empty() || !result.stderr.is_empty();
        if has_output {
            println!();
            println!("--- {} ---", result.display_name);
        }

        if !result.stdout.is_empty() {
            print!("{}", result.stdout);
            // Ensure output ends with newline
            if !result.stdout.ends_with('\n') {
                println!();
            }
        }

        if !result.stderr.is_empty() {
            eprint!("{}", result.stderr);
            // Ensure output ends with newline
            if !result.stderr.ends_with('\n') {
                eprintln!();
            }
        }
    }

    // Then print the summary
    println!();
    println!("=== Summary ===");
    println!(
        "Total: {} tools, {} passed, {} failed",
        results.results.len(),
        results.success_count,
        results.failure_count
    );
    println!("Duration: {:.2?}", results.total_duration);
    if let Some(count) = results.selected_file_count {
        println!("Selected files: {count}");
    } else {
        println!("Selection: all files");
    }
    if results.selection_fallback {
        println!("Fallback: no Git repository; formatted all files");
    }
    println!();

    for result in &results.results {
        let status = if result.success { "PASS" } else { "FAIL" };
        let exit_info = result
            .exit_code
            .map_or(String::new(), |c| format!(" (exit code: {c})"));
        println!(
            "  [{status}] {} ({:.2?}){exit_info}",
            result.display_name, result.duration
        );
    }
}

/// Formats results as JSON
///
/// # Errors
///
/// Returns an error if JSON serialization fails.
pub fn results_to_json(
    results: &AggregatedResults,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let json_results: Vec<BTreeMap<String, serde_json::Value>> = results
        .results
        .iter()
        .map(|r| {
            let mut map = BTreeMap::new();
            map.insert("name".to_string(), serde_json::json!(r.tool_name));
            map.insert(
                "display_name".to_string(),
                serde_json::json!(r.display_name),
            );
            map.insert("success".to_string(), serde_json::json!(r.success));
            map.insert("exit_code".to_string(), serde_json::json!(r.exit_code));
            map.insert(
                "duration_ms".to_string(),
                serde_json::json!(r.duration.as_millis()),
            );
            if !r.stdout.is_empty() {
                map.insert("stdout".to_string(), serde_json::json!(r.stdout));
            }
            if !r.stderr.is_empty() {
                map.insert("stderr".to_string(), serde_json::json!(r.stderr));
            }
            map
        })
        .collect();

    let output = serde_json::json!({
        "success": results.all_success(),
        "total": results.results.len(),
        "passed": results.success_count,
        "failed": results.failure_count,
        "duration_ms": results.total_duration.as_millis(),
        "selection": {
            "mode": if results.selected_file_count.is_some() { "files" } else { "all" },
            "file_count": results.selected_file_count,
            "fallback": results.selection_fallback,
        },
        "plan": {
            "execution_modes": results.execution_modes,
            "selection_evidence": results.selection_evidence,
            "formatter_ownership": results.formatter_ownership,
            "format_order": results.format_order,
            "planned_file_counts": results.planned_file_counts,
            "inventory": {
                "mode": if results.selected_file_count.is_some() { "git-candidates" } else { "repository-walk" },
                "recursive_walks": results.inventory_diagnostics.recursive_walks,
                "directories_visited": results.inventory_diagnostics.directories_visited,
                "files_indexed": results.inventory_diagnostics.files_indexed,
                "native_configs_parsed": results.inventory_diagnostics.native_configs_parsed + results.inventory_diagnostics.native_scope_configs_parsed,
                "native_scope": results.inventory_diagnostics.native_scope,
                "executables_resolved": results.inventory_diagnostics.executables_resolved,
                "probes_executed": results.inventory_diagnostics.probes_executed,
                "binary_files_probed": results.inventory_diagnostics.binary_files_probed,
                "binary_bytes_read": results.inventory_diagnostics.binary_bytes_read,
                "binary_files_excluded": results.inventory_diagnostics.binary_files_excluded,
                "binary_probe_micros": results.inventory_diagnostics.binary_probe_micros,
                "files_assigned": results.inventory_diagnostics.files_assigned,
            },
            "automatic_exclusions": results.automatic_exclusions,
            "unavailable_tools": results.unavailable_tools,
            "overlap_warnings": results.overlap_warnings,
        },
        "results": json_results,
    });

    Ok(serde_json::to_string_pretty(&output)?)
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "machete")]
    #[test]
    fn bundled_machete_attributes_findings_and_preserves_manifests() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        let manifest = "[package]\nname = \"adapter_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nunused_dep = \"1.0.0\"\n";
        std::fs::write(root.path().join("Cargo.toml"), manifest).unwrap();
        std::fs::write(root.path().join("src/lib.rs"), "pub fn example() {}\n").unwrap();
        let registry = ToolRegistry::new(ToolsConfig::default(), Some(root.path())).unwrap();
        let tool = registry.get("clippier-machete").unwrap();
        let runner = ToolRunner::new(&registry).with_working_dir(root.path());
        assert!(
            runner
                .build_command_parts(tool, true, Some(root.path()))
                .is_none()
        );
        let result = runner.run_single_tool(tool, true);
        assert!(!result.success, "{result:?}");
        assert!(
            result.stdout.contains("adapter_fixture: unused_dep"),
            "{result:?}"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("Cargo.toml")).unwrap(),
            manifest
        );
        assert!(!root.path().join("Cargo.lock").exists());
        let result = runner
            .with_machete_options(crate::machete::MacheteOptions {
                exclude: vec!["adapter_fixture".to_string()],
                ..Default::default()
            })
            .run_single_tool(tool, true);
        assert!(result.success, "{result:?}");
    }

    #[cfg(feature = "machete")]
    #[test]
    fn bundled_machete_workspace_runs_once_with_package_filters() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"selected\", \"other\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        for package in ["selected", "other"] {
            let directory = root.path().join(package);
            std::fs::create_dir_all(directory.join("src")).unwrap();
            std::fs::write(directory.join("Cargo.toml"), format!(
                "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nunused_dep = \"1.0.0\"\n",
            )).unwrap();
            std::fs::write(directory.join("src/lib.rs"), "pub fn example() {}\n").unwrap();
        }
        let config = ToolsConfig {
            skip: crate::tools::TOOL_CATALOG
                .iter()
                .filter(|entry| entry.name != "clippier-machete")
                .map(|entry| entry.name.to_string())
                .collect(),
            ..Default::default()
        };
        let registry = ToolRegistry::new(config, Some(root.path())).unwrap();
        let plan = crate::tools::plan_tools(&registry, &[ToolCapability::Lint]).unwrap();
        let runner = ToolRunner::new(&registry)
            .with_working_dir(root.path())
            .with_tool_plan(&plan)
            .with_stream_output(false)
            .with_machete_options(crate::machete::MacheteOptions {
                packages: vec!["selected".to_string()],
                ..Default::default()
            });
        let results = runner
            .run_specific(&["clippier-machete"], &["selected", "other"], true)
            .unwrap();
        assert_eq!(results.results.len(), 1);
        assert_eq!(results.failure_count, 1);
        let result = &results.results[0];
        assert_eq!(result.tool_name, "clippier-machete");
        assert_eq!(
            result.stdout.matches("selected: unused_dep").count(),
            1,
            "{result:?}"
        );
        assert!(!result.stdout.contains("other: unused_dep"), "{result:?}");
        assert_eq!(
            results
                .execution_modes
                .get("clippier-machete")
                .map(String::as_str),
            Some("builtin")
        );
        assert!(!root.path().join("Cargo.lock").exists());
    }

    #[test]
    fn bundled_machete_never_constructs_an_external_command() {
        let root = tempfile::tempdir().unwrap();
        let registry = ToolRegistry::new(ToolsConfig::default(), Some(root.path())).unwrap();
        let tool = tool_catalog_entry("clippier-machete").unwrap().tool();
        let runner = ToolRunner::new(&registry).with_working_dir(root.path());
        assert!(
            runner
                .build_command_parts(&tool, true, Some(root.path()))
                .is_none()
        );
        let result = runner.run_single_tool(&tool, true);
        assert!(!result.success);
        #[cfg(not(feature = "machete"))]
        assert!(result.stderr.contains("requires the 'machete' feature"));
    }

    use super::*;
    use crate::tools::{ToolCapability, ToolsConfig};
    #[cfg(feature = "tools-tui")]
    use std::io::Cursor;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(prefix: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before UNIX_EPOCH")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}-{nanos}"));
        std::fs::create_dir_all(&path).expect("failed to create temp dir");
        path
    }

    #[test]
    fn execution_probes_only_selected_candidates_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one.js"), "hello").unwrap();
        std::fs::write(dir.path().join("binary.js"), vec![0; 10000]).unwrap();
        let files = BTreeSet::from([
            PathBuf::from("one.js"),
            PathBuf::from("binary.js"),
            PathBuf::from("unselected.js"),
        ]);
        let executable = dir.path().join("prettier");
        std::fs::write(&executable, "").unwrap();
        let mut config = ToolsConfig::default();
        config.executables.insert(
            "prettier".to_string(),
            executable.to_string_lossy().to_string(),
        );
        let registry = ToolRegistry::new(config.clone(), Some(dir.path())).unwrap();
        let other = Tool {
            name: "other".into(),
            ..registry.get("prettier").unwrap().clone()
        };
        let tools = [registry.get("prettier").unwrap(), &other];
        let runner = ToolRunner::new(&registry)
            .with_working_dir(dir.path())
            .with_planned_files(BTreeMap::from([
                ("prettier".into(), files.clone()),
                ("other".into(), files),
            ]))
            .with_format_selection(FormatSelection::Files(BTreeSet::from([
                PathBuf::from("one.js"),
                PathBuf::from("binary.js"),
            ])));
        let prepared = runner.prepare_execution(&tools).unwrap();
        assert_eq!(prepared.inventory_diagnostics.binary_files_probed, 2);
        assert_eq!(prepared.inventory_diagnostics.binary_bytes_read, 517);
        assert_eq!(prepared.inventory_diagnostics.binary_files_excluded, 1);
        for tool in tools {
            assert_eq!(prepared.scoped_file_args(tool).unwrap(), vec!["one.js"]);
        }
        let runner = runner.with_format_selection(FormatSelection::All);
        assert!(runner.prepare_execution(&tools).is_err());
        config.scope.exclude_binary = false;
        let registry = ToolRegistry::new(config, Some(dir.path())).unwrap();
        let runner = ToolRunner::new(&registry)
            .with_working_dir(dir.path())
            .with_planned_files(BTreeMap::from([(
                "prettier".into(),
                BTreeSet::from([PathBuf::from("missing.js")]),
            )]));
        let prepared = runner
            .prepare_execution(&[registry.get("prettier").unwrap()])
            .unwrap();
        assert_eq!(prepared.inventory_diagnostics.binary_files_probed, 0);
    }

    #[cfg(feature = "tools-tui")]
    #[test]
    fn tui_panes_exclude_empty_effective_assignments() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ToolsConfig::default();
        for name in ["rustfmt", "prettier"] {
            let executable = dir.path().join(name);
            std::fs::write(&executable, "").unwrap();
            config
                .executables
                .insert(name.to_string(), executable.to_string_lossy().to_string());
        }
        let registry = ToolRegistry::new(config, Some(dir.path())).unwrap();
        let rustfmt = registry.get("rustfmt").unwrap();
        let prettier = registry.get("prettier").unwrap();
        let runner = ToolRunner::new(&registry).with_planned_files(BTreeMap::from([
            ("rustfmt".to_string(), BTreeSet::new()),
            (
                "prettier".to_string(),
                BTreeSet::from([PathBuf::from("index.js")]),
            ),
        ]));
        assert_eq!(
            runner.tui_tool_metadata(&[rustfmt, prettier]),
            vec![(prettier.name.clone(), prettier.display_name.clone())]
        );
        let runner =
            runner.with_format_selection(FormatSelection::Files(BTreeSet::from([PathBuf::from(
                "other.rs",
            )])));
        assert_eq!(runner.tui_tool_metadata(&[rustfmt, prettier]).len(), 0);
        assert_eq!(
            ToolRunner::new(&registry)
                .tui_tool_metadata(&[rustfmt])
                .len(),
            1
        );
    }

    #[cfg(all(feature = "format", feature = "tools-tui"))]
    #[test]
    fn tui_non_tui_and_json_paths_report_the_same_plan_metadata() {
        let dir = temp_dir("clippier-tui-selection-parity");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"selection-parity\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn selected() {}\n").unwrap();
        std::fs::write(dir.join("src/unselected.rs"), "pub fn unselected() {}\n").unwrap();
        let registry = ToolRegistry::new(ToolsConfig::default(), Some(&dir)).unwrap();
        let plan = ToolPlan {
            tools: vec![crate::tools::PlannedTool {
                name: "rustfmt".to_string(),
                evidence: crate::tools::SelectionEvidence {
                    kind: crate::tools::SelectionEvidenceKind::Manifest,
                    path: PathBuf::from("Cargo.toml"),
                },
                files: BTreeSet::from([
                    PathBuf::from("src/lib.rs"),
                    PathBuf::from("src/unselected.rs"),
                ]),
                format_extensions: BTreeSet::from(["rs".to_string()]),
                format_order: Some(10),
            }],
            unavailable: vec!["taplo".to_string()],
            effective_extensions: std::collections::BTreeMap::new(),
            automatic_exclusions: Vec::new(),
            diagnostics: crate::tools::InventoryDiagnostics::default(),
            ..ToolPlan::default()
        };
        let warnings = vec!["WARNING: configured formatter overlap".to_string()];
        let runner = ToolRunner::new(&registry)
            .with_working_dir(&dir)
            .with_tool_plan(&plan)
            .with_overlap_warnings(warnings)
            .with_format_selection(FormatSelection::Files(BTreeSet::from([PathBuf::from(
                "src/lib.rs",
            )])));

        let normal = runner.run_specific(&["rustfmt"], &[], true).unwrap();
        assert_eq!(
            runner.scoped_files_for(registry.get("rustfmt").unwrap()),
            Some(vec!["src/lib.rs".to_string()])
        );
        let tui = runner
            .run_specific_with_tui(&["rustfmt"], &[], true)
            .unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&results_to_json(&normal).unwrap()).unwrap();

        assert_eq!(normal.selected_file_count, Some(1));
        assert_eq!(tui.selected_file_count, normal.selected_file_count);
        assert_eq!(tui.selection_fallback, normal.selection_fallback);
        assert_eq!(tui.execution_modes, normal.execution_modes);
        assert_eq!(tui.selection_evidence, normal.selection_evidence);
        assert_eq!(tui.formatter_ownership, normal.formatter_ownership);
        assert_eq!(tui.format_order, normal.format_order);
        assert_eq!(tui.automatic_exclusions, normal.automatic_exclusions);
        assert_eq!(tui.unavailable_tools, normal.unavailable_tools);
        assert_eq!(tui.overlap_warnings, normal.overlap_warnings);
        assert_eq!(json["selection"]["file_count"], 1);
        assert_eq!(json["plan"]["execution_modes"]["rustfmt"], "cargo");
        assert_eq!(
            json["plan"]["selection_evidence"]["rustfmt"],
            "Manifest:Cargo.toml"
        );
        assert_eq!(json["plan"]["formatter_ownership"]["rustfmt"][0], "rs");
        assert_eq!(json["plan"]["format_order"]["rustfmt"], 10);
        assert_eq!(json["plan"]["unavailable_tools"][0], "taplo");
        assert_eq!(
            json["plan"]["overlap_warnings"][0],
            "WARNING: configured formatter overlap"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn json_results_include_bounded_selection_metadata() {
        let results = AggregatedResults {
            output_presented: false,
            results: Vec::new(),
            total_duration: Duration::ZERO,
            success_count: 0,
            failure_count: 0,
            selected_file_count: Some(3),
            selection_fallback: false,
            execution_modes: BTreeMap::from([("prettier".to_string(), "binary".to_string())]),
            selection_evidence: BTreeMap::from([(
                "prettier".to_string(),
                "NativeConfig:.prettierrc".to_string(),
            )]),
            formatter_ownership: BTreeMap::from([(
                "prettier".to_string(),
                BTreeSet::from(["md".to_string()]),
            )]),
            format_order: BTreeMap::from([("prettier".to_string(), 10)]),
            planned_file_counts: BTreeMap::from([("prettier".to_string(), 3)]),
            inventory_diagnostics: crate::tools::InventoryDiagnostics {
                recursive_walks: 1,
                files_indexed: 3,
                files_assigned: 3,
                ..Default::default()
            },
            automatic_exclusions: vec!["node_modules/**".to_string()],
            unavailable_tools: vec!["dprint".to_string()],
            overlap_warnings: vec!["WARNING: formatter overlap".to_string()],
        };
        let output = results_to_json(&results).unwrap();
        let value: serde_json::Value = serde_json::from_str(&output).unwrap();

        assert_eq!(value["selection"]["mode"], "files");
        assert_eq!(value["selection"]["file_count"], 3);
        assert!(value.get("files").is_none());
        assert_eq!(value["plan"]["execution_modes"]["prettier"], "binary");
        assert_eq!(
            value["plan"]["selection_evidence"]["prettier"],
            "NativeConfig:.prettierrc"
        );
        assert_eq!(value["plan"]["formatter_ownership"]["prettier"][0], "md");
        assert_eq!(value["plan"]["format_order"]["prettier"], 10);
        assert_eq!(value["plan"]["planned_file_counts"]["prettier"], 3);
        assert_eq!(value["plan"]["inventory"]["recursive_walks"], 1);
        assert_eq!(value["plan"]["inventory"]["files_indexed"], 3);
        assert_eq!(value["plan"]["inventory"]["files_assigned"], 3);
        assert_eq!(value["plan"]["automatic_exclusions"][0], "node_modules/**");
        assert_eq!(value["plan"]["unavailable_tools"][0], "dprint");
        assert_eq!(
            value["plan"]["overlap_warnings"][0],
            "WARNING: formatter overlap"
        );
    }

    #[cfg(all(feature = "format", unix))]
    #[test]
    fn atomic_source_replacement_preserves_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("clippier-atomic-rustfmt");
        let path = dir.join("source.rs");
        std::fs::write(&path, "fn before() {}\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();

        ToolRunner::write_formatted_source_atomically(&path, b"fn after() {}\n").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"fn after() {}\n");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    fn write_named_argument_capture_tool(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let executable = dir.join(format!("capture-args-{name}"));
        std::fs::write(
            &executable,
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/captured-{name}\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        executable
    }

    #[cfg(unix)]
    #[test]
    fn native_recursive_formatter_cannot_reintroduce_automatic_exclusions() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".terraform.lock.hcl"), "\n").unwrap();
        std::fs::write(root.path().join("main.tf"), "resource {}\n").unwrap();
        std::fs::create_dir(root.path().join(".terraform")).unwrap();
        std::fs::write(root.path().join(".terraform/generated.tf"), "generated\n").unwrap();
        let executable = write_named_argument_capture_tool(root.path(), "terraform");
        let mut config = ToolsConfig::default();
        config.executables.insert(
            "terraform".to_string(),
            executable.to_string_lossy().to_string(),
        );
        let registry = ToolRegistry::new(config, Some(root.path())).unwrap();
        let plan = crate::tools::plan_tools(&registry, &[ToolCapability::Format]).unwrap();
        assert_eq!(plan.names(), vec!["terraform"]);

        let results = ToolRunner::new(&registry)
            .with_working_dir(root.path())
            .with_tool_plan(&plan)
            .run_specific(&["terraform"], &[], false)
            .unwrap();
        assert!(results.all_success());
        let args = std::fs::read_to_string(root.path().join("captured-terraform")).unwrap();
        assert!(args.lines().any(|arg| arg == "fmt"));
        assert!(args.lines().any(|arg| arg == "main.tf"));
        assert!(!args.lines().any(|arg| arg == "-recursive"));
        assert!(
            !args
                .lines()
                .any(|arg| arg.contains(".terraform/generated.tf"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn automatic_ownership_prevents_competing_formatter_arguments() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("biome.json"), "{}\n").unwrap();
        std::fs::write(root.path().join(".prettierrc"), "{}\n").unwrap();
        std::fs::write(root.path().join("application.js"), "const value=1;\n").unwrap();
        std::fs::write(root.path().join("README.md"), "# Test\n").unwrap();

        let mut config = ToolsConfig::default();
        for name in ["biome", "prettier"] {
            let executable = write_named_argument_capture_tool(root.path(), name);
            config
                .executables
                .insert(name.to_string(), executable.to_string_lossy().to_string());
        }
        let registry = ToolRegistry::new(config, Some(root.path())).unwrap();
        let plan = crate::tools::plan_tools(&registry, &[ToolCapability::Format]).unwrap();
        let names = plan.names();
        assert_eq!(names, vec!["biome", "prettier"]);
        let name_refs = names.iter().map(String::as_str).collect::<Vec<_>>();

        let results = ToolRunner::new(&registry)
            .with_working_dir(root.path())
            .with_tool_plan(&plan)
            .run_specific(&name_refs, &[], false)
            .unwrap();
        assert!(results.all_success());

        let biome_args = std::fs::read_to_string(root.path().join("captured-biome")).unwrap();
        let prettier_args = std::fs::read_to_string(root.path().join("captured-prettier")).unwrap();
        assert!(biome_args.lines().any(|arg| arg == "application.js"));
        assert!(!prettier_args.lines().any(|arg| arg == "application.js"));
        assert!(prettier_args.lines().any(|arg| arg == "README.md"));
    }

    #[cfg(unix)]
    fn write_order_capture_tool(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let executable = dir.join(format!("capture-{name}"));
        std::fs::write(
            &executable,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--support-info\" ]; then printf '%s\\n' '{{\"languages\":[]}}'; exit 0; fi\nprintf '%s\\n' '{name}' >> \"$(dirname \"$0\")/execution-order\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        executable
    }

    #[cfg(unix)]
    fn ordered_markdown_pipeline(
        root: &Path,
        suppress_overlap: bool,
    ) -> (Vec<String>, Vec<String>) {
        let mut config = ToolsConfig::default();
        for (name, order) in [("dprint", 10), ("prettier", 20)] {
            let executable = write_order_capture_tool(root, name);
            config.tools.insert(
                name.to_string(),
                crate::tools::ToolPolicy {
                    mode: crate::tools::ToolSelectionMode::Enabled,
                    executable: Some(executable.to_string_lossy().to_string()),
                    format_extensions: BTreeSet::from(["md".to_string()]),
                    format_order: Some(order),
                    ..Default::default()
                },
            );
        }
        if suppress_overlap {
            config.overlap_warning_suppress = vec![crate::tools::OverlapWarningSuppressRule {
                capability: crate::tools::OverlapWarningCapability::Format,
                tools: vec!["dprint".to_string(), "prettier".to_string()],
                extensions: vec!["md".to_string()],
            }];
        }
        let registry = ToolRegistry::new(config, Some(root)).unwrap();
        let plan = crate::tools::plan_tools(&registry, &[ToolCapability::Format]).unwrap();
        let warnings = crate::tools::overlap_warnings_for_plan(
            &registry,
            &plan,
            &registry.config().overlap_warning_suppress,
        );
        let names = plan.names();
        let name_refs = names.iter().map(String::as_str).collect::<Vec<_>>();
        let results = ToolRunner::new(&registry)
            .with_working_dir(root)
            .with_tool_plan(&plan)
            .with_parallel(!plan.has_ordered_formatters())
            .run_specific(&name_refs, &[], false)
            .unwrap();
        assert!(results.all_success());
        let order = std::fs::read_to_string(root.join("execution-order"))
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        (order, warnings)
    }

    #[cfg(unix)]
    #[test]
    fn configured_pipeline_executes_in_order_and_suppression_changes_only_warnings() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("document.md"), "# test\n").unwrap();

        let (order, warnings) = ordered_markdown_pipeline(root.path(), false);
        assert_eq!(order, vec!["dprint", "prettier"]);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("dprint"));
        assert!(warnings[0].contains("prettier"));

        std::fs::remove_file(root.path().join("execution-order")).unwrap();
        let (suppressed_order, suppressed_warnings) = ordered_markdown_pipeline(root.path(), true);
        assert_eq!(suppressed_order, order);
        assert_eq!(suppressed_warnings.len(), 0);
    }

    #[cfg(unix)]
    fn write_argument_capture_tool(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let executable = dir.join("capture-tool");
        std::fs::write(
            &executable,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/captured-args\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        executable
    }

    #[cfg(unix)]
    fn run_dprint_argument_capture(root: &Path, include: Vec<String>) -> Vec<String> {
        let executable = write_argument_capture_tool(root);
        let mut config = ToolsConfig::default();
        config.tools.insert(
            "dprint".to_string(),
            crate::tools::ToolPolicy {
                executable: Some(executable.to_string_lossy().to_string()),
                include,
                ..Default::default()
            },
        );
        let registry = ToolRegistry::new(config, Some(root)).unwrap();
        let plan = crate::tools::plan_tools(&registry, &[ToolCapability::Format]).unwrap();
        assert_eq!(plan.names(), vec!["dprint"]);
        let results = ToolRunner::new(&registry)
            .with_working_dir(root)
            .with_tool_plan(&plan)
            .run_specific(&["dprint"], &[], false)
            .unwrap();
        assert!(results.all_success());
        std::fs::read_to_string(root.join("captured-args"))
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn automatic_exclusion_and_explicit_reinclusion_reach_actual_tool_arguments() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("package.json"), "{}\n").unwrap();
        std::fs::write(root.path().join("dprint.json"), "{}\n").unwrap();
        std::fs::write(root.path().join("source.json"), "{}\n").unwrap();
        std::fs::create_dir(root.path().join("node_modules")).unwrap();
        std::fs::write(root.path().join("node_modules/dependency.json"), "{}\n").unwrap();

        let excluded_args = run_dprint_argument_capture(root.path(), Vec::new());
        assert!(excluded_args.contains(&"source.json".to_string()));
        assert!(!excluded_args.iter().any(|arg| arg.contains("node_modules")));

        let reincluded_args =
            run_dprint_argument_capture(root.path(), vec!["node_modules/**".to_string()]);
        assert!(
            reincluded_args.contains(&"node_modules/dependency.json".to_string()),
            "explicit profile re-inclusion did not reach execution: {reincluded_args:?}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn black_validates_the_git_intersected_batch_before_invocation() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let executable = write_argument_capture_tool(dir);
        std::fs::create_dir(dir.join("nested")).unwrap();
        std::fs::write(
            dir.join("pyproject.toml"),
            "[tool.black]\nline-length = 88\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("nested/pyproject.toml"),
            "[tool.black]\nline-length = 100\n",
        )
        .unwrap();
        std::fs::write(dir.join("root.py"), "value = 1\n").unwrap();
        std::fs::write(dir.join("nested/selected.py"), "value = 2\n").unwrap();
        let mut config = ToolsConfig::default();
        config
            .executables
            .insert("black".into(), executable.to_string_lossy().into_owned());
        let registry = ToolRegistry::new(config, Some(dir)).unwrap();
        let names = vec!["black".into()];
        let mut inventory = crate::tools::RepositoryDiscovery::explicit_inventory(
            &registry,
            &[ToolCapability::Format],
            &names,
        )
        .unwrap();
        let plan = crate::tools::RepositoryDiscovery::explicit_plan(
            &registry,
            &[ToolCapability::Format],
            &names,
            &mut inventory,
        )
        .unwrap();
        let runner = ToolRunner::new(&registry).with_tool_plan(&plan);
        // The complete planned batch shares the original root, but selecting
        // only the nested file would make Black discover a different config.
        let error = runner
            .clone()
            .with_format_selection(FormatSelection::Files(BTreeSet::from([PathBuf::from(
                "nested/selected.py",
            )])))
            .run_specific(&["black"], &[], false)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("selected filename batch changes project root/config")
        );
        assert!(!dir.join("captured-args").exists());
        let result = runner
            .with_format_selection(FormatSelection::Files(BTreeSet::from([PathBuf::from(
                "root.py",
            )])))
            .run_specific(&["black"], &[], false)
            .unwrap();
        assert!(result.all_success());
        let args = std::fs::read_to_string(dir.join("captured-args")).unwrap();
        assert!(args.lines().any(|arg| arg == "root.py"));
        assert!(!args.contains("nested/selected.py"));
    }

    #[test]
    #[cfg(unix)]
    fn ruff_format_check_preserves_operation_and_capability_exclusions() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let executable = write_argument_capture_tool(dir);
        std::fs::write(
            dir.join("ruff.toml"),
            "[format]\nexclude = ['format_only.py']\n[lint]\nexclude = ['lint_only.py']\n",
        )
        .unwrap();
        for file in ["keep.py", "format_only.py", "lint_only.py"] {
            std::fs::write(dir.join(file), "value = 1\n").unwrap();
        }
        let mut config = ToolsConfig {
            skip: crate::tools::TOOL_CATALOG
                .iter()
                .filter(|entry| entry.name != "ruff")
                .map(|entry| entry.name.to_owned())
                .collect(),
            ..ToolsConfig::default()
        };
        config
            .executables
            .insert("ruff".into(), executable.to_string_lossy().into_owned());
        let registry = ToolRegistry::new(config, Some(dir)).unwrap();
        let names = vec!["ruff".into()];
        let mut inventory = crate::tools::RepositoryDiscovery::explicit_inventory(
            &registry,
            &[ToolCapability::Format],
            &names,
        )
        .unwrap();
        let plan = crate::tools::RepositoryDiscovery::explicit_plan(
            &registry,
            &[ToolCapability::Format],
            &names,
            &mut inventory,
        )
        .unwrap();
        assert!(plan.capability_files["ruff:format"].contains(Path::new("lint_only.py")));
        assert!(!plan.capability_files["ruff:format"].contains(Path::new("format_only.py")));
        let result = ToolRunner::new(&registry)
            .with_tool_plan(&plan)
            .run_specific(&["ruff"], &[], true)
            .unwrap();
        assert!(result.all_success());
        let args = std::fs::read_to_string(dir.join("captured-args")).unwrap();
        assert!(args.lines().any(|arg| arg == "format"));
        assert!(args.lines().any(|arg| arg == "--check"));
        assert!(!args.lines().any(|arg| arg == "check"));
        assert!(args.lines().any(|arg| arg == "lint_only.py"));
        assert!(!args.lines().any(|arg| arg == "format_only.py"));

        let lint = ToolRunner::new(&registry).run_linters(&[]).unwrap();
        assert!(lint.all_success());
        let args = std::fs::read_to_string(dir.join("captured-args")).unwrap();
        assert!(args.lines().any(|arg| arg == "check"));
        assert!(!args.lines().any(|arg| arg == "format"));
        assert!(args.lines().any(|arg| arg == "format_only.py"));
        assert!(!args.lines().any(|arg| arg == "lint_only.py"));
    }

    #[test]
    #[cfg(unix)]
    fn file_oriented_low_level_execution_resolves_a_safe_native_plan() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let executable = write_argument_capture_tool(dir);
        std::fs::write(
            dir.join("dprint.json"),
            r#"{"includes":["**/*.json"],"excludes":["private.json","dprint.json"]}"#,
        )
        .unwrap();
        std::fs::write(dir.join("source.json"), "{}\n").unwrap();
        std::fs::write(dir.join("private.json"), b"\0excluded binary").unwrap();
        let mut config = ToolsConfig::default();
        config.executables.insert(
            "dprint".to_string(),
            executable.to_string_lossy().to_string(),
        );
        let registry = ToolRegistry::new(config, Some(dir)).unwrap();
        let results = ToolRunner::new(&registry)
            .with_working_dir(dir)
            .run_specific(&["dprint"], &[], false)
            .unwrap();
        assert!(results.all_success());
        assert_eq!(results.planned_file_counts["dprint"], 1);
        assert_eq!(results.inventory_diagnostics.recursive_walks, 1);
        assert_eq!(results.inventory_diagnostics.binary_files_probed, 1);
        assert_eq!(results.inventory_diagnostics.binary_files_excluded, 0);
        let args = std::fs::read_to_string(dir.join("captured-args")).unwrap();
        assert!(args.lines().any(|arg| arg == "source.json"));
        assert!(!args.contains("private.json"));
        assert!(!args.lines().any(|arg| arg == "."));

        std::fs::remove_file(dir.join("captured-args")).unwrap();
        std::fs::write(dir.join("dprint.json"), r#"{"includes":[]}"#).unwrap();
        let probes_before_empty = registry
            .diagnostics_handle()
            .lock()
            .unwrap()
            .binary_files_probed;
        let empty = ToolRunner::new(&registry)
            .with_working_dir(dir)
            .run_specific(&["dprint"], &[], false)
            .unwrap();
        assert!(empty.all_success());
        assert_eq!(empty.planned_file_counts["dprint"], 0);
        assert_eq!(
            empty.inventory_diagnostics.binary_files_probed,
            probes_before_empty
        );
        assert!(!dir.join("captured-args").exists());
    }

    #[test]
    fn selected_files_are_filtered_by_extension_and_global_exclusions() {
        let dir = temp_dir("clippier-selected-scope");
        std::fs::create_dir_all(dir.join("generated")).unwrap();
        std::fs::write(dir.join("included.json"), "{}\n").unwrap();
        std::fs::write(dir.join("other.rs"), "fn other() {}\n").unwrap();
        std::fs::write(dir.join("generated/excluded.json"), "{}\n").unwrap();
        let mut config = ToolsConfig::default();
        config.scope.exclude = vec!["/generated/**".to_string()];
        config.scope_base = Some(dir.clone());
        let registry = ToolRegistry::new(config, Some(&dir)).unwrap();
        let runner = ToolRunner::new(&registry)
            .with_working_dir(&dir)
            .with_format_selection(FormatSelection::Files(BTreeSet::from([
                PathBuf::from("included.json"),
                PathBuf::from("other.rs"),
                PathBuf::from("generated/excluded.json"),
            ])));
        let tool = Tool::new(
            "dprint",
            "Dprint",
            "dprint",
            ToolKind::Binary,
            vec![ToolCapability::Format],
            vec!["check".to_string()],
            vec!["fmt".to_string()],
        );

        assert_eq!(
            runner.scoped_file_args(&tool),
            Some(vec!["included.json".to_string()])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn new_file_scoped_integrations_exclude_unplanned_files() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ToolRegistry::new(ToolsConfig::default(), Some(dir.path())).unwrap();
        for (name, extension) in [
            ("flake8", "py"),
            ("ty", "py"),
            ("yapf", "py"),
            ("autopep8", "py"),
            ("phpstan", "php"),
            ("phpcs", "php"),
            ("google-java-format", "java"),
            ("vale", "rst"),
            ("codespell", "md"),
            ("cspell", "ts"),
        ] {
            let included = format!("included.{extension}");
            std::fs::write(dir.path().join(&included), "").unwrap();
            let runner = ToolRunner::new(&registry)
                .with_working_dir(dir.path())
                .with_format_selection(FormatSelection::Files(BTreeSet::from([PathBuf::from(
                    &included,
                )])));
            let tool = tool_catalog_entry(name).unwrap().tool();
            assert_eq!(
                runner.scoped_file_args(&tool),
                Some(vec![included]),
                "{name}"
            );
        }
    }

    #[test]
    #[cfg(feature = "tools-tui")]
    fn language_commands_preserve_mode_and_replace_repository_argument() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ToolRegistry::new(ToolsConfig::default(), Some(dir.path())).unwrap();
        for (name, extension, check_prefix, format_prefix) in [
            ("zig", "zon", vec!["fmt", "--check"], vec!["fmt"]),
            (
                "ormolu",
                "hs",
                vec!["--mode", "check"],
                vec!["--mode", "inplace"],
            ),
            (
                "fourmolu",
                "hs",
                vec!["--mode", "check"],
                vec!["--mode", "inplace"],
            ),
            (
                "scalafmt",
                "scala",
                vec!["--test", "--non-interactive"],
                vec!["--non-interactive"],
            ),
            ("hlint", "lhs", vec![], vec![]),
        ] {
            let file = format!("input.{extension}");
            std::fs::write(dir.path().join(&file), "").unwrap();
            let runner = ToolRunner::new(&registry)
                .with_working_dir(dir.path())
                .with_format_selection(FormatSelection::Files(BTreeSet::from([PathBuf::from(
                    &file,
                )])));
            let tool = tool_catalog_entry(name).unwrap().tool();
            for (check, prefix) in [(true, check_prefix), (false, format_prefix)] {
                if !check && name == "hlint" {
                    assert!(
                        runner
                            .build_command_parts(&tool, false, Some(dir.path()))
                            .is_none()
                    );
                    continue;
                }
                let (binary, args, warnings) = runner
                    .build_command_parts(&tool, check, Some(dir.path()))
                    .unwrap();
                let mut expected = prefix.into_iter().map(str::to_owned).collect::<Vec<_>>();
                expected.push(file.clone());
                assert_eq!(binary, name);
                assert_eq!(args, expected, "{name} check={check}");
                assert_eq!(warnings.len(), 0);
            }
        }
    }

    #[test]
    fn buf_adapter_uses_local_source_and_explicit_path_filters() {
        let tool = tool_catalog_entry("buf").unwrap().tool();
        let files = vec![
            "api/a.proto".to_owned(),
            "api/path with spaces.proto".to_owned(),
        ];
        for mut args in [tool.check_args.clone(), tool.format_args.clone()] {
            let prefix = args.clone();
            ToolRunner::replace_default_path_args(&tool, &mut args, &files);
            let mut expected = prefix;
            for file in &files {
                expected.extend(["--path".to_owned(), file.clone()]);
            }
            assert_eq!(args, expected);
            assert_eq!(args.iter().filter(|arg| *arg == ".").count(), 1);
        }
    }

    #[test]
    fn additional_formatter_commands_have_nonwriting_checks_and_scoped_writes() {
        for (name, check, write) in [
            ("fish_indent", "--check", "--write"),
            ("jsonnetfmt", "--test", "--in-place"),
            ("typstyle", "--check", "--inplace"),
        ] {
            let tool = tool_catalog_entry(name).unwrap().tool();
            let files = vec!["selected file".to_owned()];
            let mut args = tool.check_args.clone();
            ToolRunner::replace_default_path_args(&tool, &mut args, &files);
            assert_eq!(args, vec![check.to_owned(), files[0].clone()]);
            let mut args = tool.format_args.clone();
            ToolRunner::replace_default_path_args(&tool, &mut args, &files);
            assert_eq!(args, vec![write.to_owned(), files[0].clone()]);
        }
    }

    #[test]
    fn buf_lint_and_cppcheck_commands_preserve_failure_and_scope_semantics() {
        let files = vec!["api/selected.proto".to_owned()];
        let tool = tool_catalog_entry("buf-lint").unwrap().tool();
        let mut args = tool.check_args.clone();
        ToolRunner::replace_default_path_args(&tool, &mut args, &files);
        assert_eq!(args, ["lint", ".", "--path", "api/selected.proto"]);
        assert_eq!(tool.format_args.len(), 0);
        let tool = tool_catalog_entry("cppcheck").unwrap().tool();
        let mut args = tool.check_args.clone();
        ToolRunner::replace_default_path_args(&tool, &mut args, &["src/selected.cpp".to_owned()]);
        assert_eq!(args, ["--error-exitcode=1", "src/selected.cpp"]);
        assert_eq!(tool.format_args.len(), 0);
    }

    #[test]
    fn elm_standard_and_rumdl_command_modes_are_scoped() {
        for (name, check, write) in [
            ("elm-format", "--validate", Some("--yes")),
            ("standard", ".", None),
            ("rumdl", "check", Some("fmt")),
        ] {
            let tool = tool_catalog_entry(name).unwrap().tool();
            let files = vec!["selected file".to_owned()];
            let mut args = tool.check_args.clone();
            ToolRunner::replace_default_path_args(&tool, &mut args, &files);
            let mut expected = if check == "." {
                vec![]
            } else {
                vec![check.to_owned()]
            };
            expected.extend(files.clone());
            assert_eq!(args, expected);
            if let Some(write) = write {
                let mut args = tool.format_args.clone();
                ToolRunner::replace_default_path_args(&tool, &mut args, &files);
                assert_eq!(args, vec![write.to_owned(), files[0].clone()]);
            } else {
                assert_eq!(tool.format_args.len(), 0);
            }
        }
    }

    #[test]
    fn r_lua_and_sql_commands_pass_only_selected_files() {
        for (name, prefix) in [
            ("air", vec!["format", "--check"]),
            ("selene", vec![]),
            ("squawk", vec![]),
        ] {
            let tool = tool_catalog_entry(name).unwrap().tool();
            let mut args = tool.check_args.clone();
            ToolRunner::replace_default_path_args(&tool, &mut args, &["selected file".to_owned()]);
            let mut expected = prefix.into_iter().map(str::to_owned).collect::<Vec<_>>();
            expected.push("selected file".to_owned());
            assert_eq!(args, expected);
            if name == "air" {
                let mut args = tool.format_args.clone();
                ToolRunner::replace_default_path_args(&tool, &mut args, &["analysis.R".to_owned()]);
                assert_eq!(args, ["format", "analysis.R"]);
            } else {
                assert_eq!(tool.format_args.len(), 0);
            }
        }
    }

    #[test]
    fn go_format_checks_fail_on_listed_files_but_writes_do_not() {
        for name in ["gofmt", "gofumpt", "goimports"] {
            let tool = tool_catalog_entry(name).unwrap().tool();
            assert!(!ToolRunner::command_succeeded(
                &tool,
                true,
                true,
                "src/main.go\n"
            ));
            assert!(ToolRunner::command_succeeded(&tool, true, true, ""));
            assert!(ToolRunner::command_succeeded(
                &tool,
                false,
                true,
                "src/main.go\n"
            ));
            assert!(!ToolRunner::command_succeeded(&tool, true, false, ""));
            let mut args = tool.check_args.clone();
            ToolRunner::replace_default_path_args(&tool, &mut args, &["src/main.go".to_owned()]);
            assert_eq!(args, ["-l", "src/main.go"]);
        }
        let tool = tool_catalog_entry("eslint").unwrap().tool();
        assert!(ToolRunner::command_succeeded(
            &tool,
            true,
            true,
            "informational output"
        ));
    }

    #[test]
    fn dotnet_formatter_uses_workspace_includes_and_disables_restore() {
        let tool = tool_catalog_entry("dotnet-format").unwrap().tool();
        let files = vec!["src/One.cs".to_owned(), "src/Two words.vb".to_owned()];
        for (check, mut args) in [
            (true, tool.check_args.clone()),
            (false, tool.format_args.clone()),
        ] {
            ToolRunner::replace_default_path_args(&tool, &mut args, &files);
            let mut expected = vec!["format", "whitespace", "--no-restore"];
            if check {
                expected.push("--verify-no-changes");
            }
            expected.extend(["--include", "src/One.cs", "src/Two words.vb"]);
            assert_eq!(args, expected);
        }
    }

    #[test]
    fn zizmor_command_is_offline_strict_and_explicitly_scoped() {
        let tool = tool_catalog_entry("zizmor").unwrap().tool();
        let mut args = tool.check_args.clone();
        ToolRunner::replace_default_path_args(
            &tool,
            &mut args,
            &[
                ".github/workflows/ci.yml".to_owned(),
                "action.yaml".to_owned(),
            ],
        );
        assert_eq!(
            args,
            [
                "--offline",
                "--strict-collection",
                ".github/workflows/ci.yml",
                "action.yaml"
            ]
        );
        assert_eq!(tool.format_args.len(), 0);
    }

    #[test]
    fn directory_grouping_uses_catalog_filter_syntax() {
        let alternate = ToolRunner::directory_groups(&["src/input.ext".to_owned()], "--selected=");
        assert_eq!(alternate[Path::new("src")], ["--selected=input.ext"]);
        let modules = ToolRunner::directory_groups(
            &[
                "main.tf".to_owned(),
                "modules/a/main.tf".to_owned(),
                "modules/a/outputs.tf".to_owned(),
                "modules/b/main.tf".to_owned(),
            ],
            "--filter=",
        );
        assert_eq!(modules.len(), 3);
        assert_eq!(
            modules[Path::new("modules/a")],
            ["--filter=main.tf", "--filter=outputs.tf"]
        );
        assert_eq!(modules[Path::new("")], ["--filter=main.tf"]);
        assert!(ToolRunner::directory_groups(&[], "--filter=").is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn captured_process_drains_both_pipes_and_cancels_running_child() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "i=0; while [ $i -lt 10000 ]; do echo stdout; echo stderr >&2; i=$((i+1)); done",
        ]);
        let output = ToolRunner::capture_process(&mut command, &|| false).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 70000);
        assert_eq!(output.stderr.len(), 70000);
        let start = Instant::now();
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 30"]);
        let error = ToolRunner::capture_process(&mut command, &|| {
            start.elapsed() >= Duration::from_millis(100)
        })
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
        assert!(start.elapsed() < Duration::from_secs(5));
        let mut command = Command::new("does-not-exist-clippier-test");
        assert_eq!(
            ToolRunner::capture_process(&mut command, &|| true)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::Interrupted
        );
    }

    #[test]
    #[cfg(unix)]
    fn streaming_sink_receives_both_pipes_before_process_exits() {
        let stdout = std::sync::Mutex::new(Vec::new());
        let stderr = std::sync::Mutex::new(Vec::new());
        let started = Instant::now();
        let mut command = Command::new("sh");
        command.args(["-c", "printf out; printf err >&2; exec sleep 30"]);
        let result = ToolRunner::execute_process(
            &mut command,
            &|| {
                started.elapsed() > Duration::from_secs(3)
                    || (!stdout.lock().unwrap().is_empty() && !stderr.lock().unwrap().is_empty())
            },
            &|is_stderr, bytes| {
                if is_stderr {
                    stderr.lock().unwrap().extend_from_slice(bytes);
                } else {
                    stdout.lock().unwrap().extend_from_slice(bytes);
                }
            },
        );
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        assert_eq!(*stdout.lock().unwrap(), b"out");
        assert_eq!(*stderr.lock().unwrap(), b"err");
    }

    #[test]
    #[cfg(unix)]
    fn cancellation_closes_descendant_pipes_even_after_parent_exits() {
        for script in ["sleep 3 & wait", "sleep 3 & exit 0"] {
            let start = Instant::now();
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let error = ToolRunner::capture_process(&mut command, &|| {
                start.elapsed() >= Duration::from_millis(100)
            })
            .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "descendant retained pipes: {script}"
            );
        }
    }

    /// A root workspace (edition 2021) that excludes `sim`, a separate edition-2024 workspace
    /// whose member inherits its edition; `scripts/loose.rs` belongs to no package, beside a
    /// `rustfmt.toml` choosing 2024. `async fn` fails to parse as edition 2015.
    #[cfg(feature = "format")]
    fn nested_workspace_fixture(prefix: &str) -> PathBuf {
        let dir = temp_dir(prefix);
        let write = |path: &str, contents: &str| {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        };
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\"]\nexclude = [\"sim\"]\nresolver = \"2\"\n",
        );
        write(
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write("app/src/lib.rs", "pub fn app() {}\n");
        write(
            "sim/Cargo.toml",
            "[workspace]\nmembers = [\"inner\"]\nresolver = \"3\"\n[workspace.package]\nedition = \"2024\"\n",
        );
        write(
            "sim/inner/Cargo.toml",
            "[package]\nname = \"inner\"\nversion = \"0.1.0\"\nedition = { workspace = true }\n",
        );
        write("sim/inner/src/lib.rs", "pub async fn inner() {}\n");
        write("rustfmt.toml", "edition = \"2024\"\n");
        write("scripts/loose.rs", "pub async fn loose() {}\n");
        dir.canonicalize().unwrap()
    }

    #[test]
    #[cfg(feature = "format")]
    fn files_outside_the_root_workspace_take_their_own_workspace_edition() {
        let dir = nested_workspace_fixture("clippier-nested-edition");
        let root = ToolRunner::cargo_metadata(&dir, &|| false).unwrap();
        let mut cache = BTreeMap::new();
        let edition = |path: &str, cache: &mut _| {
            let file = dir.join(path);
            ToolRunner::owning_package_edition(&root, &file)
                .or_else(|| ToolRunner::nested_workspace_edition(&file, cache, &|| false))
        };

        assert_eq!(
            edition("app/src/lib.rs", &mut cache).as_deref(),
            Some("2021")
        );
        assert_eq!(
            edition("sim/inner/src/lib.rs", &mut cache).as_deref(),
            Some("2024")
        );
        assert_eq!(edition("scripts/loose.rs", &mut cache), None);
        // One read per workspace asked: the nested one, and the root's for the loose file.
        assert_eq!(cache.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(feature = "format")]
    fn selected_rustfmt_formats_nested_workspaces_and_packageless_files() {
        let dir = nested_workspace_fixture("clippier-nested-rustfmt");
        let files = ["app/src/lib.rs", "sim/inner/src/lib.rs", "scripts/loose.rs"];
        let registry = ToolRegistry::new(ToolsConfig::default(), Some(&dir)).unwrap();
        let plan = ToolPlan {
            tools: vec![crate::tools::PlannedTool {
                name: "rustfmt".to_string(),
                evidence: crate::tools::SelectionEvidence {
                    kind: crate::tools::SelectionEvidenceKind::Manifest,
                    path: PathBuf::from("Cargo.toml"),
                },
                files: files.iter().map(PathBuf::from).collect(),
                format_extensions: BTreeSet::from(["rs".to_string()]),
                format_order: Some(10),
            }],
            ..ToolPlan::default()
        };
        let runner = ToolRunner::new(&registry)
            .with_working_dir(&dir)
            .with_tool_plan(&plan)
            .with_format_selection(FormatSelection::Files(
                files.iter().map(PathBuf::from).collect(),
            ));

        let results = runner.run_specific(&["rustfmt"], &[], true).unwrap();
        let rustfmt = &results.results[0];
        assert!(
            rustfmt.success,
            "rustfmt failed: {}{}",
            rustfmt.stdout, rustfmt.stderr
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(feature = "format")]
    fn cargo_metadata_respects_cancellation_and_parses_real_workspace() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("Cargo.toml"), "[package]\nname = \"metadata_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n").unwrap();
        std::fs::write(root.path().join("src/lib.rs"), "").unwrap();
        assert!(
            ToolRunner::cargo_metadata(root.path(), &|| true)
                .unwrap_err()
                .contains("cancelled")
        );
        let metadata = ToolRunner::cargo_metadata(root.path(), &|| false).unwrap();
        assert_eq!(metadata.packages.len(), 1);
        assert_eq!(metadata.packages[0].edition.to_string(), "2021");
        std::fs::write(root.path().join("Cargo.toml"), "invalid toml").unwrap();
        assert!(ToolRunner::cargo_metadata(root.path(), &|| false).is_err());
    }

    #[test]
    #[cfg(feature = "tools-tui")]
    fn event_reader_retries_interruptions_and_reports_io_failures() {
        struct FailingReader {
            interrupted: bool,
        }
        impl std::io::Read for FailingReader {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                if self.interrupted {
                    Err(std::io::ErrorKind::BrokenPipe.into())
                } else {
                    self.interrupted = true;
                    Err(std::io::ErrorKind::Interrupted.into())
                }
            }
        }
        let (tx, _) = mpsc::channel();
        let output = Arc::new(Mutex::new(Vec::new()));
        let error = ToolRunner::pump_stream_events(
            FailingReader { interrupted: false },
            &tx,
            "test",
            false,
            &output,
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[test]
    #[cfg(unix)]
    fn failed_reader_terminates_child_and_drains_other_pipe() {
        for panic_reader in [false, true] {
            let mut command = Command::new("sh");
            command.args(["-c", "exec sleep 3"]);
            let start = Instant::now();
            let error = ToolRunner::execute_process_with_readers(
                &mut command,
                &|| false,
                move |_pipe| {
                    assert!(!panic_reader, "injected reader panic");
                    Err(std::io::ErrorKind::BrokenPipe.into())
                },
                |pipe| ToolRunner::drain_process_pipe(pipe, true, &|_, _| {}),
            )
            .unwrap_err();
            assert!(start.elapsed() < Duration::from_secs(2));
            if panic_reader {
                assert!(error.to_string().contains("reader panicked"));
            } else {
                assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
            }
        }
    }

    #[test]
    fn selected_files_apply_per_tool_include_and_exclude_policy() {
        let dir = temp_dir("clippier-per-tool-scope");
        std::fs::create_dir_all(dir.join("src/generated")).unwrap();
        std::fs::write(dir.join("src/included.json"), "{}\n").unwrap();
        std::fs::write(dir.join("outside.json"), "{}\n").unwrap();
        std::fs::write(dir.join("src/generated/excluded.json"), "{}\n").unwrap();
        let mut config = ToolsConfig {
            scope_base: Some(dir.clone()),
            ..Default::default()
        };
        config.tools.insert(
            "dprint".to_string(),
            crate::tools::ToolPolicy {
                include: vec!["src/**".to_string()],
                exclude: vec!["src/generated/**".to_string()],
                ..Default::default()
            },
        );
        let registry = ToolRegistry::new(config, Some(&dir)).unwrap();
        let runner = ToolRunner::new(&registry)
            .with_working_dir(&dir)
            .with_format_selection(FormatSelection::Files(BTreeSet::from([
                PathBuf::from("src/included.json"),
                PathBuf::from("outside.json"),
                PathBuf::from("src/generated/excluded.json"),
            ])));
        let tool = Tool::new(
            "dprint",
            "Dprint",
            "dprint",
            ToolKind::Binary,
            vec![ToolCapability::Format],
            vec!["check".to_string()],
            vec!["fmt".to_string()],
        );

        assert_eq!(
            runner.scoped_file_args(&tool),
            Some(vec!["src/included.json".to_string()])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(feature = "md")]
    #[test]
    fn bundled_markdown_checks_and_formats_without_a_workspace() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("guide.md");
        std::fs::write(&source, "#   Guide\n").unwrap();
        let registry = ToolRegistry::new(ToolsConfig::default(), Some(root.path())).unwrap();
        let mut tool = registry.get("clippier_md").unwrap().clone();
        // Exercise the built-in path even when a standalone binary is installed.
        tool.kind = ToolKind::BuiltinMarkdown;
        tool.detected_path = None;
        let runner = ToolRunner::new(&registry).with_working_dir(root.path());
        let check = runner.run_single_tool(&tool, true);
        assert!(!check.success);
        assert_eq!(check.exit_code, Some(1));
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "#   Guide\n");
        assert!(runner.run_single_tool(&tool, false).success);
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "# Guide\n");
        assert!(runner.run_single_tool(&tool, true).success);
        assert!(!root.path().join("Cargo.toml").exists());
    }

    #[test]
    fn clippier_md_binary_commands_use_scoped_files_without_cargo() {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("clippier-md");
        std::fs::write(&executable, "").unwrap();
        std::fs::write(root.path().join("guide.md"), "# Guide\n").unwrap();
        let mut config = ToolsConfig::default();
        config.executables.insert(
            "clippier_md".to_string(),
            executable.to_string_lossy().to_string(),
        );
        let registry = ToolRegistry::new(config, Some(root.path())).unwrap();
        let runner = ToolRunner::new(&registry).with_working_dir(root.path());
        let tool = registry.get("clippier_md").unwrap();
        for check_mode in [false, true] {
            let (program, args, _) = runner
                .build_command_parts(tool, check_mode, Some(root.path()))
                .unwrap();
            assert_eq!(program, executable.to_string_lossy());
            let expected = if check_mode {
                vec!["fmt", "--check", "guide.md"]
            } else {
                vec!["fmt", "guide.md"]
            };
            assert_eq!(args, expected);
        }
    }

    #[test]
    fn clippier_md_scope_uses_runner_working_directory_and_exclusions() {
        let dir = temp_dir("clippier-md-delegation-scope");
        let docs = dir.join("docs");
        let excluded = docs.join("generated");
        std::fs::create_dir_all(&excluded).expect("failed to create delegation fixtures");
        std::fs::write(docs.join("guide.md"), "# Guide\n").expect("failed to write guide");
        std::fs::write(excluded.join("ignored.md"), "# Ignored\n")
            .expect("failed to write excluded file");
        let mut config = ToolsConfig::default();
        config.scope.exclude = vec!["/docs/generated/**".to_string()];
        config.scope_base = Some(dir.clone());
        let registry = ToolRegistry::new(config, Some(&dir)).expect("failed to create registry");
        let runner = ToolRunner::new(&registry).with_working_dir(&dir);
        let tool = Tool::new(
            "clippier_md",
            "clippier-md",
            "cargo",
            ToolKind::Cargo,
            vec![ToolCapability::Format],
            vec![
                "fmt".to_string(),
                "--".to_string(),
                "fmt".to_string(),
                ".".to_string(),
            ],
            vec![],
        );

        assert_eq!(runner.working_dir_path(), dir);
        assert_eq!(
            runner.scoped_file_args(&tool),
            Some(vec!["docs/guide.md".to_string()])
        );

        std::fs::remove_dir_all(runner.working_dir_path())
            .expect("failed to clean delegation fixtures");
    }

    #[test]
    fn every_file_oriented_formatter_receives_only_selected_files() {
        let files = vec!["src/input.ext".to_string(), "docs/guide.ext".to_string()];
        for name in [
            "taplo",
            "biome",
            "dprint",
            "clippier_md",
            "prettier",
            "remark",
            "mdformat",
            "yamlfmt",
            "ruff",
            "black",
            "gofmt",
            "shfmt",
        ] {
            let mut args = if matches!(name, "biome" | "dprint") {
                vec!["fmt".to_string()]
            } else {
                vec!["fmt".to_string(), ".".to_string()]
            };
            let tool = Tool::new(
                name,
                name,
                name,
                ToolKind::Binary,
                vec![ToolCapability::Format],
                Vec::new(),
                args.clone(),
            );

            ToolRunner::replace_default_path_args(&tool, &mut args, &files);

            assert!(
                !args.iter().any(|arg| arg == "."),
                "{name} retained recursive path"
            );
            assert!(
                args.ends_with(&files),
                "{name} did not receive selected files"
            );
        }
    }

    #[test]
    fn clippier_md_delegation_replaces_default_path_with_scoped_files() {
        let tool = Tool::new(
            "clippier_md",
            "clippier-md",
            "cargo",
            ToolKind::Cargo,
            vec![ToolCapability::Format],
            vec![
                "fmt".to_string(),
                "--".to_string(),
                "fmt".to_string(),
                ".".to_string(),
            ],
            vec![],
        );
        let mut args = tool.check_args.clone();
        let files = vec!["README.md".to_string(), "docs/guide.md".to_string()];

        ToolRunner::replace_default_path_args(&tool, &mut args, &files);

        assert_eq!(
            args,
            vec!["fmt", "--", "fmt", "README.md", "docs/guide.md",]
        );
    }

    #[test]
    fn scope_excludes_apply_to_collected_files_without_skipping_nested_repositories() {
        let dir = temp_dir("clippier-runner-scope");
        let excluded = dir.join("vendor").join("checkout");
        let nested = dir.join("nested");
        std::fs::create_dir_all(&excluded).expect("failed to create excluded directory");
        std::fs::create_dir_all(&nested).expect("failed to create nested repository");
        std::fs::write(excluded.join("ignored.json"), "{}\n")
            .expect("failed to write excluded file");
        std::fs::write(nested.join(".git"), "gitdir: elsewhere\n")
            .expect("failed to write nested Git marker");
        std::fs::write(nested.join("included.json"), "{}\n")
            .expect("failed to write included file");

        let matcher = ScopeMatcher::new(&dir, &["/vendor/checkout/**".to_string()])
            .expect("failed to build scope matcher");
        let files = matcher.collect_files(
            std::slice::from_ref(&dir),
            &std::iter::once("json".to_string()).collect(),
        );

        assert_eq!(files, vec![nested.join("included.json")]);
        std::fs::remove_dir_all(&dir).expect("failed to clean up temp dir");
    }

    #[test]
    fn effective_color_mode_auto_uses_terminal_presence() {
        assert_eq!(
            ToolRunner::effective_color_mode_for_terminals(ColorMode::Auto, true, false),
            ColorMode::Always
        );
        assert_eq!(
            ToolRunner::effective_color_mode_for_terminals(ColorMode::Auto, false, true),
            ColorMode::Always
        );
        assert_eq!(
            ToolRunner::effective_color_mode_for_terminals(ColorMode::Auto, false, false),
            ColorMode::Never
        );
    }

    #[test]
    fn apply_color_env_sets_expected_vars_for_always() {
        let mut command = Command::new("true");
        ToolRunner::apply_color_env(&mut command, ColorMode::Always);

        let envs: BTreeMap<String, Option<String>> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();

        assert_eq!(envs.get("CLICOLOR_FORCE"), Some(&Some("1".to_string())));
        assert_eq!(envs.get("FORCE_COLOR"), Some(&Some("1".to_string())));
        assert_eq!(
            envs.get("CARGO_TERM_COLOR"),
            Some(&Some("always".to_string()))
        );
        assert_eq!(envs.get("PY_COLORS"), Some(&Some("1".to_string())));
    }

    #[test]
    fn apply_color_env_sets_expected_vars_for_never() {
        let mut command = Command::new("true");
        ToolRunner::apply_color_env(&mut command, ColorMode::Never);

        let envs: BTreeMap<String, Option<String>> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();

        assert_eq!(envs.get("NO_COLOR"), Some(&Some("1".to_string())));
        assert_eq!(envs.get("CLICOLOR"), Some(&Some("0".to_string())));
        assert_eq!(
            envs.get("CARGO_TERM_COLOR"),
            Some(&Some("never".to_string()))
        );
    }

    #[test]
    fn prettier_ignore_path_is_inserted_before_positional_patterns() {
        let dir = temp_dir("clippier-prettier-arg-order");
        std::fs::write(dir.join(".prettierignore"), "target/\n")
            .expect("failed to write prettier ignore");

        let mut tool = Tool::new(
            "prettier",
            "Prettier",
            "prettier",
            ToolKind::Binary,
            vec![ToolCapability::Format],
            vec![],
            vec![],
        );
        tool.native_ignore_path = Some(dir.join(".prettierignore"));

        let mut args = vec![
            "--check".to_string(),
            "--ignore-unknown".to_string(),
            ".".to_string(),
        ];
        ToolRunner::append_prettier_ignore_path_arg(&tool, &mut args, Some(&dir), 0);

        let pattern_index = args
            .iter()
            .position(|arg| arg == ".")
            .expect("missing positional pattern");
        let ignore_flag_index = args
            .iter()
            .position(|arg| arg == "--ignore-path")
            .expect("missing ignore-path flag");

        assert!(ignore_flag_index < pattern_index);
        assert!(
            args.get(ignore_flag_index + 1)
                .is_some_and(|v| v.ends_with(".prettierignore"))
        );

        std::fs::remove_dir_all(&dir).expect("failed to clean up temp dir");
    }

    #[test]
    fn remark_strict_check_fails_when_formatted_output_differs() {
        let dir = temp_dir("clippier-remark-strict-check-fail");
        std::fs::write(dir.join("README.md"), "- bad\n").expect("failed to write README.md");

        let formatter_script = dir.join("remark_formatter.py");
        std::fs::write(
            &formatter_script,
            "#!/bin/sh\nout=\"\"\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    --output|-o)\n      shift\n      out=\"$1\"\n      ;;\n  esac\n  shift\ndone\nif [ -z \"$out\" ]; then\n  exit 2\nfi\nmkdir -p \"$out\"\nsed 's/bad/good/g' README.md > \"$out/README.md\"\n",
        )
        .expect("failed to write remark formatter script");

        let registry = ToolRegistry::new(ToolsConfig::default(), Some(&dir))
            .expect("failed to create registry");
        let runner = ToolRunner::new(&registry).with_working_dir(&dir);

        let tool = Tool::new(
            "remark",
            "remark",
            "sh",
            ToolKind::Binary,
            vec![ToolCapability::Format],
            vec![".".to_string()],
            vec![
                formatter_script.display().to_string(),
                ".".to_string(),
                "--output".to_string(),
                "--ext".to_string(),
                "md,mdx".to_string(),
            ],
        );

        let result = runner.run_remark_strict_check(&tool, Instant::now(), &|| false);
        assert!(!result.success);
        assert!(result.stderr.contains("requiring formatting"));
        assert!(result.stderr.contains("README.md"));

        std::fs::remove_dir_all(&dir).expect("failed to clean up temp dir");
    }

    #[test]
    fn remark_strict_check_passes_when_formatted_output_matches() {
        let dir = temp_dir("clippier-remark-strict-check-pass");
        std::fs::write(dir.join("README.md"), "- stable\n").expect("failed to write README.md");

        let formatter_script = dir.join("remark_formatter.py");
        std::fs::write(
            &formatter_script,
            "#!/bin/sh\nout=\"\"\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    --output|-o)\n      shift\n      out=\"$1\"\n      ;;\n  esac\n  shift\ndone\nif [ -z \"$out\" ]; then\n  exit 2\nfi\nmkdir -p \"$out\"\ncat README.md > \"$out/README.md\"\n",
        )
        .expect("failed to write remark formatter script");

        let registry = ToolRegistry::new(ToolsConfig::default(), Some(&dir))
            .expect("failed to create registry");
        let runner = ToolRunner::new(&registry).with_working_dir(&dir);

        let tool = Tool::new(
            "remark",
            "remark",
            "sh",
            ToolKind::Binary,
            vec![ToolCapability::Format],
            vec![".".to_string()],
            vec![
                formatter_script.display().to_string(),
                ".".to_string(),
                "--output".to_string(),
                "--ext".to_string(),
                "md,mdx".to_string(),
            ],
        );

        let result = runner.run_remark_strict_check(&tool, Instant::now(), &|| false);
        assert!(result.success);

        std::fs::remove_dir_all(&dir).expect("failed to clean up temp dir");
    }

    #[cfg(feature = "tools-tui")]
    #[test]
    fn pump_stream_events_treats_crlf_as_single_newline() {
        let (tx, rx) = mpsc::channel();
        let output = Arc::new(Mutex::new(Vec::new()));

        ToolRunner::pump_stream_events(
            Cursor::new(b"hello\r\nworld\n".to_vec()),
            &tx,
            "tool",
            false,
            &output,
        )
        .unwrap();

        let events: Vec<ToolEvent> = rx.try_iter().collect();
        assert_eq!(events.len(), 2);

        match &events[0] {
            ToolEvent::StdoutLine {
                line, overwrite, ..
            } => {
                assert_eq!(line, "hello");
                assert!(!overwrite);
            }
            _ => panic!("unexpected event kind"),
        }

        match &events[1] {
            ToolEvent::StdoutLine {
                line, overwrite, ..
            } => {
                assert_eq!(line, "world");
                assert!(!overwrite);
            }
            _ => panic!("unexpected event kind"),
        }
    }

    #[cfg(feature = "tools-tui")]
    #[test]
    fn pump_stream_events_marks_overwrite_on_carriage_return_updates() {
        let (tx, rx) = mpsc::channel();
        let output = Arc::new(Mutex::new(Vec::new()));

        ToolRunner::pump_stream_events(
            Cursor::new(b"a\rb\n".to_vec()),
            &tx,
            "tool",
            false,
            &output,
        )
        .unwrap();

        let events: Vec<ToolEvent> = rx.try_iter().collect();
        assert_eq!(events.len(), 2);

        match &events[0] {
            ToolEvent::StdoutLine {
                line, overwrite, ..
            } => {
                assert_eq!(line, "a");
                assert!(*overwrite);
            }
            _ => panic!("unexpected event kind"),
        }

        match &events[1] {
            ToolEvent::StdoutLine {
                line, overwrite, ..
            } => {
                assert_eq!(line, "b");
                assert!(*overwrite);
            }
            _ => panic!("unexpected event kind"),
        }
    }
}
