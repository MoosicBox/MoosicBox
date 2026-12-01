//! Pattern text to [`Ast`]: regex 1.x's syntax, accepting and rejecting exactly what it does,
//! with the same spans in every error.
//!
//! Groups and bracketed classes are parsed with explicit stacks (no recursion), and the nest
//! limit is checked once the whole pattern is parsed, in the order regex 1.x checks it, so the
//! first offending group or class is the one reported.

use crate::ast::{
    AsciiKind, AssertionKind, Ast, ClassBracketed, ClassPerl, ClassSet, ClassSetItem, ClassSetOp,
    ClassUnicode, ClassUnicodeKind, Flag, Flags, FlagsItem, FlagsItemKind, GroupKind, Literal,
    LiteralKind, Node, NodeId, PerlKind, RepetitionKind, SetId,
};
use crate::error::{Position, Span, SyntaxError, SyntaxErrorKind as Kind};

type Result<T> = std::result::Result<T, SyntaxError>;

/// The deepest nesting of groups, repetitions and classes a pattern may have.
const NEST_LIMIT: u32 = 250;

pub fn parse(pattern: &str) -> Result<Ast> {
    let mut parser = Parser {
        pattern,
        pos: Position {
            offset: 0,
            line: 1,
            column: 1,
        },
        capture_index: 0,
        ignore_whitespace: false,
        nodes: Vec::new(),
        sets: Vec::new(),
        group_stack: Vec::new(),
        class_stack: Vec::new(),
        capture_names: Vec::new(),
    };
    let root = parser.parse()?;
    let ast = Ast {
        nodes: parser.nodes,
        sets: parser.sets,
        root,
    };
    check_nesting(&ast)?;
    Ok(ast)
}

/// A concatenation being built: its start and the nodes so far.
struct Concat {
    span: Span,
    subs: Vec<NodeId>,
}

/// A group whose `(` has been read, or an alternation whose `|` has.
enum GroupState {
    Group {
        concat: Concat,
        span: Span,
        kind: GroupKind,
        ignore_whitespace: bool,
    },
    Alternation {
        span: Span,
        subs: Vec<NodeId>,
    },
}

/// A bracketed class whose `[` has been read, or a set operator whose left side has.
enum ClassState {
    Open {
        union: Union,
        span: Span,
        negated: bool,
    },
    Op {
        kind: ClassSetOp,
        lhs: ClassSet,
    },
}

/// The items of a class union being built.
struct Union {
    span: Span,
    items: Vec<ClassSetItem>,
}

impl Union {
    fn push(&mut self, item: ClassSetItem) {
        if self.items.is_empty() {
            self.span.start = item.span().start;
        }
        self.span.end = item.span().end;
        self.items.push(item);
    }

    /// One item stands for itself; none is an empty item; more are a union.
    fn into_item(mut self) -> ClassSetItem {
        match self.items.len() {
            0 => ClassSetItem::Empty(self.span),
            1 => self.items.pop().unwrap_or(ClassSetItem::Empty(self.span)),
            _ => ClassSetItem::Union {
                span: self.span,
                items: self.items,
            },
        }
    }
}

/// What an escape or single character parsed to, before its context decides what it may be.
enum Primitive {
    Literal(Literal),
    Assertion(Span, AssertionKind),
    Dot(Span),
    Perl(ClassPerl),
    Unicode(ClassUnicode),
}

impl Primitive {
    const fn span(&self) -> Span {
        match self {
            Self::Literal(x) => x.span,
            Self::Assertion(span, _) | Self::Dot(span) => *span,
            Self::Perl(x) => x.span,
            Self::Unicode(x) => x.span,
        }
    }
}

struct Parser<'p> {
    pattern: &'p str,
    pos: Position,
    capture_index: u32,
    ignore_whitespace: bool,
    nodes: Vec<Node>,
    sets: Vec<ClassSet>,
    group_stack: Vec<GroupState>,
    class_stack: Vec<ClassState>,
    /// Capture names seen, sorted, with where each was first named.
    capture_names: Vec<(String, Span)>,
}

const fn error(span: Span, kind: Kind) -> SyntaxError {
    SyntaxError { kind, span }
}

const fn is_meta_character(c: char) -> bool {
    matches!(
        c,
        '\\' | '.'
            | '+'
            | '*'
            | '?'
            | '('
            | ')'
            | '|'
            | '['
            | ']'
            | '{'
            | '}'
            | '^'
            | '$'
            | '#'
            | '&'
            | '-'
            | '~'
    )
}

const fn is_escapeable_character(c: char) -> bool {
    if is_meta_character(c) {
        return true;
    }
    c.is_ascii() && !c.is_ascii_alphanumeric() && c != '<' && c != '>'
}

fn is_capture_char(c: char, first: bool) -> bool {
    if first {
        c == '_' || c.is_alphabetic()
    } else {
        c == '_' || c == '.' || c == '[' || c == ']' || c.is_alphanumeric()
    }
}

