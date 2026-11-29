//! Format-level evidence for the owned age implementation:
//!
//! * the C2SP age testkit (vendored under `tests/vectors/cctv-age`), including every must-fail
//!   case that applies to the supported recipient types, with partial-plaintext hashes checked
//!   for `payload failure` vectors;
//! * files produced by the Go reference implementation (`tests/vectors/go-age`);
//! * randomized interoperability in both directions against the `age` crate (dev-dependency,
//!   differential oracle only);
//! * tampering, truncation and wrong-key cases, which must fail with nothing released.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use super::format::{self, PAYLOAD_NONCE_LEN};
use super::protocol::{self, DecryptError};
use super::sha2::Sha256;
use super::test_util::hex;
use super::{Identity, Recipient, X25519Identity, decrypt, encrypt};

fn vectors_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors")
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn read_text(name: &str) -> String {
    String::from_utf8(read(&vectors_dir().join(name))).unwrap()
}

/// Deterministic test data (splitmix64), so failures reproduce.
struct TestRng(u64);

impl TestRng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next().to_le_bytes()[0]).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// C2SP age testkit
// ---------------------------------------------------------------------------------------------

struct Vector {
    name: String,
    expect: String,
    payload_hash: Option<Vec<u8>>,
    identities: Vec<String>,
    passphrases: usize,
    armored: bool,
    file: Vec<u8>,
}

fn load_vector(path: &Path) -> Vector {
    let raw = read(path);
    let split = raw
        .windows(2)
        .position(|w| w == b"\n\n")
        .expect("vector header");
    let header = std::str::from_utf8(&raw[..split]).unwrap();
    let mut body = raw[split + 2..].to_vec();
    let mut vector = Vector {
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        expect: String::new(),
        payload_hash: None,
        identities: Vec::new(),
        passphrases: 0,
        armored: false,
        file: Vec::new(),
    };
    for line in header.lines() {
        let (key, value) = line.split_once(": ").unwrap();
        match key {
            "expect" => vector.expect = value.to_owned(),
            "payload" => vector.payload_hash = Some(hex(value)),
            "identity" => vector.identities.push(value.to_owned()),
            "passphrase" => vector.passphrases += 1,
            "armored" => vector.armored = value == "yes",
            "compressed" => {
                assert_eq!(value, "zlib");
                let mut out = Vec::new();
                flate2::read::ZlibDecoder::new(&body[..])
                    .read_to_end(&mut out)
                    .unwrap();
                body = out;
            }
            "file key" | "comment" => {}
            other => panic!("{}: unknown key {other}", vector.name),
        }
    }
    vector.file = body;
    vector
}

/// What the testkit says should happen versus what the owned implementation does.
fn run_vector(vector: &Vector) -> Result<(), String> {
    let identities: Vec<Identity> = vector
        .identities
        .iter()
        .map(|s| s.parse().map_err(|e| format!("identity {s}: {e:?}")))
        .collect::<Result<_, _>>()?;
    let refs: Vec<&protocol::Identity> = identities.iter().map(|i| &i.0).collect();
    let result = decrypt(&identities, &vector.file);
    let sha = |bytes: &[u8]| Sha256::digest(bytes).to_vec();
    match (vector.expect.as_str(), &result) {
        ("success", Ok(plaintext)) => {
            if Some(sha(plaintext.as_slice())) != vector.payload_hash {
                return Err("payload hash mismatch".into());
            }
            // Round trips the README recommends: header re-encoding and STREAM re-encryption.
            let (file_key, offset) = protocol::unwrap_file_key(&refs, &vector.file).unwrap();
            let header = format::parse_header(&vector.file).unwrap();
            if format::write_header(&header.stanzas, &file_key.0) != vector.file[..offset] {
                return Err("header does not re-encode identically".into());
            }
            let nonce: [u8; PAYLOAD_NONCE_LEN] =
                vector.file[offset..offset + 16].try_into().unwrap();
            let mut payload = Vec::new();
            format::encrypt_payload(&file_key.0, &nonce, plaintext.as_slice(), &mut payload);
            if payload != vector.file[offset..] {
                return Err("payload does not re-encrypt identically".into());
            }
            Ok(())
        }
        ("no match", Err(DecryptError::NoMatch))
        | ("HMAC failure", Err(DecryptError::Mac))
        | ("header failure", Err(DecryptError::Header | DecryptError::Stanza)) => Ok(()),
        ("payload failure", Err(DecryptError::Payload)) => {
            // The public API released nothing. The streaming layer must have released exactly
            // the chunks before the failure, whose hash the vector records.
            let (file_key, offset) = protocol::unwrap_file_key(&refs, &vector.file).unwrap();
            let payload = &vector.file[offset..];
            let mut released = Vec::new();
            let streamed = format::decrypt_chunks(
                &file_key.0,
                payload[..16].try_into().unwrap(),
                &payload[16..],
                &mut |chunk| released.extend_from_slice(chunk),
            );
            if streamed.is_ok() {
                return Err("streaming layer accepted a bad payload".into());
            }
            if Some(sha(&released)) != vector.payload_hash {
                return Err("partial plaintext hash mismatch".into());
            }
            Ok(())
        }
        (expect, Ok(_)) => Err(format!("expected {expect}, decrypted successfully")),
        (expect, Err(error)) => Err(format!("expected {expect}, got {error:?}")),
    }
}

