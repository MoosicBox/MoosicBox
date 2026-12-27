//! The simulator executor together with `switchy_thread`'s simulated threads.
#![cfg(feature = "thread-simulator")]

use std::{future::Future, time::Duration};

use switchy_async::simulator::runtime::Runtime;
use switchy_thread::{
    simulator,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

fn run<R>(seed: u64, f: impl FnOnce(&Runtime) -> R) -> (R, u64) {
    let outcome = simulator::run(seed, || {
        let runtime = Runtime::new();
        let result = f(&runtime);
        runtime.wait().unwrap();
        result
    });
    assert!(outcome.report.leaked.is_empty(), "{:?}", outcome.report);
    let result = outcome
        .result
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    (result, outcome.report.trace_hash)
}

#[test]
fn blocking_work_can_wait_on_an_async_task() {
    for seed in 0..20 {
        let (value, _) = run(seed, |runtime| {
            let handle = runtime.handle();
            runtime.block_on(async move {
                let (tx, rx) = mpsc::channel::<u32>();
                let doubled = handle.spawn_blocking(move || rx.recv().unwrap() * 2);
                handle.spawn(async move { tx.send(21).unwrap() });
                doubled.await.unwrap()
            })
        });
        assert_eq!(value, 42, "seed {seed}");
    }
}

/// The spawn failure fault reaches the code under test's spawns, not the runtime's own
/// threads: blocking work starts however often spawns fail.
#[test]
fn spawn_failures_spare_the_runtimes_own_threads() {
    let (value, _) = run(3, |runtime| {
        simulator::set_spawn_failures(1.0);
        let handle = runtime.handle();
        runtime.block_on(async move { handle.spawn_blocking(|| 5).await.unwrap() })
    });
    assert_eq!(value, 5);
}

#[test]
fn blocking_sleep_moves_the_run_clock() {
    let (elapsed, _) = run(1, |runtime| {
        let handle = runtime.handle();
        runtime.block_on(async move {
            let start = switchy_time::instant_now();
            let slept = handle.spawn_blocking(|| {
                thread::sleep(Duration::from_millis(50));
                7
            });
            assert_eq!(slept.await.unwrap(), 7);
            switchy_time::instant_now().duration_since(start)
        })
    });
    assert!(elapsed >= Duration::from_millis(50), "{elapsed:?}");
}

/// Blocking threads and async tasks appending to one log.
fn interleaved(runtime: &Runtime) -> Vec<u32> {
    let handle = runtime.handle();
    let log = Arc::new(Mutex::new(Vec::new()));
    runtime.block_on({
        let log = Arc::clone(&log);
        async move {
            let mut blocking = Vec::new();
            for t in 0..3 {
                let log = Arc::clone(&log);
                blocking.push(handle.spawn_blocking(move || {
                    for i in 0..4 {
                        log.lock().unwrap().push(t * 10 + i);
                        thread::yield_now();
                    }
                }));
            }
            for t in 3..5 {
                let log = Arc::clone(&log);
                handle.spawn(async move {
                    for i in 0..4 {
                        log.lock().unwrap().push(t * 10 + i);
                    }
                });
            }
            for handle in blocking {
                handle.await.unwrap();
            }
        }
    });
    runtime.clone().wait().unwrap();
    log.lock().unwrap().clone()
}

#[test]
fn interleavings_replay_by_seed() {
    let mut distinct = std::collections::BTreeSet::new();
    for seed in 0..12 {
        let first = run(seed, interleaved);
        let second = run(seed, interleaved);
        assert_eq!(first, second, "seed {seed}");
        assert_eq!(first.0.len(), 20);
        distinct.insert(first.0);
    }
    assert!(distinct.len() > 1, "every seed gave the same interleaving");
}

#[test]
fn waiting_for_the_runtime_waits_for_blocking_work() {
    let (finished, _) = run(5, |runtime| {
        let done = Arc::new(Mutex::new(false));
        let flag = Arc::clone(&done);
        drop(runtime.handle().spawn_blocking(move || {
            thread::sleep(Duration::from_millis(10));
            *flag.lock().unwrap() = true;
        }));
        runtime.clone().wait().unwrap();
        *done.lock().unwrap()
    });
    assert!(finished);
}

#[test]
fn aborting_started_blocking_work_keeps_its_result() {
    for seed in 0..10 {
        let (value, _) = run(seed, |runtime| {
            let handle = runtime.handle();
            runtime.block_on(async move {
                let (started_tx, started_rx) = mpsc::channel::<()>();
                let (go_tx, go_rx) = mpsc::channel::<()>();
                let work = handle.spawn_blocking(move || {
                    started_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                    42
                });
                // Let the executor start the work, then wait (blocking this thread, so the
                // work's thread runs) until it has.
                switchy_async::simulator::task::yield_now().await;
                started_rx.recv().unwrap();
                work.abort();
                go_tx.send(()).unwrap();
                work.await
            })
        });
        assert_eq!(value.unwrap(), 42, "seed {seed}");
    }
}

#[test]
fn aborting_queued_blocking_work_drops_it_unrun() {
    let (ran, _) = run(2, |runtime| {
        let ran = Arc::new(Mutex::new(false));
        let flag = Arc::clone(&ran);
        let work = runtime.handle().spawn_blocking(move || {
            *flag.lock().unwrap() = true;
        });
        work.abort();
        assert!(runtime.block_on(work).is_err());
        *ran.lock().unwrap()
    });
    assert!(!ran);
}

#[test]
fn block_on_wakes_for_a_future_completed_by_another_thread() {
    for seed in 0..10 {
        let (elapsed, _) = run(seed, |runtime| {
            let (tx, rx) = futures::channel::oneshot::channel::<u32>();
            // The sender lives on long after sending: only the waker can end the wait early.
            let sender = thread::spawn(move || {
                tx.send(5).unwrap();
                thread::sleep(Duration::from_secs(3600));
            });
            let start = switchy_time::instant_now();
            assert_eq!(runtime.block_on(rx).unwrap(), 5);
            let elapsed = switchy_time::instant_now().duration_since(start);
            sender.join().unwrap();
            elapsed
        });
        assert!(
            elapsed < Duration::from_secs(3600),
            "seed {seed}: {elapsed:?}"
        );
    }
}

#[test]
fn block_on_repolls_a_future_that_wakes_itself() {
    for seed in 0..10 {
        let (elapsed, _) = run(seed, |runtime| {
            // Another thread stays alive, so an idle executor would wait on the scheduler.
            let sleeper = thread::spawn(|| thread::sleep(Duration::from_secs(3600)));
            let start = switchy_time::instant_now();
            runtime.block_on(async {
                for _ in 0..3 {
                    switchy_async::task::yield_now().await;
                }
            });
            let elapsed = switchy_time::instant_now().duration_since(start);
            sleeper.join().unwrap();
            elapsed
        });
        // The yields' own wakes end each wait, not the sleeper's exit an hour later.
        assert!(
            elapsed < Duration::from_secs(3600),
            "seed {seed}: {elapsed:?}"
        );
    }
}

/// A thread that entered a runtime may poll a future itself: the runtime, which has nothing else
/// to do, fires its timers when they are due, and it is polled but a few times.
#[test]
fn a_timer_polled_by_a_thread_that_entered_the_runtime_is_fired_by_it() {
    struct Tell(mpsc::Sender<()>);
    impl std::task::Wake for Tell {
        fn wake(self: Arc<Self>) {
            let _ = self.0.send(());
        }
    }
    for seed in 0..10 {
        let (polls, _) = run(seed, |runtime| {
            let (tx, rx) = futures::channel::oneshot::channel::<u32>();
            let handle = runtime.handle();
            runtime.block_on(async move {
                let poller = thread::spawn(move || {
                    let _entered = handle.enter();
                    let (woken, wake) = mpsc::channel();
                    let waker = std::task::Waker::from(Arc::new(Tell(woken)));
                    let start = switchy_time::instant_now();
                    let mut sleep =
                        std::pin::pin!(switchy_async::time::sleep(Duration::from_secs(60)));
                    let mut polls = 1;
                    while sleep
                        .as_mut()
                        .poll(&mut std::task::Context::from_waker(&waker))
                        .is_pending()
                    {
                        polls += 1;
                        assert!(polls < 100, "it polls until the time comes");
                        wake.recv().unwrap();
                    }
                    let slept = switchy_time::instant_now().duration_since(start);
                    assert!(slept >= Duration::from_secs(60), "{slept:?}");
                    tx.send(polls).unwrap();
                });
                let polls = rx.await.unwrap();
                poller.join().unwrap();
                polls
            })
        });
        assert!(polls < 10, "seed {seed}: {polls}");
    }
}

/// A future polling (waking itself) for what a sleeping thread does: the clock must move for
/// the sleeper to wake, and it moves only while every thread waits, so the polling thread has
/// to wait now and then.
#[test]
fn block_on_polling_for_a_sleeping_thread_lets_the_clock_move() {
    for seed in 0..5 {
        let (polls, _) = run(seed, |runtime| {
            let flag = Arc::new(AtomicUsize::new(0));
            let setter = {
                let flag = Arc::clone(&flag);
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(10));
                    flag.store(1, Ordering::SeqCst);
                })
            };
            let mut polls = 0_u32;
            runtime.block_on(std::future::poll_fn(|cx| {
                polls += 1;
                assert!(polls < 100_000, "the clock never moved");
                if flag.load(Ordering::SeqCst) == 1 {
                    std::task::Poll::Ready(())
                } else {
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
            }));
            setter.join().unwrap();
            polls
        });
        assert!(polls > 1, "seed {seed}");
    }
}

