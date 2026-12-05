//! Size snapshots taken from ordinary Cargo builds, and the reports that compare them.
//!
//! A snapshot records, for each named build, the size of every workspace executable and of every
//! workspace library's compiled `.rlib`. It is read from the JSON messages Cargo prints with
//! `--message-format=json`, so it adds no extra compilation to a build that already runs.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    io::BufRead,
};

use anyhow::{Context, Result};
use bytesize::ByteSize;
use cargo_metadata::{Message, Metadata, PackageId};
use serde::{Deserialize, Serialize};

use crate::render::signed_size;

/// Current size snapshot schema version.
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// Hidden marker at the start of every size report, used to find and update a posted comment.
pub const REPORT_MARKER: &str = "<!-- bloaty-size-report -->";

/// Sizes recorded from one or more Cargo builds of the same commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeSnapshot {
    /// Snapshot schema version.
    pub schema_version: u32,
    /// First line of the Rust compiler version.
    pub rustc: String,
    /// Git revision when available.
    pub git_revision: Option<String>,
    /// One entry per named build.
    pub builds: Vec<BuildSizes>,
}

/// Sizes recorded from one Cargo build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildSizes {
    /// Name given to the build, such as `server`.
    pub name: String,
    /// Workspace executables the build produced.
    pub binaries: Vec<BinarySize>,
    /// Compiled `.rlib` size of each workspace library, keyed by crate name.
    pub crates: BTreeMap<String, u64>,
}

/// One executable's size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinarySize {
    /// Binary target name.
    pub name: String,
    /// Package that owns the binary.
    pub package: String,
    /// Features the package was built with.
    pub features: Vec<String>,
    /// File size in bytes.
    pub size_bytes: u64,
}

/// Reads one build's sizes from the Cargo JSON messages it printed.
///
/// Only artifacts from `workspace_members` are recorded. Executables come from binary targets;
/// crate sizes come from the `.rlib` files of library targets. Proc-macro and build-script
/// artifacts are skipped because they never end up in the shipped binary. When Cargo builds the
/// same library more than once (for example with different features for a build dependency), the
/// largest `.rlib` is kept.
///
/// # Errors
///
/// * Reading the messages fails
/// * An artifact Cargo reported no longer exists on disk
pub fn read_build(
    name: &str,
    messages: impl BufRead,
    workspace_members: &BTreeSet<PackageId>,
) -> Result<BuildSizes> {
    let mut binaries = BTreeMap::new();
    let mut crates = BTreeMap::new();
    for message in Message::parse_stream(messages) {
        let Message::CompilerArtifact(artifact) =
            message.context("failed to read Cargo JSON messages")?
        else {
            continue;
        };
        if !workspace_members.contains(&artifact.package_id) {
            continue;
        }
        let target = &artifact.target;
        if target.is_bin() {
            if let Some(path) = &artifact.executable {
                let package = package_name(&artifact.package_id);
                binaries.insert(
                    (target.name.clone(), package.clone()),
                    BinarySize {
                        name: target.name.clone(),
                        package,
                        features: artifact.features.clone(),
                        size_bytes: file_size(path.as_str())?,
                    },
                );
            }
        } else if target.is_lib() || target.is_rlib() {
            for path in artifact
                .filenames
                .iter()
                .filter(|path| path.extension() == Some("rlib"))
            {
                let size = file_size(path.as_str())?;
                let entry = crates.entry(target.name.clone()).or_insert(0);
                *entry = (*entry).max(size);
            }
        }
    }
    Ok(BuildSizes {
        name: name.to_owned(),
        binaries: binaries.into_values().collect(),
        crates,
    })
}

