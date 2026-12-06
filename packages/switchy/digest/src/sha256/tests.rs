//! Every backend this machine runs, against NIST's CAVP SHA-256 vectors (byte-oriented
//! `SHA256ShortMsg`, `SHA256LongMsg` and `SHA256Monte` from the SHAVS suite) and FIPS 180-4's
//! examples, and streaming against one-shot at every split point.

use super::{Backend, SHA256_LEN, Sha256};

const SHORT_MESSAGES: &str = include_str!("../../tests/data/SHA256ShortMsg.rsp");
const LONG_MESSAGES: &str = include_str!("../../tests/data/SHA256LongMsg.rsp");
const MONTE_CARLO: &str = include_str!("../../tests/data/SHA256Monte.rsp");

/// The backends this machine can run.
fn backends() -> Vec<Backend> {
    let hardware: &[Option<Backend>] = &[
        #[cfg(sha256_armv8)]
        super::aarch64::supported().then_some(Backend::Armv8),
        #[cfg(sha256_sha_ni)]
        super::x86_64::supported().then_some(Backend::ShaNi),
    ];
    std::iter::once(Backend::Portable)
        .chain(hardware.iter().flatten().copied())
        .collect()
}

fn digest(backend: Backend, message: &[u8]) -> [u8; SHA256_LEN] {
    let mut hasher = Sha256::with_backend(backend);
    hasher.update(message);
    hasher.finalize()
}

fn unhex(text: &str) -> Vec<u8> {
    assert_eq!(text.len() % 2, 0, "odd hex length: {text}");
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// The `key = value` pairs of a CAVP response file, in order.
fn fields(file: &str) -> impl Iterator<Item = (&str, &str)> {
    file.lines().filter_map(|line| {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with('[') {
            return None;
        }
        line.split_once(" = ")
    })
}

/// `(message, digest)` for each case of a ShortMsg/LongMsg response file.
fn message_cases(file: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut cases = Vec::new();
    let mut bits = None;
    let mut message = None;
    for (key, value) in fields(file) {
        match key {
            "Len" => bits = Some(value.parse::<usize>().unwrap()),
            "Msg" => {
                let bits = bits.take().unwrap();
                let mut bytes = unhex(value);
                // A zero-length message is written as one zero byte.
                bytes.truncate(bits / 8);
                message = Some(bytes);
            }
            "MD" => cases.push((message.take().unwrap(), unhex(value))),
            other => panic!("unexpected field {other}"),
        }
    }
    cases
}

#[test]
fn hardware_backend_is_detected_where_every_cpu_has_it() {
    // Every Apple silicon CPU has the ARMv8 SHA-256 instructions.
    #[cfg(all(feature = "std", target_arch = "aarch64", target_os = "macos"))]
    assert_eq!(Backend::detect(), Backend::Armv8);
    assert!(backends().contains(&Backend::detect()));
}

#[test]
fn short_messages_match_cavp_vectors() {
    let cases = message_cases(SHORT_MESSAGES);
    assert_eq!(cases.len(), 65);
    for backend in backends() {
        for (message, expected) in &cases {
            assert_eq!(
                digest(backend, message).as_slice(),
                expected.as_slice(),
                "{backend:?}, {} bytes",
                message.len()
            );
        }
    }
}

#[test]
fn long_messages_match_cavp_vectors() {
    let cases = message_cases(LONG_MESSAGES);
    assert_eq!(cases.len(), 64);
    for backend in backends() {
        for (message, expected) in &cases {
            assert_eq!(
                digest(backend, message).as_slice(),
                expected.as_slice(),
                "{backend:?}, {} bytes",
                message.len()
            );
        }
    }
}

#[test]
fn monte_carlo_matches_cavp_vectors() {
    let mut fields = fields(MONTE_CARLO);
    let (key, seed) = fields.next().unwrap();
    assert_eq!(key, "Seed");
    let seed: [u8; SHA256_LEN] = unhex(seed).try_into().unwrap();
    let mut checkpoints = Vec::new();
    for (key, value) in fields {
        match key {
            "COUNT" => assert_eq!(value.parse::<usize>().unwrap(), checkpoints.len()),
            "MD" => checkpoints.push(unhex(value)),
            other => panic!("unexpected field {other}"),
        }
    }
    assert_eq!(checkpoints.len(), 100);

    for backend in backends() {
        let mut seed = seed;
        for (count, expected) in checkpoints.iter().enumerate() {
            // SHAVS 6.4: each checkpoint chains 1000 digests of the previous three.
            let mut previous = [seed; 3];
            for _ in 0..1000 {
                let next = digest(backend, previous.as_flattened());
                previous = [previous[1], previous[2], next];
            }
            seed = previous[2];
            assert_eq!(
                seed.as_slice(),
                expected.as_slice(),
                "{backend:?}, COUNT {count}"
            );
        }
    }
}

#[test]
fn fips_examples_and_a_million_a() {
    let million_a = vec![b'a'; 1_000_000];
    let cases: [(&[u8], &str); 3] = [
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            &million_a,
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
        ),
    ];
    for backend in backends() {
        for (message, expected) in cases {
            assert_eq!(
                crate::hex(&digest(backend, message)),
                expected,
                "{backend:?}"
            );
        }
    }
}

