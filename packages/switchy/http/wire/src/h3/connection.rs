//! What the requests of a connection share.

use std::collections::BTreeMap;

use super::frame::{Frame, FrameReader, encode_frame};
use super::qpack::{DecodeError, Decoder, Encoder};
use super::{
    CLOSED_CRITICAL_STREAM, Error, FRAME_UNEXPECTED, ID_ERROR, MISSING_SETTINGS, SETTINGS_ERROR,
    STREAM_CREATION_ERROR, put_varint, take_varint,
};
use crate::h2::Field;

const CONTROL: u64 = 0x0;
const PUSH: u64 = 0x1;
const ENCODER: u64 = 0x2;
const DECODER: u64 = 0x3;

const MAX_TABLE_CAPACITY: u64 = 0x1;
const MAX_FIELD_SECTION_SIZE: u64 = 0x6;
const BLOCKED_STREAMS: u64 = 0x7;

/// What we allow the peer and use ourselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// The largest dynamic table that the peer may have us keep.
    pub max_table_capacity: usize,
    /// How many streams the peer may have wait for that table.
    pub max_blocked_streams: usize,
    /// The largest field section taken, decoded.
    pub max_field_section_size: usize,
    /// The most of the peer's dynamic table that we use.
    pub encoder_table_capacity: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_table_capacity: 16 * 1024,
            max_blocked_streams: 100,
            max_field_section_size: 256 * 1024,
            encoder_table_capacity: 4096,
        }
    }
}

/// A stream on which only the peer sends.
#[derive(Debug)]
enum Incoming {
    /// Of a kind it did not say yet.
    New(Vec<u8>),
    Control(FrameReader),
    Encoder,
    Decoder,
    /// Of a kind nobody knows.
    Ignored,
}

/// What the requests of a connection share, for either role.
#[derive(Debug)]
pub struct Connection {
    config: Config,
    is_client: bool,
    encoder: Encoder,
    decoder: Decoder,
    incoming: BTreeMap<u64, Incoming>,
    /// Which of the streams there is one of each came: control, encoder and decoder.
    came: [bool; 3],
    has_settings: bool,
    max_field_section_size: Option<u64>,
    going_away: Option<u64>,
}

impl Connection {
    /// A client's end.
    #[must_use]
    pub fn client(config: Config) -> Self {
        Self::new(config, true)
    }

    /// A server's end.
    #[must_use]
    pub fn server(config: Config) -> Self {
        Self::new(config, false)
    }

    fn new(config: Config, is_client: bool) -> Self {
        Self {
            config,
            is_client,
            encoder: Encoder::new(config.encoder_table_capacity),
            decoder: Decoder::new(
                config.max_table_capacity,
                config.max_blocked_streams,
                config.max_field_section_size,
            ),
            incoming: BTreeMap::new(),
            came: [false; 3],
            has_settings: false,
            max_field_section_size: None,
            going_away: None,
        }
    }

    /// What the three streams that we open first start with: control, QPACK encoder and QPACK
    /// decoder. None of them may ever end.
    #[must_use]
    pub fn preamble(&self) -> [Vec<u8>; 3] {
        let mut control = Vec::new();
        put_varint(CONTROL, &mut control);
        let settings = vec![
            (MAX_TABLE_CAPACITY, self.config.max_table_capacity as u64),
            (
                MAX_FIELD_SECTION_SIZE,
                self.config.max_field_section_size as u64,
            ),
            (BLOCKED_STREAMS, self.config.max_blocked_streams as u64),
        ];
        encode_frame(&Frame::Settings(settings), &mut control);
        [control, vec![0x2], vec![0x3]]
    }

    /// What to send on our encoder and decoder streams.
    pub fn take_output(&mut self) -> [Vec<u8>; 2] {
        [self.encoder.take_output(), self.decoder.take_output()]
    }

    /// Whether the peer's settings came.
    #[must_use]
    pub const fn has_settings(&self) -> bool {
        self.has_settings
    }

    /// The first stream whose request the peer does not process, once it is going away.
    #[must_use]
    pub const fn going_away(&self) -> Option<u64> {
        self.going_away
    }

    /// Append the frame with `fields`, which goes to `stream`. Returns whether the peer takes
    /// fields that large; if not, there is none.
    #[must_use]
    pub fn encode_fields(&mut self, stream: u64, fields: &[Field], out: &mut Vec<u8>) -> bool {
        let size: usize = fields.iter().map(Field::size).sum();
        if (self.max_field_section_size).is_some_and(|max| size as u64 > max) {
            return false;
        }
        let mut section = Vec::new();
        self.encoder.encode(stream, fields, &mut section);
        encode_frame(&Frame::Headers(section), out);
        true
    }