/// Collects named builds into a snapshot of the workspace's compiler and Git revision.
///
/// `revision` replaces the checked-out revision, for example to record a pull request's head
/// commit instead of the merge commit CI checks out.
#[must_use]
pub fn snapshot(
    metadata: &Metadata,
    revision: Option<String>,
    builds: Vec<BuildSizes>,
) -> SizeSnapshot {
    let environment = crate::environment(metadata);
    SizeSnapshot {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        rustc: environment
            .rustc
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned(),
        git_revision: revision.or(environment.git_revision),
        builds,
    }
}

/// Reads a snapshot from a JSON file.
///
/// # Errors
///
/// * The file cannot be read or is not a size snapshot
pub fn read_snapshot(path: &str) -> Result<SizeSnapshot> {
    let bytes = fs::read(path).with_context(|| format!("failed to read size snapshot {path}"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("failed to parse size snapshot {path}"))
}

fn file_size(path: &str) -> Result<u64> {
    Ok(fs::metadata(path)
        .with_context(|| format!("failed to read artifact metadata for {path}"))?
        .len())
}

/// Takes the package name out of a Cargo package ID such as `path+file:///w/app#my_app@0.1.0`,
/// `path+file:///w/app#0.1.0` (name taken from the path) or the older `app 0.1.0 (path+file:///w/app)`.
fn package_name(id: &PackageId) -> String {
    let name = match id.repr.rsplit_once('#') {
        Some((_, fragment)) if fragment.contains('@') => fragment.split('@').next(),
        Some((path, _)) => path.rsplit('/').next(),
        None => id.repr.split_whitespace().next(),
    };
    name.unwrap_or_default().to_owned()
}

/// One size that differs between two snapshots, or exists in only one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeChange {
    /// Build the size belongs to.
    pub build: String,
    /// Binary or crate name.
    pub name: String,
    /// Size in the base snapshot.
    pub base: Option<u64>,
    /// Size in the head snapshot.
    pub head: Option<u64>,
}

impl SizeChange {
    /// Signed change in bytes, counting a missing side as zero.
    #[must_use]
    pub fn delta(&self) -> i64 {
        let signed = |value: Option<u64>| i64::try_from(value.unwrap_or(0)).unwrap_or(i64::MAX);
        signed(self.head) - signed(self.base)
    }
}

/// Lists every binary in either snapshot, matched by build and binary name.
#[must_use]
pub fn binary_changes(base: &SizeSnapshot, head: &SizeSnapshot) -> Vec<SizeChange> {
    let collect = |snapshot: &SizeSnapshot| {
        snapshot
            .builds
            .iter()
            .flat_map(|build| {
                build
                    .binaries
                    .iter()
                    .map(|binary| ((build.name.clone(), binary.name.clone()), binary.size_bytes))
            })
            .collect::<BTreeMap<_, _>>()
    };
    merge(&collect(base), &collect(head))
}

/// Lists every crate whose size changed by at least `min_delta_bytes`, largest change first.
#[must_use]
pub fn crate_changes(
    base: &SizeSnapshot,
    head: &SizeSnapshot,
    min_delta_bytes: u64,
) -> Vec<SizeChange> {
    let collect = |snapshot: &SizeSnapshot| {
        snapshot
            .builds
            .iter()
            .flat_map(|build| {
                build
                    .crates
                    .iter()
                    .map(|(name, size)| ((build.name.clone(), name.clone()), *size))
            })
            .collect::<BTreeMap<_, _>>()
    };
    let mut changes = merge(&collect(base), &collect(head))
        .into_iter()
        .filter(|change| change.delta().unsigned_abs() >= min_delta_bytes.max(1))
        .collect::<Vec<_>>();
    changes.sort_by(|a, b| {
        b.delta()
            .unsigned_abs()
            .cmp(&a.delta().unsigned_abs())
            .then_with(|| (&a.build, &a.name).cmp(&(&b.build, &b.name)))
    });
    changes
}

fn merge(
    base: &BTreeMap<(String, String), u64>,
    head: &BTreeMap<(String, String), u64>,
) -> Vec<SizeChange> {
    base.keys()
        .chain(head.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|key| SizeChange {
            build: key.0.clone(),
            name: key.1.clone(),
            base: base.get(key).copied(),
            head: head.get(key).copied(),
        })
        .collect()
}

