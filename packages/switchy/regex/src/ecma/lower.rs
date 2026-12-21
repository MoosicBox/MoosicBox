//! Lowering an ECMAScript pattern to the shared [`Hir`], for the automata.
//!
//! Classes become sets of code units: case-insensitive patterns have every class closed under
//! the specification's `Canonicalize` first, and `u` / `v` patterns name code points, which
//! become one unit (BMP), a surrogate pair (supplementary planes) or a lone surrogate (guarded by
//! assertions so it never matches half of a pair). Quantifiers clear the groups inside them at
//! the start of each iteration, as the specification's `RepeatMatcher` does.
//!
//! Patterns the automata cannot run as the specification does are refused (`None`): back
//! references, lookaround, and quantifiers whose body can match empty with a range of counts
//! (the specification rejects an empty iteration; a Thompson NFA would accept it).

use super::parse::{CharSet, Node, Pattern};
use super::{Flags, UnicodeData};
use crate::class::{CodePointClass, UnitClass};
use crate::hir::{Class, Hir, Look};

/// Which code units the automata read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// UTF-16 code units.
    Utf16,
    /// Latin-1 code units (one byte each; every code unit below 256).
    Latin1,
}

struct Lowerer<'a> {
    flags: Flags,
    data: &'a dyn UnicodeData,
    encoding: Encoding,
    names: &'a [Option<String>],
}

/// Whether `node` (and everything in it) can be lowered: no back references, no lookaround.
/// Quantifier bodies are checked while lowering.
pub fn is_regular(node: &Node) -> bool {
    match node {
        Node::BackRef(_) | Node::Look(..) => false,
        Node::Seq(items) | Node::Alt(items) => items.iter().all(is_regular),
        Node::Group(body, _)
        | Node::NonCapture(body)
        | Node::Modified(body, _)
        | Node::Repeat(body, ..) => is_regular(body),
        Node::Empty
        | Node::Char(_)
        | Node::Any
        | Node::Class { .. }
        | Node::Start
        | Node::End
        | Node::InputStart
        | Node::InputEnd
        | Node::WordBoundary(_) => true,
    }
}

/// The expression for `pattern` over `encoding`'s code units, if the automata can run it.
pub fn lower(
    pattern: &Pattern,
    flags: Flags,
    data: &dyn UnicodeData,
    encoding: Encoding,
) -> Option<Hir> {
    if !is_regular(&pattern.node) {
        return None;
    }
    let lowerer = Lowerer {
        flags,
        data,
        encoding,
        names: &pattern.names,
    };
    let body = lowerer.node(&pattern.node)?;
    let mut has_looks = false;
    body.visit_looks(&mut |_| has_looks = true);
    // A match never starts inside a surrogate pair in Unicode mode. Patterns that start by
    // consuming a character cannot (half a pair is never a whole character), but an assertion
    // or an empty match could.
    let guard = encoding == Encoding::Utf16
        && flags.unicode_mode()
        && (has_looks || body.minimum_len() == Some(0));
    Some(if guard {
        Hir::Concat(vec![Hir::Look(Look::NotInsidePair), body])
    } else {
        body
    })
}

