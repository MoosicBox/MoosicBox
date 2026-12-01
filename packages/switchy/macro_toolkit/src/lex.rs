//! Rust source text to token trees, as the compiler's `TokenStream::from_str` reads it.
//!
//! Used for code templates, for generated source text, for module files a macro loads, and in
//! tests. Comments are dropped and doc comments become `#[doc = "..."]` attributes. Identifiers
//! are read with `char::is_alphabetic`/`is_alphanumeric` rather than the full `XID` tables.

use std::fmt;

use crate::tokens::{Delimiter, Group, Ident, Literal, Punct, Spacing, TokenStream, TokenTree};

/// Text that is not a sequence of Rust tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexError {
    pub message: String,
    /// Byte offset of the problem.
    pub offset: usize,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.message, self.offset)
    }
}

impl std::error::Error for LexError {}

/// The characters that make punctuation tokens.
const PUNCT: &str = "=<>!~+-*/%^&|@.,;:#$?";

/// Read `source` into token trees.
///
/// # Errors
///
/// * If a delimiter is unbalanced, or a literal or comment is unterminated
pub fn lex(source: &str) -> Result<TokenStream, LexError> {
    Lexer { source, pos: 0 }.run()
}

/// Read a whole source file: [`lex`] after a byte-order mark and a `#!` shebang line.
///
/// # Errors
///
/// * As [`lex`]
pub fn lex_file(source: &str) -> Result<TokenStream, LexError> {
    let mut start = source
        .strip_prefix('\u{feff}')
        .map_or(0, |_| '\u{feff}'.len_utf8());
    let rest = &source[start..];
    if rest.starts_with("#!") && !rest[2..].trim_start().starts_with('[') {
        start += rest.find('\n').unwrap_or(rest.len());
    }
    Lexer { source, pos: start }.run()
}

struct Lexer<'a> {
    source: &'a str,
    pos: usize,
}

fn ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

