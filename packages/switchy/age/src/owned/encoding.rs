//! Base64 (RFC 4648, standard alphabet) and Bech32 (BIP 173 without its 90-character limit, as
//! age uses it).
//!
//! Both codecs touch secret material (OpenSSH private keys, `AGE-SECRET-KEY-1...` strings), so
//! characters are mapped with mask arithmetic rather than lookup tables or branches on the
//! character, and validity is accumulated into a mask that is only branched on once, at the end.
//! Lengths and positions are treated as public.

use super::secret::SecretVec;

/// `0xff` when `a >= b` (both in 0..=255), else 0.
fn ge(a: u8, b: u8) -> u8 {
    let diff = i32::from(b) - 1 - i32::from(a);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a 0/-1 mask, narrowed
    {
        (diff >> 8) as u8
    }
}

fn le(a: u8, b: u8) -> u8 {
    ge(b, a)
}

fn eq(a: u8, b: u8) -> u8 {
    ge(a, b) & le(a, b)
}

fn lt(a: u8, b: u8) -> u8 {
    !ge(a, b)
}

/// The 6-bit value of a base64 character, or `0xff` if it is not in the alphabet.
fn b64_value(c: u8) -> u8 {
    let x = (ge(c, b'A') & le(c, b'Z') & c.wrapping_sub(b'A'))
        | (ge(c, b'a') & le(c, b'z') & c.wrapping_sub(b'a' - 26))
        | (ge(c, b'0') & le(c, b'9') & c.wrapping_add(52 - b'0'))
        | (eq(c, b'+') & 0x3e)
        | (eq(c, b'/') & 0x3f);
    // x is 0 both for 'A' and for invalid characters; distinguish them.
    x | (eq(x, 0) & !eq(c, b'A'))
}

fn b64_char(x: u8) -> u8 {
    (lt(x, 26) & x.wrapping_add(b'A'))
        | (ge(x, 26) & lt(x, 52) & x.wrapping_add(b'a' - 26))
        | (ge(x, 52) & lt(x, 62) & x.wrapping_sub(52 - b'0'))
        | (eq(x, 62) & b'+')
        | (eq(x, 63) & b'/')
}

/// Encode without padding.
#[must_use]
pub fn base64_encode_no_pad(data: &[u8]) -> String {
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        #[allow(clippy::cast_possible_truncation)] // 6-bit fields
        let chars = [
            b64_char((n >> 18) as u8 & 63),
            b64_char((n >> 12) as u8 & 63),
            b64_char((n >> 6) as u8 & 63),
            b64_char(n as u8 & 63),
        ];
        out.extend_from_slice(&chars[..=chunk.len()]);
    }
    String::from_utf8(out).expect("base64 alphabet is ASCII")
}

/// Encode with `=` padding.
#[cfg(test)]
#[must_use]
pub fn base64_encode_padded(data: &[u8]) -> String {
    let mut out = base64_encode_no_pad(data);
    while !out.len().is_multiple_of(4) {
        out.push('=');
    }
    out
}

/// Decode unpadded, canonical base64 into a buffer that is wiped on drop. Rejects `=`, any
/// character outside the alphabet, a length of 1 mod 4, and nonzero unused trailing bits (so
/// every byte string has exactly one accepted encoding).
#[must_use]
pub fn base64_decode_no_pad(input: &[u8]) -> Option<SecretVec> {
    if input.len() % 4 == 1 {
        return None;
    }
    let mut out = SecretVec::with_capacity(input.len() * 3 / 4);
    let mut invalid = 0_u8;
    for chunk in input.chunks(4) {
        let mut n = 0_u32;
        for (i, &c) in chunk.iter().enumerate() {
            let v = b64_value(c);
            invalid |= eq(v, 0xff);
            n |= u32::from(v & 63) << (18 - 6 * i);
        }
        let bytes = n.to_be_bytes();
        let produced = chunk.len() - 1;
        // Bits beyond the produced bytes must be zero.
        let leftover = match produced {
            1 => n & 0xffff,
            2 => n & 0xff,
            _ => 0,
        };
        #[allow(clippy::cast_possible_truncation)] // leftover is at most 16 bits; fold to 8
        {
            invalid |= !eq(((leftover | (leftover >> 8)) & 0xff) as u8, 0);
        }
        out.extend_from_slice(&bytes[1..=produced]);
    }
    if invalid == 0 { Some(out) } else { None }
}

/// Decode padded base64 (padding optional), with the same canonical rules as
/// [`base64_decode_no_pad`]. At most two trailing `=` are accepted and only where they belong.
#[must_use]
pub fn base64_decode_padded(input: &[u8]) -> Option<SecretVec> {
    let trimmed_len = input.iter().rev().take_while(|&&c| c == b'=').count();
    if trimmed_len > 2 {
        return None;
    }
    let body = &input[..input.len() - trimmed_len];
    if trimmed_len > 0 && (!input.len().is_multiple_of(4) || (body.len() % 4) + trimmed_len != 4) {
        return None;
    }
    base64_decode_no_pad(body)
}