/// Crate changes listed in the visible table; the rest go in a collapsed section.
const VISIBLE_CRATE_ROWS: usize = 25;

/// Largest crates listed per build when there is nothing to compare with.
const LARGEST_CRATE_ROWS: usize = 15;

/// Renders a Markdown size report, compared with `base` when there is one.
#[must_use]
pub fn render_markdown(
    base: Option<&SizeSnapshot>,
    head: &SizeSnapshot,
    min_crate_delta_bytes: u64,
) -> String {
    let mut out = String::new();
    writeln!(out, "{REPORT_MARKER}\n## Binary sizes\n").unwrap();
    if let Some(base) = base {
        render_binary_changes(&mut out, base, head);
    } else {
        render_binaries(&mut out, head);
    }
    out.push_str("\n### Crates\n\n");
    out.push_str(
        "Each crate is measured by the size of its compiled release library (`.rlib`). This tracks how much code a crate brings in, not the exact bytes it adds to a binary.\n\n",
    );
    if let Some(base) = base {
        render_crate_changes(&mut out, base, head, min_crate_delta_bytes);
    } else {
        render_largest_crates(&mut out, head);
    }
    out
}

fn render_binary_changes(out: &mut String, base: &SizeSnapshot, head: &SizeSnapshot) {
    writeln!(
        out,
        "Compared with {} (release builds).",
        revision(base.git_revision.as_deref())
    )
    .unwrap();
    if base.rustc != head.rustc {
        writeln!(
            out,
            "\nThe compiler changed from `{}` to `{}`, so some of the difference may come from the toolchain.",
            base.rustc, head.rustc
        )
        .unwrap();
    }
    out.push_str("\n| Build | Binary | Before | After | Change |\n|---|---|--:|--:|--:|\n");
    for change in binary_changes(base, head) {
        writeln!(
            out,
            "| {} | `{}` | {} | {} | {} |",
            change.build,
            change.name,
            size_cell(change.base),
            size_cell(change.head),
            change_cell(&change)
        )
        .unwrap();
    }
}

fn render_binaries(out: &mut String, head: &SizeSnapshot) {
    writeln!(
        out,
        "No earlier sizes to compare with yet. These are the sizes for {}.",
        revision(head.git_revision.as_deref())
    )
    .unwrap();
    out.push_str("\n| Build | Binary | Size |\n|---|---|--:|\n");
    for build in &head.builds {
        for binary in &build.binaries {
            writeln!(
                out,
                "| {} | `{}` | {} |",
                build.name,
                binary.name,
                ByteSize(binary.size_bytes)
            )
            .unwrap();
        }
    }
}

fn render_crate_changes(
    out: &mut String,
    base: &SizeSnapshot,
    head: &SizeSnapshot,
    min_delta_bytes: u64,
) {
    let changes = crate_changes(base, head, min_delta_bytes);
    if changes.is_empty() {
        writeln!(
            out,
            "No crate changed by {} or more.",
            ByteSize(min_delta_bytes.max(1))
        )
        .unwrap();
        return;
    }
    writeln!(
        out,
        "{} {} changed by {} or more, largest change first.\n",
        changes.len(),
        if changes.len() == 1 {
            "crate"
        } else {
            "crates"
        },
        ByteSize(min_delta_bytes.max(1))
    )
    .unwrap();
    let (visible, hidden) = changes.split_at(changes.len().min(VISIBLE_CRATE_ROWS));
    crate_change_table(out, visible);
    if !hidden.is_empty() {
        writeln!(out, "\n<details><summary>{} more</summary>\n", hidden.len()).unwrap();
        crate_change_table(out, hidden);
        out.push_str("\n</details>\n");
    }
}

