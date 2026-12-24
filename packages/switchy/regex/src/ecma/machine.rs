//! The backtracking matcher: a pattern compiled to a small instruction list, run with an
//! explicit stack.
//!
//! It finds exactly what the specification's continuation semantics find (`reference.rs`, the
//! specification written out, is what the tests hold it against), without recursion, closures
//! or copies of the capture groups:
//!
//! * a choice pushes where to go on if what follows fails, and every register (group bound,
//!   loop counter) written while a choice is pending pushes its old value, so going back
//!   restores the groups;
//! * characters are classified once, when the pattern is compiled: case variants included, a
//!   class is a bitmap for units below 256 (ranges above);
//! * a repeated single character is one instruction. It knows the units what follows it can
//!   start with, so it only stops where the rest has a chance, and pushes no choice at all when
//!   the repeated characters and what follows are disjoint;
//! * a search only tries positions holding a unit the pattern can start with, and a pattern
//!   anchored at the input's start tries one position.
//!
//! Every choice taken back, loop iteration and sixteen characters scanned is a step, charged
//! against the caller's budget.

use std::sync::Arc;

use super::parse::{CharSet, Node, Pattern};
use super::{Captures, Flags, MatchError, UnicodeData, is_high, is_low};
use crate::look::is_line_terminator;
use crate::unit::Unit;

/// A register no value was written to (a group that did not take part).
const UNSET: u32 = u32::MAX;

/// The most stack entries one match may hold (12 bytes each).
const MAX_STACK: usize = 1 << 21;

/// Stack entries and registers kept on the machine stack before a match allocates.
const INLINE_STACK: usize = 48;
const INLINE_REGS: usize = 32;

/// How far [`Compiler::first`] looks for the units a loop's continuation can start with, and
/// the pattern itself.
const PEEK_FUEL: u32 = 24;
const START_FUEL: u32 = 1024;

/// A test of one character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Atom {
    /// This character.
    Char(u32),
    /// Either of two characters (a letter's cases).
    Pair(u32, u32),
    /// A member of `sets[_]`.
    Set(u32),
    /// `.` without the `s` flag.
    Dot,
    /// Every character.
    All,
}

/// A character class.
#[derive(Debug, PartialEq, Eq)]
struct Set {
    /// Members below 256, with case variants and negation applied.
    low: [u64; 4],
    /// How characters from 256 on are decided.
    high: High,
}

#[derive(Debug, PartialEq, Eq)]
enum High {
    /// None (`false`) or all (`true`) of them are members.
    All(bool),
    /// The class as written: its ranges, whether it is negated, and `Canonicalize`'s mode when
    /// it is case-insensitive.
    Ranges {
        set: CharSet,
        negate: bool,
        fold: Option<bool>,
    },
}

/// The units (and the end of the input) an instruction can go on at: anything else cannot
/// match, so there is no point in trying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct First {
    low: [u64; 4],
    /// Some unit from 256 on.
    high: bool,
    /// The end of the input.
    end: bool,
}

impl First {
    const NONE: Self = Self {
        low: [0; 4],
        high: false,
        end: false,
    };
    const ANY: Self = Self {
        low: [u64::MAX; 4],
        high: true,
        end: true,
    };

    fn add(&mut self, other: &Self) {
        for (a, b) in self.low.iter_mut().zip(other.low) {
            *a |= b;
        }
        self.high |= other.high;
        self.end |= other.end;
    }

    const fn insert(&mut self, c: u32) {
        if c < 256 {
            self.low[(c >> 6) as usize] |= 1 << (c & 63);
        } else {
            self.high = true;
        }
    }

    fn disjoint(&self, other: &Self) -> bool {
        !(self.high && other.high) && self.low.iter().zip(other.low).all(|(a, b)| a & b == 0)
    }

    /// Whether a match can go on at `pos`.
    #[inline]
    fn admits<U: Unit>(&self, haystack: &[U], pos: usize) -> bool {
        haystack.get(pos).map_or(self.end, |u| {
            let u = u.get();
            if u < 256 {
                self.low[usize::from(u >> 6)] >> (u & 63) & 1 != 0
            } else {
                self.high
            }
        })
    }
}

/// A repeated single character.
#[derive(Debug)]
struct Run {
    atom: Atom,
    min: u32,
    max: u32,
    back: bool,
    /// Where what follows can start (`ANY` when unknown).
    next: First,
    /// No repeated character can start what follows: only the longest run can work.
    possessive: bool,
}

/// A repeated group with a counter.
#[derive(Debug)]
struct Loop {
    min: u32,
    max: u32,
    greedy: bool,
    /// The iterations begun; the register after it holds where the current one began.
    reg: u32,
    exit: u32,
}

/// A lookaround.
#[derive(Debug)]
struct Look {
    negate: bool,
    /// The stack's height when it began; the register after it holds the position.
    reg: u32,
    /// Where matching goes on.
    next: u32,
}

/// A back reference.
#[derive(Debug)]
struct BackRef {
    groups: Arc<[usize]>,
    back: bool,
    /// `Canonicalize`'s mode when case-insensitive.
    fold: Option<bool>,
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Char(u32),
    One(Atom),
    /// One character, reading backward (in lookbehind).
    OneBack(Atom),
    /// `runs[_]`, as many as possible first.
    Greedy(u32),
    /// `runs[_]`, as few as possible first.
    Lazy(u32),
    /// Goes on; if that fails, at the target.
    Split(u32),
    /// Goes to the target; if that fails, goes on.
    Prefer(u32),
    Jump(u32),
    /// Writes the position to a group bound.
    Save(u32),
    /// Unsets registers `.0..=.1` (a quantifier clears its groups at each iteration).
    Clear(u32, u32),
    /// Writes the position to a loop's register.
    Mark(u32),
    /// Fails if the iteration that began at the register's position is empty.
    Moved(u32),
    /// Zeroes a loop's counter.
    Count(u32),
    /// Decides whether `loops[_]` iterates again.
    Loop(u32),
    /// Begins an iteration of `loops[_]`.
    Enter(u32),
    /// Ends an iteration of `loops[_]`, and decides whether it iterates again.
    Again(u32, u32),
    Look(u32),
    LookEnd(u32),
    BackRef(u32),
    LineStart,
    LineEnd,
    InputStart,
    InputEnd,
    /// `\b`, or `\B` when negated; with the case-insensitive Unicode word characters or not.
    Word {
        negate: bool,
        fold: bool,
    },
    Match,
}

