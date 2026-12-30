//! TLS 1.3 by `rustls`, which also makes the keys and encrypts with them.

use std::sync::Arc;

use ring::{aead, hmac};
use rustls::pki_types::ServerName;
use rustls::quic::{self, KeyChange, Suite, Version};
use rustls::{CipherSuite, ClientConfig, ServerConfig, crypto::CryptoProvider};

use crate::crypto::{
    ClientCrypto, Handshake, HeaderKey, Initial, Keys, PacketKey, Pair, ServerCrypto, Side, TAG,
};
use crate::error::Code;
use crate::packet::{ConnectionId, RETRY_TAG, SAMPLE};

/// The configuration cannot be used for QUIC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("QUIC needs TLS 1.3 with TLS13_AES_128_GCM_SHA256")]
pub struct Unsuitable;

fn initial_suite(provider: &CryptoProvider) -> Result<Suite, Unsuitable> {
    provider
        .cipher_suites
        .iter()
        .filter(|suite| suite.suite() == CipherSuite::TLS13_AES_128_GCM_SHA256)
        .find_map(|suite| suite.tls13()?.quic_suite())
        .ok_or(Unsuitable)
}

/// A client that speaks TLS.
pub struct Client {
    config: Arc<ClientConfig>,
    suite: Suite,
}

impl Client {
    /// Use `config`, whose `alpn_protocols` are offered.
    ///
    /// # Errors
    ///
    /// * If it has no TLS 1.3 or lacks the cipher that every connection starts with
    pub fn new(config: Arc<ClientConfig>) -> Result<Self, Unsuitable> {
        let suite = initial_suite(config.crypto_provider())?;
        Ok(Self { config, suite })
    }
}

impl Initial for Client {
    fn initial_keys(&self, id: &ConnectionId, side: Side) -> Keys {
        initial_keys(self.suite, id, side)
    }

    fn retry_tag(&self, original: &ConnectionId, packet: &[u8]) -> [u8; RETRY_TAG] {
        retry_tag(original, packet)
    }
}

impl ClientCrypto for Client {
    fn start(&self, name: &str, parameters: Vec<u8>) -> Result<Box<dyn Handshake>, String> {
        let name = ServerName::try_from(name.to_owned()).map_err(|error| error.to_string())?;
        quic::ClientConnection::new(self.config.clone(), Version::V1, name, parameters)
            .map(|connection| Session::start(connection.into()))
            .map_err(|error| error.to_string())
    }
}

/// A server that speaks TLS.
pub struct Server {
    config: Arc<ServerConfig>,
    suite: Suite,
    secret: hmac::Key,
}

impl Server {
    /// Use `config`, one of whose `alpn_protocols` has to be offered by clients. `secret` signs
    /// tokens: it is random, and the same for as long as those have to be known again.
    ///
    /// # Errors
    ///
    /// * If it has no TLS 1.3 or lacks the cipher that every connection starts with
    pub fn new(config: Arc<ServerConfig>, secret: &[u8; 32]) -> Result<Self, Unsuitable> {
        let suite = initial_suite(config.crypto_provider())?;
        Ok(Self {
            config,
            suite,
            secret: hmac::Key::new(hmac::HMAC_SHA256, secret),
        })
    }
}

impl Initial for Server {
    fn initial_keys(&self, id: &ConnectionId, side: Side) -> Keys {
        initial_keys(self.suite, id, side)
    }

    fn retry_tag(&self, original: &ConnectionId, packet: &[u8]) -> [u8; RETRY_TAG] {
        retry_tag(original, packet)
    }
}

impl ServerCrypto for Server {
    fn start(&self, parameters: Vec<u8>) -> Result<Box<dyn Handshake>, String> {
        quic::ServerConnection::new(self.config.clone(), Version::V1, parameters)
            .map(|connection| Session::start(connection.into()))
            .map_err(|error| error.to_string())
    }

    fn sign(&self, message: &[u8]) -> [u8; 32] {
        let mut signature = [0; 32];
        signature.copy_from_slice(hmac::sign(&self.secret, message).as_ref());
        signature
    }
}

