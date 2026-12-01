//! Code emission: Rust source templates with `#name` holes.
//!
//! A template is the generated code written out as text; each `#name` is replaced by the
//! tokens bound to `name`. Template tokens get the call-site span (or the span given to
//! [`render_spanned`]); bound tokens keep their own, so errors in user-written parts still
//! point at the user's code.
//!
//! ```
//! use switchy_macro_toolkit::{Ident, Span, tokens};
//!
//! let name = Ident::new("Config", Span::call_site());
//! let count = 3_usize;
//! let code = tokens!("impl #name { const COUNT: usize = #count; }", name, count);
//! assert_eq!(code.to_string(), "impl Config { const COUNT : usize = 3usize ; }");
//! ```

use crate::lex::lex;
use crate::tokens::{Group, Ident, Literal, Punct, Span, TokenStream, TokenTree};

/// Values a template hole accepts.
pub trait ToTokens {
    /// Append this value's tokens to `out`.
    fn to_tokens(&self, out: &mut TokenStream);

    /// This value's tokens.
    fn to_token_stream(&self) -> TokenStream {
        let mut out = TokenStream::new();
        self.to_tokens(&mut out);
        out
    }
}

impl ToTokens for TokenStream {
    fn to_tokens(&self, out: &mut TokenStream) {
        out.extend(self.0.iter().cloned());
    }
}

impl ToTokens for TokenTree {
    fn to_tokens(&self, out: &mut TokenStream) {
        out.push(self.clone());
    }
}

impl ToTokens for [TokenTree] {
    fn to_tokens(&self, out: &mut TokenStream) {
        out.extend(self.iter().cloned());
    }
}

impl ToTokens for Group {
    fn to_tokens(&self, out: &mut TokenStream) {
        out.push(self.clone());
    }
}

impl ToTokens for Ident {
    fn to_tokens(&self, out: &mut TokenStream) {
        out.push(self.clone());
    }
}

impl ToTokens for Punct {
    fn to_tokens(&self, out: &mut TokenStream) {
        out.push(self.clone());
    }
}

impl ToTokens for Literal {
    fn to_tokens(&self, out: &mut TokenStream) {
        out.push(self.clone());
    }
}

/// A string literal.
impl ToTokens for str {
    fn to_tokens(&self, out: &mut TokenStream) {
        out.push(Literal::string(self));
    }
}

/// A string literal.
impl ToTokens for String {
    fn to_tokens(&self, out: &mut TokenStream) {
        self.as_str().to_tokens(out);
    }
}

/// `true` or `false`.
impl ToTokens for bool {
    fn to_tokens(&self, out: &mut TokenStream) {
        out.push(Ident::new(
            if *self { "true" } else { "false" },
            Span::call_site(),
        ));
    }
}

macro_rules! suffixed_integers {
    ($($ty:ident)*) => {$(
        /// An integer literal with its type suffix (`3usize`).
        impl ToTokens for $ty {
            fn to_tokens(&self, out: &mut TokenStream) {
                out.push(Literal::suffixed(self, stringify!($ty)));
            }
        }
    )*};
}

suffixed_integers!(u8 u16 u32 u64 u128 usize i8 i16 i32 i64 i128 isize);

/// The value's tokens, or nothing.
impl<T: ToTokens> ToTokens for Option<T> {
    fn to_tokens(&self, out: &mut TokenStream) {
        if let Some(value) = self {
            value.to_tokens(out);
        }
    }
}

/// Every element's tokens, in order.
impl<T: ToTokens> ToTokens for Vec<T> {
    fn to_tokens(&self, out: &mut TokenStream) {
        for value in self {
            value.to_tokens(out);
        }
    }
}

impl<T: ToTokens + ?Sized> ToTokens for &T {
    fn to_tokens(&self, out: &mut TokenStream) {
        (**self).to_tokens(out);
    }
}

