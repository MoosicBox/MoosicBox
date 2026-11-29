//! RSA with OAEP-SHA-256 (RFC 8017), for age's `ssh-rsa` recipient type.
//!
//! Integers are little-endian `u64` limb vectors whose length is fixed by the modulus. The
//! private-key operation is a fixed-window (4-bit) Montgomery exponentiation over every bit
//! position of the modulus width: each window does four squarings and one multiplication by a
//! table entry chosen by scanning the whole table with masks, and Montgomery reduction ends with
//! a masked (not branched) subtraction. OAEP decoding examines every byte and reports one
//! undifferentiated error. The public-key operation and everything that depends only on the
//! modulus are allowed to be variable-time.

use super::secret::{SecretVec, barrier_u64, ct_eq, ct_is_zero_u64, wipe, wipe_u64};
use super::sha2::Sha256;

pub const MIN_BITS: usize = 2048;
pub const MAX_BITS: usize = 4096;

/// A public modulus with its Montgomery constants.
#[derive(Clone)]
pub struct Modulus {
    n: Vec<u64>,
    n0inv: u64,
    rr: Vec<u64>,
    bytes: usize,
}

fn limbs_from_be(bytes: &[u8], limbs: usize) -> Option<Vec<u64>> {
    if bytes.len() > limbs * 8 {
        return None;
    }
    let mut out = vec![0_u64; limbs];
    for (i, &b) in bytes.iter().rev().enumerate() {
        out[i / 8] |= u64::from(b) << (8 * (i % 8));
    }
    Some(out)
}

fn limbs_to_be(limbs: &[u64], len: usize) -> Vec<u8> {
    let mut out = vec![0_u8; len];
    for (i, slot) in out.iter_mut().rev().enumerate() {
        if i / 8 < limbs.len() {
            #[allow(clippy::cast_possible_truncation)] // one byte of a limb
            {
                *slot = (limbs[i / 8] >> (8 * (i % 8))) as u8;
            }
        }
    }
    out
}

/// `a - b` in place over equal-length slices; returns the borrow (0 or 1).
fn sub_in_place(a: &mut [u64], b: &[u64]) -> u64 {
    let mut borrow = 0_u64;
    for (x, &y) in a.iter_mut().zip(b) {
        let (d1, b1) = x.overflowing_sub(y);
        let (d2, b2) = d1.overflowing_sub(borrow);
        *x = d2;
        borrow = u64::from(b1 | b2);
    }
    borrow
}

/// Variable-time `a < b` for public values.
fn less_than(a: &[u64], b: &[u64]) -> bool {
    for (x, y) in a.iter().rev().zip(b.iter().rev()) {
        if x != y {
            return x < y;
        }
    }
    false
}

fn bit_length(a: &[u64]) -> usize {
    for (i, &limb) in a.iter().enumerate().rev() {
        if limb != 0 {
            return i * 64 + (64 - limb.leading_zeros() as usize);
        }
    }
    0
}

