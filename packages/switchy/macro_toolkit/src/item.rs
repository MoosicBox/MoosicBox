//! The item shapes our macros accept: attributes, visibilities, derive inputs (structs and
//! enums with their fields and variants), functions and module declarations.
//!
//! Every part borrows its trees from the input, so a part can be emitted again unchanged (with
//! its spans) and an error can cover exactly the part it is about.

use crate::error::{Error, Result};
use crate::parse::{AngleDepth, Cursor, split_commas};
use crate::tokens::{Delimiter, Group, Ident, TokenStream, TokenTree};

/// `#[...]` or `#![...]`.
#[derive(Clone, Copy, Debug)]
pub struct Attribute<'a> {
    /// The whole attribute: `#`, `!` if inner, and the bracketed body.
    pub tokens: &'a [TokenTree],
    pub inner: bool,
    pub body: &'a Group,
}

/// What follows an attribute's path.
#[derive(Clone, Copy, Debug)]
pub enum Meta<'a> {
    /// `#[path]`
    Path,
    /// `#[path(...)]` (or with brackets or braces)
    List(&'a Group),
    /// `#[path = value]`: the value's trees.
    NameValue(&'a [TokenTree]),
}

/// One entry of a meta list: `path`, `path = value` or `path(...)`.
#[derive(Clone, Copy, Debug)]
pub struct NestedMeta<'a> {
    pub path: &'a [TokenTree],
    pub meta: Meta<'a>,
    /// The whole entry.
    pub tokens: &'a [TokenTree],
}

/// The length of the path at the start of `trees`: `[::] ident (:: ident)*`.
fn path_len(trees: &[TokenTree]) -> usize {
    let mut cursor = Cursor::new(trees);
    cursor.eat_op("::");
    while cursor
        .peek()
        .is_some_and(|tree| matches!(tree, TokenTree::Ident(_)))
    {
        cursor.skip(1);
        if !cursor.eat_op("::") {
            break;
        }
    }
    cursor.since(&Cursor::new(trees)).len()
}

/// The identifiers of a path's trees.
fn path_idents(path: &[TokenTree]) -> impl Iterator<Item = &Ident> {
    path.iter().filter_map(TokenTree::as_ident)
}

/// Whether `path` is exactly the one identifier `name` (no leading `::`).
#[must_use]
pub fn path_is(path: &[TokenTree], name: &str) -> bool {
    matches!(path, [TokenTree::Ident(ident)] if ident.name == name)
}

/// Whether the last identifier of `path` is `name`.
#[must_use]
pub fn path_ends_with(path: &[TokenTree], name: &str) -> bool {
    path_idents(path)
        .last()
        .is_some_and(|ident| ident.name == name)
}

impl<'a> NestedMeta<'a> {
    fn parse(tokens: &'a [TokenTree]) -> Option<Self> {
        let len = path_len(tokens);
        if len == 0 {
            return None;
        }
        let (path, rest) = tokens.split_at(len);
        let meta = match rest {
            [] => Meta::Path,
            [TokenTree::Group(group)] if group.delimiter != Delimiter::None => Meta::List(group),
            [TokenTree::Punct(eq), value @ ..] if eq.ch == '=' && !value.is_empty() => {
                Meta::NameValue(value)
            }
            _ => return None,
        };
        Some(Self { path, meta, tokens })
    }

    /// Whether the entry's path is the one identifier `name`.
    #[must_use]
    pub fn is(&self, name: &str) -> bool {
        path_is(self.path, name)
    }

    /// The value of `name = "value"`.
    #[must_use]
    pub fn str_value(&self) -> Option<String> {
        match self.meta {
            Meta::NameValue([TokenTree::Literal(literal)]) => literal.str_value(),
            _ => None,
        }
    }
}

/// The comma-separated entries of a meta list's contents; `None` if one is not `path`,
/// `path = value` or `path(...)`.
#[must_use]
pub fn nested_meta(stream: &TokenStream) -> Option<Vec<NestedMeta<'_>>> {
    split_commas(stream.trees())
        .into_iter()
        .map(NestedMeta::parse)
        .collect()
}

