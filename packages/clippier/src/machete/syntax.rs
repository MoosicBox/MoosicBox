//! Syntax-backed lexical resolution. Cross-file imports remain explicit index edges.
use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::Span;
use syn::{
    ext::IdentExt,
    spanned::Spanned,
    visit::{self, Visit},
};

use super::super::EvidenceKind;
use super::Observation;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Namespace {
    Type,
    Value,
    Macro,
    Lifetime,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingKind {
    Item,
    Generic,
    Local,
    Import,
    Macro,
}
#[derive(Debug, Clone)]
pub struct Binding {
    pub name: String,
    pub namespace: Namespace,
    pub kind: BindingKind,
    pub import: Option<usize>,
}
#[derive(Debug, Clone, Default)]
pub struct Scope {
    pub parent: Option<usize>,
    pub module: Vec<String>,
    /// Named items cannot capture outer locals or generic parameters.
    pub item_boundary: bool,
    pub bindings: BTreeMap<(String, Namespace), Vec<Binding>>,
}
#[derive(Debug, Clone)]
pub struct Import {
    pub scope: usize,
    pub path: Vec<String>,
    pub alias: Option<String>,
    pub absolute: bool,
    pub glob: bool,
    pub public: bool,
    pub line: usize,
    pub column: usize,
    pub conditions: Vec<String>,
}
impl Import {
    /// The legacy diagnostic for a named import's unresolved export namespace.
    #[must_use]
    pub fn namespace_gap_reason(&self) -> String {
        format!(
            "import target namespace requires module graph resolution: {} ({}{} at {}:{})",
            self.path.join("::"),
            if self.public { "reexport " } else { "" },
            self.alias.as_deref().unwrap_or("*"),
            self.line,
            self.column,
        )
    }
}

/// A semantic import gap, relative to one syntax index. The consuming source
/// instance supplies the file/module identity and inherited configuration; the
/// import and reference supply their own guards. No external namespace is
/// inferred from the fact that a reference parsed successfully.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ImportGap {
    pub import: usize,
    /// None requests complete glob export coverage, not a named namespace.
    pub namespace: Option<Namespace>,
    /// Reference line and one-based column, absent for a glob declaration.
    pub reference: Option<(usize, usize)>,
    /// Reference guards (or glob declaration guards), excluding inherited
    /// source-instance conditions. These may be narrower than the import's cfg.
    pub conditions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Local,
    Import(usize),
    External,
    Qualified,
}
#[derive(Debug, Clone)]
pub struct Reference {
    pub conditions: Vec<String>,
    pub scope: usize,
    pub path: Vec<String>,
    pub namespace: Namespace,
    pub absolute: bool,
    pub line: usize,
    pub column: usize,
    pub resolution: Resolution,
}
#[derive(Debug, Clone, Default)]
pub struct SyntaxIndex {
    pub scopes: Vec<Scope>,
    pub imports: Vec<Import>,
    pub import_gaps: Vec<ImportGap>,
    pub references: Vec<Reference>,
    pub macro_coverage: Vec<MacroCoverage>,
}

#[derive(Debug, Clone)]
pub struct MacroCoverage {
    pub scope: usize,
    pub line: usize,
    pub column: usize,
    pub name: String,
    pub resolved: bool,
    pub reason: String,
}

#[derive(Clone)]
struct MacroArm {
    matcher: proc_macro2::TokenStream,
    body: proc_macro2::TokenStream,
    definition_locals: BTreeSet<String>,
}

// proc_macro2 columns count Unicode scalar values, not UTF-8 bytes. Build this
// conversion once, rather than rescanning every source prefix for every token.
struct Locations {
    lines: Vec<Vec<usize>>,
}
impl Locations {
    fn new(text: &str) -> Self {
        let mut lines = vec![vec![0]];
        for (offset, ch) in text.char_indices() {
            if ch == '\n' {
                lines.push(vec![offset + 1]);
            } else {
                lines.last_mut().unwrap().push(offset + ch.len_utf8());
            }
        }
        Self { lines }
    }
    fn offset(&self, span: Span) -> usize {
        let start = span.start();
        self.lines
            .get(start.line.saturating_sub(1))
            .and_then(|line| line.get(start.column))
            .copied()
            .unwrap_or(0)
    }
}

pub(super) fn analyze(
    text: &str,
    positions: &[usize],
    conditions: &[Vec<String>],
) -> Result<(Vec<Observation>, BTreeSet<String>, SyntaxIndex), syn::Error> {
    let file = syn::parse_file(text)?;
    Ok(analyze_parsed(text, &file, positions, conditions))
}

pub(super) fn analyze_parsed(
    text: &str,
    file: &syn::File,
    positions: &[usize],
    conditions: &[Vec<String>],
) -> (Vec<Observation>, BTreeSet<String>, SyntaxIndex) {
    analyze_parsed_with_limits(
        text,
        file,
        positions,
        conditions,
        &super::super::MacroExpansionLimits::default(),
    )
}

pub(super) fn analyze_parsed_with_limits(
    text: &str,
    file: &syn::File,
    positions: &[usize],
    conditions: &[Vec<String>],
    limits: &super::super::MacroExpansionLimits,
) -> (Vec<Observation>, BTreeSet<String>, SyntaxIndex) {
    let mut resolver = Resolver {
        limits,
        locations: Locations::new(text),
        positions,
        conditions,
        index: SyntaxIndex {
            scopes: vec![Scope::default()],
            ..SyntaxIndex::default()
        },
        scope: 0,
        observations: Vec::new(),
        gaps: BTreeSet::new(),
        macros: BTreeMap::new(),
        expansion_depth: 0,
        expansion_conditions: Vec::new(),
        emitted_tokens: 0,
        expansions: 0,
        expansion_failure: None,
        macro_import_unknown: false,
        unresolved_macros: 0,
    };
    resolver.items(&file.items);
    for attr in &file.attrs {
        resolver.visit_attribute(attr);
    }
    for item in &file.items {
        resolver.visit_item(item);
    }
    for coverage in &resolver.index.macro_coverage {
        if !coverage.resolved {
            resolver.gaps.insert(format!(
                "unexpanded Rust macro `{}` at {}:{} (scope {}): {}",
                coverage.name, coverage.line, coverage.column, coverage.scope, coverage.reason,
            ));
        }
    }
    (resolver.observations, resolver.gaps, resolver.index)
}

struct Resolver<'a> {
    limits: &'a super::super::MacroExpansionLimits,
    locations: Locations,
    positions: &'a [usize],
    conditions: &'a [Vec<String>],
    index: SyntaxIndex,
    scope: usize,
    observations: Vec<Observation>,
    gaps: BTreeSet<String>,
    macros: BTreeMap<(usize, String), Vec<MacroArm>>,
    expansion_depth: usize,
    expansion_conditions: Vec<String>,
    emitted_tokens: usize,
    expansions: usize,
    expansion_failure: Option<&'static str>,
    macro_import_unknown: bool,
    unresolved_macros: usize,
}
// syn preserves branch-local absolute use groups as Verbatim because UseTree
// cannot represent their leading colons. Parse only that Rust grammar here;
// never treat arbitrary verbatim tokens as resolved syntax.
/// Expand a verbatim grouped use into representable import branches.
///
/// # Errors
/// * Returns a syntax error when the tokens are not a supported Rust use item.
pub fn verbatim_imports(tokens: proc_macro2::TokenStream) -> syn::Result<Vec<syn::ItemUse>> {
    use syn::parse::{ParseStream, Parser};
    fn tree(
        input: ParseStream,
        prefix: &[syn::Ident],
        absolute: bool,
        out: &mut Vec<(syn::UseTree, bool)>,
    ) -> syn::Result<()> {
        let leading: Option<syn::Token![::]> = input.parse()?;
        if leading.is_some() && !prefix.is_empty() {
            return Err(input.error("absolute import cannot follow a path prefix"));
        }
        let absolute = absolute || leading.is_some();
        if input.peek(syn::token::Brace) {
            let content;
            syn::braced!(content in input);
            while !content.is_empty() {
                tree(&content, prefix, absolute, out)?;
                if content.is_empty() {
                    break;
                }
                content.parse::<syn::Token![,]>()?;
            }
            return Ok(());
        }
        let mut branch = if input.peek(syn::Token![*]) {
            syn::UseTree::Glob(syn::UseGlob {
                star_token: input.parse()?,
            })
        } else {
            let ident = input.call(syn::Ident::parse_any)?;
            if input.peek(syn::Token![::]) {
                input.parse::<syn::Token![::]>()?;
                let mut prefix = prefix.to_vec();
                prefix.push(ident);
                return tree(input, &prefix, absolute, out);
            }
            if input.peek(syn::Token![as]) {
                syn::UseTree::Rename(syn::UseRename {
                    ident,
                    as_token: input.parse()?,
                    rename: input.call(syn::Ident::parse_any)?,
                })
            } else {
                syn::UseTree::Name(syn::UseName { ident })
            }
        };
        for ident in prefix.iter().rev() {
            branch = syn::UseTree::Path(syn::UsePath {
                ident: ident.clone(),
                colon2_token: syn::Token![::](ident.span()),
                tree: Box::new(branch),
            });
        }
        out.push((branch, absolute));
        Ok(())
    }
    let parser = |input: ParseStream| {
        let attrs = input.call(syn::Attribute::parse_outer)?;
        let vis: syn::Visibility = input.parse()?;
        let use_token: syn::Token![use] = input.parse()?;
        let mut branches = Vec::new();
        tree(input, &[], false, &mut branches)?;
        let semi_token: syn::Token![;] = input.parse()?;
        Ok(branches
            .into_iter()
            .map(|(tree, absolute)| syn::ItemUse {
                attrs: attrs.clone(),
                vis: vis.clone(),
                use_token,
                leading_colon: absolute.then(|| syn::Token![::](use_token.span)),
                tree,
                semi_token,
            })
            .collect())
    };
    parser.parse2(tokens)
}