impl Modulus {
    /// Build from a big-endian modulus; it must be odd and `MIN_BITS..=MAX_BITS` bits long.
    #[must_use]
    pub fn new(be: &[u8]) -> Option<Self> {
        let limbs = be.len().div_ceil(8).max(1);
        let n = limbs_from_be(be, limbs)?;
        let bits = bit_length(&n);
        if !(MIN_BITS..=MAX_BITS).contains(&bits) || n[0] & 1 == 0 {
            return None;
        }
        let n = n[..bits.div_ceil(64)].to_vec();
        // -n^-1 mod 2^64 by Newton iteration (each step doubles the correct low bits).
        let mut inv = 1_u64;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2_u64.wrapping_sub(n[0].wrapping_mul(inv)));
        }
        let n0inv = inv.wrapping_neg();
        // R^2 mod n by doubling 1 a total of 2 * 64 * limbs times (n is public).
        let mut rr = vec![0_u64; n.len()];
        rr[0] = 1;
        for _ in 0..2 * 64 * n.len() {
            let carry = rr[n.len() - 1] >> 63;
            for i in (1..n.len()).rev() {
                rr[i] = (rr[i] << 1) | (rr[i - 1] >> 63);
            }
            rr[0] <<= 1;
            if carry == 1 || !less_than(&rr, &n) {
                sub_in_place(&mut rr, &n);
            }
        }
        Some(Self {
            n,
            n0inv,
            rr,
            bytes: bits.div_ceil(8),
        })
    }

    /// The modulus length in bytes (`k` in RFC 8017).
    #[must_use]
    pub const fn len_bytes(&self) -> usize {
        self.bytes
    }

    #[must_use]
    pub fn to_be(&self) -> Vec<u8> {
        limbs_to_be(&self.n, self.bytes)
    }

    /// Montgomery product `a * b * R^-1 mod n` for `a, b < n`. Constant-time in `a` and `b`.
    // Names follow the CIOS algorithm (Koc, Acar and Kaliski, 1996).
    #[allow(clippy::many_single_char_names)]
    fn mont_mul(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let s = self.n.len();
        let mut t = vec![0_u64; s + 2];
        for &bi in b {
            let mut carry = 0_u128;
            for j in 0..s {
                let v = u128::from(t[j]) + u128::from(a[j]) * u128::from(bi) + carry;
                #[allow(clippy::cast_possible_truncation)]
                {
                    t[j] = v as u64;
                }
                carry = v >> 64;
            }
            let v = u128::from(t[s]) + carry;
            #[allow(clippy::cast_possible_truncation)]
            {
                t[s] = v as u64;
                t[s + 1] = (v >> 64) as u64;
            }

            let m = t[0].wrapping_mul(self.n0inv);
            let v = u128::from(t[0]) + u128::from(m) * u128::from(self.n[0]);
            let mut carry = v >> 64;
            for j in 1..s {
                let v = u128::from(t[j]) + u128::from(m) * u128::from(self.n[j]) + carry;
                #[allow(clippy::cast_possible_truncation)]
                {
                    t[j - 1] = v as u64;
                }
                carry = v >> 64;
            }
            let v = u128::from(t[s]) + carry;
            #[allow(clippy::cast_possible_truncation)]
            {
                t[s - 1] = v as u64;
                t[s] = t[s + 1] + (v >> 64) as u64;
            }
        }
        // t < 2n; subtract n unless that borrows past the top limb, chosen by mask.
        let mut reduced = t[..s].to_vec();
        let borrow = sub_in_place(&mut reduced, &self.n);
        let keep_reduced = barrier_u64((t[s] | (borrow ^ 1)) & 1).wrapping_neg();
        let mut out = vec![0_u64; s];
        for i in 0..s {
            out[i] = (reduced[i] & keep_reduced) | (t[i] & !keep_reduced);
        }
        wipe_u64(&mut t);
        wipe_u64(&mut reduced);
        out
    }

    fn to_mont(&self, a: &[u64]) -> Vec<u64> {
        self.mont_mul(a, &self.rr)
    }

    fn out_of_mont(&self, a: &[u64]) -> Vec<u64> {
        let mut one = vec![0_u64; self.n.len()];
        one[0] = 1;
        self.mont_mul(a, &one)
    }

    /// Decode a big-endian integer that must be below n.
    fn element(&self, be: &[u8]) -> Option<Vec<u64>> {
        let x = limbs_from_be(be, self.n.len())?;
        less_than(&x, &self.n).then_some(x)
    }

    /// `x^e mod n` for a public exponent (variable-time in e only).
    fn pow_public(&self, x: &[u64], e: u64) -> Vec<u64> {
        let base = self.to_mont(x);
        let mut acc = base.clone();
        for bit in (0..e.ilog2()).rev() {
            acc = self.mont_mul(&acc, &acc);
            if (e >> bit) & 1 == 1 {
                acc = self.mont_mul(&acc, &base);
            }
        }
        self.out_of_mont(&acc)
    }

    /// `x^d mod n` for a secret exponent of at most `n.len()` limbs, constant-time in `x` and `d`.
    fn pow_secret(&self, x: &[u64], d: &[u64]) -> Vec<u64> {
        let s = self.n.len();
        let mut one = vec![0_u64; s];
        one[0] = 1;
        let mut table: Vec<Vec<u64>> = Vec::with_capacity(16);
        table.push(self.to_mont(&one));
        table.push(self.to_mont(x));
        for i in 2..16 {
            let next = self.mont_mul(&table[i - 1], &table[1]);
            table.push(next);
        }
        let mut acc = table[0].clone();
        let mut selected = vec![0_u64; s];
        for window in (0..s * 16).rev() {
            for _ in 0..4 {
                acc = self.mont_mul(&acc, &acc);
            }
            let limb = d.get(window / 16).copied().unwrap_or(0);
            let w = (limb >> (4 * (window % 16))) & 0xf;
            selected.fill(0);
            for (index, entry) in table.iter().enumerate() {
                let hit = ct_is_zero_u64(w ^ index as u64);
                for (slot, &value) in selected.iter_mut().zip(entry) {
                    *slot |= value & hit;
                }
            }
            acc = self.mont_mul(&acc, &selected);
        }
        let out = self.out_of_mont(&acc);
        for entry in &mut table {
            wipe_u64(entry);
        }
        wipe_u64(&mut acc);
        wipe_u64(&mut selected);
        out
    }
}

