//! The WebSocket protocol (RFC 6455): the opening handshake over HTTP/1.1 and the frame
//! codec. No extensions are negotiated, so every RSV bit must be zero.

use crate::{Error, Headers, Request, Response, Url, Version, sha1};

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// The `Sec-WebSocket-Accept` value for a `Sec-WebSocket-Key`.
#[must_use]
pub fn accept_key(key: &str) -> String {
    sha1::base64_encode(&sha1::sha1(format!("{key}{GUID}").as_bytes()))
}

/// The `Sec-WebSocket-Key` for 16 random bytes. The caller supplies the randomness, so the
/// protocol code reads no entropy source of its own.
#[must_use]
pub fn client_key(nonce: [u8; 16]) -> String {
    sha1::base64_encode(&nonce)
}

/// Why an opening handshake failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeError {
    /// The server answered with this status instead of 101.
    Status(u16),
    /// A required field is missing or wrong (named).
    Field(&'static str),
    /// The client requested an unsupported `Sec-WebSocket-Version`; answer 426 with
    /// `Sec-WebSocket-Version: 13`.
    Version,
    /// The URL is not a WebSocket URL or the request head could not be built.
    Request(Error),
}

impl std::fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(status) => write!(f, "websocket upgrade answered with status {status}"),
            Self::Field(name) => write!(f, "websocket handshake: bad {name}"),
            Self::Version => f.write_str("unsupported websocket version"),
            Self::Request(error) => write!(f, "websocket request: {error}"),
        }
    }
}

impl std::error::Error for HandshakeError {}

/// Build the client's opening request for `url` (a `ws` or `wss` URL; `http` and `https`
/// are accepted too). `extra` fields (such as `Authorization`) are added as given.
///
/// # Errors
///
/// * [`HandshakeError::Request`] if a field is invalid
pub fn client_request(
    url: &Url,
    key: &str,
    protocols: &[&str],
    extra: &Headers,
) -> Result<Request, HandshakeError> {
    let mut request =
        Request::new("GET", &url.request_target()).map_err(HandshakeError::Request)?;
    let headers = &mut request.headers;
    let mut set =
        |name: &str, value: &str| headers.append(name, value).map_err(HandshakeError::Request);
    set("Host", &url.authority())?;
    set("Upgrade", "websocket")?;
    set("Connection", "Upgrade")?;
    set("Sec-WebSocket-Key", key)?;
    set("Sec-WebSocket-Version", "13")?;
    if !protocols.is_empty() {
        if protocols.iter().any(|p| !crate::is_token(p.as_bytes())) {
            return Err(HandshakeError::Request(Error::InvalidHeaderValue));
        }
        set("Sec-WebSocket-Protocol", &protocols.join(", "))?;
    }
    for (name, value) in extra.iter() {
        if !matches!(
            name.to_ascii_lowercase().as_str(),
            "host" | "upgrade" | "connection" | "sec-websocket-key" | "sec-websocket-version"
        ) {
            request
                .headers
                .append(name, value)
                .map_err(HandshakeError::Request)?;
        }
    }
    Ok(request)
}

/// Check the server's answer to a client's opening request. Returns the selected
/// subprotocol, if any.
///
/// # Errors
///
/// * [`HandshakeError::Status`] for any status but 101
/// * [`HandshakeError::Field`] for a missing or wrong `Upgrade`, `Connection`,
///   `Sec-WebSocket-Accept`, an unrequested subprotocol, or any extension
pub fn check_client_response(
    response: &Response,
    key: &str,
    protocols: &[&str],
) -> Result<Option<String>, HandshakeError> {
    if response.status != 101 {
        return Err(HandshakeError::Status(response.status));
    }
    let headers = &response.headers;
    if !headers.has_token("upgrade", "websocket") {
        return Err(HandshakeError::Field("Upgrade"));
    }
    if !headers.has_token("connection", "upgrade") {
        return Err(HandshakeError::Field("Connection"));
    }
    if headers.get("sec-websocket-accept") != Some(accept_key(key).as_str()) {
        return Err(HandshakeError::Field("Sec-WebSocket-Accept"));
    }
    if headers.contains("sec-websocket-extensions") {
        return Err(HandshakeError::Field("Sec-WebSocket-Extensions"));
    }
    match headers.get("sec-websocket-protocol") {
        None if !headers.contains("sec-websocket-protocol") => Ok(None),
        Some(protocol) if protocols.contains(&protocol) => Ok(Some(protocol.to_owned())),
        _ => Err(HandshakeError::Field("Sec-WebSocket-Protocol")),
    }
}

