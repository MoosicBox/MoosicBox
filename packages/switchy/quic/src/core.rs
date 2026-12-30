//! What a QUIC implementation has to do to be a backend: turn datagrams into events and requests
//! into datagrams. It has no sockets, no clock and no tasks; those are the endpoint's.

use std::net::SocketAddr;
use std::time::Instant;

pub use switchy_quic_wire::endpoint::{Closed, Config, Event, Id, Stats};
pub use switchy_quic_wire::{Direction, ReadError, StreamEvent, WriteError};

/// The connections of one UDP socket. After any call there may be something to transmit.
pub trait Core: Send {
    /// Begin a connection to the server `name` at `remote`.
    ///
    /// # Errors
    ///
    /// * If the name or the configuration is of no use, or there is none for clients
    fn connect(&mut self, now: Instant, remote: SocketAddr, name: &str) -> Result<Id, String>;

    /// Take no more connections from clients.
    fn stop_accepting(&mut self);

    /// Take in a datagram.
    fn receive(&mut self, now: Instant, from: SocketAddr, datagram: &mut [u8]);

    /// Write the next datagram to `out` (after emptying it) and return to whom it goes.
    fn transmit(&mut self, now: Instant, out: &mut Vec<u8>) -> Option<SocketAddr>;

    /// When to call [`Self::on_timeout`].
    fn timeout(&self) -> Option<Instant>;

    /// Do what is due.
    fn on_timeout(&mut self, now: Instant);

    /// What happened next, and to which connection.
    fn event(&mut self) -> Option<(Id, Event)>;

    /// Whether there are no connections, not even ending ones.
    fn is_empty(&self) -> bool;

    /// Open a stream; `None` if the peer allows no more now.
    fn open(&mut self, id: Id, direction: Direction) -> Option<u64>;

    /// The next stream the peer opened.
    fn accept(&mut self, id: Id, direction: Direction) -> Option<u64>;

    /// Write to a stream. Returns how many bytes were taken.
    ///
    /// # Errors
    ///
    /// * If none can be now, or never again
    fn write(&mut self, id: Id, stream: u64, bytes: &[u8]) -> Result<usize, WriteError>;

    /// End a stream after what was written.
    ///
    /// # Errors
    ///
    /// * If it is over
    fn finish(&mut self, id: Id, stream: u64) -> Result<(), WriteError>;

    /// Abandon a stream.
    ///
    /// # Errors
    ///
    /// * If it is over
    fn reset(&mut self, id: Id, stream: u64, code: u64) -> Result<(), WriteError>;

    /// Read from a stream. No bytes, for a buffer with room, are its end.
    ///
    /// # Errors
    ///
    /// * If none are there now, or never will be
    fn read(&mut self, id: Id, stream: u64, out: &mut [u8]) -> Result<usize, ReadError>;

    /// Read no more of a stream.
    ///
    /// # Errors
    ///
    /// * If it is over
    fn stop(&mut self, id: Id, stream: u64, code: u64) -> Result<(), ReadError>;

    /// Close a connection.
    fn close(&mut self, now: Instant, id: Id, code: u64, reason: &[u8]);

    /// Where the peer is.
    fn remote(&self, id: Id) -> Option<SocketAddr>;

    /// The protocol agreed on.
    fn protocol(&self, id: Id) -> Option<Vec<u8>>;

    /// The name a client asked for.
    fn server_name(&self, id: Id) -> Option<String>;

    /// The peer's certificates (DER), its own first.
    fn certificates(&self, id: Id) -> Vec<Vec<u8>>;

    /// Measurements.
    fn stats(&mut self, id: Id) -> Option<Stats>;
}
