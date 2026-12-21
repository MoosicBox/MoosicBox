//! A backtracking matcher following the specification's continuation semantics, for the
//! patterns the automata cannot run (back references and lookaround).

use super::UnicodeData;
use super::parse::{CharSet, Modifiers, Node, Pattern};
use crate::look::is_line_terminator;
use crate::unit::Unit;

/// Matching options.
#[derive(Debug, Clone, Copy, Default)]
#[allow(clippy::struct_excessive_bools)] // Independent flags.
pub struct MatchFlags {
    /// `u` or `v`.
    pub unicode: bool,
    /// `i`
    pub ignore_case: bool,
    /// `m`
    pub multiline: bool,
    /// `s`
    pub dot_all: bool,
}

use super::MatchError;

const MAX_DEPTH: u32 = 6000;
const MAX_STEPS: u64 = 200_000_000;

/// Capture positions: `caps[0]` is the whole match.
pub type Captures = Vec<Option<(usize, usize)>>;

struct M<'a, U: Unit> {
    input: &'a [U],
    data: &'a dyn UnicodeData,
    f: MatchFlags,
    caps: Captures,
    depth: u32,
    steps: u64,
    /// The most steps this match may take.
    limit: u64,
    error: Option<MatchError>,
}

type K<'k, 'a, U> = &'k mut dyn FnMut(&mut M<'a, U>, usize) -> bool;

impl<'a, U: Unit> M<'a, U> {
    fn canon(&self, c: u32) -> u32 {
        if !self.f.ignore_case {
            return c;
        }
        self.data.canonicalize(c, self.f.unicode)
    }

    fn unit(&self, i: usize) -> u32 {
        u32::from(self.input[i].get())
    }

    /// Reads one character forward (`dir` true) or backward from `pos`.
    fn read(&self, pos: usize, forward: bool) -> Option<(u32, usize)> {
        let u = self.input;
        if forward {
            if pos >= u.len() {
                return None;
            }
            let a = self.unit(pos);
            if self.f.unicode
                && (0xD800..0xDC00).contains(&a)
                && let Some(b) = u.get(pos + 1).map(|b| u32::from(b.get()))
                && (0xDC00..0xE000).contains(&b)
            {
                return Some((0x1_0000 + ((a - 0xD800) << 10) + (b - 0xDC00), pos + 2));
            }
            Some((a, pos + 1))
        } else {
            if pos == 0 {
                return None;
            }
            let b = self.unit(pos - 1);
            if self.f.unicode
                && (0xDC00..0xE000).contains(&b)
                && pos >= 2
                && (0xD800..0xDC00).contains(&self.unit(pos - 2))
            {
                let a = self.unit(pos - 2);
                return Some((0x1_0000 + ((a - 0xD800) << 10) + (b - 0xDC00), pos - 2));
            }
            Some((b, pos - 1))
        }
    }

    fn class_has(&self, set: &CharSet, c: u32) -> bool {
        if set.contains(c) {
            return true;
        }
        if !self.f.ignore_case {
            return false;
        }
        let k = self.canon(c);
        if set.contains(k) {
            return true;
        }
        self.data
            .canonical_inverse(k, self.f.unicode)
            .iter()
            .any(|&x| set.contains(x))
    }

    fn is_word(&self, pos: isize) -> bool {
        if pos < 0 {
            return false;
        }
        let Some(c) = self
            .input
            .get(usize::try_from(pos).unwrap_or(usize::MAX))
            .map(|c| u32::from(c.get()))
        else {
            return false;
        };
        let ascii = (0x30..=0x39).contains(&c)
            || (0x41..=0x5A).contains(&c)
            || (0x61..=0x7A).contains(&c)
            || c == 0x5F;
        ascii || (self.f.unicode && self.f.ignore_case && (c == 0x017F || c == 0x212A))
    }

    fn single(&self, node: &Node, pos: usize, forward: bool) -> Option<usize> {
        let (c, next) = self.read(pos, forward)?;
        let ok = match node {
            Node::Char(x) => self.canon(c) == self.canon(*x),
            Node::Any => self.f.dot_all || !is_line_terminator(c),
            Node::Class { set, negate, .. } => self.class_has(set, c) != *negate,
            _ => false,
        };
        ok.then_some(next)
    }

    const fn tick(&mut self) -> bool {
        self.steps += 1;
        if self.steps > self.limit {
            self.error = Some(MatchError::TooComplex);
            return false;
        }
        true
    }

