//! Multi-producer, single-consumer channels with Tokio's `mpsc` API: bounded ([`channel`]) and
//! unbounded ([`unbounded_channel`]).
//!
//! One lock guards each channel's queue. A bounded channel hands out its capacity as permits, in
//! the order senders asked for them: a receive that frees a slot gives it to the oldest waiting
//! sender (or keeps it if none waits), so senders are served first in, first out. The receiver
//! is woken by each send into an empty queue it waits on, and by the last sender going away.

use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
};

use crate::shared::waiters::{Waiters, wake};

/// Channel error types, as `tokio::sync::mpsc::error`.
pub mod error {
    use std::fmt;

    /// The receiver is gone; the value is returned.
    #[derive(PartialEq, Eq, Clone, Copy)]
    pub struct SendError<T>(pub T);

    impl<T> fmt::Debug for SendError<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("SendError").finish_non_exhaustive()
        }
    }

    impl<T> fmt::Display for SendError<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("channel closed")
        }
    }

    impl<T> std::error::Error for SendError<T> {}

    /// Why [`try_send`](super::Sender::try_send) failed; the value is returned.
    #[derive(PartialEq, Eq, Clone, Copy)]
    pub enum TrySendError<T> {
        /// The channel is full.
        Full(T),
        /// The receiver is gone.
        Closed(T),
    }

    impl<T> TrySendError<T> {
        /// The value that was not sent.
        pub fn into_inner(self) -> T {
            match self {
                Self::Full(v) | Self::Closed(v) => v,
            }
        }
    }

    impl<T> fmt::Debug for TrySendError<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Full(_) => f.write_str("Full(..)"),
                Self::Closed(_) => f.write_str("Closed(..)"),
            }
        }
    }

    impl<T> fmt::Display for TrySendError<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Full(_) => f.write_str("no available capacity"),
                Self::Closed(_) => f.write_str("channel closed"),
            }
        }
    }

    impl<T> std::error::Error for TrySendError<T> {}

    impl<T> From<SendError<T>> for TrySendError<T> {
        fn from(e: SendError<T>) -> Self {
            Self::Closed(e.0)
        }
    }

    /// Why a timed send failed; the value is returned.
    #[derive(PartialEq, Eq, Clone, Copy)]
    pub enum SendTimeoutError<T> {
        /// The timeout expired first.
        Timeout(T),
        /// The receiver is gone.
        Closed(T),
    }

    impl<T> fmt::Debug for SendTimeoutError<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Timeout(_) => f.write_str("Timeout(..)"),
                Self::Closed(_) => f.write_str("Closed(..)"),
            }
        }
    }

    impl<T> fmt::Display for SendTimeoutError<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Timeout(_) => f.write_str("timed out waiting on send operation"),
                Self::Closed(_) => f.write_str("channel closed"),
            }
        }
    }

    impl<T> std::error::Error for SendTimeoutError<T> {}

    /// Why [`try_recv`](super::Receiver::try_recv) returned nothing.
    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    pub enum TryRecvError {
        /// Nothing is queued now.
        Empty,
        /// Nothing is queued and no sender is left.
        Disconnected,
    }

    impl fmt::Display for TryRecvError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Empty => f.write_str("receiving on an empty channel"),
                Self::Disconnected => f.write_str("receiving on a closed channel"),
            }
        }
    }

    impl std::error::Error for TryRecvError {}

    /// The channel is closed.
    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    pub struct RecvError(pub ());

    impl fmt::Display for RecvError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("receiving on a closed channel")
        }
    }

    impl std::error::Error for RecvError {}
}

use error::{SendError, TryRecvError, TrySendError};

/// A sender waiting for capacity.
struct SendWaiter {
    waker: Option<Waker>,
    /// A permit was handed to it.
    granted: bool,
}

struct State<T> {
    queue: VecDeque<T>,
    /// The capacity of a bounded channel.
    bound: Option<usize>,
    /// Free slots of a bounded channel (not queued, not reserved, not handed to a waiter).
    permits: usize,
    /// Permits handed out and not yet used or returned.
    reserved: usize,
    /// Senders waiting for a permit, oldest first.
    send_waiters: BTreeMap<u64, SendWaiter>,
    next_waiter: u64,
    receiver_waker: Option<Waker>,
    /// The receiver closed the channel or is gone.
    receiver_closed: bool,
    /// The receiver is gone (queued values are dropped).
    receiver_dropped: bool,
    senders: usize,
    /// Tasks waiting in [`Sender::closed`].
    closed_waiters: Waiters,
}

