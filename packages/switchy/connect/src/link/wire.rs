//! The link control protocol.
//!
//! The dialer of every channel opens its first stream as the link's control
//! stream for that channel, and starts it with a [`Control::Hello`] naming
//! the link; the acceptor answers [`Control::Ack`]. Application streams are
//! only ever opened after that, and the control stream never reaches them.
//!
//! Each frame is a big-endian `u32` length and that many bytes; the first is
//! the message type. Types this side does not know are skipped, so later
//! versions may add messages.
//!
//! # Capabilities
//!
//! A hello and an ack may end with a big-endian `u32` of capability bits
//! (the sender's [`CAPABILITIES`]): what the side sends and understands
//! beyond the version 1 messages. Sides from before capabilities neither
//! send them (their hello and ack end before) nor read them (they ignore
//! what follows), and a side that has none sends neither, so its frames
//! are exactly the old ones. A channel's two sides use a capability only
//! when both named it: a peer without it never receives its messages
//! (which could be larger than its frame limit).
//!
//! * [`CAP_DECISIONS`]: the dialer tells the acceptor every route decision
//!   it acts on ([`Control::Decision`]).
//! * [`CAP_THROTTLE_EVIDENCE`]: a side that catches a route throttling
//!   tells its peer what it measured ([`Control::Evidence`]) before
//!   reporting it throttled.
//!
//! Both are bounded ([`MAX_DECISION_CANDIDATES`], [`MAX_DECISION_CRITERIA`],
//! [`MAX_NAME_LEN`], [`MAX_EVIDENCE_RATES`]): the sender truncates. A
//! decision or evidence frame this side cannot read (past those bounds, as
//! a later version with larger ones may send, or otherwise malformed) is
//! skipped as [`Control::Unknown`], like a message type it does not know:
//! the frame was read whole, within `MAX_FRAME`, and these messages are
//! only reports, so the channel's later messages still arrive.

use std::io;
use std::time::Duration;

use switchy_async::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use switchy_p2p::RouteKind;

use crate::observe::{
    CriterionScore, DecisionOutcome, RouteDecision, ScoredRoute, SwitchReason, ThrottleEvidence,
    ThrottleSource,
};

/// A link's identity: random, chosen by its dialer.
pub type LinkId = [u8; 16];

/// The control protocol version this side speaks.
pub const VERSION: u8 = 1;

/// What every hello starts with, so a stream that is not a link control
/// stream is rejected at once.
const MAGIC: [u8; 4] = *b"swcl";

/// The largest frame accepted. The version 1 messages are tiny; a
/// [`Control::Decision`] at its bounds is the largest message (see
/// [`MAX_DECISION_FRAME`]), and only peers that named [`CAP_DECISIONS`]
/// are sent one.
const MAX_FRAME: usize = 16 * 1024;

/// Capability: the dialer sends the acceptor its route decisions
/// ([`Control::Decision`]).
pub const CAP_DECISIONS: u32 = 1 << 0;

/// Capability: a side that catches a route throttling sends its evidence
/// ([`Control::Evidence`]).
pub const CAP_THROTTLE_EVIDENCE: u32 = 1 << 1;

/// Every capability this side has.
pub const CAPABILITIES: u32 = CAP_DECISIONS | CAP_THROTTLE_EVIDENCE;

/// The most candidates a [`Control::Decision`] carries (a link has at most
/// [`MAX_ROUTES`](super::MAX_ROUTES) routes); the sender keeps the best.
pub const MAX_DECISION_CANDIDATES: usize = 8;

/// The most criteria each candidate of a [`Control::Decision`] carries; the
/// sender keeps the policy's first.
pub const MAX_DECISION_CRITERIA: usize = 16;

/// The longest name (a backend, a criterion, a relay URL), in bytes, a
/// decision carries; the sender truncates longer ones (at a character
/// boundary).
pub const MAX_NAME_LEN: usize = 64;

/// The most rates a [`Control::Evidence`] carries; the sender keeps the
/// latest.
pub const MAX_EVIDENCE_RATES: usize = 32;

/// The largest [`Control::Decision`] frame body: every bound reached.
const MAX_DECISION_FRAME: usize = 1
    + 3 * 4
    + 1
    + 8
    + 1
    + MAX_DECISION_CANDIDATES
        * (4 + 1
            + MAX_NAME_LEN
            + 1
            + 1
            + MAX_NAME_LEN
            + 8
            + 8
            + 1
            + 8
            + 1
            + MAX_DECISION_CRITERIA * (1 + MAX_NAME_LEN + 8 + 8));

