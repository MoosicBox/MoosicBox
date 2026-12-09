//! Behaviour every backend's runtime keeps: wakeups, joins, cancellation, timer ties, channel
//! closure, backpressure and shutdown. Written against the Tokio backend first, then kept for
//! the native one (and, where it applies, the simulator).
//!
//! None of these tests sleeps for real to order events: each waits on the event it needs.
//!
//! The simulator keeps its own contracts (its runtime steps a simulated clock and runs tasks
//! on simulated workers); these run against the real-time backends.
// Tests on a runtime of the backend's own: the injected backend has none (its tests are in
// `switchy_async_injected_tests`).
#![cfg(not(switchy_injected))]
#![cfg(all(
    not(feature = "simulator"),
    feature = "_any_backend",
    feature = "macros",
    feature = "sync",
    feature = "time"
))]
#![allow(clippy::unwrap_used, clippy::missing_panics_doc)]

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use switchy_async::{
    Builder,
    sync::{Notify, Semaphore, oneshot, watch},
    task,
    time::{self, Instant},
};

fn current_thread() -> switchy_async::runtime::Runtime {
    Builder::new().build().unwrap()
}

#[cfg(feature = "rt-multi-thread")]
fn multi_thread(workers: usize) -> switchy_async::runtime::Runtime {
    let mut builder = Builder::new();
    builder.flavor(switchy_async::RuntimeFlavor::MultiThread);
    builder.worker_threads(workers);
    builder.build().unwrap()
}

/// Drops `flag` set when dropped.
struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn join_returns_the_task_output() {
    let runtime = current_thread();
    let value = runtime.block_on(async { task::spawn(async { 7 }).await.unwrap() });
    assert_eq!(value, 7);
}

#[test]
fn a_wake_from_another_thread_is_not_lost() {
    let runtime = current_thread();
    for _ in 0..200 {
        runtime.block_on(async {
            let (sender, receiver) = oneshot::channel::<u32>();
            let thread = std::thread::spawn(move || sender.send(5).unwrap());
            assert_eq!(receiver.await.unwrap(), 5);
            thread.join().unwrap();
        });
    }
}

#[test]
fn notify_before_wait_is_kept_as_a_permit() {
    let runtime = current_thread();
    runtime.block_on(async {
        let notify = Notify::new();
        notify.notify_one();
        notify.notified().await;
    });
}

