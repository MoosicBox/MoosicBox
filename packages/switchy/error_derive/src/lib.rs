//! `#[derive(Error)]`: `Display`, `std::error::Error` and `From` for error types, from messages
//! declared next to each variant.
//!
//! ```
//! use switchy_error_derive::Error;
//!
//! #[derive(Debug, Error)]
//! pub enum LoadError {
//!     #[error("failed to read {path}: {source}")]
//!     Read { path: String, source: std::io::Error },
//!     #[error("invalid value {0:?}")]
//!     Invalid(String),
//!     #[error(transparent)]
//!     Format(#[from] std::fmt::Error),
//! }
//!
//! let error = LoadError::Invalid("x".to_owned());
//! assert_eq!(error.to_string(), "invalid value \"x\"");
//! ```
//!
//! * `#[error("...", args...)]` on a variant (or a struct) is its message: a format string over
//!   the fields (`{field}`, or `{0}` for a tuple field) followed by any extra arguments, which
//!   can name the fields too (`path.display()`).
//! * `#[error(transparent)]` forwards `Display` and `source()` to the single field.
//! * A field marked `#[source]`, or named `source`, is the error's `source()`.
//! * `#[from]` on the only field of a variant also derives `From` for the field's type; the
//!   field is the source.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

extern crate proc_macro;

use switchy_macro_toolkit::item::{
    Attribute, Data, DeriveInput, Field, Fields, Meta, impl_generics,
};
use switchy_macro_toolkit::{
    Error, Ident, Literal, Result, Span, TokenStream, TokenTree, separated, tokens,
};

/// Derive `Display`, `std::error::Error` and `From` conversions; see the crate documentation.
#[proc_macro_derive(Error, attributes(error, from, source))]
pub fn derive_error(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = TokenStream::from(input);
    expand(&input)
        .unwrap_or_else(|error| error.to_compile_error())
        .into()
}

/// A generic type's `impl` parameters, its arguments, and its `where` clause.
struct Generics<'a> {
    params: TokenStream,
    args: TokenStream,
    where_clause: &'a [TokenTree],
}

/// What a variant (or struct) displays.
enum Message {
    /// `#[error(transparent)]`
    Transparent,
    /// No `#[error(...)]` on the type: its `Display` is written by hand.
    Handwritten,
    /// `#[error("format", args...)]`: the format string and the trees after it.
    Format {
        format: Literal,
        /// The arguments after the format string, `.field` shorthands resolved.
        args: TokenStream,
    },
}

/// A variant, or the struct itself.
struct Shape<'a> {
    /// `Self::Variant`, or `Self`.
    path: TokenStream,
    fields: &'a Fields<'a>,
    message: Message,
    /// The field `source()` returns.
    source: Option<usize>,
    /// The field `#[from]` converts from.
    from: Option<usize>,
}

fn expand(input: &TokenStream) -> Result<TokenStream> {
    let input = DeriveInput::parse(input.trees())?;
    // Without any `#[error(...)]`, `Display` is written by hand.
    let displayed = match &input.data {
        Data::Enum(variants) => variants
            .iter()
            .any(|variant| attrs_named(&variant.attrs, "error").next().is_some()),
        _ => attrs_named(&input.attrs, "error").next().is_some(),
    };
    let shapes = match &input.data {
        Data::Enum(variants) => variants
            .iter()
            .map(|variant| {
                let name = variant.ident;
                Shape::parse(
                    tokens!("Self::#name", name),
                    &variant.attrs,
                    &variant.fields,
                    variant.tokens,
                    displayed,
                )
            })
            .collect::<Result<Vec<_>>>()?,
        Data::Struct(fields) => vec![Shape::parse(
            tokens!("Self"),
            &input.attrs,
            fields,
            input.tokens,
            displayed,
        )?],
        Data::Union(_) => {
            return Err(Error::spanned(
                input.tokens,
                "#[derive(Error)] does not support unions",
            ));
        }
    };

    let name = input.ident;
    let generics = {
        let (params, args) = impl_generics(input.generics);
        Generics {
            params,
            args,
            where_clause: input.where_clause,
        }
    };
    let display_arms: TokenStream = shapes.iter().map(Shape::display_arm).collect();
    let source_arms: TokenStream = shapes.iter().filter_map(Shape::source_arm).collect();
    let no_source = shapes
        .iter()
        .any(|shape| shape.source.is_none() && !matches!(shape.message, Message::Transparent))
        .then(|| tokens!("_ => ::core::option::Option::None,"));
    let source_fn = (!source_arms.is_empty()).then(|| {
        tokens!(
            "fn source(&self) -> ::core::option::Option<&(dyn ::std::error::Error + 'static)> {
                #[allow(deprecated)]
                match self {
                    #source_arms
                    #no_source
                }
            }",
            source_arms,
            no_source,
        )
    });
    let from_impls: TokenStream = shapes
        .iter()
        .filter_map(|shape| shape.conversion(name, &generics))
        .collect();
    // An empty enum has no value to display.
    let display_body = if shapes.is_empty() {
        tokens!("match *self {}")
    } else {
        tokens!("match self { #display_arms }", display_arms)
    };

    Ok(impls(
        name,
        &generics,
        displayed.then_some(display_body),
        source_fn.as_ref(),
        &from_impls,
    ))
}

