//! The simulator's wire format: what endpoints and relays send each other as
//! `switchy_network` datagrams.
//!
//! Everything is length-checked on decode; a datagram that does not decode is
//! dropped, as a real transport drops garbage.

use crate::identity::{KEY_LENGTH, SIGNATURE_LENGTH};

/// The format's version, first in every hello so mismatched peers are refused.
pub const VERSION: u8 = 1;

/// A datagram on the simulated network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// Endpoint to relay: deliver to me what is sent to `peer`.
    RelayRegister {
        /// The registering endpoint.
        peer: [u8; KEY_LENGTH],
    },
    /// Endpoint to relay: forward `payload` to `to`.
    RelayForward {
        /// The sender (the relay registers it too, so replies find it).
        from: [u8; KEY_LENGTH],
        /// The receiver.
        to: [u8; KEY_LENGTH],
        /// An encoded [`Packet`].
        payload: Vec<u8>,
    },
    /// Relay to endpoint: the registration is in place.
    RelayRegistered,
    /// Relay to endpoint: `payload` from `from`.
    RelayDeliver {
        /// The sender, as the relay knows it.
        from: [u8; KEY_LENGTH],
        /// An encoded [`Packet`].
        payload: Vec<u8>,
    },
    /// Endpoint to endpoint, directly: an encoded [`Packet`].
    Peer(Vec<u8>),
    /// Relay to endpoint: it will not register or forward for the endpoint.
    RelayRefused {
        /// Why, for people.
        reason: String,
    },
}

const TAG_REGISTER: u8 = 1;
const TAG_FORWARD: u8 = 2;
const TAG_REGISTERED: u8 = 3;
use std::net::SocketAddr;

const TAG_DELIVER: u8 = 4;
const TAG_PEER: u8 = 5;
const TAG_REFUSED: u8 = 6;

impl Message {
    /// The message's bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        match self {
            Self::RelayRegister { peer } => {
                w.u8(TAG_REGISTER);
                w.raw(peer);
            }
            Self::RelayForward { from, to, payload } => {
                w.u8(TAG_FORWARD);
                w.raw(from);
                w.raw(to);
                w.raw(payload);
            }
            Self::RelayRegistered => w.u8(TAG_REGISTERED),
            Self::RelayDeliver { from, payload } => {
                w.u8(TAG_DELIVER);
                w.raw(from);
                w.raw(payload);
            }
            Self::Peer(payload) => {
                w.u8(TAG_PEER);
                w.raw(payload);
            }
            Self::RelayRefused { reason } => {
                w.u8(TAG_REFUSED);
                w.raw(reason.as_bytes());
            }
        }
        w.0
    }

    /// The message in `bytes`, if they are one.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);
        Some(match r.u8()? {
            TAG_REGISTER => Self::RelayRegister { peer: r.array()? },
            TAG_FORWARD => Self::RelayForward {
                from: r.array()?,
                to: r.array()?,
                payload: r.rest().to_vec(),
            },
            TAG_REGISTERED => Self::RelayRegistered,
            TAG_DELIVER => Self::RelayDeliver {
                from: r.array()?,
                payload: r.rest().to_vec(),
            },
            TAG_PEER => Self::Peer(r.rest().to_vec()),
            TAG_REFUSED => Self::RelayRefused {
                reason: String::from_utf8_lossy(r.rest()).into_owned(),
            },
            _ => return None,
        })
    }
}

/// Transport parameters each side announces in its hello.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    /// The announcer's idle timeout, in milliseconds.
    pub idle_ms: u64,
    /// How many bytes the announcer accepts unread on one stream.
    pub window: u32,
    /// How many streams the announcer lets the other side open at once.
    pub max_streams: u32,
    /// Whether the announcer carries datagrams.
    pub datagrams: bool,
}

/// Where the announcer may be reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hints {
    /// Its node.
    pub node: String,
    /// Its socket addresses.
    pub addrs: Vec<SocketAddr>,
    /// Its relays' nodes.
    pub relays: Vec<String>,
}

/// A dialer's first packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    /// The dialer's connection id.
    pub client_cid: u64,
    /// The dialer's identity (proven in [`Packet::Confirm`]).
    pub client: [u8; KEY_LENGTH],
    /// The identity the dialer wants.
    pub target: [u8; KEY_LENGTH],
    /// The application protocol.
    pub protocol: Vec<u8>,
    /// The dialer's challenge.
    pub nonce: [u8; 32],
    /// The dialer's parameters.
    pub params: Params,
    /// Where the dialer may be reached.
    pub hints: Hints,
}

