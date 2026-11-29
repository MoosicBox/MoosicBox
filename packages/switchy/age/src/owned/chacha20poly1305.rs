//! `ChaCha20`, `Poly1305` and the `ChaCha20-Poly1305` AEAD (RFC 8439).
//!
//! `ChaCha20` is add/rotate/xor only. `Poly1305` is the 26-bit-limb "donna-32" construction: every
//! operation is a fixed sequence of multiplies, adds, shifts and masks; the final reduction
//! selects between `h` and `h - p` with a mask, not a branch. Decryption authenticates the
//! whole ciphertext before writing any plaintext.

use super::secret::{ct_eq, wipe, wipe_u32};

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;

/// Authentication failed (or the input was too short to carry a tag).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AeadError;

const fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

/// The `ChaCha20` block function: 64 bytes of keystream for `counter`.
fn block(key: &[u8; KEY_LEN], counter: u32, nonce: &[u8; NONCE_LEN], out: &mut [u8; 64]) {
    let mut input = [0_u32; 16];
    input[0] = 0x6170_7865;
    input[1] = 0x3320_646e;
    input[2] = 0x7962_2d32;
    input[3] = 0x6b20_6574;
    for (i, chunk) in key.as_chunks::<4>().0.iter().enumerate() {
        input[4 + i] = u32::from_le_bytes(*chunk);
    }
    input[12] = counter;
    for (i, chunk) in nonce.as_chunks::<4>().0.iter().enumerate() {
        input[13 + i] = u32::from_le_bytes(*chunk);
    }
    let mut working = input;
    for _ in 0..10 {
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }
    for (i, chunk) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *chunk = working[i].wrapping_add(input[i]).to_le_bytes();
    }
    wipe_u32(&mut working);
    wipe_u32(&mut input);
}

/// XOR `data` with the `ChaCha20` keystream starting at block `counter`.
///
/// # Panics
/// Panics if the data would wrap the 32-bit block counter (more than 256 GiB; every caller
/// encrypts at most one 64 KiB age chunk).
pub fn chacha20_xor(key: &[u8; KEY_LEN], nonce: &[u8; NONCE_LEN], counter: u32, data: &mut [u8]) {
    let blocks = data.len().div_ceil(64) as u64;
    assert!(
        u64::from(counter) + blocks <= 1 << 32,
        "ChaCha20 block counter would wrap"
    );
    let mut keystream = [0_u8; 64];
    for (i, chunk) in data.chunks_mut(64).enumerate() {
        #[allow(clippy::cast_possible_truncation)] // bounded by the assertion above
        block(key, counter.wrapping_add(i as u32), nonce, &mut keystream);
        for (byte, k) in chunk.iter_mut().zip(keystream) {
            *byte ^= k;
        }
    }
    wipe(&mut keystream);
}

/// Poly1305 one-time authenticator.
struct Poly1305 {
    r: [u32; 5],
    h: [u32; 5],
    pad: [u32; 4],
}

const MASK26: u32 = 0x03ff_ffff;

fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().expect("4 bytes"))
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        Self {
            // r is clamped as the specification requires.
            r: [
                le32(&key[0..]) & 0x03ff_ffff,
                (le32(&key[3..]) >> 2) & 0x03ff_ff03,
                (le32(&key[6..]) >> 4) & 0x03ff_c0ff,
                (le32(&key[9..]) >> 6) & 0x03f0_3fff,
                (le32(&key[12..]) >> 8) & 0x000f_ffff,
            ],
            h: [0; 5],
            pad: [
                le32(&key[16..]),
                le32(&key[20..]),
                le32(&key[24..]),
                le32(&key[28..]),
            ],
        }
    }

    /// Absorb one 16-byte block; `hibit` is `1 << 24` for full blocks and 0 for the padded
    /// final partial block (whose 0x01 terminator is already in `m`).
    fn block(&mut self, m: &[u8; 16], hibit: u32) {
        let [r0, r1, r2, r3, r4] = self.r.map(u64::from);
        let (s1, s2, s3, s4) = (r1 * 5, r2 * 5, r3 * 5, r4 * 5);
        let mut h = self.h;
        h[0] += le32(&m[0..]) & MASK26;
        h[1] += (le32(&m[3..]) >> 2) & MASK26;
        h[2] += (le32(&m[6..]) >> 4) & MASK26;
        h[3] += (le32(&m[9..]) >> 6) & MASK26;
        h[4] += (le32(&m[12..]) >> 8) | hibit;
        let [h0, h1, h2, h3, h4] = h.map(u64::from);

        let d0 = h0 * r0 + h1 * s4 + h2 * s3 + h3 * s2 + h4 * s1;
        let mut d1 = h0 * r1 + h1 * r0 + h2 * s4 + h3 * s3 + h4 * s2;
        let mut d2 = h0 * r2 + h1 * r1 + h2 * r0 + h3 * s4 + h4 * s3;
        let mut d3 = h0 * r3 + h1 * r2 + h2 * r1 + h3 * r0 + h4 * s4;
        let mut d4 = h0 * r4 + h1 * r3 + h2 * r2 + h3 * r1 + h4 * r0;

        #[allow(clippy::cast_possible_truncation)] // every carry fits in 32 bits
        {
            let mut c = d0 >> 26;
            h[0] = (d0 as u32) & MASK26;
            d1 += c;
            c = d1 >> 26;
            h[1] = (d1 as u32) & MASK26;
            d2 += c;
            c = d2 >> 26;
            h[2] = (d2 as u32) & MASK26;
            d3 += c;
            c = d3 >> 26;
            h[3] = (d3 as u32) & MASK26;
            d4 += c;
            c = d4 >> 26;
            h[4] = (d4 as u32) & MASK26;
            h[0] += (c as u32) * 5;
            let c = h[0] >> 26;
            h[0] &= MASK26;
            h[1] += c;
        }
        self.h = h;
    }

    fn update_padded(&mut self, data: &[u8]) {
        let (blocks, rest) = data.as_chunks::<16>();
        for m in blocks {
            self.block(m, 1 << 24);
        }
        if !rest.is_empty() {
            // The AEAD zero-pads to 16 bytes, so a partial block is absorbed as a full one.
            let mut m = [0_u8; 16];
            m[..rest.len()].copy_from_slice(rest);
            self.block(&m, 1 << 24);
            wipe(&mut m);
        }
    }

    /// Raw Poly1305 over `msg` (the final partial block gets the 0x01 terminator).
    #[cfg(test)]
    fn update_raw(&mut self, data: &[u8]) {
        let (blocks, rest) = data.as_chunks::<16>();
        for m in blocks {
            self.block(m, 1 << 24);
        }
        if !rest.is_empty() {
            let mut m = [0_u8; 16];
            m[..rest.len()].copy_from_slice(rest);
            m[rest.len()] = 1;
            self.block(&m, 0);
            wipe(&mut m);
        }
    }

    fn finalize(mut self) -> [u8; 16] {
        let mut h = self.h;
        let mut c = h[1] >> 26;
        h[1] &= MASK26;
        h[2] += c;
        c = h[2] >> 26;
        h[2] &= MASK26;
        h[3] += c;
        c = h[3] >> 26;
        h[3] &= MASK26;
        h[4] += c;
        c = h[4] >> 26;
        h[4] &= MASK26;
        h[0] += c * 5;
        c = h[0] >> 26;
        h[0] &= MASK26;
        h[1] += c;

        // g = h + 5 - 2^130; if it does not underflow, h >= p and g is the reduced value.
        let mut g = [0_u32; 5];
        g[0] = h[0] + 5;
        c = g[0] >> 26;
        g[0] &= MASK26;
        g[1] = h[1] + c;
        c = g[1] >> 26;
        g[1] &= MASK26;
        g[2] = h[2] + c;
        c = g[2] >> 26;
        g[2] &= MASK26;
        g[3] = h[3] + c;
        c = g[3] >> 26;
        g[3] &= MASK26;
        g[4] = (h[4] + c).wrapping_sub(1 << 26);

        // mask is all ones when g did not underflow (top bit clear).
        let mask = (core::hint::black_box(g[4]) >> 31).wrapping_sub(1);
        for i in 0..5 {
            h[i] = (h[i] & !mask) | (g[i] & mask);
        }

        let w0 = h[0] | (h[1] << 26);
        let w1 = (h[1] >> 6) | (h[2] << 20);
        let w2 = (h[2] >> 12) | (h[3] << 14);
        let w3 = (h[3] >> 18) | (h[4] << 8);

        let mut out = [0_u8; 16];
        let mut f = u64::from(w0) + u64::from(self.pad[0]);
        #[allow(clippy::cast_possible_truncation)] // keeping the low 32 bits is the point
        {
            out[0..4].copy_from_slice(&(f as u32).to_le_bytes());
            f = u64::from(w1) + u64::from(self.pad[1]) + (f >> 32);
            out[4..8].copy_from_slice(&(f as u32).to_le_bytes());
            f = u64::from(w2) + u64::from(self.pad[2]) + (f >> 32);
            out[8..12].copy_from_slice(&(f as u32).to_le_bytes());
            f = u64::from(w3) + u64::from(self.pad[3]) + (f >> 32);
            out[12..16].copy_from_slice(&(f as u32).to_le_bytes());
        }
        wipe_u32(&mut h);
        wipe_u32(&mut g);
        wipe_u32(&mut self.h);
        out
    }
}

