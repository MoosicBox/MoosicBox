//! Block compression in portable Rust (FIPS 180-4, 6.2.2).

use super::{BLOCK_LEN, ROUND_CONSTANTS};

pub(super) fn compress(state: &mut [u32; 8], blocks: &[[u8; BLOCK_LEN]]) {
    for block in blocks {
        compress_block(state, block);
    }
}

// The working variable names a..h are FIPS 180-4's.
#[allow(clippy::many_single_char_names)]
#[inline]
fn compress_block(state: &mut [u32; 8], block: &[u8; BLOCK_LEN]) {
    // The message schedule W, eight words at a time: `current` for these eight rounds and
    // `following` for the next eight.
    let (words, []) = block.as_chunks::<4>() else {
        unreachable!("a block is sixteen words");
    };
    let mut current: [u32; 8] = core::array::from_fn(|at| u32::from_be_bytes(words[at]));
    let mut following: [u32; 8] = core::array::from_fn(|at| u32::from_be_bytes(words[8 + at]));

    // Eight rounds at a time, so the working variables return to their places and are renamed
    // rather than moved: each round writes its new `a` into the old `h` and its new `e` into
    // the old `d`.
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    // `b ^ c` for the next round's majority: this round's `a ^ b`.
    let mut b_xor_c = b ^ c;
    let constants = ROUND_CONSTANTS.as_flattened().as_chunks::<8>().0;
    for (index, k) in constants.iter().enumerate() {
        let w = current;
        round([a, b], &mut d, [e, f, g], &mut h, k[0], w[0], &mut b_xor_c);
        round([h, a], &mut c, [d, e, f], &mut g, k[1], w[1], &mut b_xor_c);
        round([g, h], &mut b, [c, d, e], &mut f, k[2], w[2], &mut b_xor_c);
        round([f, g], &mut a, [b, c, d], &mut e, k[3], w[3], &mut b_xor_c);
        round([e, f], &mut h, [a, b, c], &mut d, k[4], w[4], &mut b_xor_c);
        round([d, e], &mut g, [h, a, b], &mut c, k[5], w[5], &mut b_xor_c);
        round([c, d], &mut f, [g, h, a], &mut b, k[6], w[6], &mut b_xor_c);
        round([b, c], &mut e, [f, g, h], &mut a, k[7], w[7], &mut b_xor_c);
        // The last sixteen rounds use words already computed.
        if index + 2 < constants.len() {
            (current, following) = (following, next_schedule(current, following));
        } else {
            current = following;
        }
    }
    for (word, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *word = word.wrapping_add(value);
    }
}

/// W(t + 16) to W(t + 23) from W(t) to W(t + 15).
#[inline]
fn next_schedule(current: [u32; 8], following: [u32; 8]) -> [u32; 8] {
    let mut window = [0_u32; 24];
    window[..8].copy_from_slice(&current);
    window[8..16].copy_from_slice(&following);
    for t in 16..24 {
        window[t] = small_sigma1(window[t - 2])
            .wrapping_add(window[t - 7])
            .wrapping_add(small_sigma0(window[t - 15]))
            .wrapping_add(window[t - 16]);
    }
    let mut next = [0_u32; 8];
    next.copy_from_slice(&window[16..]);
    next
}

/// One round: `d` becomes the next `e` and `h` the next `a`.
// The working variable names a..h are FIPS 180-4's.
#[allow(clippy::many_single_char_names)]
#[inline]
const fn round(
    [a, b]: [u32; 2],
    d: &mut u32,
    [e, f, g]: [u32; 3],
    h: &mut u32,
    k: u32,
    w: u32,
    b_xor_c: &mut u32,
) {
    // Everything not waiting on `e` first, so the round's dependency chain stays short.
    let t1 = h
        .wrapping_add(k)
        .wrapping_add(w)
        .wrapping_add((e & f) ^ (!e & g))
        .wrapping_add(big_sigma1(e));
    let a_xor_b = a ^ b;
    let majority = (a_xor_b & *b_xor_c) ^ b;
    *b_xor_c = a_xor_b;
    let t2 = big_sigma0(a).wrapping_add(majority);
    *d = d.wrapping_add(t1);
    *h = t1.wrapping_add(t2);
}

const fn big_sigma0(x: u32) -> u32 {
    x.rotate_right(2) ^ x.rotate_right(13) ^ x.rotate_right(22)
}

const fn big_sigma1(x: u32) -> u32 {
    x.rotate_right(6) ^ x.rotate_right(11) ^ x.rotate_right(25)
}

const fn small_sigma0(x: u32) -> u32 {
    x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3)
}

const fn small_sigma1(x: u32) -> u32 {
    x.rotate_right(17) ^ x.rotate_right(19) ^ (x >> 10)
}