const BECH32_CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const BECH32_GEN: [u32; 5] = [
    0x3b6a_57b2,
    0x2650_8e6d,
    0x1ea1_19fa,
    0x3d42_33dd,
    0x2a14_62b3,
];

fn polymod_step(chk: u32, value: u8) -> u32 {
    let top = chk >> 25;
    let mut chk = ((chk & 0x01ff_ffff) << 5) ^ u32::from(value);
    for (i, generator) in BECH32_GEN.iter().enumerate() {
        chk ^= generator & 0_u32.wrapping_sub((top >> i) & 1);
    }
    chk
}

fn hrp_polymod(hrp: &[u8]) -> u32 {
    let mut chk = 1;
    for &c in hrp {
        chk = polymod_step(chk, c >> 5);
    }
    chk = polymod_step(chk, 0);
    for &c in hrp {
        chk = polymod_step(chk, c & 31);
    }
    chk
}

fn bech32_char(value: u8) -> u8 {
    let mut out = 0;
    for (i, &c) in BECH32_CHARSET.iter().enumerate() {
        #[allow(clippy::cast_possible_truncation)] // i < 32
        {
            out |= eq(value, i as u8) & c;
        }
    }
    out
}

/// Encode `data` under `hrp` (given in lowercase); `upper` selects the all-uppercase form.
#[must_use]
pub fn bech32_encode(hrp: &str, data: &[u8], upper: bool) -> SecretVec {
    let hrp = hrp.as_bytes();
    let data_chars = (data.len() * 8).div_ceil(5);
    let mut values = SecretVec::with_capacity(data_chars + 6);
    let mut acc = 0_u32;
    let mut bits = 0;
    for &byte in data {
        acc = (acc << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            #[allow(clippy::cast_possible_truncation)] // 5-bit groups
            values.extend_from_slice(&[((acc >> bits) & 31) as u8]);
        }
    }
    if bits > 0 {
        #[allow(clippy::cast_possible_truncation)]
        values.extend_from_slice(&[((acc << (5 - bits)) & 31) as u8]);
    }
    let mut chk = hrp_polymod(hrp);
    for &v in values.as_slice() {
        chk = polymod_step(chk, v);
    }
    for _ in 0..6 {
        chk = polymod_step(chk, 0);
    }
    chk ^= 1;
    for i in 0..6 {
        #[allow(clippy::cast_possible_truncation)]
        values.extend_from_slice(&[((chk >> (5 * (5 - i))) & 31) as u8]);
    }

    let mut out = SecretVec::with_capacity(hrp.len() + 1 + values.len());
    let case = if upper { 0xdf } else { 0xff };
    for &c in hrp {
        // Lowercase letters map to uppercase by clearing bit 5; digits and '-' keep it.
        let letter = ge(c, b'a') & le(c, b'z');
        out.extend_from_slice(&[c & (case | !letter)]);
    }
    out.extend_from_slice(b"1");
    for &v in values.as_slice() {
        let c = bech32_char(v);
        let letter = ge(c, b'a') & le(c, b'z');
        out.extend_from_slice(&[c & (case | !letter)]);
    }
    out
}