#[test]
fn c2sp_age_testkit() {
    let dir = vectors_dir().join("cctv-age");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    let mut ran = BTreeMap::<String, usize>::new();
    let mut skipped = BTreeMap::<&str, usize>::new();
    let mut failures = Vec::new();
    for path in &paths {
        let vector = load_vector(path);
        // The testkit README: vectors for unimplemented features may be ignored.
        let reason = if vector.armored {
            Some("armor")
        } else if vector.identities.is_empty() && vector.passphrases > 0 {
            Some("scrypt (passphrase only)")
        } else if vector
            .identities
            .iter()
            .any(|i| !i.starts_with("AGE-SECRET-KEY-1"))
        {
            Some("post-quantum hybrid identity")
        } else {
            None
        };
        if let Some(reason) = reason {
            *skipped.entry(reason).or_default() += 1;
            continue;
        }
        if let Err(problem) = run_vector(&vector) {
            failures.push(format!("{}: {problem}", vector.name));
        }
        *ran.entry(vector.expect.clone()).or_default() += 1;
    }
    assert!(
        failures.is_empty(),
        "testkit failures:\n{}",
        failures.join("\n")
    );
    // Pin the counts so a vector silently moving to "skipped" fails the test.
    let ran_total: usize = ran.values().sum();
    assert_eq!(paths.len(), 147, "vendored vector count");
    assert_eq!(
        (ran_total, skipped.values().sum::<usize>()),
        (EXPECTED_RAN, 147 - EXPECTED_RAN),
        "ran {ran:?}, skipped {skipped:?}"
    );
}

/// 68 of the 147 vectors apply: 14 success, 32 header failure, 18 payload failure, 3 no match and
/// 1 HMAC failure. Skipped: 37 armored, 24 passphrase-only, 18 with hybrid identities.
const EXPECTED_RAN: usize = 68;

// ---------------------------------------------------------------------------------------------
// Go reference implementation fixtures (age v1.3.1)
// ---------------------------------------------------------------------------------------------

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from((i * 31 + 7) % 256).unwrap())
        .collect()
}

#[test]
fn decrypts_files_from_the_go_reference_implementation() {
    let dir = vectors_dir().join("go-age");
    let x25519: Identity = read_text("go-age/x25519.key.txt")
        .lines()
        .find(|l| l.starts_with("AGE-SECRET-KEY-1"))
        .unwrap()
        .parse()
        .unwrap();
    let ed25519 = Identity::from_ssh_pem(&read_text("ssh/ed25519.key")).unwrap();
    let rsa = Identity::from_ssh_pem(&read_text("ssh/rsa2048.key")).unwrap();
    let pkcs1 = Identity::from_ssh_pem(&read_text("ssh/rsa3072-pkcs1.key")).unwrap();
    let identities = [
        ("x25519", &x25519),
        ("ssh-ed25519", &ed25519),
        ("ssh-rsa2048", &rsa),
        ("ssh-rsa3072-pkcs1", &pkcs1),
    ];
    let mut checked = 0;
    for (prefix, identity) in identities {
        for len in [0, 16, 65536, 65537] {
            let path = dir.join(format!("{prefix}-{len}.age"));
            if !path.exists() {
                continue;
            }
            let file = read(&path);
            let plain = protocol::decrypt_refs(&[&identity.0], &file).unwrap();
            assert_eq!(plain.as_slice(), pattern(len), "{}", path.display());
            checked += 1;
            // Every other identity finds no stanza for itself.
            for (other, other_identity) in identities {
                if other != prefix {
                    assert!(protocol::decrypt_refs(&[&other_identity.0], &file).is_err());
                }
            }
        }
        let all = read(&dir.join("all-16.age"));
        assert_eq!(
            protocol::decrypt_refs(&[&identity.0], &all)
                .unwrap()
                .as_slice(),
            pattern(16)
        );
    }
    assert_eq!(checked, 13);
}