impl<'a> Attribute<'a> {
    /// The path's trees.
    #[must_use]
    pub fn path(&self) -> &'a [TokenTree] {
        let trees = self.body.stream.trees();
        &trees[..path_len(trees)]
    }

    /// Whether the path is exactly the one identifier `name`.
    #[must_use]
    pub fn path_is(&self, name: &str) -> bool {
        path_is(self.path(), name)
    }

    /// Whether the path's last identifier is `name`.
    #[must_use]
    pub fn path_ends_with(&self, name: &str) -> bool {
        path_ends_with(self.path(), name)
    }

    /// What follows the path.
    #[must_use]
    pub fn meta(&self) -> Meta<'a> {
        let trees = self.body.stream.trees();
        let rest = &trees[path_len(trees)..];
        match rest {
            [TokenTree::Group(group)] => Meta::List(group),
            [TokenTree::Punct(eq), value @ ..] if eq.ch == '=' => Meta::NameValue(value),
            _ => Meta::Path,
        }
    }

    /// The entries of `#[path(a, b = "c", d(...))]`; `None` if it is not a list of entries.
    #[must_use]
    pub fn nested(&self) -> Option<Vec<NestedMeta<'a>>> {
        match self.meta() {
            Meta::List(group) => nested_meta(&group.stream),
            _ => None,
        }
    }

    /// The value of `#[path = "value"]`.
    #[must_use]
    pub fn str_value(&self) -> Option<String> {
        match self.meta() {
            Meta::NameValue([TokenTree::Literal(literal)]) => literal.str_value(),
            _ => None,
        }
    }
}

/// Read the outer attributes (`#[...]`) at the cursor.
pub fn outer_attributes<'a>(cursor: &mut Cursor<'a>) -> Vec<Attribute<'a>> {
    attributes(cursor, false)
}

/// Read the inner attributes (`#![...]`) at the cursor.
pub fn inner_attributes<'a>(cursor: &mut Cursor<'a>) -> Vec<Attribute<'a>> {
    attributes(cursor, true)
}

fn attributes<'a>(cursor: &mut Cursor<'a>, inner: bool) -> Vec<Attribute<'a>> {
    let mut attrs = Vec::new();
    loop {
        let start = *cursor;
        let mut ahead = *cursor;
        if !ahead.peek().is_some_and(|tree| tree.is_punct('#')) {
            break;
        }
        ahead.skip(1);
        if inner != ahead.peek().is_some_and(|tree| tree.is_punct('!')) {
            break;
        }
        if inner {
            ahead.skip(1);
        }
        let Some(body) = ahead
            .peek()
            .and_then(|tree| tree.as_group(Delimiter::Bracket))
        else {
            break;
        };
        ahead.skip(1);
        *cursor = ahead;
        attrs.push(Attribute {
            tokens: cursor.since(&start),
            inner,
            body,
        });
    }
    attrs
}

/// The attributes' trees, in order.
#[must_use]
pub fn attribute_tokens<'a>(attrs: impl IntoIterator<Item = &'a Attribute<'a>>) -> TokenStream {
    attrs
        .into_iter()
        .flat_map(|attr| attr.tokens.iter().cloned())
        .collect()
}

/// An item's visibility.
#[derive(Clone, Copy, Debug)]
pub enum Visibility<'a> {
    /// None written.
    Inherited,
    /// `pub`
    Public(&'a [TokenTree]),
    /// `pub(crate)`, `pub(super)`, `pub(in path)`, `pub(self)`
    Restricted(&'a [TokenTree]),
}

impl<'a> Visibility<'a> {
    /// Read a visibility at the cursor.
    pub fn parse(cursor: &mut Cursor<'a>) -> Self {
        let start = *cursor;
        if cursor.eat_keyword("pub").is_none() {
            return Self::Inherited;
        }
        let restricted = cursor
            .peek()
            .and_then(|tree| tree.as_group(Delimiter::Parenthesis))
            .is_some_and(|group| {
                matches!(group.stream.trees().first(), Some(TokenTree::Ident(first)) if
                    matches!(first.name.as_str(), "crate" | "self" | "super")
                        && group.stream.trees().len() == 1
                        || first.name == "in")
            });
        if restricted {
            cursor.skip(1);
            Self::Restricted(cursor.since(&start))
        } else {
            Self::Public(cursor.since(&start))
        }
    }

    /// The visibility's trees.
    #[must_use]
    pub const fn tokens(&self) -> &'a [TokenTree] {
        match self {
            Self::Inherited => &[],
            Self::Public(tokens) | Self::Restricted(tokens) => tokens,
        }
    }
}

