//! Conversion between the compiler's tokens and [`crate::TokenStream`].
//!
//! Only a running procedural macro can call these (the compiler's token API panics anywhere
//! else); everything else in this crate works without them.

use std::str::FromStr as _;

use crate::tokens::{
    Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree,
};

impl From<proc_macro::TokenStream> for TokenStream {
    fn from(stream: proc_macro::TokenStream) -> Self {
        stream.into_iter().map(TokenTree::from).collect()
    }
}

impl From<proc_macro::TokenTree> for TokenTree {
    fn from(tree: proc_macro::TokenTree) -> Self {
        match tree {
            proc_macro::TokenTree::Group(group) => Self::Group(Group {
                delimiter: match group.delimiter() {
                    proc_macro::Delimiter::Parenthesis => Delimiter::Parenthesis,
                    proc_macro::Delimiter::Brace => Delimiter::Brace,
                    proc_macro::Delimiter::Bracket => Delimiter::Bracket,
                    proc_macro::Delimiter::None => Delimiter::None,
                },
                span: group.span().into(),
                close: group.span_close().into(),
                stream: group.stream().into(),
            }),
            proc_macro::TokenTree::Ident(ident) => Self::Ident(Ident {
                name: ident.to_string(),
                span: ident.span().into(),
            }),
            proc_macro::TokenTree::Punct(punct) => Self::Punct(Punct {
                ch: punct.as_char(),
                spacing: match punct.spacing() {
                    proc_macro::Spacing::Joint => Spacing::Joint,
                    proc_macro::Spacing::Alone => Spacing::Alone,
                },
                span: punct.span().into(),
            }),
            proc_macro::TokenTree::Literal(literal) => Self::Literal(Literal {
                repr: literal.to_string(),
                span: literal.span().into(),
            }),
        }
    }
}

fn native_span(span: Span) -> proc_macro::Span {
    span.native.unwrap_or_else(proc_macro::Span::call_site)
}

/// Converts trees, handing each run of trees that carry no span of their own (template and
/// generated tokens) to the compiler as text in one call: it reads them back as the same
/// tokens with call-site spans, as building them one by one would give, at a fraction of the
/// cost for large generated code.
impl From<TokenStream> for proc_macro::TokenStream {
    fn from(stream: TokenStream) -> Self {
        let mut out = Self::new();
        let mut run = Vec::new();
        for tree in stream.0 {
            if spanless(&tree) {
                run.push(tree);
            } else {
                flush(&mut run, &mut out);
                out.extend([proc_macro::TokenTree::from(tree)]);
            }
        }
        flush(&mut run, &mut out);
        out
    }
}

/// Whether `tree` (and everything in it) has only call-site spans and prints as text that
/// lexes back to it.
fn spanless(tree: &TokenTree) -> bool {
    match tree {
        TokenTree::Group(group) => {
            group.span.native.is_none()
                && group.delimiter != Delimiter::None
                && group.stream.trees().iter().all(spanless)
        }
        TokenTree::Ident(ident) => ident.span.native.is_none(),
        TokenTree::Punct(punct) => punct.span.native.is_none(),
        TokenTree::Literal(literal) => literal.span.native.is_none(),
    }
}

/// Append `run` to `out` through the compiler's lexer (one by one if it does not lex), and
/// empty it. A last character joined to what follows the run is converted on its own, so its
/// spacing survives.
fn flush(run: &mut Vec<TokenTree>, out: &mut proc_macro::TokenStream) {
    let joined =
        matches!(run.last(), Some(TokenTree::Punct(punct)) if punct.spacing == Spacing::Joint);
    let last = if joined { run.pop() } else { None };
    if !run.is_empty() {
        let stream = TokenStream(std::mem::take(run));
        match proc_macro::TokenStream::from_str(&stream.to_string()) {
            Ok(native) => out.extend(native),
            Err(_) => out.extend(stream.0.into_iter().map(proc_macro::TokenTree::from)),
        }
    }
    out.extend(last.map(proc_macro::TokenTree::from));
}

impl From<TokenTree> for proc_macro::TokenTree {
    fn from(tree: TokenTree) -> Self {
        match tree {
            TokenTree::Group(group) => {
                let mut native = proc_macro::Group::new(
                    match group.delimiter {
                        Delimiter::Parenthesis => proc_macro::Delimiter::Parenthesis,
                        Delimiter::Brace => proc_macro::Delimiter::Brace,
                        Delimiter::Bracket => proc_macro::Delimiter::Bracket,
                        Delimiter::None => proc_macro::Delimiter::None,
                    },
                    proc_macro::TokenStream::from(group.stream),
                );
                if let Some(span) = group.span.native {
                    native.set_span(span);
                }
                Self::Group(native)
            }
            TokenTree::Ident(ident) => {
                let span = native_span(ident.span);
                Self::Ident(ident.name.strip_prefix("r#").map_or_else(
                    || proc_macro::Ident::new(&ident.name, span),
                    |raw| proc_macro::Ident::new_raw(raw, span),
                ))
            }
            TokenTree::Punct(punct) => {
                let mut native = proc_macro::Punct::new(
                    punct.ch,
                    match punct.spacing {
                        Spacing::Joint => proc_macro::Spacing::Joint,
                        Spacing::Alone => proc_macro::Spacing::Alone,
                    },
                );
                native.set_span(native_span(punct.span));
                Self::Punct(native)
            }
            TokenTree::Literal(literal) => {
                let mut native = proc_macro::Literal::from_str(&literal.repr)
                    .unwrap_or_else(|_| panic!("invalid literal {}", literal.repr));
                native.set_span(native_span(literal.span));
                Self::Literal(native)
            }
        }
    }
}
