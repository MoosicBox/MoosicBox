//! Shared filtering, profile, and time utilities for log watching.
//!
//! This crate exposes reusable logic used by the log watch command, including:
//! * Regex-based include/exclude filtering
//! * Relative `--since` parsing
//! * Optional profile persistence helpers

mod error;

pub use error::{Error, ErrorKind, Result};

use error::Because;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use switchy_regex::{Regex, RegexBuilder};
use switchy_time::calendar::UtcDateTime;

/// Include/exclude mode for a log filter rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "persistence-json",
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(feature = "persistence-json", serde(rename_all = "snake_case"))]
pub enum LogFilterKind {
    /// Keep lines that match this rule.
    Include,
    /// Remove lines that match this rule.
    Exclude,
}

/// Case sensitivity behavior for a log filter rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "persistence-json",
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(feature = "persistence-json", serde(rename_all = "snake_case"))]
pub enum LogFilterCaseMode {
    /// Match using case-sensitive regex behavior.
    Sensitive,
    /// Match using case-insensitive regex behavior.
    Insensitive,
}

/// A single include/exclude regex rule used by log watching.
#[derive(Debug, Clone)]
pub struct LogFilterRule {
    /// Whether this is an include or exclude rule.
    pub kind: LogFilterKind,
    /// The raw regex pattern entered by the user.
    pub pattern: String,
    /// How case matching is applied to [`Self::pattern`].
    pub case_mode: LogFilterCaseMode,
    /// Whether this rule currently participates in filtering.
    pub enabled: bool,
    regex: std::result::Result<Regex, String>,
}

impl LogFilterRule {
    /// Creates a filter rule and precompiles its regex pattern.
    #[must_use]
    pub fn new(kind: LogFilterKind, pattern: String, case_mode: LogFilterCaseMode) -> Self {
        let regex = compile_filter_regex(&pattern, case_mode);
        Self {
            kind,
            pattern,
            case_mode,
            enabled: true,
            regex,
        }
    }

    /// Returns whether the rule currently contains a regex compilation error.
    #[must_use]
    pub fn has_error(&self) -> bool {
        self.regex.is_err()
    }

    /// Toggles case sensitivity and recompiles the regex pattern.
    pub fn toggle_case_mode(&mut self) {
        self.case_mode = match self.case_mode {
            LogFilterCaseMode::Sensitive => LogFilterCaseMode::Insensitive,
            LogFilterCaseMode::Insensitive => LogFilterCaseMode::Sensitive,
        };
        self.regex = compile_filter_regex(&self.pattern, self.case_mode);
    }

    /// Returns whether this enabled rule matches the provided log line.
    #[must_use]
    pub fn matches(&self, line: &str) -> bool {
        if !self.enabled {
            return false;
        }
        self.regex.as_ref().is_ok_and(|regex| regex.is_match(line))
    }
}

/// Serializable representation of a filter rule used in persisted watch state.
#[derive(Debug, Clone)]
#[cfg_attr(
    feature = "persistence-json",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct WatchFilterState {
    /// Whether this is an include or exclude rule.
    pub kind: LogFilterKind,
    /// Raw regex pattern.
    pub pattern: String,
    /// Case matching mode.
    pub case_mode: LogFilterCaseMode,
    /// Whether this persisted rule is enabled.
    pub enabled: bool,
}

/// Source watched by the interactive log watch UI.
#[derive(Debug, Clone)]
pub enum WatchSource {
    /// Watch the newest file in a directory whose file name starts with a prefix.
    DirectoryPrefix {
        /// Directory containing candidate log files.
        log_dir: PathBuf,
        /// Prefix used to select candidate log files.
        log_file_prefix: String,
    },
    /// Watch one explicit file path.
    File {
        /// File to watch.
        path: PathBuf,
    },
}

/// Input format used to transform raw watched lines into UI entries.
#[derive(Debug, Clone, Default)]
pub enum WatchInputFormat {
    /// Treat each source line as plain text.
    #[default]
    PlainText,
    /// Parse each source line as JSON Lines and render configured columns.
    #[cfg(feature = "persistence-json")]
    JsonLines(JsonLinesWatchConfig),
}

/// JSON Lines display configuration for the interactive watcher.
#[derive(Debug, Clone, Default)]
pub struct JsonLinesWatchConfig {
    /// Columns rendered into the primary watch list.
    pub columns: Vec<JsonLineColumn>,
}

/// One JSON field rendered as a watch-list column.
#[derive(Debug, Clone)]
pub struct JsonLineColumn {
    /// Column title.
    pub title: String,
    /// Dot-separated path in the JSON object.
    pub path: String,
    /// Optional fixed maximum display width.
    pub width: Option<usize>,
}

impl JsonLineColumn {
    /// Creates a JSON Lines column.
    #[must_use]
    pub fn new(title: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            path: path.into(),
            width: None,
        }
    }

    /// Sets a fixed maximum display width for the column.
    #[must_use]
    pub const fn width(mut self, width: usize) -> Self {
        self.width = Some(width);
        self
    }
}

/// Runtime configuration for the interactive log watch UI.
#[derive(Debug, Clone)]
pub struct WatchRunConfig {
    /// Panel title shown in the UI.
    pub title: String,
    /// Optional explicit watch source. When omitted, `log_dir` and `log_file_prefix` are used.
    pub source: Option<WatchSource>,
    /// Input format used to transform raw lines before rendering/filtering.
    pub input_format: WatchInputFormat,
    /// Directory containing rolling log files.
    pub log_dir: PathBuf,
    /// Prefix used to select candidate log files.
    pub log_file_prefix: String,
    /// Optional startup line limit for initial history.
    pub lines: Option<usize>,
    /// Optional relative time filter (for example, `10m`).
    pub since: Option<String>,
    /// Optional profile name used for persistence.
    pub profile: Option<String>,
    /// Case-sensitive include regex seeds.
    pub include: Vec<String>,
    /// Case-insensitive include regex seeds.
    pub include_i: Vec<String>,
    /// Case-sensitive exclude regex seeds.
    pub exclude: Vec<String>,
    /// Case-insensitive exclude regex seeds.
    pub exclude_i: Vec<String>,
    /// Optional JSON state file path.
    pub state_file: Option<PathBuf>,
}

/// Lightweight profile information returned by profile listing.
#[derive(Debug, Clone)]
pub struct ProfileSummary {
    /// Profile name.
    pub name: String,
    /// Whether this is the active profile.
    pub active: bool,
    /// Number of saved filters in this profile.
    pub filter_count: usize,
}

/// Full profile details returned by profile inspection.
#[derive(Debug, Clone)]
pub struct ProfileDetails {
    /// Profile name.
    pub name: String,
    /// Whether this is the active profile.
    pub active: bool,
    /// Optional quick substring filter.
    pub quick_filter: Option<String>,
    /// Optional `--since` value.
    pub since: Option<String>,
    /// Optional startup line count.
    pub lines: Option<usize>,
    /// Selected filter index in the UI.
    pub selected_filter_index: Option<usize>,
    /// Persisted include/exclude filter rules.
    pub filters: Vec<WatchFilterState>,
}

/// Returns the newest file in `log_dir` whose file name starts with `file_prefix`.
///
/// If no matching file is found, this returns `log_dir.join(file_prefix)`.
///
/// # Examples
///
/// ```
/// use std::path::Path;
///
/// let path = moosicbox_log_watch::active_log_file_path(Path::new("/var/log"), "app");
/// assert!(path.starts_with("/var/log"));
/// ```
#[must_use]
pub fn active_log_file_path(log_dir: &Path, file_prefix: &str) -> PathBuf {
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;

    if let Ok(entries) = std::fs::read_dir(log_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if !file_name.starts_with(file_prefix) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let Ok(modified) = metadata.modified() else {
                continue;
            };
            match &newest {
                Some((latest_modified, _)) if modified <= *latest_modified => {}
                _ => newest = Some((modified, path)),
            }
        }
    }

    newest
        .map(|(_, path)| path)
        .unwrap_or_else(|| log_dir.join(file_prefix))
}

/// Parses a relative `--since` value and returns an absolute UTC cutoff time.
///
/// # Errors
///
/// * Returns an error when `raw` is empty, malformed, negative, or uses an unsupported unit.
pub fn parse_since_cutoff(raw: &str) -> Result<UtcDateTime> {
    let duration = parse_since_duration(raw)?;
    UtcDateTime::from(SystemTime::now())
        .checked_sub(duration)
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Since,
                format!("--since value '{raw}' reaches past the earliest time"),
            )
        })
}

/// Parses a relative duration like `30s`, `10m`, `2h`, or `1d`.
///
/// # Errors
///
/// * Returns an error when `raw` is empty.
/// * Returns an error when `raw` does not start with an integer value.
/// * Returns an error when the parsed value is negative.
/// * Returns an error when the unit is not one of `s`, `m`, `h`, `d`.
/// * Returns an error when the duration has more seconds than an `i64` holds.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// let duration = moosicbox_log_watch::parse_since_duration("10m").unwrap();
/// assert_eq!(duration, Duration::from_secs(600));
/// ```
pub fn parse_since_duration(raw: &str) -> Result<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::new(
            ErrorKind::Since,
            "--since must be a non-empty duration like 30s, 10m, 2h, or 1d",
        ));
    }

    let split_at = trimmed
        .find(|char: char| !char.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (value_part, unit_part) = trimmed.split_at(split_at);
    if value_part.is_empty() {
        return Err(Error::new(
            ErrorKind::Since,
            "--since must start with a number",
        ));
    }

    let amount = value_part.parse::<i64>().because(ErrorKind::Since, || {
        format!("invalid --since value '{raw}'")
    })?;
    if amount < 0 {
        return Err(Error::new(ErrorKind::Since, "--since must be non-negative"));
    }

    let unit_seconds: i64 = match unit_part {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => {
            return Err(Error::new(
                ErrorKind::Since,
                format!(
                    "invalid --since unit '{unit_part}' (use s, m, h, d; example: 30s, 10m, 2h, 1d)"
                ),
            ));
        }
    };
    let seconds = amount.checked_mul(unit_seconds).ok_or_else(|| {
        Error::new(
            ErrorKind::Since,
            format!("--since value '{raw}' is too large"),
        )
    })?;
    Ok(Duration::from_secs(seconds.unsigned_abs()))
}

/// Returns whether a log line is on or after the optional timestamp cutoff.
///
/// The function expects the line to start with an RFC 3339 timestamp.
#[must_use]
pub fn line_matches_since(line: &str, cutoff: Option<UtcDateTime>) -> bool {
    let Some(cutoff) = cutoff else {
        return true;
    };
    let Some(timestamp) = line.split_whitespace().next() else {
        return false;
    };
    let Ok(parsed) = UtcDateTime::parse_rfc3339(timestamp) else {
        return false;
    };
    parsed >= cutoff
}