/// Read trees up to (not including) the next top-level `,` outside `<...>`: a type, or an
/// expression without generics.
fn until_comma<'a>(cursor: &mut Cursor<'a>) -> &'a [TokenTree] {
    let rest = cursor.rest();
    let mut depth = AngleDepth::default();
    let mut len = rest.len();
    for index in 0..rest.len() {
        if depth.is_top() && rest[index].is_punct(',') {
            len = index;
            break;
        }
        depth.step(rest, index);
    }
    cursor.skip(len);
    &rest[..len]
}

/// Read balanced `<...>` generics at the cursor (empty if there are none).
fn generics<'a>(cursor: &mut Cursor<'a>) -> &'a [TokenTree] {
    let start = *cursor;
    if !cursor.peek().is_some_and(|tree| tree.is_punct('<')) {
        return &[];
    }
    let rest = cursor.rest();
    let mut depth = AngleDepth::default();
    for index in 0..rest.len() {
        depth.step(rest, index);
        if depth.is_top() {
            cursor.skip(index + 1);
            break;
        }
    }
    cursor.since(&start)
}

/// Read a `where` clause up to the next brace group or `;` (empty if there is none).
fn where_clause<'a>(cursor: &mut Cursor<'a>) -> &'a [TokenTree] {
    if !cursor.peek_keyword("where") {
        return &[];
    }
    let mut depth = AngleDepth::default();
    let rest = cursor.rest();
    let mut len = rest.len();
    for index in 0..rest.len() {
        if depth.is_top()
            && (rest[index].as_group(Delimiter::Brace).is_some() || rest[index].is_punct(';'))
        {
            len = index;
            break;
        }
        depth.step(rest, index);
    }
    cursor.skip(len);
    &rest[..len]
}

/// A struct field or variant field.
#[derive(Clone, Debug)]
pub struct Field<'a> {
    pub attrs: Vec<Attribute<'a>>,
    pub vis: Visibility<'a>,
    /// `None` for a tuple field.
    pub ident: Option<&'a Ident>,
    pub ty: &'a [TokenTree],
    /// The whole field.
    pub tokens: &'a [TokenTree],
}

