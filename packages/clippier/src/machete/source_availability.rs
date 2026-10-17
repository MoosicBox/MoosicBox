//! Bounded, non-executing observations of locally available submodule sources.
//!
//! Declaration, index gitlink, content and checkout metadata are independent
//! evidence. None establishes source completeness or a Cargo/build dependency.
//! Only local `git config --no-includes` and `git ls-files` are executed; no Cargo,
//! hooks, remote commands, checkout operations or build scripts are involved.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 256;
const MAX_DEPTH: usize = 16;
const MAX_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_COMMANDS: usize = 128;

/// Observed directory content, not a completeness or dependency verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceContentState {
    /// The source directory does not exist.
    Absent,
    /// The directory contains no entries other than `.git`.
    Empty,
    /// At least one non-`.git` entry exists; it may still be incomplete.
    Populated,
    /// Inspection failed or the expected directory is not a directory.
    Broken,
    /// A path escaped its scope, was too long, or traversed a symbolic link.
    UnsafePath,
}

/// Local checkout metadata, independent of source content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceCheckoutState {
    /// No `.git` marker: populated content may be an ordinary source export.
    NoMetadata,
    /// An ordinary `.git` directory is present; integrity is not established.
    Directory,
    /// A gitdir file resolves to a local directory (usual submodule checkout).
    GitFile,
    /// A gitdir file resolves to metadata with a `commondir` file.
    LinkedWorktree,
    /// Metadata is malformed, inaccessible, dangling, or symlinked.
    Broken,
    /// The content path could not safely be inspected.
    Uninspected,
}

/// One root-relative source candidate. Evidence fields are deliberately separate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAvailabilityEntry {
    /// Normalized path relative to the report root, never a remote URL.
    pub path: PathBuf,
    /// A local parent `.gitmodules` file declares this path.
    pub declared: bool,
    /// The local index contains a gitlink (even if conflict stages prevent a pin).
    pub gitlink: bool,
    /// Index gitlink object ID, not a claim about HEAD or checked-out revision.
    pub pinned_revision: Option<String>,
    /// An original inventory supplied this candidate to copy discovery.
    pub reference_candidate: bool,
    /// Directory content observation.
    pub content: SourceContentState,
    /// Local checkout/export metadata observation.
    pub checkout: SourceCheckoutState,
}

/// Inventory limitations; raw command output and remote configuration are omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceInventoryIssueKind {
    /// A metadata read, local Git command, or parse failed.
    MetadataUnavailable,
    /// An entry, depth, output, file size, path, time or command bound was reached.
    LimitReached,
    /// A declaration or indexed path was not safe to inspect.
    UnsafePath,
    /// Multiple index stages exist; no single pin is asserted.
    ConflictingGitlink,
}

/// A scoped limitation without stderr, URLs, gitdir paths or configuration values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceInventoryIssue {
    /// Root-relative scope; `None` denotes the inventory root.
    pub path: Option<PathBuf>,
    /// Typed reason coverage is limited.
    pub kind: SourceInventoryIssueKind,
}

/// Best-effort source inventory; the absence of issues is NOT completeness proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAvailabilityReport {
    /// Absolute canonical root when available; otherwise the requested root.
    pub root: PathBuf,
    /// Root checkout metadata (including linked worktrees and exports).
    pub checkout: SourceCheckoutState,
    /// Stable root-relative candidate ordering.
    pub entries: Vec<SourceAvailabilityEntry>,
    /// Explicit limitations encountered during bounded discovery.
    pub issues: Vec<SourceInventoryIssue>,
}

/// Discover source declarations, index gitlinks and local directory availability.
///
/// Reads only bounded local metadata and invokes bounded local Git commands.
/// Nested scopes are discovered only through known source candidates. Missing Git
/// or malformed metadata becomes a limitation, not a fatal error or completeness
/// claim. Symbolic-link source paths are never followed.
#[must_use]
pub fn discover(root: &Path) -> SourceAvailabilityReport {
    discover_seeded(root, None)
}

