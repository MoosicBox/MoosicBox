//! Publishing: named targets reached through a public relay (the `publish`
//! feature).
//!
//! A host behind NAT or a firewall dials a relay, keeps that one connection
//! open, and *publishes* targets on it by name. The relay answers each
//! publish with a public link (`https://<slug>.<domain>/`, say); when a
//! visitor asks the relay for that link, the relay opens a stream on the
//! host's connection naming the slug, exactly as a forward names its target
//! ([`crate::forward`]). The host's [`Resolver`] decides what the slug
//! reaches (and whether it still may: expiry and revocation stay the
//! host's), answers, and the bytes flow. Nothing about the target crosses
//! to the relay but its name.
//!
//! [`Publisher`] is the host's side. The relay's side (accepting hosts,
//! checking slugs, quotas, opening visitors' streams, and a public HTTP
//! front) is the `switchy_share_relay` crate; both read the wire from one
//! [`PublishConfig`].
//!
//! ```no_run
//! # async fn run(
//! #     endpoint: impl switchy_p2p::Endpoint,
//! #     relay: switchy_p2p::PeerAddr,
//! #     forwarding: switchy_connect::forward::Forwarding,
//! # ) -> std::io::Result<()> {
//! use std::time::Duration;
//! use switchy_connect::publish::{PublishConfig, Publisher, generate_secret};
//!
//! let publisher =
//!     Publisher::connect(&endpoint, &relay, PublishConfig::new(), Duration::from_secs(20))
//!         .await?;
//! // Keep the secret: publishing the same name with it again (after a
//! // reconnect, or a relay restart) gets the same link.
//! let secret = generate_secret()?;
//! match publisher.publish("api", &secret).await? {
//!     Ok(published) => println!("{} is at {}", published.slug, published.url),
//!     Err(reason) => println!("the relay refused: {reason}"),
//! }
//! // Answer visitors' streams with the forwarding's resolver, until the
//! // connection closes.
//! publisher.serve(&forwarding).await;
//! # Ok(())
//! # }
//! ```
//!
//! # Slugs
//!
//! A slug is `<name>-<token>`, the token the first
//! [`SlugScheme::token_len`] characters of the lowercase, unpadded base32
//! of SHA-256 over [`SlugScheme::tag`], the host's 32-byte key and a
//! [`SECRET_LEN`]-byte secret the host keeps per published name
//! ([`SlugScheme::slug`]). The relay computes it on every publish from the
//! key the connection proved, so only the host that made a slug can publish
//! it again, and the same name and secret keep the same link for as long as
//! the host keeps the secret. Names are 1 to [`SlugScheme::max_name`]
//! lowercase ASCII letters, digits and inner hyphens, so with the default
//! 12-character token a slug is one DNS label.
//!
//! ## Long tokens
//!
//! A 12-character token is 60 bits: another host could, with enough
//! computing, find a key and secret that make the same slug, and publish
//! it in place of its maker (a relay takes the newest publish of a slug).
//! A host may ask for a longer token ([`Publisher::publish_with_token_len`],
//! [`LONG_TOKEN_LEN`] or more, up to what keeps the slug one DNS label):
//! the slug is the same hash, cut longer, so it is a different link, and a
//! relay refuses to let another host publish over a slug with a token
//! longer than its scheme's, or of [`SlugScheme::kept_token_len`] or more
//! (so a scheme whose tokens are long by default keeps every slug its
//! maker's). Links already handed out keep their tokens; a relay that
//! predates long tokens answers with its own length.
//!
//! # Wire format
//!
//! ```text
//! host -> relay   one control stream, opened first: messages, each a
//!                 length (u32 BE) and JSON
//!                 {"op":"publish","app":"api","secret":"<32 hex>"}
//!                 {"op":"withdraw","slug":"api-..."}
//! relay -> host   answers, in order:
//!                 {"answer":"published","slug":"...","url":"..."}
//!                 {"answer":"withdrawn"}
//!                 {"answer":"refused","reason":"..."}
//! relay -> host   one stream per visitor: a forward request for the slug,
//!                 answered and joined as `PublishConfig::forward` says
//! ```
//!
//! A message is at most [`PublishConfig::max_message`] bytes. Connections
//! are made for [`PublishConfig::protocol`] (an ALPN); either side ends one
//! with [`PublishConfig::close_code`] and [`PublishConfig::close_reason`].
//! Every name on the wire is configurable, so an application that already
//! speaks this protocol under its own names keeps them.
//!
//! [`Resolver`]: crate::forward::Resolver