impl<T> State<T> {
    /// Return one permit: to the oldest waiting sender, else to the pool. Returns the waker to
    /// wake once the lock is released.
    fn release_permit(&mut self) -> Option<Waker> {
        if !self.receiver_closed
            && let Some(waiter) = self.send_waiters.values_mut().find(|w| !w.granted)
        {
            waiter.granted = true;
            self.reserved += 1;
            return waiter.waker.take();
        }
        self.permits += 1;
        None
    }

    fn take_wakers_on_close(&mut self) -> Vec<Waker> {
        let mut wakers: Vec<Waker> = self
            .send_waiters
            .values_mut()
            .filter(|w| !w.granted)
            .filter_map(|w| w.waker.take())
            .collect();
        wakers.extend(self.closed_waiters.take());
        wakers
    }

    fn is_finished(&self) -> bool {
        self.queue.is_empty() && (self.senders == 0 || self.receiver_closed) && self.reserved == 0
    }
}

struct Chan<T> {
    state: Mutex<State<T>>,
}

impl<T> Chan<T> {
    fn new(bound: Option<usize>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                bound,
                permits: bound.unwrap_or(0),
                reserved: 0,
                send_waiters: BTreeMap::new(),
                next_waiter: 0,
                receiver_waker: None,
                receiver_closed: false,
                receiver_dropped: false,
                senders: 1,
                closed_waiters: Waiters::new(),
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `value` (the caller holds a permit, or the channel is unbounded) and wake the
    /// receiver.
    fn push(mut state: MutexGuard<'_, State<T>>, value: T) {
        if state.receiver_dropped {
            drop(state);
            drop(value);
            return;
        }
        state.queue.push_back(value);
        let waker = state.receiver_waker.take();
        drop(state);
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn add_sender(&self) {
        self.state().senders += 1;
    }

    /// Count one more sender, unless the last one is gone.
    fn upgrade_sender(&self) -> bool {
        let mut state = self.state();
        if state.senders == 0 {
            return false;
        }
        state.senders += 1;
        true
    }

    fn drop_sender(&self) {
        let mut state = self.state();
        state.senders -= 1;
        let waker = if state.senders == 0 {
            state.receiver_waker.take()
        } else {
            None
        };
        drop(state);
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn poll_recv(&self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let mut state = self.state();
        if let Some(value) = state.queue.pop_front() {
            let waker = if state.bound.is_some() {
                state.release_permit()
            } else {
                None
            };
            drop(state);
            if let Some(waker) = waker {
                waker.wake();
            }
            return Poll::Ready(Some(value));
        }
        if state.is_finished() {
            return Poll::Ready(None);
        }
        match &mut state.receiver_waker {
            Some(waker) if waker.will_wake(cx.waker()) => {}
            slot => *slot = Some(cx.waker().clone()),
        }
        Poll::Pending
    }

    fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut state = self.state();
        if let Some(value) = state.queue.pop_front() {
            let waker = if state.bound.is_some() {
                state.release_permit()
            } else {
                None
            };
            drop(state);
            if let Some(waker) = waker {
                waker.wake();
            }
            return Ok(value);
        }
        if state.is_finished() {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }

    fn close(&self) {
        let mut state = self.state();
        if state.receiver_closed {
            return;
        }
        state.receiver_closed = true;
        let wakers = state.take_wakers_on_close();
        drop(state);
        wake(wakers);
    }

    fn drop_receiver(&self) {
        let mut state = self.state();
        state.receiver_closed = true;
        state.receiver_dropped = true;
        let queued = std::mem::take(&mut state.queue);
        let own_waker = state.receiver_waker.take();
        let wakers = state.take_wakers_on_close();
        drop(state);
        drop(own_waker);
        wake(wakers);
        drop(queued);
    }

    /// Take a permit now, if one is free and no sender waits ahead.
    fn try_acquire(&self) -> Result<(), TrySendError<()>> {
        let mut state = self.state();
        if state.receiver_closed {
            return Err(TrySendError::Closed(()));
        }
        if state.permits > 0 && state.send_waiters.values().all(|w| w.granted) {
            state.permits -= 1;
            state.reserved += 1;
            Ok(())
        } else {
            Err(TrySendError::Full(()))
        }
    }

    /// Give back a reserved permit without sending.
    fn return_permit(&self) {
        let mut state = self.state();
        state.reserved -= 1;
        let waker = state.release_permit();
        let finished = state.is_finished().then(|| state.receiver_waker.take());
        drop(state);
        if let Some(waker) = waker {
            waker.wake();
        }
        if let Some(Some(waker)) = finished {
            waker.wake();
        }
    }

    /// Send with a reserved permit.
    fn send_reserved(&self, value: T) {
        let mut state = self.state();
        state.reserved -= 1;
        Self::push(state, value);
    }
}

/// Waits for a permit of a bounded channel, in line with the other senders.
struct Acquire<'a, T> {
    chan: &'a Chan<T>,
    waiter: Option<u64>,
}

impl<T> Acquire<'_, T> {
    fn poll_acquire(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), SendError<()>>> {
        let mut state = self.chan.state();
        if let Some(id) = self.waiter {
            let granted = state.send_waiters.get(&id).is_some_and(|w| w.granted);
            if granted {
                state.send_waiters.remove(&id);
                self.waiter = None;
                return Poll::Ready(Ok(()));
            }
            if state.receiver_closed {
                state.send_waiters.remove(&id);
                self.waiter = None;
                return Poll::Ready(Err(SendError(())));
            }
            if let Some(w) = state.send_waiters.get_mut(&id) {
                w.waker = Some(cx.waker().clone());
            }
            return Poll::Pending;
        }
        if state.receiver_closed {
            return Poll::Ready(Err(SendError(())));
        }
        if state.permits > 0 && state.send_waiters.values().all(|w| w.granted) {
            state.permits -= 1;
            state.reserved += 1;
            return Poll::Ready(Ok(()));
        }
        let id = state.next_waiter;
        state.next_waiter += 1;
        state.send_waiters.insert(
            id,
            SendWaiter {
                waker: Some(cx.waker().clone()),
                granted: false,
            },
        );
        self.waiter = Some(id);
        Poll::Pending
    }
}

impl<T> Drop for Acquire<'_, T> {
    fn drop(&mut self) {
        let Some(id) = self.waiter else {
            return;
        };
        let mut state = self.chan.state();
        if state.send_waiters.remove(&id).is_some_and(|w| w.granted) {
            // A permit was handed to us after all; pass it on.
            state.reserved -= 1;
            let waker = state.release_permit();
            drop(state);
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }
}

/// Creates a bounded channel holding at most `buffer` values.
///
/// # Panics
///
/// * If `buffer` is 0
#[must_use]
pub fn channel<T>(buffer: usize) -> (Sender<T>, Receiver<T>) {
    assert!(buffer > 0, "mpsc bounded channel requires buffer > 0");
    let chan = Chan::new(Some(buffer));
    (
        Sender {
            chan: Arc::clone(&chan),
        },
        Receiver { chan },
    )
}

/// Creates an unbounded channel.
#[must_use]
pub fn unbounded_channel<T>() -> (UnboundedSender<T>, UnboundedReceiver<T>) {
    let chan = Chan::new(None);
    (
        UnboundedSender {
            chan: Arc::clone(&chan),
        },
        UnboundedReceiver { chan },
    )
}

/// Sends values to a bounded channel.
pub struct Sender<T> {
    chan: Arc<Chan<T>>,
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.chan.add_sender();
        Self {
            chan: Arc::clone(&self.chan),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        self.chan.drop_sender();
    }
}

impl<T> fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sender").finish_non_exhaustive()
    }
}