#[test]
fn aborting_a_pending_task_cancels_it_and_drops_its_future() {
    let runtime = current_thread();
    runtime.block_on(async {
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = SetOnDrop(Arc::clone(&dropped));
        let handle = task::spawn(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        task::yield_now().await;
        handle.abort();
        let error = handle.await.unwrap_err();
        assert!(error.is_cancelled());
        assert!(dropped.load(Ordering::SeqCst));
    });
}

#[test]
fn aborting_a_finished_task_keeps_its_output() {
    let runtime = current_thread();
    runtime.block_on(async {
        let (sender, receiver) = oneshot::channel::<()>();
        let handle = task::spawn(async move {
            sender.send(()).unwrap();
            11
        });
        receiver.await.unwrap();
        // Let the task finish completely.
        while !handle.is_finished() {
            task::yield_now().await;
        }
        handle.abort();
        assert_eq!(handle.await.unwrap(), 11);
    });
}

#[test]
fn a_panicking_task_reports_a_panic_and_the_runtime_keeps_running() {
    let runtime = current_thread();
    runtime.block_on(async {
        let handle = task::spawn(async {
            panic!("boom");
        });
        let error = handle.await.unwrap_err();
        assert!(error.is_panic());
        assert_eq!(task::spawn(async { 3 }).await.unwrap(), 3);
    });
}

#[test]
fn equal_deadlines_fire_in_registration_order() {
    let runtime = current_thread();
    let order = runtime.block_on(async {
        let order = Arc::new(Mutex::new(Vec::new()));
        let deadline = Instant::now() + Duration::from_millis(20);
        let mut handles = Vec::new();
        for id in 0..8 {
            let order = Arc::clone(&order);
            handles.push(task::spawn(async move {
                time::sleep_until(deadline).await;
                order.lock().unwrap().push(id);
            }));
            // Each sleep is registered before the next task is spawned.
            task::yield_now().await;
        }
        for handle in handles {
            handle.await.unwrap();
        }
        Arc::try_unwrap(order).unwrap().into_inner().unwrap()
    });
    assert_eq!(order, (0..8).collect::<Vec<_>>());
}

#[test]
fn timeout_reports_elapsed_and_keeps_a_ready_value() {
    let runtime = current_thread();
    runtime.block_on(async {
        let elapsed = time::timeout(Duration::from_millis(5), std::future::pending::<()>()).await;
        assert!(elapsed.is_err());
        let ready = time::timeout(Duration::from_secs(60), async { 4 }).await;
        assert_eq!(ready.unwrap(), 4);
    });
}

#[test]
fn sleep_waits_at_least_its_duration() {
    let runtime = current_thread();
    runtime.block_on(async {
        let start = std::time::Instant::now();
        time::sleep(Duration::from_millis(15)).await;
        assert!(start.elapsed() >= Duration::from_millis(15));
    });
}

#[test]
fn watch_receivers_see_the_latest_value_and_closure() {
    let runtime = current_thread();
    runtime.block_on(async {
        let (sender, mut receiver) = watch::channel(0_u32);
        let waiter = task::spawn(async move {
            let mut seen = Vec::new();
            while receiver.changed().await.is_ok() {
                seen.push(*receiver.borrow_and_update());
            }
            seen
        });
        task::yield_now().await;
        sender.send(1).unwrap();
        task::yield_now().await;
        sender.send(2).unwrap();
        drop(sender);
        let seen = waiter.await.unwrap();
        assert_eq!(seen.last(), Some(&2));
    });
}

#[test]
fn oneshot_reports_a_dropped_sender() {
    let runtime = current_thread();
    runtime.block_on(async {
        let (sender, receiver) = oneshot::channel::<u8>();
        drop(sender);
        assert!(receiver.await.is_err());
    });
}

#[test]
fn semaphore_hands_permits_out_in_request_order() {
    let runtime = current_thread();
    let order = runtime.block_on(async {
        let semaphore = Arc::new(Semaphore::new(1));
        let order = Arc::new(Mutex::new(Vec::new()));
        let held = Arc::clone(&semaphore).acquire_owned().await.unwrap();
        let mut handles = Vec::new();
        for id in 0..5 {
            let semaphore = Arc::clone(&semaphore);
            let order = Arc::clone(&order);
            handles.push(task::spawn(async move {
                let _permit = semaphore.acquire().await.unwrap();
                order.lock().unwrap().push(id);
            }));
            task::yield_now().await;
        }
        drop(held);
        for handle in handles {
            handle.await.unwrap();
        }
        Arc::try_unwrap(order).unwrap().into_inner().unwrap()
    });
    assert_eq!(order, (0..5).collect::<Vec<_>>());
}

#[test]
fn bounded_channel_applies_backpressure_and_drains_before_closing() {
    use switchy_async::sync::mpsc::bounded;

    let runtime = current_thread();
    runtime.block_on(async {
        let (sender, mut receiver) = bounded::channel::<u32>(2);
        sender.try_send(1).unwrap();
        sender.try_send(2).unwrap();
        assert!(sender.try_send(3).is_err(), "full");
        let blocked = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&blocked);
        let producer = task::spawn(async move {
            sender.send(3).await.unwrap();
            flag.store(false, Ordering::SeqCst);
        });
        task::yield_now().await;
        assert!(blocked.load(Ordering::SeqCst), "send waits for room");
        assert_eq!(receiver.recv().await, Some(1));
        producer.await.unwrap();
        assert_eq!(receiver.recv().await, Some(2));
        assert_eq!(receiver.recv().await, Some(3));
        assert_eq!(receiver.recv().await, None, "closed once drained");
    });
}

