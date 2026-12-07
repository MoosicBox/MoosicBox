//! Upgrade a byte pipe into a [`Session`]: prove both identities, agree on
//! a protocol, encrypt (unless the pipe already is, end to end, with a
//! channel binding), and multiplex streams.
//!
//! # The handshake
//!
//! Both sides first send a 6-byte prelude: the magic `SWCN`, the handshake
//! version ([`VERSION`]) and the mode (0: Noise, 1: the pipe is already
//! encrypted and bound, [`PipeSecurity::skips_noise`]). Everything after it is records (a big-endian `u16` length and
//! that many bytes), bounded by [`MAX_HANDSHAKE_RECORD`] until the session
//! starts.
//!
//! **Noise** (any pipe without a channel binding): `Noise_XX_25519_ChaChaPoly_BLAKE2s`,
//! the dialer initiating, with a fresh X25519 static key per session. As in
//! libp2p-noise, each side binds its identity to that key: the acceptor's
//! second message and the dialer's third carry the sender's Ed25519
//! [`PeerId`] and its signature of `"switchy-connect-noise:"` followed by its
//! Noise static public key. The dialer's third message also names the
//! protocol. Every record after the handshake is a Noise transport message.
//!
//! **Already encrypted and bound**: no Noise, but identities are still
//! proven, over the pipe's channel binding. The dialer sends a fresh nonce,
//! its id and the protocol; the acceptor answers with its nonce, its id and
//! its signature of the transcript (the channel binding, both nonces, both
//! ids, the protocol); the dialer answers with its own signature of it. The
//! binding is what ties the proofs to this pipe: a party in the middle
//! holding one pipe to each side has two different bindings, so the
//! signatures it relays do not verify.
//!
//! Either way, the acceptor ends the handshake with a verdict: accepted, or
//! refused with a code (`NO_APPLICATION_PROTOCOL` when it accepts no such
//! protocol), which the dialer reports as
//! [`CloseReason::ConnectionClosed`].
//!
//! # The session
//!
//! The multiplexer is documented in the `mux` module's source; in short:
//! many concurrent bidirectional streams with credit-based flow control per
//! stream and per connection, datagrams as reliable framed messages of at
//! most [`MAX_DATAGRAM`] bytes, round-trip time measured by pings, keepalive
//! and an idle timeout.

use std::time::Duration;

use snow::params::NoiseParams;
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::types::{Cipher, Dh, Hash, Random};
use switchy_p2p::identity::{KEY_LENGTH, SIGNATURE_LENGTH};
use switchy_p2p::{
    CloseReason, ConnectError, NO_APPLICATION_PROTOCOL, PeerId, RouteInfo, SecretKey, Signature,
    TransportLimits,
};

use crate::backend::{Pipe, PipeSecurity, Session};
use crate::observe::Security;
use crate::record::{self, RecordReader, RecordWriter};

pub use crate::mux::MAX_DATAGRAM;

/// The handshake's magic bytes.
pub const MAGIC: [u8; 4] = *b"SWCN";

/// The handshake version this side speaks.
pub const VERSION: u8 = 1;

/// The longest protocol name, in bytes (as for ALPN).
pub const MAX_PROTOCOL_LENGTH: usize = 255;

/// The largest record accepted during the handshake.
pub const MAX_HANDSHAKE_RECORD: usize = 1024;

/// The Noise pattern of the handshake.
pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";

/// What a side signs, before its Noise static key, to bind its identity.
pub const NOISE_SIGNATURE_PREFIX: &[u8] = b"switchy-connect-noise:";

const PROLOGUE: &[u8] = b"switchy-connect/1";
const AUTH_PREFIX: &[u8] = b"switchy-connect-auth:";
const MODE_NOISE: u8 = 0;
const MODE_ENCRYPTED: u8 = 1;
const NONCE_LENGTH: usize = 32;
const ACCEPTED: u8 = 0;
const REFUSED: u8 = 1;