/// Compiles a regex pattern for a filter rule.
///
/// # Errors
///
/// * Returns the regex parser error string when `pattern` is invalid.
pub fn compile_filter_regex(
    pattern: &str,
    case_mode: LogFilterCaseMode,
) -> std::result::Result<Regex, String> {
    let mut builder = RegexBuilder::new(pattern);
    builder.unicode(false);
    if matches!(case_mode, LogFilterCaseMode::Insensitive) {
        builder.case_insensitive(true);
    }
    builder.build().map_err(|error| error.to_string())
}

/// Returns whether a line should be visible after quick filter and rule filtering.
///
/// # Examples
///
/// ```
/// use moosicbox_log_watch::{
///     line_visible_in_watch, LogFilterCaseMode, LogFilterKind, LogFilterRule,
/// };
///
/// let filters = [LogFilterRule::new(
///     LogFilterKind::Include,
///     "error".to_string(),
///     LogFilterCaseMode::Insensitive,
/// )];
///
/// assert!(line_visible_in_watch("ERROR: failed", &filters, None));
/// assert!(!line_visible_in_watch("INFO: ok", &filters, None));
/// ```
#[must_use]
pub fn line_visible_in_watch(
    line: &str,
    filters: &[LogFilterRule],
    quick_filter: Option<&str>,
) -> bool {
    if let Some(quick) = quick_filter
        && !quick.is_empty()
        && !line.contains(quick)
    {
        return false;
    }

    let include_filters = filters
        .iter()
        .filter(|rule| rule.enabled && matches!(rule.kind, LogFilterKind::Include))
        .collect::<Vec<_>>();
    if !include_filters.is_empty() && !include_filters.iter().any(|rule| rule.matches(line)) {
        return false;
    }

    !filters.iter().any(|rule| {
        rule.enabled && matches!(rule.kind, LogFilterKind::Exclude) && rule.matches(line)
    })
}

/// Converts a runtime filter rule to a serializable persisted state value.
#[must_use]
pub fn watch_filter_rule_to_state(rule: &LogFilterRule) -> WatchFilterState {
    WatchFilterState {
        kind: rule.kind,
        pattern: rule.pattern.clone(),
        case_mode: rule.case_mode,
        enabled: rule.enabled,
    }
}

/// Converts a persisted filter state value to a runtime filter rule.
#[must_use]
pub fn watch_filter_state_to_rule(state: WatchFilterState) -> LogFilterRule {
    let mut rule = LogFilterRule::new(state.kind, state.pattern, state.case_mode);
    rule.enabled = state.enabled;
    rule
}

/// Normalizes and validates an optional profile name.
///
/// Uses `default` when `profile` is `None`.
///
/// # Errors
///
/// * Returns an error when the resulting profile name is empty.
/// * Returns an error when the resulting profile name is longer than 64 characters.
/// * Returns an error when the resulting profile name contains non-ASCII alphanumeric characters other than `-` and `_`.
///
/// # Examples
///
/// ```
/// assert_eq!(moosicbox_log_watch::normalize_profile_name(None).unwrap(), "default");
/// assert!(moosicbox_log_watch::normalize_profile_name(Some("bad name")).is_err());
/// ```
pub fn normalize_profile_name(profile: Option<&str>) -> Result<String> {
    let value = profile.unwrap_or("default").trim();
    if value.is_empty() {
        return Err(Error::new(ErrorKind::Profile, "--profile cannot be empty"));
    }
    if value.len() > 64 {
        return Err(Error::new(
            ErrorKind::Profile,
            "--profile must be 64 characters or fewer",
        ));
    }
    if !value
        .chars()
        .all(|entry| entry.is_ascii_alphanumeric() || entry == '-' || entry == '_')
    {
        return Err(Error::new(
            ErrorKind::Profile,
            "--profile may contain only ASCII letters, numbers, '-', and '_'",
        ));
    }
    Ok(value.to_string())
}

#[cfg(feature = "persistence-json")]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
struct WatchStateFile {
    version: u32,
    active_profile: Option<String>,
    #[serde(default)]
    profiles: std::collections::BTreeMap<String, WatchProfileState>,
}

#[cfg(feature = "persistence-json")]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
struct WatchProfileState {
    #[serde(default)]
    filters: Vec<WatchFilterState>,
    quick_filter: Option<String>,
    since: Option<String>,
    lines: Option<usize>,
    selected_filter_index: Option<usize>,
}

#[cfg(feature = "persistence-json")]
fn read_state_file(state_file: &Path) -> Result<WatchStateFile> {
    if !state_file.exists() {
        return Ok(WatchStateFile {
            version: 1,
            ..WatchStateFile::default()
        });
    }
    let content = std::fs::read_to_string(state_file).because(ErrorKind::State, || {
        format!("failed reading watch state file {}", state_file.display())
    })?;
    let mut state: WatchStateFile = serde_json::from_str(&content)
        .because(ErrorKind::State, || {
            format!("failed parsing watch state file {}", state_file.display())
        })?;
    if state.version == 0 {
        state.version = 1;
    }
    Ok(state)
}

#[cfg(feature = "persistence-json")]
fn write_state_file(state_file: &Path, state: &WatchStateFile) -> Result<()> {
    if let Some(parent) = state_file.parent() {
        std::fs::create_dir_all(parent).because(ErrorKind::State, || {
            format!("failed creating state directory {}", parent.display())
        })?;
    }
    let bytes = serde_json::to_vec_pretty(state)
        .because(ErrorKind::State, || "failed encoding watch state")?;
    let temp_path = state_file.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temp_path, bytes).because(ErrorKind::State, || {
        format!(
            "failed writing temporary state file {}",
            temp_path.display()
        )
    })?;
    std::fs::rename(&temp_path, state_file).because(ErrorKind::State, || {
        format!("failed finalizing state file {}", state_file.display())
    })?;
    Ok(())
}

#[cfg(feature = "persistence-json")]
/// Lists saved profiles from the JSON state file.
///
/// The returned list always includes `default`.
///
/// # Errors
///
/// * Returns an error when the state file cannot be read.
/// * Returns an error when the state file cannot be parsed as JSON.
pub fn profiles_list(state_file: &Path) -> Result<Vec<ProfileSummary>> {
    let state = read_state_file(state_file)?;
    let active_profile = state.active_profile.as_deref().unwrap_or("default");
    let mut names = state.profiles.keys().cloned().collect::<Vec<_>>();
    if !names.iter().any(|name| name == "default") {
        names.push("default".to_string());
    }
    names.sort();
    Ok(names
        .into_iter()
        .map(|name| ProfileSummary {
            filter_count: state
                .profiles
                .get(&name)
                .map_or(0, |profile| profile.filters.len()),
            active: name == active_profile,
            name,
        })
        .collect())
}

#[cfg(feature = "persistence-json")]
/// Returns full details for a specific profile.
///
/// Missing profiles resolve to an empty default profile payload.
///
/// # Errors
///
/// * Returns an error when `profile` fails validation.
/// * Returns an error when the state file cannot be read.
/// * Returns an error when the state file cannot be parsed as JSON.
pub fn profile_show(state_file: &Path, profile: Option<&str>) -> Result<ProfileDetails> {
    let profile_name = normalize_profile_name(profile)?;
    let state = read_state_file(state_file)?;
    let profile_state = state
        .profiles
        .get(&profile_name)
        .cloned()
        .unwrap_or_default();
    Ok(ProfileDetails {
        name: profile_name.clone(),
        active: state.active_profile.as_deref() == Some(profile_name.as_str()),
        quick_filter: profile_state.quick_filter,
        since: profile_state.since,
        lines: profile_state.lines,
        selected_filter_index: profile_state.selected_filter_index,
        filters: profile_state.filters,
    })
}

#[cfg(feature = "persistence-json")]
/// Deletes a saved profile from the JSON state file.
///
/// # Errors
///
/// * Returns an error when `profile` fails validation.
/// * Returns an error when attempting to delete the reserved `default` profile.
/// * Returns an error when the profile is not found.
/// * Returns an error when the state file cannot be read, parsed, or written.
pub fn profile_delete(state_file: &Path, profile: &str) -> Result<()> {
    let profile_name = normalize_profile_name(Some(profile))?;
    if profile_name == "default" {
        return Err(Error::new(
            ErrorKind::Profile,
            "cannot delete reserved profile 'default'",
        ));
    }
    let mut state = read_state_file(state_file)?;
    if state.profiles.remove(&profile_name).is_none() {
        return Err(Error::new(
            ErrorKind::Profile,
            format!("profile '{profile_name}' not found"),
        ));
    }
    if state.active_profile.as_deref() == Some(profile_name.as_str()) {
        state.active_profile = Some("default".to_string());
    }
    write_state_file(state_file, &state)
}

#[cfg(feature = "persistence-json")]
/// Renames a saved profile in the JSON state file.
///
/// # Errors
///
/// * Returns an error when either profile name fails validation.
/// * Returns an error when source and destination names are identical.
/// * Returns an error when destination profile already exists.
/// * Returns an error when source profile is not found.
/// * Returns an error when the state file cannot be read, parsed, or written.
pub fn profile_rename(state_file: &Path, from: &str, to: &str) -> Result<()> {
    let from_name = normalize_profile_name(Some(from))?;
    let to_name = normalize_profile_name(Some(to))?;
    if from_name == to_name {
        return Err(Error::new(
            ErrorKind::Profile,
            "source and destination profile names are the same",
        ));
    }
    let mut state = read_state_file(state_file)?;
    if state.profiles.contains_key(&to_name) {
        return Err(Error::new(
            ErrorKind::Profile,
            format!("profile '{to_name}' already exists"),
        ));
    }
    let profile = state.profiles.remove(&from_name).ok_or_else(|| {
        Error::new(
            ErrorKind::Profile,
            format!("profile '{from_name}' not found"),
        )
    })?;
    state.profiles.insert(to_name.clone(), profile);
    if state.active_profile.as_deref() == Some(from_name.as_str()) {
        state.active_profile = Some(to_name);
    }
    write_state_file(state_file, &state)
}

#[cfg(feature = "tui")]
mod tui {
    //! Terminal user interface for live log watching.