/// A deterministic byte stream (xorshift) for the split tests.
fn pseudo_random_bytes(len: usize, mut state: u64) -> Vec<u8> {
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

#[test]
fn streaming_matches_one_shot_at_every_split() {
    // Lengths around the padding boundaries: 55/56 bytes leave room for the length or not.
    for len in (0..=3 * 64 + 1).chain([1000, 4096 + 7]) {
        let message = pseudo_random_bytes(len, 0x9e37_79b9_7f4a_7c15 ^ len as u64);
        for backend in backends() {
            let expected = digest(backend, &message);
            for split in 0..=len {
                let mut hasher = Sha256::with_backend(backend);
                hasher.update(&message[..split]);
                hasher.update(&message[split..]);
                assert_eq!(
                    hasher.finalize(),
                    expected,
                    "{backend:?}, {len} split at {split}"
                );
            }
            if len > 3 * 64 + 1 {
                continue;
            }
            for second in (0..=len).step_by(7) {
                for first in (0..=second).step_by(5) {
                    let mut hasher = Sha256::with_backend(backend);
                    hasher.update(&message[..first]);
                    hasher.update(&message[first..second]);
                    let clone = hasher.clone();
                    hasher.update(&message[second..]);
                    assert_eq!(
                        hasher.finalize(),
                        expected,
                        "{backend:?}, {len}: {first}, {second}"
                    );
                    let mut clone = clone;
                    clone.update(&message[second..]);
                    assert_eq!(clone.finalize(), expected);
                }
            }
        }
    }
}

#[test]
fn streaming_byte_at_a_time() {
    let message = pseudo_random_bytes(3 * 64 + 9, 7);
    for backend in backends() {
        let expected = digest(backend, &message);
        let mut bytewise = Sha256::with_backend(backend);
        for byte in &message {
            bytewise.update([*byte]);
        }
        assert_eq!(bytewise.finalize(), expected);
    }
}

#[cfg(feature = "std")]
#[test]
fn streaming_through_io_write() {
    use std::io::Write as _;

    let message = pseudo_random_bytes(3 * 64 + 9, 7);
    for backend in backends() {
        let expected = digest(backend, &message);
        let mut writer = Sha256::with_backend(backend);
        std::io::copy(&mut message.as_slice(), &mut writer).unwrap();
        writer.write_all(&[]).unwrap();
        writer.flush().unwrap();
        assert_eq!(writer.finalize(), expected);
    }
}

#[test]
fn backends_agree_on_many_lengths() {
    let backends = backends();
    for len in (0..2048).step_by(13).chain([65_536, 65_536 + 63]) {
        let message = pseudo_random_bytes(len, len as u64 + 1);
        let expected = digest(Backend::Portable, &message);
        for backend in &backends {
            assert_eq!(digest(*backend, &message), expected, "{backend:?}, {len}");
        }
        assert_eq!(crate::sha256(&message), expected);
    }
}