/// Discover a copy, also inspecting source paths known only to the original.
///
/// Useful when a copy deliberately omits `.git`: reference paths are candidates,
/// not copied declaration/gitlink evidence. The copy's own pin remains `None`
/// unless observed locally. Neither tree is modified.
#[must_use]
pub fn discover_with_reference(
    root: &Path,
    reference: &SourceAvailabilityReport,
) -> SourceAvailabilityReport {
    discover_seeded(root, Some(reference))
}

struct Inventory {
    report: SourceAvailabilityReport,
    entries: BTreeMap<PathBuf, SourceAvailabilityEntry>,
    commands: usize,
}

impl Inventory {
    fn issue(&mut self, path: &Path, kind: SourceInventoryIssueKind) {
        // Bound issue cardinality as well as source candidates.
        if self.report.issues.len() < MAX_ENTRIES {
            let issue = SourceInventoryIssue {
                path: (!path.as_os_str().is_empty()).then(|| path.to_path_buf()),
                kind,
            };
            if !self.report.issues.contains(&issue) {
                self.report.issues.push(issue);
            }
        }
    }

    fn insert(&mut self, path: &Path) -> Option<&mut SourceAvailabilityEntry> {
        if !self.entries.contains_key(path) {
            if self.entries.len() >= MAX_ENTRIES {
                self.issue(Path::new(""), SourceInventoryIssueKind::LimitReached);
                return None;
            }
            let (content, checkout) = observe(&self.report.root, path);
            self.entries.insert(
                path.to_path_buf(),
                SourceAvailabilityEntry {
                    path: path.to_path_buf(),
                    declared: false,
                    gitlink: false,
                    pinned_revision: None,
                    reference_candidate: false,
                    content,
                    checkout,
                },
            );
        }
        self.entries.get_mut(path)
    }

    fn git(&mut self, scope: &Path, args: &[&str]) -> Option<Vec<u8>> {
        if self.commands >= MAX_COMMANDS {
            self.issue(scope, SourceInventoryIssueKind::LimitReached);
            return None;
        }
        self.commands += 1;
        match local_git(&self.report.root.join(scope), args) {
            Ok(bytes) => Some(bytes),
            Err(kind) => {
                self.issue(scope, kind);
                None
            }
        }
    }

    fn candidate(&mut self, scope: &Path, raw: &str) -> Option<PathBuf> {
        let Some(relative) = safe_relative(raw) else {
            self.issue(scope, SourceInventoryIssueKind::UnsafePath);
            return None;
        };
        let path = scope.join(relative);
        if path.as_os_str().len() > MAX_PATH_BYTES {
            self.issue(scope, SourceInventoryIssueKind::LimitReached);
            return None;
        }
        Some(path)
    }

    fn scope(&mut self, scope: &Path) {
        self.declarations(scope);
        self.gitlinks(scope);
    }

