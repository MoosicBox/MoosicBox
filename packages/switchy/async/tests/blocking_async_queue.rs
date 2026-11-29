//! A bounded queue with a blocking end on a dedicated simulated thread and an async end on
//! the simulator executor: the hand-off pattern of the audio pipeline's segment queues
//! (spec/audio-pipeline, Phase 0.4 Spike A).
//!
//! The blocking side uses `switchy_thread::sync::{Mutex, Condvar}`; the async side parks
//! with a stored `Waker` that the blocking side wakes. Both directions are exercised with a
//! small capacity (so both sides block on backpressure), clock sleeps, and close. Every seed
//! must complete with all items in order, and replay to the same trace.
#![cfg(feature = "thread-simulator")]

use std::{
    collections::VecDeque,
    future::poll_fn,
    task::{Poll, Waker},
    time::Duration,
};

use switchy_async::simulator::runtime::Runtime;
use switchy_thread::{
    simulator,
    sync::{Arc, Condvar, Mutex},
    thread,
};

const ITEMS: u32 = 200;
const CAPACITY: usize = 4;

#[derive(Default)]
struct Inner {
    items: VecDeque<u32>,
    closed: bool,
    consumer: Option<Waker>,
    producer: Option<Waker>,
}

#[derive(Default)]
struct Queue {
    inner: Mutex<Inner>,
    not_full: Condvar,
    not_empty: Condvar,
}

impl Queue {
    fn push_blocking(&self, item: u32) {
        let mut inner = self.inner.lock().unwrap();
        while inner.items.len() >= CAPACITY {
            inner = self.not_full.wait(inner).unwrap();
        }
        inner.items.push_back(item);
        let waker = inner.consumer.take();
        drop(inner);
        self.not_empty.notify_one();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn pop_blocking(&self) -> Option<u32> {
        let mut inner = self.inner.lock().unwrap();
        loop {
            if let Some(item) = inner.items.pop_front() {
                let waker = inner.producer.take();
                drop(inner);
                self.not_full.notify_one();
                if let Some(waker) = waker {
                    waker.wake();
                }
                return Some(item);
            }
            if inner.closed {
                return None;
            }
            inner = self.not_empty.wait(inner).unwrap();
        }
    }

    fn close(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.closed = true;
        let consumer = inner.consumer.take();
        let producer = inner.producer.take();
        drop(inner);
        self.not_empty.notify_all();
        self.not_full.notify_all();
        for waker in [consumer, producer].into_iter().flatten() {
            waker.wake();
        }
    }

    async fn push_async(&self, item: u32) {
        poll_fn(|cx| {
            let mut inner = self.inner.lock().unwrap();
            if inner.items.len() >= CAPACITY {
                inner.producer = Some(cx.waker().clone());
                return Poll::Pending;
            }
            inner.items.push_back(item);
            drop(inner);
            self.not_empty.notify_one();
            Poll::Ready(())
        })
        .await;
    }

    async fn pop_async(&self) -> Option<u32> {
        poll_fn(|cx| {
            let mut inner = self.inner.lock().unwrap();
            if let Some(item) = inner.items.pop_front() {
                drop(inner);
                self.not_full.notify_one();
                return Poll::Ready(Some(item));
            }
            if inner.closed {
                return Poll::Ready(None);
            }
            inner.consumer = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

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

/// A dedicated simulated thread produces; an async task consumes.
fn thread_to_task(runtime: &Runtime) -> Vec<u32> {
    let queue = Arc::new(Queue::default());
    let producer_queue = Arc::clone(&queue);
    let producer = thread::spawn(move || {
        for item in 0..ITEMS {
            producer_queue.push_blocking(item);
            if item % 50 == 49 {
                thread::sleep(Duration::from_millis(1));
            }
        }
        producer_queue.close();
    });
    let handle = runtime.handle();
    let received = runtime.block_on(async move {
        let mut received = vec![];
        while let Some(item) = queue.pop_async().await {
            received.push(item);
        }
        received
    });
    runtime.block_on(async move {
        handle
            .spawn_blocking(move || producer.join().unwrap())
            .await
            .unwrap();
    });
    received
}

/// An async task produces; a dedicated simulated thread consumes.
fn task_to_thread(runtime: &Runtime) -> Vec<u32> {
    let queue = Arc::new(Queue::default());
    let consumer_queue = Arc::clone(&queue);
    let consumer = thread::spawn(move || {
        let mut received = vec![];
        while let Some(item) = consumer_queue.pop_blocking() {
            received.push(item);
            if item % 50 == 49 {
                thread::sleep(Duration::from_millis(1));
            }
        }
        received
    });
    let handle = runtime.handle();
    runtime.block_on(async move {
        for item in 0..ITEMS {
            queue.push_async(item).await;
        }
        queue.close();
        handle
            .spawn_blocking(move || consumer.join().unwrap())
            .await
            .unwrap()
    })
}

fn check(name: &str, f: fn(&Runtime) -> Vec<u32>) {
    let expected: Vec<u32> = (0..ITEMS).collect();
    let mut hashes = std::collections::BTreeSet::new();
    for seed in 0..100 {
        let (first, first_hash) = run(seed, f);
        assert_eq!(
            first, expected,
            "{name}: seed {seed} lost or reordered items"
        );
        let (_, second_hash) = run(seed, f);
        assert_eq!(
            first_hash, second_hash,
            "{name}: seed {seed} did not replay"
        );
        hashes.insert(first_hash);
    }
    assert!(
        hashes.len() > 1,
        "{name}: every seed gave the same schedule; the queue never interleaved"
    );
}

#[test]
fn dedicated_thread_feeds_an_async_task_deterministically() {
    check("thread_to_task", thread_to_task);
}

#[test]
fn async_task_feeds_a_dedicated_thread_deterministically() {
    check("task_to_thread", task_to_thread);
}