use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use switchy_async::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use switchy_async::sync::Mutex;
use switchy_p2p::{Endpoint, PeerAddr, PeerId, TransportLimits};

use crate::backend::{BoxRecvStream, BoxSendStream, Session};
use crate::forward::{ForwardConfig, ForwardRoute, Forwarding, Printable, Requester};
use crate::p2p::P2pSession;

#[cfg(test)]
mod tests;

/// [`PublishConfig::protocol`] by default.
pub const DEFAULT_PROTOCOL: &[u8] = b"switchy-publish/1";
/// [`SlugScheme::tag`] by default.
pub const DEFAULT_SLUG_TAG: &[u8] = b"switchy-publish-v1\0";
/// [`SlugScheme::token_len`] by default: 60 bits, so no other host finds a
/// secret that makes the same slug.
pub const DEFAULT_TOKEN_LEN: usize = 12;
/// The longest token a slug can have: every character of the hash.
pub const MAX_TOKEN_LEN: usize = 52;
/// The token length a host asks for to make a slug no other host can
/// find: 100 bits ([`Publisher::publish_with_token_len`]).
pub const LONG_TOKEN_LEN: usize = 20;
/// The longest slug: one DNS label.
pub const MAX_SLUG_LEN: usize = 63;
/// [`SlugScheme::max_name`] by default, so a slug with the default token
/// stays one DNS label (63 bytes).
pub const DEFAULT_MAX_NAME: usize = 40;
/// Bytes of a published name's secret.
pub const SECRET_LEN: usize = 16;
/// [`PublishConfig::max_message`] by default.
pub const DEFAULT_MAX_MESSAGE: u32 = 16 * 1024;
/// [`PublishConfig::max_per_host`] by default.
pub const DEFAULT_MAX_PER_HOST: usize = 64;
/// [`PublishConfig::open_timeout`] by default.
pub const DEFAULT_OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// [`PublishConfig::answer_timeout`] by default.
pub const DEFAULT_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// [`PublishConfig::close_code`] by default.
pub const DONE: u64 = 0;

/// How slugs are made from a name, a host and a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SlugScheme {
    /// What the hash starts with, so slugs of one application never match
    /// another's (end it with a NUL, say, so no tag is a prefix of another).
    pub tag: Vec<u8>,
    /// Characters of the token (1 to [`MAX_TOKEN_LEN`]).
    pub token_len: usize,
    /// The longest name.
    pub max_name: usize,
    /// Tokens at least this long make slugs that stay their maker's: a
    /// relay refuses to let another host publish over one (as it does for
    /// any token longer than [`Self::token_len`]); see
    /// [Long tokens](self#long-tokens).
    pub kept_token_len: usize,
}

impl Default for SlugScheme {
    fn default() -> Self {
        Self {
            tag: DEFAULT_SLUG_TAG.to_vec(),
            token_len: DEFAULT_TOKEN_LEN,
            max_name: DEFAULT_MAX_NAME,
            kept_token_len: LONG_TOKEN_LEN,
        }
    }
}

impl SlugScheme {
    /// The defaults: [`DEFAULT_SLUG_TAG`], [`DEFAULT_TOKEN_LEN`],
    /// [`DEFAULT_MAX_NAME`] and [`LONG_TOKEN_LEN`] for
    /// [`Self::kept_token_len`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Hashes start with `tag`.
    #[must_use]
    pub fn with_tag(mut self, tag: impl Into<Vec<u8>>) -> Self {
        self.tag = tag.into();
        self
    }

    /// Tokens of `token_len` characters (kept within 1 to
    /// [`MAX_TOKEN_LEN`]).
    #[must_use]
    pub fn with_token_len(mut self, token_len: usize) -> Self {
        self.token_len = token_len.clamp(1, MAX_TOKEN_LEN);
        self
    }

    /// Names of up to `max_name` characters.
    #[must_use]
    pub const fn with_max_name(mut self, max_name: usize) -> Self {
        self.max_name = max_name;
        self
    }

    /// Slugs with tokens of at least `kept_token_len` characters stay
    /// their maker's ([`Self::kept_token_len`]).
    #[must_use]
    pub const fn with_kept_token_len(mut self, kept_token_len: usize) -> Self {
        self.kept_token_len = kept_token_len;
        self
    }