    #[cfg(feature = "persistence-json")]
    use super::{
        JsonLinesWatchConfig, WatchProfileState, profile_show, read_state_file,
        watch_filter_rule_to_state, write_state_file,
    };
    use super::{
        LogFilterCaseMode, LogFilterKind, LogFilterRule, ProfileDetails, WatchInputFormat,
        WatchRunConfig, WatchSource, active_log_file_path, line_matches_since,
        line_visible_in_watch, normalize_profile_name, parse_since_cutoff,
        watch_filter_state_to_rule,
    };
    use crate::error::{Because, Error, ErrorKind, Result};
    use bmux_terminal::cursor::{Hide, Show};
    use bmux_terminal::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use bmux_terminal::execute;
    use bmux_terminal::terminal;
    use bmux_terminal::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
    use bmux_terminal::terminal::{disable_raw_mode, enable_raw_mode};
    use bmux_tui::component::{Component, Constraints, LayoutCx};
    use bmux_tui::composition::TextBlock;
    use bmux_tui::geometry::{Rect, Size};
    use bmux_tui::paint::{LocalRect, PaintCx};
    use bmux_tui::style::{Color, Modifier, Style};
    use bmux_tui::terminal::Terminal;
    use bmux_tui::text::{Line, Span, Text, TextWrap};
    use bmux_tui_components::pane::{Pane, PaneComponent, PaneState};
    use std::borrow::Cow;
    use std::cell::Cell;
    use std::collections::{BTreeMap, VecDeque};
    use std::io::{BufRead, Read, Seek, Write};
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    use switchy_time::calendar::UtcDateTime;

    const WATCH_BUFFER_LIMIT: usize = 20_000;
    // Fail explicitly on oversized records; never pretend truncated output is complete.
    const WATCH_LINE_LIMIT: usize = 64 * 1024;
    const WATCH_READ_LIMIT: u64 = 64 * 1024;
    const WATCH_RETAINED_BYTES: usize = 16 * 1024 * 1024;
    const WATCH_STATUS_HEIGHT: u16 = 4;
    const WATCH_FILTER_HEIGHT: u16 = 5;
    const WATCH_INFO_HEIGHT: u16 = 3;

    #[derive(Debug, Clone)]
    struct WatchEntry {
        raw: String,
        display: String,
        fields: BTreeMap<String, String>,
    }

    impl WatchEntry {
        fn from_line(line: &str, input_format: &WatchInputFormat) -> Self {
            match input_format {
                WatchInputFormat::PlainText => Self {
                    raw: line.to_string(),
                    display: line.to_string(),
                    fields: BTreeMap::new(),
                },
                #[cfg(feature = "persistence-json")]
                WatchInputFormat::JsonLines(config) => json_line_entry(line, config),
            }
        }

        fn matches_text(&self, value: &str) -> bool {
            self.raw.contains(value)
                || self.display.contains(value)
                || self.fields.values().any(|field| field.contains(value))
        }
    }

    #[cfg(feature = "persistence-json")]
    fn json_line_entry(line: &str, config: &JsonLinesWatchConfig) -> WatchEntry {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            return WatchEntry {
                raw: line.to_string(),
                display: format!("[json parse error] {line}"),
                fields: BTreeMap::new(),
            };
        };

        let mut fields = BTreeMap::new();
        flatten_json_fields(None, &value, &mut fields);
        let display = if config.columns.is_empty() {
            line.to_string()
        } else {
            config
                .columns
                .iter()
                .map(|column| {
                    let raw = json_path_value(&value, &column.path).unwrap_or_default();
                    format_column_value(&raw, column.width)
                })
                .collect::<Vec<_>>()
                .join("  ")
        };

