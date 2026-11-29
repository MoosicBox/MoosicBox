//! HMAC-SHA-256 (RFC 2104, FIPS 198-1) and HKDF-SHA-256 (RFC 5869).

use super::secret::{Secret, wipe};
use super::sha2::Sha256;

/// Incremental HMAC-SHA-256.
pub struct HmacSha256 {
    inner: Sha256,
    outer: Sha256,
}

impl HmacSha256 {
    #[must_use]
    pub fn new(key: &[u8]) -> Self {
        let mut block = Secret::<64>::zero();
        if key.len() > Sha256::BLOCK_LEN {
            block.0[..32].copy_from_slice(&Sha256::digest(key));
        } else {
            block.0[..key.len()].copy_from_slice(key);
        }
        let mut pad = Secret::<64>::zero();
        for (p, k) in pad.0.iter_mut().zip(block.0) {
            *p = k ^ 0x36;
        }
        let mut inner = Sha256::new();
        inner.update(&pad.0);
        for (p, k) in pad.0.iter_mut().zip(block.0) {
            *p = k ^ 0x5c;
        }
        let mut outer = Sha256::new();
        outer.update(&pad.0);
        Self { inner, outer }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    #[must_use]
    pub fn finalize(self) -> [u8; 32] {
        let Self { inner, mut outer } = self;
        let mut inner_hash = inner.finalize();
        outer.update(&inner_hash);
        wipe(&mut inner_hash);
        outer.finalize()
    }

    #[must_use]
    pub fn mac(key: &[u8], data: &[u8]) -> [u8; 32] {
        let mut mac = Self::new(key);
        mac.update(data);
        mac.finalize()
    }
}

/// HKDF-Extract then HKDF-Expand into `out` (`out.len() <= 255 * 32`).
///
/// # Panics
/// Panics if `out` is longer than HKDF-SHA-256 allows (a logic error in every caller).
pub fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) {
    assert!(out.len() <= 255 * 32, "HKDF output too long");
    // RFC 5869 2.2: an absent salt is HashLen zeros, which HMAC pads identically to empty.
    let prk = Secret(HmacSha256::mac(salt, ikm));
    let mut previous = Secret::<32>::zero();
    let mut previous_len = 0;
    for (index, chunk) in out.chunks_mut(32).enumerate() {
        let mut mac = HmacSha256::new(&prk.0);
        mac.update(&previous.0[..previous_len]);
        mac.update(info);
        #[allow(clippy::cast_possible_truncation)] // at most 255 blocks, asserted above
        mac.update(&[(index + 1) as u8]);
        previous.0 = mac.finalize();
        previous_len = 32;
        chunk.copy_from_slice(&previous.0[..chunk.len()]);
    }
}

/// age's `HKDF[salt, label](ikm, 32)`.
#[must_use]
pub fn hkdf32(salt: &[u8], label: &[u8], ikm: &[u8]) -> Secret<32> {
    let mut out = Secret::<32>::zero();
    hkdf_sha256(salt, ikm, label, &mut out.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owned::test_util::hex;

    /// RFC 4231 section 4 test cases 1-4, 6 and 7 (case 5 truncates the output).
    #[test]
    fn rfc_4231_hmac_sha256() {
        let cases: [(Vec<u8>, Vec<u8>, &str); 6] = [
            (
                vec![0x0b; 20],
                b"Hi There".to_vec(),
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            ),
            (
                b"Jefe".to_vec(),
                b"what do ya want for nothing?".to_vec(),
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            ),
            (
                vec![0xaa; 20],
                vec![0xdd; 50],
                "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
            ),
            (
                hex("0102030405060708090a0b0c0d0e0f10111213141516171819"),
                vec![0xcd; 50],
                "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
            ),
            (
                vec![0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First".to_vec(),
                "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
            ),
            (
                vec![0xaa; 131],
                b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.".to_vec(),
                "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
            ),
        ];
        for (key, data, expected) in cases {
            assert_eq!(HmacSha256::mac(&key, &data).to_vec(), hex(expected));
        }
        // Case 5: truncated to 128 bits.
        let full = HmacSha256::mac(&[0x0c; 20], b"Test With Truncation");
        assert_eq!(full[..16].to_vec(), hex("a3b6167473100ee06e0c796c2955552b"));
    }

    /// RFC 5869 appendix A, test cases 1-3 (SHA-256).
    #[test]
    fn rfc_5869_hkdf_sha256() {
        let mut okm = [0_u8; 42];
        hkdf_sha256(
            &hex("000102030405060708090a0b0c"),
            &[0x0b; 22],
            &hex("f0f1f2f3f4f5f6f7f8f9"),
            &mut okm,
        );
        assert_eq!(
            okm.to_vec(),
            hex(
                "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
            )
        );

        let ikm: Vec<u8> = (0x00..=0x4f).collect();
        let salt: Vec<u8> = (0x60..=0xaf).collect();
        let info: Vec<u8> = (0xb0..=0xff).collect();
        let mut okm = [0_u8; 82];
        hkdf_sha256(&salt, &ikm, &info, &mut okm);
        assert_eq!(
            okm.to_vec(),
            hex(
                "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c\
                 59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71\
                 cc30c58179ec3e87c14c01d5c1f3434f1d87"
            )
        );

        let mut okm = [0_u8; 42];
        hkdf_sha256(&[], &[0x0b; 22], &[], &mut okm);
        assert_eq!(
            okm.to_vec(),
            hex(
                "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"
            )
        );
    }
}