/// How sessions are set up and run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpgradeConfig {
    /// How long the whole handshake may take.
    pub handshake_timeout: Duration,
    /// How often to ping the peer (which also measures round-trip time);
    /// `None` sends no keepalives.
    pub keepalive_interval: Option<Duration>,
    /// Close the session after this long without hearing from the peer (or
    /// with the pipe refusing writes); `None` waits forever.
    pub idle_timeout: Option<Duration>,
    /// Bytes the peer may send on one stream before it is read.
    pub stream_window: u32,
    /// Bytes the peer may send across all streams before they are read: the
    /// most one session makes this side buffer. Unread bytes count against
    /// it until they are read, so streams nobody reads can together use it
    /// up and stall every stream of the session (as on QUIC); keep it well
    /// above `stream_window` times the streams that may go unread.
    pub connection_window: u32,
    /// Streams the peer may have open at once; more are refused (reset with
    /// `STREAM_REFUSED`, 2).
    pub max_incoming_streams: u32,
}

impl Default for UpgradeConfig {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(10),
            keepalive_interval: Some(Duration::from_secs(5)),
            idle_timeout: Some(Duration::from_secs(30)),
            stream_window: 512 * 1024,
            connection_window: 8 * 1024 * 1024,
            max_incoming_streams: 256,
        }
    }
}

impl UpgradeConfig {
    /// This configuration with `limits` applied (unset ones keep theirs):
    /// [`TransportLimits::receive_window`] is the connection window,
    /// [`TransportLimits::stream_receive_window`] the stream window (at most
    /// the connection window).
    #[must_use]
    pub fn with_limits(mut self, limits: &TransportLimits) -> Self {
        if let Some(idle) = limits.max_idle_timeout {
            self.idle_timeout = Some(idle);
            if let Some(keepalive) = self.keepalive_interval {
                self.keepalive_interval = Some(keepalive.min(idle / 3));
            }
        }
        if let Some(streams) = limits.max_concurrent_bidi_streams {
            self.max_incoming_streams = streams;
        }
        if let Some(window) = limits.receive_window {
            self.connection_window = window;
        }
        if let Some(window) = limits.stream_receive_window {
            self.stream_window = window;
        }
        // One stream never gets more than the whole connection.
        self.stream_window = self.stream_window.min(self.connection_window);
        self
    }
}

/// Upgrade a pipe this side dialed: prove `peer` holds its key, ask for
/// `protocol`, and run a session over it, with the default configuration.
///
/// # Errors
///
/// * See [`dial_with`]
pub async fn dial(
    pipe: Box<dyn Pipe>,
    security: PipeSecurity,
    route: RouteInfo,
    secret: &SecretKey,
    peer: PeerId,
    protocol: &[u8],
) -> Result<Box<dyn Session>, ConnectError> {
    dial_with(
        pipe,
        security,
        route,
        secret,
        peer,
        protocol,
        &UpgradeConfig::default(),
    )
    .await
}

/// Upgrade a pipe this side accepted: learn and verify the peer's identity,
/// accept its protocol if it is one of `protocols`, and run a session over
/// it, with the default configuration.
///
/// # Errors
///
/// * See [`accept_with`]
pub async fn accept(
    pipe: Box<dyn Pipe>,
    security: PipeSecurity,
    route: RouteInfo,
    secret: &SecretKey,
    protocols: &[Vec<u8>],
) -> Result<Box<dyn Session>, ConnectError> {
    accept_with(
        pipe,
        security,
        route,
        secret,
        protocols,
        &UpgradeConfig::default(),
    )
    .await
}

