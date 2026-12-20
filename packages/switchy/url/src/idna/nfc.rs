//! Unicode Normalization Form C (UAX #15), as UTS #46 needs it.

use super::tables::{CCC, COMPOSITIONS, DECOMPOSITION_DATA, DECOMPOSITIONS};

const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;

/// The canonical combining class of `c`.
#[allow(clippy::option_if_let_else)]
pub fn combining_class(c: char) -> u8 {
    let cp = c as u32;
    if cp < 0x300 {
        return 0;
    }
    match CCC.binary_search_by(|&(first, last, _)| {
        if last < cp {
            std::cmp::Ordering::Less
        } else if first > cp {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    }) {
        Ok(i) => CCC[i].2,
        Err(_) => 0,
    }
}

#[allow(clippy::many_single_char_names)] // UAX #15 names
fn decompose_into(c: char, out: &mut Vec<char>) {
    let cp = c as u32;
    if (S_BASE..S_BASE + S_COUNT).contains(&cp) {
        let s = cp - S_BASE;
        let l = L_BASE + s / N_COUNT;
        let v = V_BASE + (s % N_COUNT) / T_COUNT;
        let t = T_BASE + s % T_COUNT;
        out.extend(char::from_u32(l));
        out.extend(char::from_u32(v));
        if t != T_BASE {
            out.extend(char::from_u32(t));
        }
        return;
    }
    if cp >= 0xC0
        && let Ok(i) = DECOMPOSITIONS.binary_search_by_key(&cp, |&(k, _)| k)
    {
        let packed = DECOMPOSITIONS[i].1;
        let offset = (packed >> 8) as usize;
        let len = (packed & 0xFF) as usize;
        out.extend(DECOMPOSITION_DATA[offset..offset + len].chars());
        return;
    }
    out.push(c);
}

fn compose_pair(a: char, b: char) -> Option<char> {
    let (a, b) = (a as u32, b as u32);
    if (L_BASE..L_BASE + L_COUNT).contains(&a) && (V_BASE..V_BASE + V_COUNT).contains(&b) {
        return char::from_u32(S_BASE + ((a - L_BASE) * V_COUNT + (b - V_BASE)) * T_COUNT);
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&a)
        && (a - S_BASE).is_multiple_of(T_COUNT)
        && (T_BASE + 1..T_BASE + T_COUNT).contains(&b)
    {
        return char::from_u32(a + (b - T_BASE));
    }
    COMPOSITIONS
        .binary_search_by(|&(x, y, _)| (x, y).cmp(&(a, b)))
        .ok()
        .and_then(|i| char::from_u32(COMPOSITIONS[i].2))
}

/// Normalizes `chars` to NFC in place.
pub fn nfc(chars: &mut Vec<char>) {
    if chars.iter().all(|&c| (c as u32) < 0x300) {
        return;
    }
    // Decompose.
    let mut d = Vec::with_capacity(chars.len() + 4);
    for &c in chars.iter() {
        decompose_into(c, &mut d);
    }
    // Canonical ordering: stable sort each run of non-starters by combining class.
    let mut i = 0;
    while i < d.len() {
        if combining_class(d[i]) == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < d.len() && combining_class(d[i]) != 0 {
            i += 1;
        }
        d[start..i].sort_by_key(|&c| combining_class(c));
    }
    // Compose.
    chars.clear();
    let mut starter: Option<usize> = None;
    let mut last_class: i16 = -1;
    for c in d {
        let class = combining_class(c);
        if let Some(s) = starter {
            // `last_class` is -1 when nothing sits between the starter and `c`; otherwise it
            // is the class of the last uncomposed non-starter, which blocks `c` unless
            // lower than its class.
            let blocked = last_class != -1 && last_class >= i16::from(class);
            if !blocked && let Some(composed) = compose_pair(chars[s], c) {
                chars[s] = composed;
                continue;
            }
        }
        if class == 0 {
            starter = Some(chars.len());
            last_class = -1;
        } else {
            last_class = i16::from(class);
        }
        chars.push(c);
    }
}

/// Whether `chars` is already in NFC.
pub fn is_nfc(chars: &[char]) -> bool {
    if chars.iter().all(|&c| (c as u32) < 0x300) {
        return true;
    }
    let mut copy = chars.to_vec();
    nfc(&mut copy);
    copy == chars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composes() {
        let mut v: Vec<char> = "a\u{300}".chars().collect();
        nfc(&mut v);
        assert_eq!(v, vec!['\u{e0}']);
        let mut v: Vec<char> = "\u{1100}\u{1161}\u{11a8}".chars().collect();
        nfc(&mut v);
        assert_eq!(v, vec!['\u{ac01}']);
        let mut v: Vec<char> = "a\u{323}\u{302}".chars().collect();
        nfc(&mut v);
        assert_eq!(v, vec!['\u{1ead}']);
    }
}