impl Lowerer<'_> {
    fn node(&self, node: &Node) -> Option<Hir> {
        Some(match node {
            Node::Empty => Hir::Empty,
            Node::Char(c) => self.set(&self.char_set(*c)),
            Node::Any => {
                let mut set = CodePointClass::new([(0, self.max())]);
                if !self.flags.dot_all {
                    let mut terminators =
                        CodePointClass::new([(0x0A, 0x0A), (0x0D, 0x0D), (0x2028, 0x2029)]);
                    terminators.negate();
                    set.intersect(&terminators);
                }
                self.set(&set)
            }
            Node::Class {
                set,
                negate,
                strings,
            } => self.class(set, *negate, strings),
            Node::Seq(items) => concat(items.iter().map(|n| self.node(n)).collect::<Option<_>>()?),
            Node::Alt(items) => {
                alternation(items.iter().map(|n| self.node(n)).collect::<Option<_>>()?)
            }
            Node::Start => Hir::Look(if self.flags.multiline {
                Look::StartLineEs
            } else {
                Look::Start
            }),
            Node::End => Hir::Look(if self.flags.multiline {
                Look::EndLineEs
            } else {
                Look::End
            }),
            Node::InputStart => Hir::Look(Look::Start),
            Node::InputEnd => Hir::Look(Look::End),
            Node::WordBoundary(negate) => {
                let fold = self.flags.unicode_mode() && self.flags.ignore_case;
                Hir::Look(match (fold, negate) {
                    (true, false) => Look::WordFoldEs,
                    (true, true) => Look::WordFoldEsNegate,
                    (false, false) => Look::WordAscii,
                    (false, true) => Look::WordAsciiNegate,
                })
            }
            Node::Group(body, index) => Hir::Capture {
                index: u32::try_from(*index).ok()?,
                name: self
                    .names
                    .get(index.checked_sub(1)?)
                    .cloned()
                    .flatten()
                    .map(String::into_boxed_str),
                sub: Box::new(self.node(body)?),
            },
            Node::NonCapture(body) => self.node(body)?,
            Node::Modified(body, mods) => Lowerer {
                flags: mods.flags(self.flags),
                ..*self
            }
            .node(body)?,
            Node::Repeat(body, min, max, greedy, first, count) => {
                let sub = self.node(body)?;
                if sub.minimum_len() == Some(0) && *max != Some(*min) {
                    return None;
                }
                let sub = if *count > 0 {
                    Hir::Concat(vec![
                        Hir::Clear {
                            first: u32::try_from(*first).ok()?,
                            last: u32::try_from(first + count - 1).ok()?,
                        },
                        sub,
                    ])
                } else {
                    sub
                };
                Hir::Repetition {
                    min: *min,
                    max: *max,
                    greedy: *greedy,
                    sub: Box::new(sub),
                }
            }
            Node::BackRef(_) | Node::Look(..) => return None,
        })
    }

    /// A class: its strings (longest first, as the parser sorted them), then one character.
    fn class(&self, set: &CharSet, negate: bool, strings: &[Vec<u32>]) -> Hir {
        let mut class = self.class_set(set);
        if negate {
            class.negate();
            class.intersect(&CodePointClass::new([(0, self.max())]));
        }
        let single = self.set(&class);
        if strings.is_empty() {
            return single;
        }
        let mut alternatives: Vec<Hir> = strings
            .iter()
            .map(|s| concat(s.iter().map(|&c| self.set(&self.char_set(c))).collect()))
            .collect();
        alternatives.push(single);
        Hir::Alternation(alternatives)
    }

    /// The largest character: a code point in Unicode mode, else a code unit.
    const fn max(&self) -> u32 {
        if self.flags.unicode_mode() {
            0x10_FFFF
        } else {
            0xFFFF
        }
    }

    /// The characters equal to `c` (under `Canonicalize` when case-insensitive).
    fn char_set(&self, c: u32) -> CodePointClass {
        if !self.flags.ignore_case {
            return CodePointClass::new([(c, c)]);
        }
        let unicode = self.flags.unicode_mode();
        let k = self.data.canonicalize(c, unicode);
        let mut members = vec![(c, c), (k, k)];
        members.extend(
            self.data
                .canonical_inverse(k, unicode)
                .iter()
                .map(|&x| (x, x)),
        );
        let mut set = CodePointClass::new(members);
        // `k` itself is equal to `c` only when it canonicalizes to itself.
        if k != c && self.data.canonicalize(k, unicode) != k {
            let mut without = CodePointClass::new([(k, k)]);
            without.negate();
            set.intersect(&without);
        }
        set
    }

    /// A parsed class's characters, closed under `Canonicalize` when case-insensitive: every
    /// character equal to a member.
    fn class_set(&self, set: &CharSet) -> CodePointClass {
        let mut class = CodePointClass::new(set.ranges.iter().copied());
        if !self.flags.ignore_case {
            return class;
        }
        let unicode = self.flags.unicode_mode();
        let mut added = Vec::new();
        for &c in self.data.case_varying(unicode) {
            if class.contains(c) {
                continue;
            }
            let k = self.data.canonicalize(c, unicode);
            if class.contains(k)
                || self
                    .data
                    .canonical_inverse(k, unicode)
                    .iter()
                    .any(|&x| class.contains(x))
            {
                added.push((c, c));
            }
        }
        if !added.is_empty() {
            class.union(&CodePointClass::new(added));
        }
        class
    }

    /// One character of `set`, as code units.
    fn set(&self, set: &CodePointClass) -> Hir {
        let units = |lo: u32, hi: u32| -> UnitClass {
            let mut part = set.clone();
            part.intersect(&CodePointClass::new([(lo, hi)]));
            UnitClass::new(part.ranges().iter().map(|&(a, b)| (unit(a), unit(b))))
        };
        let class = |c: UnitClass| Hir::Class(Class::Units(c));
        match self.encoding {
            Encoding::Latin1 => class(units(0, 0xFF)),
            Encoding::Utf16 if !self.flags.unicode_mode() => class(units(0, 0xFFFF)),
            Encoding::Utf16 => {
                let mut alternatives = Vec::new();
                let mut bmp = units(0, 0xD7FF);
                bmp.union(&units(0xE000, 0xFFFF));
                if !bmp.is_empty() {
                    alternatives.push(class(bmp));
                }
                alternatives.extend(pairs(set));
                let high = units(0xD800, 0xDBFF);
                if !high.is_empty() {
                    alternatives.push(Hir::Concat(vec![
                        class(high),
                        Hir::Look(Look::NotBeforeLowSurrogate),
                    ]));
                }
                let low = units(0xDC00, 0xDFFF);
                if !low.is_empty() {
                    alternatives.push(Hir::Concat(vec![
                        Hir::Look(Look::NotAfterHighSurrogate),
                        class(low),
                    ]));
                }
                match alternatives.len() {
                    0 => Hir::fail(),
                    1 => alternatives.pop().unwrap_or_else(Hir::fail),
                    _ => Hir::Alternation(alternatives),
                }
            }
        }
    }
}