impl<T> Sender<T> {
    /// Sends `value`, waiting for capacity.
    ///
    /// # Errors
    ///
    /// * Returns the value if the receiver closed
    pub async fn send(&self, value: T) -> Result<(), SendError<T>> {
        match self.reserve().await {
            Ok(permit) => {
                permit.send(value);
                Ok(())
            }
            Err(_) => Err(SendError(value)),
        }
    }

    /// Sends `value` if there is capacity now.
    ///
    /// # Errors
    ///
    /// * [`TrySendError::Full`] or [`TrySendError::Closed`], with the value
    pub fn try_send(&self, value: T) -> Result<(), TrySendError<T>> {
        match self.chan.try_acquire() {
            Ok(()) => {
                self.chan.send_reserved(value);
                Ok(())
            }
            Err(TrySendError::Full(())) => Err(TrySendError::Full(value)),
            Err(TrySendError::Closed(())) => Err(TrySendError::Closed(value)),
        }
    }

    /// Sends `value` from synchronous code, blocking the thread until there is capacity.
    ///
    /// # Errors
    ///
    /// * Returns the value if the receiver closed
    pub fn blocking_send(&self, value: T) -> Result<(), SendError<T>> {
        super::blocking::block_on(super::blocking::Wait::Lock, self.send(value))
    }

