//! No cryptography at all, for simulated networks: what is sent can be read, and runs do not
//! depend on random keys.
//!
//! The handshake takes as many round trips as TLS 1.3, agrees on a protocol, and gives keys in
//! the same places. Tags are checksums, so damaged packets and those sealed with other keys are
//! told as they would be. Neither side can be mistaken for one that speaks TLS.

use crate::crypto::{
    ClientCrypto, Handshake, HeaderKey, Initial, Keys, PacketKey, Pair, ServerCrypto, Side, TAG,
};
use crate::error::Code;
use crate::packet::{ConnectionId, RETRY_TAG, SAMPLE};
use crate::varint::{self, Reader};

/// The alert `no_application_protocol`.
const NO_PROTOCOL: u8 = 120;
/// The alert `decode_error`.
const DECODE_ERROR: u8 = 50;

/// FNV-1a, over parts that are told apart.
fn hash(parts: &[&[u8]]) -> u64 {
    let mut state = 0xcbf2_9ce4_8422_2325_u64;
    let mut take = |byte: u8| state = (state ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
    for part in parts {
        part.len().to_be_bytes().into_iter().for_each(&mut take);
        part.iter().copied().for_each(&mut take);
    }
    state
}

/// The two halves of an array.
fn twice(value: u64) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&value.to_be_bytes());
    bytes[8..].copy_from_slice(&(!value).to_be_bytes());
    bytes
}

/// A client without encryption.
#[derive(Debug, Clone, Default)]
pub struct Client {
    /// The protocols it offers.
    pub protocols: Vec<Vec<u8>>,
}

/// A server without encryption.
#[derive(Debug, Clone, Default)]
pub struct Server {
    /// The protocols it accepts, the preferred first.
    pub protocols: Vec<Vec<u8>>,
    /// What tells its signatures from another's.
    pub secret: u64,
}

macro_rules! initial {
    ($side:ty) => {
        impl Initial for $side {
            fn initial_keys(&self, id: &ConnectionId, side: Side) -> Keys {
                keys(hash(&[b"initial", id]), side)
            }

            fn retry_tag(&self, original: &ConnectionId, packet: &[u8]) -> [u8; RETRY_TAG] {
                twice(hash(&[b"retry", original, packet]))
            }
        }
    };
}

initial!(Client);
initial!(Server);

impl ClientCrypto for Client {
    fn start(&self, name: &str, parameters: Vec<u8>) -> Result<Box<dyn Handshake>, String> {
        let mut hello = Vec::new();
        varint::put_bytes(&mut hello, name.as_bytes());
        varint::put_bytes(&mut hello, &parameters);
        let mut protocols = Vec::new();
        for protocol in &self.protocols {
            varint::put_bytes(&mut protocols, protocol);
        }
        varint::put_bytes(&mut hello, &protocols);
        Ok(Box::new(Session::new(
            Side::Client,
            Vec::new(),
            message(&hello),
        )))
    }
}

impl ServerCrypto for Server {
    fn start(&self, parameters: Vec<u8>) -> Result<Box<dyn Handshake>, String> {
        let mut session = Session::new(Side::Server, parameters, Vec::new());
        session.accepts.clone_from(&self.protocols);
        Ok(Box::new(session))
    }

    fn sign(&self, message: &[u8]) -> [u8; 32] {
        let mut signature = [0; 32];
        let secret = self.secret.to_be_bytes();
        signature[..16].copy_from_slice(&twice(hash(&[&secret, &[0], message])));
        signature[16..].copy_from_slice(&twice(hash(&[&secret, &[1], message])));
        signature
    }
}

fn message(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    varint::put_bytes(&mut out, body);
    out
}

/// How far a handshake is: which message is to come next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The hello of the other side.
    Hello,
    /// The end of its handshake.
    Finish,
    /// Nothing.
    Done,
}

struct Session {
    side: Side,
    step: Step,
    received: Vec<u8>,
    /// What to send at each level that is not written yet, with the seed of the keys that
    /// follow it.
    flights: std::collections::VecDeque<(Vec<u8>, Option<u64>)>,
    /// A server's own.
    parameters: Vec<u8>,
    accepts: Vec<Vec<u8>>,
    peer_parameters: Option<Vec<u8>>,
    protocol: Option<Vec<u8>>,
    name: Option<String>,
    /// The seed of the application keys, and how often they were updated.
    seed: u64,
    generation: u64,
}

impl Session {
    fn new(side: Side, parameters: Vec<u8>, hello: Vec<u8>) -> Self {
        Self {
            side,
            step: Step::Hello,
            received: Vec::new(),
            flights: if hello.is_empty() {
                std::collections::VecDeque::new()
            } else {
                [(hello, None)].into()
            },
            parameters,
            accepts: Vec::new(),
            peer_parameters: None,
            protocol: None,
            name: None,
            seed: 0,
            generation: 0,
        }
    }