fn crate_change_table(out: &mut String, changes: &[SizeChange]) {
    out.push_str("| Build | Crate | Before | After | Change |\n|---|---|--:|--:|--:|\n");
    for change in changes {
        writeln!(
            out,
            "| {} | `{}` | {} | {} | {} |",
            change.build,
            change.name,
            size_cell(change.base),
            size_cell(change.head),
            change_cell(change)
        )
        .unwrap();
    }
}

fn render_largest_crates(out: &mut String, head: &SizeSnapshot) {
    for build in &head.builds {
        let mut crates = build.crates.iter().collect::<Vec<_>>();
        crates.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        writeln!(
            out,
            "<details><summary>Largest crates in {}</summary>\n\n| Crate | Size |\n|---|--:|",
            build.name
        )
        .unwrap();
        for (name, size) in crates.into_iter().take(LARGEST_CRATE_ROWS) {
            writeln!(out, "| `{name}` | {} |", ByteSize(*size)).unwrap();
        }
        out.push_str("\n</details>\n\n");
    }
}

fn revision(revision: Option<&str>) -> String {
    revision.map_or_else(
        || "an unknown commit".to_owned(),
        |revision| format!("`{}`", revision.chars().take(10).collect::<String>()),
    )
}

fn size_cell(size: Option<u64>) -> String {
    size.map_or_else(|| "—".to_owned(), |size| ByteSize(size).to_string())
}