/// Blocking work may drive the runtime too, beside the thread in its `block_on`. A task woken
/// while the one polls it runs again, though that one is done, and leaves to wait for the task.
#[test]
fn a_task_woken_as_another_thread_polls_it_runs_again() {
    for seed in 0..200 {
        let (done, _) = run(seed, |runtime| {
            let handle = runtime.handle();
            runtime.block_on(async move {
                let (tx, rx) = mpsc::channel::<u32>();
                handle.spawn(async move {
                    let lock = Mutex::new(0);
                    for _ in 0..10 {
                        // Woken first, and then still polled for a while.
                        let mut woken = false;
                        std::future::poll_fn(|cx| {
                            if std::mem::replace(&mut woken, true) {
                                return std::task::Poll::Ready(());
                            }
                            cx.waker().wake_by_ref();
                            for _ in 0..3 {
                                *lock.lock().unwrap() += 1;
                            }
                            std::task::Poll::Pending
                        })
                        .await;
                    }
                    tx.send(lock.into_inner().unwrap()).unwrap();
                });
                let driver = handle.clone();
                let work = handle.spawn_blocking(move || {
                    driver.block_on(switchy_async::task::yield_now());
                    rx.recv().unwrap()
                });
                work.await.unwrap()
            })
        });
        assert_eq!(done, 30, "seed {seed}");
    }
}

