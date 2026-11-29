//! Arithmetic in GF(2^255 - 19), X25519 (RFC 7748) and the Ed25519-to-X25519 public key map
//! age's `ssh-ed25519` recipients use.
//!
//! Field elements are five 51-bit limbs multiplied through `u128`. No operation on a field element
//! branches on, or indexes memory by, its value: the ladder swaps with a mask, inversion is a
//! fixed addition chain, and the canonical encoding subtracts `p` with a computed carry.

use super::secret::{Secret, barrier_u64, ct_is_zero_u64, wipe_u64};

const MASK51: u64 = (1 << 51) - 1;

/// A field element, limbs little-endian, each kept below 2^52 between operations.
#[derive(Clone, Copy)]
pub struct Fe([u64; 5]);

impl Fe {
    pub const ZERO: Self = Self([0; 5]);
    pub const ONE: Self = Self([1, 0, 0, 0, 0]);

    /// Decode 32 little-endian bytes, ignoring the top bit (RFC 7748 section 5). Values in
    /// `[p, 2^255)` are accepted and behave as their reduction.
    #[must_use]
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        let load = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().expect("8 bytes"));
        Self([
            load(0) & MASK51,
            (load(6) >> 3) & MASK51,
            (load(12) >> 6) & MASK51,
            (load(19) >> 1) & MASK51,
            (load(24) >> 12) & MASK51,
        ])
    }

    /// Carry so every limb is below 2^51 + 2^13 (not necessarily below p).
    const fn weak_reduce(self) -> Self {
        let mut l = self.0;
        let c0 = l[0] >> 51;
        let c1 = l[1] >> 51;
        let c2 = l[2] >> 51;
        let c3 = l[3] >> 51;
        let c4 = l[4] >> 51;
        l[0] &= MASK51;
        l[1] &= MASK51;
        l[2] &= MASK51;
        l[3] &= MASK51;
        l[4] &= MASK51;
        l[0] += c4 * 19;
        l[1] += c0;
        l[2] += c1;
        l[3] += c2;
        l[4] += c3;
        Self(l)
    }

    /// The canonical (fully reduced) 32-byte encoding.
    #[must_use]
    pub fn to_bytes(self) -> [u8; 32] {
        let mut l = self.weak_reduce().weak_reduce().0;
        // q = 1 exactly when the value is >= p: adding 19 then carries out of bit 255.
        let mut q = (l[0] + 19) >> 51;
        q = (l[1] + q) >> 51;
        q = (l[2] + q) >> 51;
        q = (l[3] + q) >> 51;
        q = (l[4] + q) >> 51;
        l[0] += 19 * q;
        l[1] += l[0] >> 51;
        l[0] &= MASK51;
        l[2] += l[1] >> 51;
        l[1] &= MASK51;
        l[3] += l[2] >> 51;
        l[2] &= MASK51;
        l[4] += l[3] >> 51;
        l[3] &= MASK51;
        l[4] &= MASK51;

        let mut out = [0_u8; 32];
        let words = [
            l[0] | (l[1] << 51),
            (l[1] >> 13) | (l[2] << 38),
            (l[2] >> 26) | (l[3] << 25),
            (l[3] >> 39) | (l[4] << 12),
        ];
        for (chunk, word) in out.as_chunks_mut::<8>().0.iter_mut().zip(words) {
            *chunk = word.to_le_bytes();
        }
        wipe_u64(&mut l);
        out
    }

    #[must_use]
    pub fn add(&self, rhs: &Self) -> Self {
        let mut l = [0; 5];
        for (i, slot) in l.iter_mut().enumerate() {
            *slot = self.0[i] + rhs.0[i];
        }
        Self(l).weak_reduce()
    }

    #[must_use]
    pub const fn sub(&self, rhs: &Self) -> Self {
        // Add 16p before subtracting so no limb underflows (rhs limbs are below 2^52).
        const P16_0: u64 = 16 * ((1 << 51) - 19);
        const P16_N: u64 = 16 * ((1 << 51) - 1);
        Self([
            (self.0[0] + P16_0) - rhs.0[0],
            (self.0[1] + P16_N) - rhs.0[1],
            (self.0[2] + P16_N) - rhs.0[2],
            (self.0[3] + P16_N) - rhs.0[3],
            (self.0[4] + P16_N) - rhs.0[4],
        ])
        .weak_reduce()
    }

    #[must_use]
    pub const fn neg(&self) -> Self {
        Self::ZERO.sub(self)
    }

    #[must_use]
    #[allow(clippy::cast_possible_truncation)] // limbs are masked to 51 bits before narrowing
    pub fn mul(&self, rhs: &Self) -> Self {
        let a = self.0.map(u128::from);
        let b = rhs.0.map(u128::from);
        let b1 = b[1] * 19;
        let b2 = b[2] * 19;
        let b3 = b[3] * 19;
        let b4 = b[4] * 19;
        let c0 = a[0] * b[0] + a[4] * b1 + a[3] * b2 + a[2] * b3 + a[1] * b4;
        let mut c1 = a[1] * b[0] + a[0] * b[1] + a[4] * b2 + a[3] * b3 + a[2] * b4;
        let mut c2 = a[2] * b[0] + a[1] * b[1] + a[0] * b[2] + a[4] * b3 + a[3] * b4;
        let mut c3 = a[3] * b[0] + a[2] * b[1] + a[1] * b[2] + a[0] * b[3] + a[4] * b4;
        let mut c4 = a[4] * b[0] + a[3] * b[1] + a[2] * b[2] + a[1] * b[3] + a[0] * b[4];
        let mask = u128::from(MASK51);
        c1 += c0 >> 51;
        c2 += c1 >> 51;
        c3 += c2 >> 51;
        c4 += c3 >> 51;
        let mut l0 = (c0 & mask) + (c4 >> 51) * 19;
        let l1 = (c1 & mask) + (l0 >> 51);
        l0 &= mask;
        Self([
            l0 as u64,
            l1 as u64,
            (c2 & mask) as u64,
            (c3 & mask) as u64,
            (c4 & mask) as u64,
        ])
    }

    #[must_use]
    pub fn square(&self) -> Self {
        self.mul(self)
    }

    fn square_n(&self, n: u32) -> Self {
        let mut out = *self;
        for _ in 0..n {
            out = out.square();
        }
        out
    }

    #[must_use]
    pub fn mul_small(&self, k: u32) -> Self {
        self.mul(&Self([u64::from(k), 0, 0, 0, 0]))
    }

    /// Returns `(z^(2^250 - 1), z^11)`, the shared prefix of inversion and square roots.
    // Names follow the addition chain of curve25519-donna / ref10 (`z_<hi>_<lo>`).
    #[allow(clippy::similar_names)]
    fn pow22501(&self) -> (Self, Self) {
        let z2 = self.square();
        let z8 = z2.square_n(2);
        let z9 = self.mul(&z8);
        let z11 = z2.mul(&z9);
        let z22 = z11.square();
        let z_5_0 = z9.mul(&z22);
        let z_10_0 = z_5_0.square_n(5).mul(&z_5_0);
        let z_20_0 = z_10_0.square_n(10).mul(&z_10_0);
        let z_40_0 = z_20_0.square_n(20).mul(&z_20_0);
        let z_50_0 = z_40_0.square_n(10).mul(&z_10_0);
        let z_100_0 = z_50_0.square_n(50).mul(&z_50_0);
        let z_200_0 = z_100_0.square_n(100).mul(&z_100_0);
        let z_250_0 = z_200_0.square_n(50).mul(&z_50_0);
        (z_250_0, z11)
    }

    /// `z^(p-2)`, which is `1/z` for nonzero z and 0 for zero.
    #[must_use]
    pub fn invert(&self) -> Self {
        let (z_250_0, z11) = self.pow22501();
        z_250_0.square_n(5).mul(&z11)
    }

    /// `z^((p-5)/8)`.
    fn pow_p58(&self) -> Self {
        let (z_250_0, _) = self.pow22501();
        z_250_0.square_n(2).mul(self)
    }

    /// `u64::MAX` if the canonical encodings are equal, else 0.
    #[must_use]
    pub fn ct_eq(&self, rhs: &Self) -> u64 {
        let a = self.to_bytes();
        let b = rhs.to_bytes();
        let mut diff = 0_u64;
        for (x, y) in a.iter().zip(b) {
            diff |= u64::from(x ^ y);
        }
        ct_is_zero_u64(diff)
    }

    /// Swap `a` and `b` when `mask` is all ones; leave them when it is zero.
    fn cswap(a: &mut Self, b: &mut Self, mask: u64) {
        for i in 0..5 {
            let t = mask & (a.0[i] ^ b.0[i]);
            a.0[i] ^= t;
            b.0[i] ^= t;
        }
    }

    fn wipe(&mut self) {
        wipe_u64(&mut self.0);
    }
}