    fn take(&mut self, body: &[u8]) -> Result<(), (Code, String)> {
        let malformed = |_| (Code::Crypto(DECODE_ERROR), "malformed handshake".to_owned());
        let mut reader = Reader::new(body);
        match (self.side, self.step) {
            (Side::Server, Step::Hello) => {
                let name = reader.bytes().map_err(malformed)?;
                self.name = Some(String::from_utf8_lossy(name).into_owned());
                self.peer_parameters = Some(reader.bytes().map_err(malformed)?.to_vec());
                let mut offers = Reader::new(reader.bytes().map_err(malformed)?);
                let mut offered = Vec::new();
                while !offers.is_empty() {
                    offered.push(offers.bytes().map_err(malformed)?);
                }
                self.protocol = self
                    .accepts
                    .iter()
                    .find(|accepted| offered.contains(&&accepted[..]))
                    .cloned();
                if self.protocol.is_none() && !(offered.is_empty() && self.accepts.is_empty()) {
                    let what = "no protocol in common".to_owned();
                    return Err((Code::Crypto(NO_PROTOCOL), what));
                }
                self.seed = hash(&[body, &self.parameters]);
                let seed = self.seed.to_be_bytes();
                self.flights
                    .push_back((message(&seed), Some(hash(&[b"handshake", &seed]))));
                let mut finish = Vec::new();
                varint::put_bytes(&mut finish, &self.parameters);
                varint::put_bytes(&mut finish, self.protocol.as_deref().unwrap_or_default());
                self.flights
                    .push_back((message(&finish), Some(hash(&[b"data", &seed, &[0]]))));
                self.step = Step::Finish;
            }
            (Side::Client, Step::Hello) => {
                let seed = body.try_into().map_err(|_| malformed(varint::Malformed))?;
                self.seed = u64::from_be_bytes(seed);
                self.flights
                    .push_back((Vec::new(), Some(hash(&[b"handshake", &seed]))));
                self.step = Step::Finish;
            }
            (Side::Client, Step::Finish) => {
                self.peer_parameters = Some(reader.bytes().map_err(malformed)?.to_vec());
                let protocol = reader.bytes().map_err(malformed)?;
                self.protocol = (!protocol.is_empty()).then(|| protocol.to_vec());
                let seed = self.seed.to_be_bytes();
                self.flights
                    .push_back((message(b"done"), Some(hash(&[b"data", &seed, &[0]]))));
                self.step = Step::Done;
            }
            (Side::Server, Step::Finish) => self.step = Step::Done,
            (_, Step::Done) => {
                let what = "a handshake message after the handshake".to_owned();
                return Err((Code::ProtocolViolation, what));
            }
        }
        Ok(())
    }
}

impl Handshake for Session {
    fn read(&mut self, bytes: &[u8]) -> Result<(), (Code, String)> {
        self.received.extend_from_slice(bytes);
        loop {
            let mut reader = Reader::new(&self.received);
            let Ok(body) = reader.bytes().map(<[u8]>::to_vec) else {
                return Ok(());
            };
            let read = reader.position();
            self.received.drain(..read);
            self.take(&body)?;
        }
    }

    fn write(&mut self, out: &mut Vec<u8>) -> Option<Keys> {
        let (bytes, seed) = self.flights.pop_front()?;
        out.extend_from_slice(&bytes);
        seed.map(|seed| keys(seed, self.side))
    }

    fn next_keys(&mut self) -> Pair<dyn PacketKey> {
        self.generation += 1;
        let generation = self.generation.to_be_bytes();
        packet_keys(
            hash(&[b"data", &self.seed.to_be_bytes(), &generation]),
            self.side,
        )
    }

    fn parameters(&self) -> Option<Vec<u8>> {
        self.peer_parameters.clone()
    }

    fn is_done(&self) -> bool {
        self.step == Step::Done
    }

    fn protocol(&self) -> Option<Vec<u8>> {
        self.protocol.clone()
    }

    fn server_name(&self) -> Option<String> {
        self.name.clone()
    }

    fn certificates(&self) -> Vec<Vec<u8>> {
        Vec::new()
    }
}

fn keys(seed: u64, side: Side) -> Keys {
    Keys {
        header: Pair {
            local: Box::new(Visible),
            remote: Box::new(Visible),
        },
        packet: packet_keys(seed, side),
    }
}

fn packet_keys(seed: u64, side: Side) -> Pair<dyn PacketKey> {
    let key = |from: Side| {
        Box::new(Checksum(hash(&[
            &seed.to_be_bytes(),
            &[u8::from(from == Side::Server)],
        ])))
    };
    let other = match side {
        Side::Client => Side::Server,
        Side::Server => Side::Client,
    };
    Pair {
        local: key(side),
        remote: key(other),
    }
}

/// Leaves headers as they are.
struct Visible;

impl HeaderKey for Visible {
    fn hide(&self, _: &[u8; SAMPLE], _: &mut u8, _: &mut [u8]) {}

    fn show(&self, _: &[u8; SAMPLE], _: &mut u8, _: &mut [u8]) {}
}

/// Seals with a checksum.
struct Checksum(u64);

impl Checksum {
    fn tag(&self, number: u64, header: &[u8], payload: &[u8]) -> [u8; TAG] {
        let (key, number) = (self.0.to_be_bytes(), number.to_be_bytes());
        twice(hash(&[&key, &number, header, payload]))
    }
}

impl PacketKey for Checksum {
    fn seal(&self, number: u64, header: &[u8], payload: &mut [u8]) -> Option<[u8; TAG]> {
        Some(self.tag(number, header, payload))
    }

    fn open(&self, number: u64, header: &[u8], payload: &mut [u8]) -> Option<usize> {
        let length = payload.len().checked_sub(TAG)?;
        let (payload, tag) = payload.split_at(length);
        (self.tag(number, header, payload) == tag).then_some(length)
    }

    // (Low, so that simulations get to see key updates.)
    fn seal_limit(&self) -> u64 {
        20_000
    }

    fn open_limit(&self) -> u64 {
        1 << 36
    }
}
