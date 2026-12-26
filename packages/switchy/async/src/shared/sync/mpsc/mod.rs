//! Multi-producer, single-consumer channel implementation for simulator runtime.
//!
//! This module provides MPSC channels with deterministic execution for testing.

use std::task::{Context, Poll};

use super::chan as mpsc;

/// Tokio's `mpsc` API: [`channel`] (bounded; its halves are [`BoundedSender`] and
/// [`BoundedReceiver`]) and [`unbounded_channel`]. Unlike [`bounded`] and this module's
/// [`Sender`] and [`Receiver`], they are no switch points of the simulator's faults.
pub use super::chan::{
    OwnedPermit, Permit, Receiver as BoundedReceiver, Sender as BoundedSender, UnboundedReceiver,
    UnboundedSender, WeakSender as WeakBoundedSender, WeakUnboundedSender, channel, error,
    unbounded_channel,
};

/// Capacity-limited async channels without blocking or implicit timer operations.
pub mod bounded {
    pub use crate::bounded::*;
}

/// Receiving end of an MPSC channel.
///
/// This wraps the underlying runtime's unbounded receiver and provides a consistent
/// API for receiving values from multiple senders. Values are received in FIFO order.
#[derive(Debug)]
pub struct Receiver<T> {
    inner: mpsc::UnboundedReceiver<T>,
}

/// Sending end of an MPSC channel.
///
/// This wraps the underlying runtime's unbounded sender and can be cloned to create
/// multiple producers for a single consumer. The channel remains open as long as at
/// least one sender exists.
#[derive(Debug)]
pub struct Sender<T> {
    inner: mpsc::UnboundedSender<T>,
}

/// Error returned when receiving from a channel fails.
#[derive(Debug, Clone, switchy_error_derive::Error)]
pub enum RecvError {
    /// All senders have been dropped.
    #[error("Disconnected")]
    Disconnected,
}

/// Error returned when trying to receive from a channel without blocking.
#[derive(Debug, Clone, switchy_error_derive::Error)]
pub enum TryRecvError {
    /// The channel is currently empty.
    #[error("Empty")]
    Empty,
    /// All senders have been dropped.
    #[error("Disconnected")]
    Disconnected,
}

/// Error returned when receiving from a channel with a timeout.
#[derive(Debug, Clone, switchy_error_derive::Error)]
pub enum RecvTimeoutError {
    /// The timeout expired before a value was received.
    #[error("Timeout")]
    Timeout,
    /// All senders have been dropped.
    #[error("Disconnected")]
    Disconnected,
}

impl From<mpsc::error::TryRecvError> for TryRecvError {
    fn from(err: mpsc::error::TryRecvError) -> Self {
        match err {
            mpsc::error::TryRecvError::Empty => Self::Empty,
            mpsc::error::TryRecvError::Disconnected => Self::Disconnected,
        }
    }
}

impl From<RecvError> for TryRecvError {
    fn from(_: RecvError) -> Self {
        Self::Disconnected
    }
}

impl From<RecvTimeoutError> for TryRecvError {
    fn from(_: RecvTimeoutError) -> Self {
        Self::Disconnected
    }
}

impl From<RecvTimeoutError> for RecvError {
    fn from(_: RecvTimeoutError) -> Self {
        Self::Disconnected
    }
}

impl From<RecvError> for RecvTimeoutError {
    fn from(_: RecvError) -> Self {
        Self::Disconnected
    }
}

impl<T> Receiver<T> {
    /// Receive a value, blocking until one is available.
    ///
    /// # Errors
    ///
    /// * Returns `RecvError::Disconnected` if all senders have been dropped
    pub fn recv(&mut self) -> Result<T, RecvError> {
        self.inner.blocking_recv().ok_or(RecvError::Disconnected)
    }