    /// Whether a slug with a token of `token_len` characters stays its
    /// maker's: it is longer than [`Self::token_len`], or at least
    /// [`Self::kept_token_len`]. Another host's publish of such a slug is
    /// refused; any other slug goes to the newest publish.
    #[must_use]
    pub const fn keeps(&self, token_len: usize) -> bool {
        token_len > self.token_len || token_len >= self.kept_token_len
    }

    /// Whether `name` can lead a slug: 1 to [`Self::max_name`] lowercase
    /// ASCII letters, digits and hyphens, not starting or ending with a
    /// hyphen.
    #[must_use]
    pub fn valid_name(&self, name: &str) -> bool {
        (1..=self.max_name).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !name.starts_with('-')
            && !name.ends_with('-')
    }

    /// The slug of `name` published by `host` with `secret`:
    /// `<name>-<token>` (see the [module documentation](self)).
    #[must_use]
    pub fn slug(&self, name: &str, host: &PeerId, secret: &[u8; SECRET_LEN]) -> String {
        self.slug_with_token_len(name, host, secret, self.token_len)
    }

    /// [`Self::slug`] with a token of `token_len` characters (kept within 1
    /// to [`MAX_TOKEN_LEN`]) instead of [`Self::token_len`]: the same hash,
    /// cut at another length.
    #[must_use]
    pub fn slug_with_token_len(
        &self,
        name: &str,
        host: &PeerId,
        secret: &[u8; SECRET_LEN],
        token_len: usize,
    ) -> String {
        let mut input = Vec::with_capacity(self.tag.len() + 32 + SECRET_LEN);
        input.extend_from_slice(&self.tag);
        input.extend_from_slice(host.as_bytes());
        input.extend_from_slice(secret);
        let token = base32(&switchy_digest::sha256(&input));
        let length = token_len.clamp(1, token.len());
        format!("{name}-{}", &token[..length])
    }

    /// Whether a host may ask for tokens of `token_len` characters for
    /// `name`: at least [`Self::token_len`], at most [`MAX_TOKEN_LEN`], and
    /// the slug one DNS label ([`MAX_SLUG_LEN`]).
    #[must_use]
    pub fn valid_token_len(&self, name: &str, token_len: usize) -> bool {
        (self.token_len..=MAX_TOKEN_LEN).contains(&token_len)
            && name.len() + 1 + token_len <= MAX_SLUG_LEN
    }

    /// The length of `slug`'s token (what follows its last hyphen).
    #[must_use]
    pub fn token_len_of(slug: &str) -> usize {
        slug.rsplit_once('-').map_or(0, |(_, token)| token.len())
    }

    /// The longest slug: the longest name, a hyphen and a token.
    #[must_use]
    pub const fn max_slug_len(&self) -> usize {
        self.max_name + 1 + self.token_len
    }
}

/// Lowercase RFC 4648 base32, without padding: DNS-safe.
#[must_use]
pub fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer = 0_u32;
    let mut bits = 0;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

/// A new random secret for a published name.
///
/// # Errors
///
/// * No secure randomness is available
pub fn generate_secret() -> io::Result<[u8; SECRET_LEN]> {
    let mut secret = [0; SECRET_LEN];
    switchy_random::secure_fill_bytes(&mut secret)
        .map_err(|_| io::Error::other("no secure randomness for a publish secret"))?;
    Ok(secret)
}

/// A secret as the control stream carries it: lowercase hex.
#[must_use]
pub fn encode_secret(secret: &[u8; SECRET_LEN]) -> String {
    use std::fmt::Write as _;
    secret.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The secret `text` writes in hex ([`encode_secret`]); `None` unless it is
/// exactly `2 * SECRET_LEN` hex digits.
#[must_use]
pub fn decode_secret(text: &str) -> Option<[u8; SECRET_LEN]> {
    if text.len() != SECRET_LEN * 2 {
        return None;
    }
    let mut secret = [0; SECRET_LEN];
    for (slot, at) in secret.iter_mut().zip((0..text.len()).step_by(2)) {
        *slot = u8::from_str_radix(text.get(at..at + 2)?, 16).ok()?;
    }
    Some(secret)
}

/// How a host and its relay speak; both must agree on all of it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PublishConfig {
    /// The protocol connections are made for (an ALPN, say).
    pub protocol: Vec<u8>,
    /// How slugs are made, and which names are valid.
    pub slugs: SlugScheme,
    /// The longest control message, in bytes.
    pub max_message: u32,
    /// Most slugs one host may have published on a relay at once.
    pub max_per_host: usize,
    /// How a relay asks a host for a slug on a visitor's stream, and how
    /// the host answers: a forward request ([`crate::forward`]), the slug
    /// its target.
    pub forward: ForwardConfig,
    /// How long a relay waits for a host's answer on a visitor's stream.
    pub open_timeout: Duration,
    /// How long a host waits for the relay's answer on the control stream
    /// ([`Publisher::publish`], [`Publisher::withdraw`]); past it, the
    /// connection is closed (the stream's answers would no longer match
    /// its requests).
    pub answer_timeout: Duration,
    /// The code a connection is closed with when either side is done.
    pub close_code: u64,
    /// The reason it is closed with.
    pub close_reason: Vec<u8>,
}