/// A compiled pattern.
#[derive(Debug)]
pub struct Machine {
    ops: Vec<Op>,
    sets: Vec<Set>,
    runs: Vec<Run>,
    loops: Vec<Loop>,
    looks: Vec<Look>,
    refs: Vec<BackRef>,
    /// Registers: two per group (group 0 included), then the loops' and lookarounds'.
    regs: usize,
    groups: usize,
    /// Where a match can start; `None` when nowhere can be ruled out.
    start: Option<Box<First>>,
    /// Whether a match can only start at the start of the input.
    anchored: bool,
    /// The bytes all of this takes.
    memory: usize,
}

/// `value` as an instruction operand (a pattern's length bounds every index).
fn index(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(UNSET)
}

struct Compiler<'a> {
    data: &'a dyn UnicodeData,
    code: Machine,
    /// Classes already compiled: as written, negated or not, `Canonicalize`'s mode when
    /// case-insensitive, and the set (patterns repeat `\d` and `\s`).
    classes: Vec<(&'a CharSet, bool, Option<bool>, Atom)>,
}

impl Machine {
    /// Compiles `pattern`.
    pub fn new(pattern: &Pattern, flags: Flags, data: &dyn UnicodeData) -> Self {
        let mut compiler = Compiler {
            data,
            classes: Vec::new(),
            code: Self {
                ops: Vec::with_capacity(16),
                sets: Vec::new(),
                runs: Vec::new(),
                loops: Vec::new(),
                looks: Vec::new(),
                refs: Vec::new(),
                regs: 2 * (pattern.groups + 1),
                groups: pattern.groups,
                start: None,
                anchored: anchored(&pattern.node, flags),
                memory: 0,
            },
        };
        compiler.node(&pattern.node, flags, false);
        compiler.op(Op::Match);
        compiler.look_ahead();
        compiler.code.memory = compiler.code.measure();
        compiler.code
    }

    /// The bytes the compiled pattern takes.
    pub const fn memory(&self) -> usize {
        self.memory
    }

    fn measure(&self) -> usize {
        let ranges: usize = self
            .sets
            .iter()
            .map(|set| match &set.high {
                High::Ranges { set, .. } => set.ranges.capacity() * size_of::<(u32, u32)>(),
                High::All(_) => 0,
            })
            .sum();
        size_of::<Self>()
            + self.ops.capacity() * size_of::<Op>()
            + self.sets.capacity() * size_of::<Set>()
            + ranges
            + self.runs.capacity() * size_of::<Run>()
            + self.loops.capacity() * size_of::<Loop>()
            + self.looks.capacity() * size_of::<Look>()
            + self.refs.capacity() * size_of::<BackRef>()
    }

    /// Whether a match can only start at the start of the input.
    pub const fn is_anchored(&self) -> bool {
        self.anchored
    }
}

/// Whether every match of `node` starts at the start of the input.
fn anchored(node: &Node, flags: Flags) -> bool {
    match node {
        Node::InputStart => true,
        Node::Start => !flags.multiline,
        Node::Group(body, _) | Node::NonCapture(body) => anchored(body, flags),
        Node::Modified(body, mods) => anchored(body, mods.flags(flags)),
        Node::Alt(items) => !items.is_empty() && items.iter().all(|n| anchored(n, flags)),
        Node::Seq(items) => items.first().is_some_and(|n| anchored(n, flags)),
        Node::Repeat(body, min, ..) => *min > 0 && anchored(body, flags),
        _ => false,
    }
}

/// Whether `node` could match without consuming a character.
fn can_be_empty(node: &Node) -> bool {
    match node {
        Node::Char(_) | Node::Any => false,
        Node::Class { strings, .. } => strings.iter().any(Vec::is_empty),
        Node::Seq(items) => items.iter().all(can_be_empty),
        Node::Alt(items) => items.iter().any(can_be_empty),
        Node::Group(body, _) | Node::NonCapture(body) | Node::Modified(body, _) => {
            can_be_empty(body)
        }
        Node::Repeat(body, min, ..) => *min == 0 || can_be_empty(body),
        _ => true,
    }
}

impl<'a> Compiler<'a> {
    fn op(&mut self, op: Op) -> usize {
        self.code.ops.push(op);
        self.code.ops.len() - 1
    }

    fn here(&self) -> u32 {
        index(self.code.ops.len())
    }

    /// Two more registers.
    fn registers(&mut self) -> u32 {
        let reg = index(self.code.regs);
        self.code.regs += 2;
        reg
    }