/// [`dial`] with a configuration.
///
/// # Errors
///
/// * [`ConnectError`] at the handshake stage when the pipe fails, the peer
///   speaks another handshake (version mismatch: [`CloseReason::VersionMismatch`]),
///   is not `peer`, fails to prove its key, refuses `protocol` (see
///   [`ConnectError::is_no_application_protocol`]), or does not finish within
///   [`UpgradeConfig::handshake_timeout`]
pub async fn dial_with(
    pipe: Box<dyn Pipe>,
    security: PipeSecurity,
    route: RouteInfo,
    secret: &SecretKey,
    peer: PeerId,
    protocol: &[u8],
    config: &UpgradeConfig,
) -> Result<Box<dyn Session>, ConnectError> {
    if protocol.len() > MAX_PROTOCOL_LENGTH {
        return Err(ConnectError::dial(format!(
            "protocol of {} bytes is longer than {MAX_PROTOCOL_LENGTH}",
            protocol.len()
        )));
    }
    let started = switchy_async::time::Instant::now();
    let (reader, writer) = record::split(pipe);
    let mut channel = Handshake {
        reader: RecordReader::new(reader),
        writer: RecordWriter::new(writer),
    };
    let handshake = async {
        channel.prelude(security).await?;
        if let Some(binding) = security.channel_binding.filter(|_| security.skips_noise()) {
            channel
                .dial_authenticated(secret, peer, protocol, &binding)
                .await?;
        } else {
            channel.dial_noise(secret, peer, protocol).await?;
        }
        channel.verdict().await
    };
    with_timeout(config.handshake_timeout, handshake).await?;
    let Handshake { reader, writer } = channel;
    Ok(Box::new(crate::mux::start(
        reader,
        writer,
        true,
        peer,
        protocol.to_vec(),
        route,
        session_security(security, started.elapsed()),
        config,
    )))
}

/// [`accept`] with a configuration.
///
/// # Errors
///
/// * [`ConnectError`] at the handshake stage when the pipe fails, the peer
///   speaks another handshake, fails to prove its key, asks for a protocol
///   not in `protocols` (it is told so), or does not finish within
///   [`UpgradeConfig::handshake_timeout`]
pub async fn accept_with(
    pipe: Box<dyn Pipe>,
    security: PipeSecurity,
    route: RouteInfo,
    secret: &SecretKey,
    protocols: &[Vec<u8>],
    config: &UpgradeConfig,
) -> Result<Box<dyn Session>, ConnectError> {
    let started = switchy_async::time::Instant::now();
    let (reader, writer) = record::split(pipe);
    let mut channel = Handshake {
        reader: RecordReader::new(reader),
        writer: RecordWriter::new(writer),
    };
    let handshake = async {
        channel.prelude(security).await?;
        let (peer, protocol) =
            if let Some(binding) = security.channel_binding.filter(|_| security.skips_noise()) {
                channel.accept_authenticated(secret, &binding).await?
            } else {
                channel.accept_noise(secret).await?
            };
        if !protocols.contains(&protocol) {
            let reason = b"no application protocol";
            let mut refusal = vec![REFUSED];
            refusal.extend_from_slice(&NO_APPLICATION_PROTOCOL.to_be_bytes());
            refusal.extend_from_slice(reason);
            channel.send(&refusal).await?;
            let _ = channel.writer.shutdown().await;
            return Err(ConnectError::handshake(
                format!(
                    "{} asked for protocol {:?}, which is not accepted",
                    peer.fmt_short(),
                    String::from_utf8_lossy(&protocol)
                ),
                None,
            ));
        }
        channel.send(&[ACCEPTED]).await?;
        Ok((peer, protocol))
    };
    let (peer, protocol) = with_timeout(config.handshake_timeout, handshake).await?;
    let Handshake { reader, writer } = channel;
    Ok(Box::new(crate::mux::start(
        reader,
        writer,
        false,
        peer,
        protocol,
        route,
        session_security(security, started.elapsed()),
        config,
    )))
}

/// How a session over a pipe with `security` is secured, its handshake
/// having taken `handshake`.
fn session_security(security: PipeSecurity, handshake: Duration) -> Security {
    if security.skips_noise() {
        Security::PipeBound { handshake }
    } else {
        Security::Noise {
            protocol: NOISE_PARAMS.to_string(),
            handshake,
        }
    }
}

