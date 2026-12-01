//! Owned token trees.
//!
//! A macro converts the compiler's tokens into these once ([`TokenStream::from`] a
//! `proc_macro::TokenStream`), works on plain Rust data, and converts back at the end. The same
//! trees come from [`crate::lex`] outside a macro, so every expansion is testable with plain
//! `cargo test`.

use std::fmt;

use crate::literal;

/// Where a token came from. Tokens a macro receives keep the compiler's span; tokens a macro
/// creates (templates, lexed text) have none and become `Span::call_site()` in the compiler,
/// as `quote!` tokens do.
#[derive(Clone, Copy, Default)]
pub struct Span {
    pub(crate) native: Option<proc_macro::Span>,
}

impl Span {
    /// The span of the macro invocation (what created tokens get).
    #[must_use]
    pub const fn call_site() -> Self {
        Self { native: None }
    }

    /// The compiler's span, outside a test.
    #[must_use]
    pub const fn native(self) -> Option<proc_macro::Span> {
        self.native
    }
}

impl From<proc_macro::Span> for Span {
    fn from(span: proc_macro::Span) -> Self {
        Self { native: Some(span) }
    }
}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.native.is_some() {
            "Span"
        } else {
            "Span(call_site)"
        })
    }
}

/// A group's delimiters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delimiter {
    /// `( ... )`
    Parenthesis,
    /// `{ ... }`
    Brace,
    /// `[ ... ]`
    Bracket,
    /// Invisible delimiters, as around a `macro_rules!` fragment.
    None,
}

impl Delimiter {
    /// The opening and closing text (empty for [`Delimiter::None`]).
    #[must_use]
    pub const fn text(self) -> (&'static str, &'static str) {
        match self {
            Self::Parenthesis => ("(", ")"),
            Self::Brace => ("{", "}"),
            Self::Bracket => ("[", "]"),
            Self::None => ("", ""),
        }
    }
}

/// Whether a punctuation character joins the next one into one operator (`:` then `:`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spacing {
    /// Followed by another punctuation character it forms an operator with.
    Joint,
    /// Not joined to what follows.
    Alone,
}

/// A delimited token stream.
#[derive(Clone, Debug)]
pub struct Group {
    pub delimiter: Delimiter,
    pub stream: TokenStream,
    pub span: Span,
    /// The closing delimiter's span, where an error about missing contents points.
    pub close: Span,
}

/// An identifier or keyword; raw identifiers keep their `r#` prefix in `name`.
#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

/// One punctuation character.
#[derive(Clone, Debug)]
pub struct Punct {
    pub ch: char,
    pub spacing: Spacing,
    pub span: Span,
}

/// A literal, as its source text (`"a\n"`, `r#"x"#`, `5usize`, `'c'`).
#[derive(Clone, Debug)]
pub struct Literal {
    pub repr: String,
    pub span: Span,
}

/// One token tree.
#[derive(Clone, Debug)]
pub enum TokenTree {
    Group(Group),
    Ident(Ident),
    Punct(Punct),
    Literal(Literal),
}

/// A sequence of token trees.
#[derive(Clone, Debug, Default)]
pub struct TokenStream(pub Vec<TokenTree>);

impl Group {
    /// A group with a call-site span.
    #[must_use]
    pub const fn new(delimiter: Delimiter, stream: TokenStream) -> Self {
        Self {
            delimiter,
            stream,
            span: Span::call_site(),
            close: Span::call_site(),
        }
    }
}

impl Ident {
    /// An identifier (or `r#raw` identifier) with `span`.
    #[must_use]
    pub fn new(name: impl Into<String>, span: Span) -> Self {
        Self {
            name: name.into(),
            span,
        }
    }

    /// The name without a raw identifier's `r#`.
    #[must_use]
    pub fn unraw(&self) -> &str {
        self.name.strip_prefix("r#").unwrap_or(&self.name)
    }
}

impl PartialEq<str> for Ident {
    fn eq(&self, other: &str) -> bool {
        self.name == other
    }
}

impl PartialEq<&str> for Ident {
    fn eq(&self, other: &&str) -> bool {
        self.name == *other
    }
}

impl PartialEq for Ident {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Punct {
    /// A punctuation character with a call-site span.
    #[must_use]
    pub const fn new(ch: char, spacing: Spacing) -> Self {
        Self {
            ch,
            spacing,
            span: Span::call_site(),
        }
    }
}

impl Literal {
    /// A string literal holding `value`, escaped as `proc_macro::Literal::string` does.
    #[must_use]
    pub fn string(value: &str) -> Self {
        Self {
            repr: literal::escape_string(value),
            span: Span::call_site(),
        }
    }

    /// An integer literal with a type suffix (`5usize`).
    #[must_use]
    pub fn suffixed(value: impl fmt::Display, suffix: &str) -> Self {
        Self {
            repr: format!("{value}{suffix}"),
            span: Span::call_site(),
        }
    }

    /// The value of a string literal (cooked or raw), or `None` for any other literal.
    #[must_use]
    pub fn str_value(&self) -> Option<String> {
        literal::string_value(&self.repr)
    }

    /// The value of an integer literal, in any base, ignoring its suffix.
    #[must_use]
    pub fn int_value<T: TryFrom<u128>>(&self) -> Option<T> {
        literal::int_value(&self.repr).and_then(|value| T::try_from(value).ok())
    }
}

impl TokenTree {
    /// The token's span (a group's whole span).
    #[must_use]
    pub const fn span(&self) -> Span {
        match self {
            Self::Group(group) => group.span,
            Self::Ident(ident) => ident.span,
            Self::Punct(punct) => punct.span,
            Self::Literal(literal) => literal.span,
        }
    }