/// Programs wait for hours (for a day's cleanup, say): neither the future `block_on` drives nor
/// a task is polled until its time comes, and it comes to the millisecond.
#[test]
fn waiting_for_a_time_polls_nothing_until_it_comes() {
    const HOUR: Duration = Duration::from_secs(60 * 60);

    for seed in 0..20 {
        let ((task, main, polls), _) = run(seed, |runtime| {
            switchy_time::simulator::set_step_multiplier(1);
            let polls = Arc::new(AtomicUsize::new(0));
            let counted = |wait: Duration| {
                let polls = Arc::clone(&polls);
                async move {
                    let start = switchy_time::instant_now();
                    let mut sleep = std::pin::pin!(switchy_async::time::sleep(wait));
                    std::future::poll_fn(|cx| {
                        polls.fetch_add(1, Ordering::SeqCst);
                        sleep.as_mut().poll(cx)
                    })
                    .await;
                    switchy_time::instant_now().duration_since(start)
                }
            };
            let task = runtime.spawn(counted(HOUR));
            let main = counted(2 * HOUR);
            let (task, main) = runtime.block_on(async move { (task.await.unwrap(), main.await) });
            (task, main, polls.load(Ordering::SeqCst))
        });
        assert_eq!((task, main), (HOUR, 2 * HOUR), "seed {seed}");
        assert!(polls < 20, "seed {seed}: polled {polls} times");
    }
}