/// An RSA public key.
#[derive(Clone)]
pub struct PublicKey {
    pub modulus: Modulus,
    pub e: u64,
}

/// An RSA private key (the exponent `d` is wiped on drop).
pub struct PrivateKey {
    pub public: PublicKey,
    d: Vec<u64>,
}

impl Drop for PrivateKey {
    fn drop(&mut self) {
        wipe_u64(&mut self.d);
    }
}

/// The public exponent must be odd, at least 3 and below 2^33 (the `rsa` crate's bound).
fn valid_exponent(e_be: &[u8]) -> Option<u64> {
    if e_be.len() > 8 {
        return None;
    }
    let mut buf = [0_u8; 8];
    buf[8 - e_be.len()..].copy_from_slice(e_be);
    let e = u64::from_be_bytes(buf);
    ((3..(1 << 33)).contains(&e) && e & 1 == 1).then_some(e)
}

impl PublicKey {
    #[must_use]
    pub fn new(n_be: &[u8], e_be: &[u8]) -> Option<Self> {
        Some(Self {
            modulus: Modulus::new(n_be)?,
            e: valid_exponent(e_be)?,
        })
    }

    /// RSAES-OAEP-ENCRYPT with SHA-256 and MGF1-SHA-256 (RFC 8017 section 7.1.1).
    ///
    /// # Errors
    /// Returns an error when the message is too long or entropy is unavailable.
    pub fn encrypt_oaep(&self, label: &[u8], message: &[u8]) -> Result<Vec<u8>, ()> {
        let k = self.modulus.len_bytes();
        let mut seed = [0_u8; 32];
        super::entropy::fill(&mut seed).map_err(|_| ())?;
        let em = oaep_encode(k, label, message, &seed);
        wipe(&mut seed);
        let em = em?;
        let m = self.modulus.element(&em).ok_or(())?;
        let c = self.modulus.pow_public(&m, self.e);
        Ok(limbs_to_be(&c, k))
    }
}

fn mgf1_xor(seed: &[u8], out: &mut [u8]) {
    for (counter, chunk) in out.chunks_mut(32).enumerate() {
        let mut hasher = Sha256::new();
        hasher.update(seed);
        #[allow(clippy::cast_possible_truncation)] // masks are far shorter than 2^32 blocks
        hasher.update(&(counter as u32).to_be_bytes());
        let mask = hasher.finalize();
        for (b, m) in chunk.iter_mut().zip(mask) {
            *b ^= m;
        }
    }
}