        WatchEntry {
            raw: line.to_string(),
            display,
            fields,
        }
    }

    #[cfg(feature = "persistence-json")]
    fn flatten_json_fields(
        prefix: Option<&str>,
        value: &serde_json::Value,
        fields: &mut BTreeMap<String, String>,
    ) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    let path =
                        prefix.map_or_else(|| key.clone(), |prefix| format!("{prefix}.{key}"));
                    flatten_json_fields(Some(&path), value, fields);
                }
            }
            _ => {
                if let Some(prefix) = prefix {
                    fields.insert(prefix.to_string(), json_value_to_display(value));
                }
            }
        }
    }

    #[cfg(feature = "persistence-json")]
    fn json_path_value(value: &serde_json::Value, path: &str) -> Option<String> {
        let mut current = value;
        for part in path.split('.') {
            current = current.get(part)?;
        }
        Some(json_value_to_display(current))
    }

    #[cfg(feature = "persistence-json")]
    fn json_value_to_display(value: &serde_json::Value) -> String {
        match value {
            serde_json::Value::Null => String::new(),
            serde_json::Value::Bool(value) => value.to_string(),
            serde_json::Value::Number(value) => value.to_string(),
            serde_json::Value::String(value) => value.clone(),
            serde_json::Value::Array(_) | serde_json::Value::Object(_) => value.to_string(),
        }
    }

    #[cfg(feature = "persistence-json")]
    fn format_column_value(value: &str, width: Option<usize>) -> String {
        let Some(width) = width else {
            return value.to_string();
        };
        let mut truncated = value.chars().take(width).collect::<String>();
        if value.chars().count() > width && width > 0 {
            truncated.pop();
            truncated.push('…');
        }
        format!("{truncated:<width$}")
    }

    #[derive(Debug, Clone, Copy, Default)]
    struct AnsiStyleState {
        fg: Option<Color>,
        bg: Option<Color>,
        bold: bool,
        underline: bool,
    }

    impl AnsiStyleState {
        fn to_style(self) -> Style {
            let mut style = Style::default();
            if let Some(fg) = self.fg {
                style = style.fg(fg);
            }
            if let Some(bg) = self.bg {
                style = style.bg(bg);
            }
            if self.bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            if self.underline {
                style = style.add_modifier(Modifier::UNDERLINE);
            }
            style
        }

        fn apply_sgr_codes(&mut self, codes: &[u16]) {
            if codes.is_empty() {
                *self = Self::default();
                return;
            }

            let mut index = 0;
            while index < codes.len() {
                match codes[index] {
                    0 => *self = Self::default(),
                    1 => self.bold = true,
                    4 => self.underline = true,
                    22 => self.bold = false,
                    24 => self.underline = false,
                    30..=37 => self.fg = Some(basic_ansi_color(codes[index] - 30, false)),
                    90..=97 => self.fg = Some(basic_ansi_color(codes[index] - 90, true)),
                    39 => self.fg = None,
                    40..=47 => self.bg = Some(basic_ansi_color(codes[index] - 40, false)),
                    100..=107 => self.bg = Some(basic_ansi_color(codes[index] - 100, true)),
                    49 => self.bg = None,
                    38 => {
                        if let Some((color, consumed)) =
                            parse_extended_ansi_color(&codes[index + 1..])
                        {
                            self.fg = Some(color);
                            index += consumed;
                        }
                    }
                    48 => {
                        if let Some((color, consumed)) =
                            parse_extended_ansi_color(&codes[index + 1..])
                        {
                            self.bg = Some(color);
                            index += consumed;
                        }
                    }
                    _ => {}
                }
                index += 1;
            }
        }
    }

    fn basic_ansi_color(code: u16, bright: bool) -> Color {
        match (code, bright) {
            (0, false) => Color::Black,
            (1, false) => Color::Red,
            (2, false) => Color::Green,
            (3, false) => Color::Yellow,
            (4, false) => Color::Blue,
            (5, false) => Color::Magenta,
            (6, false) => Color::Cyan,
            (7, false) => Color::White,
            (0, true) => Color::BrightBlack,
            (1, true) => Color::BrightRed,
            (2, true) => Color::BrightGreen,
            (3, true) => Color::BrightYellow,
            (4, true) => Color::BrightBlue,
            (5, true) => Color::BrightMagenta,
            (6, true) => Color::BrightCyan,
            (7, true) => Color::BrightWhite,
            _ => Color::Default,
        }
    }

    fn parse_extended_ansi_color(codes: &[u16]) -> Option<(Color, usize)> {
        if codes.len() >= 2 && codes[0] == 5 {
            let index = u8::try_from(codes[1]).ok()?;
            return Some((Color::Indexed(index), 2));
        }
        if codes.len() >= 4 && codes[0] == 2 {
            let red = u8::try_from(codes[1]).ok()?;
            let green = u8::try_from(codes[2]).ok()?;
            let blue = u8::try_from(codes[3]).ok()?;
            return Some((Color::Rgb(red, green, blue), 4));
        }
        None
    }

    fn parse_sgr_codes(param_block: &str) -> Vec<u16> {
        if param_block.is_empty() {
            return vec![0];
        }

        param_block
            .split(';')
            .filter_map(|entry| {
                if entry.is_empty() {
                    Some(0)
                } else {
                    entry.parse::<u16>().ok()
                }
            })
            .collect()
    }

    fn decode_escaped_ansi(line: &str) -> String {
        line.replace("\\x1b", "\u{001b}")
            .replace("\\x1B", "\u{001b}")
            .replace("\\u001b", "\u{001b}")
            .replace("\\u001B", "\u{001b}")
    }

    fn ansi_to_line(line: &str) -> Line {
        let decoded = decode_escaped_ansi(line);
        let bytes = decoded.as_bytes();
        let mut spans = Vec::new();
        let mut style_state = AnsiStyleState::default();
        let mut segment_start = 0usize;
        let mut index = 0usize;

        while index < bytes.len() {
            if bytes[index] != 0x1b {
                index += 1;
                continue;
            }

            if segment_start < index {
                spans.push(Span::styled(
                    decoded[segment_start..index].to_string(),
                    style_state.to_style(),
                ));
            }

            if index + 1 >= bytes.len() || bytes[index + 1] != b'[' {
                index += 1;
                segment_start = index;
                continue;
            }

            let mut final_index = index + 2;
            while final_index < bytes.len() && !(0x40..=0x7e).contains(&bytes[final_index]) {
                final_index += 1;
            }

            if final_index >= bytes.len() {
                segment_start = decoded.len();
                break;
            }

            if bytes[final_index] == b'm' {
                let params = &decoded[index + 2..final_index];
                let codes = parse_sgr_codes(params);
                style_state.apply_sgr_codes(&codes);
            }

            index = final_index + 1;
            segment_start = index;
        }

        if segment_start < decoded.len() {
            spans.push(Span::styled(
                decoded[segment_start..].to_string(),
                style_state.to_style(),
            ));
        }

        if spans.is_empty() {
            spans.push(Span::raw(String::new()));
        }

        Line { spans }
    }

    struct UiGuard {
        active: bool,
    }

    impl UiGuard {
        fn activate() -> Result<Self> {
            enable_raw_mode()
                .because(ErrorKind::Terminal, || "failed enabling raw mode for watch")?;
            let guard = Self { active: true };
            let mut stdout = std::io::stdout();
            execute!(stdout, EnterAlternateScreen, Hide)
                .because(ErrorKind::Terminal, || "failed entering alternate screen")?;
            Ok(guard)
        }

        fn finish(mut self) -> Result<()> {
            let mut stdout = std::io::stdout();
            let screen = execute!(stdout, Show, LeaveAlternateScreen);
            let raw = disable_raw_mode();
            screen.because(
                ErrorKind::Terminal,
                || "failed restoring watch screen/cursor",
            )?;
            raw.because(
                ErrorKind::Terminal,
                || "failed restoring watch terminal mode",
            )?;
            self.active = false;
            Ok(())
        }
    }

    impl Drop for UiGuard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let mut stdout = std::io::stdout();
            let _ = execute!(stdout, Show, LeaveAlternateScreen);
            let _ = disable_raw_mode();
        }
    }

    /// Runs the interactive terminal log watch UI.
    ///
    /// # Errors
    ///
    /// * Returns an error when profile configuration is invalid.
    /// * Returns an error when log files cannot be opened, read, or tailed.
    /// * Returns an error when terminal raw mode or alternate screen setup fails.
    /// * Returns an error when rendering or keyboard event handling fails.
    /// * Returns an error when watcher record, filter, preload, or frame budgets are exceeded.
    /// * Returns an error when terminal cleanup fails on normal exit.
    /// * Returns an error when persistence is enabled and state cannot be read or written.
    #[allow(clippy::too_many_lines, clippy::collapsible_match)]
    pub fn run_watch(config: WatchRunConfig) -> Result<()> {
        within_budget(
            config.title.len() <= 4096,
            || "watch title exceeds 4096 bytes",
        )?;
        #[cfg(feature = "persistence-json")]
        if let Some(path) = config.state_file.as_deref() {
            match std::fs::metadata(path) {
                Ok(metadata) => within_budget(
                    metadata.len() <= 1024 * 1024,
                    || "watch profile state exceeds 1 MiB",
                )?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(Error::from_cause(ErrorKind::State, error)),
            }
        }
        let profile_name = normalize_profile_name(config.profile.as_deref())?;

        #[cfg(feature = "persistence-json")]
        let mut persisted_profile = match config.state_file.as_deref() {
            Some(state_file) => profile_show(state_file, Some(&profile_name))?,
            None => ProfileDetails {
                name: profile_name.clone(),
                active: true,
                quick_filter: None,
                since: None,
                lines: None,
                selected_filter_index: None,
                filters: Vec::new(),
            },
        };

        #[cfg(not(feature = "persistence-json"))]
        let mut persisted_profile = ProfileDetails {
            name: profile_name.clone(),
            active: true,
            quick_filter: None,
            since: None,
            lines: None,
            selected_filter_index: None,
            filters: Vec::new(),
        };

        let effective_lines = config.lines.or(persisted_profile.lines).unwrap_or(200);
        let effective_since = config
            .since
            .clone()
            .or_else(|| persisted_profile.since.clone());
        let since_cutoff = match effective_since.as_deref() {
            Some(value) => Some(parse_since_cutoff(value)?),
            None => None,
        };

        let configured_patterns = config
            .include
            .iter()
            .chain(&config.include_i)
            .chain(&config.exclude)
            .chain(&config.exclude_i)
            .collect::<Vec<_>>();
        within_budget(
            configured_patterns.len() + persisted_profile.filters.len() <= 256
                && configured_patterns
                    .iter()
                    .all(|pattern| pattern.len() <= 4096)
                && persisted_profile
                    .filters
                    .iter()
                    .all(|filter| filter.pattern.len() <= 4096),
            || "watch filter budget exceeded (256 rules, 4096 bytes per pattern)",
        )?;
        let mut filters = persisted_profile
            .filters
            .iter()
            .cloned()
            .map(watch_filter_state_to_rule)
            .collect::<Vec<_>>();
        filters.extend(seed_filters(
            &config.include,
            &config.include_i,
            &config.exclude,
            &config.exclude_i,
        ));

        let mut selected_filter = persisted_profile.selected_filter_index.unwrap_or_default();
        if selected_filter >= filters.len() {
            selected_filter = filters.len().saturating_sub(1);
        }
        let mut status_message = String::new();
        let mut quick_filter = persisted_profile.quick_filter.take();
        let mut paused = false;
        let mut auto_follow = true;
        let mut log_cursor = usize::MAX;

        let source = config
            .source
            .clone()
            .unwrap_or_else(|| WatchSource::DirectoryPrefix {
                log_dir: config.log_dir.clone(),
                log_file_prefix: config.log_file_prefix.clone(),
            });
        let mut active_path = source_active_path(&source);
        let mut entries = VecDeque::new();
        let mut pending_fragment = Vec::new();
        let mut read_offset = 0_u64;

        if active_path.exists() {
            preload_entries(
                &active_path,
                &mut entries,
                effective_lines,
                since_cutoff,
                WATCH_BUFFER_LIMIT,
                &config.input_format,
            )?;
        }

        let mut log_file = open_log_file(&active_path)?;
        if let Some(file) = log_file.as_mut() {
            read_offset = file
                .metadata()
                .because(ErrorKind::Log, || {
                    format!("failed reading metadata for {}", active_path.display())
                })?
                .len();
        }

        let guard = UiGuard::activate()?;
        let (cols, rows) =
            terminal::size().because(ErrorKind::Terminal, || "failed reading terminal size")?;
        let mut terminal = Terminal::new(std::io::stdout(), checked_terminal_area(cols, rows)?);

        let save_state = |filters: &[LogFilterRule],
                          quick_filter: Option<&str>,
                          selected_filter: usize|
         -> Result<()> {
            #[cfg(not(feature = "persistence-json"))]
            let _ = (filters, quick_filter, selected_filter);
            #[cfg(feature = "persistence-json")]
            {
                if let Some(state_file) = config.state_file.as_deref() {
                    save_profile_state(
                        state_file,
                        &profile_name,
                        filters,
                        quick_filter,
                        effective_since.as_deref(),
                        effective_lines,
                        selected_filter,
                    )?;
                }
            }
            Ok(())
        };

        loop {
            within_budget(
                filters.len() <= 256 && filters.iter().all(|filter| filter.pattern.len() <= 4096),
                || "watch filter budget exceeded (256 rules, 4096 bytes per pattern)",
            )?;
            if let Some(pattern) = quick_filter.as_deref() {
                within_budget(pattern.len() <= 4096, || "quick filter exceeds 4096 bytes")?;
            }
            let newest_path = source_active_path(&source);
            if newest_path != active_path {
                active_path = newest_path;
                log_file = open_log_file(&active_path)?;
                read_offset = 0;
                pending_fragment.clear();
                status_message = format!("switched to {}", active_path.display());
            }

            if !paused {
                if log_file.is_none() {
                    log_file = open_log_file(&active_path)?;
                    if log_file.is_some() {
                        status_message = format!("opened {}", active_path.display());
                    }
                }

                if let Some(file) = log_file.as_mut()
                    && let Some(new_lines) =
                        read_log_delta(file, &active_path, &mut read_offset, &mut pending_fragment)?
                {
                    for line in new_lines {
                        if line_matches_since(&line, since_cutoff) {
                            entries.push_back(WatchEntry::from_line(&line, &config.input_format));
                        }
                    }
                    trim_entries(&mut entries, WATCH_BUFFER_LIMIT);
                    if auto_follow {
                        log_cursor = usize::MAX;
                    }
                }
            }

            render(
                &mut terminal,
                &config.title,
                &active_path,
                &entries,
                &filters,
                selected_filter,
                quick_filter.as_deref(),
                paused,
                &profile_name,
                log_cursor,
                auto_follow,
                &status_message,
            )?;

            let visible_count = entries
                .iter()
                .filter(|entry| entry_visible_in_watch(entry, &filters, quick_filter.as_deref()))
                .count();
            if visible_count == 0 {
                log_cursor = 0;
            } else {
                if auto_follow || log_cursor == usize::MAX {
                    log_cursor = visible_count.saturating_sub(1);
                }
                log_cursor = log_cursor.min(visible_count.saturating_sub(1));
            }

            if !event::poll(Duration::from_millis(120))
                .because(ErrorKind::Terminal, || "failed polling watch input")?
            {
                continue;
            }
            let Event::Key(key) =
                event::read().because(ErrorKind::Terminal, || "failed reading watch input")?
            else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                break;
            }
            let prompted = matches!(key.code, KeyCode::Char('a' | 'x' | '/'));

            let viewport = viewport_height();
            match key.code {
                KeyCode::Char('q') => break,
                KeyCode::Char('p') => {
                    paused = !paused;
                    status_message = if paused {
                        "paused ingest".to_string()
                    } else {
                        "resumed ingest".to_string()
                    };
                }
                KeyCode::Char('a') => {
                    if let Some(pattern) = prompt_line("Add include regex: ")? {
                        filters.push(LogFilterRule::new(
                            LogFilterKind::Include,
                            pattern,
                            LogFilterCaseMode::Sensitive,
                        ));
                        selected_filter = filters.len().saturating_sub(1);
                        if let Err(error) =
                            save_state(&filters, quick_filter.as_deref(), selected_filter)
                        {
                            status_message = format!("failed saving watch state: {error:#}");
                        }
                    }
                }
                KeyCode::Char('x') => {
                    if let Some(pattern) = prompt_line("Add exclude regex: ")? {
                        filters.push(LogFilterRule::new(
                            LogFilterKind::Exclude,
                            pattern,
                            LogFilterCaseMode::Sensitive,
                        ));
                        selected_filter = filters.len().saturating_sub(1);
                        if let Err(error) =
                            save_state(&filters, quick_filter.as_deref(), selected_filter)
                        {
                            status_message = format!("failed saving watch state: {error:#}");
                        }
                    }
                }
                KeyCode::Char('/') => {
                    quick_filter = prompt_line("Quick substring filter (empty clears): ")?;
                    if let Err(error) =
                        save_state(&filters, quick_filter.as_deref(), selected_filter)
                    {
                        status_message = format!("failed saving watch state: {error:#}");
                    }
                }
                KeyCode::Char('c') => {
                    filters.clear();
                    selected_filter = 0;
                    quick_filter = None;
                    status_message = "cleared filters".to_string();
                    if let Err(error) =
                        save_state(&filters, quick_filter.as_deref(), selected_filter)
                    {
                        status_message = format!("failed saving watch state: {error:#}");
                    }
                }
                KeyCode::Char('t') => {
                    if let Some(filter) = filters.get_mut(selected_filter) {
                        filter.enabled = !filter.enabled;
                        if let Err(error) =
                            save_state(&filters, quick_filter.as_deref(), selected_filter)
                        {
                            status_message = format!("failed saving watch state: {error:#}");
                        }
                    }
                }
                KeyCode::Char('i') => {
                    if let Some(filter) = filters.get_mut(selected_filter) {
                        filter.toggle_case_mode();
                        if let Err(error) =
                            save_state(&filters, quick_filter.as_deref(), selected_filter)
                        {
                            status_message = format!("failed saving watch state: {error:#}");
                        }
                    }
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if visible_count > 0 {
                        auto_follow = false;
                        log_cursor = log_cursor
                            .saturating_add((viewport / 2).max(1))
                            .min(visible_count.saturating_sub(1));
                    }
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    auto_follow = false;
                    log_cursor = log_cursor.saturating_sub((viewport / 2).max(1));
                }
                KeyCode::Char('d') => {
                    if selected_filter < filters.len() {
                        let _ = filters.remove(selected_filter);
                        if selected_filter >= filters.len() {
                            selected_filter = filters.len().saturating_sub(1);
                        }
                        if let Err(error) =
                            save_state(&filters, quick_filter.as_deref(), selected_filter)
                        {
                            status_message = format!("failed saving watch state: {error:#}");
                        }
                    }
                }
                KeyCode::Char('j') => {
                    if visible_count > 0 {
                        auto_follow = false;
                        log_cursor = log_cursor
                            .saturating_add(1)
                            .min(visible_count.saturating_sub(1));
                    }
                }
                KeyCode::Char('k') => {
                    auto_follow = false;
                    log_cursor = log_cursor.saturating_sub(1);
                }
                KeyCode::Char('g') => {
                    auto_follow = false;
                    log_cursor = 0;
                }
                KeyCode::Char('G') => {
                    auto_follow = true;
                    if visible_count > 0 {
                        log_cursor = visible_count.saturating_sub(1);
                    }
                }
                KeyCode::PageDown => {
                    if visible_count > 0 {
                        auto_follow = false;
                        log_cursor = log_cursor
                            .saturating_add(viewport.max(1))
                            .min(visible_count.saturating_sub(1));
                    }
                }
                KeyCode::PageUp => {
                    auto_follow = false;
                    log_cursor = log_cursor.saturating_sub(viewport.max(1));
                }
                KeyCode::Up => {
                    selected_filter = selected_filter.saturating_sub(1);
                }
                KeyCode::Down => {
                    if selected_filter + 1 < filters.len() {
                        selected_filter += 1;
                    }
                }
                _ => {}
            }
            // Canonical prompts write outside the retained frame. Repaint even
            // when terminal dimensions did not change.
            if prompted {
                terminal.reset();
            }
        }

        save_state(&filters, quick_filter.as_deref(), selected_filter)?;
        guard.finish()
    }

    fn seed_filters(
        include: &[String],
        include_i: &[String],
        exclude: &[String],
        exclude_i: &[String],
    ) -> Vec<LogFilterRule> {
        let mut filters = Vec::new();
        filters.extend(include.iter().cloned().map(|pattern| {
            LogFilterRule::new(
                LogFilterKind::Include,
                pattern,
                LogFilterCaseMode::Sensitive,
            )
        }));
        filters.extend(include_i.iter().cloned().map(|pattern| {
            LogFilterRule::new(
                LogFilterKind::Include,
                pattern,
                LogFilterCaseMode::Insensitive,
            )
        }));
        filters.extend(exclude.iter().cloned().map(|pattern| {
            LogFilterRule::new(
                LogFilterKind::Exclude,
                pattern,
                LogFilterCaseMode::Sensitive,
            )
        }));
        filters.extend(exclude_i.iter().cloned().map(|pattern| {
            LogFilterRule::new(
                LogFilterKind::Exclude,
                pattern,
                LogFilterCaseMode::Insensitive,
            )
        }));
        filters
    }

    #[cfg(feature = "persistence-json")]
    fn save_profile_state(
        state_file: &Path,
        profile_name: &str,
        filters: &[LogFilterRule],
        quick_filter: Option<&str>,
        since: Option<&str>,
        lines: usize,
        selected_filter: usize,
    ) -> Result<()> {
        let mut state = read_state_file(state_file)?;
        state.version = 1;
        state.active_profile = Some(profile_name.to_string());
        state.profiles.insert(
            profile_name.to_string(),
            WatchProfileState {
                filters: filters.iter().map(watch_filter_rule_to_state).collect(),
                quick_filter: quick_filter
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(ToString::to_string),
                since: since
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(ToString::to_string),
                lines: Some(lines.max(1)),
                selected_filter_index: Some(selected_filter),
            },
        );
        write_state_file(state_file, &state)
    }

    /// Fails with an [`ErrorKind::Budget`] error saying `message()` unless the input is `within`
    /// its budget.
    fn within_budget<M: Into<Cow<'static, str>>>(
        within: bool,
        message: impl FnOnce() -> M,
    ) -> Result<()> {
        if within {
            Ok(())
        } else {
            Err(Error::new(ErrorKind::Budget, message()))
        }
    }

    fn open_log_file(path: &Path) -> Result<Option<std::fs::File>> {
        if !path.exists() {
            return Ok(None);
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .open(path)
            .because(ErrorKind::Log, || {
                format!("failed opening log file {}", path.display())
            })?;
        Ok(Some(file))
    }

    fn source_active_path(source: &WatchSource) -> PathBuf {
        match source {
            WatchSource::DirectoryPrefix {
                log_dir,
                log_file_prefix,
            } => active_log_file_path(log_dir, log_file_prefix),
            WatchSource::File { path } => path.clone(),
        }
    }

    fn entry_visible_in_watch(
        entry: &WatchEntry,
        filters: &[LogFilterRule],
        quick_filter: Option<&str>,
    ) -> bool {
        line_visible_in_watch(&entry.raw, filters, quick_filter)
            || line_visible_in_watch(&entry.display, filters, quick_filter)
            || quick_filter.is_some_and(|value| entry.matches_text(value))
    }

    fn preload_entries(
        path: &Path,
        entries: &mut VecDeque<WatchEntry>,
        lines: usize,
        since_cutoff: Option<UtcDateTime>,
        max_entries: usize,
        input_format: &WatchInputFormat,
    ) -> Result<()> {
        let mut file =
            std::fs::File::open(path).map_err(|error| Error::from_cause(ErrorKind::Log, error))?;
        let preload_end = file
            .metadata()
            .map_err(|error| Error::from_cause(ErrorKind::Log, error))?
            .len();
        within_budget(preload_end <= WATCH_RETAINED_BYTES as u64, || {
            format!(
                "initial log exceeds 16 MiB watch preload budget: {}",
                path.display()
            )
        })?;
        let mut offset = 0;
        let mut pending = Vec::new();
        while offset < preload_end {
            let Some(batch) = read_log_delta(&mut file, path, &mut offset, &mut pending)? else {
                break;
            };
            for line in batch {
                if line_matches_since(&line, since_cutoff) {
                    entries.push_back(WatchEntry::from_line(
                        line.trim_end_matches('\r'),
                        input_format,
                    ));
                }
            }
            trim_entries(entries, max_entries.min(lines));
        }
        if !pending.is_empty() {
            let line = std::str::from_utf8(&pending)
                .because(ErrorKind::Log, || "invalid UTF-8 in log record")?;
            if line_matches_since(line, since_cutoff) {
                entries.push_back(WatchEntry::from_line(line, input_format));
            }
            trim_entries(entries, max_entries.min(lines));
        }
        Ok(())
    }

    fn trim_entries(entries: &mut VecDeque<WatchEntry>, max_entries: usize) {
        let mut bytes = entries.iter().map(entry_bytes).sum::<usize>();
        while entries.len() > max_entries || bytes > WATCH_RETAINED_BYTES {
            if let Some(entry) = entries.pop_front() {
                bytes = bytes.saturating_sub(entry_bytes(&entry));
            } else {
                break;
            }
        }
    }

    fn entry_bytes(entry: &WatchEntry) -> usize {
        entry.raw.len()
            + entry.display.len()
            + entry
                .fields
                .iter()
                .map(|(key, value)| key.len() + value.len())
                .sum::<usize>()
    }

    fn read_log_delta(
        file: &mut std::fs::File,
        path: &Path,
        read_offset: &mut u64,
        pending_fragment: &mut Vec<u8>,
    ) -> Result<Option<Vec<String>>> {
        let metadata = file.metadata().because(ErrorKind::Log, || {
            format!("failed reading metadata for {}", path.display())
        })?;
        let file_len = metadata.len();
        if file_len < *read_offset {
            *read_offset = 0;
            pending_fragment.clear();
        }
        if file_len == *read_offset {
            return Ok(None);
        }
        file.seek(std::io::SeekFrom::Start(*read_offset))
            .because(ErrorKind::Log, || {
                format!("failed seeking {}", path.display())
            })?;
        let mut chunk = Vec::new();
        file.take(WATCH_READ_LIMIT)
            .read_to_end(&mut chunk)
            .because(ErrorKind::Log, || {
                format!("failed reading appended logs from {}", path.display())
            })?;
        *read_offset += chunk.len() as u64;
        if chunk.is_empty() {
            return Ok(None);
        }
        pending_fragment.extend_from_slice(&chunk);
        let mut complete = Vec::new();
        let mut start = 0;
        for (index, byte) in pending_fragment.iter().enumerate() {
            if *byte == b'\n' {
                let record = &pending_fragment[start..index];
                within_budget(
                    record.len() <= WATCH_LINE_LIMIT,
                    || "log record exceeds 64 KiB watch limit",
                )?;
                complete.push(
                    std::str::from_utf8(record)
                        .because(ErrorKind::Log, || "invalid UTF-8 in log record")?
                        .to_string(),
                );
                start = index + 1;
            }
        }
        pending_fragment.drain(..start);
        within_budget(
            pending_fragment.len() <= WATCH_LINE_LIMIT,
            || "unfinished log record exceeds 64 KiB watch limit",
        )?;
        Ok(Some(complete))
    }

    fn checked_terminal_area(cols: u16, rows: u16) -> Result<Rect> {
        within_budget(
            usize::from(cols) * usize::from(rows) <= 1_000_000,
            || "terminal exceeds watch frame budget (1,000,000 cells)",
        )?;
        Ok(Rect::new(0, 0, cols, rows))
    }

    fn watch_areas(area: Rect) -> Vec<Rect> {
        bmux_tui::layout::Layout::vertical()
            .constraints(vec![
                bmux_tui::layout::Constraint::Length(WATCH_STATUS_HEIGHT),
                bmux_tui::layout::Constraint::Min(5),
                bmux_tui::layout::Constraint::Length(WATCH_FILTER_HEIGHT),
                bmux_tui::layout::Constraint::Length(WATCH_INFO_HEIGHT),
            ])
            .split(area)
    }

    fn paint_panel(paint: &mut PaintCx<'_, '_>, area: Rect, title: &str, lines: &[Line]) {
        if area.is_empty() {
            return;
        }
        // Log/profile strings are untrusted text, never terminal commands.
        let title = title
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        let text = Text {
            lines: lines
                .iter()
                .take(usize::from(area.height.saturating_sub(2)))
                .map(|line| Line {
                    spans: line
                        .spans
                        .iter()
                        .map(|span| {
                            Span::styled(
                                span.content
                                    .chars()
                                    .filter(|character| !character.is_control())
                                    .collect::<String>(),
                                span.style,
                            )
                        })
                        .collect(),
                })
                .collect(),
        };
        let size = Size::new(area.width, area.height);
        let state = Cell::new(PaneState::new(Rect::new(0, 0, area.width, area.height)));
        let pane = PaneComponent::new(
            format!("watch.{title}"),
            Pane::new().title(title),
            &state,
            TextBlock::new(text).wrap(TextWrap::None),
        );
        let layout = pane.layout(Constraints::tight(size), &mut LayoutCx::new());
        paint.with_child(
            i32::from(area.x),
            i64::from(area.y),
            LocalRect::new(0, 0, area.width, area.height),
            |paint| pane.paint(&layout, paint),
        );
    }

    fn viewport_height() -> usize {
        let (cols, rows) = terminal::size().unwrap_or((120, 40));
        watch_areas(Rect::new(0, 0, cols, rows))[1]
            .height
            .saturating_sub(2) as usize
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        terminal: &mut Terminal<std::io::Stdout>,
        title: &str,
        active_path: &Path,
        entries: &VecDeque<WatchEntry>,
        filters: &[LogFilterRule],
        selected_filter: usize,
        quick_filter: Option<&str>,
        paused: bool,
        profile_name: &str,
        log_cursor: usize,
        auto_follow: bool,
        status_message: &str,
    ) -> Result<()> {
        let (cols, rows) =
            terminal::size().because(ErrorKind::Terminal, || "failed reading terminal size")?;
        let area = checked_terminal_area(cols, rows)?;
        if terminal.area() != area {
            terminal.resize(area);
        }
        let mut visible_lines = entries
            .iter()
            .filter(|entry| entry_visible_in_watch(entry, filters, quick_filter))
            .map(|entry| entry.display.as_str())
            .collect::<Vec<_>>();
        if visible_lines.is_empty() {
            visible_lines.push("(no visible log lines)");
        }

        let cursor = log_cursor.min(visible_lines.len().saturating_sub(1));
        let viewport_height = watch_areas(terminal.area())[1]
            .height
            .saturating_sub(2)
            .max(1) as usize;
        let start = cursor.saturating_sub(viewport_height.saturating_sub(1));
        let end = (start + viewport_height).min(visible_lines.len());
        let visible_slice = &visible_lines[start..end];

        terminal.draw(|paint| {
            let chunks = watch_areas(paint.clip());

            let mode = if paused { "PAUSED" } else { "LIVE" };
            let follow = if auto_follow { "follow" } else { "manual" };
            let header_text = vec![
                Line { spans: vec![
                    Span::styled(title, Style::default().fg(Color::Cyan)),
                    Span::raw(format!(
                        "  [{mode}] [{follow}] profile={} window={} visible={} file={}",
                        profile_name,
                        entries.len(),
                        visible_lines.len(),
                        active_path.display()
                    )),
                ] },
                Line::raw(
                    "keys: q quit | p pause | j/k move | g/G top/bottom | ctrl-u/d half-page | pgup/pgdn page | a/x add | t toggle | i case | d delete | c clear | / search",
                ),
            ];
            paint_panel(paint, chunks[0], "Status", &header_text);

            let log_lines = visible_slice
                .iter()
                .map(|line| ansi_to_line(line))
                .collect::<Vec<_>>();
            paint_panel(paint, chunks[1], "Logs", &log_lines);

            let filter_lines = if filters.is_empty() {
                vec![Line::raw("(none)")]
            } else {
                filters
                    .iter()
                    .enumerate()
                    .map(|(index, filter)| {
                        let marker = if index == selected_filter { '>' } else { ' ' };
                        let kind = match filter.kind {
                            LogFilterKind::Include => "+",
                            LogFilterKind::Exclude => "-",
                        };
                        let enabled = if filter.enabled { "on" } else { "off" };
                        let case = match filter.case_mode {
                            LogFilterCaseMode::Sensitive => "CS",
                            LogFilterCaseMode::Insensitive => "CI",
                        };
                        let error = if filter.has_error() {
                            " (regex error)"
                        } else {
                            ""
                        };
                        Line::raw(format!(
                            "{marker} {kind} [{enabled}|{case}] /{}{error}",
                            filter.pattern
                        ))
                    })
                    .collect()
            };
            paint_panel(paint, chunks[2], "Filters", &filter_lines);

            let footer_text = if status_message.is_empty() {
                match quick_filter {
                    Some(value) if !value.is_empty() => {
                        format!("quick filter: {value} | cursor: {}/{}", cursor + 1, visible_lines.len())
                    }
                    _ => format!("cursor: {}/{}", cursor + 1, visible_lines.len()),
                }
            } else {
                status_message.to_string()
            };
            paint_panel(paint, chunks[3], "Info", &[Line::raw(footer_text)]);
        })
        .map_err(|error| Error::from_cause(ErrorKind::Terminal, error))?;

        Ok(())
    }

    fn prompt_line(prompt: &str) -> Result<Option<String>> {
        disable_raw_mode().because(
            ErrorKind::Terminal,
            || "failed disabling raw mode for prompt",
        )?;
        {
            let mut stdout = std::io::stdout();
            execute!(stdout, Show)
                .because(ErrorKind::Terminal, || "failed showing cursor for prompt")?;
            print!("\r\n{prompt}");
            stdout
                .flush()
                .because(ErrorKind::Terminal, || "failed flushing prompt")?;
        }

        let mut input = Vec::new();
        let read_result = std::io::stdin()
            .lock()
            .take(4097)
            .read_until(b'\n', &mut input);

        {
            let mut stdout = std::io::stdout();
            execute!(stdout, Hide)
                .because(ErrorKind::Terminal, || "failed hiding cursor after prompt")?;
        }
        enable_raw_mode().because(
            ErrorKind::Terminal,
            || "failed re-enabling raw mode after prompt",
        )?;
        read_result.because(ErrorKind::Terminal, || "failed reading prompt input")?;

        within_budget(input.len() <= 4096, || "watch prompt exceeds 4096 bytes")?;
        let input = std::str::from_utf8(&input)
            .because(ErrorKind::Terminal, || "invalid UTF-8 in watch prompt")?;
        let trimmed = input.trim().to_string();
        if trimmed.is_empty() {
            return Ok(None);
        }
        Ok(Some(trimmed))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[cfg(feature = "persistence-json")]
        use crate::JsonLineColumn;
        use bmux_tui::buffer::Buffer;
        use bmux_tui::frame::Frame;
        use bmux_tui::geometry::Point;
        use std::fs::{File, OpenOptions};
        use std::sync::atomic::{AtomicU64, Ordering};

        struct Fixture(PathBuf);
        impl Fixture {
            fn new(bytes: &[u8]) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(0);
                let path = std::env::temp_dir().join(format!(
                    "log-watch-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .expect("owned fixture");
                file.write_all(bytes).expect("fixture bytes");
                Self(path)
            }
            fn append(&self, bytes: &[u8]) {
                OpenOptions::new()
                    .append(true)
                    .open(&self.0)
                    .unwrap()
                    .write_all(bytes)
                    .unwrap();
            }
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        #[test]
        fn ansi_styles_match_basic_bright_indexed_and_rgb_colors() {
            let line = ansi_to_line(
                "plain\x1b[31;1;4mred\x1b[0mnormal\x1b[97mwhite\x1b[38;5;123mindexed\x1b[48;2;1;2;3mrgb",
            );
            assert_eq!(line.spans[0].content, "plain");
            assert_eq!(line.spans[1].style.fg, Some(Color::Red));
            assert!(
                line.spans[1]
                    .style
                    .modifiers
                    .contains(Modifier::BOLD | Modifier::UNDERLINE)
            );
            assert_eq!(line.spans[2].style, Style::default());
            assert_eq!(line.spans[3].style.fg, Some(Color::BrightWhite));
            assert_eq!(line.spans[4].style.fg, Some(Color::Indexed(123)));
            assert_eq!(line.spans[5].style.bg, Some(Color::Rgb(1, 2, 3)));
            assert_eq!(
                ansi_to_line("\\x1b[32mgreen").spans[0].style.fg,
                Some(Color::Green)
            );
        }

        #[test]
        fn panel_titles_preserve_the_remaining_top_border() {
            for title in [
                "Status",
                "Logs",
                "Filters",
                "Info",
                "",
                "界",
                "a title longer than the pane",
            ] {
                let area = Rect::new(0, 0, 20, 4);
                let mut buffer = Buffer::empty(area);
                let mut frame = Frame::new(&mut buffer);
                paint_panel(
                    &mut PaintCx::new(&mut frame),
                    area,
                    title,
                    &[Line::raw("body")],
                );
                assert_eq!(buffer.get(Point::new(0, 0)).unwrap().symbol, "┌");
                assert_eq!(buffer.get(Point::new(19, 0)).unwrap().symbol, "┐");
                let title_width = Line::raw(title).width().min(18);
                for x in (1 + u16::try_from(title_width).unwrap())..19 {
                    assert_eq!(
                        buffer.get(Point::new(x, 0)).unwrap().symbol,
                        "─",
                        "title={title:?}, x={x}"
                    );
                }
                assert_eq!(buffer.get(Point::new(1, 1)).unwrap().symbol, "b");
            }
        }

        #[test]
        fn panels_clip_unicode_and_preserve_style() {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 12, 5));
            let mut frame = Frame::new(&mut buffer);
            paint_panel(
                &mut PaintCx::new(&mut frame),
                Rect::new(0, 0, 12, 5),
                "Logs",
                &[
                    ansi_to_line("\x1b[31mhello界and overflow"),
                    Line::raw("second"),
                    Line::raw("third"),
                    Line::raw("hidden"),
                ],
            );
            assert_eq!(buffer.get(Point::new(0, 0)).unwrap().symbol, "┌");
            assert_eq!(buffer.get(Point::new(11, 1)).unwrap().symbol, "│");
            assert_eq!(
                buffer.get(Point::new(1, 1)).unwrap().style.fg,
                Some(Color::Red)
            );
            assert_eq!(buffer.get(Point::new(1, 3)).unwrap().symbol, "t");
            assert_eq!(buffer.get(Point::new(1, 4)).unwrap().symbol, "─");
        }

        #[test]
        fn untrusted_control_sequences_cannot_escape_the_panel() {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 4));
            let mut frame = Frame::new(&mut buffer);
            paint_panel(
                &mut PaintCx::new(&mut frame),
                Rect::new(0, 0, 20, 4),
                "Logs",
                &[
                    ansi_to_line("before\x1b]52;c;payload\x07after\x1b["),
                    Line::raw("raw\x1b[2J\r\n"),
                ],
            );
            assert!(
                buffer
                    .cells()
                    .iter()
                    .all(|cell| !cell.symbol.chars().any(char::is_control))
            );
        }

        #[test]
        fn unchanged_frames_do_not_emit_output() {
            let area = Rect::new(0, 0, 20, 4);
            let mut terminal = Terminal::new(Vec::new(), area);
            let draw = |paint: &mut PaintCx<'_, '_>| {
                paint_panel(paint, area, "Logs", &[Line::raw("same")])
            };
            terminal.draw(draw).unwrap();
            let first = terminal.retained_buffer().unwrap().clone();
            terminal.draw(draw).unwrap();
            assert_eq!(terminal.retained_buffer().unwrap().cells(), first.cells());
            // The second identical draw must report no repaint work.
            let stats = terminal.draw(draw).unwrap();
            assert_eq!(stats.changed_cells, 0);
        }

        #[test]
        fn layouts_cover_small_and_resized_terminals_without_overlap() {
            for (cols, rows) in [(0, 0), (1, 1), (8, 5), (80, 24), (120, 40)] {
                let area = Rect::new(0, 0, cols, rows);
                let chunks = watch_areas(area);
                assert_eq!(chunks.len(), 4);
                assert_eq!(
                    chunks
                        .iter()
                        .map(|chunk| u32::from(chunk.height))
                        .sum::<u32>(),
                    u32::from(rows)
                );
                for pair in chunks.windows(2) {
                    assert!(pair[0].y + pair[0].height <= pair[1].y);
                }
                let mut buffer = Buffer::empty(area);
                let mut frame = Frame::new(&mut buffer);
                for chunk in chunks {
                    paint_panel(
                        &mut PaintCx::new(&mut frame),
                        chunk,
                        "Status",
                        &[Line::raw("test")],
                    );
                }
            }
            assert!(checked_terminal_area(u16::MAX, u16::MAX).is_err());
        }

        #[test]
        fn delta_handles_partial_utf8_blank_lines_and_truncation() {
            let fixture = Fixture::new(b"one\n\n\xe2");
            let mut file = File::open(&fixture.0).unwrap();
            let mut offset = 0;
            let mut pending = Vec::new();
            assert_eq!(
                read_log_delta(&mut file, &fixture.0, &mut offset, &mut pending)
                    .unwrap()
                    .unwrap(),
                ["one", ""]
            );
            fixture.append(b"\x82\xac\npartial");
            assert_eq!(
                read_log_delta(&mut file, &fixture.0, &mut offset, &mut pending)
                    .unwrap()
                    .unwrap(),
                ["€"]
            );
            std::fs::write(&fixture.0, b"new\n").unwrap();
            assert_eq!(
                read_log_delta(&mut file, &fixture.0, &mut offset, &mut pending)
                    .unwrap()
                    .unwrap(),
                ["new"]
            );
            assert!(pending.is_empty());
        }

        #[test]
        fn read_budget_defers_backlog_without_losing_lines() {
            let bytes = b"ok\n".repeat(50_000);
            let fixture = Fixture::new(&bytes);
            let mut file = File::open(&fixture.0).unwrap();
            let mut offset = 0;
            let mut pending = Vec::new();
            let mut lines = Vec::new();
            while let Some(batch) =
                read_log_delta(&mut file, &fixture.0, &mut offset, &mut pending).unwrap()
            {
                lines.extend(batch);
            }
            assert_eq!(lines.len(), 50_000);
            assert_eq!(offset, bytes.len() as u64);
            assert!(pending.is_empty());
        }

        #[test]
        fn oversized_record_fails_explicitly() {
            let fixture = Fixture::new(&vec![b'x'; WATCH_LINE_LIMIT + 1]);
            let mut file = File::open(&fixture.0).unwrap();
            let mut offset = 0;
            let mut pending = Vec::new();
            assert!(read_log_delta(&mut file, &fixture.0, &mut offset, &mut pending).is_ok());
            assert!(
                read_log_delta(&mut file, &fixture.0, &mut offset, &mut pending)
                    .unwrap_err()
                    .to_string()
                    .contains("64 KiB")
            );
        }

        #[test]
        fn preload_preserves_tail_crlf_and_final_fragment() {
            let fixture = Fixture::new(b"old\r\nkeep\r\nfinal");
            let mut entries = VecDeque::new();
            preload_entries(
                &fixture.0,
                &mut entries,
                2,
                None,
                WATCH_BUFFER_LIMIT,
                &WatchInputFormat::PlainText,
            )
            .unwrap();
            assert_eq!(
                entries
                    .iter()
                    .map(|entry| entry.raw.as_str())
                    .collect::<Vec<_>>(),
                ["keep", "final"]
            );
        }

        #[cfg(feature = "persistence-json")]
        #[test]
        fn json_columns_and_profile_wire_format_remain_compatible() {
            let format = WatchInputFormat::JsonLines(JsonLinesWatchConfig {
                columns: vec![JsonLineColumn::new("LVL", "level")],
            });
            let entry = WatchEntry::from_line(r#"{"level":"WARN","message":"hello"}"#, &format);
            assert!(entry.display.contains("WARN"));
            assert!(entry_visible_in_watch(&entry, &[], Some("hello")));
            let rule = LogFilterRule::new(
                LogFilterKind::Include,
                "WARN".into(),
                LogFilterCaseMode::Insensitive,
            );
            let fixture = Fixture::new(br#"{"version":1,"profiles":{}}"#);
            save_profile_state(
                &fixture.0,
                "default",
                &[rule],
                Some("hello"),
                Some("1h"),
                20,
                0,
            )
            .unwrap();
            let restored = profile_show(&fixture.0, Some("default")).unwrap();
            assert_eq!(restored.quick_filter.as_deref(), Some("hello"));
            assert_eq!(restored.filters[0].pattern, "WARN");
            assert_eq!(
                restored.filters[0].case_mode,
                LogFilterCaseMode::Insensitive
            );
        }

        fn watch_config(scratch: &Path) -> WatchRunConfig {
            WatchRunConfig {
                title: "errors".to_string(),
                source: None,
                input_format: WatchInputFormat::PlainText,
                log_dir: scratch.to_path_buf(),
                log_file_prefix: "missing.log".to_string(),
                lines: None,
                since: None,
                profile: None,
                include: Vec::new(),
                include_i: Vec::new(),
                exclude: Vec::new(),
                exclude_i: Vec::new(),
                state_file: None,
            }
        }

        fn sized_file(path: &Path, len: u64) {
            File::create(path).unwrap().set_len(len).unwrap();
        }

        #[test]
        fn log_reading_errors_render_their_message_context_and_cause() {
            use crate::error_tests::{Scratch, alone, caused, rendered};

            let scratch = Scratch::new("log-reading");
            let preload = |path: &Path| {
                preload_entries(
                    path,
                    &mut VecDeque::new(),
                    10,
                    None,
                    10,
                    &WatchInputFormat::PlainText,
                )
                .unwrap_err()
            };

            let missing = scratch.0.join("missing.log");
            let open_error = File::open(&missing).unwrap_err().to_string();
            assert_eq!(
                rendered(&preload(&missing)),
                (open_error.clone(), open_error.clone(), vec![open_error])
            );

            let invalid = Fixture::new(b"ok\n\xff\n");
            assert_eq!(
                rendered(&preload(&invalid.0)),
                caused(
                    "invalid UTF-8 in log record",
                    "invalid utf-8 sequence of 1 bytes from index 0"
                )
            );
            let unfinished = Fixture::new(b"ok\n\xff");
            assert_eq!(
                rendered(&preload(&unfinished.0)),
                caused(
                    "invalid UTF-8 in log record",
                    "invalid utf-8 sequence of 1 bytes from index 0"
                )
            );

            let mut record = vec![b'x'; WATCH_LINE_LIMIT + 1];
            let endless = Fixture::new(&record);
            assert_eq!(
                rendered(&preload(&endless.0)),
                alone("unfinished log record exceeds 64 KiB watch limit")
            );
            record.push(b'\n');
            let long = Fixture::new(&record);
            assert_eq!(
                rendered(&preload(&long.0)),
                alone("log record exceeds 64 KiB watch limit")
            );

            let huge = scratch.0.join("huge.log");
            sized_file(&huge, WATCH_RETAINED_BYTES as u64 + 1);
            assert_eq!(
                rendered(&preload(&huge)),
                alone(&format!(
                    "initial log exceeds 16 MiB watch preload budget: {}",
                    huge.display()
                ))
            );

            assert_eq!(
                rendered(&checked_terminal_area(1_001, 1_000).unwrap_err()),
                alone("terminal exceeds watch frame budget (1,000,000 cells)")
            );
        }

        #[test]
        fn watch_setup_errors_render_their_message_alone() {
            use crate::error_tests::{Scratch, alone, caused, rendered};

            let scratch = Scratch::new("watch-setup");
            let config = || watch_config(&scratch.0);
            let error = |config| rendered(&run_watch(config).unwrap_err());

            assert_eq!(
                error(WatchRunConfig {
                    title: "t".repeat(4_097),
                    ..config()
                }),
                alone("watch title exceeds 4096 bytes")
            );
            assert_eq!(
                error(WatchRunConfig {
                    profile: Some("bad name".to_string()),
                    ..config()
                }),
                alone("--profile may contain only ASCII letters, numbers, '-', and '_'")
            );
            assert_eq!(
                error(WatchRunConfig {
                    since: Some("99999999999999999999s".to_string()),
                    ..config()
                }),
                caused(
                    "invalid --since value '99999999999999999999s'",
                    "number too large to fit in target type"
                )
            );
            assert_eq!(
                error(WatchRunConfig {
                    include: vec!["x".to_string(); 257],
                    ..config()
                }),
                alone("watch filter budget exceeded (256 rules, 4096 bytes per pattern)")
            );
        }

        #[cfg(feature = "persistence-json")]
        #[test]
        fn watch_state_errors_render_their_message_context_and_cause() {
            use crate::error_tests::{Scratch, alone, caused, rendered};

            let scratch = Scratch::new("watch-state");
            let config = |state_file: PathBuf| WatchRunConfig {
                state_file: Some(state_file),
                ..watch_config(&scratch.0)
            };
            let error = |state_file| rendered(&run_watch(config(state_file)).unwrap_err());

            let oversized = scratch.0.join("oversized.json");
            sized_file(&oversized, 1024 * 1024 + 1);
            assert_eq!(error(oversized), alone("watch profile state exceeds 1 MiB"));

            let file = scratch.0.join("file");
            std::fs::write(&file, b"").unwrap();
            let beneath_file = file.join("state.json");
            let metadata_error = std::fs::metadata(&beneath_file).unwrap_err().to_string();
            assert_eq!(
                error(beneath_file),
                (
                    metadata_error.clone(),
                    metadata_error.clone(),
                    vec![metadata_error]
                )
            );

            let malformed = scratch.0.join("malformed.json");
            std::fs::write(&malformed, "not json").unwrap();
            assert_eq!(
                error(malformed.clone()),
                caused(
                    &format!("failed parsing watch state file {}", malformed.display()),
                    "expected ident at line 1 column 2"
                )
            );

            let nested = file.join("nested").join("state.json");
            let create_error = std::fs::create_dir_all(file.join("nested"))
                .unwrap_err()
                .to_string();
            assert_eq!(
                rendered(
                    &save_profile_state(&nested, "default", &[], None, None, 1, 0).unwrap_err()
                ),
                caused(
                    &format!(
                        "failed creating state directory {}",
                        file.join("nested").display()
                    ),
                    &create_error
                )
            );
        }
    }
}