const _: () = assert!(MAX_DECISION_FRAME <= MAX_FRAME);

const HELLO: u8 = 1;
const ACK: u8 = 2;
const CURRENT: u8 = 3;
const DRAINING: u8 = 4;
const DRAINED: u8 = 5;
const REPORT: u8 = 6;
const DECISION: u8 = 7;
const EVIDENCE: u8 = 8;

/// How an acceptor answered a hello.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckStatus {
    /// The channel joined the link (or started it).
    Accepted,
    /// The acceptor has no such link (any more) and was not asked to start one.
    UnknownLink,
    /// The acceptor speaks no version the dialer does.
    UnsupportedVersion,
    /// The acceptor has too many new links waiting to be accepted.
    Busy,
}

impl AckStatus {
    const fn to_byte(self) -> u8 {
        match self {
            Self::Accepted => 0,
            Self::UnknownLink => 1,
            Self::UnsupportedVersion => 2,
            Self::Busy => 3,
        }
    }

    const fn from_byte(byte: u8) -> Self {
        match byte {
            0 => Self::Accepted,
            1 => Self::UnknownLink,
            3 => Self::Busy,
            _ => Self::UnsupportedVersion,
        }
    }
}

/// A control message.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    /// The dialer's first message on a channel.
    Hello {
        /// The protocol version the dialer speaks.
        version: u8,
        /// The link it belongs to.
        link: LinkId,
        /// Which of the link's channels this is (the dialer counts them).
        generation: u32,
        /// Whether the acceptor may start a new link for it (only the
        /// dialer's first attempts may: a later channel for a link the
        /// acceptor no longer has must not look like a new link).
        may_create: bool,
        /// The dialer's capabilities (0 from a dialer before them).
        capabilities: u32,
    },
    /// The acceptor's answer to a hello.
    Ack {
        /// The answer.
        status: AckStatus,
        /// The acceptor's capabilities (0 from an acceptor before them).
        capabilities: u32,
    },
    /// The dialer's link now sends new streams over this channel.
    Current,
    /// The dialer retired this channel: open no new streams on it.
    Draining,
    /// The acceptor has no streams left open on this (draining) channel,
    /// having opened `opened` streams on it and accepted `accepted`. The
    /// dialer retires the channel only when those match what it accepted
    /// and opened: a stream the acceptor had not seen yet (its first bytes
    /// still in flight) keeps the channel open, and the acceptor sends a new
    /// `Drained` once it has seen and finished it.
    Drained {
        /// Streams the acceptor opened on the channel.
        opened: u64,
        /// Streams the acceptor accepted on the channel.
        accepted: u64,
    },
    /// The sender's measurements of this channel.
    Report {
        /// Whether the sender detected throttling on it.
        throttled: bool,
        /// The sustained throughput it measured, in bytes per second.
        throughput: Option<u64>,
    },
    /// A route decision the dialer acted on ([`CAP_DECISIONS`]). Its `at`
    /// is when this side decoded it (the peer's clock is its own).
    Decision(Box<RouteDecision>),
    /// What the sender measured when it caught this channel throttling
    /// ([`CAP_THROTTLE_EVIDENCE`]); its `source` decodes as
    /// [`ThrottleSource::Peer`].
    Evidence(Box<ThrottleEvidence>),
    /// A message this side does not know (or a decision or evidence it
    /// cannot read: a later version's decision outcome, say, or a list
    /// past this version's bounds).
    Unknown(u8),
}

impl Control {
    /// The message's frame.
    pub fn encode(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(32);
        match self {
            Self::Hello {
                version,
                link,
                generation,
                may_create,
                capabilities,
            } => {
                body.push(HELLO);
                body.extend_from_slice(&MAGIC);
                body.push(*version);
                body.extend_from_slice(link);
                body.extend_from_slice(&generation.to_be_bytes());
                body.push(u8::from(*may_create));
                if *capabilities != 0 {
                    body.extend_from_slice(&capabilities.to_be_bytes());
                }
            }
            Self::Ack {
                status,
                capabilities,
            } => {
                body.push(ACK);
                body.push(status.to_byte());
                if *capabilities != 0 {
                    body.extend_from_slice(&capabilities.to_be_bytes());
                }
            }
            Self::Current => body.push(CURRENT),
            Self::Draining => body.push(DRAINING),
            Self::Drained { opened, accepted } => {
                body.push(DRAINED);
                body.extend_from_slice(&opened.to_be_bytes());
                body.extend_from_slice(&accepted.to_be_bytes());
            }
            Self::Report {
                throttled,
                throughput,
            } => {
                body.push(REPORT);
                body.push(u8::from(*throttled));
                body.extend_from_slice(&throughput.unwrap_or(u64::MAX).to_be_bytes());
            }
            Self::Decision(decision) => {
                body.push(DECISION);
                encode_decision(&mut body, decision);
            }
            Self::Evidence(evidence) => {
                body.push(EVIDENCE);
                encode_evidence(&mut body, evidence);
            }
            Self::Unknown(kind) => body.push(*kind),
        }
        let length = u32::try_from(body.len()).unwrap_or(u32::MAX);
        let mut frame = length.to_be_bytes().to_vec();
        frame.extend_from_slice(&body);
        frame
    }

