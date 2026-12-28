//! Simulated processes must behave as real ones do. Each scenario runs on the operating
//! system's processes, and (`--features simulator`) on simulated ones under every personality.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::io::{ErrorKind, Read as _, Write as _};

use pretty_assertions::assert_eq;
use switchy_process::{Command, Stdio};

/// More than any pipe holds (simulated ones hold less).
const FLOOD: usize = if cfg!(feature = "simulator") {
    50_000
} else {
    300_000
};

/// A command for each world: a Unix shell's, a Windows `cmd`'s, a simulated program.
fn command(unix: &str, windows: &str, simulated: &[&str]) -> Command {
    let argv: &[&str] = if cfg!(feature = "simulator") {
        simulated
    } else if cfg!(windows) {
        &["cmd", "/C", windows]
    } else {
        &["/bin/sh", "-c", unix]
    };
    let mut command = Command::new(argv[0]);
    command.args(&argv[1..]);
    command
}

fn long_running() -> Command {
    command(
        "exec sleep 30",
        "ping -n 31 127.0.0.1 > nul",
        &["sleep", "30000"],
    )
}

fn copying() -> Command {
    command("exec cat", "findstr x*", &["cat"])
}

/// Whether processes here behave as on Windows.
#[cfg(feature = "simulator")]
fn windows() -> bool {
    switchy_pty::simulator::personality().is_windows()
}

/// Whether processes here behave as on Windows.
#[cfg(not(feature = "simulator"))]
const fn windows() -> bool {
    cfg!(windows)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

/// Run `scenario` natively, or in simulation under every personality and several schedules.
fn everywhere(scenario: fn()) {
    #[cfg(not(feature = "simulator"))]
    scenario();
    #[cfg(feature = "simulator")]
    for personality in [
        switchy_pty::simulator::Personality::Linux,
        switchy_pty::simulator::Personality::MacOs,
        switchy_pty::simulator::Personality::Windows,
    ] {
        for (seed, short) in (0..12).zip([0.0, 0.3].into_iter().cycle()) {
            let outcome = switchy_thread::simulator::run(seed, move || {
                use switchy_pty::simulator::{Config, Faults, configure};
                configure(Config {
                    personality,
                    pid_reuse: 0.5,
                    faults: Faults {
                        short,
                        ..Faults::default()
                    },
                });
                switchy_pty::simulator::install_default_programs();
                scenario();
                switchy_pty::simulator::kill_all();
            });
            if let Err(panic) = outcome.result {
                eprintln!("{personality:?}, seed {seed}");
                std::panic::resume_unwind(panic);
            }
        }
    }
}

#[test]
fn output_is_captured_with_the_exit_code() {
    everywhere(|| {
        let output = command("echo hello", "echo hello", &["echo", "hello"])
            .output()
            .unwrap();
        assert_eq!(text(&output.stdout), "hello\n");
        assert_eq!(text(&output.stderr), "");
        assert!(output.status.success());
        assert_eq!(output.status.code(), Some(0));
    });
}

#[test]
fn output_and_errors_are_separate() {
    everywhere(|| {
        let output = command(
            "echo one; echo two >&2",
            "echo one&echo two>&2",
            &["out-err", "one", "two"],
        )
        .output()
        .unwrap();
        assert_eq!(text(&output.stdout), "one\n");
        assert_eq!(text(&output.stderr), "two\n");
    });
}

#[test]
fn a_failure_is_its_exit_code() {
    everywhere(|| {
        let status = command("exit 7", "exit 7", &["exit", "7"])
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success());
        assert_eq!(status.code(), Some(7));
    });
}

#[test]
fn a_program_that_does_not_exist_is_not_found() {
    everywhere(|| {
        let error = Command::new("switchy-no-such-program").spawn().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
    });
}

#[test]
fn input_reaches_the_child_and_closing_it_ends_it() {
    everywhere(|| {
        let mut child = copying()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"some text\n")
            .unwrap();
        let mut copied = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut copied)
            .unwrap();
        assert_eq!(copied.replace("\r\n", "\n"), "some text\n");
        assert!(child.wait().unwrap().success());
    });
}

/// A command whose input is not configured has none when its output is captured, so it does
/// not wait for the parent's.
#[test]
fn captured_commands_have_no_input() {
    everywhere(|| {
        let output = copying().output().unwrap();
        assert_eq!(text(&output.stdout), "");
    });
}

#[test]
fn output_larger_than_a_pipe_is_read_while_waiting() {
    everywhere(|| {
        let total = FLOOD.to_string();
        let output = command(
            &format!("head -c {total} /dev/zero | tr '\\0' a"),
            &format!("for /L %i in (1,1,{}) do @echo aaaaaaaa", FLOOD / 10),
            &["flood", &total, "4096"],
        )
        .output()
        .unwrap();
        assert_eq!(output.stdout.len(), FLOOD);
    });
}

