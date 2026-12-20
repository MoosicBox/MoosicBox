//! Generator for `src/tables.rs`.
//!
//! Not a test: it is `#[ignore]`d and run by hand when the Unicode version changes.
//! Download these files (same Unicode version) into one directory:
//!
//! * <https://www.unicode.org/Public/UCD/latest/ucd/UnicodeData.txt>
//! * <https://www.unicode.org/Public/UCD/latest/ucd/CompositionExclusions.txt>
//! * <https://www.unicode.org/Public/UCD/latest/ucd/DerivedNormalizationProps.txt>
//! * <https://www.unicode.org/Public/UCD/latest/ucd/CaseFolding.txt>
//!
//! then run
//!
//! ```sh
//! SWITCHY_UNICODE_NORMALIZATION_UCD_DIR=/path/to/dir \
//!     cargo test -p switchy_unicode_normalization --test generate_tables -- --ignored
//! ```
//!
//! Besides emitting the tables, the generator checks the invariants the runtime relies on
//! (quick-check values agree with the decompositions, every segment boundary decomposes to
//! a starter, the composition exclusions agree with `Full_Composition_Exclusion`, and so on)
//! and panics if a new Unicode version breaks one.
#![allow(
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::similar_names
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;
const CODE_POINTS: usize = 0x11_0000;