/// EME-OAEP encoding with an explicit seed (exposed for the RFC-style known-answer test).
fn oaep_encode(k: usize, label: &[u8], message: &[u8], seed: &[u8; 32]) -> Result<Vec<u8>, ()> {
    if k < 2 * 32 + 2 || message.len() > k - 2 * 32 - 2 {
        return Err(());
    }
    let mut em = vec![0_u8; k];
    let (seed_part, db) = em[1..].split_at_mut(32);
    db[..32].copy_from_slice(&Sha256::digest(label));
    let one = db.len() - message.len() - 1;
    db[one] = 1;
    db[one + 1..].copy_from_slice(message);
    seed_part.copy_from_slice(seed);
    mgf1_xor(seed, db);
    let mut seed_mask_input = db.to_vec();
    mgf1_xor(&seed_mask_input, seed_part);
    wipe(&mut seed_mask_input);
    Ok(em)
}

/// EME-OAEP decoding over every byte, with one undifferentiated failure.
fn oaep_decode(label: &[u8], em: &mut [u8]) -> Option<SecretVec> {
    let k = em.len();
    if k < 2 * 32 + 2 {
        return None;
    }
    let first_byte_zero = ct_is_zero_u64(u64::from(em[0]));
    let (seed, db) = em[1..].split_at_mut(32);
    let mut db_copy = db.to_vec();
    mgf1_xor(&db_copy, seed);
    wipe(&mut db_copy);
    mgf1_xor(seed, db);
    let label_hash = Sha256::digest(label);
    let hash_ok = if ct_eq(&db[..32], &label_hash) {
        u64::MAX
    } else {
        0
    };

    // Find the first nonzero byte after the label hash: it must be 0x01. Track with masks.
    let mut looking = u64::MAX;
    let mut index = 0_u64;
    let mut bad_padding = 0_u64;
    for (i, &byte) in db.iter().enumerate().skip(32) {
        let is_zero = ct_is_zero_u64(u64::from(byte));
        let is_one = ct_is_zero_u64(u64::from(byte ^ 1));
        // The first nonzero byte (while looking) records the index; if it is not 0x01 that is bad.
        index |= looking & !is_zero & (i as u64);
        bad_padding |= looking & !is_zero & !is_one;
        looking &= is_zero;
    }
    let ok = first_byte_zero & hash_ok & !looking & !bad_padding;
    if barrier_u64(ok) != u64::MAX {
        wipe(db);
        return None;
    }
    #[allow(clippy::cast_possible_truncation)] // index < k
    let start = index as usize + 1;
    let message = SecretVec::from_slice(&db[start..]);
    wipe(db);
    Some(message)
}

impl PrivateKey {
    /// Build from big-endian components and check them: `d < n`, and a test value survives an
    /// encrypt/decrypt round trip (which rejects mismatched `e`, `d` and `n`).
    #[must_use]
    pub fn new(n_be: &[u8], e_be: &[u8], d_be: &[u8]) -> Option<Self> {
        let public = PublicKey::new(n_be, e_be)?;
        let d = public.modulus.element(d_be)?;
        let key = Self { public, d };
        let mut two = vec![0_u64; key.public.modulus.n.len()];
        two[0] = 2;
        let c = key.public.modulus.pow_public(&two, key.public.e);
        let mut back = key.public.modulus.pow_secret(&c, &key.d);
        let ok = back == two;
        wipe_u64(&mut back);
        ok.then_some(key)
    }