    /// Waits for a slot and reserves it.
    ///
    /// # Errors
    ///
    /// * If the receiver closed
    pub async fn reserve(&self) -> Result<Permit<'_, T>, SendError<()>> {
        let mut acquire = Acquire {
            chan: &self.chan,
            waiter: None,
        };
        std::future::poll_fn(|cx| acquire.poll_acquire(cx)).await?;
        Ok(Permit {
            chan: &self.chan,
            used: false,
        })
    }

    /// Reserves a slot if one is free now.
    ///
    /// # Errors
    ///
    /// * [`TrySendError::Full`] or [`TrySendError::Closed`]
    pub fn try_reserve(&self) -> Result<Permit<'_, T>, TrySendError<()>> {
        self.chan.try_acquire()?;
        Ok(Permit {
            chan: &self.chan,
            used: false,
        })
    }

    /// Waits for a slot and reserves it, owning this sender.
    ///
    /// # Errors
    ///
    /// * Returns the sender if the receiver closed
    pub async fn reserve_owned(self) -> Result<OwnedPermit<T>, SendError<()>> {
        let mut acquire = Acquire {
            chan: &self.chan,
            waiter: None,
        };
        std::future::poll_fn(|cx| acquire.poll_acquire(cx)).await?;
        drop(acquire);
        Ok(OwnedPermit { sender: Some(self) })
    }

    /// Free slots now (not counting reserved ones).
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.chan.state().permits
    }

    /// The channel's capacity.
    #[must_use]
    pub fn max_capacity(&self) -> usize {
        self.chan.state().bound.unwrap_or(usize::MAX)
    }

    /// Whether the receiver closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.chan.state().receiver_closed
    }

    /// Whether `other` sends to the same channel.
    #[must_use]
    pub fn same_channel(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.chan, &other.chan)
    }

    /// Waits until the receiver closes.
    pub async fn closed(&self) {
        closed(&self.chan).await;
    }
}

async fn closed<T>(chan: &Chan<T>) {
    let mut slot = None;
    std::future::poll_fn(|cx| {
        let mut state = chan.state();
        if state.receiver_closed {
            state.closed_waiters.remove(slot.take());
            return Poll::Ready(());
        }
        state.closed_waiters.register(&mut slot, cx.waker());
        Poll::Pending
    })
    .await;
}

/// A reserved slot of a bounded channel ([`Sender::reserve`]).
pub struct Permit<'a, T> {
    chan: &'a Chan<T>,
    used: bool,
}

impl<T> Permit<'_, T> {
    /// Sends `value` in the reserved slot.
    pub fn send(mut self, value: T) {
        self.used = true;
        self.chan.send_reserved(value);
    }
}

impl<T> Drop for Permit<'_, T> {
    fn drop(&mut self) {
        if !self.used {
            self.chan.return_permit();
        }
    }
}

impl<T> fmt::Debug for Permit<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Permit").finish_non_exhaustive()
    }
}

/// A reserved slot of a bounded channel that owns its sender ([`Sender::reserve_owned`]).
pub struct OwnedPermit<T> {
    sender: Option<Sender<T>>,
}

impl<T> OwnedPermit<T> {
    /// Sends `value` in the reserved slot and returns the sender.
    ///
    /// # Panics
    ///
    /// * Never: the sender is only taken here and in [`Self::release`]
    #[must_use]
    pub fn send(mut self, value: T) -> Sender<T> {
        let sender = self.sender.take().expect("permit holds its sender");
        sender.chan.send_reserved(value);
        sender
    }

    /// Gives the slot back without sending and returns the sender.
    ///
    /// # Panics
    ///
    /// * Never: the sender is only taken here and in [`Self::send`]
    #[must_use]
    pub fn release(mut self) -> Sender<T> {
        let sender = self.sender.take().expect("permit holds its sender");
        sender.chan.return_permit();
        sender
    }
}

impl<T> Drop for OwnedPermit<T> {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            sender.chan.return_permit();
        }
    }
}

impl<T> fmt::Debug for OwnedPermit<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedPermit").finish_non_exhaustive()
    }
}

/// Receives the values of a bounded channel.
pub struct Receiver<T> {
    chan: Arc<Chan<T>>,
}

impl<T> fmt::Debug for Receiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Receiver").finish_non_exhaustive()
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        self.chan.drop_receiver();
    }
}