impl Parser<'_> {
    fn add(&mut self, node: Node) -> NodeId {
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    fn add_set(&mut self, set: ClassSet) -> SetId {
        self.sets.push(set);
        self.sets.len() - 1
    }

    fn concat_into_node(&mut self, mut concat: Concat) -> NodeId {
        match concat.subs.len() {
            0 => self.add(Node::Empty(concat.span)),
            1 => concat.subs.pop().unwrap_or_default(),
            _ => self.add(Node::Concat {
                span: concat.span,
                subs: concat.subs,
            }),
        }
    }

    const fn is_eof(&self) -> bool {
        self.pos.offset == self.pattern.len()
    }

    /// The current character; only called before the end.
    fn char(&self) -> char {
        self.char_at(self.pos.offset)
    }

    fn char_at(&self, offset: usize) -> char {
        self.pattern[offset..].chars().next().unwrap_or('\0')
    }

    const fn span(&self) -> Span {
        Span::splat(self.pos)
    }

    fn span_char(&self) -> Span {
        let c = self.char();
        let mut next = Position {
            offset: self.pos.offset + c.len_utf8(),
            line: self.pos.line,
            column: self.pos.column + 1,
        };
        if c == '\n' {
            next.line += 1;
            next.column = 1;
        }
        Span::new(self.pos, next)
    }

    /// Moves past the current character; whether another follows.
    fn bump(&mut self) -> bool {
        if self.is_eof() {
            return false;
        }
        let c = self.char();
        if c == '\n' {
            self.pos.line += 1;
            self.pos.column = 1;
        } else {
            self.pos.column += 1;
        }
        self.pos.offset += c.len_utf8();
        !self.is_eof()
    }

    fn bump_if(&mut self, prefix: &str) -> bool {
        if self.pattern[self.pos.offset..].starts_with(prefix) {
            for _ in 0..prefix.chars().count() {
                self.bump();
            }
            true
        } else {
            false
        }
    }

    fn is_lookaround_prefix(&mut self) -> bool {
        self.bump_if("?=") || self.bump_if("?!") || self.bump_if("?<=") || self.bump_if("?<!")
    }

    fn bump_and_bump_space(&mut self) -> bool {
        if !self.bump() {
            return false;
        }
        self.bump_space();
        !self.is_eof()
    }

    /// In `x` mode, skips whitespace and `#` comments.
    fn bump_space(&mut self) {
        if !self.ignore_whitespace {
            return;
        }
        while !self.is_eof() {
            if self.char().is_whitespace() {
                self.bump();
            } else if self.char() == '#' {
                self.bump();
                while !self.is_eof() {
                    let c = self.char();
                    self.bump();
                    if c == '\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        if self.is_eof() {
            return None;
        }
        self.pattern[self.pos.offset + self.char().len_utf8()..]
            .chars()
            .next()
    }

    fn peek_space(&self) -> Option<char> {
        if !self.ignore_whitespace {
            return self.peek();
        }
        if self.is_eof() {
            return None;
        }
        let mut start = self.pos.offset + self.char().len_utf8();
        let mut in_comment = false;
        for (i, c) in self.pattern[start..].char_indices() {
            if c.is_whitespace() {
                continue;
            }
            if !in_comment && c == '#' {
                in_comment = true;
            } else if in_comment && c == '\n' {
                in_comment = false;
            } else {
                start += i;
                break;
            }
        }
        self.pattern[start..].chars().next()
    }

    fn next_capture_index(&mut self, span: Span) -> Result<u32> {
        self.capture_index = self
            .capture_index
            .checked_add(1)
            .ok_or_else(|| error(span, Kind::CaptureLimitExceeded))?;
        Ok(self.capture_index)
    }

    fn add_capture_name(&mut self, name: &str, span: Span) -> Result<()> {
        match self
            .capture_names
            .binary_search_by(|(n, _)| n.as_str().cmp(name))
        {
            Err(i) => {
                self.capture_names.insert(i, (name.to_string(), span));
                Ok(())
            }
            Ok(i) => Err(error(
                span,
                Kind::GroupNameDuplicate {
                    original: self.capture_names[i].1,
                },
            )),
        }
    }

    fn parse(&mut self) -> Result<NodeId> {
        let mut concat = Concat {
            span: self.span(),
            subs: Vec::new(),
        };
        loop {
            self.bump_space();
            if self.is_eof() {
                break;
            }
            match self.char() {
                '(' => concat = self.push_group(concat)?,
                ')' => concat = self.pop_group(concat)?,
                '|' => concat = self.push_alternate(concat),
                '[' => {
                    let class = self.parse_set_class()?;
                    concat.subs.push(self.add(Node::ClassBracketed(class)));
                }
                '?' => {
                    concat = self.parse_uncounted_repetition(concat, RepetitionKind::ZeroOrOne)?;
                }
                '*' => {
                    concat = self.parse_uncounted_repetition(concat, RepetitionKind::ZeroOrMore)?;
                }
                '+' => {
                    concat = self.parse_uncounted_repetition(concat, RepetitionKind::OneOrMore)?;
                }
                '{' => concat = self.parse_counted_repetition(concat)?,
                _ => {
                    let node = match self.parse_primitive()? {
                        Primitive::Literal(x) => Node::Literal(x),
                        Primitive::Assertion(span, kind) => Node::Assertion(span, kind),
                        Primitive::Dot(span) => Node::Dot(span),
                        Primitive::Perl(x) => Node::ClassPerl(x),
                        Primitive::Unicode(x) => Node::ClassUnicode(x),
                    };
                    concat.subs.push(self.add(node));
                }
            }
        }
        self.pop_group_end(concat)
    }

    fn push_alternate(&mut self, mut concat: Concat) -> Concat {
        concat.span.end = self.pos;
        let start = concat.span.start;
        let node = self.concat_into_node(concat);
        if let Some(GroupState::Alternation { subs, .. }) = self.group_stack.last_mut() {
            subs.push(node);
        } else {
            self.group_stack.push(GroupState::Alternation {
                span: Span::new(start, self.pos),
                subs: vec![node],
            });
        }
        self.bump();
        Concat {
            span: self.span(),
            subs: Vec::new(),
        }
    }

    fn push_group(&mut self, mut concat: Concat) -> Result<Concat> {
        match self.parse_group()? {
            Ok((span, flags)) => {
                if let Some(v) = flags.state(Flag::IgnoreWhitespace) {
                    self.ignore_whitespace = v;
                }
                concat.subs.push(self.add(Node::Flags { span, flags }));
                Ok(concat)
            }
            Err((span, kind)) => {
                let old = self.ignore_whitespace;
                let new = match &kind {
                    GroupKind::NonCapturing(flags) => flags.state(Flag::IgnoreWhitespace),
                    _ => None,
                }
                .unwrap_or(old);
                self.group_stack.push(GroupState::Group {
                    concat,
                    span,
                    kind,
                    ignore_whitespace: old,
                });
                self.ignore_whitespace = new;
                Ok(Concat {
                    span: self.span(),
                    subs: Vec::new(),
                })
            }
        }
    }

    fn pop_group(&mut self, mut group_concat: Concat) -> Result<Concat> {
        let (prior, mut span, kind, ignore_whitespace, alternation) = match self.group_stack.pop() {
            Some(GroupState::Group {
                concat,
                span,
                kind,
                ignore_whitespace,
            }) => (concat, span, kind, ignore_whitespace, None),
            Some(GroupState::Alternation {
                span: alt_span,
                subs,
            }) => match self.group_stack.pop() {
                Some(GroupState::Group {
                    concat,
                    span,
                    kind,
                    ignore_whitespace,
                }) => (
                    concat,
                    span,
                    kind,
                    ignore_whitespace,
                    Some((alt_span, subs)),
                ),
                _ => return Err(error(self.span_char(), Kind::GroupUnopened)),
            },
            None => return Err(error(self.span_char(), Kind::GroupUnopened)),
        };
        self.ignore_whitespace = ignore_whitespace;
        group_concat.span.end = self.pos;
        self.bump();
        span.end = self.pos;
        let sub = match alternation {
            Some((mut alt_span, mut subs)) => {
                alt_span.end = group_concat.span.end;
                subs.push(self.concat_into_node(group_concat));
                self.add(Node::Alternation {
                    span: alt_span,
                    subs,
                })
            }
            None => self.concat_into_node(group_concat),
        };
        let mut prior = prior;
        prior.subs.push(self.add(Node::Group { span, kind, sub }));
        Ok(prior)
    }

    fn pop_group_end(&mut self, mut concat: Concat) -> Result<NodeId> {
        concat.span.end = self.pos;
        let node = match self.group_stack.pop() {
            None => self.concat_into_node(concat),
            Some(GroupState::Alternation { mut span, mut subs }) => {
                span.end = self.pos;
                subs.push(self.concat_into_node(concat));
                self.add(Node::Alternation { span, subs })
            }
            Some(GroupState::Group { span, .. }) => {
                return Err(error(span, Kind::GroupUnclosed));
            }
        };
        match self.group_stack.pop() {
            Some(GroupState::Group { span, .. }) => Err(error(span, Kind::GroupUnclosed)),
            _ => Ok(node),
        }
    }

    /// The node a repetition operator applies to, or the error for a missing one.
    fn repeated_node(&self, concat: &mut Concat) -> Result<NodeId> {
        match concat.subs.pop() {
            Some(node) if !matches!(self.nodes[node], Node::Empty(_) | Node::Flags { .. }) => {
                Ok(node)
            }
            _ => Err(error(self.span(), Kind::RepetitionMissing)),
        }
    }

    fn parse_uncounted_repetition(
        &mut self,
        mut concat: Concat,
        kind: RepetitionKind,
    ) -> Result<Concat> {
        let sub = self.repeated_node(&mut concat)?;
        let mut greedy = true;
        if self.bump() && self.char() == '?' {
            greedy = false;
            self.bump();
        }
        let span = self.nodes[sub].span().with_end(self.pos);
        concat.subs.push(self.add(Node::Repetition {
            span,
            kind,
            greedy,
            sub,
        }));
        Ok(concat)
    }

    fn parse_counted_repetition(&mut self, mut concat: Concat) -> Result<Concat> {
        let start = self.pos;
        let sub = self.repeated_node(&mut concat)?;
        let unclosed = |p: &Self| error(Span::new(start, p.pos), Kind::RepetitionCountUnclosed);
        if !self.bump_and_bump_space() {
            return Err(unclosed(self));
        }
        let count_start = self.parse_decimal().map_err(specialize_decimal_empty);
        if self.is_eof() {
            return Err(unclosed(self));
        }
        let kind = if self.char() == ',' {
            if !self.bump_and_bump_space() {
                return Err(unclosed(self));
            }
            if self.char() == '}' {
                RepetitionKind::AtLeast(count_start?)
            } else {
                let count_start = count_start?;
                let count_end = self.parse_decimal().map_err(specialize_decimal_empty)?;
                RepetitionKind::Bounded(count_start, count_end)
            }
        } else {
            RepetitionKind::Exactly(count_start?)
        };
        if self.is_eof() || self.char() != '}' {
            return Err(unclosed(self));
        }
        let mut greedy = true;
        if self.bump_and_bump_space() && self.char() == '?' {
            greedy = false;
            self.bump();
        }
        if let RepetitionKind::Bounded(min, max) = kind
            && min > max
        {
            return Err(error(
                Span::new(start, self.pos),
                Kind::RepetitionCountInvalid,
            ));
        }
        let span = self.nodes[sub].span().with_end(self.pos);
        concat.subs.push(self.add(Node::Repetition {
            span,
            kind,
            greedy,
            sub,
        }));
        Ok(concat)
    }

    /// After `(`: either a flag directive `(?flags)` (`Ok`) or the start of a group (`Err`).
    #[allow(clippy::type_complexity)] // Two shapes of one answer; a type alias would hide them.
    fn parse_group(&mut self) -> Result<std::result::Result<(Span, Flags), (Span, GroupKind)>> {
        let open_span = self.span_char();
        self.bump();
        self.bump_space();
        if self.is_lookaround_prefix() {
            return Err(error(
                Span::new(open_span.start, self.pos),
                Kind::UnsupportedLookAround,
            ));
        }
        let inner_span = self.span();
        if self.bump_if("?P<") || self.bump_if("?<") {
            let index = self.next_capture_index(open_span)?;
            let name = self.parse_capture_name()?;
            Ok(Err((open_span, GroupKind::CaptureName { index, name })))
        } else if self.bump_if("?") {
            if self.is_eof() {
                return Err(error(open_span, Kind::GroupUnclosed));
            }
            let flags = self.parse_flags()?;
            let char_end = self.char();
            self.bump();
            if char_end == ')' {
                if flags.items.is_empty() {
                    return Err(error(inner_span, Kind::RepetitionMissing));
                }
                Ok(Ok((Span::new(open_span.start, self.pos), flags)))
            } else {
                Ok(Err((open_span, GroupKind::NonCapturing(flags))))
            }
        } else {
            let index = self.next_capture_index(open_span)?;
            Ok(Err((open_span, GroupKind::CaptureIndex(index))))
        }
    }

    fn parse_capture_name(&mut self) -> Result<String> {
        if self.is_eof() {
            return Err(error(self.span(), Kind::GroupNameUnexpectedEof));
        }
        let start = self.pos;
        loop {
            if self.char() == '>' {
                break;
            }
            if !is_capture_char(self.char(), self.pos == start) {
                return Err(error(self.span_char(), Kind::GroupNameInvalid));
            }
            if !self.bump() {
                break;
            }
        }
        let end = self.pos;
        if self.is_eof() {
            return Err(error(self.span(), Kind::GroupNameUnexpectedEof));
        }
        self.bump();
        let name = &self.pattern[start.offset..end.offset];
        if name.is_empty() {
            return Err(error(Span::new(start, start), Kind::GroupNameEmpty));
        }
        self.add_capture_name(name, Span::new(start, end))?;
        Ok(name.to_string())
    }

    fn parse_flags(&mut self) -> Result<Flags> {
        let mut flags = Flags::default();
        let mut last_was_negation = None;
        while self.char() != ':' && self.char() != ')' {
            let span = self.span_char();
            if self.char() == '-' {
                last_was_negation = Some(span);
                let item = FlagsItem {
                    span,
                    kind: FlagsItemKind::Negation,
                };
                if let Some(i) = flags.add_item(item) {
                    let original = flags.items[i].span;
                    return Err(error(span, Kind::FlagRepeatedNegation { original }));
                }
            } else {
                last_was_negation = None;
                let item = FlagsItem {
                    span,
                    kind: FlagsItemKind::Flag(self.parse_flag()?),
                };
                if let Some(i) = flags.add_item(item) {
                    let original = flags.items[i].span;
                    return Err(error(span, Kind::FlagDuplicate { original }));
                }
            }
            if !self.bump() {
                return Err(error(self.span(), Kind::FlagUnexpectedEof));
            }
        }
        if let Some(span) = last_was_negation {
            return Err(error(span, Kind::FlagDanglingNegation));
        }
        Ok(flags)
    }

    fn parse_flag(&self) -> Result<Flag> {
        Ok(match self.char() {
            'i' => Flag::CaseInsensitive,
            'm' => Flag::MultiLine,
            's' => Flag::DotMatchesNewLine,
            'U' => Flag::SwapGreed,
            'u' => Flag::Unicode,
            'R' => Flag::Crlf,
            'x' => Flag::IgnoreWhitespace,
            _ => return Err(error(self.span_char(), Kind::FlagUnrecognized)),
        })
    }

    fn parse_primitive(&mut self) -> Result<Primitive> {
        let span = self.span_char();
        let primitive = match self.char() {
            '\\' => return self.parse_escape(),
            '.' => Primitive::Dot(span),
            '^' => Primitive::Assertion(span, AssertionKind::StartLine),
            '$' => Primitive::Assertion(span, AssertionKind::EndLine),
            c => Primitive::Literal(Literal {
                span,
                kind: LiteralKind::Other,
                c,
            }),
        };
        self.bump();
        Ok(primitive)
    }

    fn parse_escape(&mut self) -> Result<Primitive> {
        let start = self.pos;
        if !self.bump() {
            return Err(error(Span::new(start, self.pos), Kind::EscapeUnexpectedEof));
        }
        let c = self.char();
        match c {
            '0'..='9' => {
                return Err(error(
                    Span::new(start, self.span_char().end),
                    Kind::UnsupportedBackreference,
                ));
            }
            'x' | 'u' | 'U' => {
                let mut lit = self.parse_hex()?;
                lit.span.start = start;
                return Ok(Primitive::Literal(lit));
            }
            'p' | 'P' => {
                let mut class = self.parse_unicode_class()?;
                class.span.start = start;
                return Ok(Primitive::Unicode(class));
            }
            'd' | 's' | 'w' | 'D' | 'S' | 'W' => {
                let mut class = self.parse_perl_class();
                class.span.start = start;
                return Ok(Primitive::Perl(class));
            }
            _ => {}
        }
        self.bump();
        let span = Span::new(start, self.pos);
        if is_escapeable_character(c) {
            return Ok(Primitive::Literal(Literal {
                span,
                kind: LiteralKind::Other,
                c,
            }));
        }
        let special = |c| {
            Ok(Primitive::Literal(Literal {
                span,
                kind: LiteralKind::Other,
                c,
            }))
        };
        match c {
            'a' => special('\x07'),
            'f' => special('\x0C'),
            't' => special('\t'),
            'n' => special('\n'),
            'r' => special('\r'),
            'v' => special('\x0B'),
            'A' => Ok(Primitive::Assertion(span, AssertionKind::StartText)),
            'z' => Ok(Primitive::Assertion(span, AssertionKind::EndText)),
            'b' => {
                let mut kind = AssertionKind::WordBoundary;
                let mut span = span;
                if !self.is_eof()
                    && self.char() == '{'
                    && let Some(special) = self.maybe_parse_special_word_boundary(start)?
                {
                    kind = special;
                    span.end = self.pos;
                }
                Ok(Primitive::Assertion(span, kind))
            }
            'B' => Ok(Primitive::Assertion(span, AssertionKind::NotWordBoundary)),
            '<' => Ok(Primitive::Assertion(span, AssertionKind::WordBoundaryStart)),
            '>' => Ok(Primitive::Assertion(span, AssertionKind::WordBoundaryEnd)),
            _ => Err(error(span, Kind::EscapeUnrecognized)),
        }
    }

    /// After `\b` at `{`: a special word boundary `\b{start}` and friends, or nothing (the
    /// brace starts a counted repetition of `\b`).
    fn maybe_parse_special_word_boundary(
        &mut self,
        wb_start: Position,
    ) -> Result<Option<AssertionKind>> {
        let is_valid_char = |c: char| c.is_ascii_alphabetic() || c == '-';
        let start = self.pos;
        if !self.bump_and_bump_space() {
            return Err(error(
                Span::new(wb_start, self.pos),
                Kind::SpecialWordOrRepetitionUnexpectedEof,
            ));
        }
        let start_contents = self.pos;
        if !is_valid_char(self.char()) {
            self.pos = start;
            return Ok(None);
        }
        let mut name = String::new();
        while !self.is_eof() && is_valid_char(self.char()) {
            name.push(self.char());
            self.bump_and_bump_space();
        }
        if self.is_eof() || self.char() != '}' {
            return Err(error(
                Span::new(start, self.pos),
                Kind::SpecialWordBoundaryUnclosed,
            ));
        }
        let end = self.pos;
        self.bump();
        Ok(Some(match name.as_str() {
            "start" => AssertionKind::WordBoundaryStart,
            "end" => AssertionKind::WordBoundaryEnd,
            "start-half" => AssertionKind::WordBoundaryStartHalf,
            "end-half" => AssertionKind::WordBoundaryEndHalf,
            _ => {
                return Err(error(
                    Span::new(start_contents, end),
                    Kind::SpecialWordBoundaryUnrecognized,
                ));
            }
        }))
    }

    fn parse_hex(&mut self) -> Result<Literal> {
        let digits = match self.char() {
            'x' => 2,
            'u' => 4,
            _ => 8,
        };
        let is_x = self.char() == 'x';
        if !self.bump_and_bump_space() {
            return Err(error(self.span(), Kind::EscapeUnexpectedEof));
        }
        let kind = if is_x {
            LiteralKind::HexFixedX
        } else {
            LiteralKind::Other
        };
        if self.char() == '{' {
            self.parse_hex_brace()
        } else {
            self.parse_hex_digits(digits, kind)
        }
    }

    fn parse_hex_digits(&mut self, digits: usize, kind: LiteralKind) -> Result<Literal> {
        let mut hex = String::new();
        let start = self.pos;
        for i in 0..digits {
            if i > 0 && !self.bump_and_bump_space() {
                return Err(error(self.span(), Kind::EscapeUnexpectedEof));
            }
            if !self.char().is_ascii_hexdigit() {
                return Err(error(self.span_char(), Kind::EscapeHexInvalidDigit));
            }
            hex.push(self.char());
        }
        self.bump_and_bump_space();
        let end = self.pos;
        u32::from_str_radix(&hex, 16)
            .ok()
            .and_then(char::from_u32)
            .map_or_else(
                || Err(error(Span::new(start, end), Kind::EscapeHexInvalid)),
                |c| {
                    Ok(Literal {
                        span: Span::new(start, end),
                        kind,
                        c,
                    })
                },
            )
    }

    fn parse_hex_brace(&mut self) -> Result<Literal> {
        let mut hex = String::new();
        let brace_pos = self.pos;
        let start = self.span_char().end;
        while self.bump_and_bump_space() && self.char() != '}' {
            if !self.char().is_ascii_hexdigit() {
                return Err(error(self.span_char(), Kind::EscapeHexInvalidDigit));
            }
            hex.push(self.char());
        }
        if self.is_eof() {
            return Err(error(
                Span::new(brace_pos, self.pos),
                Kind::EscapeUnexpectedEof,
            ));
        }
        let end = self.pos;
        self.bump_and_bump_space();
        if hex.is_empty() {
            return Err(error(Span::new(brace_pos, self.pos), Kind::EscapeHexEmpty));
        }
        match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
            None => Err(error(Span::new(start, end), Kind::EscapeHexInvalid)),
            Some(c) => Ok(Literal {
                span: Span::new(start, self.pos),
                kind: LiteralKind::Other,
                c,
            }),
        }
    }

    fn parse_decimal(&mut self) -> Result<u32> {
        let mut digits = String::new();
        while !self.is_eof() && self.char().is_whitespace() {
            self.bump();
        }
        let start = self.pos;
        while !self.is_eof() && self.char().is_ascii_digit() {
            digits.push(self.char());
            self.bump_and_bump_space();
        }
        let span = Span::new(start, self.pos);
        while !self.is_eof() && self.char().is_whitespace() {
            self.bump_and_bump_space();
        }
        if digits.is_empty() {
            return Err(error(span, Kind::DecimalEmpty));
        }
        digits
            .parse::<u32>()
            .map_err(|_| error(span, Kind::DecimalInvalid))
    }

    fn unclosed_class_error(&self) -> SyntaxError {
        let span = self
            .class_stack
            .iter()
            .rev()
            .find_map(|state| match state {
                ClassState::Open { span, .. } => Some(*span),
                ClassState::Op { .. } => None,
            })
            .unwrap_or_else(|| self.span());
        error(span, Kind::ClassUnclosed)
    }

    fn parse_set_class(&mut self) -> Result<ClassBracketed> {
        let mut union = Union {
            span: self.span(),
            items: Vec::new(),
        };
        loop {
            self.bump_space();
            if self.is_eof() {
                return Err(self.unclosed_class_error());
            }
            match self.char() {
                '[' => {
                    if !self.class_stack.is_empty()
                        && let Some(item) = self.maybe_parse_ascii_class()
                    {
                        union.push(item);
                        continue;
                    }
                    union = self.push_class_open(union)?;
                }
                ']' => match self.pop_class(union) {
                    Ok(nested) => union = nested,
                    Err(class) => return Ok(class),
                },
                '&' if self.peek() == Some('&') => {
                    self.bump_if("&&");
                    union = self.push_class_op(ClassSetOp::Intersection, union);
                }
                '-' if self.peek() == Some('-') => {
                    self.bump_if("--");
                    union = self.push_class_op(ClassSetOp::Difference, union);
                }
                '~' if self.peek() == Some('~') => {
                    self.bump_if("~~");
                    union = self.push_class_op(ClassSetOp::SymmetricDifference, union);
                }
                _ => {
                    let item = self.parse_set_class_range()?;
                    union.push(item);
                }
            }
        }
    }

    fn push_class_open(&mut self, parent: Union) -> Result<Union> {
        let start = self.pos;
        let unclosed = |p: &Self| error(Span::new(start, p.pos), Kind::ClassUnclosed);
        if !self.bump_and_bump_space() {
            return Err(unclosed(self));
        }
        let negated = if self.char() == '^' {
            if !self.bump_and_bump_space() {
                return Err(unclosed(self));
            }
            true
        } else {
            false
        };
        let mut union = Union {
            span: self.span(),
            items: Vec::new(),
        };
        while self.char() == '-' {
            union.push(ClassSetItem::Literal(Literal {
                span: self.span_char(),
                kind: LiteralKind::Other,
                c: '-',
            }));
            if !self.bump_and_bump_space() {
                return Err(error(Span::new(start, start), Kind::ClassUnclosed));
            }
        }
        if union.items.is_empty() && self.char() == ']' {
            union.push(ClassSetItem::Literal(Literal {
                span: self.span_char(),
                kind: LiteralKind::Other,
                c: ']',
            }));
            if !self.bump_and_bump_space() {
                return Err(unclosed(self));
            }
        }
        self.class_stack.push(ClassState::Open {
            union: parent,
            span: Span::new(start, self.pos),
            negated,
        });
        Ok(union)
    }

    /// At `]`: closes the innermost class. Returns the enclosing union it was added to, or
    /// (`Err`) the finished outermost class.
    fn pop_class(&mut self, nested: Union) -> std::result::Result<Union, ClassBracketed> {
        let item = ClassSet::Item(nested.into_item());
        let set = self.pop_class_op(item);
        let Some(ClassState::Open {
            mut union,
            mut span,
            negated,
        }) = self.class_stack.pop()
        else {
            unreachable!("a class is open when `]` closes one");
        };
        self.bump();
        span.end = self.pos;
        let class = ClassBracketed {
            span,
            negated,
            set: self.add_set(set),
        };
        if self.class_stack.is_empty() {
            Err(class)
        } else {
            union.push(ClassSetItem::Bracketed(class));
            Ok(union)
        }
    }

    fn push_class_op(&mut self, kind: ClassSetOp, next_union: Union) -> Union {
        let item = ClassSet::Item(next_union.into_item());
        let lhs = self.pop_class_op(item);
        self.class_stack.push(ClassState::Op { kind, lhs });
        Union {
            span: self.span(),
            items: Vec::new(),
        }
    }

    fn pop_class_op(&mut self, rhs: ClassSet) -> ClassSet {
        match self.class_stack.pop() {
            Some(ClassState::Op { kind, lhs }) => {
                let span = Span::new(lhs.span().start, rhs.span().end);
                ClassSet::BinaryOp {
                    span,
                    kind,
                    lhs: self.add_set(lhs),
                    rhs: self.add_set(rhs),
                }
            }
            Some(state) => {
                self.class_stack.push(state);
                rhs
            }
            None => rhs,
        }
    }

    fn parse_set_class_range(&mut self) -> Result<ClassSetItem> {
        let first = self.parse_set_class_item()?;
        self.bump_space();
        if self.is_eof() {
            return Err(self.unclosed_class_error());
        }
        if self.char() != '-' || self.peek_space() == Some(']') || self.peek_space() == Some('-') {
            return Self::into_class_set_item(first);
        }
        if !self.bump_and_bump_space() {
            return Err(self.unclosed_class_error());
        }
        let second = self.parse_set_class_item()?;
        let span = Span::new(first.span().start, second.span().end);
        let start = Self::into_class_literal(first)?;
        let end = Self::into_class_literal(second)?;
        if start.c > end.c {
            return Err(error(span, Kind::ClassRangeInvalid));
        }
        Ok(ClassSetItem::Range { span, start, end })
    }

    fn into_class_set_item(primitive: Primitive) -> Result<ClassSetItem> {
        match primitive {
            Primitive::Literal(x) => Ok(ClassSetItem::Literal(x)),
            Primitive::Perl(x) => Ok(ClassSetItem::Perl(x)),
            Primitive::Unicode(x) => Ok(ClassSetItem::Unicode(x)),
            other => Err(error(other.span(), Kind::ClassEscapeInvalid)),
        }
    }

    fn into_class_literal(primitive: Primitive) -> Result<Literal> {
        match primitive {
            Primitive::Literal(x) => Ok(x),
            other => Err(error(other.span(), Kind::ClassRangeLiteral)),
        }
    }

    fn parse_set_class_item(&mut self) -> Result<Primitive> {
        if self.char() == '\\' {
            self.parse_escape()
        } else {
            let literal = Literal {
                span: self.span_char(),
                kind: LiteralKind::Other,
                c: self.char(),
            };
            self.bump();
            Ok(Primitive::Literal(literal))
        }
    }

    /// `[:name:]` inside a class, or nothing (leaving the position where it was).
    fn maybe_parse_ascii_class(&mut self) -> Option<ClassSetItem> {
        let start = self.pos;
        let parsed = self.try_parse_ascii_class(start);
        if parsed.is_none() {
            self.pos = start;
        }
        parsed
    }

    fn try_parse_ascii_class(&mut self, start: Position) -> Option<ClassSetItem> {
        if !self.bump() || self.char() != ':' || !self.bump() {
            return None;
        }
        let mut negated = false;
        if self.char() == '^' {
            negated = true;
            if !self.bump() {
                return None;
            }
        }
        let name_start = self.pos.offset;
        while self.char() != ':' && self.bump() {}
        if self.is_eof() {
            return None;
        }
        let name = &self.pattern[name_start..self.pos.offset];
        if !self.bump_if(":]") {
            return None;
        }
        let kind = AsciiKind::from_name(name)?;
        Some(ClassSetItem::Ascii {
            span: Span::new(start, self.pos),
            kind,
            negated,
        })
    }

    fn parse_unicode_class(&mut self) -> Result<ClassUnicode> {
        let negated = self.char() == 'P';
        if !self.bump_and_bump_space() {
            return Err(error(self.span(), Kind::EscapeUnexpectedEof));
        }
        let (start, kind) = if self.char() == '{' {
            let start = self.span_char().end;
            let mut name = String::new();
            while self.bump_and_bump_space() && self.char() != '}' {
                name.push(self.char());
            }
            if self.is_eof() {
                return Err(error(self.span(), Kind::EscapeUnexpectedEof));
            }
            self.bump();
            let kind = if let Some(i) = name.find("!=") {
                ClassUnicodeKind::NamedValue {
                    not_equal: true,
                    name: name[..i].to_string(),
                    value: name[i + 2..].to_string(),
                }
            } else if let Some(i) = name.find(':').or_else(|| name.find('=')) {
                ClassUnicodeKind::NamedValue {
                    not_equal: false,
                    name: name[..i].to_string(),
                    value: name[i + 1..].to_string(),
                }
            } else {
                ClassUnicodeKind::Named(name)
            };
            (start, kind)
        } else {
            let start = self.pos;
            let c = self.char();
            if c == '\\' {
                return Err(error(self.span_char(), Kind::UnicodeClassInvalid));
            }
            self.bump_and_bump_space();
            (start, ClassUnicodeKind::OneLetter(c))
        };
        Ok(ClassUnicode {
            span: Span::new(start, self.pos),
            negated,
            kind,
        })
    }

    fn parse_perl_class(&mut self) -> ClassPerl {
        let c = self.char();
        let span = self.span_char();
        self.bump();
        let kind = match c.to_ascii_lowercase() {
            'd' => PerlKind::Digit,
            's' => PerlKind::Space,
            _ => PerlKind::Word,
        };
        ClassPerl {
            span,
            kind,
            negated: c.is_ascii_uppercase(),
        }
    }
}

fn specialize_decimal_empty(e: SyntaxError) -> SyntaxError {
    if e.kind == Kind::DecimalEmpty {
        error(e.span, Kind::RepetitionCountDecimalEmpty)
    } else {
        e
    }
}

/// Checks the nest limit the way regex 1.x walks a parsed pattern: depth first, a group,
/// repetition, alternation, concatenation, bracketed class, nested union or set operation each
/// one level deeper. The first node past the limit is reported.
fn check_nesting(ast: &Ast) -> Result<()> {
    check_node(ast, ast.root, 0)
}

const fn deeper(depth: u32, span: Span) -> Result<u32> {
    let depth = depth + 1;
    if depth > NEST_LIMIT {
        return Err(error(span, Kind::NestLimitExceeded(NEST_LIMIT)));
    }
    Ok(depth)
}

fn check_node(ast: &Ast, id: NodeId, depth: u32) -> Result<()> {
    match &ast.nodes[id] {
        Node::Empty(_)
        | Node::Flags { .. }
        | Node::Literal(_)
        | Node::Dot(_)
        | Node::Assertion(..)
        | Node::ClassUnicode(_)
        | Node::ClassPerl(_) => Ok(()),
        Node::ClassBracketed(class) => {
            let depth = deeper(depth, class.span)?;
            check_set(ast, class.set, depth)
        }
        Node::Repetition { span, sub, .. } | Node::Group { span, sub, .. } => {
            check_node(ast, *sub, deeper(depth, *span)?)
        }
        Node::Alternation { span, subs } | Node::Concat { span, subs } => {
            let depth = deeper(depth, *span)?;
            subs.iter().try_for_each(|sub| check_node(ast, *sub, depth))
        }
    }
}

fn check_set(ast: &Ast, id: SetId, depth: u32) -> Result<()> {
    match &ast.sets[id] {
        ClassSet::Item(item) => check_item(ast, item, depth),
        ClassSet::BinaryOp { span, lhs, rhs, .. } => {
            let depth = deeper(depth, *span)?;
            check_set(ast, *lhs, depth)?;
            check_set(ast, *rhs, depth)
        }
    }
}

fn check_item(ast: &Ast, item: &ClassSetItem, depth: u32) -> Result<()> {
    match item {
        ClassSetItem::Bracketed(class) => {
            let depth = deeper(depth, class.span)?;
            check_set(ast, class.set, depth)
        }
        ClassSetItem::Union { span, items } => {
            let depth = deeper(depth, *span)?;
            items
                .iter()
                .try_for_each(|item| check_item(ast, item, depth))
        }
        _ => Ok(()),
    }
}
