use super::*;
use std::fmt::Write as _;
use tempfile::TempDir;

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "fixture git command failed");
}

fn entry<'a>(report: &'a SourceAvailabilityReport, path: &str) -> &'a SourceAvailabilityEntry {
    report
        .entries
        .iter()
        .find(|entry| entry.path == Path::new(path))
        .unwrap()
}

fn declare(root: &Path, paths: &[&str]) {
    let mut text = String::new();
    for (index, path) in paths.iter().enumerate() {
        writeln!(text, "[submodule \"source {index}\"]\n path = \"{path}\"\n url = https://user:secret@example.invalid/private").unwrap();
    }
    write(root, ".gitmodules", &text);
}

#[test]
fn declarations_exports_empty_absent_and_broken_are_distinct() {
    let root = TempDir::new().unwrap();
    declare(
        root.path(),
        &[
            "missing",
            "empty",
            "source with spaces",
            "not-directory",
            "broken",
        ],
    );
    fs::create_dir(root.path().join("empty")).unwrap();
    write(
        root.path(),
        "source with spaces/src/lib.rs",
        "pub fn exported() {}\n",
    );
    write(root.path(), "not-directory", "file");
    write(root.path(), "broken/.git", "gitdir: ../absent-metadata\n");
    let report = discover(root.path());
    assert_eq!(
        entry(&report, "missing").content,
        SourceContentState::Absent
    );
    assert_eq!(entry(&report, "empty").content, SourceContentState::Empty);
    assert_eq!(
        entry(&report, "source with spaces").content,
        SourceContentState::Populated
    );
    assert_eq!(
        entry(&report, "source with spaces").checkout,
        SourceCheckoutState::NoMetadata
    );
    assert_eq!(
        entry(&report, "not-directory").content,
        SourceContentState::Broken
    );
    assert_eq!(
        entry(&report, "broken").checkout,
        SourceCheckoutState::Broken
    );
    assert_eq!(entry(&report, "broken").content, SourceContentState::Empty);
    assert!(
        report
            .entries
            .iter()
            .all(|entry| entry.declared && !entry.gitlink)
    );
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("secret"));
    assert!(!json.contains("example.invalid"));
    assert_eq!(
        serde_json::from_str::<SourceAvailabilityReport>(&json).unwrap(),
        report
    );
}

#[test]
fn index_only_and_declaration_only_do_not_imply_each_other() {
    let root = TempDir::new().unwrap();
    git(root.path(), &["init", "--quiet"]);
    declare(root.path(), &["declaration-only", "both"]);
    let pin = "1111111111111111111111111111111111111111";
    for path in ["index only with spaces", "both"] {
        git(
            root.path(),
            &["update-index", "--add", "--cacheinfo", "160000", pin, path],
        );
    }
    let report = discover(root.path());
    let indexed = entry(&report, "index only with spaces");
    assert!(!indexed.declared);
    assert!(indexed.gitlink);
    assert_eq!(indexed.pinned_revision.as_deref(), Some(pin));
    assert_eq!(indexed.content, SourceContentState::Absent);
    let declaration = entry(&report, "declaration-only");
    assert!(!declaration.gitlink);
    assert!(declaration.declared);
    assert!(declaration.pinned_revision.is_none());
    assert!(entry(&report, "both").gitlink);
    assert!(entry(&report, "both").declared);
}

#[test]
fn nested_exports_are_discovered_without_git_markers() {
    let root = TempDir::new().unwrap();
    declare(root.path(), &["outer"]);
    declare(&root.path().join("outer"), &["inner missing"]);
    let report = discover(root.path());
    assert_eq!(
        entry(&report, "outer").content,
        SourceContentState::Populated
    );
    assert_eq!(
        entry(&report, "outer/inner missing").content,
        SourceContentState::Absent
    );
    assert!(entry(&report, "outer/inner missing").declared);
}

#[test]
fn exported_nested_scope_does_not_read_parent_index() {
    let root = TempDir::new().unwrap();
    git(root.path(), &["init", "--quiet"]);
    declare(root.path(), &["export"]);
    write(root.path(), "export/src/lib.rs", "");
    git(
        root.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            "1111111111111111111111111111111111111111",
            "indexed",
        ],
    );
    let report = discover(root.path());
    assert_eq!(report.entries.len(), 2);
    assert!(
        !report
            .entries
            .iter()
            .any(|entry| entry.path == Path::new("export/indexed"))
    );
}

