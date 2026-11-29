//! Shared per-edge state: the negotiated format and attachable async taps.
//!
//! An async tap receives copies of everything crossing an edge on its own bounded queue,
//! readable from any thread or task. With [`TapPolicy::DropOldest`] (the default) a slow
//! reader loses the oldest items and never slows the pipeline; with [`TapPolicy::Block`]
//! the tap becomes part of backpressure (for lossless recording or exact counting).
//!
//! An edge with no taps costs one relaxed atomic load per item.

use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    task::{Context, Poll, Waker},
};

use moosicbox_audio_pipeline_models::{EdgeId, Format, NodeId, PipelineEvent, PortKind, QueueId};
use switchy_thread::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use crate::{
    buffer::{BlockPool, SharedBlock},
    events::EventBus,
    item::{ByteChunk, Data, EncodedPacket, StreamEvent},
    sync::{register, wake_all},
};

/// Where to attach a tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapPoint {
    /// The edge leaving this node.
    After(NodeId),
    /// The edge entering this node.
    Before(NodeId),
    /// This edge.
    Edge(EdgeId),
}

/// What a tap does when its reader falls behind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TapPolicy {
    /// Drop the oldest item (counted in [`Tap::dropped`]); never slows the pipeline.
    #[default]
    DropOldest,
    /// Wait for the reader: the pipeline runs at the tap's pace.
    Block,
}

/// How to attach a tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapOptions {
    /// Items buffered for the reader (at least 1).
    pub capacity: usize,
    /// What happens when the buffer is full.
    pub policy: TapPolicy,
}

impl Default for TapOptions {
    fn default() -> Self {
        Self {
            capacity: 64,
            policy: TapPolicy::DropOldest,
        }
    }
}

/// One item seen by a tap.
#[derive(Debug, Clone)]
pub enum TapItem {
    /// Decoded audio (a frozen copy).
    Pcm(SharedBlock),
    /// A compressed packet.
    Packet(EncodedPacket),
    /// Bytes.
    Bytes(ByteChunk),
    /// An in-band event.
    Event(StreamEvent),
}

struct ChannelState {
    items: VecDeque<TapItem>,
    closed: bool,
    wakers: Vec<Waker>,
}

struct Channel {
    options: TapOptions,
    state: Mutex<ChannelState>,
    readable: Condvar,
    writable: Condvar,
    dropped: AtomicU64,
}

impl Channel {
    fn lock(&self) -> MutexGuard<'_, ChannelState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_closed(&self) -> bool {
        self.lock().closed
    }

    fn offer(&self, item: TapItem) {
        let mut state = self.lock();
        if state.closed {
            return;
        }
        let capacity = self.options.capacity.max(1);
        match self.options.policy {
            TapPolicy::DropOldest => {
                if state.items.len() >= capacity {
                    state.items.pop_front();
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            TapPolicy::Block => {
                while state.items.len() >= capacity && !state.closed {
                    state = self
                        .writable
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                if state.closed {
                    return;
                }
            }
        }
        state.items.push_back(item);
        let mut wakers = std::mem::take(&mut state.wakers);
        drop(state);
        self.readable.notify_all();
        wake_all(&mut wakers);
    }

    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        let mut wakers = std::mem::take(&mut state.wakers);
        drop(state);
        self.readable.notify_all();
        self.writable.notify_all();
        wake_all(&mut wakers);
    }
}

/// The reading end of an async tap. Dropping it detaches the tap.
pub struct Tap {
    channel: Arc<Channel>,
}

impl std::fmt::Debug for Tap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tap")
            .field("options", &self.channel.options)
            .field("dropped", &self.dropped())
            .finish_non_exhaustive()
    }
}