/// A client's opening request, validated by a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upgrade {
    /// The `Sec-WebSocket-Key`.
    pub key: String,
    /// The subprotocols the client offered, in its order of preference.
    pub protocols: Vec<String>,
}

impl Upgrade {
    /// Whether `request` asks for a WebSocket upgrade at all (`Upgrade: websocket`).
    #[must_use]
    pub fn requested(request: &Request) -> bool {
        request.headers.has_token("upgrade", "websocket")
    }

    /// Validate a client's opening request (RFC 6455 section 4.2.1).
    ///
    /// # Errors
    ///
    /// * [`HandshakeError::Version`] for a version other than 13 (answer 426)
    /// * [`HandshakeError::Field`] for anything else wrong (answer 400)
    pub fn from_request(request: &Request) -> Result<Self, HandshakeError> {
        if request.method != "GET" {
            return Err(HandshakeError::Field("method"));
        }
        if request.version != Version::Http11 {
            return Err(HandshakeError::Field("version"));
        }
        let headers = &request.headers;
        if !headers.has_token("upgrade", "websocket") {
            return Err(HandshakeError::Field("Upgrade"));
        }
        if !headers.has_token("connection", "upgrade") {
            return Err(HandshakeError::Field("Connection"));
        }
        if headers.get_all("sec-websocket-version").count() != 1
            || headers.get("sec-websocket-version") != Some("13")
        {
            return Err(HandshakeError::Version);
        }
        let mut keys = headers.get_all("sec-websocket-key");
        let key = match (keys.next(), keys.next()) {
            (Some(key), None) => std::str::from_utf8(key).ok(),
            _ => None,
        }
        .filter(|key| sha1::base64_decode(key).is_some_and(|nonce| nonce.len() == 16))
        .ok_or(HandshakeError::Field("Sec-WebSocket-Key"))?;
        let mut protocols = Vec::new();
        for value in headers.get_all("sec-websocket-protocol") {
            for element in crate::head::list_elements(value) {
                if !crate::is_token(element) {
                    return Err(HandshakeError::Field("Sec-WebSocket-Protocol"));
                }
                protocols.push(String::from_utf8_lossy(element).into_owned());
            }
        }
        Ok(Self {
            key: key.to_owned(),
            protocols,
        })
    }

    /// The first offered subprotocol the server supports, in the client's order.
    #[must_use]
    pub fn select(&self, supported: &[&str]) -> Option<String> {
        self.protocols
            .iter()
            .find(|offered| supported.contains(&offered.as_str()))
            .cloned()
    }

    /// The 101 response accepting this upgrade with `protocol` (one the client offered).
    ///
    /// # Panics
    ///
    /// * If `protocol` is not one the client offered
    #[must_use]
    pub fn accept(&self, protocol: Option<&str>) -> Response {
        let mut response = Response::new(101);
        let headers = &mut response.headers;
        // Every value here is a token or base64, so appending cannot fail.
        headers.append("Upgrade", "websocket").unwrap();
        headers.append("Connection", "Upgrade").unwrap();
        headers
            .append("Sec-WebSocket-Accept", accept_key(&self.key))
            .unwrap();
        if let Some(protocol) = protocol {
            assert!(
                self.protocols.iter().any(|p| p == protocol),
                "selected subprotocol was not offered"
            );
            headers.append("Sec-WebSocket-Protocol", protocol).unwrap();
        }
        response
    }
}

