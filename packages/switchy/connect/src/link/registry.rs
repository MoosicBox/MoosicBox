//! A connector's links, so an accepted channel finds the link it belongs to
//! and closing the connector closes them all.

use std::collections::BTreeMap;
use switchy_thread::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use switchy_thread::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use switchy_p2p::{CloseReason, PeerId};

use super::Link;
use super::core::LinkInner;
use super::queue::Queue;
use super::wire::LinkId;
use crate::backend::Session;

/// The most new links peers opened that may wait for
/// [`crate::Connector::accept`]; a peer asking for another is refused (it
/// sees the link refused as busy) until the application takes some.
pub const MAX_PENDING_LINKS: usize = 64;

/// The most raw sessions (channels for a protocol that is not a link one,
/// see [`crate::Connector::set_raw_protocols`]) that may wait for
/// [`crate::Connector::accept_raw`]; more are closed at once.
pub const MAX_PENDING_RAW: usize = 64;

/// What names a link: the peer, the protocol, its id, and whether this side
/// dialed it (a host linked to itself has both sides of one link).
pub type LinkKey = (PeerId, Vec<u8>, LinkId, bool);

/// The connector's links.
pub struct Registry {
    links: Mutex<BTreeMap<LinkKey, Weak<LinkInner>>>,
    /// New links peers opened, for [`crate::Connector::accept`].
    pub incoming: Queue<Link>,
    /// Raw sessions, for [`crate::Connector::accept_raw`].
    pub raw: Queue<Box<dyn Session>>,
    closed: AtomicBool,
    next_stable_id: AtomicU64,
}

impl Registry {
    /// An empty registry.
    // Not const: `Queue::new` is not, as `Notify::new` is const on the simulator only.
    pub fn new() -> Self {
        Self {
            links: Mutex::new(BTreeMap::new()),
            incoming: Queue::new(None),
            raw: Queue::new(None),
            closed: AtomicBool::new(false),
            next_stable_id: AtomicU64::new(1),
        }
    }

    /// A new link's id, unique within this connector.
    pub fn next_stable_id(&self) -> u64 {
        self.next_stable_id.fetch_add(1, Ordering::Relaxed)
    }

    fn links(&self) -> MutexGuard<'_, BTreeMap<LinkKey, Weak<LinkInner>>> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn key(link: &LinkInner) -> LinkKey {
        (link.peer, link.protocol.clone(), link.id, link.is_dialer())
    }

    /// Whether the connector closed.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// The live link named by `key`, if any.
    pub fn get(&self, key: &LinkKey) -> Option<Arc<LinkInner>> {
        if self.is_closed() {
            return None;
        }
        self.links()
            .get(key)
            .and_then(Weak::upgrade)
            .filter(|link| !link.is_closed())
    }

    /// The live link named by `key`, or the one `create` makes (then `true`).
    /// `None` when there is none and `create` makes none, or the connector
    /// closed.
    pub fn get_or_create(
        &self,
        key: &LinkKey,
        create: impl FnOnce() -> Option<Arc<LinkInner>>,
    ) -> Option<(Arc<LinkInner>, bool)> {
        if self.is_closed() {
            return None;
        }
        let mut links = self.links();
        if let Some(link) = links
            .get(key)
            .and_then(Weak::upgrade)
            .filter(|link| !link.is_closed())
        {
            return Some((link, false));
        }
        let link = create()?;
        links.retain(|_, link| link.strong_count() > 0);
        links.insert(key.clone(), Arc::downgrade(&link));
        drop(links);
        Some((link, true))
    }

    /// Track `link`.
    pub fn insert(&self, link: &Arc<LinkInner>) {
        let mut links = self.links();
        links.retain(|_, link| link.strong_count() > 0);
        links.insert(Self::key(link), Arc::downgrade(link));
    }

    /// Stop tracking `link`.
    pub fn remove(&self, link: &LinkInner) {
        let key = Self::key(link);
        let mut links = self.links();
        if links
            .get(&key)
            .is_some_and(|tracked| std::ptr::eq(tracked.as_ptr(), link))
        {
            links.remove(&key);
        }
    }

    /// The links still open, oldest first.
    pub fn live(&self) -> Vec<Arc<LinkInner>> {
        let mut links: Vec<Arc<LinkInner>> = self
            .links()
            .values()
            .filter_map(Weak::upgrade)
            .filter(|link| !link.is_closed())
            .collect();
        links.sort_by_key(|link| link.stable_id);
        links
    }

    /// Close every link, and stop handing out new ones.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.incoming.close();
        self.raw.close();
        let links: Vec<Arc<LinkInner>> = self.links().values().filter_map(Weak::upgrade).collect();
        for link in links {
            link.close(CloseReason::LocallyClosed, 0, b"connector closed");
        }
        self.links().clear();
    }
}