fn macro_arms(tokens: proc_macro2::TokenStream) -> syn::Result<Vec<MacroArm>> {
    use syn::parse::{ParseStream, Parser};
    (|input: ParseStream| {
        let mut arms = Vec::new();
        while !input.is_empty() {
            let matcher: proc_macro2::Group = input.parse()?;
            input.parse::<syn::Token![=>]>()?;
            let body: proc_macro2::Group = input.parse()?;
            arms.push(MacroArm {
                matcher: matcher.stream(),
                body: body.stream(),
                definition_locals: BTreeSet::new(),
            });
            if input.peek(syn::Token![;]) {
                input.parse::<syn::Token![;]>()?;
            } else if input.peek(syn::Token![,]) {
                input.parse::<syn::Token![,]>()?;
            }
        }
        Ok(arms)
    })
    .parse2(tokens)
}

fn substitute(
    tokens: proc_macro2::TokenStream,
    name: &str,
    value: &proc_macro2::TokenStream,
) -> Option<proc_macro2::TokenStream> {
    use proc_macro2::TokenTree;
    let mut result = proc_macro2::TokenStream::new();
    let mut tokens = tokens.into_iter();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Punct(p) if p.as_char() == '$' => {
                let Some(TokenTree::Ident(ident)) = tokens.next() else {
                    return None;
                };
                if ident != name {
                    return None;
                }
                result.extend(value.clone());
            }
            TokenTree::Group(group) => {
                let mut expanded = proc_macro2::Group::new(
                    group.delimiter(),
                    substitute(group.stream(), name, value)?,
                );
                expanded.set_span(group.span());
                result.extend([TokenTree::Group(expanded)]);
            }
            token => result.extend([token]),
        }
    }
    Some(result)
}

fn repeated_type_arm(
    arm: &MacroArm,
    input: &proc_macro2::TokenStream,
) -> Option<proc_macro2::TokenStream> {
    use proc_macro2::TokenTree;
    use syn::parse::Parser;
    let matcher: Vec<_> = arm.matcher.clone().into_iter().collect();
    let [
        TokenTree::Punct(dollar),
        TokenTree::Group(group),
        TokenTree::Punct(operator),
    ] = matcher.as_slice()
    else {
        return None;
    };
    if dollar.as_char() != '$' || !matches!(operator.as_char(), '*' | '+') {
        return None;
    }
    let inner: Vec<_> = group.stream().into_iter().collect();
    let [
        TokenTree::Punct(dollar),
        TokenTree::Ident(name),
        TokenTree::Punct(colon),
        TokenTree::Ident(fragment),
    ] = inner.as_slice()
    else {
        return None;
    };
    if dollar.as_char() != '$' || colon.as_char() != ':' || fragment != "ty" {
        return None;
    }
    let parser = |input: syn::parse::ParseStream| {
        let mut values = Vec::new();
        while !input.is_empty() {
            let start = input.cursor();
            input.parse::<syn::Type>()?;
            let end = input.cursor();
            let mut cursor = start;
            let mut value = proc_macro2::TokenStream::new();
            while cursor != end {
                let Some((token, next)) = cursor.token_tree() else {
                    return Err(input.error("type boundary"));
                };
                value.extend([token]);
                cursor = next;
            }
            values.push(value);
        }
        Ok(values)
    };
    let values = parser.parse2(input.clone()).ok()?;
    if operator.as_char() == '+' && values.is_empty() {
        return None;
    }
    let body: Vec<_> = arm.body.clone().into_iter().collect();
    let [
        TokenTree::Punct(dollar),
        TokenTree::Group(body),
        TokenTree::Punct(operator),
    ] = body.as_slice()
    else {
        return None;
    };
    if dollar.as_char() != '$'
        || !matches!(operator.as_char(), '*' | '+')
        || (operator.as_char() == '+' && values.is_empty())
    {
        return None;
    }
    let mut output = proc_macro2::TokenStream::new();
    for value in values {
        output.extend(substitute(body.stream(), &name.to_string(), &value)?);
    }
    Some(output)
}

fn ident_list_arm(
    arm: &MacroArm,
    input: &proc_macro2::TokenStream,
) -> Option<proc_macro2::TokenStream> {
    use proc_macro2::TokenTree;
    use syn::parse::Parser;
    let matcher: Vec<_> = arm.matcher.clone().into_iter().collect();
    let mut names = Vec::new();
    let mut index = 0;
    while let Some(tokens) = matcher.get(index..index + 4) {
        let [
            TokenTree::Punct(dollar),
            TokenTree::Ident(name),
            TokenTree::Punct(colon),
            TokenTree::Ident(fragment),
        ] = tokens
        else {
            break;
        };
        if dollar.as_char() != '$' || colon.as_char() != ':' || fragment != "ident" {
            return None;
        }
        names.push(name.to_string());
        index += 4;
        if let Some(TokenTree::Punct(comma)) = matcher.get(index)
            && comma.as_char() == ','
        {
            index += 1;
        } else {
            break;
        }
    }
    let remaining = &matcher[index..];
    let optional_comma = matches!(remaining, [TokenTree::Punct(d), TokenTree::Group(g), TokenTree::Punct(q)] if d.as_char() == '$' && g.stream().to_string() == "," && q.as_char() == '?');
    if !remaining.is_empty() && !optional_comma {
        return None;
    }
    let parser = syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated;
    let values = parser.parse2(input.clone()).ok()?;
    if names.len() != values.len() || (values.trailing_punct() && !optional_comma) {
        return None;
    }
    let mut body = arm.body.clone();
    for (name, value) in names.iter().zip(values) {
        // Substitute all captures in a single pass below; preserve others here.
        fn replace(
            tokens: proc_macro2::TokenStream,
            name: &str,
            value: &syn::Ident,
        ) -> proc_macro2::TokenStream {
            let mut output = proc_macro2::TokenStream::new();
            let mut tokens = tokens.into_iter().peekable();
            while let Some(token) = tokens.next() {
                match token {
                    TokenTree::Punct(p)
                        if p.as_char() == '$'
                            && matches!(tokens.peek(), Some(TokenTree::Ident(i)) if i == name) =>
                    {
                        tokens.next();
                        output.extend([TokenTree::Ident(value.clone())]);
                    }
                    TokenTree::Group(group) => {
                        let mut expanded = proc_macro2::Group::new(
                            group.delimiter(),
                            replace(group.stream(), name, value),
                        );
                        expanded.set_span(group.span());
                        output.extend([TokenTree::Group(expanded)]);
                    }
                    token => output.extend([token]),
                }
            }
            output
        }
        body = replace(body, name, &value);
    }
    Some(body)
}

fn match_arm(arm: &MacroArm, input: &proc_macro2::TokenStream) -> Option<proc_macro2::TokenStream> {
    use proc_macro2::TokenTree;
    if let Some(output) = repeated_type_arm(arm, input).or_else(|| ident_list_arm(arm, input)) {
        return Some(output);
    }
    let matcher: Vec<_> = arm.matcher.clone().into_iter().collect();
    if matcher.is_empty() {
        return input.is_empty().then(|| arm.body.clone());
    }
    if let [
        TokenTree::Punct(dollar),
        TokenTree::Ident(name),
        TokenTree::Punct(colon),
        TokenTree::Ident(fragment),
    ] = matcher.as_slice()
        && dollar.as_char() == '$'
        && colon.as_char() == ':'
    {
        let valid = match fragment.to_string().as_str() {
            "expr" => syn::parse2::<syn::Expr>(input.clone()).is_ok(),
            "ty" => syn::parse2::<syn::Type>(input.clone()).is_ok(),
            "path" => syn::parse2::<syn::Path>(input.clone()).is_ok(),
            "ident" => syn::parse2::<syn::Ident>(input.clone()).is_ok(),
            "literal" => syn::parse2::<syn::Lit>(input.clone()).is_ok(),
            "tt" => input.clone().into_iter().count() == 1,
            _ => false,
        };
        return valid
            .then(|| substitute(arm.body.clone(), &name.to_string(), input))
            .flatten();
    }
    None
}