/// A frame opcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opcode {
    /// Continues a fragmented message.
    Continuation,
    /// Starts a text message.
    Text,
    /// Starts a binary message.
    Binary,
    /// Closes the connection.
    Close,
    /// Ping.
    Ping,
    /// Pong.
    Pong,
}

impl Opcode {
    const fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(Self::Continuation),
            1 => Some(Self::Text),
            2 => Some(Self::Binary),
            8 => Some(Self::Close),
            9 => Some(Self::Ping),
            10 => Some(Self::Pong),
            _ => None,
        }
    }

    const fn bits(self) -> u8 {
        match self {
            Self::Continuation => 0,
            Self::Text => 1,
            Self::Binary => 2,
            Self::Close => 8,
            Self::Ping => 9,
            Self::Pong => 10,
        }
    }

    const fn is_control(self) -> bool {
        matches!(self, Self::Close | Self::Ping | Self::Pong)
    }
}

/// A close frame's status code and reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseFrame {
    /// The status code.
    pub code: u16,
    /// The reason, at most 123 bytes.
    pub reason: String,
}

/// A complete message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// UTF-8 text.
    Text(String),
    /// Binary data.
    Binary(Vec<u8>),
    /// A ping, with at most 125 bytes.
    Ping(Vec<u8>),
    /// A pong, with at most 125 bytes.
    Pong(Vec<u8>),
    /// A close, with an optional status.
    Close(Option<CloseFrame>),
}

/// Which end of the connection this codec is. Clients mask what they send and require
/// unmasked frames; servers the reverse (RFC 6455 section 5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The connecting end.
    Client,
    /// The accepting end.
    Server,
}

/// A protocol violation by the peer. [`WsError::close_code`] is the code to close with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsError {
    /// A malformed frame or a violation of the framing rules.
    Protocol(&'static str),
    /// Text or a close reason that is not UTF-8.
    InvalidUtf8,
    /// A frame or message larger than the configured limit.
    TooLarge,
}

impl WsError {
    /// The close status code for this error.
    #[must_use]
    pub const fn close_code(self) -> u16 {
        match self {
            Self::Protocol(_) => 1002,
            Self::InvalidUtf8 => 1007,
            Self::TooLarge => 1009,
        }
    }
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Protocol(reason) => write!(f, "websocket protocol error: {reason}"),
            Self::InvalidUtf8 => f.write_str("websocket text is not UTF-8"),
            Self::TooLarge => f.write_str("websocket message too large"),
        }
    }
}

impl std::error::Error for WsError {}

/// Whether a close code may be sent in a close frame (RFC 6455 section 7.4, with 1012 to 1014,
/// which IANA registered since).
#[must_use]
pub const fn valid_close_code(code: u16) -> bool {
    matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999)
}

/// What a frame says before its payload.
struct FrameHeader {
    fin: bool,
    opcode: Opcode,
    mask: Option<[u8; 4]>,
    /// The bytes before the payload.
    size: usize,
    /// The payload's bytes.
    length: usize,
}

/// Incremental frame decoder that reassembles fragmented messages.
#[derive(Debug, Clone)]
pub struct Decoder {
    role: Role,
    max_frame: usize,
    max_message: usize,
    partial: Option<(Opcode, Vec<u8>)>,
}

impl Decoder {
    /// A decoder for `role` that rejects frames over `max_frame` and messages over
    /// `max_message` payload bytes.
    #[must_use]
    pub const fn new(role: Role, max_frame: usize, max_message: usize) -> Self {
        Self {
            role,
            max_frame,
            max_message,
            partial: None,
        }
    }

