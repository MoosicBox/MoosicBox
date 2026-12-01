//! Reading token trees: a cursor with the checks macro inputs need, and splitting helpers.

use std::fmt;

use crate::error::{Error, Result};
use crate::tokens::{Delimiter, Group, Ident, Literal, Spacing, Span, TokenTree};

/// Words an identifier position does not accept (as `syn::Ident` parses).
const KEYWORDS: &[&str] = &[
    "_", "abstract", "as", "async", "await", "become", "box", "break", "const", "continue",
    "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "if", "impl",
    "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
    "return", "Self", "self", "static", "struct", "super", "trait", "true", "try", "type",
    "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// Whether `name` is a keyword (raw identifiers never are).
#[must_use]
pub fn is_keyword(name: &str) -> bool {
    KEYWORDS.contains(&name)
}

/// A position in a token slice.
#[derive(Clone, Copy, Debug)]
pub struct Cursor<'a> {
    trees: &'a [TokenTree],
    pos: usize,
    /// Where an error at the end of the input points: the enclosing group, or the call site.
    scope: Span,
}

impl<'a> Cursor<'a> {
    /// A cursor over a macro's whole input.
    #[must_use]
    pub const fn new(trees: &'a [TokenTree]) -> Self {
        Self {
            trees,
            pos: 0,
            scope: Span::call_site(),
        }
    }

    /// A cursor over a group's contents.
    #[must_use]
    pub fn group(group: &'a Group) -> Self {
        Self {
            trees: group.stream.trees(),
            pos: 0,
            scope: group.close,
        }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.pos >= self.trees.len()
    }