// ---------------------------------------------------------------------------------------------
// Differential interoperability with the `age` crate
// ---------------------------------------------------------------------------------------------

fn age_encrypt(recipients: &[Box<dyn age::Recipient>], plaintext: &[u8]) -> Vec<u8> {
    let encryptor =
        age::Encryptor::with_recipients(recipients.iter().map(|r| r.as_ref() as _)).unwrap();
    let mut out = Vec::new();
    let mut writer = encryptor.wrap_output(&mut out).unwrap();
    writer.write_all(plaintext).unwrap();
    writer.finish().unwrap();
    out
}

fn age_decrypt(identity: &dyn age::Identity, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    let decryptor = age::Decryptor::new(ciphertext).map_err(|e| e.to_string())?;
    let mut reader = decryptor
        .decrypt(std::iter::once(identity))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    reader.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn ssh_pair(name: &str) -> (String, String) {
    (
        read_text(&format!("ssh/{name}.pub.txt")),
        read_text(&format!("ssh/{name}.key")),
    )
}

fn age_ssh_identity(pem: &str) -> age::ssh::Identity {
    age::ssh::Identity::from_buffer(std::io::Cursor::new(pem.as_bytes()), None).unwrap()
}

/// Plaintext lengths around the interesting boundaries plus random ones.
fn lengths(rng: &mut TestRng) -> Vec<usize> {
    let mut lengths = vec![0, 1, 16, 32, 65535, 65536, 65537, 2 * 65536, 2 * 65536 + 1];
    lengths.extend((0..6).map(|_| rng.below(200_000)));
    lengths
}

fn secret_text(identity: &X25519Identity) -> String {
    std::str::from_utf8(identity.to_secret_string().as_slice())
        .unwrap()
        .to_owned()
}

#[test]
fn owned_encrypt_age_decrypt_and_back_for_x25519() {
    let mut rng = TestRng(0x00a9_e000_0001);
    for len in lengths(&mut rng) {
        let plaintext = rng.bytes(len);

        // Owned identity and recipient; age decrypts.
        let owned_identity = X25519Identity::generate().unwrap();
        let age_identity: age::x25519::Identity = secret_text(&owned_identity).parse().unwrap();
        assert_eq!(
            owned_identity.to_public().to_string(),
            age_identity.to_public().to_string()
        );
        let ciphertext = encrypt(&[owned_identity.to_public().into()], &plaintext).unwrap();
        assert_eq!(age_decrypt(&age_identity, &ciphertext).unwrap(), plaintext);

        // age identity and recipient; owned decrypts.
        let age_identity = age::x25519::Identity::generate();
        let recipient_text = age_identity.to_public().to_string();
        let ciphertext = age_encrypt(&[Box::new(age_identity.to_public())], &plaintext);
        let identity: Identity = {
            use age::secrecy::ExposeSecret as _;
            age_identity.to_string().expose_secret().parse().unwrap()
        };
        assert_eq!(
            decrypt(&[identity], &ciphertext).unwrap().as_slice(),
            &plaintext[..]
        );
        // The owned parser reads age's recipient encoding, and encrypting to it works for age.
        let recipient: Recipient = recipient_text.parse().unwrap();
        let ciphertext = encrypt(&[recipient], &plaintext).unwrap();
        assert_eq!(age_decrypt(&age_identity, &ciphertext).unwrap(), plaintext);
    }
}

#[test]
fn owned_encrypt_age_decrypt_and_back_for_ssh_keys() {
    let mut rng = TestRng(0x00a9_e000_0002);
    for name in ["ed25519", "rsa2048", "rsa3072-pkcs1"] {
        let (public, private) = ssh_pair(name);
        let owned_recipient = Recipient::from_ssh_line(&public).unwrap();
        let age_recipient: age::ssh::Recipient = public.trim().parse().unwrap();
        for len in lengths(&mut rng).into_iter().take(10) {
            let plaintext = rng.bytes(len);
            let ciphertext = encrypt(std::slice::from_ref(&owned_recipient), &plaintext).unwrap();
            assert_eq!(
                age_decrypt(&age_ssh_identity(&private), &ciphertext).unwrap(),
                plaintext,
                "{name} owned->age"
            );
            let ciphertext = age_encrypt(&[Box::new(age_recipient.clone())], &plaintext);
            let identity = Identity::from_ssh_pem(&private).unwrap();
            assert_eq!(
                decrypt(&[identity], &ciphertext).unwrap().as_slice(),
                &plaintext[..],
                "{name} age->owned"
            );
        }
    }
}

#[test]
fn multiple_recipients_interoperate() {
    let (ed_public, ed_private) = ssh_pair("ed25519");
    let (rsa_public, rsa_private) = ssh_pair("rsa2048");
    let x = X25519Identity::generate().unwrap();
    let x_text = secret_text(&x);
    let recipients = [
        Recipient::from(x.to_public()),
        Recipient::from_ssh_line(&ed_public).unwrap(),
        Recipient::from_ssh_line(&rsa_public).unwrap(),
    ];
    let ciphertext = encrypt(&recipients, b"three recipients").unwrap();
    let age_x: age::x25519::Identity = x_text.parse().unwrap();
    assert_eq!(
        age_decrypt(&age_x, &ciphertext).unwrap(),
        b"three recipients"
    );
    assert_eq!(
        age_decrypt(&age_ssh_identity(&ed_private), &ciphertext).unwrap(),
        b"three recipients"
    );
    assert_eq!(
        age_decrypt(&age_ssh_identity(&rsa_private), &ciphertext).unwrap(),
        b"three recipients"
    );
    for identity in [
        x_text.parse::<Identity>().unwrap(),
        Identity::from_ssh_pem(&ed_private).unwrap(),
        Identity::from_ssh_pem(&rsa_private).unwrap(),
    ] {
        assert_eq!(
            decrypt(&[identity], &ciphertext).unwrap().as_slice(),
            b"three recipients"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Tampering, truncation, wrong keys
// ---------------------------------------------------------------------------------------------

/// Every single-byte change and every truncation of a file is rejected, and the age crate agrees
/// that each damaged file is invalid.
#[test]
fn every_byte_flip_and_truncation_fails_without_plaintext() {
    let (public, private) = ssh_pair("ed25519");
    let x = X25519Identity::generate().unwrap();
    let x_text = secret_text(&x);
    let recipients = [
        Recipient::from(x.to_public()),
        Recipient::from_ssh_line(&public).unwrap(),
    ];
    let plaintext = TestRng(7).bytes(100);
    let ciphertext = encrypt(&recipients, &plaintext).unwrap();
    let identities = [
        x_text.parse::<Identity>().unwrap(),
        Identity::from_ssh_pem(&private).unwrap(),
    ];
    let age_x: age::x25519::Identity = x_text.parse().unwrap();
    for i in 0..ciphertext.len() {
        for flip in [0x01, 0x80] {
            let mut damaged = ciphertext.clone();
            damaged[i] ^= flip;
            for identity in &identities {
                assert!(
                    protocol::decrypt_refs(&[&identity.0], &damaged).is_err(),
                    "flip {flip:#x} at {i} accepted"
                );
            }
            assert!(
                age_decrypt(&age_x, &damaged).is_err(),
                "age accepted flip at {i}"
            );
        }
    }
    for len in 0..ciphertext.len() {
        for identity in &identities {
            assert!(protocol::decrypt_refs(&[&identity.0], &ciphertext[..len]).is_err());
        }
    }
    let mut extended = ciphertext;
    extended.push(0);
    assert!(decrypt(&identities, &extended).is_err());
}

#[test]
fn damage_in_a_later_chunk_or_reordered_chunks_release_nothing() {
    let x = X25519Identity::generate().unwrap();
    let x_text = secret_text(&x);
    let plaintext = TestRng(9).bytes(3 * 65536 + 10);
    let ciphertext = encrypt(&[x.to_public().into()], &plaintext).unwrap();
    let identity: Identity = x_text.parse().unwrap();
    let mut damaged = ciphertext.clone();
    let last = damaged.len() - 5;
    damaged[last] ^= 1;
    assert_eq!(
        decrypt(std::slice::from_ref(&identity), &damaged).err(),
        Some(DecryptError::Payload)
    );
    // Swapping two full chunks is caught by the counter nonces.
    let sealed = 65536 + 16;
    let offset = ciphertext.len() - (3 * sealed + 10 + 16);
    let mut swapped = ciphertext.clone();
    swapped[offset..offset + sealed]
        .copy_from_slice(&ciphertext[offset + sealed..offset + 2 * sealed]);
    swapped[offset + sealed..offset + 2 * sealed]
        .copy_from_slice(&ciphertext[offset..offset + sealed]);
    assert_eq!(
        decrypt(&[identity], &swapped).err(),
        Some(DecryptError::Payload)
    );
}

#[test]
fn wrong_keys_find_no_match() {
    let (ed_public, _) = ssh_pair("ed25519");
    let (_, rsa_private) = ssh_pair("rsa2048");
    let ciphertext = encrypt(&[Recipient::from_ssh_line(&ed_public).unwrap()], b"secret").unwrap();
    let other = X25519Identity::generate().unwrap();
    assert_eq!(
        decrypt(&[other.into()], &ciphertext).err(),
        Some(DecryptError::NoMatch)
    );
    assert_eq!(
        decrypt(
            &[Identity::from_ssh_pem(&rsa_private).unwrap()],
            &ciphertext
        )
        .err(),
        Some(DecryptError::NoMatch)
    );
    assert_eq!(decrypt(&[], &ciphertext).err(), Some(DecryptError::NoMatch));
    assert!(encrypt(&[], b"x").is_err());
}

#[test]
fn key_strings_parse_like_age() {
    assert!(read_text("ssh/ecdsa.pub.txt").parse::<Recipient>().is_err());
    assert!(
        "age1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq"
            .parse::<Recipient>()
            .is_err()
    );
    // Non-ASCII input is rejected, not a panic on a character boundary.
    assert!("AGE-SECRET-KEY-\u{e9}xyz".parse::<Identity>().is_err());
    assert!("ag\u{e9}1".parse::<Recipient>().is_err());
    let identity = X25519Identity::generate().unwrap();
    let text = secret_text(&identity);
    assert!(text.starts_with("AGE-SECRET-KEY-1"));
    // Uppercase recipients parse, as with age.
    let upper = identity.to_public().to_string().to_uppercase();
    assert!(upper.parse::<Recipient>().is_ok());
    assert!(text.to_lowercase().parse::<Identity>().is_ok());
    // Mixed case is rejected (BIP 173).
    let position = text
        .char_indices()
        .skip(16)
        .find(|(_, c)| c.is_ascii_alphabetic());
    if let Some((i, c)) = position {
        let mut mixed = text;
        mixed.replace_range(i..=i, &c.to_ascii_lowercase().to_string());
        assert!(mixed.parse::<Identity>().is_err());
    }
}

/// Writes owned-encrypted files for an external decryptor (the Go reference `age` CLI) to the
/// directory in `SWITCHY_AGE_EXPORT_DIR`. Not part of the normal run: it needs that tool.
#[test]
#[ignore = "exports files for an external decryption check"]
fn export_for_reference_decryption() {
    let Ok(dir) = std::env::var("SWITCHY_AGE_EXPORT_DIR") else {
        return;
    };
    let dir = PathBuf::from(dir);
    let x25519: X25519Identity = read_text("go-age/x25519.key.txt")
        .lines()
        .find(|l| l.starts_with("AGE-SECRET-KEY-1"))
        .unwrap()
        .parse()
        .unwrap();
    let recipients = [
        ("x25519", Recipient::from(x25519.to_public())),
        (
            "ssh-ed25519",
            Recipient::from_ssh_line(&read_text("ssh/ed25519.pub.txt")).unwrap(),
        ),
        (
            "ssh-rsa2048",
            Recipient::from_ssh_line(&read_text("ssh/rsa2048.pub.txt")).unwrap(),
        ),
        (
            "ssh-rsa3072-pkcs1",
            Recipient::from_ssh_line(&read_text("ssh/rsa3072-pkcs1.pub.txt")).unwrap(),
        ),
    ];
    for (name, recipient) in &recipients {
        for len in [0, 16, 65536, 65537, 200_000] {
            let file = encrypt(std::slice::from_ref(recipient), &pattern(len)).unwrap();
            std::fs::write(dir.join(format!("{name}-{len}.age")), file).unwrap();
        }
    }
}