/// Clamp a scalar as RFC 7748 section 5 specifies.
const fn clamp(scalar: &[u8; 32]) -> Secret<32> {
    let mut k = Secret(*scalar);
    k.0[0] &= 0xf8;
    k.0[31] &= 0x7f;
    k.0[31] |= 0x40;
    k
}

/// The X25519 function: clamped `scalar` times the point with u-coordinate `u`.
// Names follow the ladder in RFC 7748 section 5.
#[allow(clippy::many_single_char_names)]
#[must_use]
pub fn x25519(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let k = clamp(scalar);
    let x1 = Fe::from_bytes(u);
    let mut x2 = Fe::ONE;
    let mut z2 = Fe::ZERO;
    let mut x3 = x1;
    let mut z3 = Fe::ONE;
    let mut swap = 0_u64;
    for t in (0..255).rev() {
        let bit = u64::from((k.0[t / 8] >> (t % 8)) & 1);
        let mask = barrier_u64((swap ^ bit).wrapping_neg());
        Fe::cswap(&mut x2, &mut x3, mask);
        Fe::cswap(&mut z2, &mut z3, mask);
        swap = bit;

        let a = x2.add(&z2);
        let aa = a.square();
        let b = x2.sub(&z2);
        let bb = b.square();
        let e = aa.sub(&bb);
        let c = x3.add(&z3);
        let d = x3.sub(&z3);
        let da = d.mul(&a);
        let cb = c.mul(&b);
        x3 = da.add(&cb).square();
        z3 = x1.mul(&da.sub(&cb).square());
        x2 = aa.mul(&bb);
        z2 = e.mul(&aa.add(&e.mul_small(121_665)));
    }
    let mask = barrier_u64(swap.wrapping_neg());
    Fe::cswap(&mut x2, &mut x3, mask);
    Fe::cswap(&mut z2, &mut z3, mask);
    let out = x2.mul(&z2.invert()).to_bytes();
    x2.wipe();
    z2.wipe();
    x3.wipe();
    z3.wipe();
    out
}