// Property bits; keep in sync with `src/props.rs`.
const NFC_QC_SHIFT: u32 = 8;
const NFKC_QC_SHIFT: u32 = 10;
const NFD_QC_NO: u16 = 1 << 12;
const NFKD_QC_NO: u16 = 1 << 13;
const CWKCF: u16 = 1 << 14;
const NFKC_CF_EMPTY: u16 = 1 << 15;
const QC_MAYBE: u16 = 1;
const QC_NO: u16 = 2;

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn hex(s: &str) -> u32 {
    u32::from_str_radix(s, 16).unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn hex_list(s: &str) -> Vec<u32> {
    s.split_whitespace().map(hex).collect()
}

/// Yields `(first, last, fields)` for each data line of a UCD-style file.
fn ucd_lines(text: &str) -> impl Iterator<Item = (u32, u32, Vec<&str>)> {
    text.lines().filter_map(|line| {
        let data = line.split('#').next().unwrap_or("").trim();
        if data.is_empty() {
            return None;
        }
        let mut fields = data.split(';').map(str::trim);
        let range = fields.next()?;
        let (first, last) = range
            .split_once("..")
            .map_or_else(|| (hex(range), hex(range)), |(a, b)| (hex(a), hex(b)));
        Some((first, last, fields.collect()))
    })
}

/// "# DerivedNormalizationProps-18.0.0.txt" -> "18.0.0".
fn file_version(text: &str) -> String {
    let first = text.lines().next().unwrap_or("");
    first
        .rsplit('-')
        .next()
        .unwrap_or("")
        .trim_end_matches(".txt")
        .to_string()
}

struct Ucd {
    ccc: Vec<u8>,
    /// Single-level decomposition mappings: `(is_canonical, mapping)`.
    decomp: BTreeMap<u32, (bool, Vec<u32>)>,
}

impl Ucd {
    fn ccc(&self, cp: u32) -> u8 {
        self.ccc[cp as usize]
    }

    fn is_hangul_syllable(cp: u32) -> bool {
        (S_BASE..S_BASE + S_COUNT).contains(&cp)
    }

    /// Full decomposition (recursive), not yet canonically ordered.
    fn expand(&self, cp: u32, compat: bool, out: &mut Vec<u32>) {
        if Self::is_hangul_syllable(cp) {
            let s = cp - S_BASE;
            out.push(L_BASE + s / N_COUNT);
            out.push(V_BASE + (s % N_COUNT) / T_COUNT);
            if !s.is_multiple_of(T_COUNT) {
                out.push(T_BASE + s % T_COUNT);
            }
            return;
        }
        match self.decomp.get(&cp) {
            Some((canonical, mapping)) if *canonical || compat => {
                for &c in mapping {
                    self.expand(c, compat, out);
                }
            }
            _ => out.push(cp),
        }
    }

    /// Stable-sorts each run of non-starters by combining class.
    fn order(&self, v: &mut [u32]) {
        let mut i = 0;
        while i < v.len() {
            if self.ccc(v[i]) == 0 {
                i += 1;
                continue;
            }
            let start = i;
            while i < v.len() && self.ccc(v[i]) != 0 {
                i += 1;
            }
            v[start..i].sort_by_key(|&c| self.ccc(c));
        }
    }

    fn full(&self, cp: u32, compat: bool) -> Vec<u32> {
        let mut out = Vec::new();
        self.expand(cp, compat, &mut out);
        self.order(&mut out);
        out
    }

    fn nfkd_of(&self, s: &[u32]) -> Vec<u32> {
        let mut out = Vec::new();
        for &c in s {
            self.expand(c, true, &mut out);
        }
        self.order(&mut out);
        out
    }

    fn nfd_of(&self, s: &[u32]) -> Vec<u32> {
        let mut out = Vec::new();
        for &c in s {
            self.expand(c, false, &mut out);
        }
        self.order(&mut out);
        out
    }
}

/// A pool of mapping strings, reusing earlier occurrences.
#[derive(Default)]
struct Pool {
    data: String,
}

impl Pool {
    /// Returns `offset << 8 | byte length`.
    fn add(&mut self, cps: &[u32]) -> u32 {
        let s: String = cps.iter().map(|&c| char::from_u32(c).unwrap()).collect();
        assert!(s.len() < 256, "mapping too long");
        let offset = self.data.find(&s).unwrap_or_else(|| {
            let o = self.data.len();
            self.data.push_str(&s);
            o
        });
        assert!(offset < (1 << 24), "mapping pool too large");
        ((offset as u32) << 8) | s.len() as u32
    }
}

/// A three-level trie over all code points: `index1[cp >> (leaf + mid)]` picks a block of
/// `index2`, whose entry picks a block of `leaves`.
struct Trie {
    leaf_bits: u32,
    mid_bits: u32,
    index1: Vec<u16>,
    index2: Vec<u16>,
    leaves: Vec<u16>,
}

impl Trie {
    fn bytes(&self) -> usize {
        2 * (self.index1.len() + self.index2.len() + self.leaves.len())
    }

    fn build(values: &[u16], leaf_bits: u32, mid_bits: u32) -> Self {
        let leaf_size = 1usize << leaf_bits;
        let mid_size = 1usize << mid_bits;
        let mut leaf_ids: BTreeMap<&[u16], u16> = BTreeMap::new();
        let mut leaves = Vec::new();
        let mut leaf_index = Vec::new();
        for block in values.chunks(leaf_size) {
            let next = leaf_ids.len();
            let id = *leaf_ids.entry(block).or_insert_with(|| {
                leaves.extend_from_slice(block);
                u16::try_from(next).unwrap()
            });
            leaf_index.push(id);
        }
        let mut mid_ids: BTreeMap<Vec<u16>, u16> = BTreeMap::new();
        let mut index2 = Vec::new();
        let mut index1 = Vec::new();
        for block in leaf_index.chunks(mid_size) {
            let next = mid_ids.len();
            let id = *mid_ids.entry(block.to_vec()).or_insert_with(|| {
                index2.extend_from_slice(block);
                u16::try_from(next).unwrap()
            });
            index1.push(id);
        }
        let trie = Self {
            leaf_bits,
            mid_bits,
            index1,
            index2,
            leaves,
        };
        for (cp, &v) in values.iter().enumerate() {
            assert_eq!(trie.get(cp as u32), v);
        }
        trie
    }

    fn get(&self, cp: u32) -> u16 {
        let b1 = self.index1[(cp >> (self.leaf_bits + self.mid_bits)) as usize] as usize;
        let mid = ((cp >> self.leaf_bits) as usize) & ((1 << self.mid_bits) - 1);
        let b2 = self.index2[(b1 << self.mid_bits) | mid] as usize;
        self.leaves[(b2 << self.leaf_bits) | (cp as usize & ((1 << self.leaf_bits) - 1))]
    }

    /// The smallest trie over a range of block sizes.
    fn best(values: &[u16]) -> Self {
        let mut best: Option<Self> = None;
        for leaf_bits in 3..=8 {
            for mid_bits in 2..=8 {
                let t = Self::build(values, leaf_bits, mid_bits);
                if best.as_ref().is_none_or(|b| t.bytes() < b.bytes()) {
                    best = Some(t);
                }
            }
        }
        best.unwrap()
    }

    fn emit(&self, out: &mut String, name: &str, doc: &str) {
        writeln!(out, "/// {doc}").unwrap();
        writeln!(out, "pub const {name}_LEAF_BITS: u32 = {};", self.leaf_bits).unwrap();
        writeln!(
            out,
            "/// Bits of a code point indexing a `{name}_INDEX2` block."
        )
        .unwrap();
        writeln!(out, "pub const {name}_MID_BITS: u32 = {};", self.mid_bits).unwrap();
        emit_u16s(out, &format!("{name}_INDEX1"), &self.index1);
        emit_u16s(out, &format!("{name}_INDEX2"), &self.index2);
        emit_u16s(out, &format!("{name}_LEAVES"), &self.leaves);
    }
}

fn emit_u16s(out: &mut String, name: &str, values: &[u16]) {
    writeln!(out, "pub static {name}: [u16; {}] = [", values.len()).unwrap();
    for row in values.chunks(16) {
        let items: Vec<String> = row.iter().map(u16::to_string).collect();
        writeln!(out, "    {},", items.join(", ")).unwrap();
    }
    writeln!(out, "];\n").unwrap();
}

fn emit_tuples(out: &mut String, decl: &str, items: &[String], per_row: usize) {
    writeln!(out, "{decl} = [").unwrap();
    for row in items.chunks(per_row) {
        writeln!(out, "    {},", row.join(", ")).unwrap();
    }
    writeln!(out, "];\n").unwrap();
}

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || " -._~!$&'()*+,;=:@/?<>[]{}|^`%".contains(c) {
            out.push(c);
        } else {
            write!(out, "\\u{{{:x}}}", c as u32).unwrap();
        }
    }
    out
}