/// A concatenation the NFA compiler accepts: none is empty, one is itself.
fn concat(mut items: Vec<Hir>) -> Hir {
    match items.len() {
        0 => Hir::Empty,
        1 => items.pop().unwrap_or(Hir::Empty),
        _ => Hir::Concat(items),
    }
}

/// An alternation the NFA compiler accepts: none never matches, one is itself.
fn alternation(mut items: Vec<Hir>) -> Hir {
    match items.len() {
        0 => Hir::fail(),
        1 => items.pop().unwrap_or_else(Hir::fail),
        _ => Hir::Alternation(items),
    }
}

fn unit(c: u32) -> u16 {
    u16::try_from(c).unwrap_or(u16::MAX)
}

/// The supplementary characters of `set` as surrogate pairs: high surrogates with the same set
/// of low surrogates share one alternative.
fn pairs(set: &CodePointClass) -> Vec<Hir> {
    let mut groups: Vec<(UnitClass, Vec<(u16, u16)>)> = Vec::new();
    let ranges: Vec<(u32, u32)> = set
        .ranges()
        .iter()
        .filter(|&&(_, b)| b >= 0x1_0000)
        .map(|&(a, b)| (a.max(0x1_0000), b))
        .collect();
    if ranges.is_empty() {
        return Vec::new();
    }
    let first_high = (ranges[0].0 - 0x1_0000) >> 10;
    let last_high = (ranges[ranges.len() - 1].1 - 0x1_0000) >> 10;
    let mut i = 0;
    for high in first_high..=last_high {
        let base = 0x1_0000 + (high << 10);
        let top = base + 0x3FF;
        while i < ranges.len() && ranges[i].1 < base {
            i += 1;
        }
        let mut lows = Vec::new();
        let mut j = i;
        while j < ranges.len() && ranges[j].0 <= top {
            let (a, b) = (ranges[j].0.max(base), ranges[j].1.min(top));
            lows.push((unit(0xDC00 + a - base), unit(0xDC00 + b - base)));
            j += 1;
        }
        if lows.is_empty() {
            continue;
        }
        let high_unit = unit(0xD800 + high);
        match groups.last_mut() {
            Some((highs, last_lows)) if *last_lows == lows => {
                highs.union(&UnitClass::new([(high_unit, high_unit)]));
            }
            _ => groups.push((UnitClass::new([(high_unit, high_unit)]), lows)),
        }
    }
    groups
        .into_iter()
        .map(|(highs, lows)| {
            Hir::Concat(vec![
                Hir::Class(Class::Units(highs)),
                Hir::Class(Class::Units(UnitClass::new(lows))),
            ])
        })
        .collect()
}