    /// Decode the field section of a [`Frame::Headers`]. `None` if it has to wait until more
    /// came on the peer's other streams.
    ///
    /// # Errors
    ///
    /// * If it is malformed, or its fields are too large
    pub fn decode_fields(
        &mut self,
        stream: u64,
        section: &[u8],
    ) -> Result<Option<Vec<Field>>, DecodeError> {
        self.decoder.decode(stream, section)
    }

    /// Reading a request's stream was given up.
    pub fn cancel(&mut self, stream: u64) {
        self.decoder.cancel(stream);
    }

    /// Take what came on `stream`, on which only the peer sends.
    ///
    /// # Errors
    ///
    /// * If the peer breaks the protocol
    pub fn receive(&mut self, stream: u64, mut bytes: &[u8]) -> Result<(), Error> {
        let mut incoming = (self.incoming)
            .remove(&stream)
            .unwrap_or_else(|| Incoming::New(Vec::new()));
        if let Incoming::New(start) = &mut incoming {
            while let Some((byte, rest)) = bytes.split_first() {
                start.push(*byte);
                bytes = rest;
                if let Some((kind, _)) = take_varint(start) {
                    incoming = self.identify(kind)?;
                    break;
                }
            }
        }
        match &mut incoming {
            Incoming::Control(reader) => {
                while let Some(frame) = reader.next(&mut bytes)? {
                    self.control(&frame)?;
                }
            }
            Incoming::Encoder => self.decoder.receive(bytes)?,
            Incoming::Decoder => self.encoder.receive(bytes)?,
            Incoming::New(_) | Incoming::Ignored => {}
        }
        self.incoming.insert(stream, incoming);
        Ok(())
    }

    fn identify(&mut self, kind: u64) -> Result<Incoming, Error> {
        let (at, incoming) = match kind {
            CONTROL => (0, Incoming::Control(FrameReader::new(16 * 1024))),
            ENCODER => (1, Incoming::Encoder),
            DECODER => (2, Incoming::Decoder),
            PUSH if self.is_client => {
                return Err(Error::new(ID_ERROR, "a push that was not allowed"));
            }
            PUSH => return Err(Error::new(STREAM_CREATION_ERROR, "a client pushes")),
            _ => return Ok(Incoming::Ignored),
        };
        if std::mem::replace(&mut self.came[at], true) {
            return Err(Error::new(STREAM_CREATION_ERROR, "a second such stream"));
        }
        Ok(incoming)
    }

    fn control(&mut self, frame: &Frame<'_>) -> Result<(), Error> {
        const UNEXPECTED: Error = Error::new(FRAME_UNEXPECTED, "a frame on the wrong stream");
        match frame {
            Frame::Settings(_) if self.has_settings => {
                Err(Error::new(FRAME_UNEXPECTED, "settings come again"))
            }
            Frame::Settings(settings) => self.settings(settings),
            _ if !self.has_settings => Err(Error::new(MISSING_SETTINGS, "no settings came first")),
            Frame::GoAway(id) => {
                let is_wrong = self.is_client && !id.is_multiple_of(4);
                if is_wrong || self.going_away.is_some_and(|before| *id > before) {
                    return Err(Error::new(ID_ERROR, "an impossible end"));
                }
                self.going_away = Some(*id);
                Ok(())
            }
            Frame::CancelPush(_) => Err(Error::new(ID_ERROR, "there are no pushes")),
            Frame::MaxPushId(_) if !self.is_client => Ok(()),
            _ => Err(UNEXPECTED),
        }
    }

    fn settings(&mut self, settings: &[(u64, u64)]) -> Result<(), Error> {
        self.has_settings = true;
        let mut seen = std::collections::BTreeSet::new();
        for (identifier, value) in settings {
            if !seen.insert(identifier) {
                return Err(Error::new(SETTINGS_ERROR, "a setting comes twice"));
            }
            match *identifier {
                MAX_TABLE_CAPACITY => {
                    self.encoder
                        .allow(usize::try_from(*value).unwrap_or(usize::MAX));
                }
                MAX_FIELD_SECTION_SIZE => self.max_field_section_size = Some(*value),
                // Those of HTTP/2 that have no counterpart (section 7.2.4.1).
                0x2..=0x5 => return Err(Error::new(SETTINGS_ERROR, "a setting of HTTP/2")),
                _ => {}
            }
        }
        Ok(())
    }