/// A struct's or variant's fields.
#[derive(Clone, Debug)]
pub enum Fields<'a> {
    Named(Vec<Field<'a>>),
    Unnamed(Vec<Field<'a>>),
    Unit,
}

impl<'a> Fields<'a> {
    fn parse(cursor: &mut Cursor<'a>) -> Result<Self> {
        if let Some(group) = cursor
            .peek()
            .and_then(|tree| tree.as_group(Delimiter::Brace))
        {
            cursor.skip(1);
            return Ok(Self::Named(fields(group, true)?));
        }
        if let Some(group) = cursor
            .peek()
            .and_then(|tree| tree.as_group(Delimiter::Parenthesis))
        {
            cursor.skip(1);
            return Ok(Self::Unnamed(fields(group, false)?));
        }
        Ok(Self::Unit)
    }

    /// The fields, in order (none for a unit).
    pub fn iter(&self) -> std::slice::Iter<'_, Field<'a>> {
        match self {
            Self::Named(fields) | Self::Unnamed(fields) => fields.iter(),
            Self::Unit => [].iter(),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.iter().len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<'b, 'a> IntoIterator for &'b Fields<'a> {
    type Item = &'b Field<'a>;
    type IntoIter = std::slice::Iter<'b, Field<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

fn fields(group: &Group, named: bool) -> Result<Vec<Field<'_>>> {
    let mut cursor = Cursor::group(group);
    let mut out = Vec::new();
    while !cursor.is_empty() {
        let start = cursor;
        let attrs = outer_attributes(&mut cursor);
        let vis = Visibility::parse(&mut cursor);
        let ident = if named {
            let ident = cursor.expect_any_ident()?;
            cursor.expect_op(":")?;
            Some(ident)
        } else {
            None
        };
        let ty = until_comma(&mut cursor);
        if ty.is_empty() {
            return Err(cursor.expected("type"));
        }
        out.push(Field {
            attrs,
            vis,
            ident,
            ty,
            tokens: cursor.since(&start),
        });
        if !cursor.is_empty() {
            cursor.expect_op(",")?;
        }
    }
    Ok(out)
}

/// An enum variant.
#[derive(Clone, Debug)]
pub struct Variant<'a> {
    pub attrs: Vec<Attribute<'a>>,
    pub ident: &'a Ident,
    pub fields: Fields<'a>,
    /// `= expr` trees after the fields, if any.
    pub discriminant: Option<&'a [TokenTree]>,
    /// The whole variant.
    pub tokens: &'a [TokenTree],
}

/// What a derive input holds.
#[derive(Clone, Debug)]
pub enum Data<'a> {
    Struct(Fields<'a>),
    Enum(Vec<Variant<'a>>),
    Union(Fields<'a>),
}

/// A `struct`, `enum` or `union`, as a derive macro receives it.
#[derive(Clone, Debug)]
pub struct DeriveInput<'a> {
    pub attrs: Vec<Attribute<'a>>,
    pub vis: Visibility<'a>,
    pub ident: &'a Ident,
    /// `<...>` (empty without generics).
    pub generics: &'a [TokenTree],
    pub where_clause: &'a [TokenTree],
    pub data: Data<'a>,
    /// The whole input.
    pub tokens: &'a [TokenTree],
}

impl<'a> DeriveInput<'a> {
    /// Read a derive input.
    ///
    /// # Errors
    ///
    /// * If the trees are not one `struct`, `enum` or `union`
    pub fn parse(trees: &'a [TokenTree]) -> Result<Self> {
        let mut cursor = Cursor::new(trees);
        let attrs = outer_attributes(&mut cursor);
        let vis = Visibility::parse(&mut cursor);
        let keyword = cursor
            .peek()
            .and_then(TokenTree::as_ident)
            .filter(|ident| matches!(ident.name.as_str(), "struct" | "enum" | "union"))
            .ok_or_else(|| cursor.expected("`struct`, `enum` or `union`"))?;
        cursor.skip(1);
        let ident = cursor.expect_ident()?;
        let generics = generics(&mut cursor);
        let mut where_clause = where_clause(&mut cursor);
        let data = match keyword.name.as_str() {
            "enum" => Data::Enum(variants(cursor.expect_group(Delimiter::Brace)?)?),
            kind => {
                let fields = Fields::parse(&mut cursor)?;
                if matches!(fields, Fields::Unnamed(_)) {
                    where_clause = self::where_clause(&mut cursor);
                }
                if !matches!(fields, Fields::Named(_)) {
                    cursor.expect_op(";")?;
                }
                if kind == "union" {
                    Data::Union(fields)
                } else {
                    Data::Struct(fields)
                }
            }
        };
        cursor.expect_end()?;
        Ok(Self {
            attrs,
            vis,
            ident,
            generics,
            where_clause,
            data,
            tokens: trees,
        })
    }
}

fn variants(group: &Group) -> Result<Vec<Variant<'_>>> {
    let mut cursor = Cursor::group(group);
    let mut out = Vec::new();
    while !cursor.is_empty() {
        let start = cursor;
        let attrs = outer_attributes(&mut cursor);
        // A variant may carry a visibility in a macro's input (rejected later by rustc).
        Visibility::parse(&mut cursor);
        let ident = cursor.expect_ident()?;
        let fields = Fields::parse(&mut cursor)?;
        let discriminant = if cursor.eat_op("=") {
            Some(until_comma(&mut cursor))
        } else {
            None
        };
        out.push(Variant {
            attrs,
            ident,
            fields,
            discriminant,
            tokens: cursor.since(&start),
        });
        if !cursor.is_empty() {
            cursor.expect_op(",")?;
        }
    }
    Ok(out)
}

/// A function's signature.
#[derive(Clone, Debug)]
pub struct Signature<'a> {
    /// `const`, `async`, `unsafe`, `extern "abi"`: everything before `fn`.
    pub qualifiers: &'a [TokenTree],
    pub asyncness: Option<&'a Ident>,
    pub ident: &'a Ident,
    pub generics: &'a [TokenTree],
    /// The parameter list.
    pub inputs: &'a Group,
    /// `-> Type` (empty for `()`).
    pub output: &'a [TokenTree],
    pub where_clause: &'a [TokenTree],
}

/// A function item.
#[derive(Clone, Debug)]
pub struct ItemFn<'a> {
    pub attrs: Vec<Attribute<'a>>,
    pub vis: Visibility<'a>,
    pub sig: Signature<'a>,
    pub block: &'a Group,
}

impl<'a> ItemFn<'a> {
    /// Read a function item.
    ///
    /// # Errors
    ///
    /// * If the trees are not one function with a body
    pub fn parse(trees: &'a [TokenTree]) -> Result<Self> {
        let mut cursor = Cursor::new(trees);
        let item = Self::parse_at(&mut cursor)?;
        cursor.expect_end()?;
        Ok(item)
    }

    /// Read a function item at the cursor.
    ///
    /// # Errors
    ///
    /// * If no function with a body is next
    pub fn parse_at(cursor: &mut Cursor<'a>) -> Result<Self> {
        let attrs = outer_attributes(cursor);
        let vis = Visibility::parse(cursor);
        let qualifiers_start = *cursor;
        let mut asyncness = None;
        loop {
            if let Some(ident) = cursor.eat_keyword("async") {
                asyncness = Some(ident);
            } else if cursor.eat_keyword("extern").is_some() {
                if cursor.peek().and_then(TokenTree::as_literal).is_some() {
                    cursor.skip(1);
                }
            } else if ["const", "unsafe", "safe"]
                .iter()
                .all(|qualifier| cursor.eat_keyword(qualifier).is_none())
            {
                break;
            }
        }
        let qualifiers = cursor.since(&qualifiers_start);
        cursor.expect_keyword("fn")?;
        let ident = cursor.expect_ident()?;
        let generics = generics(cursor);
        let inputs = cursor.expect_group(Delimiter::Parenthesis)?;
        let output_start = *cursor;
        if cursor.eat_op("->") {
            let rest = cursor.rest();
            let mut depth = AngleDepth::default();
            let mut len = rest.len();
            for index in 0..rest.len() {
                if depth.is_top()
                    && (rest[index].as_group(Delimiter::Brace).is_some()
                        || rest[index].is_ident("where"))
                {
                    len = index;
                    break;
                }
                depth.step(rest, index);
            }
            cursor.skip(len);
        }
        let output = cursor.since(&output_start);
        let where_clause = where_clause(cursor);
        let block = cursor.expect_group(Delimiter::Brace)?;
        Ok(Self {
            attrs,
            vis,
            sig: Signature {
                qualifiers,
                asyncness,
                ident,
                generics,
                inputs,
                output,
                where_clause,
            },
            block,
        })
    }
}

/// A module declaration or inline module: `mod name;` or `mod name { ... }`.
#[derive(Clone, Debug)]
pub struct ItemMod<'a> {
    pub attrs: Vec<Attribute<'a>>,
    pub vis: Visibility<'a>,
    /// `unsafe`, if written.
    pub unsafety: Option<&'a Ident>,
    pub ident: &'a Ident,
    /// The braces of an inline module; `None` for a declaration.
    pub content: Option<&'a Group>,
}

