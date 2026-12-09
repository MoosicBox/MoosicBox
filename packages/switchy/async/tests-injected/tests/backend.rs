//! `switchy_async`'s tasks, timers, clock, synchronization and macros on the injected backend,
//! run by the test executor (no runtime of any backend).

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use switchy_async::{
    sync::{Mutex, Notify, mpsc, oneshot, watch},
    task::{self, JoinSet},
    time::{self, Instant},
    util::CancellationToken,
};
use switchy_async_injected_tests::{TestExecutor, install, polling, selected};

/// Runs `future` on the calling thread (its spawned tasks on the test executor), with the
/// executor installed. `None` when the backend is not selected.
fn run<F: Future>(future: F) -> Option<(F::Output, &'static TestExecutor)> {
    if !selected() {
        return None;
    }
    let executor = install();
    let runtime = switchy_async::Builder::new().build().expect("runtime");
    Some((runtime.block_on(future), executor))
}

#[test]
fn spawned_tasks_run_on_the_installed_executor() {
    let Some((output, executor)) = run(async {
        let before = install().counters.spawned.load(Ordering::SeqCst);
        let handles: Vec<_> = (0..16_u64)
            .map(|index| task::spawn(async move { index * 2 }))
            .collect();
        let mut sum = 0;
        for handle in handles {
            sum += handle.await.expect("joined");
        }
        (sum, before)
    }) else {
        return;
    };
    let (sum, before) = output;
    assert_eq!(sum, (0..16).map(|index| index * 2).sum::<u64>());
    assert!(executor.counters.spawned.load(Ordering::SeqCst) >= before + 16);
    assert!(executor.counters.polls.load(Ordering::SeqCst) >= 16);
    assert!(switchy_async::runtime::Handle::try_current().is_ok());
}

/// Each spawned task is polled with an id of its own, a task spawned from a task included.
///
/// The ids are read through the executor ([`polling`]) rather than `task::try_id`, and the
/// whole file sticks to what every backend has, so it still compiles when a whole-workspace
/// build unifies `simulator` into `switchy_async` (the tests then skip). That the id is the
/// one the task's `JoinHandle` reports is checked by [`a_panicking_task_reports_its_panic`].
#[test]
fn tasks_spawned_from_tasks_and_their_ids() {
    let Some((output, _)) = run(async {
        assert!(polling().is_none(), "block_on is not a task");
        let outer = task::spawn(async {
            let id = polling().expect("in a task");
            let inner = task::spawn(async { polling().expect("in a task") });
            (id, inner.await.expect("joined"))
        });
        let (outer_id, inner_id) = outer.await.expect("joined");
        outer_id != inner_id
    }) else {
        return;
    };
    assert!(output);
}