impl Lexer<'_> {
    fn rest(&self) -> &str {
        &self.source[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn peek2(&self) -> Option<char> {
        self.rest().chars().nth(1)
    }

    fn error(&self, message: &str) -> LexError {
        LexError {
            message: message.to_owned(),
            offset: self.pos,
        }
    }

    fn run(mut self) -> Result<TokenStream, LexError> {
        // Each open group: its delimiter, where it opened, and its trees so far.
        let mut stack: Vec<(Delimiter, usize, Vec<TokenTree>)> = Vec::new();
        let mut trees = Vec::new();
        loop {
            self.skip_trivia(&mut trees)?;
            let Some(ch) = self.peek() else { break };
            let close = match ch {
                ')' => Some(Delimiter::Parenthesis),
                ']' => Some(Delimiter::Bracket),
                '}' => Some(Delimiter::Brace),
                _ => None,
            };
            let open = match ch {
                '(' => Some(Delimiter::Parenthesis),
                '[' => Some(Delimiter::Bracket),
                '{' => Some(Delimiter::Brace),
                _ => None,
            };
            if let Some(delimiter) = open {
                stack.push((delimiter, self.pos, std::mem::take(&mut trees)));
                self.pos += 1;
            } else if let Some(delimiter) = close {
                let Some((open, _, outer)) = stack.pop() else {
                    return Err(self.error("unexpected closing delimiter"));
                };
                if open != delimiter {
                    return Err(self.error("mismatched closing delimiter"));
                }
                self.pos += 1;
                let inner = std::mem::replace(&mut trees, outer);
                trees.push(TokenTree::Group(Group::new(delimiter, TokenStream(inner))));
            } else {
                let token = self.token(ch)?;
                trees.extend(token);
            }
        }
        if let Some((_, offset, _)) = stack.pop() {
            return Err(LexError {
                message: "unclosed delimiter".to_owned(),
                offset,
            });
        }
        Ok(TokenStream(trees))
    }

    /// Skip whitespace and comments, turning doc comments into attributes.
    fn skip_trivia(&mut self, trees: &mut Vec<TokenTree>) -> Result<(), LexError> {
        loop {
            let rest = self.rest();
            let Some(ch) = rest.chars().next() else {
                return Ok(());
            };
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else if rest.starts_with("//") {
                let end = rest.find('\n').unwrap_or(rest.len());
                let text = &rest[2..end];
                let text = text.strip_suffix('\r').unwrap_or(text);
                let doc = if text.starts_with('/') && !text.starts_with("//") {
                    Some((false, &text[1..]))
                } else {
                    text.strip_prefix('!').map(|doc| (true, doc))
                };
                if let Some((inner, doc)) = doc {
                    trees.extend(doc_attribute(inner, doc));
                }
                self.pos += end;
            } else if rest.starts_with("/*") {
                let end = block_comment_end(rest)
                    .ok_or_else(|| self.error("unterminated block comment"))?;
                let body = &rest[2..end - 2];
                let doc = if body.starts_with('*')
                    && !body.starts_with("**")
                    && !body.is_empty()
                    && body != "*"
                {
                    Some((false, &body[1..]))
                } else {
                    body.strip_prefix('!').map(|doc| (true, doc))
                };
                if let Some((inner, doc)) = doc {
                    trees.extend(doc_attribute(inner, doc));
                }
                self.pos += end;
            } else {
                return Ok(());
            }
        }
    }

    fn token(&mut self, ch: char) -> Result<Vec<TokenTree>, LexError> {
        let start = self.pos;
        // Raw identifiers, and the prefixes of byte, C and raw string literals.
        if let Some(rest) = self.rest().strip_prefix("r#")
            && rest.starts_with(ident_start)
        {
            self.pos += 2;
            self.eat_while(ident_continue);
            return Ok(vec![self.ident(start)]);
        }
        for prefix in ["br", "cr", "r"] {
            if let Some(rest) = self.rest().strip_prefix(prefix)
                && rest.starts_with(['"', '#'])
                && rest.trim_start_matches('#').starts_with('"')
            {
                self.pos += prefix.len();
                self.raw_string()?;
                return Ok(vec![self.literal(start)]);
            }
        }
        for prefix in ["b", "c"] {
            if let Some(rest) = self.rest().strip_prefix(prefix)
                && let Some(quote) = rest
                    .chars()
                    .next()
                    .filter(|q| *q == '"' || (*q == '\'' && prefix == "b"))
            {
                self.pos += prefix.len() + 1;
                self.quoted(quote)?;
                return Ok(vec![self.literal(start)]);
            }
        }
        if ident_start(ch) {
            self.eat_while(ident_continue);
            return Ok(vec![self.ident(start)]);
        }
        if ch.is_ascii_digit() {
            self.number();
            return Ok(vec![self.literal(start)]);
        }
        match ch {
            '"' => {
                self.pos += 1;
                self.quoted('"')?;
                Ok(vec![self.literal(start)])
            }
            '\'' => self.quote_or_lifetime(),
            _ if PUNCT.contains(ch) => {
                self.pos += 1;
                let joint = self.peek().is_some_and(|next| PUNCT.contains(next));
                Ok(vec![TokenTree::Punct(Punct::new(
                    ch,
                    if joint {
                        Spacing::Joint
                    } else {
                        Spacing::Alone
                    },
                ))])
            }
            _ => Err(self.error(&format!("unexpected character {ch:?}"))),
        }
    }

    fn eat_while(&mut self, keep: impl Fn(char) -> bool) {
        let rest = self.rest();
        let len = rest.find(|ch| !keep(ch)).unwrap_or(rest.len());
        self.pos += len;
    }

    fn ident(&self, start: usize) -> TokenTree {
        TokenTree::Ident(Ident::new(
            &self.source[start..self.pos],
            crate::Span::call_site(),
        ))
    }

    fn literal(&mut self, start: usize) -> TokenTree {
        // A suffix (`5usize`, `"a"suffix`).
        if self.peek().is_some_and(ident_start) {
            self.eat_while(ident_continue);
        }
        TokenTree::Literal(Literal {
            repr: self.source[start..self.pos].to_owned(),
            span: crate::Span::call_site(),
        })
    }

    /// The rest of a quoted literal after its opening `quote`.
    fn quoted(&mut self, quote: char) -> Result<(), LexError> {
        let mut chars = self.rest().char_indices();
        while let Some((index, ch)) = chars.next() {
            if ch == '\\' {
                chars.next();
            } else if ch == quote {
                self.pos += index + 1;
                return Ok(());
            }
        }
        Err(self.error("unterminated literal"))
    }

    /// A raw string from its hashes: `#"..."#`.
    fn raw_string(&mut self) -> Result<(), LexError> {
        let hashes = self.rest().len() - self.rest().trim_start_matches('#').len();
        self.pos += hashes + 1;
        let close = format!("\"{}", "#".repeat(hashes));
        let end = self
            .rest()
            .find(&close)
            .ok_or_else(|| self.error("unterminated raw string"))?;
        self.pos += end + close.len();
        Ok(())
    }

    fn number(&mut self) {
        let rest = self.rest();
        let radix = match rest.get(..2) {
            Some("0x") => 16,
            Some("0o") => 8,
            Some("0b") => 2,
            _ => 10,
        };
        if radix != 10 {
            self.pos += 2;
        }
        self.eat_while(|ch| ch.is_digit(radix) || ch == '_');
        if radix != 10 {
            return;
        }
        // A fraction: `.` not followed by another `.` or an identifier (`1..2`, `1.max(2)`).
        if self.peek() == Some('.')
            && !self
                .peek2()
                .is_some_and(|next| next == '.' || ident_start(next))
        {
            self.pos += 1;
            self.eat_while(|ch| ch.is_ascii_digit() || ch == '_');
        }
        let exponent = self.rest().strip_prefix(['e', 'E']).is_some_and(|rest| {
            rest.trim_start_matches(['+', '-'])
                .starts_with(|ch: char| ch.is_ascii_digit() || ch == '_')
        });
        if exponent {
            self.pos += 1;
            if self.peek().is_some_and(|ch| ch == '+' || ch == '-') {
                self.pos += 1;
            }
            self.eat_while(|ch| ch.is_ascii_digit() || ch == '_');
        }
    }

    /// A character literal (`'a'`, `'\n'`) or a lifetime (`'a`, as `'` joined to `a`).
    fn quote_or_lifetime(&mut self) -> Result<Vec<TokenTree>, LexError> {
        let start = self.pos;
        let mut chars = self.rest().chars().skip(1);
        let first = chars
            .next()
            .ok_or_else(|| self.error("unterminated character literal"))?;
        let second = chars.next();
        if first != '\\' && second != Some('\'') && (ident_start(first) || first.is_ascii_digit()) {
            self.pos += 1;
            let ident_start_pos = self.pos;
            if self.rest().starts_with("r#") {
                self.pos += 2;
            }
            self.eat_while(ident_continue);
            return Ok(vec![
                TokenTree::Punct(Punct::new('\'', Spacing::Joint)),
                self.ident(ident_start_pos),
            ]);
        }
        self.pos += 1;
        self.quoted('\'')?;
        Ok(vec![self.literal(start)])
    }
}

/// The length of a (nested) block comment at the start of `text`, through its `*/`.
const fn block_comment_end(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut index = 0;
    let bytes = text.as_bytes();
    while index + 1 < bytes.len() {
        match (bytes[index], bytes[index + 1]) {
            (b'/', b'*') => {
                depth += 1;
                index += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                index += 2;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => index += 1,
        }
    }
    None
}

/// `#[doc = "..."]` (or `#![doc = "..."]`) for a doc comment, as the compiler presents one to a
/// procedural macro: a string literal escaped with `char::escape_debug`.
fn doc_attribute(inner: bool, text: &str) -> Vec<TokenTree> {
    let mut escaped = String::from("\"");
    for ch in text.chars() {
        escaped.extend(ch.escape_debug());
    }
    escaped.push('"');
    let body = TokenStream(vec![
        TokenTree::Ident(Ident::new("doc", crate::Span::call_site())),
        TokenTree::Punct(Punct::new('=', Spacing::Alone)),
        TokenTree::Literal(Literal {
            repr: escaped,
            span: crate::Span::call_site(),
        }),
    ]);
    let mut trees = vec![TokenTree::Punct(Punct::new('#', Spacing::Alone))];
    if inner {
        trees.push(TokenTree::Punct(Punct::new('!', Spacing::Alone)));
    }
    trees.push(TokenTree::Group(Group::new(Delimiter::Bracket, body)));
    trees
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(source: &str) -> String {
        let stream = lex(source).unwrap();
        stream
            .trees()
            .iter()
            .map(|tree| match tree {
                TokenTree::Group(group) => format!("G{:?}[{}]", group.delimiter, group.stream),
                TokenTree::Ident(ident) => format!("I{}", ident.name),
                TokenTree::Punct(punct) => {
                    format!(
                        "P{}{}",
                        punct.ch,
                        if punct.spacing == Spacing::Joint {
                            "j"
                        } else {
                            ""
                        }
                    )
                }
                TokenTree::Literal(literal) => format!("L{}", literal.repr),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn reads_operators_with_their_spacing() {
        assert_eq!(shape("a::b => c"), "Ia P:j P: Ib P=j P> Ic");
        assert_eq!(shape("&'a x"), "P& P'j Ia Ix");
        assert_eq!(shape("x..=y"), "Ix P.j P.j P= Iy");
    }

    #[test]
    fn reads_literals() {
        assert_eq!(shape("1..2"), "L1 P.j P. L2");
        assert_eq!(shape("1.max(2)"), "L1 P. Imax GParenthesis[2]");
        assert_eq!(shape("x.0.1"), "Ix P. L0.1");
        assert_eq!(
            shape("1.5e-3f64 0xffu8 5usize"),
            "L1.5e-3f64 L0xffu8 L5usize"
        );
        assert_eq!(
            shape(r##"r#"a"b"# b"x" br"y" c"z" 'c' '\'' b'\n'"##),
            r##"Lr#"a"b"# Lb"x" Lbr"y" Lc"z" L'c' L'\'' Lb'\n'"##
        );
        assert_eq!(shape(r#""a\"b" r#raw"#), r#"L"a\"b" Ir#raw"#);
        assert_eq!(shape("'static '_ 'r#x"), "P'j Istatic P'j I_ P'j Ir#x");
    }

    #[test]
    fn turns_doc_comments_into_attributes() {
        assert_eq!(
            shape("/// a \"b\"\nx"),
            r#"P# GBracket[doc = " a \"b\""] Ix"#
        );
        assert_eq!(
            shape("//! inner\n//// plain\n/* c /* nested */ */ /** block */ /**/"),
            r#"P# P! GBracket[doc = " inner"] P# GBracket[doc = " block "]"#
        );
    }

    #[test]
    fn rejects_unbalanced_delimiters() {
        assert!(lex("(]").is_err());
        assert!(lex("{").is_err());
        assert!(lex(")").is_err());
        assert!(lex("\"open").is_err());
    }

    #[test]
    fn skips_a_shebang_in_files() {
        assert_eq!(
            lex_file("#!/usr/bin/env run\nfn f() {}")
                .unwrap()
                .to_string(),
            "fn f () {}"
        );
        assert_eq!(lex_file("#![allow(x)]").unwrap().trees().len(), 3);
    }
}
