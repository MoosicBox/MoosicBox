//! Packet headers (RFC 9000 section 17), before and after header protection.

use crate::varint::{self, Malformed, Reader};

/// QUIC version 1.
pub const VERSION_1: u32 = 1;
/// The longest connection ID of QUIC version 1.
pub const MAX_CID: usize = 20;
/// The bytes of a sample for header protection.
pub const SAMPLE: usize = 16;
/// The bytes of the tag that ends a Retry packet.
pub const RETRY_TAG: usize = 16;

/// A connection ID.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
pub struct ConnectionId {
    length: u8,
    bytes: [u8; MAX_CID],
}

impl ConnectionId {
    /// The connection ID of `bytes`; `None` if they are more than [`MAX_CID`].
    #[must_use]
    pub fn new(bytes: &[u8]) -> Option<Self> {
        let mut id = Self {
            length: u8::try_from(bytes.len()).ok()?,
            bytes: [0; MAX_CID],
        };
        id.bytes.get_mut(..bytes.len())?.copy_from_slice(bytes);
        Some(id)
    }

    fn read(reader: &mut Reader<'_>) -> Result<Self, Malformed> {
        let length = usize::from(reader.u8()?);
        Self::new(reader.take(length)?).ok_or(Malformed)
    }

    fn put(&self, out: &mut Vec<u8>) {
        out.push(self.length);
        out.extend_from_slice(self);
    }
}

impl std::ops::Deref for ConnectionId {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes[..usize::from(self.length)]
    }
}

impl std::fmt::Debug for ConnectionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// What a packet with a packet number is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The first packets of each side.
    Initial,
    /// Data sent before the handshake is done.
    ZeroRtt,
    /// The rest of the handshake.
    Handshake,
    /// Everything after it (with a short header).
    OneRtt,
}

/// A packet's header, as far as it can be read before its protection is removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Header<'a> {
    /// A packet with a packet number.
    Numbered {
        /// What it is.
        kind: Kind,
        /// Who it is for.
        to: ConnectionId,
        /// Who it is from (not told by a short header).
        from: ConnectionId,
        /// The token of an Initial packet.
        token: &'a [u8],
        /// Where its packet number starts.
        number_at: usize,
        /// Where it ends.
        end: usize,
    },
    /// A server asks for the connection to be tried again with `token`.
    Retry {
        /// Who it is for.
        to: ConnectionId,
        /// The ID to use for the server from now on.
        from: ConnectionId,
        /// The token to send.
        token: &'a [u8],
        /// What proves that it answers our packet.
        tag: [u8; RETRY_TAG],
    },
    /// A server tells which versions it speaks.
    Versions {
        /// Who it is for.
        to: ConnectionId,
        /// Who it is from.
        from: ConnectionId,
        /// The versions, four bytes each.
        versions: &'a [u8],
    },
    /// A packet of a version that is not spoken here.
    Unknown {
        /// The version.
        version: u32,
        /// Who it is for.
        to: Vec<u8>,
        /// Who it is from.
        from: Vec<u8>,
    },
}

impl<'a> Header<'a> {
    /// The header of the first packet in `datagram`. Short headers do not say how long their
    /// connection ID is: it is one of ours, of `cid_length` bytes.
    ///
    /// # Errors
    ///
    /// * If there is no whole packet
    pub fn read(datagram: &'a [u8], cid_length: usize) -> Result<Self, Malformed> {
        let mut reader = Reader::new(datagram);
        let first = reader.u8()?;
        if first & 0x80 == 0 {
            let to = ConnectionId::new(reader.take(cid_length)?).ok_or(Malformed)?;
            if first & 0x40 == 0 {
                return Err(Malformed);
            }
            return Self::numbered(
                Kind::OneRtt,
                (to, ConnectionId::default()),
                &[],
                reader.position(),
                datagram.len(),
            );
        }
        let version = reader.u32()?;
        if version != VERSION_1 && version != 0 {
            // (Other versions may have longer connection IDs.)
            let length = usize::from(reader.u8()?);
            let to = reader.take(length)?.to_vec();
            let length = usize::from(reader.u8()?);
            let from = reader.take(length)?.to_vec();
            return Ok(Self::Unknown { version, to, from });
        }
        let to = ConnectionId::read(&mut reader)?;
        let from = ConnectionId::read(&mut reader)?;
        if version == 0 {
            let versions = reader.rest();
            if versions.is_empty() || !versions.len().is_multiple_of(4) {
                return Err(Malformed);
            }
            return Ok(Self::Versions { to, from, versions });
        }
        if first & 0x40 == 0 {
            return Err(Malformed);
        }
        let mut token = &[][..];
        let kind = match first >> 4 & 3 {
            0 => {
                token = reader.bytes()?;
                Kind::Initial
            }
            1 => Kind::ZeroRtt,
            2 => Kind::Handshake,
            _ => {
                let rest = reader.rest();
                let split = rest.len().checked_sub(RETRY_TAG).ok_or(Malformed)?;
                let (token, tag) = rest.split_at(split);
                return Ok(Self::Retry {
                    to,
                    from,
                    token,
                    tag: tag.try_into().map_err(|_| Malformed)?,
                });
            }
        };
        let length = reader.length()?;
        let number_at = reader.position();
        reader.take(length)?;
        Self::numbered(kind, (to, from), token, number_at, reader.position())
    }