macro_rules! receiver_methods {
    () => {
        /// Receives the next value, or `None` once the channel is closed and drained.
        pub async fn recv(&mut self) -> Option<T> {
            std::future::poll_fn(|cx| self.chan.poll_recv(cx)).await
        }

        /// Polls for the next value.
        pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
            self.chan.poll_recv(cx)
        }

        /// Receives a value if one is queued now.
        ///
        /// # Errors
        ///
        /// * [`TryRecvError::Empty`] or [`TryRecvError::Disconnected`]
        pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
            self.chan.try_recv()
        }

        /// Receives from synchronous code, blocking the thread until a value arrives.
        pub fn blocking_recv(&mut self) -> Option<T> {
            super::blocking::block_on(super::blocking::Wait::Recv, self.recv())
        }

        /// Receives up to `limit` queued values into `buffer`, waiting for at least one;
        /// returns how many (0 once closed and drained).
        pub async fn recv_many(&mut self, buffer: &mut Vec<T>, limit: usize) -> usize {
            if limit == 0 {
                return 0;
            }
            let Some(first) = self.recv().await else {
                return 0;
            };
            buffer.push(first);
            let mut count = 1;
            while count < limit {
                match self.try_recv() {
                    Ok(value) => {
                        buffer.push(value);
                        count += 1;
                    }
                    Err(_) => break,
                }
            }
            count
        }

        /// Closes the channel: no more sends, while queued values can still be received.
        pub fn close(&mut self) {
            self.chan.close();
        }

        /// Whether the channel is closed (receiver closed, or every sender gone).
        #[must_use]
        pub fn is_closed(&self) -> bool {
            let state = self.chan.state();
            state.receiver_closed || state.senders == 0
        }

        /// Whether no value is queued.
        #[must_use]
        pub fn is_empty(&self) -> bool {
            self.chan.state().queue.is_empty()
        }

        /// How many values are queued.
        #[must_use]
        pub fn len(&self) -> usize {
            self.chan.state().queue.len()
        }
    };
}

impl<T> Receiver<T> {
    receiver_methods!();

    /// The channel's capacity.
    #[must_use]
    pub fn max_capacity(&self) -> usize {
        self.chan.state().bound.unwrap_or(usize::MAX)
    }

    /// Free slots now.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.chan.state().permits
    }
}

/// Sends values to an unbounded channel.
pub struct UnboundedSender<T> {
    chan: Arc<Chan<T>>,
}

impl<T> Clone for UnboundedSender<T> {
    fn clone(&self) -> Self {
        self.chan.add_sender();
        Self {
            chan: Arc::clone(&self.chan),
        }
    }
}

impl<T> Drop for UnboundedSender<T> {
    fn drop(&mut self) {
        self.chan.drop_sender();
    }
}

impl<T> fmt::Debug for UnboundedSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnboundedSender").finish_non_exhaustive()
    }
}

impl<T> UnboundedSender<T> {
    /// Sends `value` without waiting.
    ///
    /// # Errors
    ///
    /// * Returns the value if the receiver closed
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        let state = self.chan.state();
        if state.receiver_closed {
            return Err(SendError(value));
        }
        Chan::push(state, value);
        Ok(())
    }

    /// Whether the receiver closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.chan.state().receiver_closed
    }

    /// Whether `other` sends to the same channel.
    #[must_use]
    pub fn same_channel(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.chan, &other.chan)
    }

    /// Waits until the receiver closes.
    pub async fn closed(&self) {
        closed(&self.chan).await;
    }
}

/// Receives the values of an unbounded channel.
pub struct UnboundedReceiver<T> {
    chan: Arc<Chan<T>>,
}

impl<T> fmt::Debug for UnboundedReceiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnboundedReceiver").finish_non_exhaustive()
    }
}

impl<T> Drop for UnboundedReceiver<T> {
    fn drop(&mut self) {
        self.chan.drop_receiver();
    }
}

impl<T> UnboundedReceiver<T> {
    receiver_methods!();
}

/// A [`Sender`] that does not keep its channel open: once every other sender is gone, the receiver
/// ends and [`upgrade`](Self::upgrade) returns nothing.
pub struct WeakSender<T> {
    chan: Arc<Chan<T>>,
}

impl<T> WeakSender<T> {
    /// The sender itself, while another one is left.
    #[must_use]
    pub fn upgrade(&self) -> Option<Sender<T>> {
        self.chan.upgrade_sender().then(|| Sender {
            chan: Arc::clone(&self.chan),
        })
    }
}

