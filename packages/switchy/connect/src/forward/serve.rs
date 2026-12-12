//! The accepting side: answering forward requests and joining streams to
//! their targets.

use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::Arc;

use switchy_async::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use switchy_async::sync::{Semaphore, watch};

use super::meter::{Counted, Meters};
use super::{
    DatagramSocket, Destination, ForwardConfig, ForwardLimits, ForwardingReport, MAX_DATAGRAM,
    OPEN, OPEN_DATAGRAMS, Refusal, Requester, Resolver, encode_datagram, read_datagram,
};
use crate::backend::Session;
use crate::node::{Spawner, Task, default_spawner};

/// Why serving one forward ended in failure.
#[derive(Debug)]
#[non_exhaustive]
pub enum ServeError {
    /// The request could not be read: a wrong version, a bad length or
    /// target, a stream that ended inside it, or none within
    /// [`ForwardConfig::request_timeout`]. Nothing was answered.
    Request(io::Error),
    /// The answer, or the stream once joined, failed.
    Stream(io::Error),
}

impl ServeError {
    /// The I/O error underneath.
    #[must_use]
    pub const fn io(&self) -> &io::Error {
        match self {
            Self::Request(error) | Self::Stream(error) => error,
        }
    }
}

impl fmt::Display for ServeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.io().fmt(formatter)
    }
}

impl std::error::Error for ServeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.io())
    }
}

/// `error`, its message prefixed with `context`.
fn context(error: &io::Error, context: &str) -> io::Error {
    io::Error::new(error.kind(), format!("{context}: {error}"))
}

/// Hears each forward that ended in failure ([`Forwarding::with_on_error`]).
pub type OnError = Arc<dyn Fn(&ServeError) + Send + Sync>;

/// Serves forward requests: a [`Resolver`] for what targets mean, a
/// [`ForwardConfig`] for the wire, and [`ForwardLimits`] for how many are
/// joined at once (see the [module documentation](super)).
///
/// Clones share the permits and the counters, so one `Forwarding` serves
/// every route (a node's links, plain connections) within one limit.
#[derive(Clone)]
pub struct Forwarding {
    resolver: Arc<dyn Resolver>,
    config: Arc<ForwardConfig>,
    limits: ForwardLimits,
    permits: Arc<Semaphore>,
    meters: Meters,
    spawner: Spawner,
    on_error: Option<OnError>,
}

impl fmt::Debug for Forwarding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Forwarding")
            .field("config", &self.config)
            .field("limits", &self.limits)
            .field("available", &self.permits.available_permits())
            .finish_non_exhaustive()
    }
}

impl Forwarding {
    /// Serve requests with `resolver`, on the wire `config` describes,
    /// within `limits`.
    pub fn new(resolver: impl Resolver, config: ForwardConfig, limits: ForwardLimits) -> Self {
        Self::shared(Arc::new(resolver), config, limits)
    }

    /// [`Self::new`] with a resolver the application keeps a handle on.
    #[must_use]
    pub fn shared(
        resolver: Arc<dyn Resolver>,
        config: ForwardConfig,
        limits: ForwardLimits,
    ) -> Self {
        Self {
            resolver,
            config: Arc::new(config),
            limits,
            permits: Arc::new(Semaphore::new(limits.streams)),
            meters: Meters::default(),
            spawner: default_spawner(),
            on_error: None,
        }
    }

    /// Spawn the tasks [`Self::serve_session`] starts, one per stream, with
    /// `spawner` (a named task, one in a scope the application tears down)
    /// instead of `switchy_async`'s spawn.
    #[must_use]
    pub fn with_spawner(mut self, spawner: impl Fn(Task) + Send + Sync + 'static) -> Self {
        self.spawner = Arc::new(spawner);
        self
    }

    /// Call `on_error` with each forward a task of
    /// [`Self::serve_session`] (or a node's link) served that ended in
    /// failure, to log it, say.
    #[must_use]
    pub fn with_on_error(mut self, on_error: impl Fn(&ServeError) + Send + Sync + 'static) -> Self {
        self.on_error = Some(Arc::new(on_error));
        self
    }

    /// Its wire configuration.
    #[must_use]
    pub fn config(&self) -> &ForwardConfig {
        &self.config
    }

    /// Its limits.
    #[must_use]
    pub const fn limits(&self) -> &ForwardLimits {
        &self.limits
    }

    /// Its forwards now: the open ones, and counts since it was made.
    #[must_use]
    pub fn report(&self) -> ForwardingReport {
        self.meters.report()
    }

    /// Tell the error hook of `error`.
    pub fn ended(&self, error: &ServeError) {
        log::debug!("forward ended: {error}");
        if let Some(on_error) = &self.on_error {
            on_error(error);
        }
    }