/// The acceptor's answer to a [`Hello`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelloReply {
    /// The dialer's connection id.
    pub client_cid: u64,
    /// The acceptor's connection id.
    pub server_cid: u64,
    /// The acceptor's identity.
    pub server: [u8; KEY_LENGTH],
    /// The acceptor's challenge.
    pub nonce: [u8; 32],
    /// The acceptor's parameters.
    pub params: Params,
    /// Where the acceptor may be reached.
    pub hints: Hints,
    /// The acceptor's signature of the handshake transcript.
    pub signature: [u8; SIGNATURE_LENGTH],
}

/// What a receiver has: every packet below `next`, and these ranges
/// (`start..end`) above it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AckInfo {
    /// The first packet not received.
    pub next: u64,
    /// Ranges received beyond `next`.
    pub ranges: Vec<(u64, u64)>,
    /// The largest transmission number (see [`Packet::Reliable::tx`])
    /// received, if any: which transmission of a retransmitted packet
    /// arrived, as a QUIC packet number says.
    pub largest_tx: Option<u64>,
}

/// A packet between two endpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    /// Dialer to acceptor.
    Hello(Hello),
    /// Acceptor to dialer.
    HelloReply(HelloReply),
    /// Dialer to acceptor: the dialer's proof.
    Confirm {
        /// The acceptor's connection id.
        server_cid: u64,
        /// The dialer's signature of the handshake transcript.
        signature: [u8; SIGNATURE_LENGTH],
    },
    /// Acceptor to dialer: the hello is refused.
    Refuse {
        /// The dialer's connection id.
        client_cid: u64,
        /// The transport code.
        code: u64,
        /// Why.
        reason: Vec<u8>,
    },
    /// Reliable, ordered frames.
    Reliable {
        /// The receiver's connection id.
        cid: u64,
        /// The packet's sequence number.
        seq: u64,
        /// This transmission's number: it grows with every reliable packet
        /// sent, retransmissions included (a sequence number stays the
        /// same across them).
        tx: u64,
        /// What the sender has received.
        ack: AckInfo,
        /// Encoded [`Frame`]s.
        frames: Vec<u8>,
    },
    /// What the sender has received, alone.
    Ack {
        /// The receiver's connection id.
        cid: u64,
        /// What the sender has received.
        ack: AckInfo,
    },
    /// A probe of a path, answered by [`Packet::Pong`] on the same path.
    Ping {
        /// The receiver's connection id.
        cid: u64,
        /// Echoed in the pong.
        nonce: u64,
    },
    /// The answer to a [`Packet::Ping`].
    Pong {
        /// The receiver's connection id.
        cid: u64,
        /// The ping's nonce.
        nonce: u64,
    },
    /// An unreliable datagram.
    Datagram {
        /// The receiver's connection id.
        cid: u64,
        /// The application's bytes.
        data: Vec<u8>,
    },
    /// The connection is closed.
    Close {
        /// The receiver's connection id.
        cid: u64,
        /// The sender's: a dial that reached several endpoints of the peer
        /// has a half-open connection at each, and only the one it settled on
        /// may close it.
        from: u64,
        /// Whether the application (not the transport) closed it.
        application: bool,
        /// The code.
        code: u64,
        /// The reason.
        reason: Vec<u8>,
    },
}

const P_HELLO: u8 = 1;
const P_HELLO_REPLY: u8 = 2;
const P_CONFIRM: u8 = 3;
const P_REFUSE: u8 = 4;
const P_RELIABLE: u8 = 5;
const P_ACK: u8 = 6;
const P_PING: u8 = 7;
const P_PONG: u8 = 8;
const P_DATAGRAM: u8 = 9;
const P_CLOSE: u8 = 10;