#[derive(Default)]
struct ConditionalOutput(bool);
impl<'ast> Visit<'ast> for ConditionalOutput {
    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        if attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr") {
            self.0 = true;
        }
    }
}

fn token_count(tokens: proc_macro2::TokenStream, maximum: usize) -> Option<usize> {
    let mut pending = vec![tokens.into_iter()];
    let mut count = 0_usize;
    while let Some(tokens) = pending.last_mut() {
        if let Some(token) = tokens.next() {
            count = count.checked_add(1)?;
            if count > maximum {
                return None;
            }
            if let proc_macro2::TokenTree::Group(group) = token {
                pending.push(group.stream().into_iter());
            }
        } else {
            pending.pop();
        }
    }
    Some(count)
}

impl Resolver<'_> {
    fn visible_locals(&self) -> BTreeSet<String> {
        let mut result = BTreeSet::new();
        let mut scope = Some(self.scope);
        while let Some(id) = scope {
            for (name, namespace) in self.index.scopes[id].bindings.keys() {
                if self.lookup(name, *namespace).is_some_and(|binding| {
                    matches!(binding.kind, BindingKind::Local | BindingKind::Generic)
                }) {
                    result.insert(name.clone());
                }
            }
            scope = self.index.scopes[id].parent;
        }
        result
    }
    fn hygiene_supported(&self, arm: &MacroArm) -> bool {
        use proc_macro2::TokenTree;
        let locals: BTreeSet<_> = arm
            .definition_locals
            .union(&self.visible_locals())
            .cloned()
            .collect();
        let mut pending = vec![arm.body.clone().into_iter()];
        while let Some(tokens) = pending.last_mut() {
            match tokens.next() {
                Some(TokenTree::Punct(p)) if p.as_char() == '$' => match tokens.next() {
                    Some(TokenTree::Ident(name)) if name == "crate" => return false,
                    Some(TokenTree::Group(group)) => pending.push(group.stream().into_iter()),
                    _ => {}
                },
                Some(TokenTree::Punct(p)) if p.as_char() == '\'' => {
                    if let Some(TokenTree::Ident(name)) = tokens.next()
                        && name != "static"
                        && name != "_"
                    {
                        return false;
                    }
                }
                Some(TokenTree::Ident(name)) if locals.contains(&name.unraw().to_string()) => {
                    return false;
                }
                Some(TokenTree::Group(group)) => pending.push(group.stream().into_iter()),
                Some(_) => {}
                None => {
                    pending.pop();
                }
            }
        }
        true
    }
    fn macro_environment_closed(&self) -> bool {
        if self.macro_import_unknown {
            return false;
        }
        let mut scope = Some(self.scope);
        while let Some(id) = scope {
            if self
                .index
                .imports
                .iter()
                .any(|import| import.scope == id && import.glob)
            {
                return false;
            }
            scope = self.index.scopes[id].parent;
        }
        true
    }
    fn expand_arm(&mut self, arm: &MacroArm, mac: &syn::Macro) -> Option<proc_macro2::TokenStream> {
        if !self.hygiene_supported(arm) {
            self.expansion_failure =
                Some("mixed-site local/generic or $crate hygiene requires compiler resolution");
            return None;
        }
        let remaining = self.limits.max_tokens.saturating_sub(self.emitted_tokens);
        let Some(body) = token_count(arm.body.clone(), remaining) else {
            self.expansion_failure = Some("macro token budget preflight exhausted");
            return None;
        };
        let Some(input) = token_count(mac.tokens.clone(), self.limits.max_tokens) else {
            self.expansion_failure = Some("macro input token budget exhausted");
            return None;
        };
        // Bound the supported transcribers before allocation: a body token may
        // copy at most the entire input once. This intentionally conservative
        // preflight keeps even discarded/repeated captures within memory bounds.
        if body
            .checked_mul(input.saturating_add(1))
            .is_none_or(|bound| bound > remaining)
        {
            self.expansion_failure = Some("macro token budget preflight exhausted");
            return None;
        }
        let expanded = match_arm(arm, &mac.tokens)?;
        let Some(emitted) = token_count(expanded.clone(), remaining) else {
            self.expansion_failure = Some("macro emitted token budget exhausted");
            return None;
        };
        self.emitted_tokens += emitted;
        Some(expanded)
    }
    fn attribute_meta(&mut self, meta: &syn::Meta) {
        let path = meta.path();
        let name = path.get_ident().map(|ident| ident.unraw().to_string());
        if name.as_deref() == Some("cfg_attr")
            && let syn::Meta::List(list) = meta
        {
            use syn::parse::Parser;
            let parser = syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
            if let Ok(metas) = parser.parse2(list.tokens.clone()) {
                for nested in metas.iter().skip(1) {
                    self.attribute_meta(nested);
                }
                return;
            }
        }
        if name.as_deref() == Some("derive")
            && let syn::Meta::List(list) = meta
        {
            use syn::parse::Parser;
            let parser = syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated;
            if let Ok(paths) = parser.parse2(list.tokens.clone()) {
                for path in paths {
                    let builtin = path.get_ident().is_some_and(|ident| {
                        matches!(
                            ident.to_string().as_str(),
                            "Clone"
                                | "Copy"
                                | "Debug"
                                | "Default"
                                | "Eq"
                                | "PartialEq"
                                | "Ord"
                                | "PartialOrd"
                                | "Hash"
                        ) && self.macro_environment_closed()
                            && self
                                .lookup(&ident.unraw().to_string(), Namespace::Macro)
                                .is_none()
                    });
                    if !builtin {
                        self.path(&path, Namespace::Macro, EvidenceKind::Macro);
                        self.gaps.insert(format!(
                            "unexpanded Rust macro derive `{}`; procedural expansion unavailable",
                            path.segments
                                .iter()
                                .map(|s| s.ident.unraw().to_string())
                                .collect::<Vec<_>>()
                                .join("::")
                        ));
                    }
                }
                return;
            }
        }
        if name.as_deref().is_some_and(|name| {
            matches!(
                name,
                "cfg"
                    | "allow"
                    | "warn"
                    | "deny"
                    | "forbid"
                    | "expect"
                    | "doc"
                    | "path"
                    | "inline"
                    | "cold"
                    | "must_use"
                    | "repr"
                    | "test"
                    | "ignore"
                    | "should_panic"
                    | "no_std"
                    | "no_main"
                    | "non_exhaustive"
                    | "deprecated"
                    | "track_caller"
                    | "automatically_derived"
                    | "recursion_limit"
                    | "type_length_limit"
                    | "feature"
                    | "no_implicit_prelude"
                    | "macro_export"
                    | "macro_use"
                    | "link"
                    | "link_name"
                    | "link_section"
                    | "no_mangle"
                    | "export_name"
                    | "target_feature"
                    | "used"
            )
        }) {
            return;
        }
        self.path(path, Namespace::Macro, EvidenceKind::Macro);
        self.gaps.insert(format!(
            "unexpanded Rust macro attribute at {}:{}; procedural expansion unavailable",
            path.span().start().line,
            path.span().start().column + 1
        ));
    }
    fn macro_result(&mut self, mac: &syn::Macro, resolved: bool, reason: &str) {
        if !resolved {
            self.unresolved_macros += 1;
            // Opaque expansions can introduce macro bindings affecting later
            // invocations. Do not assume subsequent unbound names are builtins.
            self.macro_import_unknown = true;
        }
        let start = mac.path.span().start();
        let name = mac
            .path
            .segments
            .iter()
            .map(|s| s.ident.unraw().to_string())
            .collect::<Vec<_>>()
            .join("::");
        self.index.macro_coverage.push(MacroCoverage {
            scope: self.scope,
            line: start.line,
            column: start.column + 1,
            name,
            resolved,
            reason: reason.into(),
        });
    }
    fn expanded(&mut self, tokens: proc_macro2::TokenStream, mac: &syn::Macro) -> bool {
        let failures_before = self.unresolved_macros;
        if self.expansion_depth >= self.limits.max_depth {
            self.expansion_failure = Some("macro depth budget exhausted");
            return false;
        }
        let conditions = self.conditions(mac.path.span());
        let old_conditions = std::mem::replace(&mut self.expansion_conditions, conditions);
        self.expansion_depth += 1;
        let resolved = if let Ok(expr) = syn::parse2::<syn::Expr>(tokens.clone()) {
            let mut conditional = ConditionalOutput::default();
            conditional.visit_expr(&expr);
            if conditional.0 {
                self.expansion_failure =
                    Some("generated cfg attributes require compiler configuration resolution");
                false
            } else {
                self.visit_expr(&expr);
                true
            }
        } else if let Ok(file) = syn::parse2::<syn::File>(tokens) {
            let mut conditional = ConditionalOutput::default();
            conditional.visit_file(&file);
            if conditional.0 {
                self.expansion_failure =
                    Some("generated cfg attributes require compiler configuration resolution");
                false
            } else {
                self.items(&file.items);
                for item in &file.items {
                    self.visit_item(item);
                }
                true
            }
        } else {
            false
        };
        self.expansion_depth -= 1;
        self.expansion_conditions = old_conditions;
        resolved && self.unresolved_macros == failures_before
    }
    fn local_macro(&self, name: &str) -> Option<Vec<MacroArm>> {
        let binding = self.lookup(name, Namespace::Macro)?;
        if binding.kind != BindingKind::Macro {
            return None;
        }
        let mut scope = Some(self.scope);
        while let Some(id) = scope {
            if let Some(arms) = self.macros.get(&(id, name.to_owned())) {
                return Some(arms.clone());
            }
            scope = self.index.scopes[id].parent;
        }
        None
    }
    fn builtin_macro(&mut self, mac: &syn::Macro, name: &str) -> bool {
        use syn::parse::Parser;
        // These compiler builtins consume tokens as data, not Rust expressions.
        if matches!(
            name,
            "stringify" | "cfg" | "line" | "column" | "file" | "module_path"
        ) {
            return true;
        }
        if matches!(
            name,
            "concat"
                | "concat_bytes"
                | "env"
                | "option_env"
                | "include_str"
                | "include_bytes"
                | "compile_error"
        ) {
            let parser = syn::punctuated::Punctuated::<syn::Lit, syn::Token![,]>::parse_terminated;
            return parser.parse2(mac.tokens.clone()).is_ok();
        }
        if !matches!(
            name,
            "format"
                | "format_args"
                | "format_args_nl"
                | "print"
                | "println"
                | "eprint"
                | "eprintln"
                | "panic"
                | "assert"
                | "assert_eq"
                | "assert_ne"
                | "debug_assert"
                | "debug_assert_eq"
                | "debug_assert_ne"
                | "dbg"
                | "todo"
                | "unimplemented"
                | "unreachable"
                | "write"
                | "writeln"
        ) {
            return false;
        }
        let parser = syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated;
        let Ok(expressions) = parser.parse2(mac.tokens.clone()) else {
            return false;
        };
        for expression in expressions {
            // Formatting named arguments are values, not assignment targets.
            if let syn::Expr::Assign(assign) = expression {
                self.visit_expr(&assign.right);
            } else {
                self.visit_expr(&expression);
            }
        }
        true
    }

    fn observe_use(&mut self, item: &syn::ItemUse) {
        // Import roots are actual dependency uses, independent of aliases.
        fn roots<'a>(tree: &'a syn::UseTree, out: &mut Vec<&'a syn::Ident>) {
            match tree {
                syn::UseTree::Path(p) => out.push(&p.ident),
                syn::UseTree::Name(p) => out.push(&p.ident),
                syn::UseTree::Rename(p) => out.push(&p.ident),
                syn::UseTree::Group(g) => {
                    for t in &g.items {
                        roots(t, out);
                    }
                }
                syn::UseTree::Glob(_) => {}
            }
        }
        let mut names = Vec::new();
        roots(&item.tree, &mut names);
        for ident in names {
            let name = ident.unraw().to_string();
            if !matches!(name.as_str(), "crate" | "self" | "super" | "Self") {
                // An import of its own root must not hide that root.
                let external = item.leading_colon.is_some()
                    || !self.lookup(&name, Namespace::Type).is_some_and(|binding| {
                        binding
                            .import
                            .is_none_or(|id| self.index.imports[id].path.first() != Some(&name))
                    });
                if external {
                    self.observe(
                        name,
                        ident.span(),
                        if matches!(item.vis, syn::Visibility::Inherited) {
                            EvidenceKind::Import
                        } else {
                            EvidenceKind::Reexport
                        },
                    );
                }
            }
        }
        for attr in &item.attrs {
            self.visit_attribute(attr);
        }
    }
    fn token_in_span(&self, span: Span) -> Option<usize> {
        let start = self.locations.offset(span);
        let end = span.end();
        let end = self
            .locations
            .lines
            .get(end.line.saturating_sub(1))
            .and_then(|line| line.get(end.column))
            .copied()?;
        let index = self.positions.partition_point(|offset| *offset < start);
        self.positions
            .get(index)
            .filter(|offset| **offset < end)
            .map(|_| index)
    }
    fn enabled(&self, span: Span) -> bool {
        self.expansion_depth > 0 || self.token_in_span(span).is_some()
    }
    fn conditions(&self, span: Span) -> Vec<String> {
        if self.expansion_depth > 0 {
            return self.expansion_conditions.clone();
        }
        self.token_in_span(span)
            .and_then(|i| self.conditions.get(i))
            .cloned()
            .unwrap_or_default()
    }
    fn push(&mut self, detached: bool) -> usize {
        let old = self.scope;
        self.index.scopes.push(Scope {
            parent: (!detached).then_some(old),
            module: self.index.scopes[old].module.clone(),
            ..Scope::default()
        });
        self.scope = self.index.scopes.len() - 1;
        old
    }
    fn bind(
        &mut self,
        name: String,
        namespace: Namespace,
        kind: BindingKind,
        import: Option<usize>,
    ) {
        self.index.scopes[self.scope]
            .bindings
            .entry((name.clone(), namespace))
            .or_default()
            .push(Binding {
                name,
                namespace,
                kind,
                import,
            });
    }
    fn lookup(&self, name: &str, ns: Namespace) -> Option<&Binding> {
        let mut scope = Some(self.scope);
        let mut crossed_item = false;
        while let Some(id) = scope {
            if let Some(binding) = self.index.scopes[id]
                .bindings
                .get(&(name.to_owned(), ns))
                .and_then(|b| b.last())
            {
                debug_assert_eq!(binding.name, name);
                debug_assert_eq!(binding.namespace, ns);
                if !crossed_item
                    || !matches!(binding.kind, BindingKind::Local | BindingKind::Generic)
                {
                    return Some(binding);
                }
            }
            crossed_item |= self.index.scopes[id].item_boundary;
            scope = self.index.scopes[id].parent;
        }
        None
    }
    fn observe(&mut self, name: String, span: Span, kind: EvidenceKind) {
        let start = span.start();
        self.observations.push(Observation {
            name,
            line: start.line,
            column: start.column + 1,
            kind,
            conditions: self.conditions(span),
            uncertainty: Vec::new(),
        });
    }
    fn path(&mut self, path: &syn::Path, ns: Namespace, kind: EvidenceKind) {
        let Some(first) = path.segments.first() else {
            return;
        };
        if !self.enabled(first.ident.span()) {
            return;
        }
        let name = first.ident.unraw().to_string();
        let absolute = path.leading_colon.is_some();
        let qualified = matches!(name.as_str(), "self" | "super" | "crate" | "Self");
        // Qualified paths start in the type namespace, even in expressions.
        let ns = if path.segments.len() > 1 {
            Namespace::Type
        } else {
            ns
        };
        let resolution = if qualified {
            Resolution::Qualified
        } else if absolute {
            Resolution::External
        } else if let Some(binding) = self.lookup(&name, ns) {
            binding.import.map_or(Resolution::Local, Resolution::Import)
        } else {
            Resolution::External
        };
        if let Resolution::Import(import) = resolution
            && self.index.imports[import].path.len() > 1
        {
            let target = &self.index.imports[import];
            self.gaps.insert(target.namespace_gap_reason());
            let position = first.ident.span().start();
            self.index.import_gaps.push(ImportGap {
                import,
                namespace: Some(ns),
                reference: Some((position.line, position.column + 1)),
                conditions: self.conditions(first.ident.span()),
            });
        }
        let start = first.ident.span().start();
        self.index.references.push(Reference {
            conditions: self.conditions(first.ident.span()),
            scope: self.scope,
            path: path
                .segments
                .iter()
                .map(|s| s.ident.unraw().to_string())
                .collect(),
            namespace: ns,
            absolute,
            line: start.line,
            column: start.column + 1,
            resolution: resolution.clone(),
        });
        if resolution == Resolution::External {
            // A bare value can name an external function only through an import;
            // crate names themselves occur as path prefixes, not bare values.
            if path.segments.len() > 1 || absolute || ns == Namespace::Macro {
                self.observe(name, first.ident.span(), kind);
            }
        }
        // Visit generic arguments, but never reinterpret path tails as roots.
        for segment in &path.segments {
            self.visit_path_arguments(&segment.arguments);
        }
    }
    fn generics(&mut self, generics: &syn::Generics) {
        for param in &generics.params {
            let (name, ns) = match param {
                syn::GenericParam::Type(p) => (p.ident.unraw().to_string(), Namespace::Type),
                syn::GenericParam::Const(p) => (p.ident.unraw().to_string(), Namespace::Value),
                syn::GenericParam::Lifetime(p) => {
                    (p.lifetime.ident.unraw().to_string(), Namespace::Lifetime)
                }
            };
            self.bind(name, ns, BindingKind::Generic, None);
        }
    }
    fn pattern(&mut self, pat: &syn::Pat) {
        struct Bindings(Vec<String>);
        impl<'ast> Visit<'ast> for Bindings {
            fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
                self.0.push(pat.ident.unraw().to_string());
                visit::visit_pat_ident(self, pat);
            }
        }
        let mut bindings = Bindings(Vec::new());
        bindings.visit_pat(pat);
        for name in bindings.0 {
            self.bind(name, Namespace::Value, BindingKind::Local, None);
        }
    }
    fn items<'a>(&mut self, items: impl IntoIterator<Item = &'a syn::Item>) {
        let items: Vec<_> = items.into_iter().collect();
        for &item in &items {
            if !self.enabled(item.span()) {
                continue;
            }
            // Keep conditional import edges; only unconditional declarations can
            // establish a lexical shadow before configuration resolution.
            let conditional = !self.conditions(item.span()).is_empty();
            let binding = match item {
                syn::Item::Mod(i) => Some((&i.ident, Namespace::Type)),
                syn::Item::Struct(i) => Some((&i.ident, Namespace::Type)),
                syn::Item::Enum(i) => Some((&i.ident, Namespace::Type)),
                syn::Item::Union(i) => Some((&i.ident, Namespace::Type)),
                syn::Item::Trait(i) => Some((&i.ident, Namespace::Type)),
                syn::Item::TraitAlias(i) => Some((&i.ident, Namespace::Type)),
                syn::Item::Type(i) => Some((&i.ident, Namespace::Type)),
                syn::Item::Fn(i) => Some((&i.sig.ident, Namespace::Value)),
                syn::Item::Const(i) => Some((&i.ident, Namespace::Value)),
                syn::Item::Static(i) => Some((&i.ident, Namespace::Value)),
                _ => None,
            };
            if !conditional && let Some((ident, ns)) = binding {
                self.bind(ident.unraw().to_string(), ns, BindingKind::Item, None);
            }
            if let syn::Item::Struct(i) = item
                && !conditional
                && !matches!(i.fields, syn::Fields::Named(_))
            {
                self.bind(
                    i.ident.unraw().to_string(),
                    Namespace::Value,
                    BindingKind::Item,
                    None,
                );
            }
        }
        for item in items {
            if !self.enabled(item.span()) {
                continue;
            }
            match item {
                syn::Item::Verbatim(tokens) => {
                    if let Ok(imports) = verbatim_imports(tokens.clone()) {
                        for import in imports {
                            self.import_tree(
                                &import.tree,
                                Vec::new(),
                                import.leading_colon.is_some(),
                                &import.vis,
                            );
                        }
                    }
                }
                syn::Item::Use(i) => {
                    self.import_tree(&i.tree, Vec::new(), i.leading_colon.is_some(), &i.vis);
                }
                syn::Item::ExternCrate(i) => {
                    let name = i.ident.unraw().to_string();
                    self.observe(name.clone(), i.ident.span(), EvidenceKind::Import);
                    let alias = i
                        .rename
                        .as_ref()
                        .map_or_else(|| name.clone(), |(_, i)| i.unraw().to_string());
                    self.add_import(vec![name], Some(alias), true, false, &i.vis, i.ident.span());
                }
                _ => {}
            }
        }
    }
    fn import_tree(
        &mut self,
        tree: &syn::UseTree,
        mut prefix: Vec<String>,
        absolute: bool,
        vis: &syn::Visibility,
    ) {
        match tree {
            syn::UseTree::Path(p) => {
                prefix.push(p.ident.unraw().to_string());
                self.import_tree(&p.tree, prefix, absolute, vis);
            }
            syn::UseTree::Group(g) => {
                for tree in &g.items {
                    self.import_tree(tree, prefix.clone(), absolute, vis);
                }
            }
            syn::UseTree::Name(n) => {
                let alias = if n.ident == "self" {
                    prefix.last().cloned()
                } else {
                    prefix.push(n.ident.unraw().to_string());
                    Some(n.ident.unraw().to_string())
                };
                self.add_import(prefix, alias, absolute, false, vis, n.ident.span());
            }
            syn::UseTree::Rename(n) => {
                if n.ident != "self" {
                    prefix.push(n.ident.unraw().to_string());
                }
                self.add_import(
                    prefix,
                    Some(n.rename.unraw().to_string()),
                    absolute,
                    false,
                    vis,
                    n.ident.span(),
                );
            }
            syn::UseTree::Glob(g) => {
                self.add_import(prefix, None, absolute, true, vis, g.star_token.span);
            }
        }
    }
    fn add_import(
        &mut self,
        path: Vec<String>,
        alias: Option<String>,
        absolute: bool,
        glob: bool,
        vis: &syn::Visibility,
        span: Span,
    ) {
        let start = span.start();
        let namespaces = [Namespace::Type, Namespace::Value, Namespace::Macro];
        let local_name = match path.as_slice() {
            [name] if !absolute => Some(name),
            [qualifier, name] if !absolute && qualifier == "self" => Some(name),
            _ => None,
        };
        let local_namespaces: Vec<_> = local_name
            .into_iter()
            .flat_map(|name| {
                namespaces.into_iter().filter(|ns| {
                    self.lookup(name, *ns)
                        .is_some_and(|binding| binding.kind != BindingKind::Import)
                })
            })
            .collect();
        let id = self.index.imports.len();
        self.index.imports.push(Import {
            scope: self.scope,
            path,
            alias: alias.clone(),
            absolute,
            glob,
            public: !matches!(vis, syn::Visibility::Inherited),
            line: start.line,
            column: start.column + 1,
            conditions: self.conditions(span),
        });
        if glob {
            self.index.import_gaps.push(ImportGap {
                import: id,
                namespace: None,
                reference: None,
                conditions: self.conditions(span),
            });
            self.gaps
                .insert("glob import requires cross-file namespace resolution".into());
        } else if self.conditions(span).is_empty()
            && let Some(alias) = alias.filter(|s| s != "_")
        {
            // Import namespaces must be refined by the module graph. These entries
            // retain import identity rather than pretending to be local definitions.
            let namespaces = if local_namespaces.is_empty() {
                if self.index.imports[id].path.len() == 1 {
                    vec![Namespace::Type]
                } else {
                    namespaces.to_vec()
                }
            } else {
                local_namespaces
            };
            for ns in namespaces {
                self.bind(alias.clone(), ns, BindingKind::Import, Some(id));
            }
        }
    }
    fn condition_expr(&mut self, expr: &syn::Expr) {
        match expr {
            syn::Expr::Let(expr) => {
                self.visit_expr(&expr.expr);
                self.visit_pat(&expr.pat);
                self.pattern(&expr.pat);
            }
            syn::Expr::Binary(expr) if matches!(expr.op, syn::BinOp::And(_)) => {
                self.condition_expr(&expr.left);
                self.condition_expr(&expr.right);
            }
            syn::Expr::Paren(expr) => self.condition_expr(&expr.expr),
            _ => self.visit_expr(expr),
        }
    }
}