/// The `Display` impl (unless it is written by hand), the `Error` impl and the `From`
/// conversions, for `name` with `generics`.
fn impls(
    name: &Ident,
    generics: &Generics<'_>,
    display_body: Option<TokenStream>,
    source_fn: Option<&TokenStream>,
    from_impls: &TokenStream,
) -> TokenStream {
    let (impl_generics, type_generics, where_clause) =
        (&generics.params, &generics.args, generics.where_clause);
    // `Error` needs `Debug` and `Display`, which a generic type may have only for some
    // arguments.
    let separator = (!where_clause.is_empty()
        && !where_clause.last().is_some_and(|tree| tree.is_punct(',')))
    .then(|| tokens!(","));
    let error_bounds = if where_clause.is_empty() {
        tokens!("where Self: ::core::fmt::Debug + ::core::fmt::Display")
    } else {
        tokens!(
            "#where_clause #separator Self: ::core::fmt::Debug + ::core::fmt::Display",
            where_clause,
            separator
        )
    };
    let display_impl = display_body.map(|display_body| {
        tokens!(
            "impl #impl_generics ::core::fmt::Display for #name #type_generics #where_clause {
                #[allow(unused_variables, deprecated, clippy::used_underscore_binding)]
                fn fmt(&self, __formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                    #display_body
                }
            }",
            impl_generics,
            name,
            type_generics,
            where_clause,
            display_body,
        )
    });

    tokens!(
        "#display_impl

        impl #impl_generics ::std::error::Error for #name #type_generics #error_bounds {
            #source_fn
        }

        #from_impls",
        display_impl,
        impl_generics,
        name,
        type_generics,
        error_bounds,
        source_fn,
        from_impls,
    )
}

/// The attributes named `name`.
fn attrs_named<'a, 'b>(
    attrs: &'b [Attribute<'a>],
    name: &'b str,
) -> impl Iterator<Item = &'b Attribute<'a>> {
    attrs.iter().filter(move |attr| attr.path_is(name))
}

/// The binding a field gets in patterns: its name, or `_<index>` for a tuple field.
fn binding(field: &Field<'_>, index: usize) -> Ident {
    field
        .ident
        .cloned()
        .unwrap_or_else(|| Ident::new(format!("_{index}"), Span::call_site()))
}

/// How a pattern or constructor names a field: its name, or its index.
fn member(field: &Field<'_>, index: usize) -> TokenStream {
    field.ident.map_or_else(
        || TokenStream::from(TokenTree::Literal(Literal::suffixed(index, ""))),
        |ident| TokenStream::from(TokenTree::Ident(ident.clone())),
    )
}