    /// Decode the next complete message from the start of `buf`, returning it (`None`: more
    /// bytes are needed) and how many bytes were taken. Control frames may arrive between the
    /// fragments of a message and are returned as they come.
    ///
    /// Drop the taken bytes in either case: the decoder keeps the fragments of a message that
    /// is not complete, so bytes can be taken without one.
    ///
    /// # Errors
    ///
    /// * A [`WsError`]; close the connection with its [`WsError::close_code`]
    pub fn decode(&mut self, buf: &[u8]) -> Result<(Option<Message>, usize), WsError> {
        let mut taken = 0;
        loop {
            let rest = &buf[taken..];
            let Some(header) = self.header(rest)? else {
                return Ok((None, taken));
            };
            let Some(payload) = rest[header.size..].get(..header.length) else {
                return Ok((None, taken));
            };
            taken += header.size + header.length;
            if header.opcode.is_control() {
                let mut payload = payload.to_vec();
                apply_mask(&mut payload, header.mask);
                return Ok((Some(control(header.opcode, payload)?), taken));
            }
            let (first, mut data) = (self.partial.take()).unwrap_or((header.opcode, Vec::new()));
            let start = data.len();
            data.extend_from_slice(payload);
            apply_mask(&mut data[start..], header.mask);
            if !header.fin {
                self.partial = Some((first, data));
                continue;
            }
            let message = if first == Opcode::Text {
                Message::Text(String::from_utf8(data).map_err(|_| WsError::InvalidUtf8)?)
            } else {
                Message::Binary(data)
            };
            return Ok((Some(message), taken));
        }
    }

    /// The header of the frame at the start of `buf`, once it is complete. What it announces is
    /// checked before the payload comes.
    fn header(&self, buf: &[u8]) -> Result<Option<FrameHeader>, WsError> {
        let [first, second, ..] = *buf else {
            return Ok(None);
        };
        if first & 0x70 != 0 {
            return Err(WsError::Protocol("reserved bits set"));
        }
        let fin = first & 0x80 != 0;
        let opcode = Opcode::from_bits(first & 0x0F).ok_or(WsError::Protocol("unknown opcode"))?;
        match (opcode, &self.partial) {
            (Opcode::Continuation, None) => {
                return Err(WsError::Protocol("continuation without a message"));
            }
            (Opcode::Text | Opcode::Binary, Some(_)) => {
                return Err(WsError::Protocol("new message inside a fragmented one"));
            }
            _ => {}
        }
        let masked = second & 0x80 != 0;
        if masked != (self.role == Role::Server) {
            return Err(WsError::Protocol(if masked {
                "masked frame from server"
            } else {
                "unmasked frame from client"
            }));
        }
        let (length, size) = match second & 0x7F {
            126 => {
                let Some(bytes) = buf.get(2..4) else {
                    return Ok(None);
                };
                let length = u64::from(u16::from_be_bytes([bytes[0], bytes[1]]));
                if length < 126 {
                    return Err(WsError::Protocol("non-minimal length"));
                }
                (length, 4)
            }
            127 => {
                let Some(bytes) = buf.get(2..10) else {
                    return Ok(None);
                };
                let length = u64::from_be_bytes(bytes.try_into().unwrap_or_default());
                if length >> 63 != 0 {
                    return Err(WsError::Protocol("length high bit set"));
                }
                if length <= 0xFFFF {
                    return Err(WsError::Protocol("non-minimal length"));
                }
                (length, 10)
            }
            short => (u64::from(short), 2),
        };
        if opcode.is_control() && (!fin || length > 125) {
            return Err(WsError::Protocol("fragmented or oversized control frame"));
        }
        let length = usize::try_from(length).map_err(|_| WsError::TooLarge)?;
        let before = self.partial.as_ref().map_or(0, |(_, data)| data.len());
        // (`before` is at most `max_message`.)
        if length > self.max_frame || !opcode.is_control() && length > self.max_message - before {
            return Err(WsError::TooLarge);
        }
        let mask = if masked {
            let Some(mask) = buf.get(size..size + 4) else {
                return Ok(None);
            };
            Some([mask[0], mask[1], mask[2], mask[3]])
        } else {
            None
        };
        Ok(Some(FrameHeader {
            fin,
            opcode,
            mask,
            size: if masked { size + 4 } else { size },
            length,
        }))
    }
}