    /// Replace the token's span (a group's own span; its contents keep theirs).
    pub const fn set_span(&mut self, span: Span) {
        match self {
            Self::Group(group) => group.span = span,
            Self::Ident(ident) => ident.span = span,
            Self::Punct(punct) => punct.span = span,
            Self::Literal(literal) => literal.span = span,
        }
    }

    /// Whether this is the punctuation character `ch`.
    #[must_use]
    pub const fn is_punct(&self, ch: char) -> bool {
        matches!(self, Self::Punct(punct) if punct.ch == ch)
    }

    /// Whether this is the identifier (or keyword) `name`.
    #[must_use]
    pub fn is_ident(&self, name: &str) -> bool {
        matches!(self, Self::Ident(ident) if ident.name == name)
    }

    /// The identifier, if this is one.
    #[must_use]
    pub const fn as_ident(&self) -> Option<&Ident> {
        match self {
            Self::Ident(ident) => Some(ident),
            _ => None,
        }
    }

    /// The group, if this is one with `delimiter`.
    #[must_use]
    pub fn as_group(&self, delimiter: Delimiter) -> Option<&Group> {
        match self {
            Self::Group(group) if group.delimiter == delimiter => Some(group),
            _ => None,
        }
    }

    /// The literal, if this is one.
    #[must_use]
    pub const fn as_literal(&self) -> Option<&Literal> {
        match self {
            Self::Literal(literal) => Some(literal),
            _ => None,
        }
    }
}

impl TokenStream {
    /// An empty stream.
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Append everything `tokens` produces.
    pub fn extend(&mut self, tokens: impl IntoIterator<Item = TokenTree>) {
        self.0.extend(tokens);
    }

    /// Append one token.
    pub fn push(&mut self, token: impl Into<TokenTree>) {
        self.0.push(token.into());
    }

    /// The trees.
    #[must_use]
    pub fn trees(&self) -> &[TokenTree] {
        &self.0
    }

    /// The trees, in order.
    pub fn iter(&self) -> std::slice::Iter<'_, TokenTree> {
        self.0.iter()
    }

    /// The text with all whitespace removed, as `to_string().replace(' ', "")` gives for a path.
    #[must_use]
    pub fn compact_string(&self) -> String {
        self.to_string().replace(' ', "")
    }
}

impl From<Group> for TokenTree {
    fn from(group: Group) -> Self {
        Self::Group(group)
    }
}

impl From<Ident> for TokenTree {
    fn from(ident: Ident) -> Self {
        Self::Ident(ident)
    }
}

impl From<Punct> for TokenTree {
    fn from(punct: Punct) -> Self {
        Self::Punct(punct)
    }
}

impl From<Literal> for TokenTree {
    fn from(literal: Literal) -> Self {
        Self::Literal(literal)
    }
}

impl From<TokenTree> for TokenStream {
    fn from(tree: TokenTree) -> Self {
        Self(vec![tree])
    }
}

impl From<Vec<TokenTree>> for TokenStream {
    fn from(trees: Vec<TokenTree>) -> Self {
        Self(trees)
    }
}

impl From<&[TokenTree]> for TokenStream {
    fn from(trees: &[TokenTree]) -> Self {
        Self(trees.to_vec())
    }
}

impl FromIterator<TokenTree> for TokenStream {
    fn from_iter<I: IntoIterator<Item = TokenTree>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl FromIterator<Self> for TokenStream {
    fn from_iter<I: IntoIterator<Item = Self>>(iter: I) -> Self {
        Self(iter.into_iter().flat_map(|stream| stream.0).collect())
    }
}

impl Extend<Self> for TokenStream {
    fn extend<I: IntoIterator<Item = Self>>(&mut self, iter: I) {
        for stream in iter {
            self.0.extend(stream.0);
        }
    }
}

impl IntoIterator for TokenStream {
    type Item = TokenTree;
    type IntoIter = std::vec::IntoIter<TokenTree>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a> IntoIterator for &'a TokenStream {
    type Item = &'a TokenTree;
    type IntoIter = std::slice::Iter<'a, TokenTree>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Prints tokens separated by single spaces, except after a joint punctuation character:
/// the form `proc_macro::TokenStream::to_string` gives.
impl fmt::Display for TokenStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut joint = true;
        for tree in &self.0 {
            if !joint {
                f.write_str(" ")?;
            }
            write!(f, "{tree}")?;
            joint = matches!(
                tree,
                TokenTree::Punct(Punct {
                    spacing: Spacing::Joint,
                    ..
                })
            );
        }
        Ok(())
    }
}

impl fmt::Display for TokenTree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Group(group) => {
                let (open, close) = group.delimiter.text();
                if group.delimiter == Delimiter::Brace && !group.stream.is_empty() {
                    write!(f, "{open} {} {close}", group.stream)
                } else {
                    write!(f, "{open}{}{close}", group.stream)
                }
            }
            Self::Ident(ident) => f.write_str(&ident.name),
            Self::Punct(punct) => write!(f, "{}", punct.ch),
            Self::Literal(literal) => f.write_str(&literal.repr),
        }
    }
}

impl fmt::Display for Ident {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}