#[cfg(feature = "tui")]
/// Re-export of the interactive watch entrypoint.
pub use tui::run_watch;

#[cfg(test)]
mod since_tests {
    use super::{line_matches_since, parse_since_cutoff, parse_since_duration};
    use std::time::{Duration, SystemTime};
    use switchy_time::calendar::UtcDateTime;

    fn cutoff(rfc3339: &str) -> UtcDateTime {
        UtcDateTime::parse_rfc3339(rfc3339).unwrap()
    }

    fn seconds(raw: &str) -> u64 {
        parse_since_duration(raw).unwrap().as_secs()
    }

    #[test]
    fn durations_count_seconds_minutes_hours_and_days() {
        assert_eq!(seconds("45s"), 45);
        assert_eq!(seconds("30"), 30);
        assert_eq!(seconds(" 10m "), 600);
        assert_eq!(seconds("2h"), 7_200);
        assert_eq!(seconds("1d"), 86_400);
        assert_eq!(seconds("0s"), 0);
        assert_eq!(seconds("007m"), 420);
    }

    #[test]
    fn duration_errors_keep_their_messages() {
        let message = |raw: &str| format!("{:#}", parse_since_duration(raw).unwrap_err());
        assert_eq!(
            message(""),
            "--since must be a non-empty duration like 30s, 10m, 2h, or 1d"
        );
        assert_eq!(message("   "), message(""));
        assert_eq!(message("abc"), "--since must start with a number");
        assert_eq!(message("-1m"), "--since must start with a number");
        assert_eq!(
            message("5w"),
            "invalid --since unit 'w' (use s, m, h, d; example: 30s, 10m, 2h, 1d)"
        );
        assert_eq!(
            message("5 m"),
            "invalid --since unit ' m' (use s, m, h, d; example: 30s, 10m, 2h, 1d)"
        );
        assert_eq!(
            message("99999999999999999999s"),
            "invalid --since value '99999999999999999999s': number too large to fit in target type"
        );
        assert!(parse_since_cutoff("1x").is_err());
    }