    /// Try to receive a value without blocking.
    ///
    /// # Errors
    ///
    /// * Returns `TryRecvError::Empty` if no data is available
    /// * Returns `TryRecvError::Disconnected` if all senders have been dropped
    pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
        Ok(self.inner.try_recv()?)
    }

    /// Receive a value with a timeout.
    ///
    /// # Errors
    ///
    /// * Returns `RecvTimeoutError::Timeout` if timeout expires
    /// * Returns `RecvTimeoutError::Disconnected` if all senders have been dropped
    pub fn recv_timeout(&mut self, timeout: std::time::Duration) -> Result<T, RecvTimeoutError> {
        crate::runtime::Handle::current().block_on(self.recv_timeout_async(timeout))
    }

    /// Receive a value with a timeout.
    ///
    /// # Errors
    ///
    /// * Returns `RecvTimeoutError::Timeout` if timeout expires
    /// * Returns `RecvTimeoutError::Disconnected` if all senders have been dropped
    pub async fn recv_timeout_async(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<T, RecvTimeoutError> {
        // The backend's sleep (present without the `time` feature too).
        #[cfg(switchy_injected)]
        use crate::injected::time::sleep;
        #[cfg(all(not(feature = "simulator"), not(switchy_injected)))]
        use crate::native::time::sleep;
        #[cfg(feature = "simulator")]
        use crate::simulator::time::sleep;

        let mut recv = std::pin::pin!(self.recv_async());
        let mut timer = std::pin::pin!(sleep(timeout));
        std::future::poll_fn(|cx| {
            if let Poll::Ready(result) = recv.as_mut().poll(cx) {
                return Poll::Ready(Ok(result?));
            }
            if timer.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(RecvTimeoutError::Timeout));
            }
            Poll::Pending
        })
        .await
    }

    /// Poll to receive a value (for async contexts).
    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        if crate::shared::faults::spurious_pending_now(cx, || {
            !self.inner.is_empty() || self.inner.is_closed()
        }) {
            return Poll::Pending;
        }
        self.inner.poll_recv(cx)
    }

    /// Receive a value by polling the channel in an async context.
    ///
    /// # Errors
    ///
    /// * Returns `RecvError::Disconnected` if all senders have been dropped
    pub async fn recv_async(&mut self) -> Result<T, RecvError> {
        let inner = &mut self.inner;
        crate::shared::faults::spurious_point(move || !inner.is_empty() || inner.is_closed()).await;
        self.inner.recv().await.ok_or(RecvError::Disconnected)
    }
}

// impl<T> Clone for Receiver<T> {
//     fn clone(&self) -> Self {
//         Self {
//             inner: self.inner.clone(),
//         }
//     }
// }

/// Error returned when sending to a channel fails.
#[derive(switchy_error_derive::Error)]
pub enum SendError<T> {
    /// The receiver has been dropped.
    #[error("Disconnected")]
    Disconnected(T),
}

impl<T> std::fmt::Debug for SendError<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disconnected(_t) => f
                .debug_tuple("SendError::Disconnected")
                .finish_non_exhaustive(),
        }
    }
}

impl<T> From<mpsc::error::SendError<T>> for SendError<T> {
    fn from(e: mpsc::error::SendError<T>) -> Self {
        Self::Disconnected(e.0)
    }
}

/// Error returned when trying to send to a channel without blocking.
#[derive(switchy_error_derive::Error)]
pub enum TrySendError<T> {
    /// The channel is full.
    #[error("Full")]
    Full(T),
    /// The receiver has been dropped.
    #[error("Disconnected")]
    Disconnected(T),
}

impl<T> std::fmt::Debug for TrySendError<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full(_t) => f.debug_tuple("TrySendError::Full").finish_non_exhaustive(),
            Self::Disconnected(_t) => f
                .debug_tuple("TrySendError::Disconnected")
                .finish_non_exhaustive(),
        }
    }
}

impl<T> From<mpsc::error::TrySendError<T>> for TrySendError<T> {
    fn from(err: mpsc::error::TrySendError<T>) -> Self {
        match err {
            mpsc::error::TrySendError::Full(t) => Self::Full(t),
            mpsc::error::TrySendError::Closed(t) => Self::Disconnected(t),
        }
    }
}

impl<T> From<SendError<T>> for TrySendError<T> {
    fn from(e: SendError<T>) -> Self {
        match e {
            SendError::Disconnected(t) => Self::Disconnected(t),
        }
    }
}

impl<T> From<mpsc::error::SendError<T>> for TrySendError<T> {
    fn from(e: mpsc::error::SendError<T>) -> Self {
        match e {
            mpsc::error::SendError(t) => Self::Disconnected(t),
        }
    }
}

