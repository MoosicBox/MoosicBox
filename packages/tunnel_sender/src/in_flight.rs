//! The HTTP requests that are being answered through the tunnel.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, PoisonError, RwLock, RwLockWriteGuard, Weak,
        atomic::{AtomicU32, Ordering},
    },
};

use switchy_async::util::CancellationToken;
use tokio::sync::Semaphore;

use crate::priority::TrafficClass;

/// How many bytes of one response may wait to be sent.
///
/// It bounds the memory a response takes, and how much of it the packets of
/// the others wait for: the responses of a class take turns, a window each.
pub const WINDOW: u32 = 256 * 1024;

type Requests = BTreeMap<u64, Weak<InFlight>>;

/// Every request that is being answered, by its ID.
///
/// A request is in here for as long as someone holds on to its [`InFlight`]:
/// the task that answers it, and each of its packets until it is sent.
#[derive(Debug, Clone, Default)]
pub struct InFlightRequests(Arc<RwLock<Requests>>);

/// One HTTP request that is being answered.
#[derive(Debug)]
pub struct InFlight {
    request_id: u64,
    /// What kind of response it gets.
    pub class: TrafficClass,
    /// Cancelled once nobody waits for the response any more.
    pub abort: CancellationToken,
    /// The number of its last packet, or 0 if it has none yet.
    last_packet: AtomicU32,
    /// The bytes that may still be queued.
    window: Semaphore,
    requests: InFlightRequests,
}

/// The part of a response that one packet is. It takes up some of the window
/// of the request until it's dropped, which is once the packet is sent.
#[derive(Debug)]
pub struct Queued {
    pub request: Arc<InFlight>,
    size: u32,
}

impl Queued {
    /// Waits until `size` more bytes of the response may be queued. More than
    /// [`WINDOW`] go out on their own.
    pub async fn in_turn(request: Arc<InFlight>, size: usize) -> Self {
        let size = u32::try_from(size).unwrap_or(WINDOW).min(WINDOW);
        // An error would mean that the window was closed, which it never is
        if let Ok(permit) = request.window.acquire_many(size).await {
            permit.forget();
        }
        Self { request, size }
    }

    /// Doesn't wait, and takes up nothing.
    pub const fn at_once(request: Arc<InFlight>) -> Self {
        Self { request, size: 0 }
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.request.window.add_permits(self.size as usize);
    }
}

impl InFlight {
    /// Notes that the packet `packet_id` goes out.
    pub fn packet_sent(&self, packet_id: u32) {
        self.last_packet.fetch_max(packet_id, Ordering::SeqCst);
    }

    /// The number of the last packet, or 0 if there is none yet.
    pub fn last_packet(&self) -> u32 {
        self.last_packet.load(Ordering::SeqCst)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut requests = self.requests.write();
        if requests
            .get(&self.request_id)
            .is_some_and(|request| std::ptr::eq(request.as_ptr(), self))
        {
            requests.remove(&self.request_id);
        }
    }
}

impl InFlightRequests {
    fn write(&self) -> RwLockWriteGuard<'_, Requests> {
        self.0.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a request for `path`.
    pub fn add(&self, request_id: u64, path: &str) -> Arc<InFlight> {
        let request = Arc::new(InFlight {
            request_id,
            class: TrafficClass::for_path(path),
            abort: CancellationToken::new(),
            last_packet: AtomicU32::new(0),
            window: Semaphore::new(WINDOW as usize),
            requests: self.clone(),
        });
        self.write().insert(request_id, Arc::downgrade(&request));
        request
    }

    /// The request `request_id`, if it is being answered.
    pub fn get(&self, request_id: u64) -> Option<Arc<InFlight>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&request_id)
            .and_then(Weak::upgrade)
    }

    /// Stops answering every request, such as when the connection they came
    /// through is gone.
    pub fn abort_all(&self) {
        let requests = self
            .0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>();
        for request in &requests {
            request.abort.cancel();
        }
    }

    /// How many requests are being answered.
    pub fn len(&self) -> usize {
        self.0.read().unwrap_or_else(PoisonError::into_inner).len()
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn a_request_is_forgotten_with_its_last_user() {
        let requests = InFlightRequests::default();
        let request = requests.add(7, "files/media");
        let packet = requests.get(7).unwrap();
        assert_eq!(packet.class, TrafficClass::Audio);

        drop(request);
        assert_eq!(requests.len(), 1);
        drop(packet);
        assert_eq!(requests.len(), 0);
        assert!(requests.get(7).is_none());
    }

    #[test]
    fn an_old_request_does_not_take_a_new_one_with_the_same_id_along() {
        let requests = InFlightRequests::default();
        let old = requests.add(7, "a");
        let new = requests.add(7, "b");

        drop(old);

        assert!(Arc::ptr_eq(&requests.get(7).unwrap(), &new));
    }

    #[test]
    fn aborting_all_reaches_every_request() {
        let requests = InFlightRequests::default();
        let (a, b) = (requests.add(1, "a"), requests.add(2, "b"));

        requests.abort_all();

        assert!(a.abort.is_cancelled());
        assert!(b.abort.is_cancelled());
        // They are only gone once they have stopped.
        assert_eq!(requests.len(), 2);
    }
}
