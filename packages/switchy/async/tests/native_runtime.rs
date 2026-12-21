//! The native backend's executor, driver, sockets, processes and signals.
//!
//! Every wait here is on an event (a message, a readiness, an exit), never a real sleep that
//! orders events; the few real timers only bound how long a test may take.

#![cfg(all(
    switchy_native,
    unix,
    feature = "io",
    feature = "macros",
    feature = "net",
    feature = "process",
    feature = "rt-multi-thread",
    feature = "signal",
    feature = "sync",
    feature = "time"
))]
#![allow(clippy::unwrap_used, clippy::missing_panics_doc)]

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use switchy_async::{
    Builder, RuntimeFlavor,
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    sync::{Notify, mpsc, oneshot},
    task,
    time::{self, Instant},
};

fn current_thread() -> switchy_async::runtime::Runtime {
    Builder::new().build().unwrap()
}

fn multi_thread(workers: usize) -> switchy_async::runtime::Runtime {
    let mut builder = Builder::new();
    builder.flavor(RuntimeFlavor::MultiThread);
    builder.worker_threads(workers);
    builder.build().unwrap()
}

#[test]
fn an_idle_runtime_stays_parked() {
    // Four idle workers and a root waiting on a timer: each thread parks and stays parked,
    // where a busy loop would park (or poll) thousands of times.
    let runtime = multi_thread(4);
    let handle = runtime.handle();
    runtime.block_on(async {
        time::sleep(Duration::from_millis(300)).await;
    });
    let parks = handle.park_count();
    assert!(parks < 40, "an idle runtime parked {parks} times in 300ms");
}

#[test]
fn a_root_that_keeps_waking_itself_still_sees_its_io() {
    // The root reads a socket beside a future that wakes it on every poll (a busy future from
    // another backend, say): the driver must still turn, or the read never sees its bytes.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        use std::io::Write as _;
        let (mut stream, _) = listener.accept().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        stream.write_all(b"ready").unwrap();
    });
    let runtime = current_thread();
    let (done, finished) = std::sync::mpsc::channel();
    let probe = std::thread::spawn(move || {
        let read = runtime.block_on(async move {
            let mut stream = switchy_async::net::TcpStream::connect(addr).await.unwrap();
            let mut buffer = [0; 5];
            let mut read = std::pin::pin!(stream.read_exact(&mut buffer));
            std::future::poll_fn(|cx| {
                if let std::task::Poll::Ready(result) = std::future::Future::poll(read.as_mut(), cx)
                {
                    return std::task::Poll::Ready(result.map(|_| ()));
                }
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            })
            .await
            .unwrap();
            buffer
        });
        done.send(read).unwrap();
    });
    let read = finished
        .recv_timeout(Duration::from_secs(10))
        .expect("the read finished");
    assert_eq!(&read, b"ready");
    probe.join().unwrap();
    server.join().unwrap();
}