pub const BASEPOINT: [u8; 32] = {
    let mut b = [0_u8; 32];
    b[0] = 9;
    b
};

/// Edwards `d = -121665/121666` in canonical little-endian form.
const EDWARDS_D: [u8; 32] = [
    0xa3, 0x78, 0x59, 0x13, 0xca, 0x4d, 0xeb, 0x75, 0xab, 0xd8, 0x41, 0x41, 0x4d, 0x0a, 0x70, 0x00,
    0x98, 0xe8, 0x79, 0x77, 0x79, 0x40, 0xc7, 0x8c, 0x73, 0xfe, 0x6f, 0x2b, 0xee, 0x6c, 0x03, 0x52,
];

/// Map a compressed Ed25519 public key to the X25519 u-coordinate `(1 + y) / (1 - y)`.
///
/// Returns `None` when the encoding is not a point on the curve (the same rule as
/// `curve25519-dalek`'s decompression: `y` is read modulo p ignoring the sign bit, and must have
/// some `x` with `-x^2 + y^2 = 1 + d x^2 y^2`). Public keys are public, but the check is still
/// branch-free until its final answer.
#[must_use]
pub fn ed25519_public_to_x25519(compressed: &[u8; 32]) -> Option<[u8; 32]> {
    let y = Fe::from_bytes(compressed);
    let yy = y.square();
    let u = yy.sub(&Fe::ONE);
    let v = yy.mul(&Fe::from_bytes(&EDWARDS_D)).add(&Fe::ONE);
    // x = u v^3 (u v^7)^((p-5)/8); the point exists iff v x^2 = +-u.
    let v3 = v.square().mul(&v);
    let v7 = v3.square().mul(&v);
    let x = u.mul(&v3).mul(&u.mul(&v7).pow_p58());
    let check = v.mul(&x.square());
    let valid = check.ct_eq(&u) | check.ct_eq(&u.neg());
    if valid == 0 {
        return None;
    }
    let one_plus_y = Fe::ONE.add(&y);
    let one_minus_y = Fe::ONE.sub(&y);
    Some(one_plus_y.mul(&one_minus_y.invert()).to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owned::test_util::hex;

    fn arr(s: &str) -> [u8; 32] {
        hex(s).try_into().unwrap()
    }

    /// RFC 7748 section 5.2, the two single-call vectors.
    #[test]
    fn rfc_7748_section_5_2() {
        assert_eq!(
            x25519(
                &arr("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4"),
                &arr("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c"),
            ),
            arr("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552")
        );
        // This u-coordinate has its top bit set, which must be ignored.
        assert_eq!(
            x25519(
                &arr("4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d"),
                &arr("e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493"),
            ),
            arr("95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957")
        );
    }

    /// RFC 7748 section 5.2, iterated: 1 and 1,000 iterations (the 1,000,000 case runs under
    /// `--ignored`).
    #[test]
    fn rfc_7748_iterated() {
        let (k, _) = iterate(1);
        assert_eq!(
            k,
            arr("422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079")
        );
        let (k, _) = iterate(1000);
        assert_eq!(
            k,
            arr("684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51")
        );
    }

    #[test]
    #[ignore = "one million X25519 calls; run with --ignored"]
    fn rfc_7748_iterated_million() {
        let (k, _) = iterate(1_000_000);
        assert_eq!(
            k,
            arr("7c3911e0ab2586fd864497297e575e6f3bc601c0883c30df5f4dd2d24f665424")
        );
    }

    fn iterate(n: usize) -> ([u8; 32], [u8; 32]) {
        let mut k = BASEPOINT;
        let mut u = BASEPOINT;
        for _ in 0..n {
            let next = x25519(&k, &u);
            u = k;
            k = next;
        }
        (k, u)
    }

    /// RFC 7748 section 6.1 Diffie-Hellman.
    #[test]
    fn rfc_7748_section_6_1() {
        let a = arr("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let b = arr("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        let ka = x25519(&a, &BASEPOINT);
        let kb = x25519(&b, &BASEPOINT);
        assert_eq!(
            ka,
            arr("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
        );
        assert_eq!(
            kb,
            arr("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
        );
        let k = arr("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        assert_eq!(x25519(&a, &kb), k);
        assert_eq!(x25519(&b, &ka), k);
    }

    /// Low-order inputs give the all-zero output (RFC 7748 section 6.1 / 7), which callers reject.
    #[test]
    fn low_order_points_give_zero() {
        let scalar = [0x42; 32];
        for u in [
            arr("0000000000000000000000000000000000000000000000000000000000000000"),
            arr("0100000000000000000000000000000000000000000000000000000000000000"),
            arr("e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800"),
            arr("5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157"),
            arr("ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
        ] {
            assert_eq!(x25519(&scalar, &u), [0; 32]);
        }
    }

    #[test]
    fn field_encoding_is_canonical() {
        // p encodes as zero; p + 1 as one; 2^255 - 1 (top bit ignored: 2^255-1 mod 2^255) as 18.
        let p = arr("edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f");
        assert_eq!(Fe::from_bytes(&p).to_bytes(), [0; 32]);
        let p1 = arr("eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f");
        assert_eq!(Fe::from_bytes(&p1).to_bytes()[0], 1);
        let all = [0xff; 32];
        let mut eighteen = [0_u8; 32];
        eighteen[0] = 18;
        assert_eq!(Fe::from_bytes(&all).to_bytes(), eighteen);
        let x = Fe::from_bytes(&arr(
            "0900000000000000000000000000000000000000000000000000000000000000",
        ));
        assert_eq!(x.mul(&x.invert()).to_bytes(), Fe::ONE.to_bytes());
        assert_eq!(Fe::ZERO.invert().to_bytes(), [0; 32]);
    }

    /// RFC 8032 section 7.1 test 1's public key maps to the X25519 public key derived from the
    /// same seed (`SHA-512(seed)[..32]` as an X25519 scalar), tying the map to an independent
    /// standard.
    #[test]
    fn ed25519_map_matches_seed_derivation() {
        let seed = arr("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
        let ed_public = arr("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
        let hashed = crate::owned::sha2::sha512(&seed);
        let scalar: [u8; 32] = hashed[..32].try_into().unwrap();
        assert_eq!(
            ed25519_public_to_x25519(&ed_public).unwrap(),
            x25519(&scalar, &BASEPOINT)
        );
        // y = 2 has no x on the curve.
        let mut bad = [0_u8; 32];
        bad[0] = 2;
        assert!(ed25519_public_to_x25519(&bad).is_none());
    }
}