    #[allow(clippy::too_many_lines)] // One arm per node kind.
    fn node(&mut self, node: &'a Node, flags: Flags, back: bool) {
        match node {
            Node::Empty => {}
            Node::Char(_) | Node::Any => {
                let atom = self.atom(node, flags);
                self.one(atom, back);
            }
            Node::Class { strings, .. } => {
                // Strings of a `v`-mode class are tried first, longest first.
                let mut jumps = Vec::with_capacity(strings.len());
                for string in strings {
                    let split = self.op(Op::Split(0));
                    let mut push = |c: u32| {
                        let atom = self.char(c, flags);
                        self.one(atom, back);
                    };
                    if back {
                        string.iter().rev().for_each(|&c| push(c));
                    } else {
                        for &c in string {
                            push(c);
                        }
                    }
                    jumps.push(self.op(Op::Jump(0)));
                    self.code.ops[split] = Op::Split(self.here());
                }
                let atom = self.atom(node, flags);
                self.one(atom, back);
                self.land(&jumps);
            }
            Node::Seq(items) => {
                for i in 0..items.len() {
                    let at = if back { items.len() - 1 - i } else { i };
                    self.node(&items[at], flags, back);
                }
            }
            Node::Alt(items) => {
                let mut jumps = Vec::with_capacity(items.len());
                for (i, item) in items.iter().enumerate() {
                    if i + 1 == items.len() {
                        self.node(item, flags, back);
                    } else {
                        let split = self.op(Op::Split(0));
                        self.node(item, flags, back);
                        jumps.push(self.op(Op::Jump(0)));
                        self.code.ops[split] = Op::Split(self.here());
                    }
                }
                self.land(&jumps);
            }
            Node::Start => {
                self.op(if flags.multiline {
                    Op::LineStart
                } else {
                    Op::InputStart
                });
            }
            Node::End => {
                self.op(if flags.multiline {
                    Op::LineEnd
                } else {
                    Op::InputEnd
                });
            }
            Node::InputStart => {
                self.op(Op::InputStart);
            }
            Node::InputEnd => {
                self.op(Op::InputEnd);
            }
            Node::WordBoundary(negate) => {
                self.op(Op::Word {
                    negate: *negate,
                    fold: flags.unicode_mode() && flags.ignore_case,
                });
            }
            // A group is unset when it is entered again (its quantifier cleared it), and one
            // with a single bound counts as unset, so the bounds are written directly.
            Node::Group(body, group) => {
                let (enter, leave) = if back {
                    (2 * group + 1, 2 * group)
                } else {
                    (2 * group, 2 * group + 1)
                };
                self.op(Op::Save(index(enter)));
                self.node(body, flags, back);
                self.op(Op::Save(index(leave)));
            }
            Node::NonCapture(body) => self.node(body, flags, back),
            Node::Modified(body, mods) => self.node(body, mods.flags(flags), back),
            Node::Look(body, behind, negate) => {
                let look = index(self.code.looks.len());
                let reg = self.registers();
                self.code.looks.push(Look {
                    negate: *negate,
                    reg,
                    next: 0,
                });
                self.op(Op::Look(look));
                self.node(body, flags, *behind);
                self.op(Op::LookEnd(look));
                self.code.looks[look as usize].next = self.here();
            }
            Node::BackRef(groups) => {
                let at = index(self.code.refs.len());
                self.code.refs.push(BackRef {
                    groups: groups.clone(),
                    back,
                    fold: flags.ignore_case.then_some(flags.unicode_mode()),
                });
                self.op(Op::BackRef(at));
            }
            Node::Repeat(body, min, max, greedy, first, count) => {
                self.repeat(body, (*min, *max), *greedy, (*first, *count), flags, back);
            }
        }
    }

    /// Points `jumps` here.
    fn land(&mut self, jumps: &[usize]) {
        let here = self.here();
        for &at in jumps {
            self.code.ops[at] = Op::Jump(here);
        }
    }

    fn one(&mut self, atom: Atom, back: bool) {
        self.op(match (atom, back) {
            (Atom::Char(c), false) => Op::Char(c),
            (_, false) => Op::One(atom),
            (_, true) => Op::OneBack(atom),
        });
    }

    fn repeat(
        &mut self,
        body: &'a Node,
        (min, max): (u32, Option<u32>),
        greedy: bool,
        (first, count): (usize, usize),
        flags: Flags,
        back: bool,
    ) {
        if max == Some(0) {
            return;
        }
        let max = max.unwrap_or(UNSET);
        let mut single = body;
        while let Node::NonCapture(inner) = single {
            single = inner;
        }
        if matches!(single, Node::Char(_) | Node::Any)
            || matches!(single, Node::Class { strings, .. } if strings.is_empty())
        {
            let atom = self.atom(single, flags);
            let run = index(self.code.runs.len());
            self.code.runs.push(Run {
                atom,
                min,
                max,
                back,
                next: First::ANY,
                possessive: false,
            });
            self.op(if greedy {
                Op::Greedy(run)
            } else {
                Op::Lazy(run)
            });
            return;
        }
        let clear =
            (count > 0).then(|| Op::Clear(index(2 * first), index(2 * (first + count) - 1)));
        let empty = can_be_empty(body);
        if min == 0 && (max == 1 || max == UNSET) {
            // `x?` and `x*`: choose, then (when an iteration could be empty) refuse one that is.
            let split = self.op(Op::Split(0));
            let mark = empty.then(|| self.registers());
            if let Some(reg) = mark {
                self.op(Op::Mark(reg));
            }
            // The only iteration of `x?` finds its groups unset already.
            if let Some(clear) = clear.filter(|_| max != 1) {
                self.op(clear);
            }
            self.node(body, flags, back);
            if let Some(reg) = mark {
                self.op(Op::Moved(reg));
            }
            if max != 1 {
                self.op(Op::Jump(index(split)));
            }
            let exit = self.here();
            self.code.ops[split] = if greedy {
                Op::Split(exit)
            } else {
                Op::Prefer(exit)
            };
        } else if min == 1 && max == UNSET && !empty {
            // `x+`: an iteration, then choose.
            let start = self.here();
            if let Some(clear) = clear {
                self.op(clear);
            }
            self.node(body, flags, back);
            self.op(if greedy {
                Op::Prefer(start)
            } else {
                Op::Split(start)
            });
        } else {
            let at = index(self.code.loops.len());
            let reg = self.registers();
            self.code.loops.push(Loop {
                min,
                max,
                greedy,
                reg,
                exit: 0,
            });
            self.op(Op::Count(reg));
            self.op(Op::Loop(at));
            let enter = self.op(Op::Enter(at));
            if let Some(clear) = clear {
                self.op(clear);
            }
            self.node(body, flags, back);
            self.op(Op::Again(at, index(enter)));
            self.code.loops[at as usize].exit = self.here();
        }
    }

    /// The test for a single-character node.
    fn atom(&mut self, node: &'a Node, flags: Flags) -> Atom {
        match node {
            Node::Char(c) => self.char(*c, flags),
            Node::Class { set, negate, .. } => {
                let fold = flags.ignore_case.then_some(flags.unicode_mode());
                if let Some(known) = self
                    .classes
                    .iter()
                    .find(|known| known.1 == *negate && known.2 == fold && known.0 == set)
                {
                    return known.3;
                }
                let atom = self.class(set, *negate, flags);
                self.classes.push((set, *negate, fold, atom));
                atom
            }
            _ if flags.dot_all => Atom::All,
            _ => Atom::Dot,
        }
    }

