//! Datagram endpoints: a node's socket on the simulated network.

use std::{
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use switchy_time::Instant;

use crate::{Datagram, Error, MESSAGES, state, state::with_state};

/// A node's socket on the simulated network: it sends messages as the node and receives the
/// messages sent to it.
///
/// A node has at most one endpoint on each of its channels: [`Self::bind`] uses the first
/// channel, and closes an earlier endpoint there; [`Self::bind_channel`] is for transports with
/// ports. An endpoint stops
/// working ([`Error::NodeDown`]) once its node goes down, even after the node comes back up, so
/// a restarted node binds a new one. Dropping an endpoint unbinds it; messages arriving while
/// no endpoint is bound are dropped.
#[derive(Debug)]
pub struct Endpoint {
    node: String,
    channel: u32,
    incarnation: u64,
    binding: u64,
}

impl Endpoint {
    /// Bind an endpoint to `node`, closing any endpoint bound to it before.
    ///
    /// # Errors
    ///
    /// * [`Error::NodeDown`] if `node` is down
    pub fn bind(node: impl Into<String>) -> Result<Self, Error> {
        Self::bind_with(node.into(), MESSAGES, |_| Ok(()))
    }

    /// Bind an endpoint to `channel` of `node`, which no other may be bound to. It receives what
    /// is sent there with [`Self::send_to`]. [`Self::bind`]'s channel is 0.
    ///
    /// # Errors
    ///
    /// * [`Error::NodeDown`] if `node` is down
    /// * [`Error::InUse`] if another endpoint is bound to the channel
    pub fn bind_channel(node: impl Into<String>, channel: u32) -> Result<Self, Error> {
        let node = node.into();
        let wanted = node.clone();
        Self::bind_with(node, channel, |state| {
            if state.binding(&wanted, channel).is_some() {
                return Err(Error::InUse(wanted, channel));
            }
            Ok(())
        })
    }

    fn bind_with(
        node: String,
        channel: u32,
        check: impl FnOnce(&state::State) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let (binding, incarnation, wakers) = with_state(|state| {
            check(state)?;
            state.bind(&node, channel)
        })?;
        // Receivers of a replaced endpoint learn it is closed.
        for waker in wakers {
            waker.wake();
        }
        Ok(Self {
            node,
            channel,
            incarnation,
            binding,
        })
    }

    /// Bind an endpoint to the [current node](crate::current_node).
    ///
    /// # Errors
    ///
    /// * [`Error::Closed`] if no node is current
    /// * [`Error::NodeDown`] if the current node is down
    pub fn bind_current() -> Result<Self, Error> {
        let node = crate::current_node().ok_or_else(|| Error::Closed(String::new()))?;
        Self::bind(node)
    }

    /// The node this endpoint belongs to.
    #[must_use]
    pub fn node(&self) -> &str {
        &self.node
    }

    /// The channel this endpoint is bound to.
    #[must_use]
    pub const fn channel(&self) -> u32 {
        self.channel
    }

    /// Send `payload` to `to`; see [`crate::send`].
    ///
    /// # Errors
    ///
    /// * [`Error::NodeDown`] if this endpoint's node is down or crashed since it was bound
    /// * [`Error::Closed`] if another endpoint was bound to the node since
    pub fn send(&self, to: &str, payload: impl Into<Vec<u8>>) -> Result<(), Error> {
        self.send_to(to, MESSAGES, payload)
    }

    /// Send `payload` to `to`'s `channel`, subject to what [`crate::send`] is.
    ///
    /// # Errors
    ///
    /// * [`Error::NodeDown`] if this endpoint's node is down or crashed since it was bound
    /// * [`Error::Closed`] if another endpoint was bound to its channel since
    pub fn send_to(
        &self,
        to: &str,
        channel: u32,
        payload: impl Into<Vec<u8>>,
    ) -> Result<(), Error> {
        let payload = payload.into();
        let wakers = with_state(|state| {
            state.check_binding(&self.node, self.channel, self.incarnation, self.binding)?;
            state.send(&self.node, to, channel, payload)
        })?;
        for waker in wakers {
            waker.wake();
        }
        Ok(())
    }

    /// The next message that has arrived, if any, without waiting.
    ///
    /// # Errors
    ///
    /// * [`Error::NodeDown`] if this endpoint's node is down or crashed since it was bound
    /// * [`Error::Closed`] if another endpoint was bound to the node since
    pub fn try_recv(&self) -> Result<Option<Datagram>, Error> {
        with_state(|state| {
            state.check_binding(&self.node, self.channel, self.incarnation, self.binding)?;
            Ok(state.take(&self.node, self.channel))
        })
    }

    /// Poll for the next message; see [`Self::recv`].
    ///
    /// # Errors
    ///
    /// * Those of [`Self::try_recv`]
    pub fn poll_recv(&self, cx: &Context<'_>) -> Poll<Result<Datagram, Error>> {
        self.poll_until(cx, Instant::now(), None)
    }

    fn poll_until(
        &self,
        cx: &Context<'_>,
        now: Instant,
        deadline: Option<Instant>,
    ) -> Poll<Result<Datagram, Error>> {
        let (poll, wait) = with_state(|state| {
            if let Err(e) =
                state.check_binding(&self.node, self.channel, self.incarnation, self.binding)
            {
                return (Poll::Ready(Err(e)), None);
            }
            if let Some(message) = state.take(&self.node, self.channel) {
                return (Poll::Ready(Ok(message)), None);
            }
            if deadline.is_some_and(|deadline| now >= deadline) {
                return (Poll::Ready(Err(Error::Timeout)), None);
            }
            let arrival = state.next_arrival(&self.node, self.channel);
            let until = [arrival, deadline].into_iter().flatten().min();
            if until.is_none() || switchy_time::simulator::has_alarms() {
                // A sender, or a change of the network, wakes us.
                let node = state.node_mut(&self.node);
                let channel = node.channels.entry(self.channel).or_default();
                state::register(&mut channel.recv_wakers, cx.waker());
            }
            (Poll::Pending, until.map(Instant::remaining))
        });
        if let Some(wait) = wait {
            // Waiting for a time (a message's arrival or the deadline), like the simulator's
            // sleep.
            switchy_time::simulator::wake_in(wait, cx.waker());
        }
        poll
    }

    /// Wait for the next message, on the simulated clock.
    ///
    /// The future resolves to an error if the node goes down or the endpoint is replaced
    /// meanwhile (see [`Self::try_recv`]).
    pub const fn recv(&self) -> Recv<'_> {
        Recv {
            endpoint: self,
            deadline: None,
            timeout: None,
        }
    }

    /// Wait for the next message for at most `timeout` of simulated time.
    ///
    /// The future resolves to [`Error::Timeout`] if none arrives in time, and to the errors of
    /// [`Self::recv`].
    pub const fn recv_timeout(&self, timeout: Duration) -> Recv<'_> {
        Recv {
            endpoint: self,
            deadline: None,
            timeout: Some(timeout),
        }
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        with_state(|state| {
            if let Some(node) = state.nodes.get_mut(&self.node)
                && let Some(channel) = node.channels.get_mut(&self.channel)
                && channel.binding == Some(self.binding)
            {
                channel.binding = None;
            }
        });
    }
}

/// The future of [`Endpoint::recv`] and [`Endpoint::recv_timeout`].
#[derive(Debug)]
#[must_use = "futures do nothing unless polled"]
pub struct Recv<'a> {
    endpoint: &'a Endpoint,
    /// When it times out, fixed on first poll.
    deadline: Option<Instant>,
    timeout: Option<Duration>,
}

impl Future for Recv<'_> {
    type Output = Result<Datagram, Error>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let now = Instant::now();
        if let Some(timeout) = this.timeout.take() {
            this.deadline = Some(now.checked_add(timeout).unwrap_or(now));
        }
        this.endpoint.poll_until(cx, now, this.deadline)
    }
}