fn change_cell(change: &SizeChange) -> String {
    match (change.base, change.head) {
        (None, Some(_)) => "new".to_owned(),
        (Some(_), None) => "removed".to_owned(),
        (Some(_), Some(_)) if change.delta() == 0 => "no change".to_owned(),
        (Some(base), Some(_)) => {
            #[allow(clippy::cast_precision_loss)]
            let percent = change.delta() as f64 * 100.0 / base.max(1) as f64;
            format!("{} ({percent:+.2}%)", signed_size(change.delta()))
        }
        (None, None) => "—".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn artifact(id: &str, name: &str, kind: &str, files: &[&str], exe: Option<&str>) -> String {
        serde_json::json!({
            "reason": "compiler-artifact",
            "package_id": id,
            "manifest_path": "/w/Cargo.toml",
            "target": {
                "name": name,
                "kind": [kind],
                "crate_types": [kind],
                "src_path": "/w/src/lib.rs",
                "edition": "2024",
            },
            "profile": {
                "opt_level": "3",
                "debuginfo": 0,
                "debug_assertions": false,
                "overflow_checks": false,
                "test": false,
            },
            "features": ["default"],
            "filenames": files,
            "executable": exe,
            "fresh": true,
        })
        .to_string()
    }

    fn snapshot(rev: &str, binary: u64, crates: &[(&str, u64)]) -> SizeSnapshot {
        SizeSnapshot {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            rustc: "rustc 1.0.0".to_owned(),
            git_revision: Some(rev.to_owned()),
            builds: vec![BuildSizes {
                name: "server".to_owned(),
                binaries: vec![BinarySize {
                    name: "server".to_owned(),
                    package: "server".to_owned(),
                    features: vec![],
                    size_bytes: binary,
                }],
                crates: crates.iter().map(|(n, s)| ((*n).to_owned(), *s)).collect(),
            }],
        }
    }

    #[test]
    fn reads_workspace_binaries_and_rlibs_from_cargo_messages() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, len: usize| {
            let path = dir.path().join(name);
            fs::write(&path, vec![0_u8; len]).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let exe = write("app", 300);
        let rlib = write("libcore_lib.rlib", 120);
        let rmeta = write("libcore_lib.rmeta", 40);
        let larger_rlib = write("libcore_lib-2.rlib", 150);
        let foreign = write("libserde.rlib", 999);
        let proc_macro = write("libmacros.so", 500);

        let member = "path+file:///w/app#my_app@0.1.0";
        let messages = [
            artifact(member, "core_lib", "lib", &[&rlib, &rmeta], None),
            artifact(member, "core_lib", "lib", &[&larger_rlib], None),
            artifact(
                "registry+https://github.com/rust-lang/crates.io-index#serde@1.0.0",
                "serde",
                "lib",
                &[&foreign],
                None,
            ),
            artifact(member, "macros", "proc-macro", &[&proc_macro], None),
            artifact(member, "app", "bin", &[&exe], Some(&exe)),
            r#"{"reason":"build-finished","success":true}"#.to_owned(),
        ]
        .join("\n");
        let members = BTreeSet::from([PackageId {
            repr: member.to_owned(),
        }]);

        let build = read_build("server", Cursor::new(messages), &members).unwrap();

        assert_eq!(build.name, "server");
        assert_eq!(
            build.binaries,
            vec![BinarySize {
                name: "app".to_owned(),
                package: "my_app".to_owned(),
                features: vec!["default".to_owned()],
                size_bytes: 300,
            }]
        );
        assert_eq!(build.crates, BTreeMap::from([("core_lib".to_owned(), 150)]));
    }

    #[test]
    fn package_names_come_from_any_package_id_form() {
        let name = |repr: &str| {
            package_name(&PackageId {
                repr: repr.to_owned(),
            })
        };
        assert_eq!(
            name("path+file:///w/server#moosicbox_server@0.5.0"),
            "moosicbox_server"
        );
        assert_eq!(name("path+file:///w/bloaty#0.5.0"), "bloaty");
        assert_eq!(name("bloaty 0.5.0 (path+file:///w/bloaty)"), "bloaty");
    }

    #[test]
    fn crate_changes_skip_small_noise_and_sort_largest_first() {
        let base = snapshot("a", 1000, &[("small", 100), ("big", 10_000), ("gone", 50)]);
        let head = snapshot("b", 1100, &[("small", 110), ("big", 4_000), ("new", 2_000)]);

        let changes = crate_changes(&base, &head, 40);

        let names = changes.iter().map(|c| c.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["big", "new", "gone"]);
        assert_eq!(changes[0].delta(), -6_000);
        assert_eq!(changes[2].head, None);
    }

    #[test]
    fn report_compares_binaries_with_the_base() {
        let base = snapshot("0123456789abcdef", 1024 * 1024, &[("lib", 4096)]);
        let head = snapshot("fedcba", 1024 * 1024 + 10 * 1024, &[("lib", 8192)]);

        let report = render_markdown(Some(&base), &head, 1024);

        assert!(report.starts_with(REPORT_MARKER));
        assert!(report.contains("Compared with `0123456789`"));
        assert!(report.contains("| server | `server` | 1.0 MiB | 1.0 MiB | +10.0 KiB (+0.98%) |"));
        assert!(report.contains("| server | `lib` | 4.0 KiB | 8.0 KiB | +4.0 KiB (+100.00%) |"));
        assert!(!report.contains("compiler changed"));
    }

    #[test]
    fn report_mentions_a_toolchain_change() {
        let base = snapshot("a", 10, &[]);
        let mut head = snapshot("b", 10, &[]);
        head.rustc = "rustc 2.0.0".to_owned();

        let report = render_markdown(Some(&base), &head, 1024);

        assert!(report.contains("The compiler changed from `rustc 1.0.0` to `rustc 2.0.0`"));
        assert!(report.contains("| server | `server` | 10 B | 10 B | no change |"));
        assert!(report.contains("No crate changed by 1.0 KiB or more."));
    }

    #[test]
    fn report_without_a_base_lists_the_largest_crates() {
        let head = snapshot("b", 2048, &[("small", 10), ("big", 5000)]);

        let report = render_markdown(None, &head, 1024);

        assert!(report.contains("No earlier sizes to compare with yet"));
        assert!(report.contains("| server | `server` | 2.0 KiB |"));
        let big = report.find("`big`").unwrap();
        let small = report.find("`small`").unwrap();
        assert!(big < small);
    }
}