    /// The characters equal to `c`.
    fn char(&mut self, c: u32, flags: Flags) -> Atom {
        if !flags.ignore_case {
            return Atom::Char(c);
        }
        let unicode = flags.unicode_mode();
        if !unicode
            && let Ok(byte) = u8::try_from(c)
            && byte.is_ascii()
        {
            // Without `u`, no character beyond ASCII is equal to one in it.
            return if byte.is_ascii_alphabetic() {
                Atom::Pair(c, c ^ 0x20)
            } else {
                Atom::Char(c)
            };
        }
        let canonical = self.data.canonicalize(c, unicode);
        let mut equal = vec![c];
        for &x in std::iter::once(&canonical).chain(self.data.canonical_inverse(canonical, unicode))
        {
            if !equal.contains(&x) && self.data.canonicalize(x, unicode) == canonical {
                equal.push(x);
            }
        }
        match equal[..] {
            [a] => Atom::Char(a),
            [a, b] => Atom::Pair(a, b),
            _ => {
                equal.sort_unstable();
                let set = CharSet {
                    ranges: equal.into_iter().map(|x| (x, x)).collect(),
                };
                self.class(&set, false, flags)
            }
        }
    }

    fn class(&mut self, set: &CharSet, negate: bool, flags: Flags) -> Atom {
        let unicode = flags.unicode_mode();
        let mut low = [0_u64; 4];
        for &(a, b) in &set.ranges {
            for c in a..=b.min(255) {
                low[(c >> 6) as usize] |= 1 << (c & 63);
            }
        }
        let beyond = set.ranges.iter().filter(|r| r.1 >= 256).count();
        let mut high = match set.ranges.last() {
            Some(&(a, b)) if a <= 256 && b >= 0xFFFF && (b == 0x10_FFFF || !unicode) => {
                High::All(!negate)
            }
            _ if beyond == 0 && !flags.ignore_case => High::All(negate),
            _ => High::Ranges {
                set: set.clone(),
                negate,
                fold: flags.ignore_case.then_some(unicode),
            },
        };
        if flags.ignore_case {
            self.close_low(set, unicode, &mut low);
            // Without `u`, ASCII is equal to nothing beyond it.
            if !unicode && set.ranges.last().is_none_or(|r| r.1 < 0x80) {
                high = High::All(negate);
            }
        }
        if negate {
            low = low.map(|w| !w);
        }
        let set = Set { low, high };
        let at = self.code.sets.iter().position(|s| *s == set);
        Atom::Set(index(at.unwrap_or_else(|| {
            self.code.sets.push(set);
            self.code.sets.len() - 1
        })))
    }

    /// Adds the characters below 256 equal to a member of `set` under `Canonicalize` to `low`.
    fn close_low(&self, set: &CharSet, unicode: bool, low: &mut [u64; 4]) {
        const LETTERS: u64 = 0x07FF_FFFE;
        // ASCII letters are equal to their other case.
        let word = low[1];
        let upper = word & LETTERS;
        let lower = (word >> 32) & LETTERS;
        low[1] = word | (upper << 32) | lower;
        // Only `u` folds characters beyond ASCII to it, and only members beyond ASCII can bring
        // in more, or a character beyond ASCII below 256.
        if set.ranges.last().is_none_or(|r| r.1 < 0x80) {
            return;
        }
        let from = if unicode { 0 } else { 0x80 };
        let varying = self.data.case_varying(unicode);
        for &c in &varying[varying.partition_point(|&c| c < from)..] {
            if c >= 256 {
                break;
            }
            let bit = 1 << (c & 63);
            if low[(c >> 6) as usize] & bit == 0 && equal_member(set, c, unicode, self.data) {
                low[(c >> 6) as usize] |= bit;
            }
        }
    }

    /// Works out what follows each run, and where a match can start.
    fn look_ahead(&mut self) {
        for pc in 0..self.code.ops.len() {
            if let Op::Greedy(run) | Op::Lazy(run) = self.code.ops[pc] {
                let at = run as usize;
                if self.code.runs[at].back {
                    continue;
                }
                let next = self.first(pc + 1, PEEK_FUEL);
                let own = self.atom_first(self.code.runs[at].atom);
                let run = &mut self.code.runs[at];
                run.possessive = next.disjoint(&own);
                run.next = next;
            }
        }
        let start = self.first(0, START_FUEL);
        self.code.start = (start != First::ANY).then(|| Box::new(start));
    }

    /// Where a match going on at `pc` can go on, without looking past `fuel` instructions.
    fn first(&self, pc: usize, mut fuel: u32) -> First {
        let mut out = First::NONE;
        if self.add_first(pc, &mut fuel, &mut out) {
            out
        } else {
            First::ANY
        }
    }

    fn add_first(&self, mut pc: usize, fuel: &mut u32, out: &mut First) -> bool {
        loop {
            if *fuel == 0 {
                return false;
            }
            *fuel -= 1;
            match self.code.ops[pc] {
                Op::Char(c) => {
                    out.add(&self.atom_first(Atom::Char(c)));
                    return true;
                }
                Op::One(atom) => {
                    out.add(&self.atom_first(atom));
                    return true;
                }
                Op::Greedy(run) | Op::Lazy(run) => {
                    let run = &self.code.runs[run as usize];
                    if run.back {
                        return false;
                    }
                    out.add(&self.atom_first(run.atom));
                    if run.min > 0 {
                        return true;
                    }
                }
                Op::Split(to) | Op::Prefer(to) => {
                    if !self.add_first(to as usize, fuel, out) {
                        return false;
                    }
                }
                Op::Jump(to) => {
                    pc = to as usize;
                    continue;
                }
                Op::Loop(at) => {
                    let l = &self.code.loops[at as usize];
                    if l.min == 0 && !self.add_first(l.exit as usize, fuel, out) {
                        return false;
                    }
                }
                // The end of an iteration: another one, or what follows the loop.
                Op::Again(at, enter) => {
                    if !self.add_first(enter as usize, fuel, out) {
                        return false;
                    }
                    pc = self.code.loops[at as usize].exit as usize;
                    continue;
                }
                // Assertions only narrow what follows them.
                Op::Look(at) => {
                    pc = self.code.looks[at as usize].next as usize;
                    continue;
                }
                Op::InputEnd => {
                    out.end = true;
                    return true;
                }
                Op::LineEnd => {
                    out.end = true;
                    out.insert(0x0A);
                    out.insert(0x0D);
                    out.high = true;
                    return true;
                }
                Op::Save(_)
                | Op::Clear(..)
                | Op::Mark(_)
                | Op::Moved(_)
                | Op::Count(_)
                | Op::Enter(_)
                | Op::LineStart
                | Op::InputStart
                | Op::Word { .. } => {}
                Op::OneBack(_) | Op::LookEnd(_) | Op::BackRef(_) | Op::Match => return false,
            }
            pc += 1;
        }
    }

