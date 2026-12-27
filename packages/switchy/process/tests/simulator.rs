//! What only simulated processes do.
#![cfg(feature = "simulator")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use pretty_assertions::assert_eq;
use switchy_process::{Command, Stdio};
use switchy_pty::simulator::{
    self as kernel, Config, Faults, Personality, ProcessState, host, register_program,
};

fn run<T>(seed: u64, config: Config, scenario: impl FnOnce() -> T) -> T {
    let outcome = switchy_thread::simulator::run(seed, || {
        kernel::configure(config);
        kernel::install_default_programs();
        let value = scenario();
        kernel::kill_all();
        value
    });
    outcome
        .result
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

const fn config(personality: Personality, faults: Faults) -> Config {
    Config {
        personality,
        pid_reuse: 0.5,
        faults,
    }
}

const fn quiet() -> Faults {
    Faults {
        interrupted: 0.0,
        short: 0.0,
        spawn: 0.0,
        kill: 0.0,
        signal_delay: 0.0,
        read_error: 0.0,
        write_stall: 0.0,
        startup_query: 0.0,
    }
}

#[test]
fn inherited_output_is_kept_in_order() {
    run(1, config(Personality::Linux, quiet()), || {
        for word in ["one", "two"] {
            assert!(Command::new("echo").arg(word).status().unwrap().success());
        }
        assert_eq!(host::inherited_output(), b"one\ntwo\n");
    });
}

/// `std` leaves a child nobody waits for a zombie; its id stays taken.
#[test]
fn a_dropped_child_stays_a_zombie_except_on_windows() {
    for personality in [Personality::Linux, Personality::MacOs, Personality::Windows] {
        run(2, config(personality, quiet()), || {
            let mut child = Command::new("exit")
                .arg("3")
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let pid = child.id();
            // Its output ending is all there is to tell that it exited.
            let mut output = child.stdout.take().unwrap();
            std::io::copy(&mut output, &mut std::io::sink()).unwrap();
            drop(child);
            let left = kernel::snapshot()
                .processes
                .into_iter()
                .find(|process| process.pid == pid);
            if personality.is_windows() {
                assert_eq!(left, None);
            } else {
                assert!(matches!(left.unwrap().state, ProcessState::Zombie(_)));
            }
        });
    }
}

#[test]
fn a_spawn_can_fail() {
    let faults = Faults {
        spawn: 1.0,
        ..quiet()
    };
    run(3, config(Personality::Linux, faults), || {
        let error = Command::new("echo").output().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    });
}

/// A process killed from outside while its parent waits: the wait ends.
#[test]
fn an_outside_kill_ends_a_wait() {
    let faults = Faults {
        kill: 1.0,
        ..quiet()
    };
    run(4, config(Personality::Linux, faults), || {
        let status = Command::new("never-reads").status().unwrap();
        assert_eq!(status.code(), None);
    });
}

#[test]
fn a_child_starts_from_the_runs_environment() {
    run(5, config(Personality::Linux, quiet()), || {
        switchy_env::simulator::isolate([("ONLY".to_owned(), "this".to_owned())]);
        let seen = |name: &str| Command::new("printenv").arg(name).output().unwrap().stdout;
        assert_eq!(seen("ONLY"), b"this\n");
        assert_eq!(seen("HOME"), b"\n");
    });
}

/// Programs can be anything, and the same seed runs them the same way.
#[test]
fn runs_repeat() {
    let trace = |seed| {
        run(
            seed,
            config(
                Personality::Linux,
                Faults {
                    short: 0.5,
                    ..quiet()
                },
            ),
            || {
                register_program("noisy", |process| {
                    for line in 0..20 {
                        let _ = process.write_fd(1 + line % 2, format!("{line}\n").as_bytes());
                    }
                    0
                });
                let children: Vec<_> = (0..3)
                    .map(|_| {
                        Command::new("noisy")
                            .stdout(Stdio::piped())
                            .spawn()
                            .unwrap()
                    })
                    .collect();
                for child in children {
                    child.wait_with_output().unwrap();
                }
                host::inherited_output()
            },
        )
    };
    let traces: Vec<_> = (0..8).map(|seed| (trace(seed), trace(seed))).collect();
    for (first, second) in &traces {
        assert_eq!(first, second);
    }
    assert!(
        traces.iter().any(|(trace, _)| *trace != traces[0].0),
        "the schedule decides the order of three processes' output"
    );
}

/// A program that dies closes its ends of its children's pipes, whatever still has their handles.
#[test]
fn closing_pipes_ends_what_children_read_and_breaks_what_they_write() {
    for personality in [Personality::Linux, Personality::MacOs, Personality::Windows] {
        for seed in 0..5 {
            run(seed, config(personality, quiet()), || {
                register_program("reads", |process| {
                    let mut read = [0; 8];
                    while process.read(&mut read).is_ok_and(|read| read > 0) {}
                    3
                });
                register_program("writes", |process| {
                    while process.write(b"more").is_ok() {}
                    4
                });
                // Its child holds the pipe its own output goes to, after it is gone.
                register_program("shares", |process| {
                    process.spawn(&["writes"], false).unwrap();
                    5
                });
                let piped = |program: &str| {
                    Command::new(program)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap()
                };
                let (mut reads, mut writes) = (piped("reads"), piped("writes"));
                let mut shares = piped("shares");
                assert_eq!(shares.wait().unwrap().code(), Some(5));
                assert!(reads.try_wait().unwrap().is_none());
                kernel::close_pipes();
                assert_eq!(reads.wait().unwrap().code(), Some(3));
                assert_eq!(writes.wait().unwrap().code(), Some(4));
                // The handles that are left close nothing of the pipes made since.
                let mut later = piped("reads");
                drop((reads, writes, shares));
                assert!(later.try_wait().unwrap().is_none());
                drop(later.stdin.take());
                assert_eq!(later.wait().unwrap().code(), Some(3));
            });
        }
    }
}
