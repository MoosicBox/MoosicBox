//! Resumable streams over a [`Link`]: the link opens and accepts their
//! carriers, and follows its routes.

use std::io;
use std::sync::{Arc, OnceLock, Weak};

use switchy_async::io::DuplexStream;
use switchy_async::sync::{Mutex as AsyncMutex, Semaphore, mpsc, watch};
use switchy_async::task::spawn;

use super::{
    Acceptor, Accepts, Carrier, KindId, Ledger, MAX_PENDING_CARRIERS, OpenFuture, Opener,
    ResumeConfig, accepted_kinds,
};
use crate::link::HoldBack;
use crate::link::core::LinkInner;
use crate::link::stream::HeldBack;
use crate::observe::ResumableReport;
use crate::{Connector, Link};

/// Accepted streams waiting for [`Link::accept_resumable`].
const ACCEPTED_BACKLOG: usize = 4;

/// Opens carriers on a link's current route.
struct LinkOpener {
    link: Weak<LinkInner>,
    held_back: Arc<HeldBack>,
}

fn link_gone() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "the link is gone")
}

impl Opener for LinkOpener {
    fn open(&self) -> OpenFuture {
        let link = self.link.clone();
        Box::pin(async move {
            let link = link.upgrade().ok_or_else(link_gone)?;
            let (route, send, recv) = link.open_bi().await.map_err(|reason| {
                io::Error::new(io::ErrorKind::ConnectionAborted, reason.to_string())
            })?;
            Ok(Carrier {
                route,
                send: Box::pin(send),
                recv: Box::pin(recv),
            })
        })
    }

    fn current_route(&self) -> Option<u32> {
        self.link.upgrade()?.current_route()
    }

    fn hold_back(&self) -> Option<HoldBack> {
        Some(HoldBack::new(Arc::clone(&self.held_back)))
    }
}

/// A link's resumable streams: what both sides' streams share.
pub struct LinkStreams {
    config: Arc<ResumeConfig>,
    ledger: Arc<Ledger>,
    /// Changes with the link's routes; closed once the link closes.
    changes: watch::Receiver<u64>,
    opener: Arc<LinkOpener>,
    acceptor: Acceptor,
    /// The kinds the peer takes, once it said.
    peer_kinds: AsyncMutex<Option<Vec<KindId>>>,
    /// Accepted streams, once the link started accepting them.
    accepted: OnceLock<AsyncMutex<mpsc::BoundedReceiver<(KindId, DuplexStream)>>>,
}

impl LinkStreams {
    fn new(inner: &Arc<LinkInner>) -> Self {
        let config = inner.hub.resume_config();
        let ledger = Arc::new(Ledger::new(&config));
        // A copy of the link's changes whose sender lives as long as the
        // link is open: streams see the link close as their changes closing.
        let (sender, changes) = watch::channel(0_u64);
        let mut routes = inner.changed.subscribe();
        inner.hold_task(spawn(async move {
            while routes.changed().await.is_ok() {
                sender.send_modify(|count| *count = count.wrapping_add(1));
            }
        }));
        let held_back = Arc::clone(&inner.held_back);
        let link = Arc::downgrade(inner);
        let acceptor = Acceptor::new(changes.clone(), Arc::clone(&config), Arc::clone(&ledger))
            .with_stream_credit({
                let link = link.clone();
                move || link.upgrade()?.incoming_stream_limit()
            })
            .with_hold_back({
                let held_back = Arc::clone(&held_back);
                move || HoldBack::new(Arc::clone(&held_back))
            });
        Self {
            config,
            ledger,
            changes,
            opener: Arc::new(LinkOpener { link, held_back }),
            acceptor,
            peer_kinds: AsyncMutex::new(None),
            accepted: OnceLock::new(),
        }
    }

    /// `inner`'s streams, accepting the peer's from now on (a link of a
    /// connector given a resume configuration starts so).
    pub fn serve(inner: &Arc<LinkInner>) {
        let streams = inner.resume.get_or_init(|| Arc::new(Self::new(inner)));
        streams.accepted(inner);
    }

    /// The accepted streams, accepting them from now on.
    fn accepted(
        &self,
        inner: &Arc<LinkInner>,
    ) -> &AsyncMutex<mpsc::BoundedReceiver<(KindId, DuplexStream)>> {
        self.accepted
            .get_or_init(|| AsyncMutex::new(self.start_accepting(inner)))
    }

    /// Every kind's streams and bytes on this side now.
    pub fn report(&self) -> ResumableReport {
        self.ledger.report()
    }

    /// Start taking the peer's carriers: every stream the link accepts
    /// from now on is a resumable stream's carrier.
    fn start_accepting(
        &self,
        inner: &Arc<LinkInner>,
    ) -> mpsc::BoundedReceiver<(KindId, DuplexStream)> {
        let (streams, received) = mpsc::channel(ACCEPTED_BACKLOG);
        let acceptor = self.acceptor.clone();
        let incoming = Arc::clone(&inner.incoming);
        let pending = Arc::new(Semaphore::new(MAX_PENDING_CARRIERS));
        inner.hold_task(spawn(async move {
            loop {
                let Ok(permit) = Arc::clone(&pending).acquire_owned().await else {
                    return;
                };
                let Some((route, send, recv)) = incoming.pop().await else {
                    return;
                };
                let carrier = Carrier {
                    route,
                    send: Box::pin(send),
                    recv: Box::pin(recv),
                };
                let (acceptor, streams) = (acceptor.clone(), streams.clone());
                drop(spawn(async move {
                    let _permit = permit;
                    match acceptor.accept(carrier).await {
                        Ok(Some(stream)) => {
                            let _ = streams.send(stream).await;
                        }
                        Ok(None) => {}
                        Err(error) => log::debug!("resumable stream carrier refused: {error}"),
                    }
                }));
            }
        }));
        received
    }
}

