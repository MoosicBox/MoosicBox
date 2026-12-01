//! Token trees, parsing helpers and code templates for procedural macros, on `proc_macro`
//! alone.
//!
//! A macro converts its input once into owned [`TokenStream`]s, reads it with a [`Cursor`] and
//! the item parsers in [`item`] (attributes, visibilities, derive inputs, functions, modules),
//! emits code from source [`tokens!`] templates, and converts the result back. Everything but
//! the conversion runs outside the compiler too, so expansions are tested with plain
//! `cargo test` against expected-expansion fixtures ([`testing`]).
//!
//! ```ignore
//! #[proc_macro_derive(Named)]
//! pub fn derive_named(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
//!     let input = switchy_macro_toolkit::TokenStream::from(input);
//!     expand(&input).unwrap_or_else(|error| error.to_compile_error()).into()
//! }
//!
//! fn expand(input: &TokenStream) -> Result<TokenStream> {
//!     let input = DeriveInput::parse(input.trees())?;
//!     let name = input.ident;
//!     let text = name.name.as_str();
//!     Ok(tokens!("impl #name { pub const NAME: &str = #text; }", name, text))
//! }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

extern crate proc_macro;

mod error;
pub mod item;
pub mod lex;
mod literal;
mod native;
mod parse;
mod template;
pub mod testing;
mod tokens;

pub use error::{Error, Result};
pub use lex::{LexError, lex, lex_file};
pub use parse::{AngleDepth, Cursor, is_keyword, path_string, split_commas, split_top_level};
pub use template::{ToTokens, render, render_spanned, separated};
pub use tokens::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};