    /// The first units of `atom`'s characters.
    fn atom_first(&self, atom: Atom) -> First {
        let mut first = First::NONE;
        match atom {
            Atom::Char(c) => first.insert(c),
            Atom::Pair(a, b) => {
                first.insert(a);
                first.insert(b);
            }
            Atom::Set(at) => {
                let set = &self.code.sets[at as usize];
                first.low = set.low;
                first.high = set.high != High::All(false);
            }
            Atom::Dot => {
                first.low = [!0x2400, u64::MAX, u64::MAX, u64::MAX];
                first.high = true;
            }
            Atom::All => {
                first.low = [u64::MAX; 4];
                first.high = true;
            }
        }
        first
    }
}

/// Whether `set` holds a character equal to `c` under `Canonicalize`.
fn equal_member(set: &CharSet, c: u32, unicode: bool, data: &dyn UnicodeData) -> bool {
    if set.contains(c) {
        return true;
    }
    let canonical = data.canonicalize(c, unicode);
    set.contains(canonical)
        || data
            .canonical_inverse(canonical, unicode)
            .iter()
            .any(|&x| set.contains(x))
}

/// What a stack entry undoes or offers, in its tag's top bits; the rest is an instruction or a
/// register.
const RESTORE: u32 = 0;
const CHOICE: u32 = 1 << 30;
const GREEDY: u32 = 2 << 30;
const LAZY: u32 = 3 << 30;
const KIND: u32 = 3 << 30;

/// * [`RESTORE`] register: writes `a` back.
/// * [`CHOICE`] instruction: goes on there, at position `a`.
/// * [`GREEDY`] instruction (a greedy run): gives characters back from `a` down to `b`.
/// * [`LAZY`] instruction (a lazy run): takes more characters from `a`, at most `b`.
#[derive(Clone, Copy)]
struct Entry {
    tag: u32,
    a: u32,
    b: u32,
}

const NO_ENTRY: Entry = Entry { tag: 0, a: 0, b: 0 };

/// How a run of the machine ended.
enum Outcome {
    Match(usize),
    NoMatch,
    /// The stack needs this many more entries; running again goes on from where it stopped.
    Full(usize),
    /// The budget ran out.
    Spent,
}

/// One match attempt's state, kept across [`Outcome::Full`].
struct State {
    pc: usize,
    pos: usize,
    sp: usize,
    steps: u64,
}

/// What [`Machine::exec`] looks for.
pub struct Search<'a> {
    pub data: &'a dyn UnicodeData,
    /// `u` or `v`: characters are code points.
    pub unicode: bool,
    /// The first position tried.
    pub start: usize,
    /// Only that position is tried.
    pub sticky: bool,
    /// The most steps one position may take.
    pub each: u64,
}

struct Runner<'a, U: Unit, const PAIRS: bool> {
    code: &'a Machine,
    haystack: &'a [U],
    data: &'a dyn UnicodeData,
    /// The most steps this attempt may take.
    limit: u64,
}

impl Machine {
    /// The match in `haystack` that `search` asks for, within `budget` steps, which it reduces
    /// by the steps it took.
    ///
    /// # Errors
    ///
    /// * The budget, or the memory a match may use, ran out.
    pub fn exec<U: Unit>(
        &self,
        search: &Search<'_>,
        haystack: &[U],
        budget: &mut u64,
    ) -> Result<Option<Captures>, MatchError> {
        if U::WIDE && search.unicode {
            self.search::<U, true>(search, haystack, budget)
        } else {
            self.search::<U, false>(search, haystack, budget)
        }
    }

    fn search<U: Unit, const PAIRS: bool>(
        &self,
        search: &Search<'_>,
        haystack: &[U],
        budget: &mut u64,
    ) -> Result<Option<Captures>, MatchError> {
        let start = search.start;
        if self.anchored && start > 0 {
            return Ok(None);
        }
        // Registers and stack entries hold positions in 32 bits.
        if haystack.len() >= UNSET as usize {
            return Err(MatchError::TooComplex);
        }
        let sticky = search.sticky || self.anchored;
        // Most tries at a single position end at its first unit.
        if sticky
            && let Some(first) = self.start.as_deref()
            && !first.admits(haystack, start)
        {
            *budget = budget.saturating_sub(1);
            return Ok(None);
        }
        let mut inline_regs = [UNSET; INLINE_REGS];
        let mut more_regs = Vec::new();
        let regs = if self.regs <= INLINE_REGS {
            &mut inline_regs[..self.regs]
        } else {
            more_regs.resize(self.regs, UNSET);
            &mut more_regs[..]
        };
        let mut inline_stack = [NO_ENTRY; INLINE_STACK];
        let mut more_stack = Vec::new();
        let mut runner = Runner::<U, PAIRS> {
            code: self,
            haystack,
            data: search.data,
            limit: 0,
        };
        let bounds = 2 * (self.groups + 1);
        let mut at = start;
        loop {
            if !sticky && let Some(first) = self.start.as_deref() {
                let Some(found) = find::<U, PAIRS>(first, haystack, at) else {
                    return Ok(None);
                };
                at = found;
            }
            runner.limit = (*budget).min(search.each);
            let mut state = State {
                pc: 0,
                pos: at,
                sp: 0,
                steps: 0,
            };
            let outcome = loop {
                let stack = if more_stack.is_empty() {
                    &mut inline_stack[..]
                } else {
                    &mut more_stack[..]
                };
                match runner.run(&mut state, regs, stack) {
                    Outcome::Full(more) => {
                        let needed = state.sp + more;
                        if needed > MAX_STACK {
                            return Err(MatchError::TooComplex);
                        }
                        let size = (stack.len() * 4).clamp(needed, MAX_STACK);
                        if more_stack.is_empty() {
                            more_stack.reserve_exact(size);
                            more_stack.extend_from_slice(&inline_stack[..state.sp]);
                        }
                        more_stack.resize(size, NO_ENTRY);
                    }
                    outcome => break outcome,
                }
            };
            *budget = budget.saturating_sub(state.steps + 1);
            match outcome {
                Outcome::Match(end) => {
                    regs[0] = index(at);
                    regs[1] = index(end);
                    return Ok(Some(
                        regs[..bounds]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|pair| {
                                (pair[0] != UNSET && pair[1] != UNSET)
                                    .then_some((pair[0] as usize, pair[1] as usize))
                            })
                            .collect(),
                    ));
                }
                // An attempt checks its limit where it goes back or iterates; one that only
                // scans and fails is held to it here.
                Outcome::NoMatch if *budget == 0 => return Err(MatchError::TooComplex),
                Outcome::NoMatch => {}
                Outcome::Spent | Outcome::Full(_) => return Err(MatchError::TooComplex),
            }
            if sticky || at >= haystack.len() {
                return Ok(None);
            }
            at = runner.forward(at);
            regs[..bounds].fill(UNSET);
        }
    }
}

