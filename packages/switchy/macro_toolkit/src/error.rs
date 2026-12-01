//! Macro errors, reported as `compile_error!` at the offending tokens.

use std::fmt;

use crate::tokens::{
    Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree,
};

/// An error to report at a range of the macro's input.
#[derive(Clone, Debug)]
pub struct Error {
    message: String,
    start: Span,
    end: Span,
}

/// The result of parsing or expanding.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// An error at `span`.
    #[must_use]
    pub fn new(span: Span, message: impl fmt::Display) -> Self {
        Self {
            message: message.to_string(),
            start: span,
            end: span,
        }
    }

    /// An error covering `tokens`: from the first tree's span to the last's (the call site
    /// when there are none).
    #[must_use]
    pub fn spanned(tokens: &[TokenTree], message: impl fmt::Display) -> Self {
        let start = tokens.first().map_or_else(Span::call_site, TokenTree::span);
        let end = tokens.last().map_or(start, TokenTree::span);
        Self {
            message: message.to_string(),
            start,
            end,
        }
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// `::core::compile_error! { "message" }`, spanned so the compiler underlines the input
    /// range.
    #[must_use]
    pub fn to_compile_error(&self) -> TokenStream {
        let start = self.start;
        let punct = |ch, spacing| {
            let mut punct = Punct::new(ch, spacing);
            punct.span = start;
            TokenTree::Punct(punct)
        };
        let mut message = Literal::string(&self.message);
        message.span = self.end;
        let mut body = Group::new(
            Delimiter::Brace,
            TokenStream(vec![TokenTree::Literal(message)]),
        );
        body.span = self.end;
        TokenStream(vec![
            punct(':', Spacing::Joint),
            punct(':', Spacing::Alone),
            TokenTree::Ident(Ident::new("core", start)),
            punct(':', Spacing::Joint),
            punct(':', Spacing::Alone),
            TokenTree::Ident(Ident::new("compile_error", start)),
            punct('!', Spacing::Alone),
            TokenTree::Group(body),
        ])
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}