    fn declarations(&mut self, scope: &Path) {
        let directory = self.report.root.join(scope);
        let modules = directory.join(".gitmodules");
        match fs::symlink_metadata(&modules) {
            Ok(meta) if meta.file_type().is_symlink() => {
                self.issue(scope, SourceInventoryIssueKind::UnsafePath);
            }
            Ok(meta) if !meta.is_file() || meta.len() > MAX_BYTES => {
                self.issue(scope, SourceInventoryIssueKind::LimitReached);
            }
            Ok(_) => {
                // Git handles quoted names/paths, escapes, comments and spaces.
                // --no-includes forbids .gitmodules from including other files.
                if let Some(bytes) = self.git(
                    scope,
                    &[
                        "config",
                        "--no-includes",
                        "--file",
                        ".gitmodules",
                        "--null",
                        "--get-regexp",
                        r"^submodule\..*\.path$",
                    ],
                ) {
                    for record in bytes.split(|byte| *byte == 0).filter(|s| !s.is_empty()) {
                        let Some(newline) = record.iter().position(|byte| *byte == b'\n') else {
                            self.issue(scope, SourceInventoryIssueKind::MetadataUnavailable);
                            continue;
                        };
                        let Ok(raw) = std::str::from_utf8(&record[newline + 1..]) else {
                            self.issue(scope, SourceInventoryIssueKind::UnsafePath);
                            continue;
                        };
                        if let Some(path) = self.candidate(scope, raw)
                            && let Some(entry) = self.insert(&path)
                        {
                            entry.declared = true;
                        }
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => self.issue(scope, SourceInventoryIssueKind::MetadataUnavailable),
        }
    }

    fn gitlinks(&mut self, scope: &Path) {
        let directory = self.report.root.join(scope);
        // Without an own marker, Git would walk up and misattribute parent index
        // entries to an exported nested source directory. Never allow that.
        let checkout = checkout_state(&directory);
        if checkout == SourceCheckoutState::Broken {
            self.issue(scope, SourceInventoryIssueKind::MetadataUnavailable);
        }
        if !matches!(
            checkout,
            SourceCheckoutState::Directory
                | SourceCheckoutState::GitFile
                | SourceCheckoutState::LinkedWorktree
        ) {
            return;
        }
        if let Some(bytes) = self.git(scope, &["ls-files", "--stage", "-z"]) {
            let mut links: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
            let mut conflicts = BTreeSet::new();
            for record in bytes.split(|byte| *byte == 0) {
                if !record.starts_with(b"160000 ") {
                    continue;
                }
                let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
                    self.issue(scope, SourceInventoryIssueKind::MetadataUnavailable);
                    continue;
                };
                let Ok(header) = std::str::from_utf8(&record[..tab]) else {
                    continue;
                };
                let fields: Vec<_> = header.split(' ').collect();
                let Ok(raw) = std::str::from_utf8(&record[tab + 1..]) else {
                    self.issue(scope, SourceInventoryIssueKind::UnsafePath);
                    continue;
                };
                if fields.len() != 3
                    || !matches!(fields[1].len(), 40 | 64)
                    || !fields[1].bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    self.issue(scope, SourceInventoryIssueKind::MetadataUnavailable);
                    continue;
                }
                if let Some(path) = self.candidate(scope, raw) {
                    if fields[2] != "0" {
                        conflicts.insert(path.clone());
                    }
                    links.entry(path).or_default().insert(fields[1].to_owned());
                }
            }
            for (path, pins) in links {
                if pins.len() == 1 && !conflicts.contains(&path) {
                    if let Some(entry) = self.insert(&path) {
                        entry.gitlink = true;
                        entry.pinned_revision = pins.into_iter().next();
                    }
                } else {
                    if let Some(entry) = self.insert(&path) {
                        entry.gitlink = true;
                    }
                    self.issue(&path, SourceInventoryIssueKind::ConflictingGitlink);
                }
            }
        }
    }
}

fn discover_seeded(
    root: &Path,
    reference: Option<&SourceAvailabilityReport>,
) -> SourceAvailabilityReport {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut inventory = Inventory {
        report: SourceAvailabilityReport {
            checkout: checkout_state(&root),
            root,
            entries: Vec::new(),
            issues: Vec::new(),
        },
        entries: BTreeMap::new(),
        commands: 0,
    };
    if !inventory.report.root.is_dir() {
        inventory.issue(Path::new(""), SourceInventoryIssueKind::MetadataUnavailable);
        return inventory.report;
    }
    if let Some(reference) = reference {
        if reference.entries.len() > MAX_ENTRIES {
            inventory.issue(Path::new(""), SourceInventoryIssueKind::LimitReached);
        }
        for entry in reference.entries.iter().take(MAX_ENTRIES) {
            let Some(raw) = entry.path.to_str() else {
                inventory.issue(Path::new(""), SourceInventoryIssueKind::UnsafePath);
                continue;
            };
            if let Some(path) = inventory.candidate(Path::new(""), raw)
                && let Some(entry) = inventory.insert(&path)
            {
                entry.reference_candidate = true;
            }
        }
    }
    let mut pending = VecDeque::from([(PathBuf::new(), 0)]);
    let mut visited = BTreeSet::new();
    while let Some((scope, depth)) = pending.pop_front() {
        if !visited.insert(scope.clone()) {
            continue;
        }
        if depth > MAX_DEPTH || visited.len() > MAX_ENTRIES {
            inventory.issue(&scope, SourceInventoryIssueKind::LimitReached);
            continue;
        }
        inventory.scope(&scope);
        for entry in inventory.entries.values() {
            if !visited.contains(&entry.path)
                && matches!(entry.content, SourceContentState::Populated)
                && !pending.iter().any(|(path, _)| path == &entry.path)
            {
                pending.push_back((entry.path.clone(), depth + 1));
            }
        }
    }
    inventory.report.entries = inventory.entries.into_values().collect();
    inventory.report
}

fn safe_relative(raw: &str) -> Option<PathBuf> {
    // Backslashes and drive prefixes are rejected even on Unix, making serialized
    // paths safe for consumers using other host path conventions.
    if raw.is_empty()
        || raw.len() > MAX_PATH_BYTES
        || raw.contains(['\\', '\0', '\n', '\r'])
        || raw.as_bytes().get(1) == Some(&b':')
    {
        return None;
    }
    let mut result = PathBuf::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(part) if part != ".git" => result.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!result.as_os_str().is_empty()).then_some(result)
}

