//! The meaning of a parsed pattern: flags resolved, classes as sets, literals as bytes.
//!
//! Translation checks what regex 1.x checks after parsing (Unicode classes where Unicode is off,
//! patterns that could match invalid UTF-8, unknown properties) in the same order, and the
//! constructors simplify the same way, so the compiled program has the shape regex's has where
//! that shape decides which match or which captures a search reports.

use crate::ast::{
    AssertionKind, Ast, ClassBracketed, ClassPerl, ClassSet, ClassSetItem, ClassSetOp,
    ClassUnicode, ClassUnicodeKind, Flag, Flags as AstFlags, FlagsItemKind, GroupKind, Literal,
    Node, NodeId, PerlKind, RepetitionKind,
};
use crate::class::{ByteClass, UnicodeClass, UnitClass};
use crate::error::{Span, SyntaxError, SyntaxErrorKind as Kind};
use crate::unicode::{self, LookupError, Query};
use crate::unicode_tables::perl;

/// A zero-width assertion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Look {
    Start,
    End,
    StartLf,
    EndLf,
    StartCrlf,
    EndCrlf,
    WordAscii,
    WordAsciiNegate,
    WordUnicode,
    WordUnicodeNegate,
    WordStartAscii,
    WordEndAscii,
    WordStartUnicode,
    WordEndUnicode,
    WordStartHalfAscii,
    WordEndHalfAscii,
    WordStartHalfUnicode,
    WordEndHalfUnicode,
    /// ECMAScript `^` with the `m` flag: at the start or after `\n`, `\r`, U+2028 or U+2029.
    StartLineEs,
    /// ECMAScript `$` with the `m` flag: at the end or before a line terminator.
    EndLineEs,
    /// ECMAScript `\b` with the `u` (or `v`) and `i` flags: ASCII word characters, U+017F and
    /// U+212A.
    WordFoldEs,
    /// ECMAScript `\B` with the `u` (or `v`) and `i` flags.
    WordFoldEsNegate,
    /// Not right after a high surrogate code unit.
    NotAfterHighSurrogate,
    /// Not right before a low surrogate code unit.
    NotBeforeLowSurrogate,
    /// Not between the two code units of a surrogate pair.
    NotInsidePair,
}

impl Look {
    /// Every assertion, in declaration order (`ALL[l as usize] == l`).
    pub const ALL: [Self; 25] = [
        Self::Start,
        Self::End,
        Self::StartLf,
        Self::EndLf,
        Self::StartCrlf,
        Self::EndCrlf,
        Self::WordAscii,
        Self::WordAsciiNegate,
        Self::WordUnicode,
        Self::WordUnicodeNegate,
        Self::WordStartAscii,
        Self::WordEndAscii,
        Self::WordStartUnicode,
        Self::WordEndUnicode,
        Self::WordStartHalfAscii,
        Self::WordEndHalfAscii,
        Self::WordStartHalfUnicode,
        Self::WordEndHalfUnicode,
        Self::StartLineEs,
        Self::EndLineEs,
        Self::WordFoldEs,
        Self::WordFoldEsNegate,
        Self::NotAfterHighSurrogate,
        Self::NotBeforeLowSurrogate,
        Self::NotInsidePair,
    ];