impl<T> Clone for WeakSender<T> {
    fn clone(&self) -> Self {
        Self {
            chan: Arc::clone(&self.chan),
        }
    }
}

impl<T> fmt::Debug for WeakSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakSender").finish_non_exhaustive()
    }
}

impl<T> Sender<T> {
    /// A sender that does not keep the channel open.
    #[must_use]
    pub fn downgrade(&self) -> WeakSender<T> {
        WeakSender {
            chan: Arc::clone(&self.chan),
        }
    }
}

/// An [`UnboundedSender`] that does not keep its channel open: once every other sender is gone, the receiver
/// ends and [`upgrade`](Self::upgrade) returns nothing.
pub struct WeakUnboundedSender<T> {
    chan: Arc<Chan<T>>,
}

impl<T> WeakUnboundedSender<T> {
    /// The sender itself, while another one is left.
    #[must_use]
    pub fn upgrade(&self) -> Option<UnboundedSender<T>> {
        self.chan.upgrade_sender().then(|| UnboundedSender {
            chan: Arc::clone(&self.chan),
        })
    }
}

impl<T> Clone for WeakUnboundedSender<T> {
    fn clone(&self) -> Self {
        Self {
            chan: Arc::clone(&self.chan),
        }
    }
}

impl<T> fmt::Debug for WeakUnboundedSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakUnboundedSender")
            .finish_non_exhaustive()
    }
}

impl<T> UnboundedSender<T> {
    /// A sender that does not keep the channel open.
    #[must_use]
    pub fn downgrade(&self) -> WeakUnboundedSender<T> {
        WeakUnboundedSender {
            chan: Arc::clone(&self.chan),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    use super::*;

    #[test]
    fn bounded_send_waits_for_room_and_is_served_in_order() {
        let (tx, mut rx) = channel::<u32>(1);
        let mut cx = Context::from_waker(Waker::noop());
        tx.try_send(0).unwrap();
        let mut first = pin!(tx.send(1));
        let mut second = pin!(tx.send(2));
        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        assert!(matches!(tx.try_send(9), Err(TrySendError::Full(9))));
        assert_eq!(rx.try_recv(), Ok(0));
        // The slot went to the oldest waiter.
        assert!(second.as_mut().poll(&mut cx).is_pending());
        assert!(matches!(first.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        assert_eq!(rx.try_recv(), Ok(1));
        assert!(matches!(second.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        assert_eq!(rx.try_recv(), Ok(2));
    }

    #[test]
    fn dropped_granted_waiter_passes_its_slot_on() {
        let (tx, mut rx) = channel::<u32>(1);
        let mut cx = Context::from_waker(Waker::noop());
        tx.try_send(0).unwrap();
        {
            let mut first = pin!(tx.send(1));
            assert!(first.as_mut().poll(&mut cx).is_pending());
            assert_eq!(rx.try_recv(), Ok(0));
        }
        assert!(tx.try_send(5).is_ok());
        assert_eq!(rx.try_recv(), Ok(5));
    }

    #[test]
    fn closing_drains_then_ends() {
        let (tx, mut rx) = unbounded_channel::<u32>();
        tx.send(1).unwrap();
        rx.close();
        assert!(tx.send(2).is_err());
        assert_eq!(rx.try_recv(), Ok(1));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    }

    #[test]
    fn last_sender_drop_ends_the_receiver() {
        let (tx, mut rx) = unbounded_channel::<u32>();
        let mut cx = Context::from_waker(Waker::noop());
        assert!(rx.poll_recv(&mut cx).is_pending());
        drop(tx);
        assert_eq!(rx.poll_recv(&mut cx), Poll::Ready(None));
    }

    #[test]
    fn a_weak_sender_keeps_nothing_open() {
        let (tx, mut rx) = channel::<u32>(1);
        let weak = tx.downgrade();
        weak.upgrade().unwrap().try_send(1).unwrap();
        assert_eq!(rx.try_recv(), Ok(1));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        let last = weak.upgrade().unwrap();
        drop(tx);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        drop(last);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
        assert!(weak.upgrade().is_none());

        let (tx, mut rx) = unbounded_channel::<u32>();
        let weak = tx.downgrade();
        weak.upgrade().unwrap().send(1).unwrap();
        drop(tx);
        assert_eq!(rx.try_recv(), Ok(1));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
        assert!(weak.upgrade().is_none());
    }
}