impl Drop for Poly1305 {
    fn drop(&mut self) {
        wipe_u32(&mut self.r);
        wipe_u32(&mut self.h);
        wipe_u32(&mut self.pad);
    }
}

/// One-shot raw Poly1305, for the RFC 8439 known-answer tests.
#[cfg(test)]
#[must_use]
pub fn poly1305(key: &[u8; 32], msg: &[u8]) -> [u8; 16] {
    let mut mac = Poly1305::new(key);
    mac.update_raw(msg);
    mac.finalize()
}

fn poly1305_key(key: &[u8; KEY_LEN], nonce: &[u8; NONCE_LEN]) -> [u8; 32] {
    let mut out = [0_u8; 64];
    block(key, 0, nonce, &mut out);
    let mut otk = [0_u8; 32];
    otk.copy_from_slice(&out[..32]);
    wipe(&mut out);
    otk
}

fn aead_tag(key: &[u8; KEY_LEN], nonce: &[u8; NONCE_LEN], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let mut otk = poly1305_key(key, nonce);
    let mut mac = Poly1305::new(&otk);
    wipe(&mut otk);
    mac.update_padded(aad);
    mac.update_padded(ct);
    let mut lengths = [0_u8; 16];
    lengths[..8].copy_from_slice(&(aad.len() as u64).to_le_bytes());
    lengths[8..].copy_from_slice(&(ct.len() as u64).to_le_bytes());
    mac.update_padded(&lengths);
    mac.finalize()
}

/// Encrypt `plaintext`, returning `ciphertext || tag`.
#[must_use]
pub fn seal(key: &[u8; KEY_LEN], nonce: &[u8; NONCE_LEN], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(plaintext.len() + TAG_LEN);
    out.extend_from_slice(plaintext);
    chacha20_xor(key, nonce, 1, &mut out);
    let tag = aead_tag(key, nonce, aad, &out);
    out.extend_from_slice(&tag);
    out
}

