//! Conservative, independently implemented markup splice extraction.
//!
//! The caller must first establish that the invocation names the supported Maud
//! dependency. This recognizes only a small markup grammar, not macro expansion
//! or absence of dependency use. Unsupported syntax rejects the entire input.
use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};

const MAX_DEPTH: usize = 64;
const MAX_TOKENS: usize = 16_384;

/// Extract Rust splices from supported markup, retaining their original spans.
///
/// Supported nodes are string literals, parenthesized Rust expressions, markup
/// blocks, and named elements with named attributes and a body or semicolon.
/// Attribute values may be strings, splices, or markup blocks. Control directives,
/// shorthand selectors, conditional attributes and arbitrary Rust are rejected.
/// Returned expressions are positive evidence only, never complete expansion.
///
/// # Errors
/// * Unsupported or malformed markup, invalid Rust splices, or resource limits.
pub(super) fn expressions(tokens: TokenStream) -> Result<Vec<syn::Expr>, syn::Error> {
    check_budget(tokens.clone())?;
    let mut expressions = Vec::new();
    Markup::new(tokens).nodes(&mut expressions)?;
    Ok(expressions)
}

// Bound all tokens, including Rust expression interiors, before invoking syn.
fn check_budget(tokens: TokenStream) -> Result<(), syn::Error> {
    let mut pending = vec![(tokens, 0_usize)];
    let mut count = 0_usize;
    while let Some((stream, depth)) = pending.pop() {
        for token in stream {
            count += 1;
            if count > MAX_TOKENS || depth > MAX_DEPTH {
                return Err(syn::Error::new(
                    token.span(),
                    "markup extraction resource limit",
                ));
            }
            if let TokenTree::Group(group) = token {
                pending.push((group.stream(), depth + 1));
            }
        }
    }
    Ok(())
}

struct Markup {
    tokens: Vec<TokenTree>,
    position: usize,
}

impl Markup {
    fn new(tokens: TokenStream) -> Self {
        Self {
            tokens: tokens.into_iter().collect(),
            position: 0,
        }
    }

    fn peek(&self) -> Option<&TokenTree> {
        self.tokens.get(self.position)
    }

    fn error(&self, message: &str) -> syn::Error {
        syn::Error::new(
            self.peek().map_or_else(Span::call_site, TokenTree::span),
            message,
        )
    }