fn initial_keys(suite: Suite, id: &ConnectionId, side: Side) -> Keys {
    let side = match side {
        Side::Client => rustls::Side::Client,
        Side::Server => rustls::Side::Server,
    };
    suite.keys(id, side, Version::V1).into()
}

/// RFC 9001 section 5.8. The key is public: the tag only shows that whoever sent the packet saw
/// ours.
fn retry_tag(original: &ConnectionId, packet: &[u8]) -> [u8; RETRY_TAG] {
    const KEY: [u8; 16] = [
        0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8,
        0x4e,
    ];
    const NONCE: [u8; 12] = [
        0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb,
    ];
    let key = aead::UnboundKey::new(&aead::AES_128_GCM, &KEY).expect("the key has its length");
    let mut pseudo = Vec::with_capacity(1 + original.len() + packet.len());
    #[allow(clippy::cast_possible_truncation)]
    pseudo.push(original.len() as u8);
    pseudo.extend_from_slice(original);
    pseudo.extend_from_slice(packet);
    let tag = aead::LessSafeKey::new(key)
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(NONCE),
            aead::Aad::from(&pseudo),
            &mut [],
        )
        .expect("nothing is not too much to encrypt");
    tag.as_ref().try_into().expect("tags have this length")
}

struct Session {
    connection: quic::Connection,
    next: Option<quic::Secrets>,
}

impl Session {
    fn start(connection: quic::Connection) -> Box<dyn Handshake> {
        Box::new(Self {
            connection,
            next: None,
        })
    }
}

impl Handshake for Session {
    fn read(&mut self, bytes: &[u8]) -> Result<(), (Code, String)> {
        self.connection.read_hs(bytes).map_err(|error| {
            let code = self
                .connection
                .alert()
                .map_or(Code::ProtocolViolation, |alert| Code::Crypto(alert.into()));
            (code, error.to_string())
        })
    }

    fn write(&mut self, out: &mut Vec<u8>) -> Option<Keys> {
        match self.connection.write_hs(out)? {
            KeyChange::Handshake { keys } => Some(keys.into()),
            KeyChange::OneRtt { keys, next } => {
                self.next = Some(next);
                Some(keys.into())
            }
        }
    }

    fn next_keys(&mut self) -> Pair<dyn PacketKey> {
        let next = self
            .next
            .as_mut()
            .expect("keys are updated once there are some");
        let keys = next.next_packet_keys();
        Pair {
            local: Box::new(Packets(keys.local)),
            remote: Box::new(Packets(keys.remote)),
        }
    }

    fn parameters(&self) -> Option<Vec<u8>> {
        // (A client that resumes a session is told those of the last connection until the
        // server's new ones came.)
        if matches!(self.connection, quic::Connection::Client(_)) && !self.is_done() {
            return None;
        }
        self.connection
            .quic_transport_parameters()
            .map(<[u8]>::to_vec)
    }

    fn is_done(&self) -> bool {
        !self.connection.is_handshaking()
    }

    fn protocol(&self) -> Option<Vec<u8>> {
        self.connection.alpn_protocol().map(<[u8]>::to_vec)
    }

    fn server_name(&self) -> Option<String> {
        match &self.connection {
            quic::Connection::Client(_) => None,
            quic::Connection::Server(server) => server.server_name().map(str::to_owned),
        }
    }

    fn certificates(&self) -> Vec<Vec<u8>> {
        self.connection
            .peer_certificates()
            .unwrap_or_default()
            .iter()
            .map(|certificate| certificate.to_vec())
            .collect()
    }
}

impl From<quic::Keys> for Keys {
    fn from(keys: quic::Keys) -> Self {
        Self {
            header: Pair {
                local: Box::new(Headers(keys.local.header)),
                remote: Box::new(Headers(keys.remote.header)),
            },
            packet: Pair {
                local: Box::new(Packets(keys.local.packet)),
                remote: Box::new(Packets(keys.remote.packet)),
            },
        }
    }
}

struct Headers(Box<dyn quic::HeaderProtectionKey>);