async fn with_timeout<T>(
    timeout: Duration,
    handshake: impl Future<Output = Result<T, ConnectError>>,
) -> Result<T, ConnectError> {
    switchy_async::time::timeout(timeout, handshake)
        .await
        .unwrap_or_else(|_| {
            Err(ConnectError::handshake(
                format!("handshake did not finish within {timeout:?}"),
                Some(CloseReason::TimedOut),
            ))
        })
}

fn failed(message: impl std::fmt::Display) -> ConnectError {
    ConnectError::handshake(message, None)
}

fn io_failed(error: &std::io::Error) -> ConnectError {
    ConnectError::handshake(
        format!("handshake failed: {error}"),
        Some(CloseReason::TransportError {
            code: crate::mux::TRANSPORT_FAILURE,
            reason: error.to_string(),
        }),
    )
}

struct Handshake {
    reader: RecordReader,
    writer: RecordWriter,
}

impl Handshake {
    async fn prelude(&mut self, security: PipeSecurity) -> Result<(), ConnectError> {
        let mode = if security.skips_noise() {
            MODE_ENCRYPTED
        } else {
            MODE_NOISE
        };
        let mut prelude = [0_u8; 6];
        prelude[..4].copy_from_slice(&MAGIC);
        prelude[4] = VERSION;
        prelude[5] = mode;
        self.writer
            .write_raw(&prelude)
            .await
            .map_err(|error| io_failed(&error))?;
        let mut theirs = [0_u8; 6];
        self.reader
            .read_raw(&mut theirs)
            .await
            .map_err(|error| io_failed(&error))?;
        if theirs[..4] != MAGIC {
            return Err(failed(
                "the peer does not speak the switchy_connect handshake",
            ));
        }
        if theirs[4] != VERSION {
            return Err(ConnectError::handshake(
                format!(
                    "the peer speaks handshake version {}, this side {VERSION}",
                    theirs[4]
                ),
                Some(CloseReason::VersionMismatch),
            ));
        }
        if theirs[5] != mode {
            return Err(failed(
                "the two sides disagree on whether the pipe is encrypted",
            ));
        }
        Ok(())
    }

    async fn send(&mut self, record: &[u8]) -> Result<(), ConnectError> {
        self.writer
            .write(record)
            .await
            .map_err(|error| io_failed(&error))?;
        self.writer.flush().await.map_err(|error| io_failed(&error))
    }

    async fn receive(&mut self) -> Result<Vec<u8>, ConnectError> {
        match self.reader.read(MAX_HANDSHAKE_RECORD).await {
            Ok(Some((record, _))) => Ok(record),
            Ok(None) => Err(ConnectError::handshake(
                "the peer closed the pipe during the handshake",
                Some(CloseReason::Reset),
            )),
            Err(error) => Err(io_failed(&error)),
        }
    }

    /// The dialer's last step: the acceptor's verdict.
    async fn verdict(&mut self) -> Result<(), ConnectError> {
        let verdict = self.receive().await?;
        match verdict.split_first() {
            Some((&ACCEPTED, [])) => Ok(()),
            Some((&REFUSED, rest)) if rest.len() >= 8 => {
                let (code, reason) = rest.split_at(8);
                let code = u64::from_be_bytes(code.try_into().expect("eight bytes"));
                Err(ConnectError::handshake(
                    format!(
                        "the peer refused the connection: {code:#x} ({})",
                        String::from_utf8_lossy(reason)
                    ),
                    Some(CloseReason::ConnectionClosed {
                        code,
                        reason: reason.to_vec(),
                    }),
                ))
            }
            _ => Err(failed("malformed handshake verdict")),
        }
    }