    /// Which lines `--since` keeps, pinned before the timestamp parser changed hands.
    #[test]
    fn lines_match_on_their_leading_rfc3339_timestamp() {
        let at = cutoff("2026-03-15T10:00:00Z");
        let cases: &[(&str, bool)] = &[
            // The fmt layer's own timestamps.
            ("2026-03-15T10:00:00.000000Z  INFO bmux: started", true),
            ("2026-03-15T09:59:59.999999Z  INFO bmux: started", false),
            ("2026-03-15T10:30:00Z INFO bmux started", true),
            ("2026-03-15T09:30:00Z INFO bmux started", false),
            ("   2026-03-15T10:00:00Z leading whitespace", true),
            ("2026-03-15t10:00:00z lowercase", true),
            ("2026-03-15T11:00:00+01:00 offset equal", true),
            ("2026-03-15T10:59:59+01:00 offset earlier", false),
            ("2026-03-15T05:00:00-05:00 negative offset", true),
            ("2026-03-15T09:59:59.9999999999Z ten digits truncate", false),
            ("2026-03-15X10:00:00Z any one-byte separator", true),
            ("2026-03-15T10:00:00 no offset", false),
            ("2026-03-15T10:00:00Zjunk trailing", false),
            ("2026-03-15T24:00:00Z hour out of range", false),
            ("2026-02-30T10:00:00Z no such day", false),
            ("2026-03-31T23:59:60Z leap second at month end", true),
            ("2026-03-30T23:59:60Z leap second elsewhere", false),
            ("INFO missing timestamp", false),
            ("", false),
        ];
        for &(line, expected) in cases {
            assert_eq!(line_matches_since(line, Some(at)), expected, "{line:?}");
        }
        assert!(line_matches_since("anything", None));
        let nanos = cutoff("2026-03-15T10:00:00.000000001Z");
        assert!(!line_matches_since("2026-03-15T10:00:00Z x", Some(nanos)));
        assert!(line_matches_since(
            "2026-03-15T10:00:00.000000001Z x",
            Some(nanos)
        ));
    }