    fn punctuation(&mut self, expected: char) -> bool {
        if matches!(self.peek(), Some(TokenTree::Punct(punct)) if punct.as_char() == expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    // Names accept hyphenated/namespaced HTML names, not arbitrary punctuation.
    fn name(&mut self) -> Result<(), syn::Error> {
        if !matches!(self.peek(), Some(TokenTree::Ident(_))) {
            return Err(self.error("expected markup name"));
        }
        self.position += 1;
        while self.punctuation('-') || self.punctuation(':') {
            if !matches!(self.peek(), Some(TokenTree::Ident(_))) {
                return Err(self.error("expected markup name segment"));
            }
            self.position += 1;
        }
        Ok(())
    }

    fn value(&mut self, output: &mut Vec<syn::Expr>) -> Result<(), syn::Error> {
        let token = self
            .peek()
            .cloned()
            .ok_or_else(|| self.error("expected markup value"))?;
        self.position += 1;
        match token {
            TokenTree::Literal(literal) => {
                syn::parse2::<syn::LitStr>(TokenTree::Literal(literal).into())?;
            }
            TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis => {
                // Parse only the explicit splice, never recursively scan Rust groups.
                output.push(syn::parse2(group.stream())?);
            }
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                Self::new(group.stream()).nodes(output)?;
            }
            other => return Err(syn::Error::new(other.span(), "unsupported markup value")),
        }
        Ok(())
    }

    fn nodes(&mut self, output: &mut Vec<syn::Expr>) -> Result<(), syn::Error> {
        while let Some(token) = self.peek() {
            match token {
                TokenTree::Literal(_) | TokenTree::Group(_) => self.value(output)?,
                TokenTree::Ident(_) => self.element(output)?,
                TokenTree::Punct(_) => return Err(self.error("unsupported markup node")),
            }
        }
        Ok(())
    }

    fn element(&mut self, output: &mut Vec<syn::Expr>) -> Result<(), syn::Error> {
        // Rust control/declaration keywords are outside this markup subset.
        // Attribute names such as `type` remain valid in their own context.
        let first = self
            .peek()
            .cloned()
            .ok_or_else(|| self.error("expected element"))?;
        syn::parse2::<syn::Ident>(first.into())?;
        self.name()?;
        loop {
            if self.punctuation(';') {
                return Ok(());
            }
            if let Some(TokenTree::Group(group)) = self.peek()
                && group.delimiter() == Delimiter::Brace
            {
                let body = group.stream();
                self.position += 1;
                return Self::new(body).nodes(output);
            }
            self.name()?;
            if !self.punctuation('=') {
                return Err(self.error("unsupported markup attribute; expected equals"));
            }
            self.value(output)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::{spanned::Spanned, visit::Visit};

    struct Paths(Vec<String>);

    impl<'ast> Visit<'ast> for Paths {
        fn visit_path(&mut self, path: &'ast syn::Path) {
            self.0.extend(
                path.segments
                    .iter()
                    .map(|segment| segment.ident.to_string()),
            );
            syn::visit::visit_path(self, path);
        }
    }

    fn parse(text: &str) -> Result<Vec<syn::Expr>, syn::Error> {
        expressions(text.parse().unwrap())
    }

    #[test]
    fn nested_attribute_splices_preserve_rust_and_original_spans() {
        let text = "form hx-post={ \"/new?bundled=\"(bundled) } hx-swap=\"outerHTML\" {\n\
            (message.unwrap_or_default())\n\
            input type=\"text\" name=\"profile\" value={\n\
                (value.unwrap_or_else(|| {\n\
                    if bundled { whoami::realname().unwrap_or_default() }\n\
                    else { String::new() }\n\
                }))\n\
            }; button type=\"submit\" { \"Create\" }\n\
        }";
        let output = parse(text).unwrap();
        assert_eq!(output.len(), 3);
        assert_eq!(output[2].span().start().line, 4);
        let mut paths = Paths(Vec::new());
        paths.visit_expr(&output[2]);
        assert!(paths.0.iter().any(|name| name == "whoami"));
    }

    #[test]
    fn text_and_attribute_strings_are_not_splices() {
        assert!(
            parse("div title=\"(dependency::call())\" { \"(other::call())\" }")
                .unwrap()
                .is_empty()
        );
        assert_eq!(parse("{ span { (actual::call()) } }").unwrap().len(), 1);
    }

    #[test]
    fn unsupported_nodes_reject_without_scanning_later_parentheses() {
        for text in [
            "@if condition { (dependency::call()) }",
            "div { (earlier::call()) @if condition { (later::call()) } }",
            "let variable = (dependency::call());",
            "div class[condition] { (dependency::call()) }",
            "div .class { (dependency::call()) }",
            "div { [dependency::call()] }",
            "div bogus=(dependency::call())",
            "div value={ if condition { (dependency::call()) } } {}",
            "div value={ loop { (dependency::call()) } } {}",
            "div value={ unsafe { (dependency::call()) } } {}",
            "div value=(not valid Rust) {}",
        ] {
            assert!(parse(text).is_err(), "accepted unsupported syntax: {text}");
        }
    }

    #[test]
    fn direct_attribute_splices_and_hyphenated_names_are_supported() {
        let output =
            parse("custom-element data-value=(dependency::value()) { span { (other::value()) } }")
                .unwrap();
        assert_eq!(output.len(), 2);
        assert!(matches!(output[0], syn::Expr::Call(_)));
        assert!(matches!(output[1], syn::Expr::Call(_)));
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn extraction_is_bounded() {
        let deep = format!(
            "{}(dependency::call()){}",
            "{".repeat(MAX_DEPTH + 2),
            "}".repeat(MAX_DEPTH + 2)
        );
        assert!(parse(&deep).is_err());
        let wide = "\"text\" ".repeat(MAX_TOKENS + 1);
        assert!(parse(&wide).is_err());
        assert!(parse("(dependency::call(); other::call())").is_err());
    }
}