    #[allow(clippy::too_many_lines)] // One arm per node kind.
    fn m(&mut self, node: &Node, pos: usize, forward: bool, k: K<'_, 'a, U>) -> bool {
        if self.error.is_some() || !self.tick() {
            return false;
        }
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.error = Some(MatchError::TooComplex);
            self.depth -= 1;
            return false;
        }
        let r = match node {
            Node::Empty => k(self, pos),
            Node::Char(_) | Node::Any => {
                self.single(node, pos, forward).is_some_and(|p| k(self, p))
            }
            Node::Class { strings, .. } => {
                // Strings of a `v`-mode class are tried first, longest first.
                let mut done = false;
                for s in strings {
                    let mut p = pos;
                    let mut ok = true;
                    let seq: Vec<u32> = if forward {
                        s.clone()
                    } else {
                        s.iter().rev().copied().collect()
                    };
                    for &want in &seq {
                        match self.read(p, forward) {
                            Some((c, n)) if self.canon(c) == self.canon(want) => p = n,
                            _ => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && k(self, p) {
                        done = true;
                        break;
                    }
                }
                done || self.single(node, pos, forward).is_some_and(|p| k(self, p))
            }
            Node::Seq(items) => self.seq(items, 0, pos, forward, k),
            Node::Alt(alts) => {
                let saved = self.caps.clone();
                let mut ok = false;
                for a in alts {
                    if self.m(a, pos, forward, k) {
                        ok = true;
                        break;
                    }
                    self.caps.clone_from(&saved);
                    if self.error.is_some() {
                        break;
                    }
                }
                ok
            }
            Node::Start => {
                let ok = pos == 0 || (self.f.multiline && is_line_terminator(self.unit(pos - 1)));
                ok && k(self, pos)
            }
            Node::End => {
                let ok = pos == self.input.len()
                    || (self.f.multiline && is_line_terminator(self.unit(pos)));
                ok && k(self, pos)
            }
            Node::InputStart => pos == 0 && k(self, pos),
            Node::InputEnd => pos == self.input.len() && k(self, pos),
            Node::WordBoundary(negate) => {
                let p = isize::try_from(pos).unwrap_or(isize::MAX);
                let b = self.is_word(p - 1) != self.is_word(p);
                (b != *negate) && k(self, pos)
            }
            Node::Group(body, idx) => {
                let idx = *idx;
                let start = pos;
                self.m(body, pos, forward, &mut |s: &mut M<'a, U>, p2: usize| {
                    let old = s.caps[idx];
                    s.caps[idx] = Some(if forward { (start, p2) } else { (p2, start) });
                    if k(s, p2) {
                        true
                    } else {
                        s.caps[idx] = old;
                        false
                    }
                })
            }
            Node::NonCapture(body) => self.m(body, pos, forward, k),
            Node::Modified(body, mods) => {
                let outer = self.f;
                self.f.ignore_case = mods.apply(Modifiers::I, outer.ignore_case);
                self.f.multiline = mods.apply(Modifiers::M, outer.multiline);
                self.f.dot_all = mods.apply(Modifiers::S, outer.dot_all);
                let r = self.m(body, pos, forward, &mut |s: &mut M<'a, U>, p2: usize| {
                    let inner = s.f;
                    s.f = outer;
                    let ok = k(s, p2);
                    s.f = inner;
                    ok
                });
                self.f = outer;
                r
            }
            Node::Look(body, behind, negate) => {
                let saved = self.caps.clone();
                let matched = self.m(body, pos, !*behind, &mut |_: &mut M<'a, U>, _| true);
                if self.error.is_some() {
                    false
                } else if *negate {
                    self.caps = saved;
                    !matched && k(self, pos)
                } else if matched {
                    if k(self, pos) {
                        true
                    } else {
                        self.caps = saved;
                        false
                    }
                } else {
                    self.caps = saved;
                    false
                }
            }
            Node::BackRef(groups) => {
                let cap = groups
                    .iter()
                    .find_map(|&g| self.caps.get(g).copied().flatten());
                match cap {
                    None => k(self, pos),
                    Some((s, e)) => {
                        let len = e - s;
                        if forward {
                            if pos + len > self.input.len() {
                                false
                            } else {
                                let ok = (0..len).all(|i| {
                                    self.canon(self.unit(s + i)) == self.canon(self.unit(pos + i))
                                });
                                ok && k(self, pos + len)
                            }
                        } else if pos < len {
                            false
                        } else {
                            let start = pos - len;
                            let ok = (0..len).all(|i| {
                                self.canon(self.unit(s + i)) == self.canon(self.unit(start + i))
                            });
                            ok && k(self, start)
                        }
                    }
                }
            }
            Node::Repeat(body, min, max, greedy, cs, cc) => {
                if *cc == 0
                    && matches!(**body, Node::Char(_) | Node::Any | Node::Class { .. })
                    && !matches!(&**body, Node::Class { strings, .. } if !strings.is_empty())
                {
                    self.simple_repeat(body, *min, *max, *greedy, pos, forward, k)
                } else {
                    self.repeat(body, *min, *max, *greedy, *cs, *cc, pos, forward, k)
                }
            }
        };
        self.depth -= 1;
        r
    }