    /// `stream`, on which only the peer sends, ended or was reset.
    ///
    /// # Errors
    ///
    /// * If it is one that may not
    pub fn ended(&mut self, stream: u64) -> Result<(), Error> {
        match self.incoming.remove(&stream) {
            None | Some(Incoming::New(_) | Incoming::Ignored) => Ok(()),
            Some(_) => Err(Error::new(
                CLOSED_CRITICAL_STREAM,
                "a stream ends that may not",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::h3::qpack;

    fn pair() -> (Connection, Connection) {
        let mut client = Connection::client(Config::default());
        let mut server = Connection::server(Config::default());
        for (stream, bytes) in [2, 6, 10].into_iter().zip(client.preamble()) {
            server.receive(stream, &bytes).unwrap();
        }
        for (stream, bytes) in [3, 7, 11].into_iter().zip(server.preamble()) {
            for byte in bytes {
                client.receive(stream, &[byte]).unwrap();
            }
        }
        (client, server)
    }

    /// Carry what `from` has for `to`, whose streams of it start at `first`.
    fn carry(from: &mut Connection, to: &mut Connection, first: u64) {
        let [encoder, decoder] = from.take_output();
        to.receive(first + 4, &encoder).unwrap();
        to.receive(first + 8, &decoder).unwrap();
    }

    #[test]
    fn fields_shrink_once_they_are_known() {
        let (mut client, mut server) = pair();
        assert!(client.has_settings() && server.has_settings());
        let fields = [
            Field::new(":method", "GET"),
            Field::new("user-agent", "someone with a long name"),
        ];
        let mut sizes = Vec::new();
        for stream in [0, 4, 8] {
            let mut frame = Vec::new();
            assert!(client.encode_fields(stream, &fields, &mut frame));
            sizes.push(frame.len());
            carry(&mut client, &mut server, 2);
            let mut reader = FrameReader::new(1000);
            let Ok(Some(Frame::Headers(section))) = reader.next(&mut &frame[..]) else {
                panic!("no fields");
            };
            let decoded = server.decode_fields(stream, &section).unwrap();
            assert_eq!(decoded.as_deref(), Some(&fields[..]));
            carry(&mut server, &mut client, 3);
        }
        assert!(sizes[0] > 20 && sizes[1] == 6 && sizes[2] == 6, "{sizes:?}");
    }

    #[test]
    fn what_is_wrong_is_refused() {
        let first = |bytes: &[u8]| Connection::client(Config::default()).receive(3, bytes);
        assert_eq!(first(&[1]).unwrap_err().code, ID_ERROR);
        assert_eq!(first(&[0, 7, 1, 0]).unwrap_err().code, MISSING_SETTINGS);
        assert_eq!(first(&[0, 4, 2, 2, 0]).unwrap_err().code, SETTINGS_ERROR);
        assert_eq!(
            first(&[0, 4, 4, 1, 0, 1, 0]).unwrap_err().code,
            SETTINGS_ERROR
        );
        // Of a kind nobody knows, which may also end.
        assert_eq!(first(&[0x21, 1, 2, 3]), Ok(()));
        let (mut client, _) = pair();
        client.receive(15, &[0x21, 1]).unwrap();
        client.ended(15).unwrap();
        client.receive(3, &[7, 1, 8]).unwrap();
        assert_eq!(client.going_away(), Some(8));
        assert_eq!(client.receive(3, &[7, 1, 12]).unwrap_err().code, ID_ERROR);
        let (mut client, _) = pair();
        assert_eq!(
            client.receive(19, &[0]).unwrap_err().code,
            STREAM_CREATION_ERROR
        );
        let (mut client, _) = pair();
        assert_eq!(
            client.receive(3, &[0, 1, 1]).unwrap_err().code,
            FRAME_UNEXPECTED
        );
        assert_eq!(client.ended(7).unwrap_err().code, CLOSED_CRITICAL_STREAM);
    }

    #[test]
    fn a_peer_that_takes_little_gets_nothing_larger() {
        let config = Config {
            max_field_section_size: 50,
            ..Config::default()
        };
        let mut client = Connection::client(Config::default());
        client
            .receive(3, &Connection::server(config).preamble()[0])
            .unwrap();
        let fields = [Field::new("name", "a value that is too long")];
        assert!(!client.encode_fields(0, &fields, &mut Vec::new()));
        assert!(client.encode_fields(0, &[Field::new("name", "value")], &mut Vec::new()));
        assert_eq!(qpack::STATIC_TABLE.len(), 99);
    }
}
