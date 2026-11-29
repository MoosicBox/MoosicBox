//! The age v1 header (C2SP age specification, "Header") and the STREAM payload ("Payload").
//!
//! Headers are untrusted. The parser accepts exactly the canonical encoding: LF line endings,
//! stanza arguments of visible ASCII, body lines of exactly 64 unpadded base64 columns ending in
//! one shorter line, and a canonical 43-character MAC. It works on an in-memory slice, so an
//! oversized header costs memory the caller already holds, never unbounded reads.

use super::chacha20poly1305::{TAG_LEN, open_into, seal};
use super::encoding::{base64_decode_no_pad, base64_encode_no_pad};
use super::hmac::{HmacSha256, hkdf32};
use super::secret::{SecretVec, ct_eq, wipe};

pub const VERSION_LINE: &[u8] = b"age-encryption.org/v1";
pub const FILE_KEY_LEN: usize = 16;
pub const PAYLOAD_NONCE_LEN: usize = 16;
pub const CHUNK_LEN: usize = 64 * 1024;
const CHUNK_SEALED_LEN: usize = CHUNK_LEN + TAG_LEN;
const BODY_COLUMNS: usize = 64;

/// One recipient stanza: `args[0]` is the type tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stanza {
    pub args: Vec<String>,
    pub body: Vec<u8>,
}

impl Stanza {
    #[must_use]
    pub fn tag(&self) -> &str {
        &self.args[0]
    }
}

/// A parsed header and where the payload starts.
#[derive(Debug)]
pub struct Header {
    pub stanzas: Vec<Stanza>,
    pub mac: [u8; 32],
    /// The bytes the MAC covers: everything up to and including `---`.
    pub mac_input_len: usize,
    pub payload_offset: usize,
}

/// The header did not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderError;

fn split_line(input: &[u8], at: usize) -> Result<(&[u8], usize), HeaderError> {
    let rest = &input[at..];
    let end = rest.iter().position(|&b| b == b'\n').ok_or(HeaderError)?;
    Ok((&rest[..end], at + end + 1))
}

fn is_arg_char(c: u8) -> bool {
    (33..=126).contains(&c)
}

const fn is_base64_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'+' || c == b'/'
}

/// Parse a header from the start of `input`.
///
/// # Errors
/// [`HeaderError`] for any deviation from the canonical grammar.
pub fn parse_header(input: &[u8]) -> Result<Header, HeaderError> {
    let (version, mut pos) = split_line(input, 0)?;
    if version != VERSION_LINE {
        return Err(HeaderError);
    }
    let mut stanzas = Vec::new();
    loop {
        let line_start = pos;
        let (line, next) = split_line(input, pos)?;
        if let Some(mac) = line.strip_prefix(b"--- ") {
            if mac.len() != 43 || !mac.iter().copied().all(is_base64_char) {
                return Err(HeaderError);
            }
            let decoded = base64_decode_no_pad(mac).ok_or(HeaderError)?;
            if stanzas.is_empty() {
                return Err(HeaderError);
            }
            return Ok(Header {
                stanzas,
                mac: decoded.as_slice().try_into().map_err(|_| HeaderError)?,
                mac_input_len: line_start + 3,
                payload_offset: next,
            });
        }
        let args_text = line.strip_prefix(b"-> ").ok_or(HeaderError)?;
        let mut args = Vec::new();
        for arg in args_text.split(|&c| c == b' ') {
            if arg.is_empty() || !arg.iter().copied().all(is_arg_char) {
                return Err(HeaderError);
            }
            args.push(String::from_utf8(arg.to_vec()).map_err(|_| HeaderError)?);
        }
        pos = next;
        let mut body_text = Vec::new();
        loop {
            let (body_line, next) = split_line(input, pos)?;
            pos = next;
            if body_line.len() > BODY_COLUMNS || !body_line.iter().copied().all(is_base64_char) {
                return Err(HeaderError);
            }
            body_text.extend_from_slice(body_line);
            if body_line.len() < BODY_COLUMNS {
                break;
            }
        }
        let body = base64_decode_no_pad(&body_text).ok_or(HeaderError)?;
        stanzas.push(Stanza {
            args,
            body: body.as_slice().to_vec(),
        });
    }
}

