//! Transport parameters (RFC 9000 section 18): what each side tells the other during the
//! handshake.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::error::Code;
use crate::frame::RESET_TOKEN;
use crate::packet::ConnectionId;
use crate::varint::{self, Malformed, Reader};

/// The transport parameters of one side. The defaults are what is meant when one is not sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameters {
    /// To whom the client's first packet was addressed (servers only).
    pub original_destination: Option<ConnectionId>,
    /// The connection ends after this long without a packet; never if it is zero.
    pub max_idle_timeout: Duration,
    /// What a packet from an unknown peer that ends the connection ends with (servers only).
    pub reset_token: Option<[u8; RESET_TOKEN]>,
    /// The largest datagram that is taken.
    pub max_udp_payload: u64,
    /// Bytes that may be sent on all streams.
    pub max_data: u64,
    /// Bytes that may be sent on each stream in both directions that this side opens.
    pub max_stream_data_local: u64,
    /// Bytes that may be sent on each stream in both directions that the other side opens.
    pub max_stream_data_remote: u64,
    /// Bytes that may be sent on each stream in one direction.
    pub max_stream_data_one: u64,
    /// Streams in both directions that the other side may open.
    pub max_streams_both: u64,
    /// Streams in one direction that the other side may open.
    pub max_streams_one: u64,
    /// The power of two that acknowledgement delays are sent in.
    pub ack_delay_exponent: u8,
    /// The longest that acknowledgements are held back.
    pub max_ack_delay: Duration,
    /// Whether the peer must not move to another address.
    pub no_migration: bool,
    /// Connection IDs of the other side that are kept.
    pub active_ids: u64,
    /// What this side's first packets were from.
    pub initial_source: Option<ConnectionId>,
    /// What the server's Retry packet was from (servers only).
    pub retry_source: Option<ConnectionId>,
}

impl Default for Parameters {
    fn default() -> Self {
        Self {
            original_destination: None,
            max_idle_timeout: Duration::ZERO,
            reset_token: None,
            max_udp_payload: 65_527,
            max_data: 0,
            max_stream_data_local: 0,
            max_stream_data_remote: 0,
            max_stream_data_one: 0,
            max_streams_both: 0,
            max_streams_one: 0,
            ack_delay_exponent: 3,
            max_ack_delay: Duration::from_millis(25),
            no_migration: false,
            active_ids: 2,
            initial_source: None,
            retry_source: None,
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).map_or(varint::MAX, |millis| millis.min(varint::MAX))
}

impl Parameters {
    /// Append the parameters, those that differ from the defaults.
    pub fn put(&self, out: &mut Vec<u8>) {
        let default = Self::default();
        let mut bytes = |id: u64, value: Option<&[u8]>| {
            if let Some(value) = value {
                varint::put(out, id);
                varint::put_bytes(out, value);
            }
        };
        bytes(0x00, self.original_destination.as_deref());
        bytes(0x02, self.reset_token.as_ref().map(|token| &token[..]));
        bytes(0x0c, self.no_migration.then_some(&[]));
        bytes(0x0f, self.initial_source.as_deref());
        bytes(0x10, self.retry_source.as_deref());
        for (id, value, unsaid) in [
            (0x01, millis(self.max_idle_timeout), 0),
            (0x03, self.max_udp_payload, default.max_udp_payload),
            (0x04, self.max_data, 0),
            (0x05, self.max_stream_data_local, 0),
            (0x06, self.max_stream_data_remote, 0),
            (0x07, self.max_stream_data_one, 0),
            (0x08, self.max_streams_both, 0),
            (0x09, self.max_streams_one, 0),
            (
                0x0a,
                self.ack_delay_exponent.into(),
                default.ack_delay_exponent.into(),
            ),
            (
                0x0b,
                millis(self.max_ack_delay),
                millis(default.max_ack_delay),
            ),
            (0x0e, self.active_ids, default.active_ids),
        ] {
            if value != unsaid {
                varint::put(out, id);
                varint::put(out, varint::size(value) as u64);
                varint::put(out, value);
            }
        }
    }

    /// Read the parameters of a peer, which is a client or a server.
    ///
    /// # Errors
    ///
    /// * [`Code::TransportParameter`] if they are malformed or not allowed
    pub fn read(bytes: &[u8], from_client: bool) -> Result<Self, Code> {
        Self::parse(bytes)
            .ok()
            .filter(|read| !from_client || !read.is_only_for_servers())
            .ok_or(Code::TransportParameter)
    }