#[test]
fn many_cross_thread_wakes_are_not_lost() {
    let runtime = multi_thread(4);
    runtime.block_on(async {
        let (tx, mut rx) = mpsc::unbounded_channel::<usize>();
        let total = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for task_id in 0..32 {
            let tx = tx.clone();
            handles.push(task::spawn(async move {
                for i in 0..500 {
                    tx.send(task_id * 1000 + i).unwrap();
                    if i % 7 == 0 {
                        task::yield_now().await;
                    }
                }
            }));
        }
        drop(tx);
        let counter = Arc::clone(&total);
        let consumer = task::spawn(async move {
            while rx.recv().await.is_some() {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        for handle in handles {
            handle.await.unwrap();
        }
        consumer.await.unwrap();
        assert_eq!(total.load(Ordering::SeqCst), 32 * 500);
    });
}

#[test]
fn ping_pong_between_tasks_on_many_workers() {
    let runtime = multi_thread(3);
    runtime.block_on(async {
        let a = Arc::new(Notify::new());
        let b = Arc::new(Notify::new());
        let rounds = 2_000;
        let pong = {
            let (a, b) = (Arc::clone(&a), Arc::clone(&b));
            task::spawn(async move {
                for _ in 0..rounds {
                    a.notified().await;
                    b.notify_one();
                }
            })
        };
        for _ in 0..rounds {
            a.notify_one();
            b.notified().await;
        }
        pong.await.unwrap();
    });
}

#[test]
fn aborting_while_the_task_is_being_polled_cancels_it_after_that_poll() {
    let runtime = multi_thread(2);
    runtime.block_on(async {
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let handle = task::spawn(async move {
            started_tx.send(()).unwrap();
            // Blocks this worker inside the poll until the abort was requested.
            release_rx.recv().unwrap();
            std::future::pending::<()>().await;
        });
        started_rx.await.unwrap();
        handle.abort();
        release_tx.send(()).unwrap();
        assert!(handle.await.unwrap_err().is_cancelled());
    });
}

#[test]
fn a_panic_in_a_task_does_not_take_its_worker_down() {
    let runtime = multi_thread(1);
    runtime.block_on(async {
        for _ in 0..10 {
            let error = task::spawn(async { panic!("task panic") })
                .await
                .unwrap_err();
            assert!(error.is_panic());
        }
        assert_eq!(task::spawn(async { 5 }).await.unwrap(), 5);
    });
}

#[test]
fn shutdown_drops_tasks_waiting_on_io_and_timers() {
    let runtime = multi_thread(2);
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel::<&'static str>();
    struct Report(std::sync::mpsc::Sender<&'static str>, &'static str);
    impl Drop for Report {
        fn drop(&mut self) {
            let _ = self.0.send(self.1);
        }
    }
    runtime.block_on(async {
        let report = Report(dropped_tx.clone(), "timer");
        task::spawn(async move {
            let _report = report;
            time::sleep(Duration::from_secs(3600)).await;
        });
        let report = Report(dropped_tx.clone(), "socket");
        let (a, _b) = switchy_async::net::UnixStream::pair().unwrap();
        task::spawn(async move {
            let _report = report;
            let mut a = a;
            let mut buf = [0; 1];
            let _ = a.read(&mut buf).await;
        });
        task::yield_now().await;
    });
    drop(runtime);
    drop(dropped_tx);
    let mut dropped: Vec<_> = dropped_rx.iter().collect();
    dropped.sort_unstable();
    assert_eq!(dropped, ["socket", "timer"]);
}

#[test]
fn paused_clock_jumps_to_the_next_timer() {
    let mut builder = Builder::new();
    builder.start_paused(true);
    let runtime = builder.build().unwrap();
    let real = std::time::Instant::now();
    runtime.block_on(async {
        let start = Instant::now();
        time::sleep(Duration::from_secs(3600)).await;
        assert!(start.elapsed() >= Duration::from_secs(3600));
        time::advance(Duration::from_secs(10)).await;
        assert!(start.elapsed() >= Duration::from_secs(3610));
        let timed_out = time::timeout(Duration::from_secs(60), std::future::pending::<()>()).await;
        assert!(timed_out.is_err());
    });
    assert!(real.elapsed() < Duration::from_secs(60));
}

#[test]
fn interval_ticks_at_its_period() {
    let mut builder = Builder::new();
    builder.start_paused(true);
    let runtime = builder.build().unwrap();
    runtime.block_on(async {
        let start = Instant::now();
        let mut interval = time::interval(Duration::from_secs(1));
        let first = interval.tick().await;
        assert_eq!(first, start);
        let second = interval.tick().await;
        assert_eq!(second, start + Duration::from_secs(1));
        let third = interval.tick().await;
        assert_eq!(third, start + Duration::from_secs(2));
    });
}

#[test]
fn unix_streams_carry_bytes_and_report_the_peer() {
    let runtime = current_thread();
    runtime.block_on(async {
        let dir = std::env::temp_dir().join(format!("switchy-native-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sock");
        let listener = switchy_async::net::UnixListener::bind(&path).unwrap();
        let server = task::spawn(async move {
            let (stream, _addr) = listener.accept().await.unwrap();
            let cred = stream.peer_cred().unwrap();
            // SAFETY: getuid has no preconditions.
            assert_eq!(cred.uid(), unsafe { libc::getuid() });
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            while let Some(line) = lines.next_line().await.unwrap() {
                write
                    .write_all(format!("{line}!\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let mut client = switchy_async::net::UnixStream::connect(&path)
            .await
            .unwrap();
        client.write_all(b"hello\nworld\n").await.unwrap();
        client.shutdown().await.unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        assert_eq!(reply, "hello!\nworld!\n");
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn tcp_streams_connect_and_echo() {
    let runtime = multi_thread(2);
    runtime.block_on(async {
        let listener = switchy_async::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = task::spawn(async move {
            let (mut stream, peer) = listener.accept().await.unwrap();
            assert_eq!(peer, stream.peer_addr().unwrap());
            let mut buf = vec![0; 1 << 20];
            stream.read_exact(&mut buf).await.unwrap();
            stream.write_all(&buf).await.unwrap();
        });
        let mut client = switchy_async::net::TcpStream::connect(addr).await.unwrap();
        let data: Vec<u8> = (0..1 << 20).map(|i| (i % 251) as u8).collect();
        let (mut read, mut write) = client.split();
        let writer = async {
            write.write_all(&data).await.unwrap();
        };
        let reader = async {
            let mut echoed = vec![0; data.len()];
            read.read_exact(&mut echoed).await.unwrap();
            echoed
        };
        let ((), echoed) = switchy_async::join!(writer, reader);
        assert_eq!(echoed, data);
        server.await.unwrap();
    });
}

#[test]
fn connecting_to_a_closed_port_fails() {
    let runtime = current_thread();
    runtime.block_on(async {
        // Port 0 never accepts (a freed ephemeral port could be taken by a concurrent test).
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        assert!(switchy_async::net::TcpStream::connect(addr).await.is_err());
    });
}

#[test]
fn child_output_status_and_kill() {
    use switchy_async::process::{Command, Stdio};

    let runtime = current_thread();
    runtime.block_on(async {
        let output = Command::new("/bin/sh")
            .args(["-c", "printf out; printf err >&2; exit 3"])
            .output()
            .await
            .unwrap();
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
        assert_eq!(output.status.code(), Some(3));

        let mut cat = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = cat.stdin.take().unwrap();
        stdin.write_all(b"through cat").await.unwrap();
        drop(stdin);
        let mut echoed = String::new();
        cat.stdout
            .take()
            .unwrap()
            .read_to_string(&mut echoed)
            .await
            .unwrap();
        assert_eq!(echoed, "through cat");
        assert!(cat.wait().await.unwrap().success());

        let mut sleeper = Command::new("sleep").arg("3600").spawn().unwrap();
        assert!(sleeper.try_wait().unwrap().is_none());
        sleeper.kill().await.unwrap();
        assert!(sleeper.id().is_none());
    });
}

#[test]
fn many_children_exit_concurrently() {
    use switchy_async::process::Command;

    let runtime = multi_thread(2);
    runtime.block_on(async {
        let mut handles = Vec::new();
        for i in 0..16 {
            handles.push(task::spawn(async move {
                let status = Command::new("/bin/sh")
                    .args(["-c", &format!("exit {i}")])
                    .status()
                    .await
                    .unwrap();
                assert_eq!(status.code(), Some(i));
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
    });
}

#[test]
fn unix_signals_reach_their_listeners() {
    use switchy_async::signal::unix::{SignalKind, signal};

    let runtime = current_thread();
    runtime.block_on(async {
        let mut first = signal(SignalKind::user_defined1()).unwrap();
        let mut second = signal(SignalKind::user_defined1()).unwrap();
        let status = std::process::Command::new("kill")
            .args(["-USR1", &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
        first.recv().await.unwrap();
        second.recv().await.unwrap();
    });
}

#[test]
fn spawn_blocking_from_many_tasks_finishes() {
    let runtime = multi_thread(2);
    runtime.block_on(async {
        let mut handles = Vec::new();
        for i in 0..64_u64 {
            handles.push(task::spawn_blocking(move || i * 2));
        }
        let mut sum = 0;
        for handle in handles {
            sum += handle.await.unwrap();
        }
        assert_eq!(sum, (0..64).map(|i| i * 2).sum::<u64>());
    });
}

#[test]
fn handle_block_on_from_a_blocking_thread() {
    let runtime = multi_thread(2);
    runtime.block_on(async {
        let handle = switchy_async::runtime::Handle::current();
        let value = task::spawn_blocking(move || {
            handle.block_on(async { task::spawn(async { 21 * 2 }).await.unwrap() })
        })
        .await
        .unwrap();
        assert_eq!(value, 42);
    });
}

#[test]
fn current_thread_handle_block_on_from_another_thread_runs_tasks() {
    let runtime = current_thread();
    let handle = runtime.handle();
    let value = std::thread::spawn(move || {
        handle.block_on(async { task::spawn(async { 7 }).await.unwrap() })
    })
    .join()
    .unwrap();
    assert_eq!(value, 7);
}

switchy_async::task_local! {
    static REQUEST: u32;
}

#[test]
fn task_locals_follow_their_future() {
    let runtime = multi_thread(2);
    runtime.block_on(async {
        let a = task::spawn(REQUEST.scope(1, async {
            task::yield_now().await;
            REQUEST.get()
        }));
        let b = task::spawn(REQUEST.scope(2, async {
            task::yield_now().await;
            REQUEST.get()
        }));
        assert_eq!((a.await.unwrap(), b.await.unwrap()), (1, 2));
        assert!(REQUEST.try_with(|v| *v).is_err());
    });
}

#[test]
fn spawn_blocking_runs_with_its_runtime_current() {
    let runtime = multi_thread(2);
    let id = runtime.handle().id();
    let seen = runtime.block_on(async {
        task::spawn_blocking(|| switchy_async::runtime::Handle::current().id())
            .await
            .unwrap()
    });
    assert_eq!(seen, id);
}

/// Parks once, handing its waker to `slot`; ready when polled again.
fn park_once(
    slot: Arc<std::sync::Mutex<Option<std::task::Waker>>>,
    parked: std::sync::mpsc::Sender<()>,
) -> impl std::future::Future<Output = std::thread::ThreadId> {
    let mut first = true;
    std::future::poll_fn(move |cx| {
        if first {
            first = false;
            *slot.lock().unwrap() = Some(cx.waker().clone());
            parked.send(()).unwrap();
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(std::thread::current().id())
        }
    })
}

#[test]
fn a_task_woken_by_a_worker_runs_on_that_worker_next() {
    let runtime = multi_thread(4);
    let slot = Arc::new(std::sync::Mutex::new(None));
    let (parked, wait_parked) = std::sync::mpsc::channel();
    let woken = runtime.spawn(park_once(Arc::clone(&slot), parked));
    wait_parked.recv().unwrap();
    let waker_thread = runtime.block_on(async move {
        task::spawn(async move {
            slot.lock().unwrap().take().unwrap().wake();
            std::thread::current().id()
        })
        .await
        .unwrap()
    });
    assert_eq!(runtime.block_on(woken).unwrap(), waker_thread);
}

#[test]
fn tasks_waking_each_other_do_not_starve_the_queue() {
    // One worker: a pair of tasks that wake each other forever runs from the worker's next
    // slot; a task queued behind them must still run.
    let runtime = multi_thread(1);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ping_pong = |stop: Arc<std::sync::atomic::AtomicBool>| {
        let (a_tx, mut a_rx) = mpsc::unbounded_channel::<()>();
        let (b_tx, mut b_rx) = mpsc::unbounded_channel::<()>();
        let b_stop = Arc::clone(&stop);
        let a = task::spawn(async move {
            b_tx.send(()).unwrap();
            while a_rx.recv().await.is_some() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                b_tx.send(()).unwrap();
            }
        });
        let b = task::spawn(async move {
            while b_rx.recv().await.is_some() {
                if b_stop.load(Ordering::SeqCst) {
                    break;
                }
                if a_tx.send(()).is_err() {
                    break;
                }
            }
        });
        (a, b)
    };
    let behind = runtime.block_on({
        let stop = Arc::clone(&stop);
        async move {
            let (a, b) = ping_pong(Arc::clone(&stop));
            let behind = task::spawn(async { 7 }).await.unwrap();
            stop.store(true, Ordering::SeqCst);
            a.await.unwrap();
            b.abort();
            behind
        }
    });
    assert_eq!(behind, 7);
}
