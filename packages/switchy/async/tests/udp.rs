//! `net::UdpSocket` on the real-time backends: the native socket keeps Tokio's API and
//! behaviour, so these run unchanged against both.
//!
//! Every wait here is on a datagram; the one real timer only gives a busy-polling receive the
//! chance to show itself.

#![cfg(all(
    any(switchy_native, switchy_tokio),
    feature = "io",
    feature = "net",
    feature = "rt-multi-thread",
    feature = "time"
))]
#![allow(clippy::unwrap_used, clippy::missing_panics_doc)]

use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use switchy_async::{Builder, RuntimeFlavor, io::ReadBuf, net::UdpSocket, task, time};

fn current_thread() -> switchy_async::runtime::Runtime {
    Builder::new().build().unwrap()
}

fn multi_thread() -> switchy_async::runtime::Runtime {
    let mut builder = Builder::new();
    builder.flavor(RuntimeFlavor::MultiThread);
    builder.worker_threads(2);
    builder.build().unwrap()
}

async fn loopback() -> UdpSocket {
    UdpSocket::bind("127.0.0.1:0").await.unwrap()
}

#[test]
fn send_to_and_recv_from_carry_a_datagram_and_its_sender() {
    current_thread().block_on(async {
        let a = loopback().await;
        let b = loopback().await;
        let b_addr = b.local_addr().unwrap();

        assert_eq!(a.send_to(b"ping", b_addr).await.unwrap(), 4);
        let mut buf = [0; 16];
        let (n, from) = b.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"ping");
        assert_eq!(from, a.local_addr().unwrap());

        // An address still to be resolved works too.
        b.send_to(b"pong", ("127.0.0.1", from.port()))
            .await
            .unwrap();
        let (n, from) = a.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"pong");
        assert_eq!(from, b_addr);
    });
}

#[test]
fn connected_sockets_send_and_recv() {
    multi_thread().block_on(async {
        let a = loopback().await;
        let b = loopback().await;
        assert!(a.peer_addr().is_err());
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        assert_eq!(a.peer_addr().unwrap(), b.local_addr().unwrap());

        let receiver = task::spawn(async move {
            let mut buf = [0; 16];
            let n = b.recv(&mut buf).await.unwrap();
            b.send(&buf[..n]).await.unwrap();
            buf[..n].to_vec()
        });
        a.send(b"echo").await.unwrap();
        let mut buf = [0; 16];
        let n = a.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"echo");
        assert_eq!(receiver.await.unwrap(), b"echo");
    });
}

#[test]
fn poll_recv_from_fills_the_read_buf() {
    current_thread().block_on(async {
        let a = loopback().await;
        let b = loopback().await;
        a.send_to(b"polled", b.local_addr().unwrap()).await.unwrap();

        let mut storage = [0; 16];
        let mut buf = ReadBuf::new(&mut storage);
        buf.put_slice(b">");
        let from = std::future::poll_fn(|cx| b.poll_recv_from(cx, &mut buf))
            .await
            .unwrap();
        assert_eq!(from, a.local_addr().unwrap());
        assert_eq!(buf.filled(), b">polled");

        let to = b.local_addr().unwrap();
        let sent = std::future::poll_fn(|cx| a.poll_send_to(cx, b"again", to))
            .await
            .unwrap();
        assert_eq!(sent, 5);
        let mut buf = ReadBuf::new(&mut storage);
        a.connect(to).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        std::future::poll_fn(|cx| b.poll_recv(cx, &mut buf))
            .await
            .unwrap();
        assert_eq!(buf.filled(), b"again");
    });
}

/// Counts how often the future it wraps is polled.
struct CountPolls<F> {
    inner: Pin<Box<F>>,
    polls: Arc<AtomicUsize>,
}

impl<F: Future> Future for CountPolls<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        self.inner.as_mut().poll(cx)
    }
}

#[test]
fn a_receive_sleeps_until_a_datagram_arrives() {
    current_thread().block_on(async {
        let a = loopback().await;
        let b = loopback().await;
        let b_addr = b.local_addr().unwrap();
        let polls = Arc::new(AtomicUsize::new(0));
        let receiver = task::spawn(CountPolls {
            inner: Box::pin(async move {
                let mut buf = [0; 16];
                let (n, from) = b.recv_from(&mut buf).await.unwrap();
                (buf[..n].to_vec(), from)
            }),
            polls: Arc::clone(&polls),
        });

        // Nothing has arrived: the receive is polled once and then waits for the socket.
        time::sleep(Duration::from_millis(50)).await;
        assert!(!receiver.is_finished());
        assert_eq!(polls.load(Ordering::SeqCst), 1);

        a.send_to(b"late", b_addr).await.unwrap();
        let (data, from) = receiver.await.unwrap();
        assert_eq!(data, b"late");
        assert_eq!(from, a.local_addr().unwrap());
        assert_eq!(polls.load(Ordering::SeqCst), 2);
    });
}

