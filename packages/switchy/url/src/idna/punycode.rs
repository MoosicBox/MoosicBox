//! Punycode (RFC 3492).

const BASE: u32 = 36;
const T_MIN: u32 = 1;
const T_MAX: u32 = 26;
const SKEW: u32 = 38;
const DAMP: u32 = 700;
const INITIAL_BIAS: u32 = 72;
const INITIAL_N: u32 = 0x80;

const fn adapt(mut delta: u32, num_points: u32, first_time: bool) -> u32 {
    delta /= if first_time { DAMP } else { 2 };
    delta += delta / num_points;
    let mut k = 0;
    while delta > ((BASE - T_MIN) * T_MAX) / 2 {
        delta /= BASE - T_MIN;
        k += BASE;
    }
    k + (((BASE - T_MIN + 1) * delta) / (delta + SKEW))
}

const fn digit_value(b: u8) -> Option<u32> {
    match b {
        b'a'..=b'z' => Some((b - b'a') as u32),
        b'A'..=b'Z' => Some((b - b'A') as u32),
        b'0'..=b'9' => Some((b - b'0') as u32 + 26),
        _ => None,
    }
}

const fn digit(d: u32) -> char {
    // `d < 36` always holds at the call sites.
    #[allow(clippy::cast_possible_truncation)]
    let d = d as u8;
    if d < 26 {
        (b'a' + d) as char
    } else {
        (b'0' + d - 26) as char
    }
}

const fn threshold(k: u32, bias: u32) -> u32 {
    if k <= bias {
        T_MIN
    } else if k >= bias + T_MAX {
        T_MAX
    } else {
        k - bias
    }
}

/// Decodes a Punycode label (without the `xn--` prefix) into `out`. Returns `false` on
/// malformed input or overflow.
#[allow(clippy::many_single_char_names)] // RFC 3492 names
pub fn decode(input: &str, out: &mut Vec<char>) -> bool {
    out.clear();
    let bytes = input.as_bytes();
    let (basic, rest) = bytes
        .iter()
        .rposition(|&b| b == b'-')
        .map_or((&bytes[..0], bytes), |i| (&bytes[..i], &bytes[i + 1..]));
    for &b in basic {
        if !b.is_ascii() {
            return false;
        }
        out.push(b as char);
    }
    let mut n = INITIAL_N;
    let mut i: u32 = 0;
    let mut bias = INITIAL_BIAS;
    let mut pos = 0;
    while pos < rest.len() {
        let old_i = i;
        let mut w: u32 = 1;
        let mut k = BASE;
        loop {
            let Some(&b) = rest.get(pos) else {
                return false;
            };
            pos += 1;
            let Some(d) = digit_value(b) else {
                return false;
            };
            let Some(next) = d.checked_mul(w).and_then(|dw| i.checked_add(dw)) else {
                return false;
            };
            i = next;
            let t = threshold(k, bias);
            if d < t {
                break;
            }
            let Some(next_w) = w.checked_mul(BASE - t) else {
                return false;
            };
            w = next_w;
            k += BASE;
        }
        #[allow(clippy::cast_possible_truncation)]
        let len = out.len() as u32 + 1;
        bias = adapt(i - old_i, len, old_i == 0);
        let Some(next_n) = n.checked_add(i / len) else {
            return false;
        };
        n = next_n;
        i %= len;
        let Some(c) = char::from_u32(n) else {
            return false;
        };
        if c.is_ascii() {
            // Basic code points must be in the basic part.
            return false;
        }
        out.insert(i as usize, c);
        i += 1;
    }
    true
}

/// Encodes `input` as Punycode (without the `xn--` prefix), appending to `out`. Returns
/// `false` on overflow.
#[allow(clippy::many_single_char_names)] // RFC 3492 names
pub fn encode(input: &[char], out: &mut String) -> bool {
    let mut basic: u32 = 0;
    for &c in input {
        if c.is_ascii() {
            out.push(c);
            basic += 1;
        }
    }
    let b = basic;
    if b > 0 {
        out.push('-');
    }
    #[allow(clippy::cast_possible_truncation)]
    let total = input.len() as u32;
    let mut n = INITIAL_N;
    let mut delta: u32 = 0;
    let mut bias = INITIAL_BIAS;
    let mut h = b;
    while h < total {
        let m = input
            .iter()
            .map(|&c| c as u32)
            .filter(|&c| c >= n)
            .min()
            .unwrap_or(n);
        let Some(next) = (m - n)
            .checked_mul(h + 1)
            .and_then(|x| delta.checked_add(x))
        else {
            return false;
        };
        delta = next;
        n = m;
        for &c in input {
            let c = c as u32;
            if c < n {
                let Some(next) = delta.checked_add(1) else {
                    return false;
                };
                delta = next;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = threshold(k, bias);
                    if q < t {
                        break;
                    }
                    out.push(digit(t + (q - t) % (BASE - t)));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                out.push(digit(q));
                bias = adapt(delta, h + 1, h == b);
                delta = 0;
                h += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut s = String::new();
        let input: Vec<char> = "b\u{fc}cher".chars().collect();
        assert!(encode(&input, &mut s));
        assert_eq!(s, "bcher-kva");
        let mut back = Vec::new();
        assert!(decode(&s, &mut back));
        assert_eq!(back, input);
        let mut s = String::new();
        let input: Vec<char> =
            "\u{4ed6}\u{4eec}\u{4e3a}\u{4ec0}\u{4e48}\u{4e0d}\u{8bf4}\u{4e2d}\u{6587}"
                .chars()
                .collect();
        assert!(encode(&input, &mut s));
        assert_eq!(s, "ihqwcrb4cv8a8dqg056pqjye");
    }
}
