//! A pipe backend over TCP: the least a [`Backend`] can be.
//!
//! [`TcpBackend`] listens on a socket and dials peers' direct addresses. It
//! hands out plain, unencrypted [`Channel::Pipe`]s; the connector (or
//! [`crate::upgrade`]) proves identities, encrypts and multiplexes them.
//!
//! Its observer ([`Backend::observer`]) records
//! [`EndpointEvent::Bound`] when it binds, every dial
//! ([`EndpointEvent::DialStarted`], then `DialSucceeded` or `DialFailed`,
//! with each address it tried in a [`EndpointEvent::Note`]), every socket it
//! accepts ([`EndpointEvent::IncomingStarted`]; the connector's handshake
//! follows, in its own events), accept errors, and
//! [`EndpointEvent::Closed`]. Dials and accepted sockets are numbered by
//! their endpoint attempt (from 0, as `switchy_p2p` endpoints number
//! theirs), logged as `endpoint_attempt=`: a different number from the
//! connector's own `attempt=`, which a dial's events carry as their `tag`
//! ([`crate::DialContext::attempt`]).

use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use switchy_thread::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use switchy_async::util::CancellationToken;
use switchy_p2p::{
    AddrHint, ConnectError, Detail, Details, EndpointEvent, IncomingAddr, Observer, PeerAddr,
    Recorder, RouteInfo, RouteKind, TransportLimits,
};
use switchy_tcp::{GenericTcpListener as _, TcpListener, TcpStream};

use crate::backend::{Backend, Channel, DialContext, PipeSecurity, unreachable_reason};
use crate::observe::BackendReport;

/// How long a TCP connect may take, per address.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Reaches peers over TCP, at their direct addresses.
pub struct TcpBackend {
    /// Taken on close; an accept in flight holds its own handle until the
    /// close cancels it.
    listener: Mutex<Option<Arc<TcpListener>>>,
    local: SocketAddr,
    external: Vec<SocketAddr>,
    connect_timeout: Duration,
    closing: CancellationToken,
    closed: AtomicBool,
    recorder: Recorder<EndpointEvent>,
    next_attempt: AtomicU64,
}

impl TcpBackend {
    /// Listen on `addr` (port 0 picks a free port; see
    /// [`TcpBackend::local_addr`]).
    ///
    /// # Errors
    ///
    /// * The socket cannot be bound
    pub async fn bind(addr: SocketAddr) -> io::Result<Self> {
        let listener = TcpListener::bind(addr.to_string())
            .await
            .map_err(|error| match error {
                switchy_tcp::Error::IO(error) => error,
                other => io::Error::other(other),
            })?;
        let local = listener.local_addr()?;
        let recorder = Recorder::default();
        recorder.record(EndpointEvent::Bound { addrs: vec![local] });
        Ok(Self {
            listener: Mutex::new(Some(Arc::new(listener))),
            local,
            external: Vec::new(),
            connect_timeout: CONNECT_TIMEOUT,
            closing: CancellationToken::new(),
            closed: AtomicBool::new(false),
            recorder,
            next_attempt: AtomicU64::new(0),
        })
    }

    /// Also tell peers these addresses (a port forward, a public address the
    /// bound one is reachable at).
    #[must_use]
    pub fn with_external_addrs(mut self, addrs: Vec<SocketAddr>) -> Self {
        self.external = addrs;
        self
    }

    /// Give up on an address after `timeout` (default [`CONNECT_TIMEOUT`]).
    #[must_use]
    pub const fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// The address it listens on.
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local
    }

    fn next_attempt(&self) -> u64 {
        self.next_attempt.fetch_add(1, Ordering::Relaxed)
    }

    /// The route a pipe over `stream` to `remote` takes: direct, with the
    /// sockets (`local`, `remote`) and whether `TCP_NODELAY` is set
    /// (`nodelay`) in its details.
    fn route(stream: &TcpStream, remote: SocketAddr) -> RouteInfo {
        let nodelay = match stream.set_nodelay(true) {
            Ok(()) => true,
            Err(error) => {
                log::debug!("switchy_connect tcp: TCP_NODELAY refused for {remote}: {error}");
                false
            }
        };
        let mut details = Details::new();
        details.insert("transport".to_string(), "tcp".into());
        details.insert("remote".to_string(), remote.into());
        if let Ok(local) = stream.local_addr() {
            details.insert("local".to_string(), local.into());
        }
        details.insert("nodelay".to_string(), nodelay.into());
        RouteInfo {
            kind: RouteKind::Direct,
            remote: remote.to_string(),
            rtt: None,
            selected: true,
            stats: None,
            details,
        }
    }

    fn pipe(stream: TcpStream, route: RouteInfo) -> Channel {
        Channel::Pipe {
            pipe: Box::new(stream),
            security: PipeSecurity::NONE,
            route,
        }
    }
}

/// Records a dial whose future was dropped before it finished (a caller's
/// timeout, a link closing) as failed, so every `DialStarted` has an end.
/// Disarmed once the dial finished.
struct Unfinished<'a> {
    recorder: &'a Recorder<EndpointEvent>,
    attempt: u64,
    tag: Option<u64>,
    started: switchy_async::time::Instant,
    armed: bool,
}

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        if self.armed {
            let attempt = self.attempt;
            log::debug!("switchy_connect tcp: endpoint_attempt={attempt}: the dial was abandoned");
            self.recorder.record(EndpointEvent::DialFailed {
                attempt,
                tag: self.tag,
                error: ConnectError::dial("the dial was abandoned"),
                elapsed: self.started.elapsed(),
            });
        }
    }
}