fn observe(root: &Path, relative: &Path) -> (SourceContentState, SourceCheckoutState) {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        if !matches!(component, Component::Normal(_)) {
            return (
                SourceContentState::UnsafePath,
                SourceCheckoutState::Uninspected,
            );
        }
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return (
                    SourceContentState::UnsafePath,
                    SourceCheckoutState::Uninspected,
                );
            }
            Ok(meta) if !meta.is_dir() => {
                return (SourceContentState::Broken, SourceCheckoutState::Uninspected);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return (SourceContentState::Absent, SourceCheckoutState::NoMetadata);
            }
            Err(_) => return (SourceContentState::Broken, SourceCheckoutState::Uninspected),
        }
    }
    let content = fs::read_dir(&current).map_or(SourceContentState::Broken, |entries| {
        let mut state = SourceContentState::Empty;
        for entry in entries.take(2) {
            match entry {
                Ok(entry) if entry.file_name() == ".git" => {}
                Ok(_) => {
                    state = SourceContentState::Populated;
                    break;
                }
                Err(_) => {
                    state = SourceContentState::Broken;
                    break;
                }
            }
        }
        state
    });
    (content, checkout_state(&current))
}

fn read_small(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_PATH_BYTES as u64 {
        return None;
    }
    let mut value = String::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_PATH_BYTES as u64 + 1)
        .read_to_string(&mut value)
        .ok()?;
    (value.len() <= MAX_PATH_BYTES).then_some(value)
}

fn checkout_state(directory: &Path) -> SourceCheckoutState {
    let marker = directory.join(".git");
    let meta = match fs::symlink_metadata(&marker) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return SourceCheckoutState::NoMetadata;
        }
        Err(_) => return SourceCheckoutState::Broken,
    };
    if meta.file_type().is_symlink() {
        return SourceCheckoutState::Broken;
    }
    if meta.is_dir() {
        return SourceCheckoutState::Directory;
    }
    let Some(text) = read_small(&marker) else {
        return SourceCheckoutState::Broken;
    };
    let Some(target) = text.trim_end().strip_prefix("gitdir: ") else {
        return SourceCheckoutState::Broken;
    };
    if target.is_empty() || target.contains(['\n', '\r', '\0']) {
        return SourceCheckoutState::Broken;
    }
    let gitdir = directory.join(target);
    if !fs::symlink_metadata(&gitdir).is_ok_and(|meta| meta.is_dir()) {
        return SourceCheckoutState::Broken;
    }
    let common_marker = gitdir.join("commondir");
    match fs::symlink_metadata(&common_marker) {
        Ok(_) => {
            let Some(common) = read_small(&common_marker) else {
                return SourceCheckoutState::Broken;
            };
            let common = common.trim_end();
            if common.is_empty()
                || common.contains(['\n', '\r', '\0'])
                || !gitdir.join(common).is_dir()
            {
                SourceCheckoutState::Broken
            } else {
                SourceCheckoutState::LinkedWorktree
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => SourceCheckoutState::GitFile,
        Err(_) => SourceCheckoutState::Broken,
    }
}

fn local_git(directory: &Path, args: &[&str]) -> Result<Vec<u8>, SourceInventoryIssueKind> {
    let mut command = Command::new("git");
    command
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "credential.helper=",
            "-c",
            "protocol.allow=never",
        ])
        .args(args)
        .current_dir(directory)
        // Do not inherit Git redirection, trace-file writes, injected config or
        // loader variables. Preserve only executable lookup, not credentials.
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_COUNT", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|_| SourceInventoryIssueKind::MetadataUnavailable)?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(SourceInventoryIssueKind::MetadataUnavailable);
    };
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(if other.is_err() {
                    SourceInventoryIssueKind::MetadataUnavailable
                } else {
                    SourceInventoryIssueKind::LimitReached
                });
            }
        }
    };
    let bytes = reader
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or(SourceInventoryIssueKind::MetadataUnavailable)?;
    let status = status?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(SourceInventoryIssueKind::LimitReached);
    }
    // `git config --get-regexp` exits 1 for no matching paths.
    if !(status.success() || args.first() == Some(&"config") && status.code() == Some(1)) {
        return Err(SourceInventoryIssueKind::MetadataUnavailable);
    }
    Ok(bytes)
}