impl Packet {
    /// The packet's bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        match self {
            Self::Hello(hello) => {
                w.u8(P_HELLO);
                w.u8(VERSION);
                w.u64(hello.client_cid);
                w.raw(&hello.client);
                w.raw(&hello.target);
                w.bytes(&hello.protocol);
                w.raw(&hello.nonce);
                w.params(hello.params);
                w.hints(&hello.hints);
            }
            Self::HelloReply(reply) => {
                w.u8(P_HELLO_REPLY);
                w.u64(reply.client_cid);
                w.u64(reply.server_cid);
                w.raw(&reply.server);
                w.raw(&reply.nonce);
                w.params(reply.params);
                w.hints(&reply.hints);
                w.raw(&reply.signature);
            }
            Self::Confirm {
                server_cid,
                signature,
            } => {
                w.u8(P_CONFIRM);
                w.u64(*server_cid);
                w.raw(signature);
            }
            Self::Refuse {
                client_cid,
                code,
                reason,
            } => {
                w.u8(P_REFUSE);
                w.u64(*client_cid);
                w.u64(*code);
                w.bytes(reason);
            }
            Self::Reliable {
                cid,
                seq,
                tx,
                ack,
                frames,
            } => {
                w.u8(P_RELIABLE);
                w.u64(*cid);
                w.u64(*seq);
                w.u64(*tx);
                w.ack(ack);
                w.raw(frames);
            }
            Self::Ack { cid, ack } => {
                w.u8(P_ACK);
                w.u64(*cid);
                w.ack(ack);
            }
            Self::Ping { cid, nonce } => {
                w.u8(P_PING);
                w.u64(*cid);
                w.u64(*nonce);
            }
            Self::Pong { cid, nonce } => {
                w.u8(P_PONG);
                w.u64(*cid);
                w.u64(*nonce);
            }
            Self::Datagram { cid, data } => {
                w.u8(P_DATAGRAM);
                w.u64(*cid);
                w.raw(data);
            }
            Self::Close {
                cid,
                from,
                application,
                code,
                reason,
            } => {
                w.u8(P_CLOSE);
                w.u64(*cid);
                w.u64(*from);
                w.u8(u8::from(*application));
                w.u64(*code);
                w.bytes(reason);
            }
        }
        w.0
    }

    /// The packet in `bytes`, if they are one.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);
        Some(match r.u8()? {
            P_HELLO => {
                if r.u8()? != VERSION {
                    return None;
                }
                Self::Hello(Hello {
                    client_cid: r.u64()?,
                    client: r.array()?,
                    target: r.array()?,
                    protocol: r.bytes()?.to_vec(),
                    nonce: r.array()?,
                    params: r.params()?,
                    hints: r.hints()?,
                })
            }
            P_HELLO_REPLY => Self::HelloReply(HelloReply {
                client_cid: r.u64()?,
                server_cid: r.u64()?,
                server: r.array()?,
                nonce: r.array()?,
                params: r.params()?,
                hints: r.hints()?,
                signature: r.array()?,
            }),
            P_CONFIRM => Self::Confirm {
                server_cid: r.u64()?,
                signature: r.array()?,
            },
            P_REFUSE => Self::Refuse {
                client_cid: r.u64()?,
                code: r.u64()?,
                reason: r.bytes()?.to_vec(),
            },
            P_RELIABLE => Self::Reliable {
                cid: r.u64()?,
                seq: r.u64()?,
                tx: r.u64()?,
                ack: r.ack()?,
                frames: r.rest().to_vec(),
            },
            P_ACK => Self::Ack {
                cid: r.u64()?,
                ack: r.ack()?,
            },
            P_PING => Self::Ping {
                cid: r.u64()?,
                nonce: r.u64()?,
            },
            P_PONG => Self::Pong {
                cid: r.u64()?,
                nonce: r.u64()?,
            },
            P_DATAGRAM => Self::Datagram {
                cid: r.u64()?,
                data: r.rest().to_vec(),
            },
            P_CLOSE => Self::Close {
                cid: r.u64()?,
                from: r.u64()?,
                application: r.u8()? != 0,
                code: r.u64()?,
                reason: r.bytes()?.to_vec(),
            },
            _ => return None,
        })
    }

    /// The receiver's connection id, for packets of an established connection.
    #[must_use]
    pub const fn cid(&self) -> Option<u64> {
        match self {
            Self::Reliable { cid, .. }
            | Self::Ack { cid, .. }
            | Self::Ping { cid, .. }
            | Self::Pong { cid, .. }
            | Self::Datagram { cid, .. }
            | Self::Close { cid, .. } => Some(*cid),
            Self::Hello(_) | Self::HelloReply(_) | Self::Confirm { .. } | Self::Refuse { .. } => {
                None
            }
        }
    }
}

