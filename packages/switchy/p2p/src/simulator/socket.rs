//! The UDP sockets endpoints and relays send and receive on.

use std::future::{Future as _, poll_fn};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::{Pin, pin};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use switchy_async::io::ReadBuf;
use switchy_udp::UdpSocket;
use switchy_udp::simulator::MAX_DATAGRAM;

use super::BindError;

/// Any address of a machine, any port.
pub const ANY: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

/// A socket of a simulated machine.
pub struct Socket {
    /// `None` once closed.
    inner: Mutex<Option<UdpSocket>>,
    addr: SocketAddr,
}

impl Socket {
    /// Bind a socket of `node` to `addr`.
    pub fn bind(node: &str, addr: SocketAddr) -> Result<Self, BindError> {
        if !switchy_network::is_up(node) {
            return Err(BindError::NodeDown(node.to_owned()));
        }
        let failed = |error: io::Error| BindError::Socket {
            node: node.to_owned(),
            addr,
            kind: error.kind(),
            message: error.to_string(),
        };
        let inner = switchy_network::with_node(node, || {
            let bind = pin!(UdpSocket::bind(addr));
            match bind.poll(&mut Context::from_waker(Waker::noop())) {
                Poll::Ready(bound) => bound,
                Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
            }
        })
        .map_err(failed)?;
        let addr = inner.local_addr().map_err(failed)?;
        Ok(Self {
            inner: Mutex::new(Some(inner)),
            addr,
        })
    }

    fn inner(&self) -> MutexGuard<'_, Option<UdpSocket>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Close it: its port is free at once, whoever still holds this.
    pub fn close(&self) {
        self.inner().take();
    }

    /// The address it is bound to.
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Send `bytes` to `to`. A datagram that cannot be sent is lost.
    pub fn send(&self, to: SocketAddr, bytes: &[u8]) {
        if let Some(socket) = self.inner().as_ref()
            && let Err(error) = socket.try_send_to(bytes, to)
        {
            log::trace!("send from {} to {to} failed: {error}", self.addr);
        }
    }

    /// Poll for the next datagram, read into `buffer`, and its sender.
    ///
    /// Fails once the machine went down, or it was closed.
    pub fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<io::Result<(SocketAddr, usize)>> {
        let mut buffer = ReadBuf::new(buffer);
        let from = match self.inner().as_ref() {
            Some(socket) => ready!(socket.poll_recv_from(cx, &mut buffer))?,
            None => return Poll::Ready(Err(io::ErrorKind::NotConnected.into())),
        };
        Poll::Ready(Ok((from, buffer.filled().len())))
    }
}

/// A buffer for any datagram.
pub fn buffer() -> Vec<u8> {
    vec![0; MAX_DATAGRAM]
}

/// Wait for `receive`, for at most `wait` of simulated time (`None`: for as
/// long as it takes). Gives `None` when none arrived in time.
pub async fn within<T>(
    wait: Option<Duration>,
    mut receive: impl FnMut(&mut Context<'_>) -> Poll<T>,
) -> Option<T> {
    let mut deadline = wait.map(|wait| Box::pin(switchy_async::time::sleep(wait)));
    poll_fn(|cx| {
        if let Poll::Ready(received) = receive(cx) {
            return Poll::Ready(Some(received));
        }
        deadline.as_mut().map_or(Poll::Pending, |deadline| {
            Pin::new(deadline).poll(cx).map(|()| None)
        })
    })
    .await
}
