//! Work in the background, one after the other.

use std::{
    future::Future,
    pin::Pin,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use switchy_async::{
    sync::mpsc::{Receiver, Sender, unbounded},
    task::JoinHandle,
};

type Job = (String, Pin<Box<dyn Future<Output = ()> + Send>>);

/// Does things in the background, in the order they were given.
pub struct InOrder {
    /// Takes the jobs, and what does them.
    worker: Mutex<Option<(Sender<Job>, JoinHandle<()>)>>,
    /// How long a job may keep those after it waiting. A request to a server that doesn't
    /// answer must not hold up everything.
    patience: Duration,
}

impl std::fmt::Debug for InOrder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InOrder").finish_non_exhaustive()
    }
}

impl Default for InOrder {
    fn default() -> Self {
        Self {
            worker: Mutex::default(),
            patience: Duration::from_secs(5),
        }
    }
}

impl InOrder {
    /// Runs `work` once that before it is done, or took too long.
    pub fn spawn(&self, name: &str, work: impl Future<Output = ()> + Send + 'static) {
        let mut worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
        if worker.as_ref().is_none_or(|(_, task)| task.is_finished()) {
            let (jobs, receiver) = unbounded();
            let task = switchy_async::runtime::Handle::current().spawn_with_name(
                "moosicbox_app_state: work in order",
                run(receiver, self.patience),
            );
            *worker = Some((jobs, task));
        }
        if let Some((jobs, _)) = worker.as_ref()
            && jobs.send((name.to_string(), Box::pin(work))).is_err()
        {
            log::error!("Nothing is left to do {name}");
        }
        drop(worker);
    }

    /// Forgets what waits. What comes next doesn't wait for what already runs.
    pub fn clear(&self) {
        let worker = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((_, task)) = worker {
            task.abort();
        }
    }
}

async fn run(mut jobs: Receiver<Job>, patience: Duration) {
    while let Ok((name, job)) = jobs.recv_async().await {
        let job = switchy_async::runtime::Handle::current().spawn_with_name(&name, job);
        if switchy_async::time::timeout(patience, job).await.is_err() {
            log::warn!("Not waiting any longer for {name}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pretty_assertions::assert_eq;
    use switchy_async::time::sleep;

    use super::*;

    const PATIENCE: Duration = Duration::from_millis(300);

    type Done = Arc<Mutex<Vec<&'static str>>>;

    fn in_order() -> (InOrder, Done) {
        let in_order = InOrder {
            patience: PATIENCE,
            ..InOrder::default()
        };
        (in_order, Done::default())
    }

    fn after(in_order: &InOrder, done: &Done, time: Duration, name: &'static str) {
        let done = done.clone();
        in_order.spawn(name, async move {
            sleep(time).await;
            done.lock().unwrap().push(name);
        });
    }

    #[test_log::test(switchy_async::test)]
    async fn what_waits_behind_something_that_hangs_stays_in_order() {
        let (in_order, done) = in_order();
        after(&in_order, &done, Duration::from_hours(1), "hangs");
        after(&in_order, &done, PATIENCE / 3, "a");
        after(&in_order, &done, PATIENCE / 6, "b");
        after(&in_order, &done, Duration::ZERO, "c");

        sleep(PATIENCE / 2).await;
        assert_eq!(*done.lock().unwrap(), [""; 0]);
        sleep(PATIENCE * 4).await;
        assert_eq!(*done.lock().unwrap(), ["a", "b", "c"]);
    }

    #[test_log::test(switchy_async::test)]
    async fn what_waits_is_forgotten_and_the_next_starts_at_once() {
        let (in_order, done) = in_order();
        after(&in_order, &done, Duration::from_hours(1), "hangs");
        after(&in_order, &done, Duration::ZERO, "old");
        sleep(PATIENCE / 6).await;
        in_order.clear();
        after(&in_order, &done, Duration::ZERO, "new");

        sleep(PATIENCE / 2).await;
        assert_eq!(*done.lock().unwrap(), ["new"]);
        sleep(PATIENCE * 2).await;
        assert_eq!(*done.lock().unwrap(), ["new"]);
    }
}