#[test]
fn abort_cancels_a_pending_task_and_drops_its_future() {
    struct SetOnDrop(Arc<AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let Some((output, _)) = run({
        let dropped = Arc::clone(&dropped);
        async move {
            let guard = SetOnDrop(dropped);
            let handle = task::spawn(async move {
                let _guard = guard;
                std::future::pending::<()>().await;
            });
            time::sleep(Duration::from_millis(20)).await;
            assert!(!handle.is_finished());
            let abort = handle.abort_handle();
            abort.abort();
            let error = handle.await.expect_err("aborted");
            (error.is_cancelled(), abort.is_finished())
        }
    }) else {
        return;
    };
    assert_eq!(output, (true, true));
    assert!(dropped.load(Ordering::SeqCst));
}

/// A task's panic reaches its `JoinHandle`, whose error names the id the executor polled the
/// task as.
#[test]
fn a_panicking_task_reports_its_panic() {
    let Some((output, _)) = run(async {
        let polled = Arc::new(std::sync::Mutex::new(None));
        let handle: task::JoinHandle<()> = task::spawn({
            let polled = Arc::clone(&polled);
            async move {
                *polled
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = polling();
                panic!("boom")
            }
        });
        let error = handle.await.expect_err("panicked");
        assert!(error.is_panic());
        let id = polled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .expect("polled as a task");
        (error.to_string(), id)
    }) else {
        return;
    };
    let (message, id) = output;
    assert_eq!(message, format!("task {id} panicked with message \"boom\""));
}

#[test]
fn a_refused_task_is_cancelled() {
    let Some((output, _)) = run(async {
        let executor = install();
        executor.set_refusing(true);
        let task = task::spawn(async { 1 });
        let blocking = task::spawn_blocking(|| 2);
        executor.set_refusing(false);
        (
            task.await.expect_err("refused").is_cancelled(),
            blocking.await.expect_err("refused").is_cancelled(),
        )
    }) else {
        return;
    };
    assert_eq!(output, (true, true));
}

#[test]
fn spawn_blocking_runs_on_the_executors_blocking_threads() {
    let Some((output, executor)) = run(async {
        let handle = task::spawn_blocking(|| {
            std::thread::sleep(Duration::from_millis(10));
            std::thread::current().name().map(str::to_owned)
        });
        let name = handle.await.expect("joined");
        let handle: task::JoinHandle<()> = task::spawn_blocking(|| panic!("blocking boom"));
        let panicked = handle.await.expect_err("panicked").is_panic();
        (name, panicked)
    }) else {
        return;
    };
    assert_eq!(output.0.as_deref(), Some("injected-test-blocking"));
    assert!(output.1);
    assert!(executor.counters.blocking.load(Ordering::SeqCst) >= 2);
}

#[test]
fn sleep_timeout_and_the_clock_use_the_executor() {
    let Some((output, executor)) = run(async {
        let reads = install().counters.clock_reads.load(Ordering::SeqCst);
        let timers = install().counters.timers.load(Ordering::SeqCst);
        let start = Instant::now();
        time::sleep(Duration::from_millis(50)).await;
        let slept = start.elapsed();

        let elapsed = time::timeout(Duration::from_millis(20), std::future::pending::<()>())
            .await
            .is_err();
        let completed = time::timeout(Duration::from_secs(5), async { 7 }).await;

        let deadline = Instant::now() + Duration::from_millis(30);
        time::sleep_until(deadline).await;
        let after_deadline = Instant::now() >= deadline;
        (slept, elapsed, completed, after_deadline, reads, timers)
    }) else {
        return;
    };
    let (slept, elapsed, completed, after_deadline, reads, timers) = output;
    assert!(slept >= Duration::from_millis(50), "{slept:?}");
    assert!(elapsed);
    assert_eq!(completed, Ok(7));
    assert!(after_deadline);
    assert!(executor.counters.clock_reads.load(Ordering::SeqCst) > reads);
    assert!(executor.counters.timers.load(Ordering::SeqCst) >= timers + 3);
}

#[test]
fn a_reset_sleep_waits_for_its_new_deadline() {
    let Some((output, _)) = run(async {
        let start = Instant::now();
        let mut sleep = std::pin::pin!(time::sleep(Duration::from_secs(60)));
        // Registered with the far deadline first, then moved near.
        assert!(
            time::timeout(Duration::from_millis(10), sleep.as_mut())
                .await
                .is_err()
        );
        sleep
            .as_mut()
            .reset(Instant::now() + Duration::from_millis(30));
        sleep.as_mut().await;
        start.elapsed()
    }) else {
        return;
    };
    assert!(output >= Duration::from_millis(40), "{output:?}");
    assert!(output < Duration::from_secs(30), "{output:?}");
}

#[test]
fn intervals_tick_at_their_period() {
    let Some((output, _)) = run(async {
        let mut interval = time::interval(Duration::from_millis(20));
        let first = interval.tick().await;
        let mut last = first;
        for _ in 0..3 {
            last = interval.tick().await;
        }
        last.duration_since(first)
    }) else {
        return;
    };
    assert_eq!(output, Duration::from_millis(60));
}

#[test]
fn yield_now_select_and_join() {
    let Some((output, _)) = run(async {
        let counter = Arc::new(AtomicUsize::new(0));
        let spinner = {
            let counter = Arc::clone(&counter);
            task::spawn(async move {
                for _ in 0..100 {
                    counter.fetch_add(1, Ordering::SeqCst);
                    task::yield_now().await;
                }
            })
        };
        let (a, b) = switchy_async::join!(async { 1 }, async {
            time::sleep(Duration::from_millis(5)).await;
            2
        });
        let selected = switchy_async::select! {
            () = time::sleep(Duration::from_secs(30)) => "sleep",
            value = async { 3 } => if value == 3 { "ready" } else { "wrong" },
        };
        let tried: Result<(u8, u8), &str> =
            switchy_async::try_join!(async { Ok(1) }, async { Err("no") });
        spinner.await.expect("joined");
        (a + b, selected, tried, counter.load(Ordering::SeqCst))
    }) else {
        return;
    };
    assert_eq!(output, (3, "ready", Err("no"), 100));
}

#[test]
fn sync_primitives_work_across_tasks() {
    let Some((output, _)) = run(async {
        let (tx, rx) = oneshot::channel();
        task::spawn(async move {
            time::sleep(Duration::from_millis(5)).await;
            let _ = tx.send(5);
        });
        let oneshot_value = rx.await.expect("sent");

        let (tx, mut rx) = mpsc::unbounded();
        for index in 0..10 {
            let tx = tx.clone();
            task::spawn(async move { tx.send(index).expect("open") });
        }
        drop(tx);
        let mut received = Vec::new();
        while let Ok(value) = rx.recv_async().await {
            received.push(value);
        }
        received.sort_unstable();
        let timed_out = rx
            .recv_timeout_async(Duration::from_millis(5))
            .await
            .is_err();

        let notify = Arc::new(Notify::new());
        let waiter = {
            let notify = Arc::clone(&notify);
            task::spawn(async move { notify.notified().await })
        };
        time::sleep(Duration::from_millis(5)).await;
        notify.notify_one();
        waiter.await.expect("notified");

        let (watch_tx, mut watch_rx) = watch::channel(0);
        task::spawn(async move {
            for value in 1..=3 {
                watch_tx.send(value).expect("watched");
                time::sleep(Duration::from_millis(2)).await;
            }
        });
        while *watch_rx.borrow_and_update() != 3 {
            watch_rx.changed().await.expect("sender alive");
        }

        let shared = Arc::new(Mutex::new(0));
        let mut set = JoinSet::new();
        for _ in 0..8 {
            let shared = Arc::clone(&shared);
            set.spawn(async move {
                let mut guard = shared.lock().await;
                task::yield_now().await;
                *guard += 1;
            });
        }
        set.join_all().await;
        let total = *shared.lock().await;

        let token = CancellationToken::new();
        let cancelled = {
            let token = token.clone();
            task::spawn(async move { token.cancelled().await })
        };
        token.cancel();
        cancelled.await.expect("cancelled");

        (oneshot_value, received, timed_out, total)
    }) else {
        return;
    };
    assert_eq!(output, (5, (0..10).collect(), true, 8));
}