    /// The message in a frame's body.
    ///
    /// # Errors
    ///
    /// * The body is malformed
    pub fn decode(body: &[u8]) -> io::Result<Self> {
        let (&kind, rest) = body.split_first().ok_or_else(malformed)?;
        Ok(match kind {
            HELLO => {
                if rest.len() < MAGIC.len() + 1 || rest[..MAGIC.len()] != MAGIC {
                    return Err(malformed());
                }
                let version = rest[MAGIC.len()];
                let rest = &rest[MAGIC.len() + 1..];
                if version != VERSION {
                    // A later version's layout is its own; only its number matters here.
                    return Ok(Self::Hello {
                        version,
                        link: [0; 16],
                        generation: 0,
                        may_create: false,
                        capabilities: 0,
                    });
                }
                if rest.len() < 16 + 4 + 1 {
                    return Err(malformed());
                }
                let mut link = [0; 16];
                link.copy_from_slice(&rest[..16]);
                let mut generation = [0; 4];
                generation.copy_from_slice(&rest[16..20]);
                Self::Hello {
                    version,
                    link,
                    generation: u32::from_be_bytes(generation),
                    may_create: rest[20] != 0,
                    capabilities: trailing_capabilities(&rest[21..]),
                }
            }
            ACK => Self::Ack {
                status: AckStatus::from_byte(*rest.first().ok_or_else(malformed)?),
                capabilities: trailing_capabilities(&rest[1..]),
            },
            CURRENT => Self::Current,
            DRAINING => Self::Draining,
            DRAINED => {
                if rest.len() < 16 {
                    return Err(malformed());
                }
                let mut opened = [0; 8];
                opened.copy_from_slice(&rest[..8]);
                let mut accepted = [0; 8];
                accepted.copy_from_slice(&rest[8..16]);
                Self::Drained {
                    opened: u64::from_be_bytes(opened),
                    accepted: u64::from_be_bytes(accepted),
                }
            }
            REPORT => {
                if rest.len() < 9 {
                    return Err(malformed());
                }
                let mut throughput = [0; 8];
                throughput.copy_from_slice(&rest[1..9]);
                let throughput = u64::from_be_bytes(throughput);
                Self::Report {
                    throttled: rest[0] != 0,
                    throughput: (throughput != u64::MAX).then_some(throughput),
                }
            }
            DECISION => match decode_decision(&mut Cursor(rest)) {
                Ok(Some(decision)) => Self::Decision(Box::new(decision)),
                Ok(None) => Self::Unknown(DECISION),
                Err(error) => {
                    log::debug!("skipped a link decision this side cannot read: {error}");
                    Self::Unknown(DECISION)
                }
            },
            EVIDENCE => match decode_evidence(&mut Cursor(rest)) {
                Ok(evidence) => Self::Evidence(Box::new(evidence)),
                Err(error) => {
                    log::debug!("skipped throttle evidence this side cannot read: {error}");
                    Self::Unknown(EVIDENCE)
                }
            },
            other => Self::Unknown(other),
        })
    }

    /// Write it to `writer` and flush.
    ///
    /// # Errors
    ///
    /// * Writing fails
    pub async fn write<W: AsyncWrite + Unpin + ?Sized>(&self, writer: &mut W) -> io::Result<()> {
        writer.write_all(&self.encode()).await?;
        writer.flush().await
    }