impl<T> Sender<T> {
    /// Send a value, blocking if the channel is full.
    ///
    /// # Errors
    ///
    /// * Returns `SendError` if all receivers have been dropped
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        Ok(self.inner.send(value)?)
    }

    /// Send a value asynchronously.
    ///
    /// # Errors
    ///
    /// * Returns `SendError` if all receivers have been dropped
    pub async fn send_async(&self, value: T) -> Result<(), SendError<T>> {
        std::future::ready(self.inner.send(value).map_err(Into::into)).await
    }

    /// Try to send a value without blocking.
    ///
    /// # Errors
    ///
    /// * Returns `TrySendError::Full` if the channel is at capacity
    /// * Returns `TrySendError::Disconnected` if all receivers have been dropped
    pub fn try_send(&self, value: T) -> Result<(), TrySendError<T>> {
        Ok(self.inner.send(value)?)
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

/// Create an unbounded channel.
#[must_use]
pub fn unbounded<T>() -> (Sender<T>, Receiver<T>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (Sender { inner: tx }, Receiver { inner: rx })
}

// /// Create a bounded channel.
// #[must_use]
// pub fn bounded<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
//     let (tx, rx) = mpsc::channel(capacity);
//     (Sender { inner: tx }, Receiver { inner: rx })
// }

#[cfg(all(test, feature = "simulator"))]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_unbounded_channel_send_and_try_recv() {
        let (tx, mut rx) = unbounded::<i32>();

        // Send a value
        tx.send(42).unwrap();

        // Try to receive it
        let value = rx.try_recv().unwrap();
        assert_eq!(value, 42);
    }

    #[test_log::test]
    fn test_unbounded_channel_try_recv_empty() {
        let (_tx, mut rx) = unbounded::<i32>();

        // Should return Empty error when no messages
        let result = rx.try_recv();
        assert!(matches!(result, Err(TryRecvError::Empty)));
    }

    #[test_log::test]
    fn test_unbounded_channel_try_recv_disconnected() {
        let (tx, mut rx) = unbounded::<i32>();

        // Drop the sender
        drop(tx);

        // Should return Disconnected error
        let result = rx.try_recv();
        assert!(matches!(result, Err(TryRecvError::Disconnected)));
    }

    #[test_log::test]
    fn test_sender_send_after_receiver_dropped() {
        let (tx, rx) = unbounded::<i32>();

        // Drop the receiver
        drop(rx);

        // Should return Disconnected error
        let result = tx.send(42);
        assert!(matches!(result, Err(SendError::Disconnected(42))));
    }

    #[test_log::test]
    fn test_sender_try_send() {
        let (tx, mut rx) = unbounded::<i32>();

        // try_send should work like send for unbounded
        tx.try_send(100).unwrap();

        let value = rx.try_recv().unwrap();
        assert_eq!(value, 100);
    }

    #[test_log::test]
    fn test_sender_clone() {
        let (tx1, mut rx) = unbounded::<i32>();
        let tx2 = tx1.clone();

        tx1.send(1).unwrap();
        tx2.send(2).unwrap();

        // Order is preserved - FIFO
        assert_eq!(rx.try_recv().unwrap(), 1);
        assert_eq!(rx.try_recv().unwrap(), 2);
    }

    #[test_log::test]
    fn test_multiple_messages() {
        let (tx, mut rx) = unbounded::<String>();

        tx.send("first".to_string()).unwrap();
        tx.send("second".to_string()).unwrap();
        tx.send("third".to_string()).unwrap();

        assert_eq!(rx.try_recv().unwrap(), "first");
        assert_eq!(rx.try_recv().unwrap(), "second");
        assert_eq!(rx.try_recv().unwrap(), "third");
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test_log::test(crate::internal_test(real_time))]
    async fn test_recv_async_success() {
        let (tx, mut rx) = unbounded::<i32>();

        tx.send(42).unwrap();

        let result = rx.recv_async().await;
        assert_eq!(result.unwrap(), 42);
    }

    #[test_log::test(crate::internal_test(real_time))]
    async fn test_recv_async_disconnected() {
        let (tx, mut rx) = unbounded::<i32>();

        // Drop sender
        drop(tx);

        let result = rx.recv_async().await;
        assert!(matches!(result, Err(RecvError::Disconnected)));
    }

    #[test_log::test(crate::internal_test(real_time))]
    async fn test_send_async() {
        let (tx, mut rx) = unbounded::<i32>();

        tx.send_async(99).await.unwrap();

        let value = rx.try_recv().unwrap();
        assert_eq!(value, 99);
    }

    #[test_log::test(crate::internal_test(real_time))]
    async fn test_recv_timeout_async_success() {
        let (tx, mut rx) = unbounded::<i32>();

        tx.send(123).unwrap();

        let result = rx
            .recv_timeout_async(std::time::Duration::from_millis(100))
            .await;
        assert_eq!(result.unwrap(), 123);
    }

    #[test_log::test(crate::internal_test(real_time))]
    async fn test_recv_timeout_async_timeout() {
        let (_tx, mut rx) = unbounded::<i32>();

        let result = rx
            .recv_timeout_async(std::time::Duration::from_millis(10))
            .await;
        assert!(matches!(result, Err(RecvTimeoutError::Timeout)));
    }

    #[test_log::test(crate::internal_test(real_time))]
    async fn test_recv_timeout_async_disconnected() {
        let (tx, mut rx) = unbounded::<i32>();

        // Drop sender
        drop(tx);

        let result = rx
            .recv_timeout_async(std::time::Duration::from_millis(100))
            .await;
        assert!(matches!(result, Err(RecvTimeoutError::Disconnected)));
    }

    #[test_log::test]
    fn test_try_send_disconnected() {
        let (tx, rx) = unbounded::<i32>();

        // Drop the receiver
        drop(rx);

        // Should return Disconnected error
        let result = tx.try_send(42);
        assert!(matches!(result, Err(TrySendError::Disconnected(42))));
    }
}
