//! Regular expression pattern syntax (ECMA-262 22.2.1 with Annex B in non-Unicode mode).

use std::collections::BTreeMap;
use std::sync::Arc;

use super::UnicodeData;

/// A set of code point ranges (sorted, merged).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CharSet {
    /// Inclusive ranges.
    pub ranges: Vec<(u32, u32)>,
}

impl CharSet {
    fn normalize(&mut self) {
        self.ranges.sort_unstable();
        let mut out: Vec<(u32, u32)> = Vec::with_capacity(self.ranges.len());
        for &(a, b) in &self.ranges {
            if let Some(l) = out.last_mut()
                && a <= l.1.saturating_add(1)
            {
                l.1 = l.1.max(b);
                continue;
            }
            out.push((a, b));
        }
        self.ranges = out;
    }

    fn add(&mut self, a: u32, b: u32) {
        self.ranges.push((a, b));
    }

    fn add_set(&mut self, o: &Self) {
        self.ranges.extend_from_slice(&o.ranges);
    }

    /// Complement within `0..=max`.
    #[must_use]
    pub fn complement(&self, max: u32) -> Self {
        let mut s = self.clone();
        s.normalize();
        let mut out = Vec::new();
        let mut next = 0u32;
        for &(a, b) in &s.ranges {
            if a > next {
                out.push((next, a - 1));
            }
            next = b.saturating_add(1);
        }
        if next <= max {
            out.push((next, max));
        }
        Self { ranges: out }
    }

    fn intersect(&self, o: &Self) -> Self {
        let mut out = Vec::new();
        for &(a, b) in &self.ranges {
            for &(c, d) in &o.ranges {
                let lo = a.max(c);
                let hi = b.min(d);
                if lo <= hi {
                    out.push((lo, hi));
                }
            }
        }
        let mut s = Self { ranges: out };
        s.normalize();
        s
    }

    fn subtract(&self, o: &Self) -> Self {
        self.intersect(&o.complement(0x10_FFFF))
    }

    /// Whether `c` is in the set.
    #[must_use]
    pub fn contains(&self, c: u32) -> bool {
        self.ranges
            .binary_search_by(|&(a, b)| {
                if b < c {
                    core::cmp::Ordering::Less
                } else if a > c {
                    core::cmp::Ordering::Greater
                } else {
                    core::cmp::Ordering::Equal
                }
            })
            .is_ok()
    }
}

/// Pattern nodes.
#[derive(Debug, Clone)]
pub enum Node {
    /// Matches nothing (always succeeds).
    Empty,
    /// A literal character (code unit or code point).
    Char(u32),
    /// `.`
    Any,
    /// A class; `negate` inverts it.
    Class {
        /// The set.
        set: CharSet,
        /// Negated.
        negate: bool,
        /// Strings matched by a `v`-mode class (alternatives before the set).
        strings: Vec<Vec<u32>>,
    },
    /// Concatenation.
    Seq(Vec<Self>),
    /// Alternation.
    Alt(Vec<Self>),
    /// `^`
    Start,
    /// `\A` (Unicode mode): the start of the input, whatever the `m` flag.
    InputStart,
    /// `\z` (Unicode mode): the end of the input, whatever the `m` flag.
    InputEnd,
    /// `$`
    End,
    /// `\b` / `\B`
    WordBoundary(bool),
    /// A capturing group (1-based index).
    Group(Box<Self>, usize),
    /// A non-capturing group.
    NonCapture(Box<Self>),
    /// A modified group `(?ims-ims:...)`: its body matches with these flags changed.
    Modified(Box<Self>, Modifiers),
    /// A lookaround: (body, behind, negate).
    Look(Box<Self>, bool, bool),
    /// A back reference to one or more groups (named groups may be duplicated).
    BackRef(Arc<[usize]>),
    /// Quantifier: (body, min, max, greedy, first capture index inside, capture count inside).
    Repeat(Box<Self>, u32, Option<u32>, bool, usize, usize),
}

/// The flags a modified group `(?ims-ims:...)` adds and removes (bits [`Modifiers::I`],
/// [`Modifiers::M`], [`Modifiers::S`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// Flags turned on.
    pub add: u8,
    /// Flags turned off.
    pub remove: u8,
}

impl Modifiers {
    /// `i`
    pub const I: u8 = 1;
    /// `m`
    pub const M: u8 = 2;
    /// `s`
    pub const S: u8 = 4;

    /// Applies the modifiers to a flag value.
    #[must_use]
    pub const fn apply(self, bit: u8, on: bool) -> bool {
        if self.add & bit != 0 {
            true
        } else if self.remove & bit != 0 {
            false
        } else {
            on
        }
    }
}

/// A parsed pattern.
#[derive(Debug, Clone)]
pub struct Pattern {
    /// The root node.
    pub node: Node,
    /// Number of capture groups.
    pub groups: usize,
    /// Group names (index = group number - 1).
    pub names: Vec<Option<String>>,
}

/// The flags that change the grammar.
#[derive(Debug, Clone, Copy, Default)]
pub struct Flags {
    /// `u`
    pub unicode: bool,
    /// `v`
    pub sets: bool,
    /// `i` (`v`-mode classes are case folded before their set operations)
    pub ignore_case: bool,
}