impl Tap {
    /// Items dropped because the reader fell behind ([`TapPolicy::DropOldest`]).
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.channel.dropped.load(Ordering::Relaxed)
    }

    fn take(&self, state: &mut ChannelState) -> Option<TapItem> {
        let item = state.items.pop_front();
        if item.is_some() {
            self.channel.writable.notify_all();
        }
        item
    }

    /// The next item if one is ready.
    pub fn try_next(&mut self) -> Option<TapItem> {
        let mut state = self.channel.lock();
        self.take(&mut state)
    }

    /// Blocks for the next item; `None` once the pipeline ended and everything was read.
    pub fn next_blocking(&mut self) -> Option<TapItem> {
        let mut state = self.channel.lock();
        loop {
            if let Some(item) = self.take(&mut state) {
                return Some(item);
            }
            if state.closed {
                return None;
            }
            state = self
                .channel
                .readable
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Polls for the next item; see [`Tap::next_blocking`].
    pub fn poll_next(&mut self, cx: &Context<'_>) -> Poll<Option<TapItem>> {
        let mut state = self.channel.lock();
        if let Some(item) = self.take(&mut state) {
            return Poll::Ready(Some(item));
        }
        if state.closed {
            return Poll::Ready(None);
        }
        register(&mut state.wakers, cx.waker());
        Poll::Pending
    }

    /// The next item; `None` once the pipeline ended and everything was read.
    pub async fn next(&mut self) -> Option<TapItem> {
        std::future::poll_fn(|cx| self.poll_next(cx)).await
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        self.channel.close();
    }
}

/// State of one edge shared between the segment that runs it and the pipeline handle.
pub struct EdgeShared {
    /// The edge.
    pub id: EdgeId,
    from: AtomicU32,
    to: AtomicU32,
    /// What flows along it.
    pub kind: PortKind,
    /// The queue carrying it across segments, if it crosses one.
    pub queue: Option<QueueId>,
    format: Mutex<Option<Format>>,
    active: AtomicBool,
    taps: Mutex<Vec<Arc<Channel>>>,
    bus: Option<Arc<EventBus>>,
}

impl std::fmt::Debug for EdgeShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdgeShared")
            .field("id", &self.id)
            .field("from", &self.from())
            .field("to", &self.to())
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl EdgeShared {
    /// State for a new edge. Format changes are published on `bus`, if given.
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // the simulator's Mutex::new is not const
    pub fn new(
        id: EdgeId,
        from: NodeId,
        to: NodeId,
        kind: PortKind,
        queue: Option<QueueId>,
        bus: Option<Arc<EventBus>>,
    ) -> Self {
        Self {
            id,
            from: AtomicU32::new(from.0),
            to: AtomicU32::new(to.0),
            kind,
            queue,
            format: Mutex::new(None),
            active: AtomicBool::new(false),
            taps: Mutex::new(vec![]),
            bus,
        }
    }

    /// The upstream node.
    #[must_use]
    pub fn from(&self) -> NodeId {
        NodeId(self.from.load(Ordering::Acquire))
    }

    /// The downstream node.
    #[must_use]
    pub fn to(&self) -> NodeId {
        NodeId(self.to.load(Ordering::Acquire))
    }

    /// Reconnects the edge's upstream end (live editing).
    pub(crate) fn set_from(&self, node: NodeId) {
        self.from.store(node.0, Ordering::Release);
    }

    /// Reconnects the edge's downstream end (live editing).
    pub(crate) fn set_to(&self, node: NodeId) {
        self.to.store(node.0, Ordering::Release);
    }

    /// The negotiated format, once known.
    #[must_use]
    pub fn format(&self) -> Option<Format> {
        self.format
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_format(&self, format: &Format) {
        let mut current = self.format.lock().unwrap_or_else(PoisonError::into_inner);
        if current.as_ref() == Some(format) {
            return;
        }
        let first = current.is_none();
        *current = Some(format.clone());
        drop(current);
        if let Some(bus) = &self.bus {
            bus.publish(if first {
                PipelineEvent::FormatNegotiated {
                    edge: self.id,
                    format: format.clone(),
                }
            } else {
                PipelineEvent::FormatChanged {
                    edge: self.id,
                    format: format.clone(),
                }
            });
        }
    }

    /// Attaches a new async tap.
    pub fn attach(&self, options: TapOptions) -> Tap {
        let channel = Arc::new(Channel {
            options,
            state: Mutex::new(ChannelState {
                items: VecDeque::new(),
                closed: false,
                wakers: vec![],
            }),
            readable: Condvar::new(),
            writable: Condvar::new(),
            dropped: AtomicU64::new(0),
        });
        let mut taps = self.taps.lock().unwrap_or_else(PoisonError::into_inner);
        taps.push(Arc::clone(&channel));
        drop(taps);
        self.active.store(true, Ordering::Release);
        Tap { channel }
    }

    /// Moves every attached tap to `other` (when an edit removes this edge).
    pub(crate) fn transfer_taps_to(&self, other: &Self) {
        let taps = std::mem::take(&mut *self.taps.lock().unwrap_or_else(PoisonError::into_inner));
        self.active.store(false, Ordering::Release);
        if taps.is_empty() {
            return;
        }
        let mut target = other.taps.lock().unwrap_or_else(PoisonError::into_inner);
        target.extend(taps);
        drop(target);
        other.active.store(true, Ordering::Release);
    }

    /// Closes every tap (readers drain, then end).
    pub fn close_taps(&self) {
        let taps = std::mem::take(&mut *self.taps.lock().unwrap_or_else(PoisonError::into_inner));
        self.active.store(false, Ordering::Release);
        for tap in taps {
            tap.close();
        }
    }

    /// Whether any tap is attached (one relaxed load).
    #[must_use]
    pub fn has_taps(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub(crate) fn offer_data(&self, data: &Data, pool: &BlockPool) {
        let channels = self.live_channels();
        if channels.is_empty() {
            return;
        }
        let item = match data {
            Data::Pcm(block) => {
                let mut copy = pool.block(*block.spec(), block.frames(), block.pts());
                copy.samples_mut().copy_from_slice(block.samples());
                copy.set_epoch(block.epoch());
                copy.set_track(block.track());
                TapItem::Pcm(copy.into_shared())
            }
            Data::Packet(packet) => TapItem::Packet(packet.clone()),
            Data::Bytes(chunk) => TapItem::Bytes(chunk.clone()),
        };
        for channel in &channels {
            channel.offer(item.clone());
        }
    }

    pub(crate) fn offer_event(&self, event: &StreamEvent) {
        for channel in &self.live_channels() {
            channel.offer(TapItem::Event(event.clone()));
        }
    }

    fn live_channels(&self) -> Vec<Arc<Channel>> {
        let mut taps = self.taps.lock().unwrap_or_else(PoisonError::into_inner);
        taps.retain(|channel| !channel.is_closed());
        if taps.is_empty() {
            self.active.store(false, Ordering::Release);
        }
        taps.clone()
    }
}