/// An original/copy observation difference, including unobserved candidates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAvailabilityDifference {
    /// Root-relative source path.
    pub path: PathBuf,
    /// Original evidence; `None` means unobserved, not absent content.
    pub original: Option<SourceAvailabilityEntry>,
    /// Copy evidence; `None` means unobserved, not absent content.
    pub copy: Option<SourceAvailabilityEntry>,
}

/// Compare observations, ignoring the reference-only candidate provenance bit.
///
/// Use [`discover_with_reference`] for the copy to observe original-only paths.
/// Missing entries never establish missing directory content by themselves.
/// Equal observations do not establish file equality or source completeness:
/// two differently populated directories can have identical inventory states.
#[must_use]
pub fn compare(
    original: &SourceAvailabilityReport,
    copy: &SourceAvailabilityReport,
) -> Vec<SourceAvailabilityDifference> {
    let original: BTreeMap<_, _> = original
        .entries
        .iter()
        .map(|entry| (&entry.path, entry))
        .collect();
    let copy: BTreeMap<_, _> = copy
        .entries
        .iter()
        .map(|entry| (&entry.path, entry))
        .collect();
    original
        .keys()
        .chain(copy.keys())
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|path| {
            let before = original.get(path).copied().cloned();
            let after = copy.get(path).copied().cloned();
            let normalize = |entry: &Option<SourceAvailabilityEntry>| {
                entry.clone().map(|mut entry| {
                    entry.reference_candidate = false;
                    entry
                })
            };
            (normalize(&before) != normalize(&after)).then(|| SourceAvailabilityDifference {
                path: path.clone(),
                original: before,
                copy: after,
            })
        })
        .collect()
}

/// Exact containment evidence for a caller-established required missing input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePathMatch {
    /// Missing source candidate containing the requested input.
    pub source_path: PathBuf,
    /// Requested path relative to the inventory root.
    pub requested_path: PathBuf,
    /// Absent or empty source observation, never a dependency inference.
    pub content: SourceContentState,
}

/// Match a causally established failing input to the deepest absent/empty source.
///
/// Accepts an absolute path under the report root or a root-relative path.
/// Rejects traversal, symlinks, siblings sharing a string prefix and diagnostic
/// prose. Callers must obtain this path from actual input/dependency evidence:
/// this function does not prove that any package needs the matched source.
/// Paths under populated or broken sources do not establish source absence.
// Option already carries must_use; repository policy forbids a redundant attribute.
#[allow(clippy::must_use_candidate)]
pub fn match_missing_path(
    report: &SourceAvailabilityReport,
    path: &Path,
) -> Option<SourcePathMatch> {
    let relative = if path.is_absolute() {
        path.strip_prefix(&report.root).ok()?
    } else {
        path
    };
    let relative = safe_relative(relative.to_str()?)?;
    // Validate existing prefixes too; lexical containment must not follow symlinks.
    if observe(&report.root, &relative).0 == SourceContentState::UnsafePath {
        return None;
    }
    report
        .entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.content,
                SourceContentState::Absent | SourceContentState::Empty
            ) && relative.starts_with(&entry.path)
        })
        .max_by_key(|entry| entry.path.components().count())
        .map(|entry| SourcePathMatch {
            source_path: entry.path.clone(),
            requested_path: relative,
            content: entry.content,
        })
}

#[cfg(test)]
#[path = "source_availability/tests.rs"]
mod tests;