    /// RSAES-OAEP-DECRYPT with SHA-256 (RFC 8017 section 7.1.2).
    ///
    /// # Errors
    /// One undifferentiated error for every failure.
    pub fn decrypt_oaep(&self, label: &[u8], ciphertext: &[u8]) -> Result<SecretVec, ()> {
        let k = self.public.modulus.len_bytes();
        if ciphertext.len() != k {
            return Err(());
        }
        let c = self.public.modulus.element(ciphertext).ok_or(())?;
        let mut m = self.public.modulus.pow_secret(&c, &self.d);
        let mut em = limbs_to_be(&m, k);
        wipe_u64(&mut m);
        let out = oaep_decode(label, &mut em);
        wipe(&mut em);
        out.ok_or(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2048-bit key from `openssl genrsa` (test-only), with an `openssl pkeyutl` OAEP-SHA-256
    /// ciphertext under age's label: an oracle independent of this code and of the `rsa` crate.
    const FIXTURE: &str = include_str!("../../tests/vectors/rsa-oaep-sha256-openssl.txt");

    fn field(name: &str) -> Vec<u8> {
        let line = FIXTURE
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name} = ")))
            .unwrap();
        crate::owned::test_util::hex(line)
    }

    #[test]
    fn decrypts_openssl_oaep_sha256_ciphertext() {
        let key = PrivateKey::new(&field("n"), &field("e"), &field("d")).unwrap();
        let plaintext = key
            .decrypt_oaep(&field("label"), &field("ciphertext"))
            .unwrap();
        assert_eq!(plaintext.as_slice(), field("plaintext"));
        // Wrong label, a flipped bit, and a too-large ciphertext all fail.
        assert!(key.decrypt_oaep(b"other", &field("ciphertext")).is_err());
        let mut damaged = field("ciphertext");
        damaged[100] ^= 4;
        assert!(key.decrypt_oaep(&field("label"), &damaged).is_err());
        assert!(key.decrypt_oaep(&field("label"), &[0xff; 256]).is_err());
        assert!(key.decrypt_oaep(&field("label"), &[0; 255]).is_err());
    }

    #[test]
    fn round_trips_and_rejects_bad_keys() {
        let key = PrivateKey::new(&field("n"), &field("e"), &field("d")).unwrap();
        for len in [0, 1, 16, 190] {
            let message: Vec<u8> = (0..len).map(|i: usize| (i * 3).to_le_bytes()[0]).collect();
            let ct = key.public.encrypt_oaep(b"label", &message).unwrap();
            assert_eq!(key.decrypt_oaep(b"label", &ct).unwrap().as_slice(), message);
        }
        assert!(key.public.encrypt_oaep(b"label", &[0; 191]).is_err());
        // Mismatched d (d + 2) fails the load-time round trip.
        let mut d = field("d");
        *d.last_mut().unwrap() ^= 2;
        assert!(PrivateKey::new(&field("n"), &field("e"), &d).is_none());
        // Even modulus, short modulus, even exponent.
        let mut n = field("n");
        *n.last_mut().unwrap() ^= 1;
        assert!(Modulus::new(&n).is_none());
        assert!(Modulus::new(&field("n")[1..]).is_none());
        assert!(PublicKey::new(&field("n"), &[1, 0, 0]).is_none());
    }

    #[test]
    fn oaep_decoding_checks_every_rule() {
        let seed = [7_u8; 32];
        let em = oaep_encode(256, b"L", b"message", &seed).unwrap();
        assert_eq!(
            oaep_decode(b"L", &mut em.clone()).unwrap().as_slice(),
            b"message"
        );
        let mut bad = em.clone();
        bad[0] = 1;
        assert!(oaep_decode(b"L", &mut bad).is_none());
        assert!(oaep_decode(b"M", &mut em.clone()).is_none());
        // Every single-byte change in the masked region breaks decoding.
        for i in 1..em.len() {
            let mut bad = em.clone();
            bad[i] ^= 0x80;
            assert!(oaep_decode(b"L", &mut bad).is_none(), "byte {i}");
        }
    }
}