/// Authenticate `sealed` (`ciphertext || tag`) and only then decrypt it into `out`, which must be
/// exactly `sealed.len() - TAG_LEN` bytes. On failure `out` is left untouched.
///
/// # Errors
/// Returns [`AeadError`] when the input is shorter than a tag, `out` has the wrong length, or the
/// tag does not verify.
pub fn open_into(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    sealed: &[u8],
    out: &mut [u8],
) -> Result<(), AeadError> {
    let Some(ct_len) = sealed.len().checked_sub(TAG_LEN) else {
        return Err(AeadError);
    };
    if out.len() != ct_len {
        return Err(AeadError);
    }
    let (ct, tag) = sealed.split_at(ct_len);
    let expected = aead_tag(key, nonce, aad, ct);
    if !ct_eq(&expected, tag) {
        return Err(AeadError);
    }
    out.copy_from_slice(ct);
    chacha20_xor(key, nonce, 1, out);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owned::test_util::{hex, vector_blocks};

    const RFC8439_APPENDIX_A: &str = include_str!("../../tests/vectors/rfc8439-appendix-a.txt");

    fn arr<const N: usize>(bytes: &[u8]) -> [u8; N] {
        bytes.try_into().unwrap()
    }

    /// RFC 8439 section 2.3.2 (block function) and 2.4.2 (encryption).
    #[test]
    fn rfc_8439_section_2_chacha20() {
        let key: [u8; 32] = arr(&(0..32).collect::<Vec<u8>>());
        let mut out = [0_u8; 64];
        block(&key, 1, &arr(&hex("000000090000004a00000000")), &mut out);
        assert_eq!(
            out.to_vec(),
            hex(
                "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4e\
                 d2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e"
            )
        );
        let mut data = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.".to_vec();
        chacha20_xor(&key, &arr(&hex("000000000000004a00000000")), 1, &mut data);
        assert_eq!(
            data,
            hex(
                "6e2e359a2568f98041ba0728dd0d6981e97e7aec1d4360c20a27afccfd9fae0b\
                 f91b65c5524733ab8f593dabcd62b3571639d624e65152ab8f530c359f0861d8\
                 07ca0dbf500d6a6156a38e088a22b65e52bc514d16ccf806818ce91ab7793736\
                 5af90bbf74a35be6b40b8eedf2785e42874d"
            )
        );
    }

    /// RFC 8439 section 2.5.2 (Poly1305) and 2.8.2 (AEAD).
    #[test]
    fn rfc_8439_section_2_poly1305_and_aead() {
        let key = arr(&hex(
            "85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b",
        ));
        assert_eq!(
            poly1305(&key, b"Cryptographic Forum Research Group").to_vec(),
            hex("a8061dc1305136c6c22b8baf0c0127a9")
        );

        let key = arr(&hex(
            "808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f",
        ));
        let nonce = arr(&hex("070000004041424344454647"));
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let sealed = seal(&key, &nonce, &aad, plaintext);
        let expected_ct = hex(
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6\
             3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36\
             92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc\
             3ff4def08e4b7a9de576d26586cec64b6116",
        );
        assert_eq!(sealed[..plaintext.len()], expected_ct[..]);
        assert_eq!(
            sealed[plaintext.len()..].to_vec(),
            hex("1ae10b594f09e26a7e902ecbd0600691")
        );
        let mut out = vec![0; plaintext.len()];
        open_into(&key, &nonce, &aad, &sealed, &mut out).unwrap();
        assert_eq!(out, plaintext);
    }

    /// Every vector in RFC 8439 Appendix A (A.1 block, A.2 encryption, A.3 Poly1305 including
    /// the reduction edge cases, A.4 one-time key generation, A.5 AEAD decryption).
    #[test]
    fn rfc_8439_appendix_a() {
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        for v in vector_blocks(RFC8439_APPENDIX_A) {
            let section = v["section"].clone();
            let get = |k: &str| hex(&v[k]);
            match section.as_str() {
                "A.1" => {
                    let mut out = [0_u8; 64];
                    block(
                        &arr(&get("key")),
                        v["counter"].parse().unwrap(),
                        &arr(&get("nonce")),
                        &mut out,
                    );
                    assert_eq!(out.to_vec(), get("keystream"));
                }
                "A.2" => {
                    let mut data = get("plaintext");
                    chacha20_xor(
                        &arr(&get("key")),
                        &arr(&get("nonce")),
                        v["counter"].parse().unwrap(),
                        &mut data,
                    );
                    assert_eq!(data, get("ciphertext"));
                }
                "A.3" => {
                    let key: [u8; 32] = if v.contains_key("key") {
                        arr(&get("key"))
                    } else {
                        arr(&[get("r"), get("s")].concat())
                    };
                    assert_eq!(poly1305(&key, &get("msg")).to_vec(), get("tag"));
                }
                "A.4" => {
                    assert_eq!(
                        poly1305_key(&arr(&get("key")), &arr(&get("nonce"))).to_vec(),
                        get("otk")
                    );
                }
                "A.5" => {
                    let key = arr(&get("key"));
                    let nonce = arr(&get("nonce"));
                    assert_eq!(poly1305_key(&key, &nonce).to_vec(), get("otk"));
                    let sealed = [get("ciphertext"), get("tag")].concat();
                    let mut out = vec![0; get("ciphertext").len()];
                    open_into(&key, &nonce, &get("aad"), &sealed, &mut out).unwrap();
                    assert_eq!(out, get("plaintext"));
                    // Every single-bit flip of the sealed input is rejected without output.
                    for bit in 0..sealed.len() * 8 {
                        let mut damaged = sealed.clone();
                        damaged[bit / 8] ^= 1 << (bit % 8);
                        let mut out = vec![0xa5; out.len()];
                        assert_eq!(
                            open_into(&key, &nonce, &get("aad"), &damaged, &mut out),
                            Err(AeadError)
                        );
                        assert!(out.iter().all(|&b| b == 0xa5), "plaintext released");
                    }
                }
                other => panic!("unexpected section {other}"),
            }
            *counts.entry(section).or_default() += 1;
        }
        let expected: std::collections::BTreeMap<String, usize> =
            [("A.1", 5), ("A.2", 3), ("A.3", 11), ("A.4", 3), ("A.5", 1)]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect();
        assert_eq!(counts, expected);
    }

    #[test]
    fn open_rejects_short_and_mismatched_lengths() {
        let key = [1; 32];
        let nonce = [2; 12];
        let sealed = seal(&key, &nonce, b"", b"abc");
        assert_eq!(
            open_into(&key, &nonce, b"", &sealed[..15], &mut []),
            Err(AeadError)
        );
        assert_eq!(
            open_into(&key, &nonce, b"", &sealed, &mut [0; 2]),
            Err(AeadError)
        );
        assert_eq!(
            open_into(&key, &nonce, b"x", &sealed, &mut [0; 3]),
            Err(AeadError)
        );
        assert_eq!(
            open_into(&[3; 32], &nonce, b"", &sealed, &mut [0; 3]),
            Err(AeadError)
        );
    }
}