#[allow(clippy::struct_excessive_bools)] // Independent grammar modes and a pre-scan fact.
struct P<'a> {
    data: &'a dyn UnicodeData,
    /// The pattern's code units.
    s: &'a [u16],
    i: usize,
    u: bool,
    v: bool,
    /// `v` and `i`: class operands are simply case folded (`MaybeSimpleCaseFolding`).
    fold: bool,
    /// The `i` flag in effect (modified groups change it for their body).
    ignore_case: bool,
    groups: usize,
    names: Vec<Option<String>>,
    has_named: bool,
    backref_names: Vec<String>,
    max_backref: usize,
    /// The alternatives the parser is inside: (disjunction, alternative) from the outside in.
    path: Vec<(u32, u32)>,
    disjunctions: u32,
    /// The path of the latest group of each name, for telling whether two groups of one name
    /// can both take part. (One that is exclusive with the latest is exclusive with those
    /// before it: they are exclusive with the latest at a disjunction inside, at or outside
    /// the one that separates it from the new group, and each way separates them too.)
    paths: BTreeMap<String, Vec<(u32, u32)>>,
    /// Only checking the syntax: no tree or character sets are built (the nodes returned are
    /// stand-ins that keep only what the checks look at).
    check: bool,
}

type R<T> = Result<T, String>;

const fn is_syntax_char(c: u32) -> bool {
    matches!(
        char::from_u32(c),
        Some('^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|')
    )
}

fn word_set() -> CharSet {
    CharSet {
        ranges: vec![(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)],
    }
}

fn digit_set() -> CharSet {
    CharSet {
        ranges: vec![(0x30, 0x39)],
    }
}

fn space_set() -> CharSet {
    let mut s = CharSet {
        ranges: vec![
            (0x09, 0x0D),
            (0x20, 0x20),
            (0xA0, 0xA0),
            (0x1680, 0x1680),
            (0x2000, 0x200A),
            (0x2028, 0x2029),
            (0x202F, 0x202F),
            (0x205F, 0x205F),
            (0x3000, 0x3000),
            (0xFEFF, 0xFEFF),
        ],
    };
    s.normalize();
    s
}