#[test]
#[ignore = "generator: run by hand with SWITCHY_UNICODE_NORMALIZATION_UCD_DIR set"]
fn generate_tables() {
    let dir = PathBuf::from(
        std::env::var("SWITCHY_UNICODE_NORMALIZATION_UCD_DIR")
            .expect("set SWITCHY_UNICODE_NORMALIZATION_UCD_DIR"),
    );
    let unicode_data = read(&dir, "UnicodeData.txt");
    let exclusions_txt = read(&dir, "CompositionExclusions.txt");
    let norm_props = read(&dir, "DerivedNormalizationProps.txt");
    let case_folding = read(&dir, "CaseFolding.txt");
    let version = file_version(&norm_props);
    for (name, text) in [
        ("CompositionExclusions.txt", &exclusions_txt),
        ("CaseFolding.txt", &case_folding),
    ] {
        assert_eq!(file_version(text), version, "{name} version");
    }

    // ---- UnicodeData ---------------------------------------------------------------------
    let mut ucd = Ucd {
        ccc: vec![0; CODE_POINTS],
        decomp: BTreeMap::new(),
    };
    for line in unicode_data.lines() {
        let f: Vec<&str> = line.split(';').collect();
        if f.len() < 6 {
            continue;
        }
        let cp = hex(f[0]);
        ucd.ccc[cp as usize] = f[3].parse().unwrap();
        if !f[5].is_empty() {
            let (canonical, mapping) = f[5].strip_prefix('<').map_or((true, f[5]), |rest| {
                (false, rest.split_once('>').unwrap().1)
            });
            ucd.decomp.insert(cp, (canonical, hex_list(mapping)));
        }
    }

    // ---- DerivedNormalizationProps --------------------------------------------------------
    let mut full_exclusion: BTreeSet<u32> = BTreeSet::new();
    let mut nfc_qc = vec![0u16; CODE_POINTS];
    let mut nfkc_qc = vec![0u16; CODE_POINTS];
    let mut nfd_no: BTreeSet<u32> = BTreeSet::new();
    let mut nfkd_no: BTreeSet<u32> = BTreeSet::new();
    let mut cwkcf: BTreeSet<u32> = BTreeSet::new();
    let mut nfkc_cf: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut nfkc_scf: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let qc = |v: &str| match v {
        "M" => QC_MAYBE,
        "N" => QC_NO,
        other => panic!("quick check value {other}"),
    };
    for (first, last, fields) in ucd_lines(&norm_props) {
        for cp in first..=last {
            match fields[0] {
                "Full_Composition_Exclusion" => {
                    full_exclusion.insert(cp);
                }
                "NFC_QC" => nfc_qc[cp as usize] = qc(fields[1]),
                "NFKC_QC" => nfkc_qc[cp as usize] = qc(fields[1]),
                "NFD_QC" => {
                    assert_eq!(fields[1], "N");
                    nfd_no.insert(cp);
                }
                "NFKD_QC" => {
                    assert_eq!(fields[1], "N");
                    nfkd_no.insert(cp);
                }
                "Changes_When_NFKC_Casefolded" => {
                    cwkcf.insert(cp);
                }
                "NFKC_CF" => {
                    nfkc_cf.insert(cp, hex_list(fields[1]));
                }
                "NFKC_SCF" => {
                    nfkc_scf.insert(cp, hex_list(fields[1]));
                }
                _ => {}
            }
        }
    }

    // ---- Composition exclusions ----------------------------------------------------------
    // Full_Composition_Exclusion = CompositionExclusions.txt + singletons + non-starter
    // decompositions.
    let mut derived_exclusion: BTreeSet<u32> = ucd_lines(&exclusions_txt)
        .flat_map(|(first, last, _)| first..=last)
        .collect();
    for (&cp, (canonical, mapping)) in &ucd.decomp {
        if *canonical && (mapping.len() == 1 || ucd.ccc(cp) != 0 || ucd.ccc(mapping[0]) != 0) {
            derived_exclusion.insert(cp);
        }
    }
    assert_eq!(
        derived_exclusion, full_exclusion,
        "CompositionExclusions.txt disagrees with Full_Composition_Exclusion"
    );

    // ---- CaseFolding ---------------------------------------------------------------------
    let mut fold_simple: BTreeMap<u32, u32> = BTreeMap::new();
    let mut fold_full: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (first, last, fields) in ucd_lines(&case_folding) {
        assert_eq!(first, last);
        let mapping = hex_list(fields[1]);
        match fields[0] {
            "C" => {
                fold_simple.insert(first, mapping[0]);
                fold_full.insert(first, mapping);
            }
            "S" => {
                fold_simple.insert(first, mapping[0]);
            }
            "F" => {
                fold_full.insert(first, mapping);
            }
            "T" => {}
            other => panic!("case folding status {other}"),
        }
    }

    // ---- Per-code-point properties --------------------------------------------------------
    let mut props = vec![0u16; CODE_POINTS];
    for cp in 0..CODE_POINTS as u32 {
        let canon = ucd.full(cp, false);
        let compat = ucd.full(cp, true);
        let has_canon = canon != [cp];
        let has_compat = compat != [cp];
        assert_eq!(has_canon, nfd_no.contains(&cp), "NFD_QC of {cp:04X}");
        assert_eq!(has_compat, nfkd_no.contains(&cp), "NFKD_QC of {cp:04X}");
        let cf = nfkc_cf.get(&cp).cloned().unwrap_or_else(|| vec![cp]);
        assert_eq!(cwkcf.contains(&cp), cf != [cp], "CWKCF of {cp:04X}");
        let scf = nfkc_scf.get(&cp).cloned().unwrap_or_else(|| vec![cp]);
        assert!(
            scf == [cp] || cwkcf.contains(&cp),
            "SCF change without CWKCF {cp:04X}"
        );
        assert_eq!(cf.is_empty(), scf.is_empty(), "ignorable {cp:04X}");
        let ccc = ucd.ccc(cp);
        let (nq, kq) = (nfc_qc[cp as usize], nfkc_qc[cp as usize]);
        // Segment boundaries (ccc 0 and quick-check Yes) must decompose to a starter.
        if ccc == 0 && nq == 0 {
            assert_eq!(ucd.ccc(canon[0]), 0, "NFC boundary {cp:04X}");
        }
        if ccc == 0 && kq == 0 {
            assert_eq!(ucd.ccc(compat[0]), 0, "NFKC boundary {cp:04X}");
        }
        assert_eq!(
            nq == QC_MAYBE,
            kq == QC_MAYBE,
            "Maybe sets differ at {cp:04X}"
        );
        let mut p = u16::from(ccc) | (nq << NFC_QC_SHIFT) | (kq << NFKC_QC_SHIFT);
        if has_canon {
            p |= NFD_QC_NO;
        }
        if has_compat {
            p |= NFKD_QC_NO;
        }
        if cwkcf.contains(&cp) {
            p |= CWKCF;
        }
        if cf.is_empty() {
            p |= NFKC_CF_EMPTY;
        }
        props[cp as usize] = p;
    }

    // ---- Decompositions ------------------------------------------------------------------
    let mut pool = Pool::default();
    let mut decomp_values = vec![0u16; CODE_POINTS];
    let mut decomp_records: Vec<(u32, u32)> = vec![(0, 0)];
    let mut record_ids: BTreeMap<(u32, u32), u16> = BTreeMap::new();
    // Longest mappings first so shorter ones can reuse them.
    let mut decomposing: Vec<(u32, Vec<u32>, Vec<u32>)> = (0..CODE_POINTS as u32)
        .filter(|&cp| !Ucd::is_hangul_syllable(cp))
        .filter_map(|cp| {
            let compat = ucd.full(cp, true);
            (compat != [cp]).then(|| (cp, ucd.full(cp, false), compat))
        })
        .collect();
    let mut by_length: Vec<&Vec<u32>> = decomposing.iter().flat_map(|(_, a, b)| [a, b]).collect();
    by_length.sort_by_key(|v| std::cmp::Reverse(v.len()));
    for v in by_length {
        pool.add(v);
    }
    decomposing.sort_by_key(|(cp, _, _)| *cp);
    for (cp, canon, compat) in &decomposing {
        let c = if canon == &[*cp] { 0 } else { pool.add(canon) };
        let k = pool.add(compat);
        let next = decomp_records.len();
        let id = *record_ids.entry((c, k)).or_insert_with(|| {
            decomp_records.push((c, k));
            u16::try_from(next).unwrap()
        });
        decomp_values[*cp as usize] = id;
    }

    // ---- Compositions --------------------------------------------------------------------
    let mut compositions: Vec<(u32, u32, u32)> = ucd
        .decomp
        .iter()
        .filter(|(cp, (canonical, m))| *canonical && m.len() == 2 && !full_exclusion.contains(cp))
        .map(|(&cp, (_, m))| (m[0], m[1], cp))
        .collect();
    compositions.sort_unstable();
    for &(_, b, _) in &compositions {
        assert_eq!(
            nfc_qc[b as usize], QC_MAYBE,
            "composing {b:04X} is not NFC_QC=M"
        );
    }
    for b in (V_BASE..V_BASE + V_COUNT).chain(T_BASE + 1..T_BASE + T_COUNT) {
        assert_eq!(nfc_qc[b as usize], QC_MAYBE, "jamo {b:04X} is not NFC_QC=M");
    }

    // ---- Case folding --------------------------------------------------------------------
    let mut fold_values = vec![0u16; CODE_POINTS];
    let mut fold_records: Vec<(u32, u32)> = vec![(0, 0)];
    let folded: BTreeSet<u32> = fold_simple
        .keys()
        .chain(fold_full.keys())
        .copied()
        .collect();
    for &cp in &folded {
        let simple = fold_simple.get(&cp).copied().unwrap_or(cp);
        let full = fold_full.get(&cp).cloned().unwrap_or_else(|| vec![cp]);
        let packed = if full == [simple] { 0 } else { pool.add(&full) };
        fold_values[cp as usize] = u16::try_from(fold_records.len()).unwrap();
        fold_records.push((simple, packed));
    }

    // ---- NFKC_Casefold exceptions --------------------------------------------------------
    // The runtime maps a changing character by NFKD, dropping NFKC_CF-empty characters and
    // case folding (then NFKD again) the rest. Record where that differs from the data.
    let pipeline = |cp: u32, simple: bool| -> Vec<u32> {
        let mut out = Vec::new();
        for d in ucd.full(cp, true) {
            if props[d as usize] & NFKC_CF_EMPTY != 0 {
                continue;
            }
            let folded = if simple {
                vec![fold_simple.get(&d).copied().unwrap_or(d)]
            } else {
                fold_full.get(&d).cloned().unwrap_or_else(|| vec![d])
            };
            out.extend(ucd.nfkd_of(&folded));
        }
        ucd.order(&mut out);
        out
    };
    let mut exceptions: Vec<String> = Vec::new();
    let mut exception_count = 0;
    for &cp in &cwkcf {
        let cf = ucd.nfd_of(&nfkc_cf.get(&cp).cloned().unwrap_or_else(|| vec![cp]));
        let scf = ucd.nfd_of(&nfkc_scf.get(&cp).cloned().unwrap_or_else(|| vec![cp]));
        if pipeline(cp, false) != cf || pipeline(cp, true) != scf {
            exception_count += 1;
            exceptions.push(format!(
                "(0x{cp:X}, 0x{:X}, 0x{:X})",
                pool.add(&cf),
                pool.add(&scf)
            ));
        }
    }

    // ---- Emit ------------------------------------------------------------------------------
    let props_trie = Trie::best(&props);
    let decomp_trie = Trie::best(&decomp_values);
    let fold_trie = Trie::best(&fold_values);

    let mut out = String::new();
    writeln!(
        out,
        "//! Generated by `tests/generate_tables.rs` from the Unicode {version} data files. Do not\n\
         //! edit.\n"
    )
    .unwrap();
    out.push_str("#![allow(clippy::unreadable_literal)]\n\n");
    writeln!(
        out,
        "/// The Unicode version of these tables.\npub const UNICODE_VERSION: &str = \"{version}\";\n"
    )
    .unwrap();

    props_trie.emit(
        &mut out,
        "PROPS",
        "Per-code-point properties (see `props.rs`): bits of a code point indexing a leaf.",
    );
    decomp_trie.emit(
        &mut out,
        "DECOMP",
        "Index into [`DECOMPOSITIONS`] per code point (0: none): leaf bits.",
    );
    fold_trie.emit(
        &mut out,
        "FOLD",
        "Index into [`FOLDS`] per code point (0: unchanged by folding): leaf bits.",
    );

    let items: Vec<String> = decomp_records
        .iter()
        .map(|&(c, k)| format!("(0x{c:X}, 0x{k:X})"))
        .collect();
    out.push_str(
        "/// Full decompositions, canonically ordered: `(canonical, compatibility)`, each\n\
         /// `offset << 8 | byte length` in [`MAPPINGS`]; canonical 0 means none. Hangul\n\
         /// syllables are decomposed algorithmically.\n",
    );
    emit_tuples(
        &mut out,
        &format!(
            "pub static DECOMPOSITIONS: [(u32, u32); {}]",
            decomp_records.len()
        ),
        &items,
        4,
    );

    let items: Vec<String> = compositions
        .iter()
        .map(|&(a, b, c)| format!("(0x{a:X}, 0x{b:X}, 0x{c:X})"))
        .collect();
    out.push_str(
        "/// Primary composites other than Hangul: `(first, second, composite)`, sorted.\n",
    );
    emit_tuples(
        &mut out,
        &format!(
            "pub static COMPOSITIONS: [(u32, u32, u32); {}]",
            compositions.len()
        ),
        &items,
        3,
    );

    let items: Vec<String> = fold_records
        .iter()
        .map(|&(s, f)| format!("(0x{s:X}, 0x{f:X})"))
        .collect();
    out.push_str(
        "/// Case folding: `(simple folding (C+S), full folding (C+F))`; the full folding is\n\
         /// `offset << 8 | byte length` in [`MAPPINGS`], or 0 when it is the simple one.\n",
    );
    emit_tuples(
        &mut out,
        &format!("pub static FOLDS: [(u32, u32); {}]", fold_records.len()),
        &items,
        4,
    );

    out.push_str(
        "/// Characters whose `NFKC_Casefold` / `NFKC_Simple_Casefold` the runtime's NFKD +\n\
         /// case folding pipeline does not reproduce: `(code point, NFKC_CF, NFKC_SCF)`, both\n\
         /// mappings canonically decomposed, `offset << 8 | byte length` in [`MAPPINGS`].\n",
    );
    emit_tuples(
        &mut out,
        &format!("pub static NFKC_CF_EXCEPTIONS: [(u32, u32, u32); {exception_count}]"),
        &exceptions,
        3,
    );

    writeln!(
        out,
        "/// Concatenated mapping strings.\npub static MAPPINGS: &str = \"{}\";",
        escape(&pool.data)
    )
    .unwrap();

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tables.rs");
    std::fs::write(&path, out).unwrap();

    let total = props_trie.bytes()
        + decomp_trie.bytes()
        + fold_trie.bytes()
        + decomp_records.len() * 8
        + compositions.len() * 12
        + fold_records.len() * 8
        + exception_count * 12
        + pool.data.len();
    println!(
        "props trie {} B ({}/{}), decomp trie {} B ({}/{}), fold trie {} B ({}/{}), \
         {} decompositions, {} compositions, {} folds, {} NFKC_CF exceptions, mappings {} B; \
         total {} B",
        props_trie.bytes(),
        props_trie.leaf_bits,
        props_trie.mid_bits,
        decomp_trie.bytes(),
        decomp_trie.leaf_bits,
        decomp_trie.mid_bits,
        fold_trie.bytes(),
        fold_trie.leaf_bits,
        fold_trie.mid_bits,
        decomp_records.len(),
        compositions.len(),
        fold_records.len(),
        exception_count,
        pool.data.len(),
        total
    );
}