impl<'a> ItemMod<'a> {
    /// Read a module item.
    ///
    /// # Errors
    ///
    /// * If the trees are not one module item
    pub fn parse(trees: &'a [TokenTree]) -> Result<Self> {
        let mut cursor = Cursor::new(trees);
        let attrs = outer_attributes(&mut cursor);
        let vis = Visibility::parse(&mut cursor);
        let unsafety = cursor.eat_keyword("unsafe");
        cursor.expect_keyword("mod")?;
        let ident = cursor.expect_ident()?;
        let content = if cursor.eat_op(";") {
            None
        } else {
            Some(cursor.expect_group(Delimiter::Brace)?)
        };
        cursor.expect_end()?;
        Ok(Self {
            attrs,
            vis,
            unsafety,
            ident,
            content,
        })
    }
}

/// A type's generics as an `impl` needs them: the parameters without defaults
/// (`<T: Bound, const N: usize>`) and the arguments naming them (`<T, N>`); both empty for a
/// type without generics.
#[must_use]
pub fn impl_generics(generics: &[TokenTree]) -> (TokenStream, TokenStream) {
    let [_, params @ .., _] = generics else {
        return (TokenStream::new(), TokenStream::new());
    };
    let mut impl_params = Vec::new();
    let mut names = Vec::new();
    for param in split_commas(params) {
        // A default (`T = u8`) is not part of an impl's parameters.
        let without_default = crate::split_top_level(param, |trees, index| {
            trees[index].is_punct('=')
                && !trees
                    .get(index + 1)
                    .is_some_and(|next| next.is_punct('=') || next.is_punct('>'))
        })
        .into_iter()
        .next()
        .unwrap_or(param);
        impl_params.push(TokenStream::from(without_default));
        let name = match param {
            // A lifetime: its `'` and name.
            [TokenTree::Punct(quote), _, ..] if quote.ch == '\'' => &param[..2],
            [TokenTree::Ident(keyword), _, ..] if keyword.name == "const" => &param[1..2],
            [_, ..] => &param[..1],
            [] => continue,
        };
        names.push(TokenStream::from(name));
    }
    let wrap = |parts: Vec<TokenStream>| {
        let inner = crate::separated(parts, ',');
        crate::tokens!("<#inner>", inner)
    };
    (wrap(impl_params), wrap(names))
}

