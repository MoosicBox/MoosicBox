//! The parsed form of a pattern, kept in arenas so no part of it is recursive (a pattern nested
//! a million levels deep parses, fails the nest limit and drops without deep recursion).

use crate::error::Span;

pub type NodeId = usize;
pub type SetId = usize;

/// A parsed pattern: `nodes[root]` and everything it refers to.
pub struct Ast {
    pub nodes: Vec<Node>,
    pub sets: Vec<ClassSet>,
    pub root: NodeId,
}

pub enum Node {
    Empty(Span),
    /// `(?flags)` on its own: applies to the rest of the enclosing group.
    Flags {
        span: Span,
        flags: Flags,
    },
    Literal(Literal),
    Dot(Span),
    Assertion(Span, AssertionKind),
    ClassUnicode(ClassUnicode),
    ClassPerl(ClassPerl),
    ClassBracketed(ClassBracketed),
    Repetition {
        span: Span,
        kind: RepetitionKind,
        greedy: bool,
        sub: NodeId,
    },
    Group {
        span: Span,
        kind: GroupKind,
        sub: NodeId,
    },
    Alternation {
        span: Span,
        subs: Vec<NodeId>,
    },
    Concat {
        span: Span,
        subs: Vec<NodeId>,
    },
}

impl Node {
    pub const fn span(&self) -> Span {
        match self {
            Self::Empty(span)
            | Self::Dot(span)
            | Self::Assertion(span, _)
            | Self::Flags { span, .. }
            | Self::Repetition { span, .. }
            | Self::Group { span, .. }
            | Self::Alternation { span, .. }
            | Self::Concat { span, .. } => *span,
            Self::Literal(x) => x.span,
            Self::ClassUnicode(x) => x.span,
            Self::ClassPerl(x) => x.span,
            Self::ClassBracketed(x) => x.span,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Literal {
    pub span: Span,
    pub kind: LiteralKind,
    pub c: char,
}

impl Literal {
    /// The byte a `\xNN` escape names (the only literal that can name a non-UTF-8 byte).
    pub fn byte(&self) -> Option<u8> {
        match self.kind {
            LiteralKind::HexFixedX => u8::try_from(self.c).ok(),
            LiteralKind::Other => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiteralKind {
    /// `\xNN`.
    HexFixedX,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssertionKind {
    StartLine,
    EndLine,
    StartText,
    EndText,
    WordBoundary,
    NotWordBoundary,
    WordBoundaryStart,
    WordBoundaryEnd,
    WordBoundaryStartHalf,
    WordBoundaryEndHalf,
}

#[derive(Clone, Debug)]
pub struct ClassUnicode {
    pub span: Span,
    pub negated: bool,
    pub kind: ClassUnicodeKind,
}

#[derive(Clone, Debug)]
pub enum ClassUnicodeKind {
    OneLetter(char),
    Named(String),
    /// `name=value`, `name:value` or `name!=value` (the last negates).
    NamedValue {
        not_equal: bool,
        name: String,
        value: String,
    },
}

impl ClassUnicode {
    pub const fn is_negated(&self) -> bool {
        match self.kind {
            ClassUnicodeKind::NamedValue {
                not_equal: true, ..
            } => !self.negated,
            _ => self.negated,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerlKind {
    Digit,
    Space,
    Word,
}

#[derive(Clone, Copy, Debug)]
pub struct ClassPerl {
    pub span: Span,
    pub kind: PerlKind,
    pub negated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsciiKind {
    Alnum,
    Alpha,
    Ascii,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Word,
    Xdigit,
}

/// An ASCII class: what it is, its name in `[[:name:]]`, and its byte ranges.
type AsciiClass = (AsciiKind, &'static str, &'static [(u8, u8)]);

impl AsciiKind {
    /// Every class.
    const ALL: [AsciiClass; 14] = [
        (
            Self::Alnum,
            "alnum",
            &[(b'0', b'9'), (b'A', b'Z'), (b'a', b'z')],
        ),
        (Self::Alpha, "alpha", &[(b'A', b'Z'), (b'a', b'z')]),
        (Self::Ascii, "ascii", &[(0, 0x7F)]),
        (Self::Blank, "blank", &[(b'\t', b'\t'), (b' ', b' ')]),
        (Self::Cntrl, "cntrl", &[(0, 0x1F), (0x7F, 0x7F)]),
        (Self::Digit, "digit", &[(b'0', b'9')]),
        (Self::Graph, "graph", &[(b'!', b'~')]),
        (Self::Lower, "lower", &[(b'a', b'z')]),
        (Self::Print, "print", &[(b' ', b'~')]),
        (
            Self::Punct,
            "punct",
            &[(b'!', b'/'), (b':', b'@'), (b'[', b'`'), (b'{', b'~')],
        ),
        (Self::Space, "space", &[(b'\t', b'\r'), (b' ', b' ')]),
        (Self::Upper, "upper", &[(b'A', b'Z')]),
        (
            Self::Word,
            "word",
            &[(b'0', b'9'), (b'A', b'Z'), (b'_', b'_'), (b'a', b'z')],
        ),
        (
            Self::Xdigit,
            "xdigit",
            &[(b'0', b'9'), (b'A', b'F'), (b'a', b'f')],
        ),
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(_, n, _)| *n == name)
            .map(|(kind, _, _)| *kind)
    }

    pub fn ranges(self) -> &'static [(u8, u8)] {
        Self::ALL
            .iter()
            .find(|(kind, _, _)| *kind == self)
            .map_or(&[], |(_, _, ranges)| ranges)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ClassBracketed {
    pub span: Span,
    pub negated: bool,
    pub set: SetId,
}

/// A bracketed class's contents: one item, or an operation on two sets.
pub enum ClassSet {
    Item(ClassSetItem),
    BinaryOp {
        span: Span,
        kind: ClassSetOp,
        lhs: SetId,
        rhs: SetId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassSetOp {
    Intersection,
    Difference,
    SymmetricDifference,
}

#[derive(Clone, Debug)]
pub enum ClassSetItem {
    Empty(Span),
    Literal(Literal),
    Range {
        span: Span,
        start: Literal,
        end: Literal,
    },
    Ascii {
        span: Span,
        kind: AsciiKind,
        negated: bool,
    },
    Unicode(ClassUnicode),
    Perl(ClassPerl),
    Bracketed(ClassBracketed),
    Union {
        span: Span,
        items: Vec<Self>,
    },
}

impl ClassSetItem {
    pub const fn span(&self) -> Span {
        match self {
            Self::Empty(span)
            | Self::Range { span, .. }
            | Self::Ascii { span, .. }
            | Self::Union { span, .. } => *span,
            Self::Literal(x) => x.span,
            Self::Unicode(x) => x.span,
            Self::Perl(x) => x.span,
            Self::Bracketed(x) => x.span,
        }
    }
}

impl ClassSet {
    pub const fn span(&self) -> Span {
        match self {
            Self::Item(item) => item.span(),
            Self::BinaryOp { span, .. } => *span,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepetitionKind {
    ZeroOrOne,
    ZeroOrMore,
    OneOrMore,
    Exactly(u32),
    AtLeast(u32),
    Bounded(u32, u32),
}

#[derive(Clone, Debug)]
pub enum GroupKind {
    CaptureIndex(u32),
    CaptureName { index: u32, name: String },
    NonCapturing(Flags),
}

/// The flags one group or flag directive names, in order (`-` negates the flags after it).
#[derive(Clone, Debug, Default)]
pub struct Flags {
    pub items: Vec<FlagsItem>,
}

#[derive(Clone, Copy, Debug)]
pub struct FlagsItem {
    pub span: Span,
    pub kind: FlagsItemKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlagsItemKind {
    Negation,
    Flag(Flag),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    CaseInsensitive,
    MultiLine,
    DotMatchesNewLine,
    SwapGreed,
    Unicode,
    Crlf,
    IgnoreWhitespace,
}

impl Flags {
    /// Adds `item`, or returns the index of an equal item already present.
    pub fn add_item(&mut self, item: FlagsItem) -> Option<usize> {
        if let Some(i) = self.items.iter().position(|x| x.kind == item.kind) {
            return Some(i);
        }
        self.items.push(item);
        None
    }

    /// Whether these flags turn `flag` on (`Some(true)`), off (`Some(false)`) or leave it.
    pub fn state(&self, flag: Flag) -> Option<bool> {
        let mut negated = false;
        for item in &self.items {
            match item.kind {
                FlagsItemKind::Negation => negated = true,
                FlagsItemKind::Flag(f) if f == flag => return Some(!negated),
                FlagsItemKind::Flag(_) => {}
            }
        }
        None
    }
}
