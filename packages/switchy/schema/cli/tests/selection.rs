//! What `migrate` and `rollback` say they do, and what they do.

use std::{fs, path::Path};

use assert_cmd::{assert::Assert, cargo::cargo_bin_cmd};
use tempfile::TempDir;

fn migrations(ids: &[&str]) -> TempDir {
    let directory = TempDir::new().unwrap();
    for id in ids {
        let migration = directory.path().join("migrations").join(id);
        fs::create_dir_all(&migration).unwrap();
        fs::write(
            migration.join("up.sql"),
            format!("CREATE TABLE t_{id} (id INTEGER);"),
        )
        .unwrap();
        fs::write(migration.join("down.sql"), format!("DROP TABLE t_{id};")).unwrap();
    }
    directory
}

fn run(directory: &Path, arguments: &[&str]) -> Assert {
    cargo_bin_cmd!("switchy-migrate")
        .args(arguments)
        .arg("--database-url")
        .arg(format!("sqlite://{}", directory.join("test.db").display()))
        .arg("--migrations-dir")
        .arg(directory.join("migrations"))
        .write_stdin("y\n")
        .assert()
}

/// The IDs in the list after `heading`.
fn listed(output: Assert, heading: &str) -> Vec<String> {
    let output = String::from_utf8(output.success().get_output().stdout.clone()).unwrap();
    output
        .lines()
        .skip_while(|x| !x.starts_with(heading))
        .skip(1)
        .take_while(|x| !x.is_empty())
        .map(|x| x.split_whitespace().last().unwrap().to_string())
        .collect()
}

fn applied(directory: &Path) -> Vec<String> {
    let output = run(directory, &["status"]).success();
    String::from_utf8(output.get_output().stdout.clone())
        .unwrap()
        .lines()
        .filter_map(|x| x.strip_prefix("✓ Applied  "))
        .map(ToString::to_string)
        .collect()
}

#[switchy_async::test(no_simulator)]
async fn a_dry_run_lists_what_is_run_with_every_limit() {
    let directory = migrations(&["001", "002", "003", "004", "005"]);
    let directory = directory.path();
    let mut done = vec![];
    for (limits, expected) in [
        (&["--steps", "2"][..], &["001", "002"][..]),
        (&["--steps", "1"], &["003"]),
        (&["--steps", "2", "--up-to", "004"], &["004"]),
        (&["--up-to", "005"], &["005"]),
        (&[], &[]),
    ] {
        let dry_run = run(directory, &[&["migrate", "--dry-run"], limits].concat());
        assert_eq!(listed(dry_run, "Would apply"), expected, "{limits:?}");
        assert_eq!(applied(directory), done, "{limits:?}");

        run(directory, &[&["migrate"], limits].concat()).success();
        done.extend(expected.iter().map(ToString::to_string));
        assert_eq!(applied(directory), done, "{limits:?}");
    }
}

#[switchy_async::test(no_simulator)]
async fn a_dry_run_lists_what_is_rolled_back() {
    let directory = migrations(&["001", "003", "004"]);
    let directory = directory.path();
    run(directory, &["migrate"]).success();
    let late = directory.join("migrations/002");
    fs::create_dir(&late).unwrap();
    fs::write(late.join("up.sql"), "CREATE TABLE t_002 (id INTEGER);").unwrap();
    fs::write(late.join("down.sql"), "DROP TABLE t_002;").unwrap();
    run(directory, &["migrate"]).success();

    // The last one that was run has the second ID
    let rollback = ["rollback", "--to", "003"];
    let dry_run = run(directory, &[&rollback[..], &["--dry-run"]].concat());
    assert_eq!(listed(dry_run, "Migrations to rollback"), ["002", "004"]);
    assert_eq!(applied(directory), ["001", "002", "003", "004"]);

    run(directory, &rollback).success();
    assert_eq!(applied(directory), ["001", "003"]);
}

#[switchy_async::test(no_simulator)]
async fn unknown_targets_are_errors_and_change_nothing() {
    let directory = migrations(&["001", "002"]);
    let directory = directory.path();
    for dry_run in [&["--dry-run"][..], &[]] {
        run(
            directory,
            &[&["migrate", "--up-to", "0011"], dry_run].concat(),
        )
        .failure();
        assert!(applied(directory).is_empty());
    }
    run(directory, &["migrate"]).success();
    for dry_run in [&["--dry-run"][..], &[]] {
        run(
            directory,
            &[&["rollback", "--to", "0011"], dry_run].concat(),
        )
        .failure();
        assert_eq!(applied(directory), ["001", "002"]);
    }
}