/// Decode a Bech32 string whose human-readable part must equal `expected_hrp` (lowercase,
/// compared case-insensitively). Mixed case, bad characters, bad checksums, and nonzero or
/// over-long padding are rejected.
#[must_use]
pub fn bech32_decode(input: &[u8], expected_hrp: &str) -> Option<SecretVec> {
    let separator = input.iter().rposition(|&c| c == b'1')?;
    let (hrp, rest) = input.split_at(separator);
    let data = &rest[1..];
    if hrp.is_empty() || data.len() < 6 {
        return None;
    }
    let mut invalid = 0_u8;
    let mut has_upper = 0_u8;
    let mut has_lower = 0_u8;
    let mut hrp_lower = Vec::with_capacity(hrp.len());
    for &c in hrp {
        invalid |= lt(c, 33) | ge(c, 127);
        let upper = ge(c, b'A') & le(c, b'Z');
        has_upper |= upper;
        has_lower |= ge(c, b'a') & le(c, b'z');
        hrp_lower.push(c | (upper & 0x20));
    }
    if hrp_lower != expected_hrp.as_bytes() {
        return None;
    }

    let mut values = SecretVec::with_capacity(data.len());
    for &c in data {
        let upper = ge(c, b'A') & le(c, b'Z');
        has_upper |= upper;
        has_lower |= ge(c, b'a') & le(c, b'z');
        let lower = c | (upper & 0x20);
        let mut value = 0_u8;
        let mut found = 0_u8;
        for (i, &charset) in BECH32_CHARSET.iter().enumerate() {
            let hit = eq(lower, charset);
            #[allow(clippy::cast_possible_truncation)] // i < 32
            {
                value |= hit & (i as u8);
            }
            found |= hit;
        }
        invalid |= !found;
        values.extend_from_slice(&[value]);
    }
    invalid |= has_upper & has_lower;

    let mut chk = hrp_polymod(&hrp_lower);
    for &v in values.as_slice() {
        chk = polymod_step(chk, v);
    }
    #[allow(clippy::cast_possible_truncation)] // fold the 30-bit residue difference to a mask
    {
        let diff = chk ^ 1;
        invalid |= !eq(
            ((diff | (diff >> 8) | (diff >> 16) | (diff >> 24)) & 0xff) as u8,
            0,
        );
    }

    let payload = &values.as_slice()[..values.len() - 6];
    let total_bits = payload.len() * 5;
    let mut out = SecretVec::with_capacity(total_bits / 8);
    let mut acc = 0_u32;
    let mut bits = 0;
    for &v in payload {
        acc = ((acc << 5) | u32::from(v)) & 0xfff;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            #[allow(clippy::cast_possible_truncation)]
            out.extend_from_slice(&[((acc >> bits) & 0xff) as u8]);
        }
    }
    // Padding must be fewer than 5 bits and all zero (BIP 173 / age's Go implementation).
    if bits >= 5 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    {
        invalid |= !eq((acc & ((1 << bits) - 1)) as u8, 0);
    }
    if invalid == 0 { Some(out) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 4648 section 10.
    #[test]
    fn rfc_4648_section_10() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode_padded(plain.as_bytes()), encoded);
            assert_eq!(
                base64_decode_padded(encoded.as_bytes()).unwrap().as_slice(),
                plain.as_bytes()
            );
            let unpadded = encoded.trim_end_matches('=');
            assert_eq!(base64_encode_no_pad(plain.as_bytes()), unpadded);
            assert_eq!(
                base64_decode_no_pad(unpadded.as_bytes())
                    .unwrap()
                    .as_slice(),
                plain.as_bytes()
            );
        }
    }

    #[test]
    fn base64_alphabet_round_trips_and_rejects_everything_else() {
        let all: Vec<u8> = (0..=255).collect();
        let encoded = base64_encode_no_pad(&all);
        assert_eq!(
            base64_decode_no_pad(encoded.as_bytes()).unwrap().as_slice(),
            &all[..]
        );
        for c in 0..=255_u8 {
            let expected = c.is_ascii_alphanumeric() || c == b'+' || c == b'/';
            assert_eq!(b64_value(c) != 0xff, expected, "{c}");
        }
        // Non-canonical trailing bits, padding where none is allowed, bad lengths.
        assert!(base64_decode_no_pad(b"Zh").is_none());
        assert!(base64_decode_no_pad(b"Zm9=").is_none());
        assert!(base64_decode_no_pad(b"Z").is_none());
        assert!(base64_decode_no_pad(b"Zm9vY").is_none());
        assert!(base64_decode_padded(b"Zg=").is_none());
        assert!(base64_decode_padded(b"Zg===").is_none());
        assert!(base64_decode_padded(b"Zm9v=").is_none());
        assert!(base64_decode_padded(b"Zm8==").is_none());
    }

    /// BIP 173 valid and invalid Bech32 strings (those applicable without a length limit).
    #[test]
    fn bip_173_vectors() {
        assert!(bech32_decode(b"A12UEL5L", "a").is_some());
        assert!(bech32_decode(b"a12uel5l", "a").is_some());
        assert!(
            bech32_decode(
                b"an83characterlonghumanreadablepartthatcontainsthenumber1andtheexcludedcharactersbio1tt5tgs",
                "an83characterlonghumanreadablepartthatcontainsthenumber1andtheexcludedcharactersbio"
            )
            .is_some()
        );
        assert!(
            bech32_decode(
                b"split1checkupstagehandshakeupstreamerranterredcaperred2y9e3w",
                "split"
            )
            .is_some()
        );
        // Invalid: no separator, empty HRP, bad checksum, mixed case, invalid data characters.
        assert!(bech32_decode(b"pzry9x0s0muk", "pzry9x0s0muk").is_none());
        assert!(bech32_decode(b"1pzry9x0s0muk", "").is_none());
        assert!(bech32_decode(b"x1b4n0q5v", "x").is_none());
        assert!(bech32_decode(b"li1dgmt3", "li").is_none());
        assert!(bech32_decode(b"A1G7SGD8", "a").is_none());
        assert!(bech32_decode(b"10a06t8", "").is_none());
        assert!(bech32_decode(b"A12uEL5L", "a").is_none());
    }

    #[test]
    fn bech32_round_trip_and_padding() {
        for len in [0, 1, 5, 16, 32, 33] {
            let data: Vec<u8> = (0..len)
                .map(|i: usize| (i * 37 + 1).to_le_bytes()[0])
                .collect();
            for upper in [false, true] {
                let encoded = bech32_encode("age", &data, upper);
                let s = std::str::from_utf8(encoded.as_slice()).unwrap();
                assert_eq!(s.chars().any(|c| c.is_ascii_uppercase()), upper);
                assert_eq!(s.chars().any(|c| c.is_ascii_lowercase()), !upper);
                assert_eq!(
                    bech32_decode(encoded.as_slice(), "age").unwrap().as_slice(),
                    &data[..]
                );
            }
        }
        assert!(bech32_decode(bech32_encode("age", &[1], false).as_slice(), "agf").is_none());
    }
}