    /// The next message from `reader`; `None` at the end of the stream.
    ///
    /// # Errors
    ///
    /// * Reading fails, or the frame is malformed or too large
    pub async fn read<R: AsyncRead + Unpin + ?Sized>(reader: &mut R) -> io::Result<Option<Self>> {
        let mut length = [0; 4];
        match reader.read_exact(&mut length).await {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error),
        }
        let length = usize::try_from(u32::from_be_bytes(length)).unwrap_or(usize::MAX);
        if length == 0 || length > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "link control frame too large",
            ));
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).await?;
        Self::decode(&body).map(Some)
    }
}

/// The capabilities a hello or ack ends with: 0 when it ends before them
/// (a side from before capabilities, or one with none).
fn trailing_capabilities(rest: &[u8]) -> u32 {
    rest.get(..4)
        .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
        .map_or(0, u32::from_be_bytes)
}

/// A duration on the wire: microseconds, saturating below the `None` mark.
fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros())
        .unwrap_or(u64::MAX - 1)
        .min(u64::MAX - 1)
}

fn put_optional_duration(body: &mut Vec<u8>, duration: Option<Duration>) {
    body.extend_from_slice(&duration.map_or(u64::MAX, micros).to_be_bytes());
}

fn put_optional_u32(body: &mut Vec<u8>, value: Option<u32>) {
    body.extend_from_slice(&value.unwrap_or(u32::MAX).to_be_bytes());
}

/// `name`, cut to [`MAX_NAME_LEN`] bytes at a character boundary, after its
/// length byte.
fn put_name(body: &mut Vec<u8>, name: &str) {
    let mut end = name.len().min(MAX_NAME_LEN);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    #[allow(clippy::cast_possible_truncation)] // At most MAX_NAME_LEN (64).
    body.push(end as u8);
    body.extend_from_slice(&name.as_bytes()[..end]);
}

const fn reason_byte(reason: &SwitchReason) -> u8 {
    match reason {
        SwitchReason::First => 0,
        SwitchReason::Better => 1,
        SwitchReason::Failover => 2,
        SwitchReason::Throttled => 3,
        SwitchReason::Peer => 4,
    }
}

const fn reason_from_byte(byte: u8) -> Option<SwitchReason> {
    Some(match byte {
        0 => SwitchReason::First,
        1 => SwitchReason::Better,
        2 => SwitchReason::Failover,
        3 => SwitchReason::Throttled,
        4 => SwitchReason::Peer,
        _ => return None,
    })
}

/// A decision's body, within the bounds: the best
/// [`MAX_DECISION_CANDIDATES`] candidates, each with its first
/// [`MAX_DECISION_CRITERIA`] criteria, names cut to [`MAX_NAME_LEN`].
fn encode_decision(body: &mut Vec<u8>, decision: &RouteDecision) {
    put_optional_u32(body, decision.current);
    put_optional_u32(body, decision.best);
    put_optional_u32(body, decision.chosen);
    match &decision.outcome {
        DecisionOutcome::Keep => body.push(0),
        DecisionOutcome::Switch { reason } => {
            body.push(1);
            body.push(reason_byte(reason));
        }
        DecisionOutcome::NotBetterEnough { improvement } => {
            body.push(2);
            body.extend_from_slice(&improvement.to_bits().to_be_bytes());
        }
        DecisionOutcome::Settling { remaining } => {
            body.push(3);
            body.extend_from_slice(&micros(*remaining).to_be_bytes());
        }
    }
    let candidates = &decision.candidates[..decision.candidates.len().min(MAX_DECISION_CANDIDATES)];
    #[allow(clippy::cast_possible_truncation)] // At most MAX_DECISION_CANDIDATES (8).
    body.push(candidates.len() as u8);
    for candidate in candidates {
        body.extend_from_slice(&candidate.route.to_be_bytes());
        put_name(body, &candidate.backend);
        match &candidate.kind {
            RouteKind::Direct => {
                body.push(0);
                put_name(body, "");
            }
            RouteKind::Relayed { relay } => {
                body.push(1);
                put_name(body, relay);
            }
            RouteKind::Other { kind } => {
                body.push(2);
                put_name(body, kind);
            }
            _ => {
                body.push(2);
                put_name(body, "unknown");
            }
        }
        put_optional_duration(body, candidate.rtt);
        body.extend_from_slice(&candidate.throughput.unwrap_or(u64::MAX).to_be_bytes());
        body.push(u8::from(candidate.throttled));
        body.extend_from_slice(&candidate.total.to_bits().to_be_bytes());
        let criteria = &candidate.breakdown[..candidate.breakdown.len().min(MAX_DECISION_CRITERIA)];
        #[allow(clippy::cast_possible_truncation)] // At most MAX_DECISION_CRITERIA (16).
        body.push(criteria.len() as u8);
        for part in criteria {
            put_name(body, &part.criterion);
            body.extend_from_slice(&part.weight.to_bits().to_be_bytes());
            body.extend_from_slice(&part.score.to_bits().to_be_bytes());
        }
    }
}