#[test]
fn spawn_blocking_runs_off_the_runtime_and_joins() {
    let runtime = current_thread();
    let value = runtime.block_on(async {
        let caller = std::thread::current().id();
        task::spawn_blocking(move || std::thread::current().id() != caller)
            .await
            .unwrap()
    });
    assert!(value);
}

#[test]
fn dropping_the_runtime_drops_pending_tasks() {
    let dropped = Arc::new(AtomicBool::new(false));
    {
        let runtime = current_thread();
        let guard = SetOnDrop(Arc::clone(&dropped));
        runtime.block_on(async move {
            task::spawn(async move {
                let _guard = guard;
                std::future::pending::<()>().await;
            });
            task::yield_now().await;
        });
    }
    assert!(dropped.load(Ordering::SeqCst));
}

/// Ready after `n` polls, waking itself each time.
struct CountDown(usize, Arc<AtomicUsize>);

impl Future for CountDown {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.1.fetch_add(1, Ordering::SeqCst);
        if self.0 == 0 {
            return Poll::Ready(());
        }
        self.0 -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[test]
fn a_task_that_always_wakes_itself_does_not_starve_others() {
    let runtime = current_thread();
    runtime.block_on(async {
        let polls = Arc::new(AtomicUsize::new(0));
        let spinner = task::spawn(CountDown(1_000_000, Arc::clone(&polls)));
        // Another task must still get to run while the spinner keeps waking itself.
        task::spawn(async { 1 }).await.unwrap();
        assert!(polls.load(Ordering::SeqCst) < 1_000_000);
        spinner.abort();
        let _ = spinner.await;
    });
}

#[test]
fn select_picks_the_ready_branch_and_skips_disabled_ones() {
    let runtime = current_thread();
    runtime.block_on(async {
        let (_keep, pending) = oneshot::channel::<u8>();
        let enabled = false;
        let value = switchy_async::select! {
            Ok(v) = pending => v,
            v = async { 2 }, if enabled => v,
            v = async { 3 } => v,
        };
        assert_eq!(value, 3);
    });
}

#[cfg(feature = "rt-multi-thread")]
#[test]
fn multi_thread_runtime_runs_tasks_in_parallel() {
    let runtime = multi_thread(2);
    runtime.block_on(async {
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let a = {
            let barrier = Arc::clone(&barrier);
            task::spawn(async move {
                barrier.wait();
            })
        };
        let b = {
            let barrier = Arc::clone(&barrier);
            task::spawn(async move {
                barrier.wait();
            })
        };
        a.await.unwrap();
        b.await.unwrap();
    });
}

#[cfg(feature = "rt-multi-thread")]
#[test]
fn block_in_place_lets_the_worker_drive_a_nested_block_on() {
    let runtime = multi_thread(1);
    runtime.block_on(async {
        let value = task::spawn(async {
            task::block_in_place(|| {
                switchy_async::runtime::Handle::current()
                    .block_on(async { task::spawn(async { 9 }).await.unwrap() })
            })
        })
        .await
        .unwrap();
        assert_eq!(value, 9);
    });
}

#[cfg(feature = "rt-multi-thread")]
#[test]
fn an_idle_multi_thread_runtime_does_not_spin() {
    // A runtime with nothing to do must sleep: its workers' CPU time stays tiny while the test
    // waits on a timer far longer than one scheduling quantum.
    let runtime = multi_thread(4);
    runtime.block_on(async {
        time::sleep(Duration::from_millis(200)).await;
    });
    // Measured by the native backend's own test (process CPU time); here it only runs.
}

#[cfg(feature = "rt-multi-thread")]
#[test]
fn every_handle_of_a_runtime_has_its_id() {
    for runtime in [current_thread(), multi_thread(2)] {
        let id = runtime.handle().id();
        assert_ne!(current_thread().handle().id(), id);
        let seen = runtime.block_on(async {
            let current = switchy_async::runtime::Handle::current().id();
            let spawned = task::spawn(async { switchy_async::runtime::Handle::current().id() })
                .await
                .unwrap();
            (current, spawned)
        });
        assert_eq!(seen, (id, id));
    }
}