    async fn dial_noise(
        &mut self,
        secret: &SecretKey,
        peer: PeerId,
        protocol: &[u8],
    ) -> Result<(), ConnectError> {
        let (mut noise, local_static) = noise_state(true)?;
        let mut message = vec![0_u8; record::MAX_RECORD];
        let mut payload = vec![0_u8; record::MAX_RECORD];

        // -> e
        let length = noise
            .write_message(&[], &mut message)
            .map_err(|error| noise_failed(&error))?;
        self.send(&message[..length]).await?;

        // <- e, ee, s, es: the acceptor's identity
        let received = self.receive().await?;
        let length = noise
            .read_message(&received, &mut payload)
            .map_err(|error| noise_failed(&error))?;
        let remote_static = noise
            .get_remote_static()
            .ok_or_else(|| failed("the peer sent no Noise static key"))?
            .to_vec();
        let (claimed, rest) = parse_identity(&payload[..length], &remote_static)?;
        if !rest.is_empty() {
            return Err(failed("malformed Noise identity payload"));
        }
        if claimed != peer {
            return Err(failed(format!(
                "the peer is {}, not {}",
                claimed.fmt_short(),
                peer.fmt_short()
            )));
        }

        // -> s, se: this side's identity and the protocol
        let mut payload = identity_payload(secret, &local_static);
        payload.push(u8::try_from(protocol.len()).expect("checked by dial_with"));
        payload.extend_from_slice(protocol);
        let length = noise
            .write_message(&payload, &mut message)
            .map_err(|error| noise_failed(&error))?;
        self.send(&message[..length]).await?;

        self.encrypt(noise)
    }

    async fn accept_noise(
        &mut self,
        secret: &SecretKey,
    ) -> Result<(PeerId, Vec<u8>), ConnectError> {
        let (mut noise, local_static) = noise_state(false)?;
        let mut message = vec![0_u8; record::MAX_RECORD];
        let mut payload = vec![0_u8; record::MAX_RECORD];

        // -> e
        let received = self.receive().await?;
        noise
            .read_message(&received, &mut payload)
            .map_err(|error| noise_failed(&error))?;

        // <- e, ee, s, es
        let identity = identity_payload(secret, &local_static);
        let length = noise
            .write_message(&identity, &mut message)
            .map_err(|error| noise_failed(&error))?;
        self.send(&message[..length]).await?;

        // -> s, se
        let received = self.receive().await?;
        let length = noise
            .read_message(&received, &mut payload)
            .map_err(|error| noise_failed(&error))?;
        let remote_static = noise
            .get_remote_static()
            .ok_or_else(|| failed("the peer sent no Noise static key"))?
            .to_vec();
        let (peer, rest) = parse_identity(&payload[..length], &remote_static)?;
        let protocol = parse_protocol(rest)?;

        self.encrypt(noise)?;
        Ok((peer, protocol))
    }

    fn encrypt(&mut self, noise: snow::HandshakeState) -> Result<(), ConnectError> {
        let transport = std::sync::Arc::new(
            noise
                .into_stateless_transport_mode()
                .map_err(|error| noise_failed(&error))?,
        );
        self.reader.encrypt(transport.clone());
        self.writer.encrypt(transport);
        Ok(())
    }

    async fn dial_authenticated(
        &mut self,
        secret: &SecretKey,
        peer: PeerId,
        protocol: &[u8],
        binding: &[u8; 32],
    ) -> Result<(), ConnectError> {
        let own = secret.public();
        let dialer_nonce = fresh_bytes::<NONCE_LENGTH>()?;
        let mut hello = dialer_nonce.to_vec();
        hello.extend_from_slice(own.as_bytes());
        hello.push(u8::try_from(protocol.len()).expect("checked by dial_with"));
        hello.extend_from_slice(protocol);
        self.send(&hello).await?;

        let answer = self.receive().await?;
        if answer.len() != NONCE_LENGTH + KEY_LENGTH + SIGNATURE_LENGTH {
            return Err(failed("malformed handshake answer"));
        }
        let (acceptor_nonce, rest) = answer.split_at(NONCE_LENGTH);
        let (claimed, signature) = rest.split_at(KEY_LENGTH);
        let claimed = peer_id(claimed)?;
        if claimed != peer {
            return Err(failed(format!(
                "the peer is {}, not {}",
                claimed.fmt_short(),
                peer.fmt_short()
            )));
        }
        let transcript = transcript(
            b"acceptor",
            binding,
            &dialer_nonce,
            acceptor_nonce,
            own,
            peer,
            protocol,
        );
        if !peer.verify(&transcript, &signature_of(signature)) {
            return Err(failed("the peer's signature does not verify"));
        }
        let transcript = transcript_with_role(&transcript, b"dialer");
        self.send(&secret.sign(&transcript).0).await
    }