    const fn numbered(
        kind: Kind,
        (to, from): (ConnectionId, ConnectionId),
        token: &'a [u8],
        number_at: usize,
        end: usize,
    ) -> Result<Self, Malformed> {
        // (Header protection takes its sample as if the packet number had four bytes.)
        if end < number_at + 4 + SAMPLE {
            return Err(Malformed);
        }
        Ok(Self::Numbered {
            kind,
            to,
            from,
            token,
            number_at,
            end,
        })
    }
}

/// How many bytes of `number` to send so that a peer that has seen at least `acked` can tell
/// it (RFC 9000 appendix A.2).
#[must_use]
pub const fn number_length(number: u64, acked: Option<u64>) -> usize {
    let unacked = match acked {
        Some(acked) => number.saturating_sub(acked),
        None => number + 1,
    };
    // (Twice the range has to fit.)
    match unacked {
        0..=0x7f => 1,
        0x80..=0x7fff => 2,
        0x8000..=0x7f_ffff => 3,
        _ => 4,
    }
}

/// The packet number whose last `length` bytes are `truncated`, closest to the one `expected`
/// next (RFC 9000 appendix A.3).
#[must_use]
pub const fn full_number(truncated: u64, length: usize, expected: u64) -> u64 {
    let window = 1_u64 << (length * 8);
    let candidate = expected & !(window - 1) | truncated;
    if candidate + window / 2 <= expected && candidate < (1 << 62) - window {
        candidate + window
    } else if candidate > expected + window / 2 && candidate >= window {
        candidate - window
    } else {
        candidate
    }
}

/// A header being written, whose packet is sealed later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    /// Where the packet starts in the output.
    pub start: usize,
    /// Where its packet number starts.
    pub number_at: usize,
    /// Where its payload starts.
    pub payload_at: usize,
    /// Whether the header has a length to fill in once it is known.
    has_length: bool,
}

/// What a header to write says.
#[derive(Debug, Clone, Copy)]
pub struct Fields<'a> {
    /// What the packet is.
    pub kind: Kind,
    /// Who it is for.
    pub to: ConnectionId,
    /// Who it is from.
    pub from: ConnectionId,
    /// The token of an Initial packet.
    pub token: &'a [u8],
    /// Its packet number.
    pub number: u64,
    /// The bytes of the number to send ([`number_length`]).
    pub number_length: usize,
    /// The key phase of a 1-RTT packet.
    pub key_phase: bool,
}

impl Fields<'_> {
    /// Append the header. Its length is filled in by [`Written::set_length`].
    #[must_use]
    pub fn put(&self, out: &mut Vec<u8>) -> Written {
        let start = out.len();
        #[allow(clippy::cast_possible_truncation)]
        let length = (self.number_length - 1) as u8;
        let kind = match self.kind {
            Kind::Initial => 0,
            Kind::ZeroRtt => 1,
            Kind::Handshake => 2,
            Kind::OneRtt => {
                out.push(0x40 | u8::from(self.key_phase) << 2 | length);
                out.extend_from_slice(&self.to);
                return self.put_number(out, start, false);
            }
        };
        out.push(0xc0 | kind << 4 | length);
        out.extend_from_slice(&VERSION_1.to_be_bytes());
        self.to.put(out);
        self.from.put(out);
        if self.kind == Kind::Initial {
            varint::put_bytes(out, self.token);
        }
        // (Two bytes are enough for any datagram.)
        out.extend_from_slice(&[0x40, 0]);
        self.put_number(out, start, true)
    }

    fn put_number(&self, out: &mut Vec<u8>, start: usize, has_length: bool) -> Written {
        let number_at = out.len();
        out.extend_from_slice(&self.number.to_be_bytes()[8 - self.number_length..]);
        Written {
            start,
            number_at,
            payload_at: out.len(),
            has_length,
        }
    }
}

impl Written {
    /// Say in the header that the packet ends at `end`.
    ///
    /// # Panics
    ///
    /// * If it is longer than any datagram
    pub fn set_length(&self, out: &mut [u8], end: usize) {
        if self.has_length {
            let length = u16::try_from(end - self.number_at)
                .ok()
                .filter(|length| *length < 0x4000)
                .expect("packets are at most one datagram");
            out[self.number_at - 2..self.number_at]
                .copy_from_slice(&(0x4000 | length).to_be_bytes());
        }
    }
}