    /// The next tree.
    #[must_use]
    pub fn peek(&self) -> Option<&'a TokenTree> {
        self.trees.get(self.pos)
    }

    /// The next tree, looking through invisible delimiters around a single tree (as a
    /// `macro_rules!` fragment like `$index:literal` arrives).
    #[must_use]
    pub fn peek_unwrapped(&self) -> Option<&'a TokenTree> {
        let mut tree = self.peek()?;
        while let TokenTree::Group(group) = tree
            && group.delimiter == Delimiter::None
            && let [inner] = group.stream.trees()
        {
            tree = inner;
        }
        Some(tree)
    }

    /// The tree `n` after the next.
    #[must_use]
    pub fn peek_nth(&self, n: usize) -> Option<&'a TokenTree> {
        self.trees.get(self.pos + n)
    }

    /// Everything not yet read.
    #[must_use]
    pub fn rest(&self) -> &'a [TokenTree] {
        &self.trees[self.pos.min(self.trees.len())..]
    }

    /// The trees read since `start` (an earlier copy of this cursor).
    #[must_use]
    pub fn since(&self, start: &Self) -> &'a [TokenTree] {
        &self.trees[start.pos..self.pos]
    }

    /// Read every remaining tree.
    pub fn take_rest(&mut self) -> &'a [TokenTree] {
        let rest = self.rest();
        self.pos = self.trees.len();
        rest
    }

    /// Read trees while `keep` holds for the cursor at each one.
    pub fn take_while(&mut self, keep: impl Fn(&Self) -> bool) -> &'a [TokenTree] {
        let start = *self;
        while !self.is_empty() && keep(self) {
            self.pos += 1;
        }
        self.since(&start)
    }

    /// An error at the next tree (or the end of the input) saying what was expected.
    #[must_use]
    pub fn expected(&self, what: impl fmt::Display) -> Error {
        self.peek().map_or_else(
            || {
                Error::new(
                    self.scope,
                    format!("unexpected end of input, expected {what}"),
                )
            },
            |tree| Error::new(tree.span(), format!("expected {what}")),
        )
    }

    /// An error at the next tree (or the end of the input).
    #[must_use]
    pub fn error(&self, message: impl fmt::Display) -> Error {
        Error::new(self.peek().map_or(self.scope, TokenTree::span), message)
    }

    /// Whether the next trees are the operator `op` (`,`, `::`, `=>`), joined as one, and not
    /// the end of a longer one (the `=` of `..=`).
    #[must_use]
    pub fn peek_op(&self, op: &str) -> bool {
        self.op_len(op).is_some()
    }

    /// Read the operator `op` if it is next.
    pub fn eat_op(&mut self, op: &str) -> bool {
        self.op_len(op).is_some_and(|len| {
            self.pos += len;
            true
        })
    }

    fn op_len(&self, op: &str) -> Option<usize> {
        if !starts_operator(self.trees, self.pos) {
            return None;
        }
        op_len(self.rest(), op)
    }

    /// Read the operator `op`.
    ///
    /// # Errors
    ///
    /// * If `op` is not next
    pub fn expect_op(&mut self, op: &str) -> Result<&'a [TokenTree]> {
        let start = *self;
        if self.eat_op(op) {
            Ok(self.since(&start))
        } else {
            Err(self.expected(format_args!("`{op}`")))
        }
    }

    /// The next tree, if it is an identifier that is not a keyword.
    #[must_use]
    pub fn peek_ident(&self) -> Option<&'a Ident> {
        self.peek_unwrapped()
            .and_then(TokenTree::as_ident)
            .filter(|ident| !is_keyword(&ident.name))
    }

    /// Whether the next tree is the keyword (or identifier) `name`.
    #[must_use]
    pub fn peek_keyword(&self, name: &str) -> bool {
        self.peek().is_some_and(|tree| tree.is_ident(name))
    }

    /// Read the keyword (or identifier) `name` if it is next.
    pub fn eat_keyword(&mut self, name: &str) -> Option<&'a Ident> {
        let ident = self
            .peek()
            .and_then(TokenTree::as_ident)
            .filter(|ident| ident.name == name)?;
        self.pos += 1;
        Some(ident)
    }

    /// Read the keyword `name`.
    ///
    /// # Errors
    ///
    /// * If `name` is not next
    pub fn expect_keyword(&mut self, name: &str) -> Result<&'a Ident> {
        self.eat_keyword(name)
            .ok_or_else(|| self.expected(format_args!("`{name}`")))
    }

    /// Read an identifier that is not a keyword.
    ///
    /// # Errors
    ///
    /// * If the next tree is not one
    pub fn expect_ident(&mut self) -> Result<&'a Ident> {
        match self.peek_unwrapped() {
            Some(TokenTree::Ident(ident)) if !is_keyword(&ident.name) => {
                self.pos += 1;
                Ok(ident)
            }
            Some(TokenTree::Ident(ident)) => Err(Error::new(
                ident.span,
                format!("expected identifier, found keyword `{}`", ident.name),
            )),
            _ => Err(self.expected("identifier")),
        }
    }

    /// Read any identifier, keywords included.
    ///
    /// # Errors
    ///
    /// * If the next tree is not one
    pub fn expect_any_ident(&mut self) -> Result<&'a Ident> {
        match self.peek_unwrapped() {
            Some(TokenTree::Ident(ident)) => {
                self.pos += 1;
                Ok(ident)
            }
            _ => Err(self.expected("identifier")),
        }
    }

    /// Read a string literal, returning its value and token.
    ///
    /// # Errors
    ///
    /// * If the next tree is not one
    pub fn expect_lit_str(&mut self) -> Result<(String, &'a Literal)> {
        let found = self
            .peek_unwrapped()
            .and_then(TokenTree::as_literal)
            .and_then(|literal| literal.str_value().map(|value| (value, literal)));
        let Some(found) = found else {
            return Err(self.expected("string literal"));
        };
        self.pos += 1;
        Ok(found)
    }

    /// Read a literal of any kind.
    ///
    /// # Errors
    ///
    /// * If the next tree is not one
    pub fn expect_literal(&mut self) -> Result<&'a Literal> {
        let Some(literal) = self.peek_unwrapped().and_then(TokenTree::as_literal) else {
            return Err(self.expected("literal"));
        };
        self.pos += 1;
        Ok(literal)
    }

    /// Read a group with `delimiter`.
    ///
    /// # Errors
    ///
    /// * If the next tree is not one
    pub fn expect_group(&mut self, delimiter: Delimiter) -> Result<&'a Group> {
        let Some(group) = self.peek().and_then(|tree| tree.as_group(delimiter)) else {
            return Err(self.expected(match delimiter {
                Delimiter::Parenthesis => "parentheses",
                Delimiter::Brace => "curly braces",
                Delimiter::Bracket => "square brackets",
                Delimiter::None => "invisible group",
            }));
        };
        self.pos += 1;
        Ok(group)
    }

    /// Read one tree.
    ///
    /// # Errors
    ///
    /// * At the end of the input
    pub fn expect_tree(&mut self) -> Result<&'a TokenTree> {
        let tree = self.peek().ok_or_else(|| self.expected("token"))?;
        self.pos += 1;
        Ok(tree)
    }

    /// Fail unless the input is used up.
    ///
    /// # Errors
    ///
    /// * If trees remain
    pub fn expect_end(&self) -> Result<()> {
        if self.is_empty() {
            Ok(())
        } else {
            Err(self.error("unexpected token"))
        }
    }

    /// Read an expression's (or pattern's) trees: up to the first position where `stop` holds,
    /// outside the generic arguments of a turbofish (`f::<A, B>`), a qualified path
    /// (`<T as Trait>::f`) or a cast (`x as Map<A, B>`), whose commas and operators belong to
    /// the expression.
    pub fn take_expr(&mut self, stop: impl Fn(&Self) -> bool) -> &'a [TokenTree] {
        let start = *self;
        let mut depth = 0_usize;
        while let Some(tree) = self.peek() {
            if depth == 0 && (stop(self) || self.second_operand(start.pos)) {
                break;
            }
            match tree {
                TokenTree::Punct(punct) if punct.ch == '<' => {
                    let previous = self.pos.checked_sub(1).map(|index| &self.trees[index]);
                    let opens = depth > 0
                        || self.pos == start.pos
                        || matches!(previous, Some(TokenTree::Punct(colon)) if colon.ch == ':')
                        || matches!(previous, Some(TokenTree::Ident(ident)) if ident.name == "as");
                    if opens {
                        depth += 1;
                    }
                }
                TokenTree::Punct(punct) if punct.ch == '>' && depth > 0 => {
                    let arrow = matches!(
                        self.pos.checked_sub(1).map(|index| &self.trees[index]),
                        Some(TokenTree::Punct(minus)) if minus.ch == '-' && minus.spacing == Spacing::Joint
                    );
                    if !arrow {
                        depth -= 1;
                    }
                }
                _ => {}
            }
            self.pos += 1;
        }
        self.since(&start)
    }

    /// Whether the next tree starts a second operand right after one ended (`a b`, `f() x`),
    /// which no expression or pattern allows: the expression before it is complete.
    fn second_operand(&self, start: usize) -> bool {
        let operand_word = |ident: &Ident| {
            !is_keyword(&ident.name)
                || matches!(
                    ident.name.as_str(),
                    "self" | "Self" | "super" | "crate" | "true" | "false"
                )
        };
        let starts = match self.peek() {
            Some(TokenTree::Ident(ident)) => operand_word(ident),
            Some(TokenTree::Literal(_)) => true,
            _ => false,
        };
        if !starts || self.pos <= start {
            return false;
        }
        let previous = self.pos - 1;
        let after = |ch: char| previous > start && self.trees[previous - 1].is_punct(ch);
        match &self.trees[previous] {
            // Not a lifetime or label (`'a x`).
            TokenTree::Ident(ident) => operand_word(ident) && !after('\''),
            TokenTree::Literal(_) => true,
            TokenTree::Group(group) => match group.delimiter {
                Delimiter::Parenthesis => true,
                // Not an attribute (`#[attr] x`).
                Delimiter::Bracket => !after('#'),
                Delimiter::Brace | Delimiter::None => false,
            },
            TokenTree::Punct(_) => false,
        }
    }

    /// Advance past `count` trees.
    pub fn skip(&mut self, count: usize) {
        self.pos = (self.pos + count).min(self.trees.len());
    }
}