#[test]
fn a_task_spawned_from_another_thread_wakes_the_executor() {
    for seed in 0..10 {
        let (value, _) = run(seed, |runtime| {
            let (tx, rx) = futures::channel::oneshot::channel::<u32>();
            let handle = runtime.handle();
            // Another thread hands the executor work, then lives on.
            let spawner = thread::spawn(move || {
                drop(handle.spawn(async move {
                    let _ = tx.send(9);
                }));
                thread::sleep(Duration::from_secs(3600));
            });
            let value = runtime.block_on(rx).unwrap();
            spawner.join().unwrap();
            value
        });
        assert_eq!(value, 9, "seed {seed}");
    }
}

#[test]
fn blocking_work_spawned_from_another_thread_starts_as_the_executor_waits() {
    for seed in 0..50 {
        let (value, _) = run(seed, |runtime| {
            let handle = runtime.handle();
            runtime.block_on(async move {
                let (inner, outer) = (handle.clone(), handle);
                let work = outer.spawn_blocking(move || {
                    thread::sleep(Duration::from_millis(5));
                    let (tx, rx) = mpsc::channel::<u32>();
                    drop(inner.spawn_blocking(move || tx.send(7).unwrap()));
                    rx.recv().unwrap()
                });
                work.await.unwrap()
            })
        });
        assert_eq!(value, 7, "seed {seed}");
    }
}

#[test]
fn a_task_can_spawn_onto_another_runtime_and_drive_it() {
    for seed in 0..5 {
        let (value, _) = run(seed, |runtime| {
            runtime.block_on(async {
                let other = Runtime::new();
                let done = other.handle().spawn(async { 3 });
                let mut done = Box::pin(done);
                loop {
                    other.tick();
                    if let Some(value) = futures::FutureExt::now_or_never(&mut done) {
                        break value.unwrap();
                    }
                    switchy_async::task::yield_now().await;
                }
            })
        });
        assert_eq!(value, 3, "seed {seed}");
    }
}

/// A simulated thread in a `blocking_*` call of the simulator's own primitives waits on the
/// run's scheduler: the async tasks it waits for run meanwhile, and runs replay by seed.
#[cfg(feature = "sync")]
#[test]
fn blocking_sync_calls_wait_on_the_scheduler() {
    use switchy_async::sync::{Mutex as AsyncMutex, RwLock, Semaphore, broadcast, oneshot};

    async fn work(handle: switchy_async::simulator::runtime::Handle) -> u32 {
        let mutex = Arc::new(AsyncMutex::new(0));
        let lock = Arc::new(RwLock::new(0));
        let semaphore = Arc::new(Semaphore::new(0));
        let held = Arc::clone(&mutex).lock_owned().await;
        let written = Arc::clone(&lock).write_owned().await;
        let (reply, answer) = oneshot::channel::<u32>();
        let (sender, mut receiver) = broadcast::channel::<u32>(1);
        let blocking = {
            let (mutex, lock, semaphore) = (
                Arc::clone(&mutex),
                Arc::clone(&lock),
                Arc::clone(&semaphore),
            );
            handle.spawn_blocking(move || {
                let base = answer.blocking_recv().unwrap();
                let _permit = semaphore.blocking_acquire().unwrap();
                *mutex.blocking_lock() += base;
                *lock.blocking_write() += receiver.blocking_recv().unwrap();
                *mutex.blocking_lock() + *lock.blocking_read()
            })
        };
        // Let the blocking thread start and wait for each in turn.
        switchy_async::simulator::task::yield_now().await;
        reply.send(5).unwrap();
        for _ in 0..3 {
            switchy_async::simulator::task::yield_now().await;
        }
        semaphore.add_permits(1);
        drop(held);
        drop(written);
        sender.send(2).unwrap();
        blocking.await.unwrap()
    }

    fn scenario(runtime: &Runtime) -> u32 {
        let handle = runtime.handle();
        // In a task: a future `block_on` drives itself must not wake itself while it is polled
        // (by a yield, say) when other simulated threads are alive, or the executor idles past
        // the wakeup.
        runtime.block_on(async move { handle.clone().spawn(work(handle)).await.unwrap() })
    }

    for seed in 0..10 {
        let (value, hash) = run(seed, scenario);
        assert_eq!(value, 7, "seed {seed}");
        assert_eq!(run(seed, scenario), (value, hash), "seed {seed}");
    }
}