    #[test]
    fn cutoff_is_that_long_before_now() {
        let hour = Duration::from_secs(3_600);
        let before = UtcDateTime::from(SystemTime::now());
        let at = parse_since_cutoff("1h").unwrap();
        let after = UtcDateTime::from(SystemTime::now());
        assert!(at >= before.checked_sub(hour).unwrap());
        assert!(at <= after.checked_sub(hour).unwrap());
    }

    /// Durations whose seconds overflow, or cutoffs before year -9999, panicked under `time`.
    #[test]
    fn huge_durations_fail_or_reach_far_back_without_panicking() {
        assert_eq!(
            format!(
                "{:#}",
                parse_since_duration("9223372036854775807d").unwrap_err()
            ),
            "--since value '9223372036854775807d' is too large"
        );
        let far = parse_since_cutoff("9223372036854775807s").unwrap();
        assert!(line_matches_since("0000-01-01T00:00:00Z x", Some(far)));
    }
}

/// What callers see of each error: its message, the `{:#}` rendering and the
/// `source()` chain, pinned before the crate's error type changed hands.
#[cfg(test)]
mod error_tests {
    use super::{normalize_profile_name, parse_since_duration};
    use std::error::Error as StdError;

    /// The error's message, its `{:#}` rendering and every message in its source chain.
    pub(crate) fn rendered(error: &crate::Error) -> (String, String, Vec<String>) {
        let mut chain = Vec::new();
        let mut next: Option<&(dyn StdError + 'static)> = Some(error);
        while let Some(cause) = next {
            chain.push(cause.to_string());
            next = cause.source();
        }
        (error.to_string(), format!("{error:#}"), chain)
    }

    /// A rendering whose chain is only the message itself.
    pub(crate) fn alone(message: &str) -> (String, String, Vec<String>) {
        (
            message.to_string(),
            message.to_string(),
            vec![message.to_string()],
        )
    }

    /// A rendering of `context` caused by `cause`.
    pub(crate) fn caused(context: &str, cause: &str) -> (String, String, Vec<String>) {
        (
            context.to_string(),
            format!("{context}: {cause}"),
            vec![context.to_string(), cause.to_string()],
        )
    }

    /// A fresh, empty directory owned by one test.
    #[cfg(any(feature = "persistence-json", feature = "tui"))]
    pub(crate) struct Scratch(pub(crate) std::path::PathBuf);

    #[cfg(any(feature = "persistence-json", feature = "tui"))]
    impl Scratch {
        pub(crate) fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("log-watch-errors-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    #[cfg(any(feature = "persistence-json", feature = "tui"))]
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn since_errors_render_their_message_and_parse_cause() {
        let error = |raw: &str| rendered(&parse_since_duration(raw).unwrap_err());
        assert_eq!(
            error(""),
            alone("--since must be a non-empty duration like 30s, 10m, 2h, or 1d")
        );
        assert_eq!(error("abc"), alone("--since must start with a number"));
        assert_eq!(
            error("5w"),
            alone("invalid --since unit 'w' (use s, m, h, d; example: 30s, 10m, 2h, 1d)")
        );
        assert_eq!(
            error("9223372036854775807d"),
            alone("--since value '9223372036854775807d' is too large")
        );
        assert_eq!(
            error("99999999999999999999s"),
            caused(
                "invalid --since value '99999999999999999999s'",
                "number too large to fit in target type"
            )
        );
        assert_eq!(
            rendered(&super::parse_since_cutoff("abc").unwrap_err()),
            alone("--since must start with a number")
        );
    }

    /// Callers box these errors and send them across threads.
    #[test]
    fn errors_are_thread_safe_std_errors_that_say_what_failed() {
        fn thread_safe_std_error<E: StdError + Send + Sync + 'static>(_: &E) {}

        let error = parse_since_duration("abc").unwrap_err();
        thread_safe_std_error(&error);
        assert_eq!(error.kind(), crate::ErrorKind::Since);
        assert_eq!(
            normalize_profile_name(Some("")).unwrap_err().kind(),
            crate::ErrorKind::Profile
        );
    }

    #[test]
    fn profile_name_errors_render_their_message_alone() {
        let error = |raw: &str| rendered(&normalize_profile_name(Some(raw)).unwrap_err());
        assert_eq!(error("  "), alone("--profile cannot be empty"));
        assert_eq!(
            error(&"a".repeat(65)),
            alone("--profile must be 64 characters or fewer")
        );
        assert_eq!(
            error("bad name"),
            alone("--profile may contain only ASCII letters, numbers, '-', and '_'")
        );
    }

    #[cfg(feature = "persistence-json")]
    #[test]
    fn profile_operation_errors_render_their_message_alone() {
        use super::{profile_delete, profile_rename, profile_show};

        let scratch = Scratch::new("profile-operations");
        let state = scratch.0.join("state.json");
        std::fs::write(
            &state,
            r#"{"version":1,"active_profile":"one","profiles":{"one":{},"two":{}}}"#,
        )
        .unwrap();
        assert_eq!(
            rendered(&profile_show(&state, Some("bad name")).unwrap_err()),
            alone("--profile may contain only ASCII letters, numbers, '-', and '_'")
        );
        assert_eq!(
            rendered(&profile_delete(&state, "default").unwrap_err()),
            alone("cannot delete reserved profile 'default'")
        );
        assert_eq!(
            rendered(&profile_delete(&state, "three").unwrap_err()),
            alone("profile 'three' not found")
        );
        assert_eq!(
            rendered(&profile_rename(&state, "one", " one ").unwrap_err()),
            alone("source and destination profile names are the same")
        );
        assert_eq!(
            rendered(&profile_rename(&state, "one", "two").unwrap_err()),
            alone("profile 'two' already exists")
        );
        assert_eq!(
            rendered(&profile_rename(&state, "three", "four").unwrap_err()),
            alone("profile 'three' not found")
        );
    }

    #[cfg(feature = "persistence-json")]
    #[test]
    fn state_file_errors_render_their_context_then_the_cause() {
        use super::profiles_list;

        let scratch = Scratch::new("state-file");
        let malformed = scratch.0.join("malformed.json");
        std::fs::write(&malformed, r#"{"version": "one"}"#).unwrap();
        assert_eq!(
            rendered(&profiles_list(&malformed).unwrap_err()),
            caused(
                &format!("failed parsing watch state file {}", malformed.display()),
                r#"invalid type: string "one", expected u32 at line 1 column 17"#
            )
        );

        let directory = scratch.0.join("directory.json");
        std::fs::create_dir(&directory).unwrap();
        let read_error = std::fs::read_to_string(&directory).unwrap_err().to_string();
        assert_eq!(
            rendered(&profiles_list(&directory).unwrap_err()),
            caused(
                &format!("failed reading watch state file {}", directory.display()),
                &read_error
            )
        );
    }
}