#[test]
fn killing_ends_a_child_as_the_system_reports_it() {
    everywhere(|| {
        let mut child = long_running().spawn().unwrap();
        assert_eq!(child.try_wait().unwrap(), None);
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success());
        if windows() {
            assert_eq!(status.code(), Some(1));
        } else {
            assert_eq!(status.code(), None);
            #[cfg(any(feature = "simulator", unix))]
            {
                use switchy_process::unix::ExitStatusExt as _;
                assert_eq!(status.signal(), Some(9));
            }
        }
        // Its status stays known, and killing it again is not an error.
        assert_eq!(child.try_wait().unwrap(), Some(status));
        assert_eq!(child.wait().unwrap(), status);
        child.kill().unwrap();
    });
}

#[test]
fn the_environment_is_what_the_command_says() {
    everywhere(|| {
        let printing = |name: &str| {
            command(
                &format!("echo ${name}"),
                &format!("if defined {name} (echo %{name}%) else (echo.)"),
                &["printenv", name],
            )
        };
        let output = printing("SWITCHY_A")
            .env("SWITCHY_A", "1")
            .output()
            .unwrap();
        assert_eq!(text(&output.stdout), "1\n");
        let output = printing("SWITCHY_A")
            .envs([("SWITCHY_A", "1"), ("SWITCHY_B", "2")])
            .env_remove("SWITCHY_A")
            .output()
            .unwrap();
        assert_eq!(text(&output.stdout), "\n");
        if !cfg!(windows) {
            let output = printing("SWITCHY_A")
                .env("SWITCHY_A", "1")
                .env_clear()
                .output()
                .unwrap();
            assert_eq!(text(&output.stdout), "\n");
        }
    });
}

#[test]
fn a_command_describes_itself() {
    everywhere(|| {
        let mut command = Command::new("program");
        command
            .args(["a", "b"])
            .env("Z", "1")
            .env("A", "2")
            .env_remove("M")
            .current_dir("/tmp");
        assert_eq!(command.get_program(), "program");
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["a", "b"]);
        let set: Vec<_> = command
            .get_envs()
            .map(|(key, value)| (key.to_str().unwrap(), value.map(|v| v.to_str().unwrap())))
            .collect();
        assert_eq!(set, [("A", Some("2")), ("M", None), ("Z", Some("1"))]);
        assert_eq!(command.get_current_dir().unwrap().to_str(), Some("/tmp"));
    });
}

#[test]
fn the_working_directory_is_what_the_command_says() {
    everywhere(|| {
        let directory = if windows() && !cfg!(feature = "simulator") {
            "C:\\"
        } else {
            "/"
        };
        let output = command("pwd", "cd", &["pwd"])
            .current_dir(directory)
            .output()
            .unwrap();
        assert_eq!(text(&output.stdout).trim_end(), directory);
    });
}

#[test]
fn one_childs_output_is_anothers_input() {
    everywhere(|| {
        let mut first = command("echo across", "echo across", &["echo", "across"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let second = copying()
            .stdin(first.stdout.take().unwrap())
            .output()
            .unwrap();
        assert_eq!(text(&second.stdout), "across\n");
        assert!(first.wait().unwrap().success());
    });
}

#[test]
fn writing_to_a_child_that_ended_is_a_broken_pipe() {
    everywhere(|| {
        let mut child = command("exit 0", "exit 0", &["exit", "0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        child.wait().unwrap();
        let error = stdin.write_all(b"late").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::BrokenPipe);
    });
}

/// Only Unix has process groups to signal.
#[cfg(any(feature = "simulator", unix))]
#[test]
fn a_process_group_of_its_own_can_be_signalled() {
    everywhere(|| {
        use switchy_process::unix::{CommandExt as _, ExitStatusExt as _};
        if windows() {
            return;
        }
        let mut child = long_running().process_group(0).spawn().unwrap();
        switchy_pty::signal_group(child.id(), switchy_pty::Signal::Terminate).unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(15));
    });
}

/// Only a Unix process is told its name apart from the program that runs.
#[cfg(any(feature = "simulator", unix))]
#[test]
fn a_child_can_be_told_another_name() {
    everywhere(|| {
        use switchy_process::unix::CommandExt as _;
        #[cfg(feature = "simulator")]
        switchy_pty::simulator::register_program("name", |process| {
            let name = format!("{}\n", process.args()[0]);
            i32::from(process.write(name.as_bytes()).is_err())
        });
        let output = command("echo $0", "", &["name"])
            .arg0("another")
            .output()
            .unwrap();
        assert_eq!(text(&output.stdout), "another\n");
    });
}

/// As starting a daemon keeps what it says about failing to start.
#[test]
fn a_childs_output_can_go_to_a_file() {
    everywhere(|| {
        let directory = switchy_fs::tempdir().unwrap();
        let path = directory.path().join("said");
        let file = switchy_fs::sync::File::create(&path).unwrap();
        let status = command("echo kept", "echo kept", &["echo", "kept"])
            .stdout(Stdio::from(file))
            .status()
            .unwrap();
        assert!(status.success());
        let said = switchy_fs::sync::read(&path).unwrap();
        assert_eq!(text(&said).trim_end(), "kept");
    });
}
