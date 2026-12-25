//! Child processes behave the same on every backend: the operating system's on the native and
//! Tokio runtimes, and the run's in simulation, under every personality.
#![cfg(all(
    feature = "process",
    feature = "time",
    any(
        feature = "thread-simulator",
        all(not(feature = "simulator"), any(feature = "tokio", feature = "native"))
    )
))]

use std::{io::ErrorKind, time::Duration};

use switchy_async::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    process::{Command, Stdio},
    time::{sleep, timeout},
};

/// More than any pipe holds (simulated ones hold less).
const FLOOD: usize = if cfg!(feature = "simulator") {
    50_000
} else {
    300_000
};
/// Longer than anything here takes.
const LONG: Duration = Duration::from_secs(20);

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

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

/// Run `scenario` on the backend's runtime; in simulation under every personality, several
/// schedules and with faults that change nothing a program may notice.
fn everywhere<F: Future<Output = ()>>(scenario: impl Fn() -> F) {
    #[cfg(not(feature = "simulator"))]
    switchy_async::Builder::new()
        .enable_all()
        .build()
        .unwrap()
        .block_on(scenario());
    #[cfg(feature = "simulator")]
    for personality in [
        switchy_pty::simulator::Personality::Linux,
        switchy_pty::simulator::Personality::MacOs,
        switchy_pty::simulator::Personality::Windows,
    ] {
        for seed in 0..12_u32 {
            let outcome = switchy_thread::simulator::run(u64::from(seed), || {
                use switchy_pty::simulator::{Config, Faults, configure};
                // The scenarios' timeouts are finer than the clocks some seeds draw.
                switchy_time::simulator::set_step_multiplier(1);
                let faulty = f64::from(seed % 3) * 0.3;
                configure(Config {
                    personality,
                    pid_reuse: 0.5,
                    faults: Faults {
                        short: faulty,
                        signal_delay: faulty,
                        ..Faults::default()
                    },
                });
                switchy_pty::simulator::install_default_programs();
                let runtime = switchy_async::simulator::runtime::Runtime::new();
                runtime.block_on(scenario());
                switchy_pty::simulator::kill_all();
                runtime.wait().unwrap();
            });
            if let Err(panic) = outcome.result {
                eprintln!("{personality:?}, seed {seed}");
                std::panic::resume_unwind(panic);
            }
        }
    }
}

#[test]
fn output_and_errors_are_captured_with_the_exit_code() {
    everywhere(|| async {
        let output = command(
            "echo one; echo two >&2",
            "echo one&echo two>&2",
            &["out-err", "one", "two"],
        )
        .output()
        .await
        .unwrap();
        assert_eq!(text(&output.stdout), "one\n");
        assert_eq!(text(&output.stderr), "two\n");
        assert!(output.status.success());
        let failed = command("exit 7", "exit 7", &["exit", "7"])
            .stdout(Stdio::null())
            .status()
            .await
            .unwrap();
        assert_eq!(failed.code(), Some(7));
    });
}

#[test]
fn a_program_that_does_not_exist_is_not_found() {
    everywhere(|| async {
        let error = Command::new("switchy-no-such-program").spawn().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
    });
}

#[test]
fn a_conversation_over_pipes_ends_when_the_input_closes() {
    everywhere(|| async {
        let mut child = copying()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        // More than both pipes hold, so writing needs the reading.
        let line = "x".repeat(99) + "\n";
        let lines = FLOOD / line.len();
        let writing = async move {
            for _ in 0..lines {
                stdin.write_all(line.as_bytes()).await.unwrap();
            }
            drop(stdin);
        };
        let mut copied = Vec::new();
        let ((), read) = switchy_async::join!(writing, stdout.read_to_end(&mut copied));
        read.unwrap();
        assert_eq!(text(&copied).len(), FLOOD);
        assert!(child.wait().await.unwrap().success());
    });
}

#[test]
fn output_larger_than_a_pipe_is_read_while_waiting() {
    everywhere(|| async {
        let total = FLOOD.to_string();
        let output = command(
            &format!("head -c {total} /dev/zero | tr '\\0' a"),
            &format!("for /L %i in (1,1,{}) do @echo aaaaaaaa", FLOOD / 10),
            &["flood", &total, "4096"],
        )
        .output()
        .await
        .unwrap();
        assert_eq!(output.stdout.len(), FLOOD);
    });
}