/// Evidence's body: the latest [`MAX_EVIDENCE_RATES`] rates.
fn encode_evidence(body: &mut Vec<u8>, evidence: &ThrottleEvidence) {
    let rates = &evidence.rates[evidence.rates.len().saturating_sub(MAX_EVIDENCE_RATES)..];
    #[allow(clippy::cast_possible_truncation)] // At most MAX_EVIDENCE_RATES (32).
    body.push(rates.len() as u8);
    for rate in rates {
        body.extend_from_slice(&rate.to_be_bytes());
    }
    put_optional_duration(body, evidence.rtt);
    put_optional_duration(body, evidence.min_rtt);
    body.extend_from_slice(&micros(evidence.hold).to_be_bytes());
    body.extend_from_slice(&evidence.strikes.to_be_bytes());
}

/// Reads a frame body front to back; running out is malformed.
struct Cursor<'a>(&'a [u8]);

fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed link control")
}

impl Cursor<'_> {
    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let (head, rest) = self.0.split_at_checked(N).ok_or_else(malformed)?;
        self.0 = rest;
        <[u8; N]>::try_from(head).map_err(|_| malformed())
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take::<1>()?[0])
    }

    fn u32(&mut self) -> io::Result<u32> {
        self.take().map(u32::from_be_bytes)
    }

    fn u64(&mut self) -> io::Result<u64> {
        self.take().map(u64::from_be_bytes)
    }

    fn f64(&mut self) -> io::Result<f64> {
        self.u64().map(f64::from_bits)
    }

    fn optional_u32(&mut self) -> io::Result<Option<u32>> {
        self.u32().map(|value| (value != u32::MAX).then_some(value))
    }

    fn optional_u64(&mut self) -> io::Result<Option<u64>> {
        self.u64().map(|value| (value != u64::MAX).then_some(value))
    }

    fn optional_duration(&mut self) -> io::Result<Option<Duration>> {
        self.optional_u64()
            .map(|value| value.map(Duration::from_micros))
    }

    /// A name: at most [`MAX_NAME_LEN`] bytes, else malformed.
    fn name(&mut self) -> io::Result<String> {
        let length = usize::from(self.u8()?);
        if length > MAX_NAME_LEN {
            return Err(malformed());
        }
        let (bytes, rest) = self.0.split_at_checked(length).ok_or_else(malformed)?;
        self.0 = rest;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// A decision from its body; `None` for an outcome or switch reason this
/// side does not know (a later version's).
///
/// # Errors
///
/// * The body is malformed, or past the bounds
fn decode_decision(cursor: &mut Cursor<'_>) -> io::Result<Option<RouteDecision>> {
    let current = cursor.optional_u32()?;
    let best = cursor.optional_u32()?;
    let chosen = cursor.optional_u32()?;
    let outcome = match cursor.u8()? {
        0 => DecisionOutcome::Keep,
        1 => match reason_from_byte(cursor.u8()?) {
            Some(reason) => DecisionOutcome::Switch { reason },
            None => return Ok(None),
        },
        2 => DecisionOutcome::NotBetterEnough {
            improvement: cursor.f64()?,
        },
        3 => DecisionOutcome::Settling {
            remaining: Duration::from_micros(cursor.u64()?),
        },
        _ => return Ok(None),
    };
    let count = usize::from(cursor.u8()?);
    if count > MAX_DECISION_CANDIDATES {
        return Err(malformed());
    }
    let mut candidates = Vec::with_capacity(count);
    for _ in 0..count {
        let route = cursor.u32()?;
        let backend = cursor.name()?;
        let kind = match (cursor.u8()?, cursor.name()?) {
            (0, _) => RouteKind::Direct,
            (1, relay) => RouteKind::Relayed { relay },
            (_, kind) => RouteKind::Other { kind },
        };
        let rtt = cursor.optional_duration()?;
        let throughput = cursor.optional_u64()?;
        let throttled = cursor.u8()? != 0;
        let total = cursor.f64()?;
        let parts = usize::from(cursor.u8()?);
        if parts > MAX_DECISION_CRITERIA {
            return Err(malformed());
        }
        let mut breakdown = Vec::with_capacity(parts);
        for _ in 0..parts {
            breakdown.push(CriterionScore {
                criterion: cursor.name()?,
                weight: cursor.f64()?,
                score: cursor.f64()?,
            });
        }
        candidates.push(ScoredRoute {
            route,
            backend,
            kind,
            rtt,
            throughput,
            throttled,
            total,
            breakdown,
        });
    }
    Ok(Some(RouteDecision {
        at: switchy_time::now(),
        candidates,
        current,
        best,
        chosen,
        outcome,
    }))
}

/// Evidence from its body, as the peer's.
///
/// # Errors
///
/// * The body is malformed, or past the bounds
fn decode_evidence(cursor: &mut Cursor<'_>) -> io::Result<ThrottleEvidence> {
    let count = usize::from(cursor.u8()?);
    if count > MAX_EVIDENCE_RATES {
        return Err(malformed());
    }
    let rates = (0..count)
        .map(|_| cursor.u64())
        .collect::<io::Result<Vec<u64>>>()?;
    Ok(ThrottleEvidence {
        source: ThrottleSource::Peer,
        rates,
        rtt: cursor.optional_duration()?,
        min_rtt: cursor.optional_duration()?,
        hold: Duration::from_micros(cursor.u64()?),
        strikes: cursor.u32()?,
    })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test_log::test]
    fn messages_round_trip() {
        let messages = [
            Control::Hello {
                version: VERSION,
                link: [7; 16],
                generation: 3,
                may_create: true,
                capabilities: CAPABILITIES,
            },
            Control::Hello {
                version: VERSION,
                link: [7; 16],
                generation: 3,
                may_create: false,
                capabilities: 0,
            },
            Control::Ack {
                status: AckStatus::Accepted,
                capabilities: CAPABILITIES,
            },
            Control::Ack {
                status: AckStatus::UnknownLink,
                capabilities: 0,
            },
            Control::Ack {
                status: AckStatus::UnsupportedVersion,
                capabilities: 0,
            },
            Control::Ack {
                status: AckStatus::Busy,
                capabilities: 1 << 31,
            },
            Control::Current,
            Control::Draining,
            Control::Drained {
                opened: 3,
                accepted: u64::MAX - 1,
            },
            Control::Report {
                throttled: true,
                throughput: Some(12_345),
            },
            Control::Report {
                throttled: false,
                throughput: None,
            },
            Control::Evidence(Box::new(evidence(vec![1, 2, 3]))),
            Control::Unknown(200),
        ];
        for message in messages {
            let frame = message.encode();
            assert_eq!(Control::decode(&frame[4..]).unwrap(), message);
        }
    }

    fn evidence(rates: Vec<u64>) -> ThrottleEvidence {
        ThrottleEvidence {
            source: ThrottleSource::Peer,
            rates,
            rtt: Some(Duration::from_millis(80)),
            min_rtt: None,
            hold: Duration::from_secs(60),
            strikes: 2,
        }
    }

    fn scored(route: u32, backend: &str, kind: RouteKind, criteria: usize) -> ScoredRoute {
        ScoredRoute {
            route,
            backend: backend.to_string(),
            kind,
            rtt: Some(Duration::from_micros(20_500)),
            throughput: route.is_multiple_of(2).then_some(1_000_000),
            throttled: route == 1,
            total: 3.25,
            breakdown: (0..criteria)
                .map(|index| CriterionScore {
                    criterion: format!("custom:{index}"),
                    weight: 1.5,
                    score: 0.125,
                })
                .collect(),
        }
    }

    fn decision(outcome: DecisionOutcome, candidates: Vec<ScoredRoute>) -> RouteDecision {
        RouteDecision {
            at: std::time::SystemTime::UNIX_EPOCH,
            best: candidates.first().map(|candidate| candidate.route),
            candidates,
            current: Some(1),
            chosen: Some(0),
            outcome,
        }
    }

    /// The decision in `frame`, its receive time set back to the epoch.
    fn decoded(frame: &[u8]) -> RouteDecision {
        let Control::Decision(mut decision) = Control::decode(&frame[4..]).unwrap() else {
            panic!("not a decision");
        };
        decision.at = std::time::SystemTime::UNIX_EPOCH;
        *decision
    }

    #[test_log::test]
    fn decisions_round_trip_with_every_outcome_and_kind() {
        let candidates = vec![
            scored(0, "p2p", RouteKind::Direct, 4),
            scored(
                1,
                "relay",
                RouteKind::Relayed {
                    relay: "https://relay.example".to_string(),
                },
                4,
            ),
            scored(
                2,
                "lan",
                RouteKind::Other {
                    kind: "lan".to_string(),
                },
                0,
            ),
        ];
        for outcome in [
            DecisionOutcome::Keep,
            DecisionOutcome::Switch {
                reason: SwitchReason::Throttled,
            },
            DecisionOutcome::Switch {
                reason: SwitchReason::First,
            },
            DecisionOutcome::NotBetterEnough { improvement: 0.15 },
            DecisionOutcome::Settling {
                remaining: Duration::from_millis(1500),
            },
        ] {
            let decision = decision(outcome, candidates.clone());
            let frame = Control::Decision(Box::new(decision.clone())).encode();
            assert_eq!(decoded(&frame), decision);
        }
        let empty = RouteDecision {
            current: None,
            best: None,
            chosen: None,
            ..decision(DecisionOutcome::Keep, Vec::new())
        };
        let frame = Control::Decision(Box::new(empty.clone())).encode();
        assert_eq!(decoded(&frame), empty);
    }

    /// The sender keeps a decision within the bounds, however much the
    /// policy produced, and the largest frame fits the frame limit.
    #[test_log::test]
    fn decisions_are_bounded() {
        let long = "ü".repeat(MAX_NAME_LEN);
        let candidates: Vec<ScoredRoute> = (0..20)
            .map(|route| {
                let mut candidate = scored(
                    route,
                    &long,
                    RouteKind::Relayed {
                        relay: long.clone(),
                    },
                    40,
                );
                for part in &mut candidate.breakdown {
                    part.criterion.clone_from(&long);
                }
                candidate
            })
            .collect();
        let decision = decision(
            DecisionOutcome::Switch {
                reason: SwitchReason::Better,
            },
            candidates,
        );
        let frame = Control::Decision(Box::new(decision)).encode();
        assert!(frame.len() - 4 <= MAX_DECISION_FRAME, "{}", frame.len());
        let decoded = decoded(&frame);
        assert_eq!(decoded.candidates.len(), MAX_DECISION_CANDIDATES);
        let truncated = "ü".repeat(MAX_NAME_LEN / 2);
        for candidate in &decoded.candidates {
            assert_eq!(candidate.backend, truncated);
            assert_eq!(
                candidate.kind,
                RouteKind::Relayed {
                    relay: truncated.clone()
                }
            );
            assert_eq!(candidate.breakdown.len(), MAX_DECISION_CRITERIA);
            assert!(
                candidate
                    .breakdown
                    .iter()
                    .all(|part| part.criterion == truncated)
            );
        }

        let rates: Vec<u64> = (0..100).collect();
        let frame = Control::Evidence(Box::new(evidence(rates))).encode();
        let Control::Evidence(decoded) = Control::decode(&frame[4..]).unwrap() else {
            panic!("not evidence");
        };
        assert_eq!(decoded.rates, (68..100).collect::<Vec<u64>>());
    }

    /// A decision or evidence frame past this version's bounds (as a later
    /// version with larger ones may send) or cut short is skipped, not kept
    /// (a peer cannot make this side keep more) and not an error that would
    /// end the control stream.
    #[test_log::test]
    fn frames_past_the_bounds_are_skipped() {
        let mut body = vec![DECISION];
        body.extend_from_slice(&[0xff; 12]);
        body.push(0);
        body.push(u8::try_from(MAX_DECISION_CANDIDATES + 1).unwrap());
        assert_eq!(Control::decode(&body).unwrap(), Control::Unknown(DECISION));

        let mut body = vec![DECISION];
        body.extend_from_slice(&[0xff; 12]);
        body.push(0);
        body.push(1);
        body.extend_from_slice(&0_u32.to_be_bytes());
        body.push(u8::try_from(MAX_NAME_LEN + 1).unwrap());
        body.extend_from_slice(&[b'a'; MAX_NAME_LEN + 1]);
        assert_eq!(Control::decode(&body).unwrap(), Control::Unknown(DECISION));

        let mut body = vec![EVIDENCE, u8::try_from(MAX_EVIDENCE_RATES + 1).unwrap()];
        body.extend_from_slice(&[0; 8 * (MAX_EVIDENCE_RATES + 1) + 28]);
        assert_eq!(Control::decode(&body).unwrap(), Control::Unknown(EVIDENCE));

        // Cut short.
        let frame = Control::Evidence(Box::new(evidence(vec![1]))).encode();
        assert_eq!(
            Control::decode(&frame[4..frame.len() - 1]).unwrap(),
            Control::Unknown(EVIDENCE)
        );
    }

    /// After a decision past the bounds, the stream's next message still
    /// reads: the control reader keeps going.
    #[test_log::test(switchy_async::test)]
    async fn a_message_after_an_over_bound_decision_still_reads() {
        let mut body = vec![DECISION];
        body.extend_from_slice(&[0xff; 12]);
        body.push(0);
        body.push(u8::try_from(MAX_DECISION_CANDIDATES + 2).unwrap());
        body.extend_from_slice(&[0; 64]);
        let mut stream = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
        stream.extend_from_slice(&body);
        stream.extend_from_slice(&Control::Current.encode());
        stream.extend_from_slice(&Control::Draining.encode());
        let mut reader = stream.as_slice();
        assert_eq!(
            Control::read(&mut reader).await.unwrap(),
            Some(Control::Unknown(DECISION))
        );
        assert_eq!(
            Control::read(&mut reader).await.unwrap(),
            Some(Control::Current)
        );
        assert_eq!(
            Control::read(&mut reader).await.unwrap(),
            Some(Control::Draining)
        );
        assert_eq!(Control::read(&mut reader).await.unwrap(), None);
    }

    /// A later version's outcome or switch reason is skipped, not an error
    /// that would end the control stream.
    #[test_log::test]
    fn a_decision_this_side_cannot_read_is_skipped() {
        let mut body = vec![DECISION];
        body.extend_from_slice(&[0xff; 12]);
        body.push(9);
        assert_eq!(Control::decode(&body).unwrap(), Control::Unknown(DECISION));
        let mut body = vec![DECISION];
        body.extend_from_slice(&[0xff; 12]);
        body.extend_from_slice(&[1, 99, 0]);
        assert_eq!(Control::decode(&body).unwrap(), Control::Unknown(DECISION));
    }

    /// A side without capabilities writes the version 1 hello and ack byte
    /// for byte, and reads theirs (which end before any capabilities) as
    /// having none; a hello or ack with capabilities starts with exactly
    /// what a side from before them reads.
    #[test_log::test]
    fn capabilities_keep_the_old_wire() {
        let old_hello = |may_create: bool| {
            let mut body = vec![HELLO];
            body.extend_from_slice(&MAGIC);
            body.push(VERSION);
            body.extend_from_slice(&[7; 16]);
            body.extend_from_slice(&3_u32.to_be_bytes());
            body.push(u8::from(may_create));
            body
        };
        let without = Control::Hello {
            version: VERSION,
            link: [7; 16],
            generation: 3,
            may_create: true,
            capabilities: 0,
        };
        assert_eq!(without.encode()[4..], old_hello(true));
        assert_eq!(Control::decode(&old_hello(true)).unwrap(), without);
        let with = Control::Hello {
            version: VERSION,
            link: [7; 16],
            generation: 3,
            may_create: true,
            capabilities: CAPABILITIES,
        }
        .encode();
        assert_eq!(with[4..4 + old_hello(true).len()], old_hello(true));
        assert_eq!(with.len() - 4, old_hello(true).len() + 4);

        let old_ack = [ACK, 0];
        let without = Control::Ack {
            status: AckStatus::Accepted,
            capabilities: 0,
        };
        assert_eq!(without.encode()[4..], old_ack);
        assert_eq!(Control::decode(&old_ack).unwrap(), without);
        let with = Control::Ack {
            status: AckStatus::Accepted,
            capabilities: CAPABILITIES,
        }
        .encode();
        assert_eq!(with[4..6], old_ack);
        // Bits this side does not know are kept (and ignored by the link).
        assert_eq!(
            Control::decode(&with[4..]).unwrap(),
            Control::Ack {
                status: AckStatus::Accepted,
                capabilities: CAPABILITIES
            }
        );
    }

    #[test_log::test]
    fn a_later_hello_version_decodes_to_its_number() {
        let mut body = vec![HELLO];
        body.extend_from_slice(&MAGIC);
        body.push(VERSION + 1);
        body.extend_from_slice(b"whatever a later version sends");
        let Control::Hello { version, .. } = Control::decode(&body).unwrap() else {
            panic!("not a hello");
        };
        assert_eq!(version, VERSION + 1);
    }

    #[test_log::test]
    fn a_stream_that_is_not_a_link_is_rejected() {
        assert!(Control::decode(b"\x01GET / HTTP/1.1").is_err());
        assert!(Control::decode(&[]).is_err());
    }
}