/// Several workers (a multi-thread runtime needs `rt-multi-thread`).
#[cfg(feature = "rt-multi-thread")]
mod workers {
    use super::*;

    /// A multi-thread runtime of `workers` workers.
    fn multi(workers: usize) -> Runtime {
        let mut builder = switchy_async::Builder::new();
        builder
            .flavor(switchy_async::RuntimeFlavor::MultiThread)
            .worker_threads(workers);
        builder.build().unwrap()
    }

    /// Two tasks take two locks in opposite orders, with no await in between: only tasks running
    /// at once can interleave them. Whether the run deadlocked.
    fn opposite_lock_orders(seed: u64, workers: usize) -> bool {
        let outcome = simulator::run(seed, || {
            let runtime = multi(workers);
            let (a, b) = (Arc::new(Mutex::new(())), Arc::new(Mutex::new(())));
            runtime.block_on(async move {
                let first = {
                    let (a, b) = (Arc::clone(&a), Arc::clone(&b));
                    switchy_async::task::spawn(async move {
                        let _a = a.lock().unwrap();
                        let _b = b.lock().unwrap();
                    })
                };
                let second = switchy_async::task::spawn(async move {
                    let _b = b.lock().unwrap();
                    let _a = a.lock().unwrap();
                });
                first.await.unwrap();
                second.await.unwrap();
            });
        });
        outcome.result.is_err()
    }

    #[test]
    fn several_workers_interleave_tasks_between_their_awaits() {
        let deadlocks = |workers| {
            (0..40)
                .filter(|&seed| opposite_lock_orders(seed, workers))
                .count()
        };
        assert_eq!(
            deadlocks(1),
            0,
            "one worker runs a task to its next await alone"
        );
        assert!(deadlocks(2) > 0, "two workers interleave two tasks' locks");
    }

    /// Two tasks increment a counter by reading and then writing it, with no await in between.
    fn lost_update(seed: u64, workers: usize) -> (usize, u64) {
        let (count, trace) = run_multi(seed, workers, |runtime| {
            let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let shared =
                switchy_thread::sync::Arc::new(switchy_thread::sync::atomic::AtomicUsize::new(0));
            let _ = counter;
            runtime.block_on(async move {
                let handles: Vec<_> = (0..2)
                    .map(|_| {
                        let shared = switchy_thread::sync::Arc::clone(&shared);
                        switchy_async::task::spawn(async move {
                            use switchy_thread::sync::atomic::Ordering;
                            let value = shared.load(Ordering::SeqCst);
                            shared.store(value + 1, Ordering::SeqCst);
                        })
                    })
                    .collect();
                for handle in handles {
                    handle.await.unwrap();
                }
                shared.load(switchy_thread::sync::atomic::Ordering::SeqCst)
            })
        });
        (count, trace)
    }

    fn run_multi<R>(seed: u64, workers: usize, f: impl FnOnce(&Runtime) -> R) -> (R, u64) {
        let outcome = simulator::run(seed, || {
            let runtime = multi(workers);
            let result = f(&runtime);
            runtime.wait().unwrap();
            result
        });
        assert!(outcome.report.leaked.is_empty(), "{:?}", outcome.report);
        let result = outcome
            .result
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (result, outcome.report.trace_hash)
    }