/// A frame of a reliable packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    /// Stream data at `offset`, ending the stream when `fin`.
    Stream {
        /// The stream.
        id: u64,
        /// Where `data` starts in the stream.
        offset: u64,
        /// Whether the stream ends after `data`.
        fin: bool,
        /// The bytes.
        data: Vec<u8>,
    },
    /// The sender abandoned its side of the stream.
    ResetStream {
        /// The stream.
        id: u64,
        /// The application's code.
        code: u64,
    },
    /// The receiver stopped reading the stream.
    StopSending {
        /// The stream.
        id: u64,
        /// The application's code.
        code: u64,
    },
    /// The receiver accepts bytes of the stream up to `max`.
    MaxStreamData {
        /// The stream.
        id: u64,
        /// The new limit.
        max: u64,
    },
    /// The receiver accepts streams up to `max` (a count of streams ever opened).
    MaxStreams {
        /// The new limit.
        max: u64,
    },
}

const F_STREAM: u8 = 1;
const F_RESET: u8 = 2;
const F_STOP: u8 = 3;
const F_MAX_DATA: u8 = 4;
const F_MAX_STREAMS: u8 = 5;

/// The bytes a stream frame takes besides its data.
pub const STREAM_FRAME_OVERHEAD: usize = 1 + 8 + 8 + 1 + 4;

/// The bytes the largest non-stream frame takes.
pub const CONTROL_FRAME_MAX: usize = 1 + 8 + 8;

impl Frame {
    /// Append the frame's bytes to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let mut w = Writer(std::mem::take(out));
        match self {
            Self::Stream {
                id,
                offset,
                fin,
                data,
            } => {
                w.u8(F_STREAM);
                w.u64(*id);
                w.u64(*offset);
                w.u8(u8::from(*fin));
                w.bytes(data);
            }
            Self::ResetStream { id, code } => {
                w.u8(F_RESET);
                w.u64(*id);
                w.u64(*code);
            }
            Self::StopSending { id, code } => {
                w.u8(F_STOP);
                w.u64(*id);
                w.u64(*code);
            }
            Self::MaxStreamData { id, max } => {
                w.u8(F_MAX_DATA);
                w.u64(*id);
                w.u64(*max);
            }
            Self::MaxStreams { max } => {
                w.u8(F_MAX_STREAMS);
                w.u64(*max);
            }
        }
        *out = w.0;
    }

    /// The frames in `bytes`, if they all decode.
    #[must_use]
    pub fn decode_all(bytes: &[u8]) -> Option<Vec<Self>> {
        let mut r = Reader(bytes);
        let mut frames = vec![];
        while !r.0.is_empty() {
            frames.push(match r.u8()? {
                F_STREAM => Self::Stream {
                    id: r.u64()?,
                    offset: r.u64()?,
                    fin: r.u8()? != 0,
                    data: r.bytes()?.to_vec(),
                },
                F_RESET => Self::ResetStream {
                    id: r.u64()?,
                    code: r.u64()?,
                },
                F_STOP => Self::StopSending {
                    id: r.u64()?,
                    code: r.u64()?,
                },
                F_MAX_DATA => Self::MaxStreamData {
                    id: r.u64()?,
                    max: r.u64()?,
                },
                F_MAX_STREAMS => Self::MaxStreams { max: r.u64()? },
                _ => return None,
            });
        }
        Some(frames)
    }
}

/// The bytes a handshake signature covers.
#[must_use]
pub fn transcript(
    role: &[u8],
    client: &[u8; KEY_LENGTH],
    server: &[u8; KEY_LENGTH],
    client_nonce: &[u8; 32],
    server_nonce: &[u8; 32],
    protocol: &[u8],
) -> Vec<u8> {
    let mut w = Writer::default();
    w.bytes(b"switchy-p2p-sim handshake");
    w.u8(VERSION);
    w.bytes(role);
    w.raw(client);
    w.raw(server);
    w.raw(client_nonce);
    w.raw(server_nonce);
    w.bytes(protocol);
    w.0
}