impl Default for PublishConfig {
    fn default() -> Self {
        Self {
            protocol: DEFAULT_PROTOCOL.to_vec(),
            slugs: SlugScheme::default(),
            max_message: DEFAULT_MAX_MESSAGE,
            max_per_host: DEFAULT_MAX_PER_HOST,
            forward: ForwardConfig::new().with_text_targets(true),
            open_timeout: DEFAULT_OPEN_TIMEOUT,
            answer_timeout: DEFAULT_ANSWER_TIMEOUT,
            close_code: DONE,
            close_reason: b"done".to_vec(),
        }
    }
}

impl PublishConfig {
    /// The defaults: [`DEFAULT_PROTOCOL`], the default [`SlugScheme`],
    /// messages of up to [`DEFAULT_MAX_MESSAGE`] bytes,
    /// [`DEFAULT_MAX_PER_HOST`] slugs per host, visitors' streams asked for
    /// as forwards with UTF-8 targets, [`DEFAULT_OPEN_TIMEOUT`],
    /// [`DEFAULT_ANSWER_TIMEOUT`], and connections closed with [`DONE`]
    /// (`done`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Connections for `protocol`.
    #[must_use]
    pub fn with_protocol(mut self, protocol: impl Into<Vec<u8>>) -> Self {
        self.protocol = protocol.into();
        self
    }

    /// Slugs made by `slugs`.
    #[must_use]
    pub fn with_slugs(mut self, slugs: SlugScheme) -> Self {
        self.slugs = slugs;
        self
    }

    /// Control messages of up to `max_message` bytes.
    #[must_use]
    pub const fn with_max_message(mut self, max_message: u32) -> Self {
        self.max_message = max_message;
        self
    }

    /// Up to `max_per_host` slugs published by one host at once.
    #[must_use]
    pub const fn with_max_per_host(mut self, max_per_host: usize) -> Self {
        self.max_per_host = max_per_host;
        self
    }

    /// Visitors' streams asked for (and answered) as `forward` says.
    #[must_use]
    pub fn with_forward(mut self, forward: ForwardConfig) -> Self {
        self.forward = forward;
        self
    }

    /// A relay waits `timeout` for a host's answer.
    #[must_use]
    pub const fn with_open_timeout(mut self, timeout: Duration) -> Self {
        self.open_timeout = timeout;
        self
    }

    /// A host waits `timeout` for the relay's answer on the control stream.
    #[must_use]
    pub const fn with_answer_timeout(mut self, timeout: Duration) -> Self {
        self.answer_timeout = timeout;
        self
    }

    /// Connections closed with `code` and `reason` when either side is done.
    #[must_use]
    pub fn with_close(mut self, code: u64, reason: impl Into<Vec<u8>>) -> Self {
        self.close_code = code;
        self.close_reason = reason.into();
        self
    }

    /// `message` as it crosses the wire: its length (u32 BE), then its JSON.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidInput`]: longer than [`Self::max_message`]
    pub fn encode_message<T: Serialize>(&self, message: &T) -> io::Result<Vec<u8>> {
        let json = serde_json::to_vec(message).map_err(io::Error::other)?;
        let length = u32::try_from(json.len())
            .ok()
            .filter(|length| *length <= self.max_message)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "publish message is too long")
            })?;
        let mut bytes = Vec::with_capacity(4 + json.len());
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(&json);
        Ok(bytes)
    }

    /// Write one control message to `send`.
    ///
    /// # Errors
    ///
    /// * See [`Self::encode_message`]; the stream failed
    pub async fn write_message<W, T>(&self, send: &mut W, message: &T) -> io::Result<()>
    where
        W: AsyncWrite + Unpin,
        T: Serialize + Sync,
    {
        let bytes = self.encode_message(message)?;
        send.write_all(&bytes).await
    }

    /// Read one control message from `recv`; `None` when the stream ended
    /// between messages.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidData`]: longer than [`Self::max_message`],
    ///   or JSON that is not a `T`
    /// * The stream failed, or ended inside a message
    pub async fn read_message<R, T>(&self, recv: &mut R) -> io::Result<Option<T>>
    where
        R: AsyncRead + Unpin,
        T: for<'de> Deserialize<'de>,
    {
        let mut length = [0; 4];
        match recv.read_exact(&mut length).await {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error),
        }
        let length = u32::from_be_bytes(length);
        if length > self.max_message {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "publish message is too long",
            ));
        }
        let mut bytes = vec![0; length as usize];
        recv.read_exact(&mut bytes).await?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