impl HeaderKey for Headers {
    fn hide(&self, sample: &[u8; SAMPLE], first: &mut u8, number: &mut [u8]) {
        self.0
            .encrypt_in_place(sample, first, number)
            .expect("sample and number have the right lengths");
    }

    fn show(&self, sample: &[u8; SAMPLE], first: &mut u8, number: &mut [u8]) {
        self.0
            .decrypt_in_place(sample, first, number)
            .expect("sample and number have the right lengths");
    }
}

struct Packets(Box<dyn quic::PacketKey>);

impl PacketKey for Packets {
    fn seal(&self, number: u64, header: &[u8], payload: &mut [u8]) -> Option<[u8; TAG]> {
        let tag = self.0.encrypt_in_place(number, header, payload).ok()?;
        tag.as_ref().try_into().ok()
    }

    fn open(&self, number: u64, header: &[u8], payload: &mut [u8]) -> Option<usize> {
        let opened = self.0.decrypt_in_place(number, header, payload).ok()?;
        Some(opened.len())
    }

    fn seal_limit(&self) -> u64 {
        self.0.confidentiality_limit()
    }

    fn open_limit(&self) -> u64 {
        self.0.integrity_limit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::Header;

    fn suite() -> Suite {
        initial_suite(&rustls::crypto::ring::default_provider()).unwrap()
    }

    /// RFC 9001 appendix A.4.
    #[test]
    fn the_retry_packet_of_the_rfc() {
        let packet = [
            0xff, 0x00, 0x00, 0x00, 0x01, 0x00, 0x08, 0xf0, 0x67, 0xa5, 0x50, 0x2a, 0x42, 0x62,
            0xb5, 0x74, 0x6f, 0x6b, 0x65, 0x6e,
        ];
        let original =
            ConnectionId::new(&[0x83, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08]).unwrap();
        assert_eq!(
            retry_tag(&original, &packet),
            [
                0x04, 0xa2, 0x65, 0xba, 0x2e, 0xff, 0x4d, 0x82, 0x90, 0x58, 0xfb, 0x3f, 0x0f, 0x24,
                0x96, 0xba
            ]
        );
    }

    /// RFC 9001 appendix A.3: the server's first packet, opened.
    #[test]
    fn the_server_packet_of_the_rfc() {
        let hex = "cf000000010008f067a5502a4262b5004075c0d95a482cd0991cd25b0aac406a\
                   5816b6394100f37a1c69797554780bb38cc5a99f5ede4cf73c3ec2493a1839b3\
                   dbcba3f6ea46c5b7684df3548e7ddeb9c3bf9c73cc3f3bded74b562bfb19fb84\
                   022f8ef4cdd93795d77d06edbb7aaf2f58891850abbdca3d20398c276456cbc4\
                   2158407dd074ee";
        let mut packet: Vec<u8> = (0..hex.len() / 2)
            .map(|at| u8::from_str_radix(&hex[at * 2..at * 2 + 2], 16).unwrap())
            .collect();
        let original =
            ConnectionId::new(&[0x83, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08]).unwrap();
        let keys = initial_keys(suite(), &original, Side::Client);
        let Ok(Header::Numbered { number_at, end, .. }) = Header::read(&packet, 8) else {
            panic!("a packet with a number");
        };
        assert_eq!(end, packet.len());
        let sample = packet[number_at + 4..][..SAMPLE].try_into().unwrap();
        let (head, rest) = packet.split_at_mut(number_at);
        keys.header
            .remote
            .show(&sample, &mut head[0], &mut rest[..4]);
        assert_eq!((head[0], &rest[..2]), (0xc1, &[0, 1][..]));
        let (header, payload) = packet.split_at_mut(number_at + 2);
        let length = keys.packet.remote.open(1, header, payload).unwrap();
        assert_eq!(&payload[..6], [0x02, 0, 0, 0, 0, 0x06]);
        assert_eq!(length, 99);
        // Any change is noticed.
        payload[0] ^= 1;
        assert_eq!(keys.packet.remote.open(1, header, payload), None);
    }
}