impl Connector {
    /// How this connector's links run resumable streams
    /// ([`Link::open_resumable`]); [`ResumeConfig::default`] until set.
    #[must_use]
    pub fn resume_config(&self) -> ResumeConfig {
        (*self.hub().resume_config()).clone()
    }

    /// Run resumable streams as `config` says on links that start using
    /// them from now on (set it before connecting or accepting). Links made
    /// from now on also take every stream the peer opens as a resumable
    /// stream's carrier ([`Link::accept_resumable`]), so the peer's
    /// resumable streams are answered before anyone asks for them.
    pub fn set_resume(&self, config: ResumeConfig) {
        self.hub().set_resume_config(config);
    }

    /// This connector, running resumable streams as `config` says
    /// ([`Self::set_resume`]).
    #[must_use]
    pub fn with_resume(self, config: ResumeConfig) -> Self {
        self.set_resume(config);
        self
    }
}

impl Link {
    fn streams(&self) -> &Arc<LinkStreams> {
        self.inner
            .resume
            .get_or_init(|| Arc::new(LinkStreams::new(&self.inner)))
    }

    /// A new resumable stream of `kind` on the link: it follows the link
    /// from route to route, and resumes on another route when its route
    /// fails, without a byte lost or repeated (see [`crate::resume`]).
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidInput`]: `kind` is not configured
    /// * The link closed, or gave no carrier within the resume window
    /// * The peer refused the stream: as busy
    ///   ([`io::ErrorKind::ConnectionRefused`]) at its limit for `kind` or
    ///   its routes' stream credit, as unsupported
    ///   ([`io::ErrorKind::Unsupported`]) when it takes none
    pub async fn open_resumable(&self, kind: KindId) -> io::Result<DuplexStream> {
        let streams = self.streams();
        super::open(
            Arc::clone(&streams.opener) as Arc<dyn Opener>,
            streams.changes.clone(),
            Arc::clone(&streams.config),
            kind,
            Arc::clone(&streams.ledger),
        )
        .await
    }

    /// Ask the peer which kinds of resumable stream it takes, on a carrier
    /// of its own (every time; [`Self::peer_accepts`] asks once).
    ///
    /// # Errors
    ///
    /// * See [`super::accepted_kinds`]
    pub async fn accepted_kinds(&self) -> io::Result<Accepts> {
        let streams = self.streams();
        accepted_kinds(streams.opener.as_ref(), &streams.config).await
    }

    /// Whether the peer takes resumable streams of `kind`; asked once per
    /// link (streams of the default kind are always taken).
    ///
    /// A peer from before kinds closes the question unanswered: then only
    /// the default kind is taken, once the route the question went on is
    /// still up (a question lost with its route says nothing, and is asked
    /// again next time).
    ///
    /// # Errors
    ///
    /// * The question cannot be asked or answered (the link closed, or its
    ///   route failed meanwhile)
    pub async fn peer_accepts(&self, kind: KindId) -> io::Result<bool> {
        let streams = self.streams();
        if kind == streams.config.default_kind {
            return Ok(true);
        }
        let mut known = streams.peer_kinds.lock().await;
        if let Some(kinds) = known.as_ref() {
            return Ok(kinds.contains(&kind));
        }
        let kinds = match self.accepted_kinds().await? {
            Accepts::Kinds(kinds) => kinds,
            Accepts::Unanswered { route } => {
                if !self.inner.route_is_up(route) || self.inner.is_closed() {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "the route went away while asking which streams the peer takes",
                    ));
                }
                log::debug!(
                    "link={}: the peer takes default resumable streams only",
                    self.inner.stable_id
                );
                vec![streams.config.default_kind]
            }
        };
        let accepted = kinds.contains(&kind);
        *known = Some(kinds);
        drop(known);
        Ok(accepted)
    }

    /// The next resumable stream the peer opened, with its kind; `None`
    /// once the link closed.
    ///
    /// A link of a connector given a resume configuration
    /// ([`Connector::set_resume`]) takes every stream the peer opens on it
    /// as a resumable stream's carrier from the start (so
    /// [`Self::accept_bi`] never sees them, and streams the peer opens wait
    /// here); on another link the first call starts that. Only the kinds the connector's [`ResumeConfig`] accepts
    /// are taken, each up to its limit ([`Self::set_accept_limit`]), and
    /// all of them within the routes' stream credit.
    pub async fn accept_resumable(&self) -> Option<(KindId, DuplexStream)> {
        self.streams()
            .accepted(&self.inner)
            .lock()
            .await
            .recv()
            .await
    }

    /// Take up to `limit` resumable streams of `kind` at once on this link
    /// from now on, or none (`None`: refused as unsupported, and not listed
    /// to the peer); [`super::StreamKind::accept`] until changed.
    pub fn set_accept_limit(&self, kind: KindId, limit: Option<usize>) {
        self.streams().acceptor.set_limit(kind, limit);
    }

    /// This side's resumable streams on the link, by kind (also in
    /// [`Self::report`]'s `resumable`).
    #[must_use]
    pub fn resumable_report(&self) -> ResumableReport {
        self.streams().report()
    }
}