    const fn is_only_for_servers(&self) -> bool {
        self.original_destination.is_some()
            || self.reset_token.is_some()
            || self.retry_source.is_some()
    }

    fn parse(bytes: &[u8]) -> Result<Self, Malformed> {
        let mut read = Self::default();
        let mut seen = BTreeSet::new();
        let mut reader = Reader::new(bytes);
        while !reader.is_empty() {
            let id = reader.varint()?;
            let value = reader.bytes()?;
            if !seen.insert(id) {
                return Err(Malformed);
            }
            let number = || {
                let mut reader = Reader::new(value);
                let number = reader.varint()?;
                reader.is_empty().then_some(number).ok_or(Malformed)
            };
            let source = || ConnectionId::new(value).map(Some).ok_or(Malformed);
            match id {
                0x00 => read.original_destination = source()?,
                0x01 => read.max_idle_timeout = Duration::from_millis(number()?),
                0x02 => read.reset_token = Some(value.try_into().map_err(|_| Malformed)?),
                0x03 => read.max_udp_payload = at_least(number()?, 1200)?,
                0x04 => read.max_data = number()?,
                0x05 => read.max_stream_data_local = number()?,
                0x06 => read.max_stream_data_remote = number()?,
                0x07 => read.max_stream_data_one = number()?,
                0x08 => read.max_streams_both = at_most(number()?, 1 << 60)?,
                0x09 => read.max_streams_one = at_most(number()?, 1 << 60)?,
                0x0a => {
                    read.ack_delay_exponent =
                        u8::try_from(at_most(number()?, 20)?).map_err(|_| Malformed)?;
                }
                0x0b => {
                    read.max_ack_delay = Duration::from_millis(at_most(number()?, (1 << 14) - 1)?);
                }
                0x0c if !value.is_empty() => return Err(Malformed),
                0x0c => read.no_migration = true,
                0x0e => read.active_ids = at_least(number()?, 2)?,
                0x0f => read.initial_source = source()?,
                0x10 => read.retry_source = source()?,
                // (Including a preferred address, which is not used here.)
                _ => {}
            }
        }
        Ok(read)
    }
}

const fn at_most(value: u64, limit: u64) -> Result<u64, Malformed> {
    if value > limit {
        Err(Malformed)
    } else {
        Ok(value)
    }
}

const fn at_least(value: u64, limit: u64) -> Result<u64, Malformed> {
    if value < limit {
        Err(Malformed)
    } else {
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_read_as_they_were_written() {
        let whole = Parameters {
            original_destination: ConnectionId::new(&[1; 8]),
            max_idle_timeout: Duration::from_secs(30),
            reset_token: Some([3; 16]),
            max_udp_payload: 1472,
            max_data: 1 << 20,
            max_stream_data_local: 70_000,
            max_stream_data_remote: 80_000,
            max_stream_data_one: 90_000,
            max_streams_both: 100,
            max_streams_one: 3,
            ack_delay_exponent: 8,
            max_ack_delay: Duration::from_millis(5),
            no_migration: true,
            active_ids: 4,
            initial_source: ConnectionId::new(&[]),
            retry_source: ConnectionId::new(&[2; 20]),
        };
        for parameters in [whole.clone(), Parameters::default()] {
            let mut out = Vec::new();
            parameters.put(&mut out);
            assert_eq!(Parameters::read(&out, false), Ok(parameters));
        }
        let mut out = Vec::new();
        whole.put(&mut out);
        assert_eq!(Parameters::read(&out, true), Err(Code::TransportParameter));
    }

    #[test]
    fn what_is_not_known_is_passed_over_and_what_is_wrong_refused() {
        assert_eq!(
            Parameters::read(&[0x1b, 2, 9, 9], true),
            Ok(Parameters::default())
        );
        for bytes in [
            &[0x04, 1, 1, 0x04, 1, 1][..], // twice
            &[0x0a, 1, 21],                // too large
            &[0x03, 2, 0x44, 0xaf],        // 1199
            &[0x0e, 1, 1],                 // fewer than two
            &[0x04, 2, 1, 1],              // more than a number
            &[0x0c, 1, 0],                 // a flag with a value
            &[0x02, 1, 0],                 // a short token
            &[0x04, 9, 1],                 // cut off
        ] {
            assert_eq!(
                Parameters::read(bytes, false),
                Err(Code::TransportParameter),
                "{bytes:?}"
            );
        }
    }
}