    /// Whether this assertion looks at Unicode word characters.
    pub const fn is_unicode_word(self) -> bool {
        matches!(
            self,
            Self::WordUnicode
                | Self::WordUnicodeNegate
                | Self::WordStartUnicode
                | Self::WordEndUnicode
                | Self::WordStartHalfUnicode
                | Self::WordEndHalfUnicode
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Class {
    Unicode(UnicodeClass),
    Bytes(ByteClass),
    /// Code units of a UTF-16 or Latin-1 haystack (never simplified to a literal).
    Units(UnitClass),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hir {
    Empty,
    Literal(Box<[u8]>),
    Class(Class),
    Look(Look),
    Repetition {
        min: u32,
        max: Option<u32>,
        greedy: bool,
        sub: Box<Self>,
    },
    Capture {
        index: u32,
        name: Option<Box<str>>,
        sub: Box<Self>,
    },
    Concat(Vec<Self>),
    Alternation(Vec<Self>),
    /// Unsets groups `first..=last` (zero-width): ECMAScript clears the groups inside a
    /// quantifier at the start of each iteration.
    Clear {
        first: u32,
        last: u32,
    },
}

impl Hir {
    /// Never matches.
    pub const fn fail() -> Self {
        Self::Class(Class::Bytes(ByteClass::empty()))
    }

    fn literal(bytes: Vec<u8>) -> Self {
        if bytes.is_empty() {
            Self::Empty
        } else {
            Self::Literal(bytes.into_boxed_slice())
        }
    }

    pub fn class(class: Class) -> Self {
        if let Class::Units(units) = &class {
            return if units.is_empty() {
                Self::fail()
            } else {
                Self::Class(class)
            };
        }
        let (empty, single) = match &class {
            Class::Unicode(c) => (
                c.is_empty(),
                c.single().map(|ch| ch.to_string().into_bytes()),
            ),
            Class::Bytes(c) => (c.is_empty(), c.single().map(|b| vec![b])),
            Class::Units(_) => unreachable!("unit classes returned above"),
        };
        if empty {
            return Self::fail();
        }
        single.map_or(Self::Class(class), Self::literal)
    }

    fn repetition(mut min: u32, mut max: Option<u32>, greedy: bool, sub: Self) -> Self {
        // A sub-expression that can only match empty repeats at most once.
        if sub.maximum_len() == Some(0) {
            min = min.min(1);
            max = Some(max.map_or(1, |n| n.min(1)));
        }
        match (min, max) {
            (0, Some(0)) => Self::Empty,
            (1, Some(1)) => sub,
            _ => Self::Repetition {
                min,
                max,
                greedy,
                sub: Box::new(sub),
            },
        }
    }

    fn concat(subs: Vec<Self>) -> Self {
        let mut out = Vec::new();
        let mut literal: Option<Vec<u8>> = None;
        let add = |hir: Self, out: &mut Vec<Self>, literal: &mut Option<Vec<u8>>| match hir {
            Self::Literal(bytes) => literal
                .get_or_insert_with(Vec::new)
                .extend_from_slice(&bytes),
            Self::Empty => {}
            hir => {
                if let Some(bytes) = literal.take() {
                    out.push(Self::literal(bytes));
                }
                out.push(hir);
            }
        };
        for sub in subs {
            match sub {
                Self::Concat(inner) => {
                    for hir in inner {
                        add(hir, &mut out, &mut literal);
                    }
                }
                hir => add(hir, &mut out, &mut literal),
            }
        }
        if let Some(bytes) = literal.take() {
            out.push(Self::literal(bytes));
        }
        match out.len() {
            0 => Self::Empty,
            1 => out.pop().unwrap_or(Self::Empty),
            _ => Self::Concat(out),
        }
    }

    fn alternation(subs: Vec<Self>) -> Self {
        let mut out = Vec::with_capacity(subs.len());
        for sub in subs {
            match sub {
                Self::Alternation(inner) => out.extend(inner),
                hir => out.push(hir),
            }
        }
        match out.len() {
            0 => return Self::fail(),
            1 => return out.pop().unwrap_or_else(Self::fail),
            _ => {}
        }
        // Alternations of single characters, single bytes or classes are one class.
        if let Some(chars) = out.iter().map(single_char).collect::<Option<Vec<_>>>() {
            return Self::class(Class::Unicode(UnicodeClass::new(
                chars.into_iter().map(|c| (c, c)),
            )));
        }
        if let Some(bytes) = out.iter().map(single_byte).collect::<Option<Vec<_>>>() {
            return Self::class(Class::Bytes(ByteClass::new(
                bytes.into_iter().map(|b| (b, b)),
            )));
        }
        if let Some(class) = union_as_unicode(&out) {
            return Self::class(Class::Unicode(class));
        }
        if let Some(class) = union_as_bytes(&out) {
            return Self::class(Class::Bytes(class));
        }
        Self::Alternation(out)
    }

    /// The fewest bytes a match can be, or `None` if it can never match.
    pub fn minimum_len(&self) -> Option<usize> {
        match self {
            Self::Empty | Self::Look(_) | Self::Clear { .. } | Self::Repetition { min: 0, .. } => {
                Some(0)
            }
            Self::Literal(bytes) => Some(bytes.len()),
            Self::Class(Class::Unicode(c)) => c.ranges().first().map(|r| r.0.len_utf8()),
            Self::Class(Class::Bytes(c)) => (!c.is_empty()).then_some(1),
            Self::Class(Class::Units(c)) => (!c.is_empty()).then_some(1),
            Self::Repetition { min, sub, .. } => sub
                .minimum_len()
                .map(|len| len.saturating_mul(usize::try_from(*min).unwrap_or(usize::MAX))),
            Self::Capture { sub, .. } => sub.minimum_len(),
            Self::Concat(subs) => subs.iter().try_fold(0_usize, |sum, sub| {
                Some(sum.saturating_add(sub.minimum_len()?))
            }),
            // An alternative that can never match does not keep the others from it.
            Self::Alternation(subs) => subs.iter().filter_map(Self::minimum_len).min(),
        }
    }

    /// The most bytes a match can be, or `None` if unbounded or it can never match.
    pub fn maximum_len(&self) -> Option<usize> {
        match self {
            Self::Empty | Self::Look(_) | Self::Clear { .. } => Some(0),
            Self::Literal(bytes) => Some(bytes.len()),
            Self::Class(Class::Unicode(c)) => c.ranges().last().map(|r| r.1.len_utf8()),
            Self::Class(Class::Bytes(c)) => (!c.is_empty()).then_some(1),
            Self::Class(Class::Units(c)) => (!c.is_empty()).then_some(1),
            Self::Repetition { max, sub, .. } => {
                let max = usize::try_from((*max)?).ok()?;
                sub.maximum_len()?.checked_mul(max)
            }
            Self::Capture { sub, .. } => sub.maximum_len(),
            Self::Concat(subs) => subs
                .iter()
                .try_fold(0_usize, |sum, sub| sum.checked_add(sub.maximum_len()?)),
            Self::Alternation(subs) => subs
                .iter()
                .map(Self::maximum_len)
                .collect::<Option<Vec<_>>>()?
                .into_iter()
                .max(),
        }
    }

    /// Calls `f` with every assertion in this expression.
    pub fn visit_looks(&self, f: &mut impl FnMut(Look)) {
        match self {
            Self::Look(look) => f(*look),
            Self::Repetition { sub, .. } | Self::Capture { sub, .. } => sub.visit_looks(f),
            Self::Concat(subs) | Self::Alternation(subs) => {
                for sub in subs {
                    sub.visit_looks(f);
                }
            }
            Self::Empty | Self::Literal(_) | Self::Class(_) | Self::Clear { .. } => {}
        }
    }
}

fn single_char(hir: &Hir) -> Option<char> {
    let Hir::Literal(bytes) = hir else {
        return None;
    };
    let s = std::str::from_utf8(bytes).ok()?;
    let mut chars = s.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

fn single_byte(hir: &Hir) -> Option<u8> {
    match hir {
        Hir::Literal(bytes) if bytes.len() == 1 => Some(bytes[0]),
        _ => None,
    }
}

fn union_as_unicode(hirs: &[Hir]) -> Option<UnicodeClass> {
    let mut class = UnicodeClass::empty();
    for hir in hirs {
        match hir {
            Hir::Class(Class::Unicode(c)) => class.union(c),
            Hir::Class(Class::Bytes(c)) if c.is_ascii() => class.union(&c.to_unicode()),
            _ => return None,
        }
    }
    Some(class)
}

fn union_as_bytes(hirs: &[Hir]) -> Option<ByteClass> {
    let mut class = ByteClass::empty();
    for hir in hirs {
        match hir {
            Hir::Class(Class::Bytes(c)) => class.union(c),
            Hir::Class(Class::Unicode(c)) if c.is_ascii() => {
                class.union(&ByteClass::new(c.ranges().iter().map(|&(a, b)| {
                    (u8::try_from(a).unwrap_or(0), u8::try_from(b).unwrap_or(0))
                })));
            }
            _ => return None,
        }
    }
    Some(class)
}

/// The flags in effect at a point of the pattern; `None` is the default.
#[derive(Clone, Copy, Debug, Default)]
pub struct Flags {
    case_insensitive: Option<bool>,
    multi_line: Option<bool>,
    dot_matches_new_line: Option<bool>,
    swap_greed: Option<bool>,
    unicode: Option<bool>,
    crlf: Option<bool>,
}

impl Flags {
    pub const fn initial(case_insensitive: bool, unicode: bool) -> Self {
        Self {
            case_insensitive: if case_insensitive { Some(true) } else { None },
            multi_line: None,
            dot_matches_new_line: None,
            swap_greed: None,
            unicode: if unicode { None } else { Some(false) },
            crlf: None,
        }
    }

    fn from_ast(ast: &AstFlags) -> Self {
        let mut flags = Self::default();
        let mut enable = true;
        for item in &ast.items {
            match item.kind {
                FlagsItemKind::Negation => enable = false,
                FlagsItemKind::Flag(flag) => {
                    let slot = match flag {
                        Flag::CaseInsensitive => &mut flags.case_insensitive,
                        Flag::MultiLine => &mut flags.multi_line,
                        Flag::DotMatchesNewLine => &mut flags.dot_matches_new_line,
                        Flag::SwapGreed => &mut flags.swap_greed,
                        Flag::Unicode => &mut flags.unicode,
                        Flag::Crlf => &mut flags.crlf,
                        Flag::IgnoreWhitespace => continue,
                    };
                    *slot = Some(enable);
                }
            }
        }
        flags
    }

    const fn merge(mut self, previous: Self) -> Self {
        macro_rules! inherit {
            ($($field:ident),*) => {$(
                if self.$field.is_none() {
                    self.$field = previous.$field;
                }
            )*};
        }
        inherit!(
            case_insensitive,
            multi_line,
            dot_matches_new_line,
            swap_greed,
            unicode,
            crlf
        );
        self
    }

    fn case_insensitive(self) -> bool {
        self.case_insensitive.unwrap_or(false)
    }
    fn multi_line(self) -> bool {
        self.multi_line.unwrap_or(false)
    }
    fn dot_matches_new_line(self) -> bool {
        self.dot_matches_new_line.unwrap_or(false)
    }
    fn swap_greed(self) -> bool {
        self.swap_greed.unwrap_or(false)
    }
    fn unicode(self) -> bool {
        self.unicode.unwrap_or(true)
    }
    fn crlf(self) -> bool {
        self.crlf.unwrap_or(false)
    }
}

type Result<T> = std::result::Result<T, SyntaxError>;

const fn error(span: Span, kind: Kind) -> SyntaxError {
    SyntaxError { kind, span }
}

/// Translates `ast` with `flags` in effect at its start. `utf8` rejects anything that could
/// match invalid UTF-8 (a `&str` regex).
pub fn translate(ast: &Ast, flags: Flags, utf8: bool) -> Result<Hir> {
    let mut translator = Translator { ast, flags, utf8 };
    translator.node(ast.root)
}

struct Translator<'a> {
    ast: &'a Ast,
    flags: Flags,
    utf8: bool,
}

/// A class being built inside brackets: characters when Unicode is on, bytes when off.
enum SetClass {
    Unicode(UnicodeClass),
    Bytes(ByteClass),
}

impl Translator<'_> {
    fn node(&mut self, id: NodeId) -> Result<Hir> {
        let ast = self.ast;
        match &ast.nodes[id] {
            Node::Empty(_) => Ok(Hir::Empty),
            Node::Flags { flags, .. } => {
                self.flags = Flags::from_ast(flags).merge(self.flags);
                Ok(Hir::Empty)
            }
            Node::Literal(lit) => self.literal(lit),
            Node::Dot(span) => self.dot(*span),
            Node::Assertion(_, kind) => Ok(Hir::Look(self.assertion(*kind))),
            Node::ClassPerl(class) => self.perl_class(class).map(|c| Hir::class(set_class(c))),
            Node::ClassUnicode(class) => self
                .unicode_class(class)
                .map(|c| Hir::class(Class::Unicode(c))),
            Node::ClassBracketed(class) => {
                let built = self.bracketed(class)?;
                Ok(Hir::class(set_class(built)))
            }
            Node::Repetition {
                kind, greedy, sub, ..
            } => {
                let sub = self.node(*sub)?;
                let (min, max) = match *kind {
                    RepetitionKind::ZeroOrOne => (0, Some(1)),
                    RepetitionKind::ZeroOrMore => (0, None),
                    RepetitionKind::OneOrMore => (1, None),
                    RepetitionKind::Exactly(n) => (n, Some(n)),
                    RepetitionKind::AtLeast(n) => (n, None),
                    RepetitionKind::Bounded(m, n) => (m, Some(n)),
                };
                let greedy = if self.flags.swap_greed() {
                    !greedy
                } else {
                    *greedy
                };
                Ok(Hir::repetition(min, max, greedy, sub))
            }
            Node::Group { kind, sub, .. } => {
                let old = self.flags;
                if let GroupKind::NonCapturing(flags) = kind {
                    self.flags = Flags::from_ast(flags).merge(old);
                }
                let sub = self.node(*sub);
                self.flags = old;
                let sub = sub?;
                Ok(match kind {
                    GroupKind::CaptureIndex(index) => Hir::Capture {
                        index: *index,
                        name: None,
                        sub: Box::new(sub),
                    },
                    GroupKind::CaptureName { index, name } => Hir::Capture {
                        index: *index,
                        name: Some(name.as_str().into()),
                        sub: Box::new(sub),
                    },
                    GroupKind::NonCapturing(_) => sub,
                })
            }
            Node::Concat { subs, .. } => {
                let subs = subs
                    .iter()
                    .map(|s| self.node(*s))
                    .collect::<Result<Vec<_>>>()?;
                Ok(Hir::concat(subs))
            }
            Node::Alternation { subs, .. } => {
                let subs = subs
                    .iter()
                    .map(|s| self.node(*s))
                    .collect::<Result<Vec<_>>>()?;
                Ok(Hir::alternation(subs))
            }
        }
    }

    /// A literal as a character, or as a raw byte (`\xNN` above `\x7F` with Unicode off).
    fn literal_scalar(&self, lit: &Literal) -> Result<std::result::Result<char, u8>> {
        if self.flags.unicode() {
            return Ok(Ok(lit.c));
        }
        match lit.byte() {
            None => Ok(Ok(lit.c)),
            Some(byte) if byte <= 0x7F => Ok(Ok(char::from(byte))),
            Some(_) if self.utf8 => Err(error(lit.span, Kind::InvalidUtf8)),
            Some(byte) => Ok(Err(byte)),
        }
    }

    fn literal(&self, lit: &Literal) -> Result<Hir> {
        let c = match self.literal_scalar(lit)? {
            Err(byte) => return Ok(Hir::literal(vec![byte])),
            Ok(c) => c,
        };
        if self.flags.case_insensitive() {
            if self.flags.unicode() {
                let mut class = UnicodeClass::new([(c, c)]);
                class.case_fold();
                return Ok(Hir::class(Class::Unicode(class)));
            }
            if c.is_ascii_alphabetic() {
                let b = u8::try_from(c).unwrap_or(0);
                let mut class = ByteClass::new([(b, b)]);
                class.case_fold();
                return Ok(Hir::class(Class::Bytes(class)));
            }
        }
        Ok(Hir::literal(c.to_string().into_bytes()))
    }

    fn dot(&self, span: Span) -> Result<Hir> {
        let flags = self.flags;
        if self.utf8 && !flags.unicode() {
            return Err(error(span, Kind::InvalidUtf8));
        }
        let except: &[u8] = if flags.dot_matches_new_line() {
            &[]
        } else if flags.crlf() {
            b"\r\n"
        } else {
            b"\n"
        };
        Ok(Hir::class(if flags.unicode() {
            let mut class =
                UnicodeClass::new(except.iter().map(|&b| (char::from(b), char::from(b))));
            class.negate();
            Class::Unicode(class)
        } else {
            let mut class = ByteClass::new(except.iter().map(|&b| (b, b)));
            class.negate();
            Class::Bytes(class)
        }))
    }

    fn assertion(&self, kind: AssertionKind) -> Look {
        let (unicode, multi_line, crlf) = (
            self.flags.unicode(),
            self.flags.multi_line(),
            self.flags.crlf(),
        );
        let word = |ascii, uni| if unicode { uni } else { ascii };
        match kind {
            AssertionKind::StartLine if multi_line && crlf => Look::StartCrlf,
            AssertionKind::StartLine if multi_line => Look::StartLf,
            AssertionKind::StartLine | AssertionKind::StartText => Look::Start,
            AssertionKind::EndLine if multi_line && crlf => Look::EndCrlf,
            AssertionKind::EndLine if multi_line => Look::EndLf,
            AssertionKind::EndLine | AssertionKind::EndText => Look::End,
            AssertionKind::WordBoundary => word(Look::WordAscii, Look::WordUnicode),
            AssertionKind::NotWordBoundary => word(Look::WordAsciiNegate, Look::WordUnicodeNegate),
            AssertionKind::WordBoundaryStart => word(Look::WordStartAscii, Look::WordStartUnicode),
            AssertionKind::WordBoundaryEnd => word(Look::WordEndAscii, Look::WordEndUnicode),
            AssertionKind::WordBoundaryStartHalf => {
                word(Look::WordStartHalfAscii, Look::WordStartHalfUnicode)
            }
            AssertionKind::WordBoundaryEndHalf => {
                word(Look::WordEndHalfAscii, Look::WordEndHalfUnicode)
            }
        }
    }

    fn perl_class(&self, class: &ClassPerl) -> Result<SetClass> {
        if self.flags.unicode() {
            let ranges = match class.kind {
                PerlKind::Digit => perl::DECIMAL_NUMBER,
                PerlKind::Space => perl::WHITE_SPACE,
                PerlKind::Word => perl::PERL_WORD,
            };
            let mut set = UnicodeClass::new(ranges.iter().copied());
            if class.negated {
                set.negate();
            }
            return Ok(SetClass::Unicode(set));
        }
        let ascii = match class.kind {
            PerlKind::Digit => crate::ast::AsciiKind::Digit,
            PerlKind::Space => crate::ast::AsciiKind::Space,
            PerlKind::Word => crate::ast::AsciiKind::Word,
        };
        let mut set = ByteClass::new(ascii.ranges().iter().copied());
        if class.negated {
            set.negate();
        }
        if self.utf8 && !set.is_ascii() {
            return Err(error(class.span, Kind::InvalidUtf8));
        }
        Ok(SetClass::Bytes(set))
    }

    fn unicode_class(&self, class: &ClassUnicode) -> Result<UnicodeClass> {
        if !self.flags.unicode() {
            return Err(error(class.span, Kind::UnicodeNotAllowed));
        }
        let query = match &class.kind {
            ClassUnicodeKind::OneLetter(c) => Query::OneLetter(*c),
            ClassUnicodeKind::Named(name) => Query::Binary(name),
            ClassUnicodeKind::NamedValue { name, value, .. } => Query::ByValue { name, value },
        };
        let mut set = unicode::class(&query).map_err(|e| {
            error(
                class.span,
                match e {
                    LookupError::PropertyNotFound => Kind::UnicodePropertyNotFound,
                    LookupError::PropertyValueNotFound => Kind::UnicodePropertyValueNotFound,
                },
            )
        })?;
        if self.flags.case_insensitive() {
            set.case_fold();
        }
        if class.is_negated() {
            set.negate();
        }
        Ok(set)
    }

    fn bracketed(&self, class: &ClassBracketed) -> Result<SetClass> {
        let mut set = self.set(class.set)?;
        self.fold_and_negate(&mut set, class.negated, class.span)?;
        Ok(set)
    }

    fn fold_and_negate(&self, set: &mut SetClass, negated: bool, span: Span) -> Result<()> {
        match set {
            SetClass::Unicode(c) => {
                if self.flags.case_insensitive() {
                    c.case_fold();
                }
                if negated {
                    c.negate();
                }
            }
            SetClass::Bytes(c) => {
                if self.flags.case_insensitive() {
                    c.case_fold();
                }
                if negated {
                    c.negate();
                }
                if self.utf8 && !c.is_ascii() {
                    return Err(error(span, Kind::InvalidUtf8));
                }
            }
        }
        Ok(())
    }

    fn empty_set(&self) -> SetClass {
        if self.flags.unicode() {
            SetClass::Unicode(UnicodeClass::empty())
        } else {
            SetClass::Bytes(ByteClass::empty())
        }
    }

    fn set(&self, id: crate::ast::SetId) -> Result<SetClass> {
        match &self.ast.sets[id] {
            ClassSet::Item(item) => {
                let mut out = self.empty_set();
                self.item(item, &mut out)?;
                Ok(out)
            }
            ClassSet::BinaryOp { kind, lhs, rhs, .. } => {
                let mut lhs = self.set(*lhs)?;
                let mut rhs = self.set(*rhs)?;
                match (&mut lhs, &mut rhs) {
                    (SetClass::Unicode(l), SetClass::Unicode(r)) => {
                        if self.flags.case_insensitive() {
                            r.case_fold();
                            l.case_fold();
                        }
                        apply(l, r, *kind);
                    }
                    (SetClass::Bytes(l), SetClass::Bytes(r)) => {
                        if self.flags.case_insensitive() {
                            r.case_fold();
                            l.case_fold();
                        }
                        apply(l, r, *kind);
                    }
                    _ => unreachable!("both sides of a set operation share the Unicode flag"),
                }
                Ok(lhs)
            }
        }
    }

    /// Adds `item` to `out`.
    fn item(&self, item: &ClassSetItem, out: &mut SetClass) -> Result<()> {
        match item {
            ClassSetItem::Empty(_) => {}
            ClassSetItem::Literal(lit) => match out {
                SetClass::Unicode(c) => c.push(lit.c, lit.c),
                SetClass::Bytes(c) => {
                    let b = self.class_literal_byte(lit)?;
                    c.push(b, b);
                }
            },
            ClassSetItem::Range { start, end, .. } => match out {
                SetClass::Unicode(c) => c.push(start.c, end.c),
                SetClass::Bytes(c) => {
                    let (a, b) = (
                        self.class_literal_byte(start)?,
                        self.class_literal_byte(end)?,
                    );
                    c.push(a, b);
                }
            },
            ClassSetItem::Ascii {
                span,
                kind,
                negated,
            } => {
                let ranges = kind.ranges();
                let mut set = match out {
                    SetClass::Unicode(_) => SetClass::Unicode(UnicodeClass::new(
                        ranges.iter().map(|&(a, b)| (char::from(a), char::from(b))),
                    )),
                    SetClass::Bytes(_) => SetClass::Bytes(ByteClass::new(ranges.iter().copied())),
                };
                self.fold_and_negate(&mut set, *negated, *span)?;
                union(out, &set);
            }
            ClassSetItem::Unicode(class) => {
                let set = self.unicode_class(class)?;
                union(out, &SetClass::Unicode(set));
            }
            ClassSetItem::Perl(class) => {
                let set = self.perl_class(class)?;
                union(out, &set);
            }
            ClassSetItem::Bracketed(class) => {
                let set = self.bracketed(class)?;
                union(out, &set);
            }
            ClassSetItem::Union { items, .. } => {
                for item in items {
                    self.item(item, out)?;
                }
            }
        }
        Ok(())
    }

    fn class_literal_byte(&self, lit: &Literal) -> Result<u8> {
        match self.literal_scalar(lit)? {
            Err(byte) => Ok(byte),
            Ok(c) => u8::try_from(c)
                .ok()
                .filter(u8::is_ascii)
                .ok_or_else(|| error(lit.span, Kind::UnicodeNotAllowed)),
        }
    }
}

fn apply<T: crate::class::Bound>(
    lhs: &mut crate::class::Class<T>,
    rhs: &crate::class::Class<T>,
    op: ClassSetOp,
) {
    match op {
        ClassSetOp::Intersection => lhs.intersect(rhs),
        ClassSetOp::Difference => lhs.difference(rhs),
        ClassSetOp::SymmetricDifference => lhs.symmetric_difference(rhs),
    }
}

fn union(out: &mut SetClass, set: &SetClass) {
    match (out, set) {
        (SetClass::Unicode(a), SetClass::Unicode(b)) => a.union(b),
        (SetClass::Bytes(a), SetClass::Bytes(b)) => a.union(b),
        // A Unicode class item inside a byte class was rejected before reaching here.
        _ => {}
    }
}

fn set_class(set: SetClass) -> Class {
    match set {
        SetClass::Unicode(c) => Class::Unicode(c),
        SetClass::Bytes(c) => Class::Bytes(c),
    }
}