/// Serialize a header with its MAC under `file_key`.
#[must_use]
pub fn write_header(stanzas: &[Stanza], file_key: &[u8; FILE_KEY_LEN]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(VERSION_LINE);
    out.push(b'\n');
    for stanza in stanzas {
        out.extend_from_slice(b"-> ");
        out.extend_from_slice(stanza.args.join(" ").as_bytes());
        out.push(b'\n');
        let encoded = base64_encode_no_pad(&stanza.body);
        let encoded = encoded.as_bytes();
        let mut chunks = encoded.chunks(BODY_COLUMNS);
        for chunk in chunks.by_ref() {
            out.extend_from_slice(chunk);
            out.push(b'\n');
        }
        // A body whose encoding fills its last line still needs the short (empty) final line.
        if encoded.len().is_multiple_of(BODY_COLUMNS) {
            out.push(b'\n');
        }
    }
    out.extend_from_slice(b"---");
    let mac = header_mac(file_key, &out);
    out.push(b' ');
    out.extend_from_slice(base64_encode_no_pad(&mac).as_bytes());
    out.push(b'\n');
    out
}

/// `HMAC[HKDF[empty, "header"](file key)](header up to "---")`.
#[must_use]
pub fn header_mac(file_key: &[u8; FILE_KEY_LEN], mac_input: &[u8]) -> [u8; 32] {
    let key = hkdf32(&[], b"header", file_key);
    HmacSha256::mac(&key.0, mac_input)
}

/// Check a parsed header's MAC in constant time.
#[must_use]
pub fn verify_mac(file_key: &[u8; FILE_KEY_LEN], input: &[u8], header: &Header) -> bool {
    let expected = header_mac(file_key, &input[..header.mac_input_len]);
    ct_eq(&expected, &header.mac)
}

fn chunk_nonce(counter: u128, last: bool) -> [u8; 12] {
    let mut nonce = [0_u8; 12];
    nonce[..11].copy_from_slice(&counter.to_be_bytes()[5..]);
    nonce[11] = u8::from(last);
    nonce
}

/// Encrypt `plaintext` as STREAM under a payload key derived from `file_key` and `nonce`,
/// appending `nonce || chunks` to `out`.
pub fn encrypt_payload(
    file_key: &[u8; FILE_KEY_LEN],
    nonce: &[u8; PAYLOAD_NONCE_LEN],
    plaintext: &[u8],
    out: &mut Vec<u8>,
) {
    let key = hkdf32(nonce, b"payload", file_key);
    out.extend_from_slice(nonce);
    let chunks = plaintext.len().div_ceil(CHUNK_LEN).max(1);
    for index in 0..chunks {
        let start = index * CHUNK_LEN;
        let end = (start + CHUNK_LEN).min(plaintext.len());
        let sealed = seal(
            &key.0,
            &chunk_nonce(index as u128, index + 1 == chunks),
            &[],
            &plaintext[start..end],
        );
        out.extend_from_slice(&sealed);
    }
}

/// The payload did not authenticate (a damaged, truncated, extended or reordered chunk).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadError;

/// Decrypt STREAM `chunks` (the payload after its nonce), handing each chunk to `sink` only after
/// it authenticates.
///
/// Chunk boundaries follow the reference implementation: a short piece must be the final chunk;
/// a full-size piece is tried as a non-final chunk and then as a final one. A final chunk must
/// end the payload, and only a payload's sole chunk may be empty. Which chunks reach `sink` before
/// a failure therefore matches what the reference implementation's streaming reader releases (the
/// testkit checks this); [`decrypt_payload`] releases nothing on failure.
///
/// # Errors
/// [`PayloadError`] at the first violation; chunks already passed to `sink` were authentic.
pub fn decrypt_chunks(
    file_key: &[u8; FILE_KEY_LEN],
    nonce: &[u8; PAYLOAD_NONCE_LEN],
    chunks: &[u8],
    sink: &mut dyn FnMut(&[u8]),
) -> Result<(), PayloadError> {
    let key = hkdf32(nonce, b"payload", file_key);
    let mut buffer = vec![0_u8; CHUNK_LEN];
    let mut pos = 0;
    let mut counter = 0_u128;
    let result = loop {
        let piece = (chunks.len() - pos).min(CHUNK_SEALED_LEN);
        if piece < TAG_LEN {
            // Covers an empty payload and a payload that stops without a final chunk.
            break Err(PayloadError);
        }
        let sealed = &chunks[pos..pos + piece];
        let plain = &mut buffer[..piece - TAG_LEN];
        let last = if piece < CHUNK_SEALED_LEN {
            if open_into(&key.0, &chunk_nonce(counter, true), &[], sealed, plain).is_err() {
                break Err(PayloadError);
            }
            true
        } else if open_into(&key.0, &chunk_nonce(counter, false), &[], sealed, plain).is_ok() {
            false
        } else if open_into(&key.0, &chunk_nonce(counter, true), &[], sealed, plain).is_ok() {
            true
        } else {
            break Err(PayloadError);
        };
        if last && piece == TAG_LEN && counter != 0 {
            break Err(PayloadError);
        }
        sink(plain);
        pos += piece;
        if last {
            break if pos == chunks.len() {
                Ok(())
            } else {
                Err(PayloadError)
            };
        }
        counter += 1;
    };
    wipe(&mut buffer);
    result
}