/// What a host asks on the control stream.
///
/// Its `Debug` form leaves the secret out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Request {
    /// Publish `name` made with `secret` (in hex, [`encode_secret`]).
    Publish {
        /// The name the slug starts with.
        #[serde(rename = "app")]
        name: String,
        /// The secret, in hex.
        secret: String,
        /// The token length asked for, when longer than the scheme's
        /// (see [Long tokens](self#long-tokens)); left off the wire when
        /// `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_len: Option<usize>,
    },
    /// Withdraw the slug `slug`.
    Withdraw {
        /// The slug.
        slug: String,
    },
}

impl fmt::Debug for Request {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Publish {
                name, token_len, ..
            } => formatter
                .debug_struct("Publish")
                .field("name", name)
                .field("secret", &"<redacted>")
                .field("token_len", token_len)
                .finish(),
            Self::Withdraw { slug } => formatter
                .debug_struct("Withdraw")
                .field("slug", slug)
                .finish(),
        }
    }
}

/// The relay's answer to a [`Request`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "kebab-case")]
pub enum Answer {
    /// Published as `slug`, reached at `url`.
    Published {
        /// The slug.
        slug: String,
        /// Its public link.
        url: String,
    },
    /// Withdrawn (or never published by this host).
    Withdrawn,
    /// Refused, for the reason given.
    Refused {
        /// Why, for people.
        reason: String,
    },
}

/// A published name: its slug and its public link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// The slug visitors' streams name.
    pub slug: String,
    /// The link the relay serves it at.
    pub url: String,
}

/// A host's connection to its relay: publish and withdraw names on it, and
/// answer the visitors' streams the relay opens.
pub struct Publisher {
    session: Arc<dyn Session>,
    control: Mutex<(BoxSendStream, BoxRecvStream)>,
    config: Arc<PublishConfig>,
}

impl fmt::Debug for Publisher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Publisher")
            .field("relay", &self.session.peer())
            .field("protocol", &String::from_utf8_lossy(&self.config.protocol))
            .finish_non_exhaustive()
    }
}

impl Publisher {
    /// Publish on `session`, a connection to the relay made for
    /// [`PublishConfig::protocol`]: open its control stream.
    ///
    /// # Errors
    ///
    /// * The control stream could not be opened (the session closed)
    pub async fn open(session: impl Session, config: PublishConfig) -> io::Result<Self> {
        Self::open_shared(Arc::new(session), config).await
    }