#[test]
fn linked_worktree_marker_keeps_index_pins_local() {
    let root = TempDir::new().unwrap();
    git(root.path(), &["init", "--quiet"]);
    git(
        root.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "fixture",
        ],
    );
    let worktree = TempDir::new().unwrap();
    let path = worktree.path().join("linked checkout");
    git(
        root.path(),
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            path.to_str().unwrap(),
        ],
    );
    declare(&path, &["missing"]);
    let report = discover(&path);
    assert_eq!(report.checkout, SourceCheckoutState::LinkedWorktree);
    assert_eq!(
        entry(&report, "missing").content,
        SourceContentState::Absent
    );
}

#[test]
fn copy_reference_detects_content_loss_without_transplanting_evidence() {
    let original = TempDir::new().unwrap();
    let copy = TempDir::new().unwrap();
    declare(original.path(), &["vendor/source"]);
    write(original.path(), "vendor/source/src/lib.rs", "");
    let original = discover(original.path());
    let copy = discover_with_reference(copy.path(), &original);
    let copied = entry(&copy, "vendor/source");
    assert!(copied.reference_candidate);
    assert!(!copied.declared);
    assert!(!copied.gitlink);
    assert_eq!(copied.content, SourceContentState::Absent);
    let differences = compare(&original, &copy);
    assert_eq!(differences.len(), 1);
    assert_eq!(
        differences[0].copy.as_ref().unwrap().content,
        SourceContentState::Absent
    );
}

#[test]
fn path_matching_is_component_exact_and_requires_absent_or_empty_content() {
    let root = TempDir::new().unwrap();
    declare(root.path(), &["vendor/source", "populated", "empty"]);
    write(root.path(), "populated/README", "partial is not complete");
    fs::create_dir(root.path().join("empty")).unwrap();
    let report = discover(root.path());
    let found = match_missing_path(&report, Path::new("vendor/source/src/lib.rs")).unwrap();
    assert_eq!(found.source_path, Path::new("vendor/source"));
    assert!(match_missing_path(&report, &root.path().join("vendor/source/build.rs")).is_some());
    assert!(match_missing_path(&report, Path::new("empty/header.h")).is_some());
    for path in [
        "vendor/source-other/file",
        "vendor/other",
        "populated/missing.rs",
        "../vendor/source/file",
        "vendor/source/../elsewhere",
        "C:\\vendor\\source",
        "error: vendor/source/src/lib.rs was not found",
    ] {
        assert!(
            match_missing_path(&report, Path::new(path)).is_none(),
            "{path}"
        );
    }
}

#[test]
fn unsafe_declarations_are_issues_and_not_outside_reads() {
    let root = TempDir::new().unwrap();
    declare(
        root.path(),
        &["../outside", "/absolute", ".git/private", "safe"],
    );
    let report = discover(root.path());
    assert_eq!(report.entries.len(), 1);
    assert_eq!(report.entries[0].path, Path::new("safe"));
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.kind == SourceInventoryIssueKind::UnsafePath)
    );
}

#[cfg(unix)]
#[test]
fn symlink_sources_and_symlink_gitmodules_are_not_followed() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    declare(root.path(), &["link/missing"]);
    symlink(outside.path(), root.path().join("link")).unwrap();
    let report = discover(root.path());
    assert_eq!(
        entry(&report, "link/missing").content,
        SourceContentState::UnsafePath
    );
    assert!(match_missing_path(&report, Path::new("link/missing/file")).is_none());
    let other = TempDir::new().unwrap();
    write(
        outside.path(),
        "modules",
        "[submodule \"outside\"]\npath = outside\n",
    );
    symlink(
        outside.path().join("modules"),
        other.path().join(".gitmodules"),
    )
    .unwrap();
    let report = discover(other.path());
    assert_eq!(report.entries, []);
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.kind == SourceInventoryIssueKind::UnsafePath)
    );
}

#[test]
fn metadata_file_and_candidate_limits_are_explicit() {
    let root = TempDir::new().unwrap();
    write(
        root.path(),
        ".gitmodules",
        &" ".repeat(usize::try_from(MAX_BYTES).unwrap() + 1),
    );
    let report = discover(root.path());
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.kind == SourceInventoryIssueKind::LimitReached)
    );
    let paths: Vec<_> = (0..=MAX_ENTRIES)
        .map(|index| format!("source-{index}"))
        .collect();
    declare(
        root.path(),
        &paths.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let report = discover(root.path());
    assert_eq!(report.entries.len(), MAX_ENTRIES);
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.kind == SourceInventoryIssueKind::LimitReached)
    );
}