    fn seq(
        &mut self,
        items: &[Node],
        i: usize,
        pos: usize,
        forward: bool,
        k: K<'_, 'a, U>,
    ) -> bool {
        if i == items.len() {
            return k(self, pos);
        }
        let idx = if forward { i } else { items.len() - 1 - i };
        // Consume runs of simple characters without recursion.
        if let Node::Char(_) | Node::Any = &items[idx] {
            match self.single(&items[idx], pos, forward) {
                Some(p) => return self.seq(items, i + 1, p, forward, k),
                None => return false,
            }
        }
        self.m(
            &items[idx],
            pos,
            forward,
            &mut |s: &mut M<'a, U>, p: usize| s.seq(items, i + 1, p, forward, k),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn simple_repeat(
        &mut self,
        body: &Node,
        min: u32,
        max: Option<u32>,
        greedy: bool,
        pos: usize,
        forward: bool,
        k: K<'_, 'a, U>,
    ) -> bool {
        let mut positions = vec![pos];
        let limit = max.unwrap_or(u32::MAX);
        let mut p = pos;
        if greedy {
            while (positions.len() as u64) <= u64::from(limit) {
                match self.single(body, p, forward) {
                    Some(n) => {
                        p = n;
                        positions.push(n);
                    }
                    None => break,
                }
            }
            let count = positions.len() - 1;
            if (count as u64) < u64::from(min) {
                return false;
            }
            for n in (min as usize..=count).rev() {
                if !self.tick() {
                    return false;
                }
                if k(self, positions[n]) {
                    return true;
                }
                if self.error.is_some() {
                    return false;
                }
            }
            false
        } else {
            let mut n: u64 = 0;
            loop {
                if n >= u64::from(min) {
                    if !self.tick() {
                        return false;
                    }
                    if k(self, p) {
                        return true;
                    }
                    if self.error.is_some() {
                        return false;
                    }
                }
                if n >= u64::from(limit) {
                    return false;
                }
                match self.single(body, p, forward) {
                    Some(next) => {
                        p = next;
                        n += 1;
                    }
                    None => return false,
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat(
        &mut self,
        body: &Node,
        min: u32,
        max: Option<u32>,
        greedy: bool,
        cs: usize,
        cc: usize,
        pos: usize,
        forward: bool,
        k: K<'_, 'a, U>,
    ) -> bool {
        if max == Some(0) {
            return k(self, pos);
        }
        let saved = self.caps.clone();
        if min > 0 {
            return self.repeat_once(body, min, max, greedy, cs, cc, pos, forward, &saved, k);
        }
        if greedy {
            if self.repeat_once(body, min, max, greedy, cs, cc, pos, forward, &saved, k) {
                return true;
            }
            if self.error.is_some() {
                return false;
            }
            k(self, pos)
        } else {
            if k(self, pos) {
                return true;
            }
            if self.error.is_some() {
                return false;
            }
            self.repeat_once(body, min, max, greedy, cs, cc, pos, forward, &saved, k)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat_once(
        &mut self,
        body: &Node,
        min: u32,
        max: Option<u32>,
        greedy: bool,
        cs: usize,
        cc: usize,
        pos: usize,
        forward: bool,
        saved: &Captures,
        k: K<'_, 'a, U>,
    ) -> bool {
        for c in &mut self.caps[cs..cs + cc] {
            *c = None;
        }
        let r = self.m(body, pos, forward, &mut |s2: &mut M<'a, U>, p2: usize| {
            if min == 0 && p2 == pos {
                return false;
            }
            let nmin = min.saturating_sub(1);
            let nmax = max.map(|m| m - 1);
            s2.repeat(body, nmin, nmax, greedy, cs, cc, p2, forward, k)
        });
        if !r {
            self.caps.clone_from(saved);
        }
        r
    }
}

/// Attempts a match starting exactly at `start`.
///
/// # Errors
///
/// * The pattern is too complex for the backtracking budget.
#[cfg(test)]
pub fn match_at<U: Unit>(
    p: &Pattern,
    data: &dyn UnicodeData,
    input: &[U],
    start: usize,
    f: MatchFlags,
) -> Result<Option<Captures>, MatchError> {
    let mut budget = MAX_STEPS;
    match_at_budget(p, data, input, start, f, &mut budget)
}

/// [`match_at`] within `budget` steps, which it reduces by the steps it took.
///
/// # Errors
///
/// * The budget (or the recursion limit) ran out.
pub fn match_at_budget<U: Unit>(
    p: &Pattern,
    data: &dyn UnicodeData,
    input: &[U],
    start: usize,
    f: MatchFlags,
    budget: &mut u64,
) -> Result<Option<Captures>, MatchError> {
    let mut m = M {
        input,
        data,
        f,
        caps: vec![None; p.groups + 1],
        depth: 0,
        steps: 0,
        limit: (*budget).min(MAX_STEPS),
        error: None,
    };
    let mut end = None;
    let ok = m.m(&p.node, start, true, &mut |_, e| {
        end = Some(e);
        true
    });
    if let Some(e) = m.error {
        return Err(e);
    }
    if !ok {
        *budget = budget.saturating_sub(m.steps);
        return Ok(None);
    }
    *budget = budget.saturating_sub(m.steps);
    let mut caps = m.caps;
    caps[0] = Some((start, end.unwrap_or(start)));
    Ok(Some(caps))
}