impl P<'_> {
    fn at(&self, i: usize) -> Option<u32> {
        self.s.get(i).map(|&u| u32::from(u))
    }

    fn peek(&self) -> Option<u32> {
        self.at(self.i)
    }

    fn peek_is(&self, c: char) -> bool {
        self.peek() == Some(u32::from(c))
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek_is(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn at_str(&self, s: &str) -> bool {
        s.chars()
            .enumerate()
            .all(|(k, c)| self.at(self.i + k) == Some(u32::from(c)))
    }

    fn disjunction(&mut self) -> R<Node> {
        let id = self.disjunctions;
        self.disjunctions += 1;
        self.path.push((id, 0));
        if self.check {
            self.alternative()?;
            while self.eat('|') {
                if let Some(last) = self.path.last_mut() {
                    last.1 += 1;
                }
                self.alternative()?;
            }
            self.path.pop();
            return Ok(Node::Empty);
        }
        let mut alts = vec![self.alternative()?];
        while self.eat('|') {
            if let Some(last) = self.path.last_mut() {
                last.1 += 1;
            }
            alts.push(self.alternative()?);
        }
        self.path.pop();
        Ok(if alts.len() == 1 {
            alts.pop().unwrap_or(Node::Empty)
        } else {
            Node::Alt(alts)
        })
    }

    fn alternative(&mut self) -> R<Node> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == u32::from('|') || c == u32::from(')') {
                break;
            }
            let start_groups = self.groups;
            let atom = self.term()?;
            let atom = self.quantifier(atom, start_groups)?;
            if !self.check {
                items.push(atom);
            }
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap_or(Node::Empty)
        } else {
            Node::Seq(items)
        })
    }

    fn term(&mut self) -> R<Node> {
        let Some(c) = self.peek() else {
            return Err("unexpected end".into());
        };
        let ch = char::from_u32(c).unwrap_or('\0');
        match ch {
            '^' => {
                self.i += 1;
                Ok(Node::Start)
            }
            '$' => {
                self.i += 1;
                Ok(Node::End)
            }
            '\\' if self.at_str("\\b") => {
                self.i += 2;
                Ok(Node::WordBoundary(false))
            }
            '\\' if self.at_str("\\B") => {
                self.i += 2;
                Ok(Node::WordBoundary(true))
            }
            '(' if self.at_str("(?=") || self.at_str("(?!") => {
                let negate = u32::from(self.s[self.i + 2]) == u32::from('!');
                self.i += 3;
                let body = self.disjunction()?;
                if !self.eat(')') {
                    return Err("unterminated group".into());
                }
                // Checking: a stand-in that, like a lookaround, cannot be repeated.
                let n = if self.check {
                    Node::WordBoundary(false)
                } else {
                    Node::Look(Box::new(body), false, negate)
                };
                // Annex B: lookaheads are quantifiable in non-Unicode mode.
                if !self.u
                    && matches!(
                        self.peek().and_then(char::from_u32),
                        Some('*' | '+' | '?' | '{')
                    )
                {
                    return Ok(if self.check {
                        Node::Empty
                    } else {
                        Node::NonCapture(Box::new(n))
                    });
                }
                Ok(n)
            }
            '(' if self.at_str("(?<=") || self.at_str("(?<!") => {
                let negate = u32::from(self.s[self.i + 3]) == u32::from('!');
                self.i += 4;
                let body = self.disjunction()?;
                if !self.eat(')') {
                    return Err("unterminated group".into());
                }
                Ok(if self.check {
                    Node::WordBoundary(false)
                } else {
                    Node::Look(Box::new(body), true, negate)
                })
            }
            _ => self.atom(),
        }
    }

    fn quantifier(&mut self, atom: Node, start_groups: usize) -> R<Node> {
        let Some(c) = self.peek().and_then(char::from_u32) else {
            return Ok(atom);
        };
        let (min, max) = match c {
            '*' => {
                self.i += 1;
                (0, None)
            }
            '+' => {
                self.i += 1;
                (1, None)
            }
            '?' => {
                self.i += 1;
                (0, Some(1))
            }
            '{' => {
                let save = self.i;
                self.i += 1;
                if let Some(r) = self.braces()? {
                    r
                } else {
                    if self.u {
                        return Err("incomplete quantifier".into());
                    }
                    self.i = save;
                    return Ok(atom);
                }
            }
            _ => return Ok(atom),
        };
        if let Some(m) = max
            && m < min
        {
            return Err("numbers out of order in {} quantifier".into());
        }
        if matches!(
            atom,
            Node::Start
                | Node::End
                | Node::InputStart
                | Node::InputEnd
                | Node::WordBoundary(_)
                | Node::Look(..)
        ) {
            return Err("nothing to repeat".into());
        }
        let greedy = !self.eat('?');
        if self.check {
            return Ok(Node::Empty);
        }
        Ok(Node::Repeat(
            Box::new(atom),
            min,
            max,
            greedy,
            start_groups + 1,
            self.groups - start_groups,
        ))
    }

    fn number(&mut self) -> Option<u32> {
        let start = self.i;
        let mut v: u64 = 0;
        while let Some(d) = self
            .peek()
            .and_then(char::from_u32)
            .and_then(|c| c.to_digit(10))
        {
            v = (v * 10 + u64::from(d)).min(u64::from(u32::MAX));
            self.i += 1;
        }
        (self.i > start).then(|| u32::try_from(v).unwrap_or(u32::MAX))
    }

    /// After `{`: parses `n}`, `n,}`, `n,m}`. Returns `None` if not a quantifier.
    #[allow(clippy::unnecessary_wraps)] // Native functions share one signature.
    fn braces(&mut self) -> R<Option<(u32, Option<u32>)>> {
        let Some(min) = self.number() else {
            return Ok(None);
        };
        let max = if self.eat(',') {
            if self.peek_is('}') {
                None
            } else {
                match self.number() {
                    Some(m) => Some(m),
                    None => return Ok(None),
                }
            }
        } else {
            Some(min)
        };
        if !self.eat('}') {
            return Ok(None);
        }
        Ok(Some((min, max)))
    }

    fn group_name(&mut self) -> R<String> {
        // After `<`.
        let mut name = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err("invalid group name".into());
            };
            self.i += 1;
            if c == u32::from('>') {
                break;
            }
            let cp = if c == u32::from('\\') {
                if !self.eat('u') {
                    return Err("invalid group name".into());
                }
                self.unicode_escape_value(true)?
                    .ok_or("invalid group name")?
            } else {
                // Surrogate pairs in the source form one code point.
                if (0xD800..0xDC00).contains(&c)
                    && let Some(lo) = self.peek()
                    && (0xDC00..0xE000).contains(&lo)
                {
                    self.i += 1;
                    0x1_0000 + ((c - 0xD800) << 10) + (lo - 0xDC00)
                } else {
                    c
                }
            };
            let ok = if name.is_empty() {
                cp == u32::from('$') || cp == u32::from('_') || self.data.is_id_start(cp)
            } else {
                cp == u32::from('$') || cp == 0x200C || cp == 0x200D || self.data.is_id_continue(cp)
            };
            if !ok {
                return Err("invalid group name".into());
            }
            name.push(char::from_u32(cp).ok_or("invalid group name")?);
        }
        if name.is_empty() {
            return Err("invalid group name".into());
        }
        Ok(name)
    }

    fn atom(&mut self) -> R<Node> {
        let c = self.peek().ok_or("unexpected end")?;
        let ch = char::from_u32(c).unwrap_or('\0');
        match ch {
            '.' => {
                self.i += 1;
                Ok(Node::Any)
            }
            '(' => {
                self.i += 1;
                if self.eat('?') {
                    if self.eat(':') {
                        let body = self.disjunction()?;
                        if !self.eat(')') {
                            return Err("unterminated group".into());
                        }
                        return Ok(self.wrap(body, Node::NonCapture));
                    }
                    if let Some(m) = self.modifiers()? {
                        // `v`-mode classes fold with the `i` in effect where they are.
                        let (outer_fold, outer_i) = (self.fold, self.ignore_case);
                        self.ignore_case = m.apply(Modifiers::I, self.ignore_case);
                        self.fold = self.v && self.ignore_case;
                        let body = self.disjunction();
                        (self.fold, self.ignore_case) = (outer_fold, outer_i);
                        let body = body?;
                        if !self.eat(')') {
                            return Err("unterminated group".into());
                        }
                        return Ok(self.wrap(body, |b| Node::Modified(b, m)));
                    }
                    if self.eat('<') {
                        let name = self.group_name()?;
                        self.groups += 1;
                        let idx = self.groups;
                        // One name may name several groups only when no match can take part
                        // in two of them: they sit in different alternatives.
                        let latest = self.paths.insert(name.clone(), self.path.clone());
                        if latest.is_some_and(|path| !exclusive(&path, &self.path)) {
                            return Err("duplicate capture group name".into());
                        }
                        self.names.push(Some(name));
                        let body = self.disjunction()?;
                        if !self.eat(')') {
                            return Err("unterminated group".into());
                        }
                        return Ok(self.wrap(body, |b| Node::Group(b, idx)));
                    }
                    return Err("invalid group".into());
                }
                self.groups += 1;
                let idx = self.groups;
                self.names.push(None);
                let body = self.disjunction()?;
                if !self.eat(')') {
                    return Err("unterminated group".into());
                }
                Ok(self.wrap(body, |b| Node::Group(b, idx)))
            }
            ')' => Err("unmatched ')'".into()),
            '[' => {
                self.i += 1;
                self.class()
            }
            '*' | '+' | '?' => Err("nothing to repeat".into()),
            '{' => {
                if self.u {
                    return Err("lone quantifier brackets".into());
                }
                let save = self.i;
                self.i += 1;
                if self.braces()?.is_some() {
                    return Err("nothing to repeat".into());
                }
                self.i = save + 1;
                Ok(Node::Char(c))
            }
            '}' | ']' if self.u => Err("lone quantifier brackets".into()),
            '\\' => {
                self.i += 1;
                self.atom_escape()
            }
            _ => {
                self.i += 1;
                Ok(Node::Char(self.combine_surrogate(c)))
            }
        }
    }

    /// A group node around `body` (a stand-in when only checking).
    fn wrap(&self, body: Node, f: impl FnOnce(Box<Node>) -> Node) -> Node {
        if self.check {
            Node::Empty
        } else {
            f(Box::new(body))
        }
    }

    fn combine_surrogate(&mut self, c: u32) -> u32 {
        if self.u
            && (0xD800..0xDC00).contains(&c)
            && let Some(lo) = self.peek()
            && (0xDC00..0xE000).contains(&lo)
        {
            self.i += 1;
            return 0x1_0000 + ((c - 0xD800) << 10) + (lo - 0xDC00);
        }
        c
    }

    fn atom_escape(&mut self) -> R<Node> {
        let c = self.peek().ok_or("\\ at end of pattern")?;
        let ch = char::from_u32(c).unwrap_or('\0');
        // Buffer boundaries (Unicode mode; elsewhere these are identity escapes).
        if self.u && matches!(ch, 'A' | 'z' | 'Z') {
            self.i += 1;
            return Ok(match ch {
                'A' => Node::InputStart,
                'z' => Node::InputEnd,
                // At the end, or before a line terminator sequence that ends the input.
                _ => {
                    let terminator = Node::Alt(vec![
                        Node::Seq(vec![Node::Char(0x0D), Node::Char(0x0A)]),
                        Node::Class {
                            set: CharSet {
                                ranges: vec![(0x0A, 0x0A), (0x0D, 0x0D), (0x2028, 0x2029)],
                            },
                            negate: false,
                            strings: Vec::new(),
                        },
                    ]);
                    let optional =
                        Node::Repeat(Box::new(terminator), 0, Some(1), true, self.groups + 1, 0);
                    Node::Look(
                        Box::new(Node::Seq(vec![optional, Node::InputEnd])),
                        false,
                        false,
                    )
                }
            });
        }
        if ch.is_ascii_digit() && ch != '0' {
            let save = self.i;
            let n = self.number().unwrap_or(0) as usize;
            self.max_backref = self.max_backref.max(n);
            if self.u || n <= self.total_groups() {
                return Ok(Node::BackRef(Arc::from([n])));
            }
            // Annex B: legacy octal escape or identity.
            self.i = save;
            if ch >= '8' {
                self.i += 1;
                return Ok(Node::Char(c));
            }
            return Ok(Node::Char(self.legacy_octal()));
        }
        if ch == 'k' {
            self.i += 1;
            // Annex B: without named groups, a non-Unicode `\k` is the letter `k` (and a
            // following `<name>` is literal text).
            if (self.u || self.has_named) && self.eat('<') {
                let name = self.group_name()?;
                self.backref_names.push(name);
                return Ok(Node::BackRef(Arc::from([
                    usize::MAX - self.backref_names.len()
                ])));
            }
            if self.u || self.has_named {
                return Err("invalid named reference".into());
            }
            return Ok(Node::Char(u32::from('k')));
        }
        if let Some((set, strings)) = self.string_property_escape()? {
            return Ok(Node::Class {
                set,
                negate: false,
                strings: longest_first(strings),
            });
        }
        let property = self.peek_is('P');
        if let Some((set, negate)) = self.class_escape()? {
            // `\P{...}` is the complement set (CharacterComplement), which differs from a
            // negated match under case-insensitive matching (also inside `(?i:...)`); `v` mode
            // folds before complementing, which is the negated match.
            if property && negate && !self.v {
                return Ok(Node::Class {
                    set: set.complement(0x10_FFFF),
                    negate: false,
                    strings: Vec::new(),
                });
            }
            return Ok(Node::Class {
                set,
                negate,
                strings: Vec::new(),
            });
        }
        let v = self.char_escape(false)?;
        Ok(Node::Char(v))
    }

    /// After `(?`: the modifiers of a modified group up to and including its `:`, or `None`
    /// (nothing consumed) when this is another kind of group.
    fn modifiers(&mut self) -> R<Option<Modifiers>> {
        let start = self.i;
        let mut m = Modifiers::default();
        let mut removing = false;
        loop {
            let Some(c) = self.peek().and_then(char::from_u32) else {
                self.i = start;
                return Ok(None);
            };
            let bit = match c {
                'i' => Modifiers::I,
                'm' => Modifiers::M,
                's' => Modifiers::S,
                '-' if !removing => {
                    removing = true;
                    self.i += 1;
                    continue;
                }
                ':' if self.i > start => {
                    self.i += 1;
                    if m.add & m.remove != 0 {
                        return Err("a flag is both added and removed".into());
                    }
                    if removing && m.add == 0 && m.remove == 0 {
                        return Err("empty modifiers".into());
                    }
                    return Ok(Some(m));
                }
                _ if self.i > start => return Err("invalid regular expression modifiers".into()),
                _ => {
                    self.i = start;
                    return Ok(None);
                }
            };
            let set = if removing { &mut m.remove } else { &mut m.add };
            if *set & bit != 0 {
                return Err("repeated regular expression modifier".into());
            }
            *set |= bit;
            self.i += 1;
        }
    }

    fn total_groups(&self) -> usize {
        // Count all capturing groups in the whole pattern (forward references are legal).
        let mut n = 0;
        let mut i = 0;
        let mut in_class = false;
        while i < self.s.len() {
            let c = char::from_u32(u32::from(self.s[i])).unwrap_or('\0');
            match c {
                '\\' => i += 1,
                '[' => in_class = true,
                ']' => in_class = false,
                '(' if !in_class => {
                    let next = self.at(i + 1).and_then(char::from_u32);
                    let next2 = self.at(i + 2).and_then(char::from_u32);
                    if next != Some('?')
                        || (next2 == Some('<')
                            && !matches!(self.at(i + 3).and_then(char::from_u32), Some('=' | '!')))
                    {
                        n += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        n
    }

    fn legacy_octal(&mut self) -> u32 {
        let first = self
            .peek()
            .and_then(char::from_u32)
            .and_then(|c| c.to_digit(8))
            .unwrap_or(0);
        self.i += 1;
        let mut v = first;
        let max = if first <= 3 { 3 } else { 2 };
        for _ in 1..max {
            match self
                .peek()
                .and_then(char::from_u32)
                .and_then(|c| c.to_digit(8))
            {
                Some(d) => {
                    v = v * 8 + d;
                    self.i += 1;
                }
                None => break,
            }
        }
        v
    }

    /// `\d \D \s \S \w \W \p{..} \P{..}`.
    /// After `\\` in `v` mode: `p{Name}` naming a property of strings (`\\P` is an error).
    fn string_property_escape(&mut self) -> R<Option<(CharSet, Vec<Vec<u32>>)>> {
        if !self.v || !(self.peek_is('p') || self.peek_is('P')) || !self.at_offset_is(1, '{') {
            return Ok(None);
        }
        let negated = self.peek_is('P');
        let start = self.i + 2;
        let mut end = start;
        while self.at(end).is_some_and(|c| c != u32::from('}')) {
            end += 1;
        }
        let name: String = self.s[start..end.min(self.s.len())]
            .iter()
            .filter_map(|&c| char::from_u32(u32::from(c)))
            .collect();
        let Some((singles, seqs)) = self.data.string_property(&name) else {
            return Ok(None);
        };
        if negated {
            return Err(format!("\\P{{{name}}} names a property of strings"));
        }
        self.i = end + 1;
        let mut set = CharSet::default();
        for (a, b) in singles {
            set.add(a, b);
        }
        set.normalize();
        Ok(Some((set, seqs)))
    }

    fn at_offset_is(&self, k: usize, c: char) -> bool {
        self.at(self.i + k) == Some(u32::from(c))
    }

    /// A built-in class's set (empty when only checking, where no set is needed).
    fn std_set(&self, make: fn() -> CharSet) -> CharSet {
        if self.check {
            CharSet::default()
        } else {
            make()
        }
    }

    fn class_escape(&mut self) -> R<Option<(CharSet, bool)>> {
        let Some(ch) = self.peek().and_then(char::from_u32) else {
            return Ok(None);
        };
        let r = match ch {
            'd' => (self.std_set(digit_set), false),
            'D' => (self.std_set(digit_set), true),
            's' => (self.std_set(space_set), false),
            'S' => (self.std_set(space_set), true),
            'w' => (self.std_set(word_set), false),
            'W' => (self.std_set(word_set), true),
            'p' | 'P' if self.u => {
                self.i += 1;
                if !self.eat('{') {
                    return Err("invalid property name".into());
                }
                let start = self.i;
                while self.peek().is_some_and(|c| c != u32::from('}')) {
                    self.i += 1;
                }
                let text: String = self.s[start..self.i]
                    .iter()
                    .filter_map(|&c| char::from_u32(u32::from(c)))
                    .collect();
                if !self.eat('}') {
                    return Err("invalid property name".into());
                }
                let mut set = CharSet {
                    ranges: self
                        .data
                        .property(&text)
                        .ok_or_else(|| format!("invalid property name {text}"))?,
                };
                set.normalize();
                return Ok(Some((set, ch == 'P')));
            }
            _ => return Ok(None),
        };
        self.i += 1;
        Ok(Some(r))
    }

    fn unicode_escape_value(&mut self, allow_braces: bool) -> R<Option<u32>> {
        // After `\u`.
        if self.peek_is('{') && (self.u || allow_braces) {
            self.i += 1;
            let mut v: u32 = 0;
            let mut any = false;
            while let Some(d) = self
                .peek()
                .and_then(char::from_u32)
                .and_then(|c| c.to_digit(16))
            {
                v = v.saturating_mul(16).saturating_add(d);
                any = true;
                self.i += 1;
                if v > 0x10_FFFF {
                    return Err("invalid unicode escape".into());
                }
            }
            if !any || !self.eat('}') {
                return Err("invalid unicode escape".into());
            }
            return Ok(Some(v));
        }
        let hex4 = |p: &mut Self| -> Option<u32> {
            let mut v = 0;
            for k in 0..4 {
                let d = p
                    .at(p.i + k)
                    .and_then(char::from_u32)
                    .and_then(|c| c.to_digit(16))?;
                v = v * 16 + d;
            }
            p.i += 4;
            Some(v)
        };
        let Some(hi) = hex4(self) else {
            return Ok(None);
        };
        if (self.u || allow_braces) && (0xD800..0xDC00).contains(&hi) && self.at_str("\\u") {
            let save = self.i;
            self.i += 2;
            if let Some(lo) = hex4(self)
                && (0xDC00..0xE000).contains(&lo)
            {
                return Ok(Some(0x1_0000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)));
            }
            self.i = save;
        }
        Ok(Some(hi))
    }

    /// A `CharacterEscape` (after `\`), also used inside classes.
    fn char_escape(&mut self, in_class: bool) -> R<u32> {
        let c = self.peek().ok_or("\\ at end of pattern")?;
        self.i += 1;
        let ch = char::from_u32(c).unwrap_or('\0');
        Ok(match ch {
            't' => 9,
            'n' => 10,
            'v' => 11,
            'f' => 12,
            'r' => 13,
            // `ClassEscape :: b` is a backspace in every mode.
            'b' if in_class => 8,
            'c' => {
                if let Some(l) = self.peek().and_then(char::from_u32)
                    && l.is_ascii_alphabetic()
                {
                    self.i += 1;
                    return Ok(u32::from(l) % 32);
                }
                if !self.u
                    && in_class
                    && let Some(l) = self.peek().and_then(char::from_u32)
                    && (l.is_ascii_digit() || l == '_')
                {
                    self.i += 1;
                    return Ok(u32::from(l) % 32);
                }
                if self.u {
                    return Err("invalid unicode escape".into());
                }
                self.i -= 1;
                u32::from('\\')
            }
            '0' if !self
                .peek()
                .and_then(char::from_u32)
                .is_some_and(|c| c.is_ascii_digit()) =>
            {
                0
            }
            '0'..='7' if !self.u => {
                self.i -= 1;
                self.legacy_octal()
            }
            'x' => {
                let h = |p: &Self, k: usize| {
                    p.at(p.i + k)
                        .and_then(char::from_u32)
                        .and_then(|c| c.to_digit(16))
                };
                if let (Some(a), Some(b)) = (h(self, 0), h(self, 1)) {
                    self.i += 2;
                    a * 16 + b
                } else {
                    if self.u {
                        return Err("invalid escape".into());
                    }
                    u32::from('x')
                }
            }
            'u' => {
                if let Some(v) = self.unicode_escape_value(false)? {
                    v
                } else {
                    if self.u {
                        return Err("invalid unicode escape".into());
                    }
                    u32::from('u')
                }
            }
            '-' if in_class && self.u => u32::from('-'),
            _ => {
                if self.u {
                    if is_syntax_char(c) || ch == '/' {
                        return c_ok(c);
                    }
                    return Err("invalid escape".into());
                }
                if ch == 'k' && self.has_named {
                    return Err("invalid escape".into());
                }
                if in_class && ch == 'b' {
                    return Ok(8);
                }
                self.combine_surrogate(c)
            }
        })
    }

    fn class(&mut self) -> R<Node> {
        if self.v {
            let negate = self.eat('^');
            let (set, strings) = self.v_class_contents()?;
            if negate && !strings.is_empty() {
                return Err("negated class may contain strings".into());
            }
            return Ok(Node::Class {
                set,
                negate,
                strings,
            });
        }
        let negate = self.eat('^');
        let mut set = CharSet::default();
        loop {
            if self.eat(']') {
                break;
            }
            if self.peek().is_none() {
                return Err("unterminated character class".into());
            }
            let a = self.class_atom()?;
            if self.peek_is('-')
                && self.at(self.i + 1) != Some(u32::from(']'))
                && self.at(self.i + 1).is_some()
            {
                self.i += 1;
                let b = self.class_atom()?;
                match (a, b) {
                    (ClassAtom::Char(x), ClassAtom::Char(y)) => {
                        if x > y {
                            return Err("range out of order in character class".into());
                        }
                        if !self.check {
                            set.add(x, y);
                        }
                    }
                    (a, b) => {
                        if self.u {
                            return Err("invalid character class range".into());
                        }
                        if self.check {
                            continue;
                        }
                        add_class_atom(&mut set, a);
                        add_class_atom(&mut set, b);
                        set.add(u32::from('-'), u32::from('-'));
                    }
                }
                continue;
            }
            if self.check {
                continue;
            }
            match a {
                ClassAtom::Char(c) => set.add(c, c),
                ClassAtom::Set(s, neg) => {
                    set.add_set(&if neg { s.complement(0x10_FFFF) } else { s });
                }
            }
        }
        set.normalize();
        Ok(Node::Class {
            set,
            negate,
            strings: Vec::new(),
        })
    }

    fn class_atom(&mut self) -> R<ClassAtom> {
        let c = self.peek().ok_or("unterminated character class")?;
        self.i += 1;
        if c != u32::from('\\') {
            return Ok(ClassAtom::Char(self.combine_surrogate(c)));
        }
        if let Some((s, neg)) = self.class_escape()? {
            return Ok(ClassAtom::Set(s, neg));
        }
        // `\` followed by a decimal digit in a class is a legacy octal (Annex B) or \0.
        if let Some(d) = self.peek().and_then(char::from_u32)
            && d.is_ascii_digit()
            && d != '0'
        {
            if self.u {
                return Err("invalid class escape".into());
            }
            if d >= '8' {
                self.i += 1;
                return Ok(ClassAtom::Char(u32::from(d)));
            }
            return Ok(ClassAtom::Char(self.legacy_octal()));
        }
        Ok(ClassAtom::Char(self.char_escape(true)?))
    }

    // ----- `v`-mode classes -----

    fn v_class_contents(&mut self) -> R<(CharSet, Vec<Vec<u32>>)> {
        // ClassSetExpression: union, intersection (&&) or subtraction (--).
        let (mut set, mut strings) = (CharSet::default(), Vec::new());
        let mut op: Option<&str> = None;
        let mut first = true;
        loop {
            if self.eat(']') {
                break;
            }
            if self.peek().is_none() {
                return Err("unterminated character class".into());
            }
            if self.at_str("&&") || self.at_str("--") {
                let this_op = if self.at_str("&&") { "&&" } else { "--" };
                if first || (op.is_some() && op != Some(this_op)) {
                    return Err("invalid set operation".into());
                }
                op = Some(this_op);
                self.i += 2;
                let (s, st) = self.v_operand()?;
                let (s, st) = self.fold_operand(s, st);
                if this_op == "&&" {
                    set = set.intersect(&s);
                    strings.retain(|x| st.contains(x));
                } else {
                    set = set.subtract(&s);
                    strings.retain(|x| !st.contains(x));
                }
                continue;
            }
            if op.is_some() {
                return Err("invalid set operation".into());
            }
            let (s, st) = self.v_operand_or_range()?;
            let (s, st) = self.fold_operand(s, st);
            set.add_set(&s);
            set.normalize();
            for x in st {
                if !strings.contains(&x) {
                    strings.push(x);
                }
            }
            first = false;
        }
        set.normalize();
        // Single-code-point strings belong to the set.
        let mut multi = Vec::new();
        for st in strings {
            if st.len() == 1 {
                set.add(st[0], st[0]);
            } else {
                multi.push(st);
            }
        }
        set.normalize();
        multi.sort_by_key(|s| std::cmp::Reverse(s.len()));
        Ok((set, multi))
    }

    /// `MaybeSimpleCaseFolding`: with `v` and `i`, every member's simple case folding.
    fn fold_operand(&self, set: CharSet, strings: Vec<Vec<u32>>) -> (CharSet, Vec<Vec<u32>>) {
        if !self.fold {
            return (set, strings);
        }
        let varying = self.data.case_varying(true);
        let mut out = CharSet::default();
        // Members that fold to another code point are replaced by it.
        let mut moved = CharSet::default();
        for &c in varying {
            if set.contains(c) {
                let f = self.data.canonicalize(c, true);
                if f != c {
                    moved.add(c, c);
                    out.add(f, f);
                }
            }
        }
        moved.normalize();
        out.add_set(&set.subtract(&moved));
        out.normalize();
        let mut folded: Vec<Vec<u32>> = Vec::with_capacity(strings.len());
        for s in strings {
            let s: Vec<u32> = s.iter().map(|&c| self.data.canonicalize(c, true)).collect();
            if !folded.contains(&s) {
                folded.push(s);
            }
        }
        (out, folded)
    }

    /// A `v`-mode complement: of every character, or with `i` of every case-folded character.
    fn complement_v(&self, set: &CharSet) -> CharSet {
        let all = if self.fold {
            self.fold_operand(
                CharSet {
                    ranges: vec![(0, 0x10_FFFF)],
                },
                Vec::new(),
            )
            .0
        } else {
            CharSet {
                ranges: vec![(0, 0x10_FFFF)],
            }
        };
        all.subtract(set)
    }

    fn v_operand_or_range(&mut self) -> R<(CharSet, Vec<Vec<u32>>)> {
        let save = self.i;
        if let Some(a) = self.v_single_char()? {
            if self.peek_is('-') && !self.at_str("--") {
                self.i += 1;
                let Some(b) = self.v_single_char()? else {
                    return Err("invalid character class range".into());
                };
                if a > b {
                    return Err("range out of order in character class".into());
                }
                return Ok((
                    CharSet {
                        ranges: vec![(a, b)],
                    },
                    Vec::new(),
                ));
            }
            return Ok((
                CharSet {
                    ranges: vec![(a, a)],
                },
                Vec::new(),
            ));
        }
        self.i = save;
        self.v_operand()
    }

    fn v_operand(&mut self) -> R<(CharSet, Vec<Vec<u32>>)> {
        if self.eat('[') {
            let negate = self.eat('^');
            let (s, st) = self.v_class_contents()?;
            if negate {
                if !st.is_empty() {
                    return Err("negated class may contain strings".into());
                }
                return Ok((self.complement_v(&s), Vec::new()));
            }
            return Ok((s, st));
        }
        if self.at_str("\\q{") {
            self.i += 3;
            let mut strings = Vec::new();
            let mut cur = Vec::new();
            loop {
                let c = self.peek().ok_or("unterminated \\q")?;
                if c == u32::from('}') {
                    self.i += 1;
                    strings.push(cur);
                    break;
                }
                if c == u32::from('|') {
                    self.i += 1;
                    strings.push(std::mem::take(&mut cur));
                    continue;
                }
                self.i += 1;
                if c == u32::from('\\') {
                    cur.push(self.char_escape(true)?);
                } else {
                    cur.push(self.combine_surrogate(c));
                }
            }
            let mut set = CharSet::default();
            let mut multi = Vec::new();
            for s in strings {
                if s.len() == 1 {
                    set.add(s[0], s[0]);
                } else {
                    multi.push(s);
                }
            }
            set.normalize();
            return Ok((set, multi));
        }
        if self.peek_is('\\') {
            self.i += 1;
            if let Some(found) = self.string_property_escape()? {
                return Ok(found);
            }
            if let Some((s, neg)) = self.class_escape()? {
                return Ok((
                    if neg {
                        self.complement_v(&self.fold_operand(s, Vec::new()).0)
                    } else {
                        s
                    },
                    Vec::new(),
                ));
            }
            let c = self.char_escape(true)?;
            return Ok((
                CharSet {
                    ranges: vec![(c, c)],
                },
                Vec::new(),
            ));
        }
        if let Some(c) = self.v_single_char()? {
            return Ok((
                CharSet {
                    ranges: vec![(c, c)],
                },
                Vec::new(),
            ));
        }
        Err("invalid set operand".into())
    }

    /// A single character in a `v`-mode class (not a nested class or escape set).
    fn v_single_char(&mut self) -> R<Option<u32>> {
        let Some(c) = self.peek() else {
            return Ok(None);
        };
        let ch = char::from_u32(c).unwrap_or('\0');
        if ch == '[' || ch == ']' {
            return Ok(None);
        }
        if ch == '\\' {
            let save = self.i;
            self.i += 1;
            if self.at_str("q{") || self.class_escape_ahead() {
                self.i = save;
                return Ok(None);
            }
            let v = self.char_escape(true)?;
            return Ok(Some(v));
        }
        // Syntax characters and doubled punctuators must be escaped.
        if matches!(ch, '(' | ')' | '{' | '}' | '/' | '|' | '-') {
            return Err("invalid character in class".into());
        }
        let double = "&!#$%*+,.:;<=>?@^`~";
        if double.contains(ch) && self.at(self.i + 1) == Some(c) {
            return Err("invalid doubled punctuator in class".into());
        }
        self.i += 1;
        Ok(Some(self.combine_surrogate(c)))
    }

    fn class_escape_ahead(&self) -> bool {
        matches!(
            self.peek().and_then(char::from_u32),
            Some('d' | 'D' | 's' | 'S' | 'w' | 'W' | 'p' | 'P')
        )
    }
}

#[allow(clippy::unnecessary_wraps)] // Native functions share one signature.
const fn c_ok(c: u32) -> R<u32> {
    Ok(c)
}

fn add_class_atom(set: &mut CharSet, x: ClassAtom) {
    match x {
        ClassAtom::Char(c) => set.add(c, c),
        ClassAtom::Set(s, neg) => set.add_set(&if neg { s.complement(0x10_FFFF) } else { s }),
    }
}

enum ClassAtom {
    Char(u32),
    Set(CharSet, bool),
}

/// Orders class strings longest first, as `v`-mode classes try them.
fn longest_first(mut strings: Vec<Vec<u32>>) -> Vec<Vec<u32>> {
    strings.sort_by_key(|s| std::cmp::Reverse(s.len()));
    strings
}

/// Whether two groups at these alternative paths can never both take part in a match: some
/// disjunction holds them in different alternatives.
fn exclusive(a: &[(u32, u32)], b: &[(u32, u32)]) -> bool {
    a.iter()
        .zip(b)
        .take_while(|(x, y)| x.0 == y.0)
        .any(|(x, y)| x.1 != y.1)
}

/// Parses a pattern given as UTF-16 code units.
///
/// # Errors
///
/// * The pattern is not valid for the flags.
pub fn parse_pattern(units: &[u16], flags: Flags, data: &dyn UnicodeData) -> R<Pattern> {
    parse(units, flags, data, false)
}

/// Checks `units` against the pattern grammar and its early errors without building the
/// pattern (no syntax tree, no character sets), so a valid literal costs few allocations.
///
/// # Errors
///
/// * The pattern does not match the grammar for the flags.
pub fn check_pattern(units: &[u16], flags: Flags, data: &dyn UnicodeData) -> R<()> {
    parse(units, flags, data, true).map(drop)
}

fn parse(units: &[u16], flags: Flags, data: &dyn UnicodeData, check: bool) -> R<Pattern> {
    let s = units;
    let unicode_mode = flags.unicode || flags.sets;
    let mut has_named = false;
    {
        // Pre-scan for named groups (affects `\k` handling in non-Unicode mode).
        let mut i = 0;
        while i + 2 < s.len() {
            if s[i] == u16::from(b'\\') {
                i += 2;
                continue;
            }
            if s[i] == u16::from(b'(')
                && s[i + 1] == u16::from(b'?')
                && s[i + 2] == u16::from(b'<')
                && s.get(i + 3)
                    .is_some_and(|&c| c != u16::from(b'=') && c != u16::from(b'!'))
            {
                has_named = true;
            }
            i += 1;
        }
    }
    let mut p = P {
        data,
        s,
        i: 0,
        u: unicode_mode,
        v: flags.sets,
        fold: flags.sets && flags.ignore_case,
        ignore_case: flags.ignore_case,
        groups: 0,
        names: Vec::new(),
        has_named,
        backref_names: Vec::new(),
        path: Vec::new(),
        disjunctions: 0,
        paths: BTreeMap::new(),
        max_backref: 0,
        check,
    };
    let node = p.disjunction()?;
    if p.i != s.len() {
        return Err(if p.peek_is(')') {
            "unmatched ')'".into()
        } else {
            "unexpected character".into()
        });
    }
    if p.max_backref > p.groups && unicode_mode {
        return Err("invalid back reference".into());
    }
    let names = std::mem::take(&mut p.names);
    if check || p.backref_names.is_empty() {
        // Nothing to resolve (checking needs only this error).
        if p.backref_names.iter().any(|n| !p.paths.contains_key(n)) {
            return Err("invalid named capture referenced".into());
        }
        return Ok(Pattern {
            node,
            groups: p.groups,
            names,
        });
    }
    // Resolve named back references. Those to one name share its groups: a pattern may repeat
    // both many times.
    let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, name) in names.iter().enumerate() {
        if let Some(name) = name {
            by_name.entry(name).or_default().push(i + 1);
        }
    }
    let by_name: BTreeMap<&str, Arc<[usize]>> = by_name
        .into_iter()
        .map(|(name, groups)| (name, groups.into()))
        .collect();
    let mut resolved = Vec::new();
    for n in &p.backref_names {
        let Some(groups) = by_name.get(n.as_str()) else {
            return Err("invalid named capture referenced".into());
        };
        resolved.push(groups.clone());
    }
    let node = resolve_named(node, &resolved);
    Ok(Pattern {
        node,
        groups: p.groups,
        names,
    })
}

#[allow(clippy::many_single_char_names)] // Short names follow the spec's algorithm steps.
fn resolve_named(n: Node, resolved: &[Arc<[usize]>]) -> Node {
    match n {
        Node::BackRef(v) => Node::BackRef(match v[..] {
            [x] if x > usize::MAX - 1 - resolved.len() && x < usize::MAX => {
                resolved[usize::MAX - x - 1].clone()
            }
            _ => v,
        }),
        Node::Seq(v) => Node::Seq(v.into_iter().map(|x| resolve_named(x, resolved)).collect()),
        Node::Alt(v) => Node::Alt(v.into_iter().map(|x| resolve_named(x, resolved)).collect()),
        Node::Group(b, i) => Node::Group(Box::new(resolve_named(*b, resolved)), i),
        Node::NonCapture(b) => Node::NonCapture(Box::new(resolve_named(*b, resolved))),
        Node::Modified(b, m) => Node::Modified(Box::new(resolve_named(*b, resolved)), m),
        Node::Look(b, x, y) => Node::Look(Box::new(resolve_named(*b, resolved)), x, y),
        Node::Repeat(b, a, c, d, e, f) => {
            Node::Repeat(Box::new(resolve_named(*b, resolved)), a, c, d, e, f)
        }
        other => other,
    }
}