    /// Serve the one forward request `stream` carries, for `requester`:
    /// answer it, and join the stream to its target until either side
    /// ends.
    ///
    /// The forward holds one of [`ForwardLimits::streams`] while it is
    /// joined; with none left it is answered busy before its request is
    /// read.
    ///
    /// # Errors
    ///
    /// * See [`ServeError`]; a busy answer that cannot be written is not
    ///   one
    pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: S,
        requester: &Requester,
    ) -> Result<(), ServeError> {
        let (recv, send) = switchy_async::io::split(stream);
        self.serve_split(recv, send, requester).await
    }

    /// [`Self::serve`] on a stream's two halves.
    ///
    /// # Errors
    ///
    /// * See [`Self::serve`]
    pub async fn serve_split<R, W>(
        &self,
        mut recv: R,
        mut send: W,
        requester: &Requester,
    ) -> Result<(), ServeError>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let Ok(permit) = Arc::clone(&self.permits).try_acquire_owned() else {
            self.meters.busy();
            let _ = refuse(&mut send, &Refusal::Busy).await;
            return Ok(());
        };
        let target = switchy_async::time::timeout(
            self.config.request_timeout,
            self.config.read_request(&mut recv),
        )
        .await
        .map_err(|_| {
            ServeError::Request(io::Error::new(
                io::ErrorKind::TimedOut,
                "forward request timed out",
            ))
        })?
        .map_err(ServeError::Request)?;
        let served = self.answer(recv, send, &target, requester).await;
        drop(permit);
        served.map_err(ServeError::Stream)
    }

    /// Resolve `target` and join the stream (`recv`, `send`) to it, or
    /// answer why not.
    async fn answer<R, W>(
        &self,
        recv: R,
        mut send: W,
        target: &[u8],
        requester: &Requester,
    ) -> io::Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let route = requester.route().clone();
        match self.resolver.resolve(requester, target).await {
            Err(refusal) => {
                self.meters.refused();
                refuse(&mut send, &refusal).await
            }
            Ok(Destination::Stream(service)) => {
                send.write_all(&[OPEN]).await?;
                let meter = self.meters.open(target, route, false);
                let recv = Counted::new(recv, Arc::clone(&meter));
                let send = Counted::new(send, meter);
                join(service, recv, send)
                    .await
                    .map_err(|error| context(&error, "forwarded stream"))
            }
            Ok(Destination::Datagrams(socket)) => {
                send.write_all(&[OPEN_DATAGRAMS]).await?;
                let meter = self.meters.open(target, route, true);
                let recv = Counted::new(recv, Arc::clone(&meter));
                let send = Counted::new(send, meter);
                exchange(socket, recv, send).await
            }
        }
    }

    /// Serve the forward requests the peer opens on `session` (a plain
    /// forward connection, for [`ForwardConfig::protocol`]), each stream on
    /// a task of its own, as `requester`, until the session closes; every
    /// stream still joined then ends (and so do they when this future is
    /// dropped). A stream whose request is unreadable is reset with
    /// [`ForwardConfig::malformed_code`].
    pub async fn serve_session(&self, session: &dyn Session, requester: &Requester) {
        let (stop, stopped) = watch::channel(());
        while let Ok((mut send, recv)) = session.accept_bi().await {
            let this = self.clone();
            let requester = requester.clone();
            let mut stopped = stopped.clone();
            (self.spawner)(Box::pin(async move {
                let served = async {
                    let served = this.serve_split(recv, &mut send, &requester).await;
                    if matches!(served, Err(ServeError::Request(_))) {
                        let _ = Pin::get_mut(send.as_mut()).reset(this.config.malformed_code);
                    }
                    served
                };
                switchy_async::select! {
                    served = served => {
                        if let Err(error) = served {
                            this.ended(&error);
                        }
                    }
                    _ = stopped.changed() => {}
                }
            }));
        }
        // The session closed: every stream on it ends.
        drop(stop);
    }
}

/// Answer with `refusal` and finish the stream.
async fn refuse<W: AsyncWrite + Unpin>(send: &mut W, refusal: &Refusal) -> io::Result<()> {
    send.write_all(&refusal.encode()).await?;
    send.shutdown().await
}

/// Copy both ways between `service` and a stream until both directions
/// ended. Finishing one direction half-closes the other side's writing in
/// that direction, as TCP does; a failure in either ends both.
pub async fn join<S, R, W>(service: S, mut recv: R, mut send: W) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (mut from_service, mut to_service) = switchy_async::io::split(service);
    let inbound = async {
        switchy_async::io::copy(&mut recv, &mut to_service).await?;
        to_service.shutdown().await
    };
    let outbound = async {
        switchy_async::io::copy(&mut from_service, &mut send).await?;
        send.shutdown().await
    };
    switchy_async::try_join!(inbound, outbound).map(|_| ())
}

/// Whether a datagram send or receive failure is one datagram's, not the
/// socket's: a connected socket reports the service refusing a datagram
/// (nothing listening yet, or a restart) on its next call.
fn transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::Interrupted
    )
}

/// Carry datagrams between a stream and `socket`: what the requester sends
/// goes to the service, what the service sends back comes back framed.
/// The requester finishing the stream ends it.
async fn exchange<R, W>(socket: Box<dyn DatagramSocket>, mut recv: R, mut send: W) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let inbound = async {
        while let Some(datagram) = read_datagram(&mut recv).await? {
            // A datagram the service can't take now is lost, as UDP's are.
            if let Err(error) = socket.send(&datagram).await
                && !transient(&error)
            {
                return Err(error);
            }
        }
        Ok(())
    };
    let outbound = async {
        let mut buffer = vec![0; MAX_DATAGRAM];
        loop {
            let length = match socket.recv(&mut buffer).await {
                Ok(length) => length,
                Err(error) if transient(&error) => continue,
                Err(error) => return Err(error),
            };
            let Some(frame) = encode_datagram(&buffer[..length.min(MAX_DATAGRAM)]) else {
                continue;
            };
            send.write_all(&frame).await?;
        }
    };
    // The service never ends the exchange; the requester does, or a failure.
    let ended: io::Result<()> = switchy_async::select! {
        ended = inbound => ended,
        ended = outbound => ended,
    };
    ended.map_err(|error| context(&error, "forwarded datagrams"))?;
    send.shutdown().await
}
