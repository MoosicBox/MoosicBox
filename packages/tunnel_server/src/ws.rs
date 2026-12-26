//! WebSocket server components for managing tunnel connections.
//!
//! This module provides the WebSocket server implementation that handles persistent
//! client connections for HTTP request tunneling. It includes connection management,
//! message routing, and the core WebSocket handling logic.

pub mod api;
pub mod handler;
pub mod server;

/// Connection ID.
pub type ConnId = u64;

/// What a WebSocket connection to the tunnel server is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionRole {
    /// A remote client talking to a `MoosicBox` server through the tunnel.
    Client,
    /// A `MoosicBox` server answering requests through the tunnel.
    Sender {
        /// Whether the sender asked to be told how many clients it has.
        /// Older senders can't read client count messages, so they only get
        /// them when they ask.
        client_counts: bool,
        /// The version of the tunnel protocol the sender speaks.
        protocol: u32,
    },
}

impl ConnectionRole {
    /// Whether this is a sender connection.
    #[must_use]
    pub const fn is_sender(self) -> bool {
        matches!(self, Self::Sender { .. })
    }
}

/// Message sent to a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// A text WebSocket frame.
    Text(String),
    /// A binary WebSocket frame.
    Binary(bytes::Bytes),
}

impl Msg {
    /// Size of the message in bytes.
    #[must_use]
    pub const fn size(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
        }
    }
}

impl From<String> for Msg {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<&str> for Msg {
    fn from(value: &str) -> Self {
        Self::Text(value.to_string())
    }
}

impl From<bytes::Bytes> for Msg {
    fn from(value: bytes::Bytes) -> Self {
        Self::Binary(value)
    }
}