    async fn accept_authenticated(
        &mut self,
        secret: &SecretKey,
        binding: &[u8; 32],
    ) -> Result<(PeerId, Vec<u8>), ConnectError> {
        let own = secret.public();
        let hello = self.receive().await?;
        if hello.len() < NONCE_LENGTH + KEY_LENGTH {
            return Err(failed("malformed handshake hello"));
        }
        let (dialer_nonce, rest) = hello.split_at(NONCE_LENGTH);
        let (peer, rest) = rest.split_at(KEY_LENGTH);
        let peer = peer_id(peer)?;
        let protocol = parse_protocol(rest)?;

        let acceptor_nonce = fresh_bytes::<NONCE_LENGTH>()?;
        let transcript = transcript(
            b"acceptor",
            binding,
            dialer_nonce,
            &acceptor_nonce,
            peer,
            own,
            &protocol,
        );
        let mut answer = acceptor_nonce.to_vec();
        answer.extend_from_slice(own.as_bytes());
        answer.extend_from_slice(&secret.sign(&transcript).0);
        self.send(&answer).await?;

        let signature = self.receive().await?;
        let transcript = transcript_with_role(&transcript, b"dialer");
        if signature.len() != SIGNATURE_LENGTH
            || !peer.verify(&transcript, &signature_of(&signature))
        {
            return Err(failed("the peer's signature does not verify"));
        }
        Ok((peer, protocol))
    }
}

/// `prefix || role || channel binding || dialer nonce || acceptor nonce ||
/// dialer id || acceptor id || protocol length || protocol`; the role is
/// replaced for the dialer's signature, so neither signature can stand in
/// for the other.
fn transcript(
    role: &[u8],
    binding: &[u8; 32],
    dialer_nonce: &[u8],
    acceptor_nonce: &[u8],
    dialer: PeerId,
    acceptor: PeerId,
    protocol: &[u8],
) -> Vec<u8> {
    let mut transcript = AUTH_PREFIX.to_vec();
    transcript.extend_from_slice(role);
    transcript.extend_from_slice(binding);
    transcript.extend_from_slice(dialer_nonce);
    transcript.extend_from_slice(acceptor_nonce);
    transcript.extend_from_slice(dialer.as_bytes());
    transcript.extend_from_slice(acceptor.as_bytes());
    transcript.push(u8::try_from(protocol.len()).unwrap_or(u8::MAX));
    transcript.extend_from_slice(protocol);
    transcript
}

fn transcript_with_role(acceptor: &[u8], role: &[u8]) -> Vec<u8> {
    let mut transcript = AUTH_PREFIX.to_vec();
    transcript.extend_from_slice(role);
    transcript.extend_from_slice(&acceptor[AUTH_PREFIX.len() + b"acceptor".len()..]);
    transcript
}

fn identity_payload(secret: &SecretKey, noise_static: &[u8]) -> Vec<u8> {
    let mut signed = NOISE_SIGNATURE_PREFIX.to_vec();
    signed.extend_from_slice(noise_static);
    let mut payload = secret.public().as_bytes().to_vec();
    payload.extend_from_slice(&secret.sign(&signed).0);
    payload
}