/// A path type's last segment: its name and generic arguments, split at top-level commas.
#[derive(Clone, Debug)]
pub struct PathSegment<'a> {
    pub ident: &'a Ident,
    /// Each argument's trees (empty without `<...>`).
    pub args: Vec<&'a [TokenTree]>,
}

impl<'a> PathSegment<'a> {
    /// The arguments that are types (not lifetimes, constants or associated items).
    pub fn type_args(&self) -> impl Iterator<Item = &'a [TokenTree]> + '_ {
        self.args.iter().copied().filter(|arg| match arg {
            [TokenTree::Punct(quote), ..] if quote.ch == '\'' => false,
            [TokenTree::Literal(_)] => false,
            [TokenTree::Group(group)] if group.delimiter == Delimiter::Brace => false,
            [TokenTree::Ident(_), TokenTree::Punct(eq), ..] if eq.ch == '=' || eq.ch == ':' => {
                false
            }
            _ => true,
        })
    }
}

/// The last segment of a path type (`a::b::Name<Args>`); `None` if `ty` is not a plain path
/// type (references, tuples, slices, qualified paths, invisible groups).
#[must_use]
pub fn type_path_last_segment(ty: &[TokenTree]) -> Option<PathSegment<'_>> {
    let mut cursor = Cursor::new(ty);
    cursor.eat_op("::");
    let mut last;
    loop {
        let ident = cursor.peek().and_then(TokenTree::as_ident)?;
        cursor.skip(1);
        let mut turbofish = cursor;
        if turbofish.eat_op("::") && turbofish.peek().is_some_and(|tree| tree.is_punct('<')) {
            cursor = turbofish;
        }
        let args = generics(&mut cursor);
        last = Some((ident, args));
        if !cursor.eat_op("::") {
            break;
        }
    }
    if !cursor.is_empty() {
        return None;
    }
    let (ident, args) = last?;
    let args = match args {
        [] => Vec::new(),
        [_, inner @ .., _] => split_commas(inner),
        _ => return None,
    };
    Some(PathSegment { ident, args })
}

/// The identifier a type is, if it is exactly one (`Name`, not `a::Name` or `Name<T>`).
#[must_use]
pub const fn type_ident(ty: &[TokenTree]) -> Option<&Ident> {
    match ty {
        [TokenTree::Ident(ident)] => Some(ident),
        _ => None,
    }
}

/// An error covering `tokens`, for a part of an item.
#[must_use]
pub fn error_at(tokens: &[TokenTree], message: impl std::fmt::Display) -> Error {
    Error::spanned(tokens, message)
}