/// Every element's tokens with `separator` between them (as `quote!`'s `#(#x),*`).
pub fn separated<T: ToTokens>(values: impl IntoIterator<Item = T>, separator: char) -> TokenStream {
    let mut out = TokenStream::new();
    for (index, value) in values.into_iter().enumerate() {
        if index > 0 {
            out.push(Punct::new(separator, crate::Spacing::Alone));
        }
        value.to_tokens(&mut out);
    }
    out
}

/// `template` with each `#name` replaced by the tokens bound to `name`; template tokens get
/// the call-site span.
///
/// # Panics
///
/// * If the template is not valid token text, or names a hole that is not bound (both
///   mistakes in the macro, caught by its tests)
#[must_use]
pub fn render(template: &str, holes: &[(&str, TokenStream)]) -> TokenStream {
    render_with(template, holes, None)
}

/// [`render`], with every template token given `span`.
///
/// # Panics
///
/// * As [`render`]
#[must_use]
pub fn render_spanned(span: Span, template: &str, holes: &[(&str, TokenStream)]) -> TokenStream {
    render_with(template, holes, Some(span))
}

fn render_with(template: &str, holes: &[(&str, TokenStream)], span: Option<Span>) -> TokenStream {
    let parsed =
        lex(template).unwrap_or_else(|error| panic!("invalid template ({error}): {template}"));
    fill(parsed, holes, span)
}

fn fill(stream: TokenStream, holes: &[(&str, TokenStream)], span: Option<Span>) -> TokenStream {
    let mut out = TokenStream::new();
    let mut trees = stream.into_iter().peekable();
    while let Some(mut tree) = trees.next() {
        if tree.is_punct('#')
            && let Some(TokenTree::Ident(name)) = trees.peek()
        {
            let value = holes
                .iter()
                .find(|(hole, _)| *hole == name.name)
                .unwrap_or_else(|| panic!("template hole `#{}` is not bound", name.name));
            // A character before a hole is not joined to what the hole holds (`<#ty>`).
            if let Some(TokenTree::Punct(before)) = out.0.last_mut() {
                before.spacing = crate::Spacing::Alone;
            }
            out.extend(value.1.0.iter().cloned());
            trees.next();
            continue;
        }
        if let TokenTree::Group(group) = &mut tree {
            group.stream = fill(std::mem::take(&mut group.stream), holes, span);
        }
        if let Some(span) = span {
            tree.set_span(span);
        }
        out.push(tree);
    }
    out
}

/// Render a template ([`render`]); holes are bound as `name = value` or, for a variable of
/// the same name, just `name`. Values are anything [`ToTokens`].
///
/// ```
/// # use switchy_macro_toolkit::tokens;
/// let fields = vec![tokens!("a: u8,"), tokens!("b: u8,")];
/// let code = tokens!("struct S { #fields }", fields);
/// assert_eq!(code.to_string(), "struct S { a : u8 , b : u8 , }");
/// ```
#[macro_export]
macro_rules! tokens {
    ($template:expr $(, $name:ident $(= $value:expr)?)* $(,)?) => {
        $crate::render(
            $template,
            &[$((
                ::core::stringify!($name),
                $crate::ToTokens::to_token_stream(&$crate::__hole_value!($name $(= $value)?)),
            )),*],
        )
    };
}

/// [`tokens!`] with every template token given a span: `tokens_spanned!(span => "...", ...)`.
#[macro_export]
macro_rules! tokens_spanned {
    ($span:expr => $template:expr $(, $name:ident $(= $value:expr)?)* $(,)?) => {
        $crate::render_spanned(
            $span,
            $template,
            &[$((
                ::core::stringify!($name),
                $crate::ToTokens::to_token_stream(&$crate::__hole_value!($name $(= $value)?)),
            )),*],
        )
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __hole_value {
    ($name:ident = $value:expr) => {
        $value
    };
    ($name:ident) => {
        $name
    };
}