/// The peer id an identity payload proves for `noise_static`, and what
/// follows it.
fn parse_identity<'a>(
    payload: &'a [u8],
    noise_static: &[u8],
) -> Result<(PeerId, &'a [u8]), ConnectError> {
    if payload.len() < KEY_LENGTH + SIGNATURE_LENGTH {
        return Err(failed("malformed Noise identity payload"));
    }
    let (id, rest) = payload.split_at(KEY_LENGTH);
    let (signature, rest) = rest.split_at(SIGNATURE_LENGTH);
    let id = peer_id(id)?;
    let mut signed = NOISE_SIGNATURE_PREFIX.to_vec();
    signed.extend_from_slice(noise_static);
    if !id.verify(&signed, &signature_of(signature)) {
        return Err(failed(
            "the peer's identity does not sign its Noise static key",
        ));
    }
    Ok((id, rest))
}

fn parse_protocol(bytes: &[u8]) -> Result<Vec<u8>, ConnectError> {
    match bytes.split_first() {
        Some((&length, protocol)) if usize::from(length) == protocol.len() => Ok(protocol.to_vec()),
        _ => Err(failed("malformed protocol name")),
    }
}

fn peer_id(bytes: &[u8]) -> Result<PeerId, ConnectError> {
    let bytes: &[u8; KEY_LENGTH] = bytes.try_into().map_err(|_| failed("malformed peer id"))?;
    PeerId::from_bytes(bytes).map_err(failed)
}

const fn signature_of(bytes: &[u8]) -> Signature {
    let mut signature = [0; SIGNATURE_LENGTH];
    signature.copy_from_slice(bytes);
    Signature(signature)
}

fn noise_failed(error: &snow::Error) -> ConnectError {
    failed(format!("Noise handshake failed: {error}"))
}

fn fresh_bytes<const N: usize>() -> Result<[u8; N], ConnectError> {
    let mut bytes = [0; N];
    switchy_random::secure_fill_bytes(&mut bytes)
        .map_err(|error| failed(format!("no randomness for the handshake: {error}")))?;
    Ok(bytes)
}

/// A Noise handshake with a fresh static key, and that key's public half.
fn noise_state(initiator: bool) -> Result<(snow::HandshakeState, Vec<u8>), ConnectError> {
    let builder = noise_builder()?;
    let keypair = builder
        .generate_keypair()
        .map_err(|error| noise_failed(&error))?;
    let builder = builder
        .local_private_key(&keypair.private)
        .and_then(|builder| builder.prologue(PROLOGUE))
        .map_err(|error| noise_failed(&error))?;
    let state = if initiator {
        builder.build_initiator()
    } else {
        builder.build_responder()
    }
    .map_err(|error| noise_failed(&error))?;
    Ok((state, keypair.public))
}

fn noise_builder<'a>() -> Result<snow::Builder<'a>, ConnectError> {
    let params: NoiseParams = NOISE_PARAMS.parse().map_err(|error| noise_failed(&error))?;
    Ok(snow::Builder::with_resolver(
        params,
        Box::new(SwitchyResolver),
    ))
}

/// snow's own primitives, with randomness (Noise's ephemeral keys) from
/// `switchy_random`, so simulations replay.
struct SwitchyResolver;

impl CryptoResolver for SwitchyResolver {
    fn resolve_rng(&self) -> Option<Box<dyn Random>> {
        Some(Box::new(SwitchyRandom))
    }

    fn resolve_dh(&self, choice: &snow::params::DHChoice) -> Option<Box<dyn Dh>> {
        DefaultResolver.resolve_dh(choice)
    }

    fn resolve_hash(&self, choice: &snow::params::HashChoice) -> Option<Box<dyn Hash>> {
        DefaultResolver.resolve_hash(choice)
    }

    fn resolve_cipher(&self, choice: &snow::params::CipherChoice) -> Option<Box<dyn Cipher>> {
        DefaultResolver.resolve_cipher(choice)
    }
}

struct SwitchyRandom;

impl Random for SwitchyRandom {
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), snow::Error> {
        switchy_random::secure_fill_bytes(dest).map_err(|_| snow::Error::Rng)
    }
}