fn control(opcode: Opcode, payload: Vec<u8>) -> Result<Message, WsError> {
    Ok(match opcode {
        Opcode::Ping => Message::Ping(payload),
        Opcode::Pong => Message::Pong(payload),
        _ => match payload.as_slice() {
            [] => Message::Close(None),
            [_] => return Err(WsError::Protocol("one-byte close payload")),
            [high, low, reason @ ..] => {
                let code = u16::from_be_bytes([*high, *low]);
                if !valid_close_code(code) {
                    return Err(WsError::Protocol("invalid close code"));
                }
                let reason = std::str::from_utf8(reason).map_err(|_| WsError::InvalidUtf8)?;
                Message::Close(Some(CloseFrame {
                    code,
                    reason: reason.to_owned(),
                }))
            }
        },
    })
}

fn apply_mask(payload: &mut [u8], mask: Option<[u8; 4]>) {
    let Some(mask) = mask else {
        return;
    };
    let [a, b, c, d] = mask;
    let wide = u64::from_ne_bytes([a, b, c, d, a, b, c, d]);
    let (blocks, rest) = payload.as_chunks_mut::<8>();
    for block in blocks {
        *block = (u64::from_ne_bytes(*block) ^ wide).to_ne_bytes();
    }
    for (byte, mask) in rest.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
}

/// Write `message` as one frame. Clients pass the 4-byte `mask` they drew (RFC 6455
/// requires a fresh unpredictable mask per frame); servers pass `None`.
///
/// # Panics
///
/// * If a control message's payload is over 125 bytes, or a close reason over 123 bytes
pub fn encode(message: &Message, mask: Option<[u8; 4]>, out: &mut Vec<u8>) {
    let (opcode, payload): (Opcode, std::borrow::Cow<'_, [u8]>) = match message {
        Message::Text(text) => (Opcode::Text, text.as_bytes().into()),
        Message::Binary(data) => (Opcode::Binary, data.as_slice().into()),
        Message::Ping(data) => (Opcode::Ping, data.as_slice().into()),
        Message::Pong(data) => (Opcode::Pong, data.as_slice().into()),
        Message::Close(None) => (Opcode::Close, Vec::new().into()),
        Message::Close(Some(frame)) => {
            assert!(frame.reason.len() <= 123, "close reason over 123 bytes");
            let mut payload = frame.code.to_be_bytes().to_vec();
            payload.extend_from_slice(frame.reason.as_bytes());
            (Opcode::Close, payload.into())
        }
    };
    encode_frame(opcode, &payload, mask, out);
}

/// Write one binary message frame from borrowed data, without building a [`Message`].
pub fn encode_binary(data: &[u8], mask: Option<[u8; 4]>, out: &mut Vec<u8>) {
    encode_frame(Opcode::Binary, data, mask, out);
}

fn encode_frame(opcode: Opcode, payload: &[u8], mask: Option<[u8; 4]>, out: &mut Vec<u8>) {
    assert!(
        !opcode.is_control() || payload.len() <= 125,
        "control payload over 125 bytes"
    );
    out.push(0x80 | opcode.bits());
    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    match payload.len() {
        length @ 0..=125 => out.push(mask_bit | u8::try_from(length).unwrap_or(125)),
        length @ 126..=65_535 => {
            out.push(mask_bit | 0x7E);
            out.extend_from_slice(&u16::try_from(length).unwrap_or(u16::MAX).to_be_bytes());
        }
        length => {
            out.push(mask_bit | 0x7F);
            out.extend_from_slice(&(length as u64).to_be_bytes());
        }
    }
    if let Some(mask) = mask {
        out.extend_from_slice(&mask);
    }
    let start = out.len();
    out.extend_from_slice(payload);
    apply_mask(&mut out[start..], mask);
}
