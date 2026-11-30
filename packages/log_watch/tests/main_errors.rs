//! What the `moosicbox-log-watch` binary prints, and how it exits, when it fails.

#![cfg(all(feature = "cli", feature = "tui"))]

use std::path::{Path, PathBuf};
use std::process::Command;

/// A fresh, empty directory owned by one test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("log-watch-main-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs the binary against `state_file` and returns its exit code and stderr.
fn run(scratch: &Path, state_file: &Path, args: &[&str]) -> (Option<i32>, String) {
    run_with(scratch, state_file, args, &[])
}

/// Runs the binary against `state_file` with `vars` set and returns its exit code and stderr.
fn run_with(
    scratch: &Path,
    state_file: &Path,
    args: &[&str],
    vars: &[(&str, &str)],
) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_moosicbox-log-watch"))
        .arg("--log-dir")
        .arg(scratch)
        .arg("--state-file")
        .arg(state_file)
        .args(args)
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .env_remove("MOOSICBOX_LOG_WATCH_TITLE")
        .env_remove("MOOSICBOX_LOG_FILE_PREFIX")
        .env_remove("MOOSICBOX_LOG_WATCH_LINES")
        .env_remove("MOOSICBOX_LOG_WATCH_SINCE")
        .env_remove("MOOSICBOX_LOG_WATCH_PROFILE")
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    assert!(output.stdout.is_empty(), "{output:?}");
    (
        output.status.code(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn a_message_alone_is_reported_on_one_line() {
    let scratch = Scratch::new("alone");
    let state = scratch.0.join("state.json");
    assert_eq!(
        run(&scratch.0, &state, &["--profile", "bad name"]),
        (
            Some(1),
            "Error: --profile may contain only ASCII letters, numbers, '-', and '_'\n".to_string()
        )
    );
}

#[test]
fn a_cause_is_reported_beneath_its_message() {
    let scratch = Scratch::new("caused");
    let state = scratch.0.join("state.json");
    assert_eq!(
        run(&scratch.0, &state, &["--since", "99999999999999999999s"]),
        (
            Some(1),
            "Error: invalid --since value '99999999999999999999s'\n\nCaused by:\n    number too large to fit in target type\n"
                .to_string()
        )
    );

    std::fs::write(&state, "not json").unwrap();
    assert_eq!(
        run(&scratch.0, &state, &[]),
        (
            Some(1),
            format!(
                "Error: failed parsing watch state file {}\n\nCaused by:\n    expected ident at line 1 column 2\n",
                state.display()
            )
        )
    );
}

#[test]
fn an_io_error_without_context_is_reported_as_itself() {
    let scratch = Scratch::new("io");
    let file = scratch.0.join("file");
    std::fs::write(&file, b"").unwrap();
    let state = file.join("state.json");
    let error = std::fs::metadata(&state).unwrap_err();
    assert_eq!(
        run(&scratch.0, &state, &[]),
        (Some(1), format!("Error: {error}\n"))
    );
}

#[test]
fn a_backtrace_follows_the_report_when_the_environment_enables_one() {
    let scratch = Scratch::new("backtrace");
    let state = scratch.0.join("state.json");
    let cases = [
        (
            "bad name",
            "Error: --profile may contain only ASCII letters, numbers, '-', and '_'".to_string(),
            vec!["--profile", "bad name"],
        ),
        (
            "caused",
            "Error: invalid --since value '99999999999999999999s'\n\nCaused by:\n    number too large to fit in target type"
                .to_string(),
            vec!["--since", "99999999999999999999s"],
        ),
    ];
    for (name, report, args) in &cases {
        for vars in [
            &[("RUST_BACKTRACE", "1")][..],
            &[("RUST_BACKTRACE", "full")],
            &[("RUST_LIB_BACKTRACE", "1")],
            &[("RUST_BACKTRACE", "0"), ("RUST_LIB_BACKTRACE", "1")],
        ] {
            let (code, stderr) = run_with(&scratch.0, &state, args, vars);
            assert_eq!(code, Some(1), "{name} {vars:?}");
            let backtrace = stderr
                .strip_prefix(&format!("{report}\n\nStack backtrace:\n"))
                .unwrap_or_else(|| panic!("{name} {vars:?}: {stderr}"));
            assert!(backtrace.contains("0: "), "{name} {vars:?}: {stderr}");
            assert!(
                backtrace.ends_with('\n') && !backtrace.ends_with("\n\n"),
                "{name} {vars:?}: {stderr:?}"
            );
        }
        for vars in [
            &[][..],
            &[("RUST_BACKTRACE", "0")],
            &[("RUST_BACKTRACE", "1"), ("RUST_LIB_BACKTRACE", "0")],
        ] {
            assert_eq!(
                run_with(&scratch.0, &state, args, vars),
                (Some(1), format!("{report}\n")),
                "{name} {vars:?}"
            );
        }
    }
}