#[async_trait]
impl Backend for TcpBackend {
    fn name(&self) -> &'static str {
        "tcp"
    }

    fn can_reach(&self, addr: &PeerAddr) -> bool {
        !self.closed.load(Ordering::Acquire) && addr.direct().next().is_some()
    }

    fn reachability(&self, addr: &PeerAddr) -> Result<Vec<AddrHint>, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("the tcp backend is closed".to_string());
        }
        let direct: Vec<AddrHint> = addr.direct().map(AddrHint::Direct).collect();
        if direct.is_empty() {
            Err(unreachable_reason(addr))
        } else {
            Ok(direct)
        }
    }

    fn observer(&self) -> Option<Observer<EndpointEvent>> {
        Some(self.recorder.observer())
    }

    /// Its details: `listen` (the bound address), `external` (addresses it
    /// also gives peers), `connect_timeout`, `closed`.
    fn report(&self) -> BackendReport {
        let mut details = Details::new();
        details.insert("listen".to_string(), self.local.into());
        details.insert(
            "external".to_string(),
            Detail::List(self.external.iter().copied().map(Detail::Addr).collect()),
        );
        details.insert("connect_timeout".to_string(), self.connect_timeout.into());
        details.insert(
            "closed".to_string(),
            self.closed.load(Ordering::Acquire).into(),
        );
        BackendReport {
            name: self.name().to_string(),
            hints: self.local_hints(),
            relays: Vec::new(),
            details,
            history: self.recorder.observer().history(),
        }
    }

    fn local_hints(&self) -> Vec<AddrHint> {
        std::iter::once(self.local)
            .chain(self.external.iter().copied())
            .map(AddrHint::Direct)
            .collect()
    }

    async fn dial(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
        context: &DialContext,
    ) -> Result<Channel, ConnectError> {
        let _ = limits;
        let attempt = self.next_attempt();
        let tag = context.attempt;
        let started = switchy_async::time::Instant::now();
        self.recorder.record(EndpointEvent::DialStarted {
            attempt,
            tag,
            peer: addr.id,
            protocol: protocol.to_vec(),
            hints: addr.direct().map(AddrHint::Direct).collect(),
        });
        let mut unfinished = Unfinished {
            recorder: &self.recorder,
            attempt,
            tag,
            started,
            armed: true,
        };
        let error = if self.closed.load(Ordering::Acquire) {
            ConnectError::dial("the tcp backend is closed")
        } else {
            let mut last_error = None;
            for remote in addr.direct() {
                let target = remote.to_string();
                let result = match switchy_async::time::timeout(
                    self.connect_timeout,
                    TcpStream::connect(&target),
                )
                .await
                {
                    Ok(Ok(stream)) => {
                        unfinished.armed = false;
                        let route = Self::route(&stream, remote);
                        self.recorder.record(EndpointEvent::DialSucceeded {
                            attempt,
                            tag,
                            connection: attempt,
                            route: Some(route.clone()),
                            elapsed: started.elapsed(),
                        });
                        return Ok(Self::pipe(stream, route));
                    }
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "timed out".to_string(),
                };
                log::debug!("switchy_connect tcp: endpoint_attempt={attempt} {remote}: {result}");
                let mut details = Details::new();
                details.insert("attempt".to_string(), attempt.into());
                details.insert("addr".to_string(), remote.into());
                details.insert("error".to_string(), result.clone().into());
                self.recorder.record(EndpointEvent::Note {
                    message: format!("{remote} did not answer: {result}"),
                    details,
                });
                last_error = Some(format!("{remote}: {result}"));
            }
            ConnectError::dial(last_error.map_or_else(
                || format!("{} has no direct address", addr.id.fmt_short()),
                |error| {
                    format!(
                        "no direct address of {} answered ({error})",
                        addr.id.fmt_short()
                    )
                },
            ))
        };
        unfinished.armed = false;
        self.recorder.record(EndpointEvent::DialFailed {
            attempt,
            tag,
            error: error.clone(),
            elapsed: started.elapsed(),
        });
        Err(error)
    }

    async fn accept(&self) -> Option<Channel> {
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        loop {
            switchy_async::select! {
                () = self.closing.cancelled() => return None,
                accepted = listener.accept() => match accepted {
                    Ok((stream, remote)) => {
                        self.recorder.record(EndpointEvent::IncomingStarted {
                            attempt: self.next_attempt(),
                            from: IncomingAddr::Direct(remote),
                        });
                        let route = Self::route(&stream, remote);
                        return Some(Self::pipe(stream, route));
                    }
                    Err(error) => {
                        log::debug!("switchy_connect tcp: accept failed: {error}");
                        self.recorder.record(EndpointEvent::Note {
                            message: format!("accept failed: {error}"),
                            details: Details::new(),
                        });
                        if self.closed.load(Ordering::Acquire) {
                            return None;
                        }
                        // Out of descriptors, say: let it pass rather than spin.
                        switchy_async::time::sleep(Duration::from_millis(50)).await;
                    }
                },
            }
        }
    }

    fn set_protocols(&self, protocols: &[Vec<u8>]) -> io::Result<()> {
        let _ = protocols;
        if self.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the tcp backend is closed",
            ));
        }
        Ok(())
    }

    async fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.recorder.record(EndpointEvent::Closed);
            self.recorder.close();
        }
        self.closing.cancel();
        // Accepts in flight return on the cancellation, dropping their handles.
        self.listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }
}
