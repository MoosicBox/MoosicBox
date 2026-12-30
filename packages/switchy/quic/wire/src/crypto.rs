//! What a connection needs of its cryptography. Nothing here is any: see [`crate::tls`], and
//! [`crate::plain`] for simulations.

use crate::error::Code;
use crate::packet::{ConnectionId, RETRY_TAG, SAMPLE};

/// The bytes of the tag that ends each protected packet.
pub const TAG: usize = 16;

/// One of the two ends of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    /// The end that connects.
    Client,
    /// The end that accepts.
    Server,
}

/// Hides what a header says, in one direction.
pub trait HeaderKey: Send + Sync {
    /// Hide the low bits of `first` and the packet number.
    fn hide(&self, sample: &[u8; SAMPLE], first: &mut u8, number: &mut [u8]);
    /// Undo [`Self::hide`]. `number` is four bytes, of which only those that `first` tells of
    /// are changed.
    fn show(&self, sample: &[u8; SAMPLE], first: &mut u8, number: &mut [u8]);
}

/// Encrypts packets in one direction.
pub trait PacketKey: Send + Sync {
    /// Encrypt `payload` and return its tag. `None` if it cannot be.
    fn seal(&self, number: u64, header: &[u8], payload: &mut [u8]) -> Option<[u8; TAG]>;
    /// Decrypt `payload`, which ends with its tag, and return the length of what was in it.
    /// `None` if it is not from who has the key.
    fn open(&self, number: u64, header: &[u8], payload: &mut [u8]) -> Option<usize>;
    /// How many packets may be sealed with the key.
    fn seal_limit(&self) -> u64;
    /// How many packets may fail to open.
    fn open_limit(&self) -> u64;
}

/// The keys of both directions.
pub struct Pair<T: ?Sized> {
    /// For what is sent.
    pub local: Box<T>,
    /// For what is received.
    pub remote: Box<T>,
}

/// All keys of one level of encryption.
pub struct Keys {
    /// Those of the headers.
    pub header: Pair<dyn HeaderKey>,
    /// Those of what follows.
    pub packet: Pair<dyn PacketKey>,
}

/// One connection's handshake.
pub trait Handshake: Send {
    /// Take in handshake bytes, in order.
    ///
    /// # Errors
    ///
    /// * The code to close the connection with, and what is wrong
    fn read(&mut self, bytes: &[u8]) -> Result<(), (Code, String)>;
    /// Append handshake bytes to send. If it returns keys, what comes next belongs to the next
    /// level (first the handshake's, then the application's), and it is to be called again.
    fn write(&mut self, out: &mut Vec<u8>) -> Option<Keys>;
    /// The next application keys, for a key update.
    fn next_keys(&mut self) -> Pair<dyn PacketKey>;
    /// The peer's transport parameters, once they are known.
    fn parameters(&self) -> Option<Vec<u8>>;
    /// Whether the handshake is complete.
    fn is_done(&self) -> bool;
    /// The protocol agreed on (ALPN).
    fn protocol(&self) -> Option<Vec<u8>>;
    /// The name the client asked for.
    fn server_name(&self) -> Option<String>;
    /// The peer's certificates (DER), its own first.
    fn certificates(&self) -> Vec<Vec<u8>>;
}

/// The cryptography of either side that does not depend on a handshake.
pub trait Initial: Send + Sync {
    /// The keys of the first packets, of a client that sends to `id`.
    fn initial_keys(&self, id: &ConnectionId, side: Side) -> Keys;
    /// The tag of a Retry `packet` that answers one sent to `original`.
    fn retry_tag(&self, original: &ConnectionId, packet: &[u8]) -> [u8; RETRY_TAG];
}

/// A client's cryptography.
pub trait ClientCrypto: Initial {
    /// Begin a handshake with the server `name`.
    ///
    /// # Errors
    ///
    /// * If the name or the configuration is of no use
    fn start(&self, name: &str, parameters: Vec<u8>) -> Result<Box<dyn Handshake>, String>;
}

/// A server's cryptography.
pub trait ServerCrypto: Initial {
    /// Begin a handshake with a client.
    ///
    /// # Errors
    ///
    /// * If the configuration is of no use
    fn start(&self, parameters: Vec<u8>) -> Result<Box<dyn Handshake>, String>;
    /// A signature of `message` nobody else can make.
    fn sign(&self, message: &[u8]) -> [u8; 32];
}