impl<'a> Shape<'a> {
    fn parse(
        path: TokenStream,
        attrs: &'a [Attribute<'a>],
        fields: &'a Fields<'a>,
        tokens: &'a [TokenTree],
        displayed: bool,
    ) -> Result<Self> {
        let mut messages = attrs_named(attrs, "error");
        let attr = messages.next();
        if let Some(extra) = messages.next() {
            return Err(Error::spanned(
                extra.tokens,
                "only one #[error(...)] attribute is allowed",
            ));
        }
        let message = match attr {
            Some(attr) => Self::message(attr, fields)?,
            None if displayed => {
                return Err(Error::spanned(
                    tokens,
                    "missing #[error(\"...\")] display attribute",
                ));
            }
            None => Message::Handwritten,
        };

        let marked = |name: &str| {
            fields
                .iter()
                .position(|field| attrs_named(&field.attrs, name).next().is_some())
        };
        let from = marked("from");
        let source = marked("source").or(from).or_else(|| {
            fields
                .iter()
                .position(|field| field.ident.is_some_and(|ident| ident.name == "source"))
        });
        if let Some(from) = from
            && fields.len() != 1
        {
            return Err(Error::spanned(
                fields.iter().nth(from).map_or(tokens, |field| field.tokens),
                "#[from] needs a variant with exactly one field",
            ));
        }
        if matches!(message, Message::Transparent) && fields.len() != 1 {
            return Err(Error::spanned(
                attr.map_or(tokens, |attr| attr.tokens),
                "#[error(transparent)] needs exactly one field",
            ));
        }
        Ok(Self {
            path,
            fields,
            message,
            source,
            from,
        })
    }

    fn message(attr: &Attribute<'a>, fields: &Fields<'_>) -> Result<Message> {
        let invalid = || {
            Error::spanned(
                attr.tokens,
                "expected #[error(\"...\")] or #[error(transparent)]",
            )
        };
        let Meta::List(list) = attr.meta() else {
            return Err(invalid());
        };
        match list.stream.trees() {
            [TokenTree::Ident(ident)] if ident.name == "transparent" => Ok(Message::Transparent),
            [TokenTree::Literal(format), args @ ..] => {
                let value = format.str_value().ok_or_else(invalid)?;
                let format = match fields {
                    // `{0}` names the first tuple field, bound as `_0`.
                    Fields::Unnamed(_) => positional_to_bindings(&value).map_or_else(
                        || format.clone(),
                        |rewritten| {
                            let mut literal = Literal::string(&rewritten);
                            literal.span = format.span;
                            literal
                        },
                    ),
                    _ => format.clone(),
                };
                if !args.is_empty() && !args[0].is_punct(',') {
                    return Err(invalid());
                }
                Ok(Message::Format {
                    format,
                    args: TokenStream::from(field_shorthands(args)),
                })
            }
            _ => Err(invalid()),
        }
    }

    /// The pattern binding every field: `Self::V { a, b }`, `Self::V(_0, _1)`, `Self::V`.
    fn pattern(&self) -> TokenStream {
        let path = &self.path;
        let bindings = separated(
            self.fields
                .iter()
                .enumerate()
                .map(|(index, field)| binding(field, index)),
            ',',
        );
        match self.fields {
            Fields::Named(_) => tokens!("#path { #bindings }", path, bindings),
            Fields::Unnamed(_) => tokens!("#path(#bindings)", path, bindings),
            Fields::Unit => path.clone(),
        }
    }

    /// The pattern binding field `index` alone: `Self::V { name, .. }`, `Self::V { 0: _0, .. }`.
    fn field_pattern(&self, index: usize) -> (TokenStream, Ident) {
        let field = self.fields.iter().nth(index).expect("field index");
        let (path, binding) = (&self.path, binding(field, index));
        let pattern = if field.ident.is_some() {
            tokens!("#path { #binding, .. }", path, binding)
        } else {
            let member = member(field, index);
            tokens!("#path { #member: #binding, .. }", path, member, binding)
        };
        (pattern, binding)
    }

    fn display_arm(&self) -> TokenStream {
        match &self.message {
            Message::Handwritten => TokenStream::new(),
            Message::Transparent => {
                let (pattern, binding) = self.field_pattern(0);
                tokens!(
                    "#pattern => ::core::fmt::Display::fmt(#binding, __formatter),",
                    pattern,
                    binding
                )
            }
            Message::Format { format, args } => {
                let pattern = self.pattern();
                tokens!(
                    "#pattern => ::core::write!(__formatter, #format #args),",
                    pattern,
                    format,
                    args
                )
            }
        }
    }

    fn source_arm(&self) -> Option<TokenStream> {
        if matches!(self.message, Message::Transparent) {
            let (pattern, binding) = self.field_pattern(0);
            return Some(tokens!(
                "#pattern => ::std::error::Error::source(#binding),",
                pattern,
                binding
            ));
        }
        let (pattern, binding) = self.field_pattern(self.source?);
        Some(tokens!(
            "#pattern => ::core::option::Option::Some(#binding),",
            pattern,
            binding
        ))
    }

    fn conversion(&self, name: &Ident, generics: &Generics<'_>) -> Option<TokenStream> {
        let index = self.from?;
        let field = self.fields.iter().nth(index)?;
        let (path, member, ty) = (&self.path, member(field, index), field.ty);
        let (impl_generics, type_generics, where_clause) =
            (&generics.params, &generics.args, generics.where_clause);
        Some(tokens!(
            "impl #impl_generics ::core::convert::From<#ty> for #name #type_generics #where_clause {
                #[allow(deprecated)]
                fn from(source: #ty) -> Self {
                    #path { #member: source }
                }
            }",
            impl_generics,
            ty,
            name,
            type_generics,
            where_clause,
            path,
            member,
        ))
    }
}