/// The first position at or after `at` a match can start at (with `PAIRS`, never between the
/// units of a surrogate pair).
fn find<U: Unit, const PAIRS: bool>(first: &First, haystack: &[U], at: usize) -> Option<usize> {
    let mut i = at;
    while let Some(u) = haystack.get(i) {
        let u = u.get();
        let hit = if u < 256 {
            first.low[usize::from(u >> 6)] >> (u & 63) & 1 != 0
        } else {
            first.high
        };
        if hit && !(PAIRS && i > at && is_low(u) && is_high(haystack[i - 1].get())) {
            return Some(i);
        }
        i += 1;
    }
    first.end.then_some(i)
}

impl<U: Unit, const PAIRS: bool> Runner<'_, U, PAIRS> {
    fn unit(&self, i: usize) -> u32 {
        u32::from(self.haystack[i].get())
    }

    /// The position after the character at `pos` (which is not the end).
    #[inline]
    fn forward(&self, pos: usize) -> usize {
        if PAIRS
            && is_high(self.haystack[pos].get())
            && self.haystack.get(pos + 1).is_some_and(|u| is_low(u.get()))
        {
            pos + 2
        } else {
            pos + 1
        }
    }

    /// The position before the character that ends at `pos` (which is not the start).
    #[inline]
    fn backward(&self, pos: usize) -> usize {
        if PAIRS
            && pos >= 2
            && is_low(self.haystack[pos - 1].get())
            && is_high(self.haystack[pos - 2].get())
        {
            pos - 2
        } else {
            pos - 1
        }
    }

    /// The character from `from` to `to`.
    #[inline]
    fn char(&self, from: usize, to: usize) -> u32 {
        let a = self.unit(from);
        if PAIRS && to - from == 2 {
            0x1_0000 + ((a - 0xD800) << 10) + (self.unit(from + 1) - 0xDC00)
        } else {
            a
        }
    }

    #[inline]
    fn accepts(&self, atom: Atom, c: u32) -> bool {
        match atom {
            Atom::Char(x) => c == x,
            Atom::Pair(x, y) => c == x || c == y,
            Atom::Set(at) => {
                let set = &self.code.sets[at as usize];
                if c < 256 {
                    set.low[(c >> 6) as usize] >> (c & 63) & 1 != 0
                } else {
                    self.accepts_high(set, c)
                }
            }
            Atom::Dot => !is_line_terminator(c),
            Atom::All => true,
        }
    }

    fn accepts_high(&self, set: &Set, c: u32) -> bool {
        match &set.high {
            High::All(all) => *all,
            High::Ranges { set, negate, fold } => {
                let member = fold.map_or_else(
                    || set.contains(c),
                    |unicode| equal_member(set, c, unicode, self.data),
                );
                member != *negate
            }
        }
    }

    /// The position past one character `atom` accepts at `pos`.
    #[inline]
    fn step(&self, atom: Atom, pos: usize) -> Option<usize> {
        if pos >= self.haystack.len() {
            return None;
        }
        let next = self.forward(pos);
        self.accepts(atom, self.char(pos, next)).then_some(next)
    }

    /// The position before one character `atom` accepts that ends at `pos`.
    #[inline]
    fn step_back(&self, atom: Atom, pos: usize) -> Option<usize> {
        if pos == 0 {
            return None;
        }
        let next = self.backward(pos);
        self.accepts(atom, self.char(next, pos)).then_some(next)
    }

    /// One character of `run` from `pos`, in its direction.
    #[inline]
    fn take(&self, run: &Run, pos: usize) -> Option<usize> {
        if run.back {
            self.step_back(run.atom, pos)
        } else {
            self.step(run.atom, pos)
        }
    }

    /// At most `most` characters of `run` from `pos`: where they end, and how many.
    #[inline]
    fn scan(&self, run: &Run, pos: usize, most: u32) -> (usize, u32) {
        let (mut pos, mut n) = (pos, 0);
        while n < most
            && let Some(next) = self.take(run, pos)
        {
            pos = next;
            n += 1;
        }
        (pos, n)
    }

    /// The last position a greedy run can stop at so that what follows has a chance: at or
    /// before `pos` and not before `low`.
    #[inline]
    fn give_back(&self, run: &Run, mut pos: usize, low: usize) -> Option<usize> {
        if run.back {
            return Some(pos);
        }
        while !run.next.admits(self.haystack, pos) {
            if pos <= low {
                return None;
            }
            pos = self.backward(pos);
        }
        Some(pos)
    }

    fn is_word(&self, pos: usize, fold: bool) -> bool {
        self.haystack.get(pos).is_some_and(|u| {
            let u = u.get();
            u8::try_from(u).is_ok_and(|b| b.is_ascii_alphanumeric() || b == b'_')
                || (fold && (u == 0x017F || u == 0x212A))
        })
    }

    /// Whether the characters from `s` to `e` are at `pos` (before it when reading backward),
    /// and where they end there.
    fn refer(&self, (s, e): (usize, usize), pos: usize, r: &BackRef) -> Option<usize> {
        let back = r.back;
        let same = |a: u32, b: u32| {
            a == b
                || r.fold.is_some_and(|unicode| {
                    self.data.canonicalize(a, unicode) == self.data.canonicalize(b, unicode)
                })
        };
        let (mut i, mut pos) = (if back { e } else { s }, pos);
        while i != (if back { s } else { e }) {
            if back {
                if pos == 0 {
                    return None;
                }
                let (from, to) = (self.backward(i), self.backward(pos));
                if !same(self.char(from, i), self.char(to, pos)) {
                    return None;
                }
                (i, pos) = (from, to);
            } else {
                if pos >= self.haystack.len() {
                    return None;
                }
                let (from, to) = (self.forward(i), self.forward(pos));
                if !same(self.char(i, from), self.char(pos, to)) {
                    return None;
                }
                (i, pos) = (from, to);
            }
        }
        Some(pos)
    }

    /// Runs from `state` until the attempt matches, fails, or needs a bigger stack.
    #[allow(clippy::too_many_lines)] // One arm per instruction, one per kind of stack entry.
    fn run(&self, state: &mut State, regs: &mut [u32], stack: &mut [Entry]) -> Outcome {
        let code = self.code;
        let len = self.haystack.len();
        let State {
            mut pc,
            mut pos,
            mut sp,
            mut steps,
        } = *state;
        // Leaves with the state saved, to be run again from the same instruction.
        macro_rules! leave {
            ($outcome:expr) => {{
                *state = State { pc, pos, sp, steps };
                return $outcome;
            }};
        }
        macro_rules! room {
            ($entries:expr) => {
                if sp + $entries > stack.len() {
                    leave!(Outcome::Full($entries));
                }
            };
        }
        macro_rules! push {
            ($tag:expr, $a:expr, $b:expr) => {{
                stack[sp] = Entry {
                    tag: $tag,
                    a: $a,
                    b: $b,
                };
                sp += 1;
            }};
        }
        // Writes a register, so that taking back a pending choice restores it (with nothing
        // pending, failing ends the attempt). The stack has room for the entry.
        macro_rules! set {
            ($reg:expr, $value:expr) => {{
                let (reg, value) = ($reg, $value);
                let old = std::mem::replace(&mut regs[reg as usize], value);
                if sp > 0 {
                    push!(RESTORE | reg, old, 0);
                }
            }};
        }
        'run: loop {
            'fail: {
                match code.ops[pc] {
                    Op::Char(c) => {
                        if pos >= len {
                            break 'fail;
                        }
                        let next = self.forward(pos);
                        if self.char(pos, next) != c {
                            break 'fail;
                        }
                        pos = next;
                    }
                    Op::One(atom) => match self.step(atom, pos) {
                        Some(next) => pos = next,
                        None => break 'fail,
                    },
                    Op::OneBack(atom) => match self.step_back(atom, pos) {
                        Some(next) => pos = next,
                        None => break 'fail,
                    },
                    Op::Greedy(at) => {
                        room!(1);
                        let run = &code.runs[at as usize];
                        let (low, n) = self.scan(run, pos, run.min);
                        if n < run.min {
                            break 'fail;
                        }
                        let (end, n) = self.scan(run, low, run.max - run.min);
                        steps += u64::from(n >> 4);
                        if run.possessive || n == 0 {
                            if !run.next.admits(self.haystack, end) && !run.back {
                                break 'fail;
                            }
                            pos = end;
                        } else {
                            let Some(found) = self.give_back(run, end, low) else {
                                steps += u64::from(n >> 4);
                                break 'fail;
                            };
                            steps += (end.abs_diff(found) >> 4) as u64;
                            pos = found;
                            if pos != low {
                                push!(GREEDY | index(pc), index(pos), index(low));
                            }
                        }
                    }
                    Op::Lazy(at) => {
                        room!(1);
                        let run = &code.runs[at as usize];
                        let (low, n) = self.scan(run, pos, run.min);
                        if n < run.min {
                            break 'fail;
                        }
                        // Taking no more characters is one way to go on from the entry.
                        let left = run.max - run.min;
                        let (next, taken) = self.take_until(run, low, left);
                        steps += u64::from(taken >> 4);
                        let Some(next) = next else {
                            break 'fail;
                        };
                        pos = next;
                        if left > taken {
                            push!(LAZY | index(pc), index(pos), left - taken);
                        }
                    }
                    Op::Split(to) => {
                        room!(1);
                        push!(CHOICE | to, index(pos), 0);
                    }
                    Op::Prefer(to) => {
                        room!(1);
                        push!(CHOICE | index(pc + 1), index(pos), 0);
                        pc = to as usize;
                        continue 'run;
                    }
                    Op::Jump(to) => {
                        pc = to as usize;
                        continue 'run;
                    }
                    Op::Save(reg) | Op::Mark(reg) => {
                        room!(1);
                        set!(reg, index(pos));
                    }
                    Op::Clear(from, to) => {
                        room!((to - from) as usize + 1);
                        for reg in from..=to {
                            if regs[reg as usize] != UNSET {
                                set!(reg, UNSET);
                            }
                        }
                    }
                    Op::Moved(reg) => {
                        if regs[reg as usize] == index(pos) {
                            break 'fail;
                        }
                    }
                    Op::Count(reg) => {
                        room!(1);
                        set!(reg, 0);
                    }
                    Op::Loop(at) => {
                        let l = &code.loops[at as usize];
                        // A loop that must iterate does; its first iteration cannot be past the
                        // most it may take.
                        if l.min == 0 {
                            room!(1);
                            if l.greedy {
                                push!(CHOICE | l.exit, index(pos), 0);
                            } else {
                                push!(CHOICE | index(pc + 1), index(pos), 0);
                                pc = l.exit as usize;
                                continue 'run;
                            }
                        }
                    }
                    Op::Enter(at) => {
                        room!(2);
                        let reg = code.loops[at as usize].reg;
                        set!(reg, regs[reg as usize] + 1);
                        set!(reg + 1, index(pos));
                    }
                    Op::Again(at, enter) => {
                        room!(1);
                        let l = &code.loops[at as usize];
                        let count = regs[l.reg as usize];
                        // An iteration past the least that must be made may not be empty.
                        if count > l.min && regs[l.reg as usize + 1] == index(pos) {
                            break 'fail;
                        }
                        steps += 1;
                        if steps > self.limit {
                            leave!(Outcome::Spent);
                        }
                        if count < l.min {
                            pc = enter as usize;
                        } else if count >= l.max {
                            pc = l.exit as usize;
                        } else if l.greedy {
                            push!(CHOICE | l.exit, index(pos), 0);
                            pc = enter as usize;
                        } else {
                            push!(CHOICE | enter, index(pos), 0);
                            pc = l.exit as usize;
                        }
                        continue 'run;
                    }
                    Op::Look(at) => {
                        room!(1);
                        let look = &code.looks[at as usize];
                        // No choice from before a lookaround is taken back inside it, and it is
                        // over before it begins again: its registers need no restoring.
                        regs[look.reg as usize] = index(sp);
                        regs[look.reg as usize + 1] = index(pos);
                        if look.negate {
                            push!(CHOICE | look.next, index(pos), 0);
                        }
                    }
                    Op::LookEnd(at) => {
                        let look = &code.looks[at as usize];
                        let base = regs[look.reg as usize] as usize;
                        if look.negate {
                            // The body matched: undo it, and the choice to go on without it.
                            while sp > base {
                                sp -= 1;
                                let entry = stack[sp];
                                if entry.tag & KIND == RESTORE {
                                    regs[entry.tag as usize] = entry.a;
                                }
                            }
                            break 'fail;
                        }
                        // The body matched one way, for good: its other ways go, what restores
                        // the groups it set stays.
                        let mut kept = base;
                        for i in base..sp {
                            if stack[i].tag & KIND == RESTORE {
                                stack[kept] = stack[i];
                                kept += 1;
                            }
                        }
                        sp = kept;
                        pos = regs[look.reg as usize + 1] as usize;
                    }
                    Op::BackRef(at) => {
                        let r = &code.refs[at as usize];
                        let group = r.groups.iter().find_map(|&g| {
                            let (s, e) = (regs[2 * g], regs[2 * g + 1]);
                            (s != UNSET && e != UNSET).then_some((s as usize, e as usize))
                        });
                        // A group that did not take part matches the empty string.
                        if let Some((s, e)) = group {
                            match self.refer((s, e), pos, r) {
                                Some(next) => pos = next,
                                None => break 'fail,
                            }
                            steps += ((e - s) >> 4) as u64;
                        }
                    }
                    Op::LineStart => {
                        if pos != 0 && !is_line_terminator(self.unit(pos - 1)) {
                            break 'fail;
                        }
                    }
                    Op::LineEnd => {
                        if pos != len && !is_line_terminator(self.unit(pos)) {
                            break 'fail;
                        }
                    }
                    Op::InputStart => {
                        if pos != 0 {
                            break 'fail;
                        }
                    }
                    Op::InputEnd => {
                        if pos != len {
                            break 'fail;
                        }
                    }
                    Op::Word { negate, fold } => {
                        let before = pos > 0 && self.is_word(pos - 1, fold);
                        if (before != self.is_word(pos, fold)) == negate {
                            break 'fail;
                        }
                    }
                    Op::Match => leave!(Outcome::Match(pos)),
                }
                pc += 1;
                continue 'run;
            }
            // Something failed: take back the latest choice.
            loop {
                if sp == 0 {
                    leave!(Outcome::NoMatch);
                }
                sp -= 1;
                let Entry { tag, a, b } = stack[sp];
                let at = (tag & !KIND) as usize;
                if tag & KIND == RESTORE {
                    regs[at] = a;
                    continue;
                }
                steps += 1;
                if steps > self.limit {
                    leave!(Outcome::Spent);
                }
                if tag & KIND == CHOICE {
                    pc = at;
                    pos = a as usize;
                    continue 'run;
                }
                let (Op::Greedy(run) | Op::Lazy(run)) = code.ops[at] else {
                    unreachable!("a run's entry names its instruction");
                };
                let run = &code.runs[run as usize];
                if tag & KIND == GREEDY {
                    let low = b as usize;
                    let shorter = if run.back {
                        self.forward(a as usize)
                    } else {
                        self.backward(a as usize)
                    };
                    let Some(end) = self.give_back(run, shorter, low) else {
                        steps += (shorter.abs_diff(low) >> 4) as u64;
                        continue;
                    };
                    steps += (shorter.abs_diff(end) >> 4) as u64;
                    pos = end;
                    if pos != low {
                        push!(tag, index(pos), b);
                    }
                } else {
                    let Some(next) = self.take(run, a as usize) else {
                        continue;
                    };
                    let (next, taken) = self.take_until(run, next, b - 1);
                    steps += u64::from(taken >> 4);
                    let Some(next) = next else {
                        continue;
                    };
                    pos = next;
                    if b - 1 > taken {
                        push!(tag, index(pos), b - 1 - taken);
                    }
                }
                pc = at + 1;
                continue 'run;
            }
        }
    }

    /// The first position from `pos` on a lazy run can stop at so that what follows has a
    /// chance, taking at most `most` more characters (`None` without one), and how many it
    /// took.
    #[inline]
    fn take_until(&self, run: &Run, mut pos: usize, most: u32) -> (Option<usize>, u32) {
        let mut taken = 0;
        if !run.back {
            while !run.next.admits(self.haystack, pos) {
                if taken == most {
                    return (None, taken);
                }
                let Some(next) = self.step(run.atom, pos) else {
                    return (None, taken);
                };
                pos = next;
                taken += 1;
            }
        }
        (Some(pos), taken)
    }
}
