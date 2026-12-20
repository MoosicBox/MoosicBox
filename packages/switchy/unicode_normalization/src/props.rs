//! Character property lookups over the generated tables.

use crate::tables::{
    COMPOSITIONS, DECOMP_INDEX1, DECOMP_INDEX2, DECOMP_LEAF_BITS, DECOMP_LEAVES, DECOMP_MID_BITS,
    DECOMPOSITIONS, FOLD_INDEX1, FOLD_INDEX2, FOLD_LEAF_BITS, FOLD_LEAVES, FOLD_MID_BITS, FOLDS,
    MAPPINGS, NFKC_CF_EXCEPTIONS, PROPS_INDEX1, PROPS_INDEX2, PROPS_LEAF_BITS, PROPS_LEAVES,
    PROPS_MID_BITS,
};

// Bits of a properties value (keep in sync with `tests/generate_tables.rs`).
const CCC_MASK: u16 = 0xFF;
const NFC_QC_SHIFT: u16 = 8;
const NFKC_QC_SHIFT: u16 = 10;
/// `NFD_QC=No`: the character has a canonical decomposition.
pub const NFD_QC_NO: u16 = 1 << 12;
/// `NFKD_QC=No`: the character has a decomposition.
pub const NFKD_QC_NO: u16 = 1 << 13;
/// `Changes_When_NFKC_Casefolded`.
pub const CWKCF: u16 = 1 << 14;
/// `NFKC_Casefold` maps the character to nothing (default ignorables and the like).
pub const NFKC_CF_EMPTY: u16 = 1 << 15;

/// A quick-check property value.
pub const QC_YES: u16 = 0;
pub const QC_MAYBE: u16 = 1;
pub const QC_NO: u16 = 2;

pub const S_BASE: u32 = 0xAC00;
pub const L_BASE: u32 = 0x1100;
pub const V_BASE: u32 = 0x1161;
pub const T_BASE: u32 = 0x11A7;
pub const L_COUNT: u32 = 19;
pub const V_COUNT: u32 = 21;
pub const T_COUNT: u32 = 28;
pub const N_COUNT: u32 = V_COUNT * T_COUNT;
pub const S_COUNT: u32 = L_COUNT * N_COUNT;

/// Looks `cp` up in a three-level trie (see the generator). Code points past U+10FFFF read
/// as 0.
#[inline]
fn trie<const LEAF: u32, const MID: u32>(
    index1: &[u16],
    index2: &[u16],
    leaves: &[u16],
    cp: u32,
) -> u16 {
    let Some(&b1) = index1.get((cp >> (LEAF + MID)) as usize) else {
        return 0;
    };
    let mid = ((cp >> LEAF) as usize) & ((1 << MID) - 1);
    let b2 = index2[(usize::from(b1) << MID) | mid];
    leaves[(usize::from(b2) << LEAF) | (cp as usize & ((1 << LEAF) - 1))]
}

/// The packed properties of `cp` (surrogates and unassigned code points are all zero).
#[inline]
pub fn props(cp: u32) -> u16 {
    trie::<PROPS_LEAF_BITS, PROPS_MID_BITS>(&PROPS_INDEX1, &PROPS_INDEX2, &PROPS_LEAVES, cp)
}

/// The canonical combining class in a properties value.
#[inline]
pub const fn ccc(props: u16) -> u8 {
    (props & CCC_MASK) as u8
}

#[inline]
pub const fn nfc_qc(props: u16) -> u16 {
    (props >> NFC_QC_SHIFT) & 3
}

#[inline]
pub const fn nfkc_qc(props: u16) -> u16 {
    (props >> NFKC_QC_SHIFT) & 3
}

/// A `offset << 8 | byte length` mapping in [`MAPPINGS`].
#[inline]
pub fn mapping(packed: u32) -> &'static str {
    let offset = (packed >> 8) as usize;
    &MAPPINGS[offset..offset + (packed & 0xFF) as usize]
}

#[inline]
pub const fn is_hangul_syllable(cp: u32) -> bool {
    cp.wrapping_sub(S_BASE) < S_COUNT
}

/// The full decomposition of a non-Hangul `cp` from the tables, canonically ordered, if it
/// has one of the requested kind.
#[inline]
pub fn decomposition(cp: u32, compat: bool) -> Option<&'static str> {
    let id = trie::<DECOMP_LEAF_BITS, DECOMP_MID_BITS>(
        &DECOMP_INDEX1,
        &DECOMP_INDEX2,
        &DECOMP_LEAVES,
        cp,
    );
    if id == 0 {
        return None;
    }
    let (canonical, compatibility) = DECOMPOSITIONS[usize::from(id)];
    let packed = if compat { compatibility } else { canonical };
    (packed != 0).then(|| mapping(packed))
}

/// The algorithmic decomposition of a Hangul syllable: `(L, V, T)` with `T = 0` for LV.
#[inline]
pub const fn hangul_decomposition(cp: u32) -> (u32, u32, u32) {
    let s = cp - S_BASE;
    let t = s % T_COUNT;
    (
        L_BASE + s / N_COUNT,
        V_BASE + (s % N_COUNT) / T_COUNT,
        if t == 0 { 0 } else { T_BASE + t },
    )
}

/// The primary composite of `a` followed by `b`, if any.
#[inline]
pub fn compose(a: u32, b: u32) -> Option<u32> {
    if a.wrapping_sub(L_BASE) < L_COUNT && b.wrapping_sub(V_BASE) < V_COUNT {
        return Some(S_BASE + ((a - L_BASE) * V_COUNT + (b - V_BASE)) * T_COUNT);
    }
    if is_hangul_syllable(a)
        && (a - S_BASE).is_multiple_of(T_COUNT)
        && b.wrapping_sub(T_BASE + 1) < T_COUNT - 1
    {
        return Some(a + (b - T_BASE));
    }
    COMPOSITIONS
        .binary_search_by(|&(x, y, _)| (x, y).cmp(&(a, b)))
        .ok()
        .map(|i| COMPOSITIONS[i].2)
}

/// Case folding of `cp`: `(simple, full)`, `None` when folding leaves it unchanged. The full
/// folding is `None` when it equals the simple one.
#[inline]
pub fn fold(cp: u32) -> Option<(u32, Option<&'static str>)> {
    let id = trie::<FOLD_LEAF_BITS, FOLD_MID_BITS>(&FOLD_INDEX1, &FOLD_INDEX2, &FOLD_LEAVES, cp);
    if id == 0 {
        return None;
    }
    let (simple, full) = FOLDS[usize::from(id)];
    Some((simple, (full != 0).then(|| mapping(full))))
}

/// The canonically decomposed `NFKC_Casefold` (or `NFKC_Simple_Casefold`) of `cp` when the
/// runtime pipeline does not produce it by itself.
#[inline]
pub fn nfkc_casefold_exception(cp: u32, simple: bool) -> Option<&'static str> {
    NFKC_CF_EXCEPTIONS
        .binary_search_by_key(&cp, |&(c, _, _)| c)
        .ok()
        .map(|i| {
            let (_, cf, scf) = NFKC_CF_EXCEPTIONS[i];
            mapping(if simple { scf } else { cf })
        })
}