/// What `std` reports for a datagram of 8 bytes received into a buffer of 4, followed by a
/// second datagram: the length (or error) of each receive and the bytes the first put in the
/// buffer.
type Truncation = (Result<usize, Option<i32>>, Vec<u8>, usize);

fn std_truncation() -> Truncation {
    let a = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let b_addr = b.local_addr().unwrap();
    a.send_to(b"12345678", b_addr).unwrap();
    a.send_to(b"next", b_addr).unwrap();
    let mut small = [0; 4];
    let first = b
        .recv_from(&mut small)
        .map(|(n, _)| n)
        .map_err(|e| e.raw_os_error());
    let filled = first.map_or_else(|_| Vec::new(), |n| small[..n].to_vec());
    let mut buf = [0; 16];
    let (second, _) = b.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..second], b"next");
    (first, filled, second)
}

/// A receive into a buffer smaller than the datagram does what `std` does on this platform:
/// on Unix it fills the buffer and drops the rest; on Windows it fails with `WSAEMSGSIZE`.
/// Either way the rest of that datagram is gone and the next receive gets the next datagram.
#[test]
fn a_datagram_larger_than_the_buffer_is_handled_as_std_does() {
    let expected = std_truncation();
    if cfg!(unix) {
        assert_eq!(expected, (Ok(4), b"1234".to_vec(), 4));
    }
    current_thread().block_on(async {
        let a = loopback().await;
        let b = loopback().await;
        let b_addr = b.local_addr().unwrap();
        a.send_to(b"12345678", b_addr).await.unwrap();
        a.send_to(b"next", b_addr).await.unwrap();
        let mut small = [0; 4];
        let first = b
            .recv_from(&mut small)
            .await
            .map(|(n, _)| n)
            .map_err(|e| e.raw_os_error());
        let filled = first.map_or_else(|_| Vec::new(), |n| small[..n].to_vec());
        let mut buf = [0; 16];
        let (second, _) = b.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..second], b"next");
        assert_eq!((first, filled, second), expected);
    });
}

#[test]
fn try_recv_reports_would_block_until_a_datagram_waits() {
    current_thread().block_on(async {
        let a = loopback().await;
        let b = loopback().await;
        let mut buf = [0; 16];
        assert_eq!(
            b.try_recv_from(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        a.send_to(b"ready", b.local_addr().unwrap()).await.unwrap();
        b.readable().await.unwrap();
        let (n, from) = b.try_recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"ready");
        assert_eq!(from, a.local_addr().unwrap());
    });
}

#[test]
fn std_sockets_convert_both_ways_and_options_apply() {
    current_thread().block_on(async {
        let std_socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        // Tokio requires a non-blocking socket (the native backend sets it either way).
        std_socket.set_nonblocking(true).unwrap();
        let addr = std_socket.local_addr().unwrap();
        let socket = UdpSocket::from_std(std_socket).unwrap();
        assert_eq!(socket.local_addr().unwrap(), addr);

        socket.set_broadcast(true).unwrap();
        assert!(socket.broadcast().unwrap());
        socket.set_ttl(42).unwrap();
        assert_eq!(socket.ttl().unwrap(), 42);
        socket.set_multicast_loop_v4(false).unwrap();
        assert!(!socket.multicast_loop_v4().unwrap());
        socket.set_multicast_ttl_v4(3).unwrap();
        assert_eq!(socket.multicast_ttl_v4().unwrap(), 3);
        assert!(socket.take_error().unwrap().is_none());

        let back = socket.into_std().unwrap();
        assert_eq!(back.local_addr().unwrap(), addr);
    });
}

#[test]
fn binding_tries_each_address_and_fails_on_none() {
    current_thread().block_on(async {
        let taken = loopback().await;
        let taken_addr = taken.local_addr().unwrap();
        let free = SocketAddr::from(([127, 0, 0, 1], 0));
        let socket = UdpSocket::bind(&[taken_addr, free][..]).await.unwrap();
        assert_ne!(socket.local_addr().unwrap(), taken_addr);

        let none: &[SocketAddr] = &[];
        assert_eq!(
            UdpSocket::bind(none).await.unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    });
}