/// Append a Version Negotiation packet from `from` to `to` offering version 1.
pub fn put_versions(out: &mut Vec<u8>, to: &[u8], from: &[u8]) {
    out.push(0xc0);
    out.extend_from_slice(&[0; 4]);
    for id in [to, from] {
        #[allow(clippy::cast_possible_truncation)]
        out.push(id.len() as u8);
        out.extend_from_slice(id);
    }
    out.extend_from_slice(&VERSION_1.to_be_bytes());
}

/// Append a Retry packet without its tag.
pub fn put_retry(out: &mut Vec<u8>, to: &ConnectionId, from: &ConnectionId, token: &[u8]) {
    out.push(0xf0);
    out.extend_from_slice(&VERSION_1.to_be_bytes());
    to.put(out);
    from.put(out);
    out.extend_from_slice(token);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(bytes: &[u8]) -> ConnectionId {
        ConnectionId::new(bytes).unwrap()
    }

    /// RFC 9000 appendices A.2 and A.3.
    #[test]
    fn packet_numbers_of_the_rfc() {
        assert_eq!(number_length(0xac_5c02, Some(0xab_e8b3)), 2);
        assert_eq!(number_length(0xac_e8fe, Some(0xab_e8b3)), 3);
        assert_eq!(full_number(0x9b32, 2, 0xa82f_30ea + 1), 0xa82f_9b32);
    }

    #[test]
    fn a_number_is_told_from_the_bytes_sent() {
        for acked in [None, Some(0), Some(1000), Some(1 << 40)] {
            let expected = acked.map_or(0, |acked| acked + 1);
            for ahead in [0, 1, 100, 127, 128, 20_000, 100_000, 9_000_000] {
                let number = expected + ahead;
                let length = number_length(number, acked);
                let sent = number & ((1 << (length * 8)) - 1);
                assert_eq!(
                    full_number(sent, length, expected),
                    number,
                    "{acked:?} {ahead}"
                );
            }
        }
    }

    #[test]
    fn headers_read_as_they_were_written() {
        for kind in [Kind::Initial, Kind::ZeroRtt, Kind::Handshake, Kind::OneRtt] {
            let fields = Fields {
                kind,
                to: id(&[1, 2, 3, 4, 5, 6, 7, 8]),
                from: id(&[9; 5]),
                token: if kind == Kind::Initial { b"token" } else { b"" },
                number: 0x1234,
                number_length: 2,
                key_phase: true,
            };
            let mut out = b"before".to_vec();
            let written = fields.put(&mut out);
            assert_eq!(written.start, 6);
            out.extend_from_slice(&[0; 40]);
            let end = out.len();
            written.set_length(&mut out, end);
            if kind != Kind::OneRtt {
                out.extend_from_slice(b"another packet");
            }
            let expected = Header::Numbered {
                kind,
                to: fields.to,
                from: if kind == Kind::OneRtt {
                    id(&[])
                } else {
                    fields.from
                },
                token: fields.token,
                number_at: written.number_at - 6,
                end: end - 6,
            };
            assert_eq!(Header::read(&out[6..], 8), Ok(expected));
            assert_eq!(&out[written.number_at..written.payload_at], [0x12, 0x34]);
        }
    }

    #[test]
    fn retry_and_version_packets() {
        let mut out = Vec::new();
        put_retry(&mut out, &id(&[1]), &id(&[2, 3]), b"again");
        out.extend_from_slice(&[7; RETRY_TAG]);
        let Ok(Header::Retry {
            to,
            from,
            token,
            tag,
        }) = Header::read(&out, 0)
        else {
            panic!("a Retry");
        };
        assert_eq!(
            (&*to, &*from, token, tag),
            (&[1][..], &[2, 3][..], &b"again"[..], [7; 16])
        );

        let mut out = Vec::new();
        put_versions(&mut out, &[1], &[]);
        assert_eq!(
            Header::read(&out, 0),
            Ok(Header::Versions {
                to: id(&[1]),
                from: id(&[]),
                versions: &[0, 0, 0, 1]
            })
        );
        let other = [0xc0, 0xfa, 0xce, 0xb0, 0x0c, 1, 5, 0, 1, 2];
        assert_eq!(
            Header::read(&other, 0),
            Ok(Header::Unknown {
                version: 0xface_b00c,
                to: vec![5],
                from: vec![]
            })
        );
    }

    #[test]
    fn what_is_cut_off_is_refused() {
        let mut out = Vec::new();
        let written = Fields {
            kind: Kind::Initial,
            to: id(&[1; 8]),
            from: id(&[2; 8]),
            token: b"abc",
            number: 0,
            number_length: 1,
            key_phase: false,
        }
        .put(&mut out);
        out.extend_from_slice(&[0; 19]);
        let end = out.len();
        written.set_length(&mut out, end);
        assert!(Header::read(&out, 8).is_ok());
        for cut in 0..end {
            assert_eq!(Header::read(&out[..cut], 8), Err(Malformed), "at {cut}");
        }
        assert_eq!(ConnectionId::new(&[0; 21]), None);
    }
}