/// Whether the punctuation at `pos` starts an operator, rather than continuing one joined
/// from the characters before it (the `=` of `..=`).
fn starts_operator(trees: &[TokenTree], pos: usize) -> bool {
    let joint = |index: usize| matches!(&trees[index], TokenTree::Punct(punct) if punct.spacing == Spacing::Joint);
    let mut start = pos;
    while start > 0 && joint(start - 1) {
        start -= 1;
    }
    // Split the joined run into operators, longest first, as the compiler does.
    let mut index = start;
    while index < pos {
        let mut op = String::new();
        let mut len = 0;
        for (offset, tree) in trees[index..].iter().enumerate() {
            let TokenTree::Punct(punct) = tree else { break };
            let longer = format!("{op}{}", punct.ch);
            if offset > 0 && !OPERATORS.contains(&longer.as_str()) {
                break;
            }
            op = longer;
            len = offset + 1;
            if punct.spacing != Spacing::Joint {
                break;
            }
        }
        index += len.max(1);
    }
    index == pos
}

/// The number of trees `op` spans at the start of `trees`, if it is there as one operator: its
/// characters in order, each but the last joined to the next. A single-character `op` also
/// needs its character not to be joined into a longer operator (`=` is not the start of `=>`).
fn op_len(trees: &[TokenTree], op: &str) -> Option<usize> {
    let chars: Vec<char> = op.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        let TokenTree::Punct(punct) = trees.get(index)? else {
            return None;
        };
        if punct.ch != *ch {
            return None;
        }
        let last = index + 1 == chars.len();
        if !last && punct.spacing != Spacing::Joint {
            return None;
        }
        if last && punct.spacing == Spacing::Joint && joins(&chars, trees.get(index + 1)) {
            return None;
        }
    }
    Some(chars.len())
}