/// Waiting for one child leaves the runtime free, and giving up on a wait loses nothing.
#[test]
fn a_wait_can_be_abandoned_and_made_again() {
    everywhere(|| async {
        let mut child = long_running().spawn().unwrap();
        let id = child.id();
        assert!(id.is_some());
        assert!(
            timeout(Duration::from_millis(50), child.wait())
                .await
                .is_err()
        );
        assert_eq!(child.id(), id);
        assert!(child.try_wait().unwrap().is_none());
        child.start_kill().unwrap();
        let status = timeout(LONG, child.wait()).await.unwrap().unwrap();
        assert!(!status.success());
        // Waited for: the status stays known, and the id is no longer the child's.
        assert_eq!(child.id(), None);
        assert_eq!(child.try_wait().unwrap(), Some(status));
        assert_eq!(child.wait().await.unwrap(), status);
        // Killing it again is not an error, as with Tokio and `std`.
        child.start_kill().unwrap();
    });
}

#[test]
fn killing_ends_a_child_and_waits_for_it() {
    everywhere(|| async {
        let mut child = long_running().spawn().unwrap();
        timeout(LONG, child.kill()).await.unwrap().unwrap();
        assert!(!child.try_wait().unwrap().unwrap().success());
    });
}

/// The child holds the pipe open, so its end shows that the child was ended.
#[test]
fn a_child_is_killed_when_dropped_only_if_asked() {
    everywhere(|| async {
        let mut child = long_running()
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        drop(child);
        let mut rest = Vec::new();
        // Windows' `cmd` leaves `ping` with the pipe.
        if cfg!(feature = "simulator") || !cfg!(windows) {
            timeout(LONG, stdout.read_to_end(&mut rest))
                .await
                .unwrap()
                .unwrap();
        }

        let mut child = command(
            "sleep 0.2; echo done",
            "ping -n 2 127.0.0.1 > nul & echo done",
            &["delayed-echo", "200", "done"],
        )
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        drop(child);
        let mut said = Vec::new();
        timeout(LONG, stdout.read_to_end(&mut said))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(text(&said), "done\n");
    });
}

#[test]
fn one_childs_output_is_anothers_input() {
    everywhere(|| async {
        let mut first = command("echo across", "echo across", &["echo", "across"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input: Stdio = first.stdout.take().unwrap().try_into().unwrap();
        let second = copying().stdin(input).output().await.unwrap();
        assert_eq!(text(&second.stdout), "across\n");
        assert!(first.wait().await.unwrap().success());
    });
}

/// Children and other tasks make progress together.
#[test]
fn children_run_while_tasks_do() {
    everywhere(|| async {
        let running: Vec<_> = (1..=4_u64)
            .map(|index| {
                switchy_async::task::spawn(async move {
                    let word = index.to_string();
                    sleep(Duration::from_millis(5 * (5 - index))).await;
                    let output = command(
                        &format!("echo {word}"),
                        &format!("echo {word}"),
                        &["echo", &word],
                    )
                    .output()
                    .await
                    .unwrap();
                    text(&output.stdout)
                })
            })
            .collect();
        for (index, task) in (1..).zip(running) {
            assert_eq!(task.await.unwrap(), format!("{index}\n"));
        }
    });
}

/// A fault nobody asked for still ends the wait, though nothing else happens in the run.
#[cfg(feature = "thread-simulator")]
#[test]
fn an_outside_kill_ends_a_wait() {
    let outcome = switchy_thread::simulator::run(1, || {
        use switchy_pty::simulator::{Config, Faults, Personality, configure};
        configure(Config {
            personality: Personality::Linux,
            pid_reuse: 0.0,
            faults: Faults {
                kill: 1.0,
                ..Faults::default()
            },
        });
        switchy_pty::simulator::install_default_programs();
        let runtime = switchy_async::simulator::runtime::Runtime::new();
        let status = runtime.block_on(async { Command::new("never-reads").status().await });
        runtime.wait().unwrap();
        status.unwrap().code()
    });
    assert_eq!(outcome.result.unwrap(), None);
}