    /// [`Self::open`] on a session the application keeps a handle on.
    ///
    /// # Errors
    ///
    /// * See [`Self::open`]
    pub async fn open_shared(session: Arc<dyn Session>, config: PublishConfig) -> io::Result<Self> {
        let control = session.open_bi().await.map_err(|reason| {
            io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!("open the publish control stream: {reason}"),
            )
        })?;
        Ok(Self {
            session,
            control: Mutex::new(control),
            config: Arc::new(config),
        })
    }

    /// Dial the relay at `relay` from `endpoint` for
    /// [`PublishConfig::protocol`], within `timeout`, and open the control
    /// stream.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::TimedOut`]: the relay did not answer in time
    /// * The relay could not be reached, refused the connection, or closed
    ///   it before the control stream opened
    pub async fn connect<E: Endpoint>(
        endpoint: &E,
        relay: &PeerAddr,
        config: PublishConfig,
        timeout: Duration,
    ) -> io::Result<Self> {
        let connection = switchy_async::time::timeout(
            timeout,
            endpoint.connect(relay, &config.protocol, &TransportLimits::default()),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the relay did not answer in time"))?
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("connect to the relay: {error}"),
            )
        })?;
        Self::open(P2pSession::new(connection), config).await
    }

    /// Its configuration.
    #[must_use]
    pub fn config(&self) -> &PublishConfig {
        &self.config
    }

    /// The connection to the relay.
    #[must_use]
    pub const fn session(&self) -> &Arc<dyn Session> {
        &self.session
    }

    /// The relay, as its connection proved it.
    #[must_use]
    pub fn relay(&self) -> PeerId {
        self.session.peer()
    }

    async fn ask(&self, request: &Request) -> io::Result<Answer> {
        let mut control = self.control.lock().await;
        let (send, recv) = &mut *control;
        let exchange = async {
            self.config.write_message(send, request).await?;
            self.config.read_message(recv).await
        };
        let Ok(answer) = switchy_async::time::timeout(self.config.answer_timeout, exchange).await
        else {
            // A late answer would be read as the next request's.
            self.close();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the relay did not answer in time",
            ));
        };
        let answer = answer?;
        drop(control);
        answer.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the relay closed the control stream",
            )
        })
    }

    /// Publish `name` made with `secret`. The outer result is the
    /// connection; the inner one the relay's answer: the slug and link, or
    /// why it refused (control characters in the relay's reason escaped).
    ///
    /// Publishing a name again with the same secret (after a reconnect, or
    /// a relay restart) gets the same slug.
    ///
    /// # Errors
    ///
    /// * The control stream failed, or the relay answered with something
    ///   unreadable
    /// * [`io::ErrorKind::TimedOut`]: the relay did not answer within
    ///   [`PublishConfig::answer_timeout`] (the connection is closed)
    pub async fn publish(
        &self,
        name: &str,
        secret: &[u8; SECRET_LEN],
    ) -> io::Result<Result<Published, String>> {
        self.publish_as(name, secret, None).await
    }

    /// [`Self::publish`], asking for a token of `token_len` characters
    /// ([`LONG_TOKEN_LEN`], say) instead of the scheme's: a slug no other
    /// host can find, and the relay keeps for this host (see [Long
    /// tokens](self#long-tokens)). It is a different link from the one
    /// [`Self::publish`] gets for the same name and secret. A relay that
    /// predates long tokens answers with its own length.
    ///
    /// # Errors
    ///
    /// * See [`Self::publish`]
    pub async fn publish_with_token_len(
        &self,
        name: &str,
        secret: &[u8; SECRET_LEN],
        token_len: usize,
    ) -> io::Result<Result<Published, String>> {
        self.publish_as(name, secret, Some(token_len)).await
    }

    async fn publish_as(
        &self,
        name: &str,
        secret: &[u8; SECRET_LEN],
        token_len: Option<usize>,
    ) -> io::Result<Result<Published, String>> {
        let answer = self
            .ask(&Request::Publish {
                name: name.to_owned(),
                secret: encode_secret(secret),
                token_len,
            })
            .await?;
        Ok(match answer {
            Answer::Published { slug, url } => Ok(Published { slug, url }),
            Answer::Refused { reason } => Err(Printable(&reason).to_string()),
            Answer::Withdrawn => Err("the relay answered out of turn".to_owned()),
        })
    }

    /// Withdraw the slug `slug`: the relay forgets its link.
    ///
    /// # Errors
    ///
    /// * The control stream failed, or the relay answered with something
    ///   unreadable
    /// * [`io::ErrorKind::TimedOut`]: see [`Self::publish`]
    pub async fn withdraw(&self, slug: &str) -> io::Result<()> {
        self.ask(&Request::Withdraw {
            slug: slug.to_owned(),
        })
        .await
        .map(drop)
    }

    /// Answer the visitors' streams the relay opens with `forwarding` (its
    /// resolver, with the slug as the target, within its permits), until
    /// the connection closes. Each stream's requester is the relay, on a
    /// plain route.
    pub async fn serve(&self, forwarding: &Forwarding) {
        let requester = Requester::new(ForwardRoute::Plain).with_peer(self.relay());
        self.serve_as(forwarding, &requester).await;
    }

    /// [`Self::serve`], each stream's requester `requester` (with a
    /// credential the resolver reads, say).
    pub async fn serve_as(&self, forwarding: &Forwarding, requester: &Requester) {
        forwarding
            .serve_session(self.session.as_ref(), requester)
            .await;
    }

    /// Whether the connection to the relay is gone.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.session.close_reason().is_some()
    }

    /// Wait until the connection to the relay closes.
    pub async fn closed(&self) {
        self.session.closed().await;
    }

    /// Close the connection: everything published on it goes offline.
    pub fn close(&self) {
        self.session
            .close(self.config.close_code, &self.config.close_reason);
    }
}