/// Whether the punctuation after an operator `op` extends it into a longer one.
fn joins(op: &[char], next: Option<&TokenTree>) -> bool {
    let Some(TokenTree::Punct(next)) = next else {
        return false;
    };
    let mut longer: String = op.iter().collect();
    longer.push(next.ch);
    OPERATORS
        .iter()
        .any(|candidate| candidate.starts_with(&longer))
}

/// Rust's multi-character operators.
pub const OPERATORS: &[&str] = &[
    "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "%=", "^=", "&=",
    "|=", "<<", ">>", "<<=", ">>=", "..", "...", "..=", "<-",
];

/// Split `trees` at each top-level `,`, dropping an empty last part (a trailing comma).
#[must_use]
pub fn split_commas(trees: &[TokenTree]) -> Vec<&[TokenTree]> {
    split_top_level(trees, |trees, index| trees[index].is_punct(','))
}

/// Split `trees` at each position where `at` holds, outside `<...>` generic arguments
/// (`->` does not close one), dropping an empty last part.
pub fn split_top_level(
    trees: &[TokenTree],
    at: impl Fn(&[TokenTree], usize) -> bool,
) -> Vec<&[TokenTree]> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = AngleDepth::default();
    for index in 0..trees.len() {
        if depth.is_top() && at(trees, index) {
            parts.push(&trees[start..index]);
            start = index + 1;
        }
        depth.step(trees, index);
    }
    if start < trees.len() {
        parts.push(&trees[start..]);
    }
    parts
}

/// Tracks nesting in `<...>` while scanning a type.
#[derive(Default, Clone, Copy, Debug)]
pub struct AngleDepth(usize);

impl AngleDepth {
    /// Outside every `<...>`.
    #[must_use]
    pub const fn is_top(self) -> bool {
        self.0 == 0
    }

    /// Account for `trees[index]`.
    pub fn step(&mut self, trees: &[TokenTree], index: usize) {
        match &trees[index] {
            TokenTree::Punct(punct) if punct.ch == '<' => self.0 += 1,
            TokenTree::Punct(punct) if punct.ch == '>' => {
                let arrow = index > 0
                    && matches!(&trees[index - 1], TokenTree::Punct(prev) if prev.ch == '-' && prev.spacing == Spacing::Joint);
                if !arrow {
                    self.0 = self.0.saturating_sub(1);
                }
            }
            _ => {}
        }
    }
}

/// The text of a path's trees without spaces (`::a::b`).
#[must_use]
pub fn path_string(trees: &[TokenTree]) -> String {
    crate::TokenStream::from(trees).compact_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::{Group, Literal, TokenStream};

    #[test]
    fn reads_fragments_through_invisible_delimiters() {
        let fragment = |tree: TokenTree| {
            TokenTree::Group(Group::new(Delimiter::None, TokenStream::from(tree)))
        };
        let trees = [
            fragment(TokenTree::Literal(Literal::suffixed(3, "usize"))),
            fragment(TokenTree::Literal(Literal::string("text"))),
            fragment(TokenTree::Ident(crate::Ident::new(
                "name",
                Span::call_site(),
            ))),
        ];
        let mut cursor = Cursor::new(&trees);
        assert_eq!(
            cursor.expect_literal().unwrap().int_value::<usize>(),
            Some(3)
        );
        assert_eq!(cursor.expect_lit_str().unwrap().0, "text");
        assert_eq!(cursor.expect_ident().unwrap().name, "name");
        assert!(cursor.is_empty());
    }

    #[test]
    fn ends_an_expression_before_a_second_operand() {
        for (text, expression) in [
            ("a b", "a"),
            ("f() x, y", "f ()"),
            ("x as T, y", "x as T"),
            ("&'a T, y", "& 'a T"),
            ("#[attr] x, y", "# [attr] x"),
            ("async move { x }, y", "async move { x }"),
        ] {
            let tokens = crate::lex(text).unwrap();
            let mut cursor = Cursor::new(tokens.trees());
            let taken = cursor.take_expr(|cursor| cursor.peek_op(","));
            assert_eq!(TokenStream::from(taken).to_string(), expression, "{text}");
        }
    }

    #[test]
    fn splits_operators_as_the_compiler_joins_them() {
        let tokens = crate::lex("a ..= b = c => d").unwrap();
        let mut cursor = Cursor::new(tokens.trees());
        let pattern = cursor.take_expr(|cursor| cursor.peek_op("="));
        assert_eq!(TokenStream::from(pattern).to_string(), "a ..= b");
        assert!(cursor.eat_op("="));
        assert!(!cursor.peek_op("="));
        cursor.skip(1);
        assert!(cursor.peek_op("=>"));
    }
}
