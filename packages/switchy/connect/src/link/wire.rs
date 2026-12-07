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

use std::io;

use switchy_async::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// A link's identity: random, chosen by its dialer.
pub type LinkId = [u8; 16];

/// The control protocol version this side speaks.
pub const VERSION: u8 = 1;

/// What every hello starts with, so a stream that is not a link control
/// stream is rejected at once.
const MAGIC: [u8; 4] = *b"swcl";

/// The largest frame accepted (control messages are tiny).
const MAX_FRAME: usize = 1024;

const HELLO: u8 = 1;
const ACK: u8 = 2;
const CURRENT: u8 = 3;
const DRAINING: u8 = 4;
const DRAINED: u8 = 5;
const REPORT: u8 = 6;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    },
    /// The acceptor's answer to a hello.
    Ack(AckStatus),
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
    /// A message this side does not know.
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
            } => {
                body.push(HELLO);
                body.extend_from_slice(&MAGIC);
                body.push(*version);
                body.extend_from_slice(link);
                body.extend_from_slice(&generation.to_be_bytes());
                body.push(u8::from(*may_create));
            }
            Self::Ack(status) => {
                body.push(ACK);
                body.push(status.to_byte());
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
        let malformed = || io::Error::new(io::ErrorKind::InvalidData, "malformed link control");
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
                }
            }
            ACK => Self::Ack(AckStatus::from_byte(*rest.first().ok_or_else(malformed)?)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn messages_round_trip() {
        let messages = [
            Control::Hello {
                version: VERSION,
                link: [7; 16],
                generation: 3,
                may_create: true,
            },
            Control::Ack(AckStatus::Accepted),
            Control::Ack(AckStatus::UnknownLink),
            Control::Ack(AckStatus::UnsupportedVersion),
            Control::Ack(AckStatus::Busy),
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
            Control::Unknown(200),
        ];
        for message in messages {
            let frame = message.encode();
            assert_eq!(Control::decode(&frame[4..]).unwrap(), message);
        }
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