#[test]
fn separate_gitdir_checkout_is_content_not_completeness() {
    let root = TempDir::new().unwrap();
    let metadata = TempDir::new().unwrap();
    declare(root.path(), &["checkout"]);
    fs::create_dir(root.path().join("checkout")).unwrap();
    let gitdir = metadata.path().join("git data");
    git(
        &root.path().join("checkout"),
        &[
            "init",
            "--quiet",
            "--separate-git-dir",
            gitdir.to_str().unwrap(),
        ],
    );
    let report = discover(root.path());
    assert_eq!(
        entry(&report, "checkout").checkout,
        SourceCheckoutState::GitFile
    );
    assert_eq!(
        entry(&report, "checkout").content,
        SourceContentState::Empty
    );
    write(root.path(), "checkout/README", "only one file");
    let report = discover(root.path());
    assert_eq!(
        entry(&report, "checkout").content,
        SourceContentState::Populated
    );
}

#[test]
fn invalid_root_is_an_explicit_limitation() {
    let root = TempDir::new().unwrap();
    let report = discover(&root.path().join("absent"));
    assert_eq!(report.entries, []);
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.kind == SourceInventoryIssueKind::MetadataUnavailable)
    );
}

#[test]
fn nested_missing_match_selects_the_deepest_candidate() {
    let root = TempDir::new().unwrap();
    let mut reference = discover(root.path());
    for path in ["source", "source/nested"] {
        reference.entries.push(SourceAvailabilityEntry {
            path: path.into(),
            declared: true,
            gitlink: false,
            pinned_revision: None,
            reference_candidate: false,
            content: SourceContentState::Absent,
            checkout: SourceCheckoutState::NoMetadata,
        });
    }
    let report = discover_with_reference(root.path(), &reference);
    let found = match_missing_path(&report, Path::new("source/nested/header.h")).unwrap();
    assert_eq!(found.source_path, Path::new("source/nested"));
}

#[cfg(unix)]
#[test]
fn inventory_does_not_execute_local_helpers_hooks_or_build_scripts() {
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new().unwrap();
    git(root.path(), &["init", "--quiet"]);
    let marker = root.path().join("executed-helper");
    let script = root.path().join("local-helper.sh");
    fs::write(
        &script,
        format!("#!/bin/sh\nprintf executed > '{}'\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    git(
        root.path(),
        &["config", "core.fsmonitor", script.to_str().unwrap()],
    );
    git(
        root.path(),
        &[
            "config",
            "credential.helper",
            &format!("!{}", script.display()),
        ],
    );
    git(root.path(), &["config", "core.hooksPath", "hostile-hooks"]);
    write(
        root.path(),
        "hostile-hooks/post-index-change",
        &fs::read_to_string(&script).unwrap(),
    );
    fs::set_permissions(
        root.path().join("hostile-hooks/post-index-change"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    // An index-only pin is enough; no network, checkout or build is needed.
    git(
        root.path(),
        &[
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            "1111111111111111111111111111111111111111",
            "source",
        ],
    );
    declare(root.path(), &["source"]);
    write(
        root.path(),
        "source/build.rs",
        "compile_error!(\"must not execute builds\");",
    );
    write(root.path(), "source/Cargo.toml", "not valid Cargo syntax");
    let before = fs::read(root.path().join(".git/index")).unwrap();
    let report = discover(root.path());
    assert!(!marker.exists());
    assert!(entry(&report, "source").gitlink);
    assert_eq!(
        entry(&report, "source").content,
        SourceContentState::Populated
    );
    assert_eq!(fs::read(root.path().join(".git/index")).unwrap(), before);
    assert!(!root.path().join(".git/index.lock").exists());
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("secret"));
    assert!(!json.contains("https://"));
    assert!(!json.contains("local-helper"));
}

#[test]
fn gitmodules_include_is_not_followed() {
    let root = TempDir::new().unwrap();
    write(
        root.path(),
        "private-config",
        "[submodule \"private\"]\npath = must-not-be-discovered\n",
    );
    write(
        root.path(),
        ".gitmodules",
        "[include]\npath = private-config\n[submodule \"ordinary\"]\npath = ordinary-source\n",
    );
    let report = discover(root.path());
    assert_eq!(report.entries.len(), 1);
    assert_eq!(report.entries[0].path, Path::new("ordinary-source"));
    assert!(report.entries[0].declared);
}

#[test]
fn malformed_gitmodules_is_not_silent_success() {
    let root = TempDir::new().unwrap();
    write(root.path(), ".gitmodules", "[submodule broken\n");
    let report = discover(root.path());
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.kind == SourceInventoryIssueKind::MetadataUnavailable)
    );
}