#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn raw(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.u32(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
        self.raw(bytes);
    }

    fn params(&mut self, params: Params) {
        self.u64(params.idle_ms);
        self.u32(params.window);
        self.u32(params.max_streams);
        self.u8(u8::from(params.datagrams));
    }

    fn hints(&mut self, hints: &Hints) {
        self.bytes(hints.node.as_bytes());
        self.u32(u32::try_from(hints.addrs.len()).unwrap_or(u32::MAX));
        for addr in &hints.addrs {
            self.bytes(addr.to_string().as_bytes());
        }
        self.u32(u32::try_from(hints.relays.len()).unwrap_or(u32::MAX));
        for relay in &hints.relays {
            self.bytes(relay.as_bytes());
        }
    }

    fn ack(&mut self, ack: &AckInfo) {
        self.u64(ack.next);
        // `u64::MAX` for none: transmission numbers never get there.
        self.u64(ack.largest_tx.unwrap_or(u64::MAX));
        self.u8(u8::try_from(ack.ranges.len()).unwrap_or(u8::MAX));
        for (start, end) in ack.ranges.iter().take(usize::from(u8::MAX)) {
            self.u64(*start);
            self.u64(*end);
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    const fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        if self.0.len() < count {
            return None;
        }
        let (head, tail) = self.0.split_at(count);
        self.0 = tail;
        Some(head)
    }

    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|x| x[0])
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N).and_then(|x| x.try_into().ok())
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_be_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_be_bytes)
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.u32()?).ok()?;
        self.take(len)
    }

    fn string(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }

    fn params(&mut self) -> Option<Params> {
        Some(Params {
            idle_ms: self.u64()?,
            window: self.u32()?,
            max_streams: self.u32()?,
            datagrams: self.u8()? != 0,
        })
    }

    fn hints(&mut self) -> Option<Hints> {
        let node = self.string()?;
        let count = self.u32()?;
        let mut addrs = vec![];
        for _ in 0..count {
            addrs.push(self.string()?.parse().ok()?);
        }
        let count = self.u32()?;
        let mut relays = vec![];
        for _ in 0..count {
            relays.push(self.string()?);
        }
        Some(Hints {
            node,
            addrs,
            relays,
        })
    }

    fn ack(&mut self) -> Option<AckInfo> {
        let next = self.u64()?;
        let largest_tx = Some(self.u64()?).filter(|x| *x != u64::MAX);
        let count = self.u8()?;
        let mut ranges = vec![];
        for _ in 0..count {
            ranges.push((self.u64()?, self.u64()?));
        }
        Some(AckInfo {
            next,
            ranges,
            largest_tx,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_and_frames_round_trip() {
        let hello = Packet::Hello(Hello {
            client_cid: 7,
            client: [1; 32],
            target: [2; 32],
            protocol: b"proto".to_vec(),
            nonce: [3; 32],
            params: Params {
                idle_ms: 5,
                window: 6,
                max_streams: 7,
                datagrams: true,
            },
            hints: Hints {
                node: "a".into(),
                addrs: vec!["10.0.0.1:4433".parse().unwrap()],
                relays: vec!["r".into()],
            },
        });
        assert_eq!(Packet::decode(&hello.encode()), Some(hello));
        let mut frames = vec![];
        let all = vec![
            Frame::Stream {
                id: 4,
                offset: 9,
                fin: true,
                data: b"xyz".to_vec(),
            },
            Frame::ResetStream { id: 1, code: 2 },
            Frame::StopSending { id: 1, code: 3 },
            Frame::MaxStreamData { id: 1, max: 99 },
            Frame::MaxStreams { max: 3 },
        ];
        for frame in &all {
            frame.encode_into(&mut frames);
        }
        assert_eq!(Frame::decode_all(&frames), Some(all));
        let reliable = Packet::Reliable {
            cid: 1,
            seq: 2,
            tx: 4,
            ack: AckInfo {
                next: 3,
                ranges: vec![(5, 7)],
                largest_tx: Some(6),
            },
            frames,
        };
        assert_eq!(Packet::decode(&reliable.encode()), Some(reliable));
        let message = Message::RelayForward {
            from: [1; 32],
            to: [2; 32],
            payload: b"p".to_vec(),
        };
        assert_eq!(Message::decode(&message.encode()), Some(message));
        let refused = Message::RelayRefused {
            reason: "not on the list".into(),
        };
        assert_eq!(Message::decode(&refused.encode()), Some(refused));
        assert_eq!(Packet::decode(&[P_HELLO, VERSION + 1]), None);
    }
}
