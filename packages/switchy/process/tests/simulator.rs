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

/// Real programs, each with threads, a runtime's worth of state and an environment of its own,
/// beside each other.
#[test]
fn whole_programs_share_nothing_and_end_with_their_threads() {
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Mine(Mutex<Vec<String>>);

    fn main_of_a_program(seen: &Arc<Mutex<Vec<String>>>) -> i32 {
        let args: Vec<_> = switchy_env::args_os()
            .map(|arg| arg.into_string().unwrap())
            .collect();
        let name = switchy_env::var("NAME").unwrap();
        let mine = || switchy_simulation::process::state::<Mine>();
        // Its threads are in it, too.
        let thread = switchy_thread::thread::spawn({
            let name = name.clone();
            move || mine().0.lock().unwrap().push(name)
        });
        thread.join().unwrap();
        assert_eq!(*mine().0.lock().unwrap(), [name.as_str()]);
        seen.lock()
            .unwrap()
            .push(format!("{name} {} {}", args[1], switchy_process::id()));
        if args[1] == "serve" {
            // What is left of it ends with it.
            switchy_thread::thread::spawn(|| {
                loop {
                    switchy_thread::thread::sleep(std::time::Duration::from_secs(1));
                }
            });
            loop {
                switchy_thread::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        7
    }

    for personality in [Personality::Linux, Personality::MacOs, Personality::Windows] {
        for seed in 0..5 {
            run(seed, config(personality, quiet()), || {
                let seen = Arc::new(Mutex::new(Vec::new()));
                let of_programs = Arc::clone(&seen);
                register_program("whole", move |process| {
                    let seen = Arc::clone(&of_programs);
                    switchy_process::simulator::run_program(process, move || {
                        main_of_a_program(&seen)
                    })
                });
                let start = |name: &str, what: &str| {
                    Command::new("whole")
                        .arg(what)
                        .env("NAME", name)
                        .spawn()
                        .unwrap()
                };
                let mut server = start("one", "serve");
                let mut other = start("two", "ask");
                assert_eq!(other.wait().unwrap().code(), Some(7));
                while seen.lock().unwrap().len() < 2 {
                    switchy_thread::thread::sleep(std::time::Duration::from_millis(1));
                }
                assert!(server.try_wait().unwrap().is_none());
                let ids = [server.id(), other.id()];
                server.kill().unwrap();
                assert_ne!(server.wait().unwrap().code(), Some(7));
                let mut seen = std::mem::take(&mut *seen.lock().unwrap());
                seen.sort();
                let expected = [
                    format!("one serve {}", ids[0]),
                    format!("two ask {}", ids[1]),
                ];
                assert_eq!(seen, expected);
                // Nothing of either is left.
                let threads = switchy_thread::simulator::scheduler().snapshot().threads;
                let left = threads.iter().filter(|thread| {
                    thread.name.contains("main") && thread.name.starts_with("proc-")
                });
                assert!(
                    left.clone()
                        .all(|t| t.state == switchy_thread::simulator::ThreadState::Finished),
                    "{:?}",
                    left.collect::<Vec<_>>()
                );
                assert!(switchy_simulation::process::current().is_none());
            });
        }
    }
}

/// As on every system: a child starts where its parent is, unless told otherwise.
#[test]
fn a_whole_program_has_the_directory_it_was_started_in() {
    fn main_of_a_program() -> i32 {
        let here = switchy_env::current_dir().unwrap();
        // Its threads are where it is.
        let there = switchy_thread::thread::spawn(|| switchy_env::current_dir().unwrap());
        assert_eq!(there.join().unwrap(), here);
        switchy_process::println!("{}", here.display());
        match switchy_env::args_os().nth(1) {
            Some(depth) if depth == "parent" => {
                let mut child = Command::new("where");
                assert!(child.arg("child").status().unwrap().success());
                let mut child = Command::new("where");
                child.arg("child").current_dir("/work/elsewhere");
                assert!(child.status().unwrap().success());
            }
            _ => {}
        }
        0
    }

    for personality in [Personality::Linux, Personality::MacOs, Personality::Windows] {
        run(1, config(personality, quiet()), || {
            register_program("where", |process| {
                switchy_process::simulator::run_program(process, main_of_a_program)
            });
            let mut parent = Command::new("where");
            parent.arg("parent").current_dir("/work/here");
            let output = parent.output().unwrap();
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                "/work/here\n/work/here\n/work/elsewhere\n"
            );
        });
    }
}

/// Its standard streams are its own, and its exit ends it wherever it is called.
#[test]
fn a_whole_program_reads_prints_and_exits() {
    use std::io::{BufRead as _, Read as _, Write as _};

    fn main_of_a_program() -> i32 {
        use switchy_process::IsTerminal as _;

        assert!(!switchy_process::stdin().is_terminal());
        assert!(!switchy_process::stdout().is_terminal());
        // Lines, each by a reader of its own, and the rest.
        let mut line = String::new();
        switchy_process::stdin().read_line(&mut line).unwrap();
        assert_eq!(line, "first\n");
        let second = switchy_process::stdin().lock().lines().next();
        assert_eq!(second.unwrap().unwrap(), "second");
        line.clear();
        switchy_process::stdin().read_to_string(&mut line).unwrap();
        switchy_process::println!("heard {line}");
        switchy_process::eprint!("{}", "and complained");
        let child = Command::new("echo").arg("as its child").status();
        assert!(child.unwrap().success());
        switchy_thread::thread::spawn(|| switchy_process::exit(3));
        loop {
            switchy_thread::thread::sleep(std::time::Duration::from_secs(1));
        }
    }

    for personality in [Personality::Linux, Personality::MacOs, Personality::Windows] {
        for seed in 0..5 {
            run(seed, config(personality, quiet()), || {
                register_program("whole", |process| {
                    switchy_process::simulator::run_program(process, main_of_a_program)
                });
                let mut child = Command::new("whole")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin.write_all(b"first\nsecond\nthis").unwrap();
                drop(stdin);
                let output = child.wait_with_output().unwrap();
                assert_eq!(output.status.code(), Some(3));
                assert_eq!(output.stdout, b"heard this\nas its child\n");
                assert_eq!(output.stderr, b"and complained");
            });
        }
    }
}

/// The system closes what a process had open as it ends, whatever still refers to it.
#[test]
fn a_killed_program_leaves_no_file_locked() {
    fn main_of_a_program() -> i32 {
        let file = switchy_fs::sync::OpenOptions::new()
            .create(true)
            .write(true)
            .open("/lock")
            .unwrap();
        if file.try_lock().is_err() {
            return 7;
        }
        // Never dropped, as a value whose references go round in a circle.
        std::mem::forget(file);
        if switchy_env::args_os()
            .nth(1)
            .is_some_and(|what| what == "stay")
        {
            loop {
                switchy_thread::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        0
    }

    run(1, config(Personality::Linux, quiet()), || {
        register_program("locker", |process| process.run_program(main_of_a_program));
        for _ in 0..3 {
            let mut held = Command::new("locker").arg("stay").spawn().unwrap();
            switchy_thread::thread::sleep(std::time::Duration::from_millis(100));
            let refused = Command::new("locker").status().unwrap();
            assert_eq!(refused.code(), Some(7));
            held.kill().unwrap();
            held.wait().unwrap();
            assert!(Command::new("locker").status().unwrap().success());
        }
    });
}

/// The terminals of a program that ends hang up, whatever still refers to them, and what runs in
/// them is told.
#[test]
fn what_runs_in_the_terminals_of_a_killed_program_ends() {
    fn main_of_a_program() -> i32 {
        let pair = switchy_pty::PtyPair::open(switchy_pty::PtySize::new(80, 24)).unwrap();
        let child = pair
            .slave
            .spawn(&switchy_pty::SpawnCommand::new("cat"))
            .unwrap();
        let writer = pair.master.take_writer().unwrap();
        let reader = pair.master.try_clone_reader().unwrap();
        std::mem::forget((pair.master, writer, reader, child));
        loop {
            switchy_thread::thread::sleep(std::time::Duration::from_secs(1));
        }
    }

    for personality in [Personality::Linux, Personality::MacOs] {
        run(1, config(personality, quiet()), || {
            register_program("multiplexer", |process| {
                process.run_program(main_of_a_program)
            });
            let mut program = Command::new("multiplexer").spawn().unwrap();
            switchy_thread::thread::sleep(std::time::Duration::from_millis(100));
            let running = || {
                kernel::snapshot()
                    .processes
                    .iter()
                    .filter(|process| process.state == ProcessState::Running)
                    .count()
            };
            assert_eq!(running(), 2);
            program.kill().unwrap();
            program.wait().unwrap();
            switchy_thread::thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(running(), 0);
        });
    }
}

/// The threads of a killed program unwind to their end, though a destructor on the way uses the
/// standard streams: one that waited there would keep all it has until the simulator's own end.
#[test]
fn a_killed_program_whose_destructors_print_gives_back_what_it_has() {
    use std::io::{Read as _, Write as _};
    use std::sync::{Arc, Mutex, Weak};

    /// What the killed program had.
    static HELD: Mutex<Vec<Weak<()>>> = Mutex::new(Vec::new());

    struct SaysGoodbye;

    impl Drop for SaysGoodbye {
        fn drop(&mut self) {
            switchy_process::eprintln!("goodbye");
            switchy_process::stdout().write_all(b"goodbye").unwrap();
            let read = switchy_process::stdin().read(&mut [0; 8]).unwrap();
            assert_eq!(read, 0);
        }
    }

    fn main_of_a_program() -> i32 {
        let held = Arc::new(());
        HELD.lock().unwrap().push(Arc::downgrade(&held));
        let _goodbye = SaysGoodbye;
        loop {
            switchy_thread::thread::sleep(std::time::Duration::from_secs(1));
        }
    }

    run(1, config(Personality::Linux, quiet()), || {
        register_program("polite", |process| {
            switchy_process::simulator::run_program(process, main_of_a_program)
        });
        let mut child = Command::new("polite")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        switchy_thread::thread::sleep(std::time::Duration::from_millis(100));
        child.kill().unwrap();
        // Killed, it says nothing.
        assert_eq!(child.wait_with_output().unwrap().stdout, b"");
    });
    let held = std::mem::take(&mut *HELD.lock().unwrap());
    assert_eq!(held.len(), 1);
    assert!(held[0].upgrade().is_none(), "its main thread never ended");
}

/// A program that takes its terminal over reads it raw, and waits for more than input.
#[test]
fn a_whole_program_takes_over_its_terminal() {
    use std::io::{Read as _, Write as _};
    use std::time::Duration;
    use switchy_pty::simulator::host::{Terminal, TerminalInput};
    use switchy_pty::{PtyPair, PtySize, SpawnCommand};

    fn main_of_a_program() -> i32 {
        let mut terminal = Terminal::open().unwrap();
        assert_eq!(terminal.size().unwrap(), PtySize::new(80, 24));
        terminal.set_raw(true).unwrap();
        let mut buffer = [0; 64];
        assert_eq!(
            terminal.wait(&mut buffer, Some(Duration::from_secs(1))),
            TerminalInput::TimedOut
        );
        let waker = terminal.waker();
        switchy_thread::thread::spawn(move || {
            switchy_thread::thread::sleep(Duration::from_secs(1));
            waker.wake();
        });
        assert_eq!(terminal.wait(&mut buffer, None), TerminalInput::Woken);
        terminal.write(b"ready").unwrap();
        // Not a signal, and not echoed.
        assert_eq!(terminal.wait(&mut buffer, None), TerminalInput::Read(1));
        assert_eq!(buffer[0], 3);
        terminal.write(b"resize").unwrap();
        assert_eq!(terminal.wait(&mut buffer, None), TerminalInput::Resized);
        assert_eq!(terminal.size().unwrap(), PtySize::new(100, 30));
        terminal.write(b"done").unwrap();
        9
    }

    for personality in [Personality::Linux, Personality::MacOs] {
        for seed in 0..5 {
            run(seed, config(personality, quiet()), || {
                assert!(Terminal::open().is_err());
                register_program("whole", |process| {
                    switchy_process::simulator::run_program(process, main_of_a_program)
                });
                let PtyPair { master, slave } = PtyPair::open(PtySize::new(80, 24)).unwrap();
                let mut child = slave.spawn(&SpawnCommand::new("whole")).unwrap();
                drop(slave);
                let mut reader = master.try_clone_reader().unwrap();
                let mut writer = master.take_writer().unwrap();
                let mut expect = |expected: &str| {
                    let mut read = vec![0; expected.len()];
                    reader.read_exact(&mut read).unwrap();
                    assert_eq!(String::from_utf8(read).unwrap(), expected);
                };
                expect("ready");
                writer.write_all(&[3]).unwrap();
                expect("resize");
                master.resize(PtySize::new(100, 30)).unwrap();
                expect("done");
                assert_eq!(child.wait().unwrap().exit_code(), 9);
            });
        }
    }
}

/// A program that asks for a secret has the terminal not show it, and nothing else change: the
/// line is still edited, and read once it is whole.
#[test]
fn a_whole_program_hides_what_is_typed() {
    use std::io::{BufRead as _, Read as _, Write as _};
    use switchy_pty::simulator::host::Terminal;
    use switchy_pty::{PtyPair, PtySize, SpawnCommand};

    fn main_of_a_program() -> i32 {
        let terminal = Terminal::open().unwrap();
        let ask = |label: &[u8]| {
            terminal.write(label).unwrap();
            let mut line = String::new();
            switchy_process::stdin()
                .lock()
                .read_line(&mut line)
                .unwrap();
            line
        };
        assert!(terminal.set_echo(false).unwrap());
        assert_eq!(ask(b"secret:"), "ac\n");
        assert!(!terminal.set_echo(true).unwrap());
        assert_eq!(ask(b"name:"), "d\n");
        0
    }

    for seed in 0..5 {
        run(seed, config(Personality::Linux, quiet()), || {
            register_program("asks", |process| {
                switchy_process::simulator::run_program(process, main_of_a_program)
            });
            let PtyPair { master, slave } = PtyPair::open(PtySize::new(80, 24)).unwrap();
            let mut child = slave.spawn(&SpawnCommand::new("asks")).unwrap();
            drop(slave);
            let mut reader = master.try_clone_reader().unwrap();
            let mut writer = master.take_writer().unwrap();
            let mut expect = |expected: &str| {
                let mut read = vec![0; expected.len()];
                reader.read_exact(&mut read).unwrap();
                assert_eq!(String::from_utf8(read).unwrap(), expected);
            };
            expect("secret:");
            writer.write_all(b"ab\x7fc\r").unwrap();
            // Nothing of it shows in between.
            expect("name:");
            writer.write_all(b"d\r").unwrap();
            expect("d\r\n");
            assert!(child.wait().unwrap().success());
        });
    }
}

/// A program's threads are killed as it ends, also the one that is just waking who waits for that:
/// they hear of it all the same, as the system tells them and not the program.
#[test]
fn who_waits_for_a_program_hears_of_its_end_though_its_threads_are_killed() {
    use std::task::{Context, Wake, Waker};
    use switchy_process::simulator::Defaults;
    use switchy_thread::sync::{Arc, Condvar, Mutex};

    /// Takes its time, as one that needs a lock does.
    #[derive(Default)]
    struct Slow(Mutex<bool>, Condvar);
    impl Wake for Slow {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            for _ in 0..3 {
                switchy_thread::thread::yield_now();
            }
            *self.0.lock().unwrap() = true;
            self.1.notify_all();
        }
    }

    for seed in 0..50 {
        run(seed, config(Personality::Linux, quiet()), || {
            register_program("silent", |process| process.run_program(|| 0));
            let mut child = switchy_process::simulator::Command::new("silent")
                .start(Defaults::Capture)
                .unwrap();
            let signal = Arc::new(Slow::default());
            let waker = Waker::from(Arc::clone(&signal));
            while child.poll_exit(&Context::from_waker(&waker)).is_pending() {
                let (mut woken, waited) = signal
                    .1
                    .wait_timeout_while(
                        signal.0.lock().unwrap(),
                        std::time::Duration::from_secs(10),
                        |woken| !*woken,
                    )
                    .unwrap();
                assert!(
                    !waited.timed_out(),
                    "seed {seed}: nobody told that it ended"
                );
                *woken = false;
            }
        });
    }
}