/// Decrypt a whole payload (`nonce || chunks`), releasing nothing unless every chunk
/// authenticates.
///
/// # Errors
/// [`PayloadError`] on any failure; the partial plaintext is wiped.
pub fn decrypt_payload(
    file_key: &[u8; FILE_KEY_LEN],
    payload: &[u8],
) -> Result<SecretVec, PayloadError> {
    let nonce: &[u8; PAYLOAD_NONCE_LEN] = payload
        .get(..PAYLOAD_NONCE_LEN)
        .and_then(|n| n.try_into().ok())
        .ok_or(PayloadError)?;
    let chunks = &payload[PAYLOAD_NONCE_LEN..];
    // Capacity is fixed up front (an upper bound), so the buffer never reallocates.
    let mut out = SecretVec::with_capacity(chunks.len());
    decrypt_chunks(file_key, nonce, chunks, &mut |chunk| {
        out.extend_from_slice(chunk);
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stanza(args: &[&str], body: &[u8]) -> Stanza {
        Stanza {
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            body: body.to_vec(),
        }
    }

    #[test]
    fn header_round_trips_every_body_length_around_line_boundaries() {
        let key = [9_u8; 16];
        for len in [0, 1, 2, 3, 47, 48, 49, 95, 96, 97, 200] {
            let stanzas = vec![
                stanza(&["X25519", "abc"], &vec![0x5a; len]),
                stanza(&["grease!", "~"], &[]),
            ];
            let mut bytes = write_header(&stanzas, &key);
            bytes.extend_from_slice(b"payload");
            let header = parse_header(&bytes).unwrap();
            assert_eq!(header.stanzas, stanzas);
            assert!(verify_mac(&key, &bytes, &header));
            assert!(!verify_mac(&[8; 16], &bytes, &header));
            assert_eq!(&bytes[header.payload_offset..], b"payload");
        }
    }

    #[test]
    fn header_parser_rejects_every_truncation() {
        let bytes = write_header(&[stanza(&["X25519", "abc"], &[1; 60])], &[1; 16]);
        for len in 0..bytes.len() {
            assert!(parse_header(&bytes[..len]).is_err(), "prefix {len}");
        }
    }

    #[test]
    fn stream_round_trips_around_chunk_boundaries() {
        let key = [3_u8; 16];
        let nonce = [4_u8; 16];
        for len in [
            0,
            1,
            CHUNK_LEN - 1,
            CHUNK_LEN,
            CHUNK_LEN + 1,
            2 * CHUNK_LEN,
            2 * CHUNK_LEN + 5,
        ] {
            let plaintext: Vec<u8> = (0..len)
                .map(|i: usize| (i % 251).to_le_bytes()[0])
                .collect();
            let mut payload = Vec::new();
            encrypt_payload(&key, &nonce, &plaintext, &mut payload);
            let expected_chunks = len.div_ceil(CHUNK_LEN).max(1);
            assert_eq!(payload.len(), 16 + len + 16 * expected_chunks);
            assert_eq!(
                decrypt_payload(&key, &payload).unwrap().as_slice(),
                &plaintext[..]
            );
            // Truncating at any chunk boundary or dropping the tail fails.
            for cut in [
                payload.len() - 1,
                16 + CHUNK_SEALED_LEN.min(payload.len() - 16),
            ] {
                if cut < payload.len() {
                    assert!(decrypt_payload(&key, &payload[..cut]).is_err());
                }
            }
            let mut extended = payload.clone();
            extended.push(0);
            assert!(decrypt_payload(&key, &extended).is_err());
        }
    }
}