/// `args` with each `.field` (or `.0`) that starts an expression replaced by the field's
/// binding (`field`, `_0`), as in `#[error("{n}", n = .count)]`.
fn field_shorthands(args: &[TokenTree]) -> Vec<TokenTree> {
    let mut out: Vec<TokenTree> = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        let starts_expression = out
            .last()
            .is_none_or(|previous| previous.is_punct(',') || previous.is_punct('='));
        if args[index].is_punct('.') && starts_expression {
            match args.get(index + 1) {
                Some(TokenTree::Ident(field)) => {
                    out.push(TokenTree::Ident(field.clone()));
                    index += 2;
                    continue;
                }
                Some(TokenTree::Literal(position)) if position.int_value::<usize>().is_some() => {
                    out.push(TokenTree::Ident(Ident::new(
                        format!("_{}", position.repr),
                        position.span,
                    )));
                    index += 2;
                    continue;
                }
                _ => {}
            }
        }
        out.push(match &args[index] {
            TokenTree::Group(group) => {
                let mut group = group.clone();
                group.stream = TokenStream::from(field_shorthands(group.stream.trees()));
                TokenTree::Group(group)
            }
            tree => tree.clone(),
        });
        index += 1;
    }
    out
}

/// `format` with each `{N...}` naming a tuple field rewritten to `{_N...}` (its binding), or
/// `None` when it names none. `{{` and `}}` are escapes.
fn positional_to_bindings(format: &str) -> Option<String> {
    let mut out = String::with_capacity(format.len() + 4);
    let mut changed = false;
    let mut chars = format.chars().peekable();
    while let Some(ch) = chars.next() {
        out.push(ch);
        match ch {
            '{' if chars.peek() == Some(&'{') => out.push(chars.next().unwrap_or('{')),
            '}' if chars.peek() == Some(&'}') => out.push(chars.next().unwrap_or('}')),
            '{' if chars.peek().is_some_and(char::is_ascii_digit) => {
                out.push('_');
                changed = true;
            }
            _ => {}
        }
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::positional_to_bindings;

    #[test]
    // The texts are format strings for the derive, not for a formatting macro here.
    #[allow(clippy::literal_string_with_formatting_args)]
    fn names_tuple_fields_by_their_bindings() {
        assert_eq!(
            positional_to_bindings("{0} and {1:?}").as_deref(),
            Some("{_0} and {_1:?}")
        );
        assert_eq!(positional_to_bindings("{{0}} {name} {}"), None);
        assert_eq!(
            positional_to_bindings("{{{0}}}").as_deref(),
            Some("{{{_0}}}")
        );
    }
}