impl<'ast> Visit<'ast> for Resolver<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if !self.enabled(item.span()) {
            return;
        }
        // Associated types are deliberately not predeclared as lexical types.
        match item {
            syn::Item::Mod(module) => {
                for attr in &module.attrs {
                    self.visit_attribute(attr);
                }
                if let Some((_, items)) = &module.content {
                    let old = self.push(true);
                    self.index.scopes[self.scope]
                        .module
                        .push(module.ident.unraw().to_string());
                    self.items(items);
                    for item in items {
                        self.visit_item(item);
                    }
                    self.scope = old;
                }
            }
            syn::Item::Verbatim(tokens) => match verbatim_imports(tokens.clone()) {
                Ok(imports) => {
                    for import in imports {
                        self.observe_use(&import);
                    }
                }
                Err(error) => {
                    self.gaps
                        .insert(format!("unresolved verbatim Rust syntax: {error}"));
                }
            },
            syn::Item::Use(item) => self.observe_use(item),
            syn::Item::ExternCrate(item) => {
                for attr in &item.attrs {
                    self.visit_attribute(attr);
                }
            }
            syn::Item::Macro(item) => self.visit_item_macro(item),
            _ => {
                let old = self.push(false);
                self.index.scopes[self.scope].item_boundary = true;
                let generics = match item {
                    syn::Item::Fn(i) => Some(&i.sig.generics),
                    syn::Item::Struct(i) => Some(&i.generics),
                    syn::Item::Enum(i) => Some(&i.generics),
                    syn::Item::Union(i) => Some(&i.generics),
                    syn::Item::Trait(i) => Some(&i.generics),
                    syn::Item::TraitAlias(i) => Some(&i.generics),
                    syn::Item::Type(i) => Some(&i.generics),
                    syn::Item::Impl(i) => Some(&i.generics),
                    _ => None,
                };
                if let Some(generics) = generics {
                    self.generics(generics);
                }
                visit::visit_item(self, item);
                self.scope = old;
            }
        }
    }
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let old = self.push(false);
        self.items(block.stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        }));
        for stmt in &block.stmts {
            self.visit_stmt(stmt);
        }
        self.scope = old;
    }
    fn visit_signature(&mut self, sig: &'ast syn::Signature) {
        self.generics(&sig.generics);
        visit::visit_signature(self, sig);
        for arg in &sig.inputs {
            if let syn::FnArg::Typed(arg) = arg {
                self.pattern(&arg.pat);
            } else {
                self.bind("self".into(), Namespace::Value, BindingKind::Local, None);
            }
        }
    }
    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let old = self.push(false);
        visit::visit_impl_item_fn(self, item);
        self.scope = old;
    }
    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        let old = self.push(false);
        visit::visit_trait_item_fn(self, item);
        self.scope = old;
    }
    fn visit_impl_item_type(&mut self, item: &'ast syn::ImplItemType) {
        let old = self.push(false);
        self.generics(&item.generics);
        visit::visit_impl_item_type(self, item);
        self.scope = old;
    }
    fn visit_trait_item_type(&mut self, item: &'ast syn::TraitItemType) {
        let old = self.push(false);
        self.generics(&item.generics);
        visit::visit_trait_item_type(self, item);
        self.scope = old;
    }
    fn visit_bound_lifetimes(&mut self, lifetimes: &'ast syn::BoundLifetimes) {
        self.generics(&syn::Generics {
            lt_token: Some(lifetimes.lt_token),
            params: lifetimes.lifetimes.clone(),
            gt_token: Some(lifetimes.gt_token),
            where_clause: None,
        });
        visit::visit_bound_lifetimes(self, lifetimes);
    }
    fn visit_trait_bound(&mut self, bound: &'ast syn::TraitBound) {
        let old = self.push(false);
        visit::visit_trait_bound(self, bound);
        self.scope = old;
    }
    fn visit_type_fn_ptr(&mut self, ty: &'ast syn::TypeFnPtr) {
        let old = self.push(false);
        visit::visit_type_fn_ptr(self, ty);
        self.scope = old;
    }
    fn visit_lifetime(&mut self, lifetime: &'ast syn::Lifetime) {
        let name = lifetime.ident.unraw().to_string();
        let start = lifetime.span().start();
        self.index.references.push(Reference {
            conditions: self.conditions(lifetime.span()),
            scope: self.scope,
            path: vec![name.clone()],
            namespace: Namespace::Lifetime,
            absolute: false,
            line: start.line,
            column: start.column + 1,
            resolution: if name == "static"
                || name == "_"
                || self.lookup(&name, Namespace::Lifetime).is_some()
            {
                Resolution::Local
            } else {
                Resolution::Qualified
            },
        });
    }
    fn visit_local(&mut self, local: &'ast syn::Local) {
        for attr in &local.attrs {
            self.visit_attribute(attr);
        }
        self.visit_pat(&local.pat);
        if let Some(init) = &local.init {
            self.visit_expr(&init.expr);
            if let Some((_, diverge)) = &init.diverge {
                self.visit_expr(diverge);
            }
        }
        self.pattern(&local.pat);
    }
    fn visit_expr_closure(&mut self, expr: &'ast syn::ExprClosure) {
        let old = self.push(false);
        for attr in &expr.attrs {
            self.visit_attribute(attr);
        }
        for input in &expr.inputs {
            self.visit_pat(input);
            self.pattern(input);
        }
        self.visit_return_type(&expr.output);
        self.visit_expr(&expr.body);
        self.scope = old;
    }
    fn visit_expr_for_loop(&mut self, expr: &'ast syn::ExprForLoop) {
        self.visit_expr(&expr.expr);
        let old = self.push(false);
        self.visit_pat(&expr.pat);
        self.pattern(&expr.pat);
        self.visit_block(&expr.body);
        self.scope = old;
    }
    fn visit_expr_if(&mut self, expr: &'ast syn::ExprIf) {
        let old = self.push(false);
        self.condition_expr(&expr.cond);
        self.visit_block(&expr.then_branch);
        self.scope = old;
        if let Some((_, otherwise)) = &expr.else_branch {
            self.visit_expr(otherwise);
        }
    }
    fn visit_expr_while(&mut self, expr: &'ast syn::ExprWhile) {
        let old = self.push(false);
        self.condition_expr(&expr.cond);
        self.visit_block(&expr.body);
        self.scope = old;
    }
    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        let old = self.push(false);
        let pattern = match &arm.pat {
            syn::Pat::Guard(guard) => &*guard.pat,
            pattern => pattern,
        };
        self.visit_pat(pattern);
        self.pattern(pattern);
        if let syn::Pat::Guard(guard) = &arm.pat {
            self.visit_expr(&guard.guard);
        }
        self.visit_expr(&arm.body);
        self.scope = old;
    }
    fn visit_type_path(&mut self, node: &'ast syn::TypePath) {
        if let Some(qself) = &node.qself {
            self.visit_type(&qself.ty);
            if qself.position == 0 {
                for segment in &node.path.segments {
                    self.visit_path_arguments(&segment.arguments);
                }
                return;
            }
        }
        self.path(&node.path, Namespace::Type, EvidenceKind::Direct);
    }
    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        if let Some(qself) = &node.qself {
            self.visit_type(&qself.ty);
            if qself.position == 0 {
                for segment in &node.path.segments {
                    self.visit_path_arguments(&segment.arguments);
                }
                return;
            }
        }
        self.path(&node.path, Namespace::Value, EvidenceKind::Direct);
    }
    fn visit_path(&mut self, path: &'ast syn::Path) {
        self.path(path, Namespace::Type, EvidenceKind::Direct);
    }
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if !self.enabled(mac.path.span()) {
            return;
        }
        self.path(&mac.path, Namespace::Macro, EvidenceKind::Macro);
        if self.expansions >= self.limits.max_expansions {
            self.macro_result(mac, false, "macro expansion count budget exhausted");
            return;
        }
        if self.expansion_depth >= self.limits.max_depth {
            self.macro_result(mac, false, "macro depth budget exhausted");
            return;
        }
        self.expansions += 1;
        self.expansion_failure = None;
        if mac.path.segments.len() == 1 {
            let name = mac.path.segments[0].ident.unraw().to_string();
            if let Some(arms) = self.local_macro(&name) {
                for arm in arms {
                    if let Some(expanded) = self.expand_arm(&arm, mac) {
                        let resolved = self.expanded(expanded, mac);
                        let reason = self
                            .expansion_failure
                            .unwrap_or("local macro arm expansion");
                        self.macro_result(mac, resolved, reason);
                        return;
                    }
                    // A nontrivial earlier matcher may match first. Never skip it
                    // and select a later arm without proving nonmatching.
                    if !arm.matcher.is_empty() || mac.tokens.is_empty() {
                        break;
                    }
                }
                self.macro_result(
                    mac,
                    false,
                    self.expansion_failure
                        .unwrap_or("unsupported local matcher or hygiene"),
                );
                return;
            }
            if self.lookup(&name, Namespace::Macro).is_none()
                && self.macro_environment_closed()
                && self.builtin_macro(mac, &name)
            {
                self.macro_result(mac, true, "compiler builtin input semantics");
                return;
            }
        }
        self.macro_result(mac, false, "macro definition or expansion unavailable");
    }
    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if item.mac.path.is_ident("macro_rules") {
            if let Some(ident) = &item.ident {
                let name = ident.unraw().to_string();
                if !self.conditions(item.mac.path.span()).is_empty() {
                    self.macro_import_unknown = true;
                    self.bind(name, Namespace::Macro, BindingKind::Macro, None);
                    self.macro_result(
                        &item.mac,
                        false,
                        "conditional local macro definition requires configuration resolution",
                    );
                    return;
                }
                match macro_arms(item.mac.tokens.clone()) {
                    Ok(mut arms) => {
                        let locals = self.visible_locals();
                        for arm in &mut arms {
                            arm.definition_locals.clone_from(&locals);
                        }
                        self.macros.insert((self.scope, name), arms);
                    }
                    Err(error) => {
                        self.gaps
                            .insert(format!("invalid local macro definition: {error}"));
                    }
                }
                if item
                    .attrs
                    .iter()
                    .any(|attr| attr.path().is_ident("macro_export"))
                {
                    self.macro_result(
                        &item.mac,
                        false,
                        "exported macro requires caller/hygiene resolution",
                    );
                }
                self.bind(
                    ident.unraw().to_string(),
                    Namespace::Macro,
                    BindingKind::Macro,
                    None,
                );
            }
        } else {
            self.visit_macro(&item.mac);
        }
    }
    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        if attr.path().is_ident("macro_use") || attr.path().is_ident("no_implicit_prelude") {
            self.macro_import_unknown = true;
        }
        if !self.enabled(attr.span()) {
            return;
        }
        self.attribute_meta(&attr.meta);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn inspect(text: &str) -> (Vec<Observation>, SyntaxIndex) {
        // Production positions come from the tokenizer. Populate all character
        // boundaries here so these tests focus on AST resolution, not cfg filtering.
        let positions: Vec<_> = text.char_indices().map(|(i, _)| i).collect();
        let (observations, gaps, index) =
            analyze(text, &positions, &vec![Vec::new(); positions.len()]).unwrap();
        assert!(
            gaps.iter().all(|gap| gap
                .starts_with("import target namespace requires module graph resolution:")
                || gap.starts_with("unexpanded Rust macro")),
            "{gaps:?}"
        );
        (observations, index)
    }
    fn has(text: &str, name: &str) -> bool {
        inspect(text).0.iter().any(|o| o.name == name)
    }
    #[test]
    fn typed_import_gaps_keep_namespace_reference_and_import_identity() {
        let source = "use external::Thing as Alias; fn run(value: Alias) { Alias(); }";
        let (_, index) = inspect(source);
        assert_eq!(index.import_gaps.len(), 2);
        assert!(index.import_gaps.iter().all(|gap| gap.import == 0));
        assert!(index.import_gaps.iter().all(|gap| gap.reference.is_some()));
        assert!(
            index
                .import_gaps
                .iter()
                .any(|gap| gap.namespace == Some(Namespace::Type))
        );
        assert!(
            index
                .import_gaps
                .iter()
                .any(|gap| gap.namespace == Some(Namespace::Value))
        );
        assert_eq!(index.imports[0].alias.as_deref(), Some("Alias"));
        assert!(
            index.imports[0]
                .namespace_gap_reason()
                .contains("external::Thing")
        );
    }

    #[test]
    fn typed_glob_gaps_identify_each_scope_instead_of_one_shared_string() {
        let source = "mod first { use external::*; } mod second { use external::*; }";
        let positions: Vec<_> = source.char_indices().map(|(index, _)| index).collect();
        let (_, gaps, index) =
            analyze(source, &positions, &vec![Vec::new(); positions.len()]).unwrap();
        assert!(gaps.contains("glob import requires cross-file namespace resolution"));
        assert_eq!(index.import_gaps.len(), 2);
        assert_ne!(index.import_gaps[0].import, index.import_gaps[1].import);
        assert!(
            index
                .import_gaps
                .iter()
                .all(|gap| gap.namespace.is_none() && gap.reference.is_none())
        );
        assert_ne!(index.imports[0].scope, index.imports[1].scope);
    }

    #[test]
    fn ast_cfg_filtering_preserves_only_active_references() {
        let minimal = super::super::super::AnalysisProfile {
            default_features: false,
            ..Default::default()
        };
        let source = "#[cfg_attr(feature=\"special\", cfg(feature=\"missing\"))] fn first(){ used::run(); } #[cfg(feature=\"special\")] fn second(){ unused::run(); }";
        let evidence = super::super::super::source::inspect_with(source, true, Some(&minimal));
        assert!(evidence.names.contains("used"));
        assert!(
            !evidence.names.contains("unused"),
            "{:#?}",
            evidence.observations
        );
        let full = super::super::super::AnalysisProfile {
            features: vec!["special".into()],
            ..Default::default()
        };
        let evidence = super::super::super::source::inspect_with(source, true, Some(&full));
        assert!(
            !evidence.names.contains("used"),
            "{:#?}",
            evidence.observations
        );
        assert!(evidence.names.contains("unused"));
        let source = "mod nested { #![cfg(feature=\"disabled\")] fn f() { unused::run(); } } fn f() { used::run(); }";
        let evidence = super::super::super::source::inspect_with(source, true, Some(&minimal));
        assert!(evidence.names.contains("used"));
        assert!(
            !evidence.names.contains("unused"),
            "{:#?}",
            evidence.observations
        );
    }
    #[test]
    fn associated_types_do_not_hide_external_crates() {
        assert!(has(
            "trait T { type used; fn f() { used::run(); } }",
            "used"
        ));
    }
    #[test]
    fn macro_paths_use_type_roots_but_bare_macros_have_their_own_namespace() {
        assert!(!has("mod used {} fn f() { used::call!(); }", "used"));
        assert!(has("struct used; fn f() { used!(); }", "used"));
        assert!(!has(
            "macro_rules! used { () => {} } fn f() { used!(); }",
            "used"
        ));
        assert!(has(
            "macro_rules! used { () => {} } fn f() { used::run(); }",
            "used"
        ));
    }
    #[test]
    fn general_expansion_budgets_are_cumulative_and_report_causes() {
        use super::super::super::{MacroExpansionLimits, source::inspect_parsed_with_limits};
        let source = "macro_rules! m { () => { used::run() } } fn f() { m!(); m!(); }";
        let limits = MacroExpansionLimits {
            max_depth: 8,
            max_tokens: 1000,
            max_expansions: 1,
        };
        let evidence = inspect_parsed_with_limits(source, true, None, None, &limits);
        assert!(evidence.names.contains("used"));
        assert!(
            evidence
                .syntax
                .unwrap()
                .macro_coverage
                .iter()
                .any(|coverage| !coverage.resolved && coverage.reason.contains("count budget"))
        );
        let limits = MacroExpansionLimits {
            max_depth: 8,
            max_tokens: 8,
            max_expansions: 100,
        };
        let evidence = inspect_parsed_with_limits(source, true, None, None, &limits);
        assert!(
            evidence
                .syntax
                .unwrap()
                .macro_coverage
                .iter()
                .any(|coverage| !coverage.resolved && coverage.reason.contains("token budget"))
        );
        let source = "macro_rules! m { () => { m!() } } fn f() { m!(); }";
        let limits = MacroExpansionLimits {
            max_depth: 2,
            max_tokens: 1000,
            max_expansions: 100,
        };
        let evidence = inspect_parsed_with_limits(source, true, None, None, &limits);
        assert!(
            evidence
                .syntax
                .unwrap()
                .macro_coverage
                .iter()
                .any(|coverage| !coverage.resolved && coverage.reason.contains("depth budget"))
        );
    }
    #[test]
    fn mixed_site_hygiene_does_not_resolve_definition_locals_at_call_site() {
        for source in [
            "fn f() { let x = 0; macro_rules! m { () => { x } } { let x = 1; m!(); } }",
            "macro_rules! m { () => { dep::run() } } fn f<dep>() { m!(); }",
            "macro_rules! m { () => { $crate::dep::run() } } fn f() { m!(); }",
            "macro_rules! m { () => { #[cfg(any())] fn generated() { hidden::run(); } } } m!();",
            "use unknown::*; fn f() { stringify!(hidden::run()); }",
        ] {
            let evidence = super::super::super::source::inspect_with(source, true, None);
            assert!(!evidence.uncertain.is_empty(), "{source}");
            assert!(!evidence.names.contains("hidden"));
        }
    }
    #[test]
    fn unknown_macro_input_is_not_a_package_specific_language() {
        let evidence = super::super::super::source::inspect_with(
            "use arbitrary::html; fn f() { html! { input value={ (hidden::run()) }; } }",
            true,
            None,
        );
        assert!(!evidence.names.contains("hidden"));
        assert!(!evidence.uncertain.is_empty());
        let evidence = super::super::super::source::inspect_with(
            "fn f() { arbitrary! { crate = \"hidden\" } }",
            true,
            None,
        );
        assert!(!evidence.names.contains("hidden"));
        assert!(!evidence.uncertain.is_empty());
    }
    #[test]
    fn documented_items_do_not_disappear() {
        for source in [
            "//! crate docs\n/// export docs\npub use colored::Colorize;",
            "/// function docs\npub fn run() { colored::run(); }",
            "/// structure docs\npub struct S(colored::Thing);",
            "/// implementation docs\nimpl colored::Trait for S {}",
            "/// module docs\nmod nested { fn run() { colored::run(); } }",
            "#[cfg(feature=\"active\")]\n/// function docs\nfn run() { colored::run(); }",
        ] {
            let evidence = super::super::super::source::inspect_with(source, true, None);
            assert!(
                evidence.names.contains("colored"),
                "{source}: {:?}",
                evidence.names
            );
        }
        let source = "//! crate docs\n/// export docs\npub use colored::Colorize;";
        let evidence = super::super::super::source::inspect_with(source, true, None);
        let observation = evidence
            .observations
            .iter()
            .find(|o| o.name == "colored")
            .unwrap();
        assert_eq!((observation.line, observation.column), (3, 9));
    }
    #[test]
    fn builtin_and_local_macro_semantics_do_not_guess_token_names() {
        for source in [
            "fn f() { stringify!(unused::run()); }",
            "fn f() { println!(\"literal unused::run()\"); }",
            "macro_rules! unused { () => { missing::run() } } fn f() {}",
            "macro_rules! discard { ($value:expr) => { 0 } } fn f() { discard!(unused::run()); }",
        ] {
            let evidence = super::super::super::source::inspect_with(source, true, None);
            assert!(!evidence.names.contains("unused"), "{source}");
            assert!(!evidence.names.contains("missing"), "{source}");
            assert!(
                evidence.incomplete.is_empty(),
                "{source}: {:?}",
                evidence.incomplete
            );
        }
        for source in [
            "fn f() { println!(\"{}\", used::run()); }",
            "macro_rules! call { () => { used::run() } } fn f() { call!(); }",
            "macro_rules! identity { ($value:expr) => { $value } } fn f() { identity!(used::run()); }",
        ] {
            let evidence = super::super::super::source::inspect_with(source, true, None);
            assert!(evidence.names.contains("used"), "{source}");
            assert!(
                evidence.incomplete.is_empty(),
                "{source}: {:?}",
                evidence.incomplete
            );
        }
    }
    #[test]
    fn local_type_repetition_and_ident_arguments_expand_real_paths() {
        for source in [
            "macro_rules! implement { ($($ty:ty)*) => { $(impl Trait for $ty { fn f() { itoa::Buffer::new(); } })* } } implement!(u8 u16);",
            "macro_rules! implement { ($module:ident, $local:ident $(,)?) => { fn f() { paste::paste! { $module::run(); } } } } implement!(backend, local,);",
        ] {
            let evidence = super::super::super::source::inspect_with(source, true, None);
            assert!(
                evidence.names.contains("itoa") || evidence.names.contains("paste"),
                "{source}: {:?}",
                evidence.names
            );
        }
    }
    #[test]
    fn opaque_expansions_remain_explicit() {
        for source in [
            "fn f() { user_macro!(); }",
            "#[hidden_dependency] fn f() {}",
            "#[derive(UserDerive)] struct S;",
            "macro_rules! m { ($($value:expr),*) => { hidden::run() } } fn f() { m!(1, 2); }",
            "fn f() { concat!(user_macro!()); }",
            "#[cfg_attr(custom, user_macro)] struct S;",
        ] {
            let evidence = super::super::super::source::inspect_with(source, true, None);
            assert!(
                !evidence.incomplete.is_empty() || !evidence.uncertain.is_empty(),
                "{source}"
            );
        }
        let evidence = super::super::super::source::inspect_with(
            "#[derive(Clone, Debug)] struct S;",
            true,
            None,
        );
        assert!(evidence.incomplete.is_empty(), "{:?}", evidence.incomplete);
    }
    #[test]
    fn raw_identifiers_share_canonical_names_and_preserve_spans() {
        for source in [
            "use r#dep as external; fn run() { external::run(); }",
            "extern crate r#dep as r#external; fn run() { external::run(); }",
            "pub use {r#other, ::r#dep as r#external}; fn run() { external::run(); }",
            "fn run() { r#dep::run(); }",
        ] {
            let evidence = super::super::super::source::inspect_with(source, true, None);
            assert!(
                evidence.names.contains("dep"),
                "{source}: {:?}",
                evidence.names
            );
            assert!(!evidence.names.contains("r#dep"));
            let index = evidence.syntax.unwrap();
            assert!(
                index
                    .imports
                    .iter()
                    .flat_map(|import| &import.path)
                    .all(|name| !name.starts_with("r#"))
            );
            assert!(
                index
                    .references
                    .iter()
                    .flat_map(|reference| &reference.path)
                    .all(|name| !name.starts_with("r#"))
            );
        }
        for source in [
            "mod r#dep {} fn run() { dep::run(); }",
            "mod dep {} fn run() { r#dep::run(); }",
            "fn run<r#dep>() { dep::run(); }",
            "use other as r#dep; fn run() { dep::run(); }",
        ] {
            let evidence = super::super::super::source::inspect_with(source, true, None);
            assert!(!evidence.names.contains("dep"), "{source}");
        }
        let evidence =
            super::super::super::source::inspect_with("fn run() { r#dep::run(); }", true, None);
        let observation = evidence
            .observations
            .iter()
            .find(|observation| observation.name == "dep")
            .unwrap();
        assert_eq!(observation.column, 12);
    }
    #[test]
    fn grouped_absolute_imports_preserve_all_roots() {
        let source = "pub use {async_trait, ::futures, reqwest};";
        let (observations, index) = inspect(source);
        for name in ["async_trait", "futures", "reqwest"] {
            assert!(
                observations
                    .iter()
                    .any(|observation| observation.name == name),
                "{name}"
            );
        }
        assert!(
            index
                .imports
                .iter()
                .any(|import| import.path == ["futures"] && import.absolute)
        );
        assert!(has(
            "mod futures {} pub use {async_trait, ::futures as external, reqwest};",
            "futures"
        ));
    }
    #[test]
    fn absolute_imports_bypass_local_type_bindings() {
        for source in [
            "mod dependency {} use ::dependency as external; pub fn run() { external::run(); }",
            "mod dependency {} use ::{dependency as external}; pub fn run() { external::run(); }",
            "mod dependency {} pub use ::dependency as external;",
        ] {
            let (observations, index) = inspect(source);
            assert!(
                observations.iter().any(|o| o.name == "dependency"),
                "{source}"
            );
            assert!(
                index
                    .imports
                    .iter()
                    .any(|import| import.absolute && import.path == ["dependency"])
            );
        }
    }
    #[test]
    fn local_import_namespaces_and_forward_items_are_distinct() {
        for source in [
            "use function as used; fn function() {} fn f() { used::run(); }",
            "use VALUE as used; const VALUE: usize = 0; fn f() { used::run(); }",
        ] {
            assert!(has(source, "used"), "{source}");
        }
        assert!(!has(
            "use Thing as used; struct Thing; fn f() { used::run(); }",
            "used"
        ));
    }
    #[test]
    fn nested_items_and_closures_have_distinct_capture_rules() {
        let (_, index) = inspect(
            "fn outer<used>() { let value = 1; let closure = || value; fn inner() { value; used::run(); } }",
        );
        let values: Vec<_> = index
            .references
            .iter()
            .filter(|r| r.path == ["value"])
            .map(|r| &r.resolution)
            .collect();
        assert_eq!(values, [&Resolution::Local, &Resolution::External]);
        assert!(
            index
                .references
                .iter()
                .any(|r| r.path.first().is_some_and(|n| n == "used")
                    && r.resolution == Resolution::External)
        );
    }
    #[test]
    fn generic_binders_cover_headers_and_bodies() {
        for source in [
            "fn f<used: Trait>() { used::run(); }",
            "struct W<used: Trait>(used::Item);",
            "impl<used: Trait> W<used> { fn f() { used::run(); } }",
            "type W<used> = used::Item;",
        ] {
            assert!(!has(source, "used"), "{source}");
        }
    }
    #[test]
    fn aliases_keep_original_dependency_ownership() {
        for source in [
            "use {other as used}; fn f() { used::run(); }",
            "use other::Thing as used; fn f() { used::run(); }",
            "extern crate other as used; fn f() { used::run(); }",
        ] {
            assert!(has(source, "other"));
            assert!(!has(source, "used"));
        }
    }
    #[test]
    fn values_do_not_shadow_type_namespace() {
        assert!(has(
            "fn f(used: usize) { let used = 1; used::run(); }",
            "used"
        ));
        assert!(has("fn f() { let used = used::make(); }", "used"));
        let (_, index) = inspect("fn f() { let value = value; let next = value; }");
        let refs: Vec<_> = index
            .references
            .iter()
            .filter(|r| r.path == ["value"])
            .collect();
        assert_eq!(refs[0].resolution, Resolution::External);
        assert_eq!(refs[1].resolution, Resolution::Local);
    }
    #[test]
    fn control_flow_bindings_do_not_escape() {
        let (_, index) = inspect(
            "fn f() { if let Some(x) = input { consume(x); } else { consume(x); } for x in input { consume(x); } consume(x); let f = |x| x; consume(x); }",
        );
        let refs: Vec<_> = index
            .references
            .iter()
            .filter(|r| r.path == ["x"])
            .map(|r| &r.resolution)
            .collect();
        assert_eq!(
            refs,
            [
                &Resolution::Local,
                &Resolution::External,
                &Resolution::Local,
                &Resolution::External,
                &Resolution::Local,
                &Resolution::External
            ]
        );
    }
    #[test]
    fn unicode_locations_are_character_columns() {
        let (obs, _) = inspect("fn f() { let café = 0; 外部::run(); }");
        let observation = obs.iter().find(|o| o.name == "外部").unwrap();
        assert_eq!((observation.line, observation.column), (1, 24));
    }
}