    /// Workers live as long as their runtime, not one step: however many steps a run takes, it
    /// starts at most `workers - 1` threads for them.
    #[test]
    fn many_steps_start_a_bounded_number_of_threads() {
        let ((), _) = run_multi(5, 4, |runtime| {
            runtime.block_on(async {
                let handles: Vec<_> = (0..4)
                    .map(|_| {
                        switchy_async::task::spawn(async {
                            for _ in 0..50 {
                                switchy_async::task::yield_now().await;
                            }
                        })
                    })
                    .collect();
                for handle in handles {
                    handle.await.unwrap();
                }
            });
            let threads = switchy_thread::simulator::scheduler()
                .snapshot()
                .threads
                .len();
            assert!(threads <= 4, "{threads} threads");
        });
    }

    #[test]
    fn several_workers_lose_an_update_one_never_does() {
        assert!((0..40).all(|seed| lost_update(seed, 1).0 == 2));
        assert!((0..40).any(|seed| lost_update(seed, 2).0 == 1));
    }

    #[test]
    fn several_workers_replay_by_seed() {
        for seed in 0..10 {
            assert_eq!(lost_update(seed, 3), lost_update(seed, 3), "seed {seed}");
        }
    }

    #[test]
    fn shutting_down_stops_the_workers() {
        for seed in 0..5 {
            let outcome = simulator::run(seed, || {
                let runtime = multi(3);
                let handle = runtime.handle();
                runtime.block_on(async move {
                    for _ in 0..3 {
                        drop(handle.spawn(async {
                            switchy_async::time::sleep(Duration::from_secs(3600)).await;
                        }));
                    }
                    switchy_async::task::yield_now().await;
                });
                runtime.shutdown_now();
            });
            assert!(
                outcome.report.leaked.is_empty(),
                "seed {seed}: {:?}",
                outcome.report
            );
            outcome.result.unwrap();
        }
    }
}

#[cfg(feature = "rt-multi-thread")]
#[test]
fn shutting_down_a_runtime_while_another_thread_polls_its_task_ends_it_at_that_poll() {
    let mut interrupted = 0;
    for seed in 0..20 {
        let outcome = simulator::run(seed, || {
            let server = Runtime::new();
            let client = {
                let mut builder = switchy_async::Builder::new();
                builder
                    .flavor(switchy_async::RuntimeFlavor::MultiThread)
                    .worker_threads(2);
                builder.build().unwrap()
            };
            // A server task that blocks a while within one poll (a switch point inside).
            let progress = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&progress);
            drop(server.handle().spawn(async move {
                let lock = Arc::new(Mutex::new(()));
                for _ in 0..50 {
                    drop(lock.lock().unwrap());
                    counted.fetch_add(1, Ordering::SeqCst);
                }
                switchy_async::time::sleep(Duration::from_secs(3600)).await;
            }));
            let (pumped, killed) = (server.clone(), server.clone());
            let watched = Arc::clone(&progress);
            let at_shutdown = client.block_on(async move {
                let pump = switchy_async::task::spawn(async move {
                    for _ in 0..20 {
                        pumped.tick();
                        switchy_async::task::yield_now().await;
                    }
                });
                // Ready in the pump's first step, so the two may run at once.
                let crash = switchy_async::task::spawn(async move {
                    let before = watched.load(Ordering::SeqCst);
                    killed.shutdown_now();
                    (before, watched.load(Ordering::SeqCst))
                });
                pump.await.unwrap();
                crash.await.unwrap()
            });
            assert!(server.is_shut_down());
            // Nothing of the server runs once its shutdown returned, not even the poll the
            // pump was in the middle of.
            assert_eq!(
                progress.load(Ordering::SeqCst),
                at_shutdown.1,
                "seed {seed}"
            );
            at_shutdown.0
        });
        assert!(
            outcome.report.leaked.is_empty(),
            "seed {seed}: {:?}",
            outcome.report
        );
        let before_shutdown = outcome.result.unwrap();
        if (1..50).contains(&before_shutdown) {
            interrupted += 1;
        }
    }
    assert!(interrupted > 0, "no seed shut the server down mid-poll");
}
