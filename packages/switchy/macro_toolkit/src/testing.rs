//! Expansion tests: comparing tokens with expected source text, and expected-expansion
//! fixture directories.
//!
//! Two token streams are equal here when the compiler reads them the same: operators are
//! compared as the compiler joins them (a `:` joined to a following `<` is still two
//! tokens), and string literals by value (`r"a"` equals `"a"`). `&&`, `||`, `<<` and `>>`
//! compare as their single characters, which the compiler reads them as where a reference,
//! closure or generic argument list needs to (`Vec<Vec<u8>>`, `&&x`, `|| x`), and a tuple
//! index pair `0.1` as `0 . 1`: printing a syntax tree writes them either way. Spans are not
//! compared.

use std::path::{Path, PathBuf};

use crate::lex::lex;
use crate::parse::OPERATORS;
use crate::tokens::{Delimiter, Spacing, TokenStream, TokenTree};

/// Operators compared as their characters (see the module documentation).
const SPLIT: &[&str] = &["&&", "||", "<<", ">>", "<<=", ">>="];

/// One token as the compiler reads it.
#[derive(Debug, PartialEq, Eq)]
enum Norm {
    Open(Delimiter),
    Close,
    Ident(String),
    Op(String),
    Str(String),
    Literal(String),
}

fn normalize(stream: &TokenStream, out: &mut Vec<Norm>) {
    let trees = stream.trees();
    let mut index = 0;
    while index < trees.len() {
        match &trees[index] {
            TokenTree::Group(group) => {
                out.push(Norm::Open(group.delimiter));
                normalize(&group.stream, out);
                out.push(Norm::Close);
            }
            TokenTree::Ident(ident) => out.push(Norm::Ident(ident.name.clone())),
            TokenTree::Literal(literal) => {
                if let Some((first, second)) = literal.repr.split_once('.')
                    && !first.is_empty()
                    && [first, second].iter().all(|part| {
                        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                    })
                {
                    out.extend([
                        Norm::Literal(first.to_owned()),
                        Norm::Op(".".to_owned()),
                        Norm::Literal(second.to_owned()),
                    ]);
                } else {
                    out.push(
                        literal
                            .str_value()
                            .map_or_else(|| Norm::Literal(literal.repr.clone()), Norm::Str),
                    );
                }
            }
            TokenTree::Punct(first) => {
                // Join the longest operator the joint characters spell.
                let mut op = first.ch.to_string();
                let mut joint = first.spacing == Spacing::Joint;
                while joint {
                    let Some(TokenTree::Punct(next)) = trees.get(index + 1) else {
                        break;
                    };
                    let longer = format!("{op}{}", next.ch);
                    if !OPERATORS.contains(&longer.as_str()) || SPLIT.contains(&longer.as_str()) {
                        break;
                    }
                    op = longer;
                    joint = next.spacing == Spacing::Joint;
                    index += 1;
                }
                out.push(Norm::Op(op));
            }
        }
        index += 1;
    }
}

/// Whether the compiler reads `a` and `b` as the same tokens.
#[must_use]
pub fn same_tokens(a: &TokenStream, b: &TokenStream) -> bool {
    first_difference(a, b).is_none()
}

impl Norm {
    fn text(&self) -> String {
        match self {
            Self::Open(delimiter) => delimiter.text().0.to_owned(),
            Self::Close => "<close>".to_owned(),
            Self::Ident(text) | Self::Op(text) | Self::Literal(text) => text.clone(),
            Self::Str(value) => format!("{value:?}"),
        }
    }
}

/// Where `a` and `b` first read differently: the tokens around it in each.
#[must_use]
pub fn first_difference(a: &TokenStream, b: &TokenStream) -> Option<(String, String)> {
    let (mut left, mut right) = (Vec::new(), Vec::new());
    normalize(a, &mut left);
    normalize(b, &mut right);
    let index =
        (0..left.len().max(right.len())).find(|&index| left.get(index) != right.get(index))?;
    let context = |norms: &[Norm]| {
        norms[index.saturating_sub(12).min(norms.len())..(index + 12).min(norms.len())]
            .iter()
            .map(Norm::text)
            .collect::<Vec<_>>()
            .join(" ")
    };
    Some((context(&left), context(&right)))
}

/// Assert that `actual` reads as the tokens of `expected` (source text).
///
/// # Panics
///
/// * If they differ, showing both, pretty-printed
pub fn assert_tokens(actual: &TokenStream, expected: &str) {
    let expected =
        lex(expected).unwrap_or_else(|error| panic!("expected text does not lex: {error}"));
    if !same_tokens(actual, &expected) {
        let (actual, expected) = (pretty(actual), pretty(&expected));
        let line = actual
            .lines()
            .zip(expected.lines())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| actual.lines().count().min(expected.lines().count()));
        panic!(
            "tokens differ (first at line {}):\n--- actual\n{actual}\n--- expected\n{expected}",
            line + 1
        );
    }
}

/// Tokens as source text that lexes back to the same tokens.
///
/// Each joint character touches the next token, other tokens are separated by a space, and
/// braces and `;` break lines (whitespace inside multi-line literals is kept as it is).
#[must_use]
pub fn pretty(stream: &TokenStream) -> String {
    let mut printer = Printer::default();
    printer.stream(stream, 0);
    printer.out.push('\n');
    printer.out
}

#[derive(Default)]
struct Printer {
    out: String,
    /// Whether the next token needs a space before it.
    space: bool,
}

impl Printer {
    fn newline(&mut self, depth: usize) {
        // Reuse a line holding nothing but indentation.
        let line_start = self.out.rfind('\n').map_or(0, |index| index + 1);
        if self.out[line_start..].bytes().all(|byte| byte == b' ') {
            self.out.truncate(line_start);
        } else {
            self.out.push('\n');
        }
        for _ in 0..depth {
            self.out.push_str("    ");
        }
        self.space = false;
    }

    fn token(&mut self, text: &str) {
        if self.space {
            self.out.push(' ');
        }
        self.out.push_str(text);
        self.space = true;
    }

    fn stream(&mut self, stream: &TokenStream, depth: usize) {
        for tree in stream {
            match tree {
                TokenTree::Group(group) => {
                    let (open, close) = match group.delimiter {
                        Delimiter::None => ("\u{27e6}", "\u{27e7}"),
                        delimiter => delimiter.text(),
                    };
                    self.token(open);
                    self.space = false;
                    if group.delimiter == Delimiter::Brace && !group.stream.is_empty() {
                        self.newline(depth + 1);
                        self.stream(&group.stream, depth + 1);
                        self.newline(depth);
                    } else {
                        self.stream(&group.stream, depth);
                    }
                    self.space = false;
                    self.token(close);
                    if group.delimiter == Delimiter::Brace {
                        self.newline(depth);
                    }
                }
                TokenTree::Punct(punct) => {
                    self.token(&punct.ch.to_string());
                    if punct.spacing == Spacing::Joint {
                        self.space = false;
                    } else if punct.ch == ';' {
                        self.newline(depth);
                    }
                }
                TokenTree::Ident(ident) => self.token(&ident.name),
                TokenTree::Literal(literal) => self.token(&literal.repr),
            }
        }
    }
}

/// One expected-expansion case: `<name>.input`, an optional `<name>.args` (an attribute
/// macro's arguments) and `<name>.expanded`. Lines of `.input` starting with `// key: value`
/// are settings for the case.
#[derive(Debug)]
pub struct Case {
    pub name: String,
    pub settings: Vec<(String, String)>,
    pub args: Option<String>,
    pub input: String,
    pub expanded_path: PathBuf,
}

impl Case {
    /// A setting from the input's `// key: value` lines.
    #[must_use]
    pub fn setting(&self, key: &str) -> Option<&str> {
        self.settings
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// The input's tokens.
    ///
    /// # Panics
    ///
    /// * If the input does not lex
    #[must_use]
    pub fn input_tokens(&self) -> TokenStream {
        lex(&self.input).unwrap_or_else(|error| panic!("{}: input: {error}", self.name))
    }

    /// The arguments' tokens (empty when the case has none).
    ///
    /// # Panics
    ///
    /// * If the arguments do not lex
    #[must_use]
    pub fn args_tokens(&self) -> TokenStream {
        self.args.as_deref().map_or_else(TokenStream::new, |args| {
            lex(args).unwrap_or_else(|error| panic!("{}: args: {error}", self.name))
        })
    }
}

/// The cases in `dir`, sorted by name.
///
/// # Panics
///
/// * If the directory cannot be read
#[must_use]
pub fn cases(dir: &Path) -> Vec<Case> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".input").map(str::to_owned)
        })
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let text = std::fs::read_to_string(dir.join(format!("{name}.input"))).unwrap();
            let settings = text
                .lines()
                .map_while(|line| line.strip_prefix("// "))
                .filter_map(|line| line.split_once(": "))
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect();
            Case {
                args: std::fs::read_to_string(dir.join(format!("{name}.args"))).ok(),
                input: text,
                expanded_path: dir.join(format!("{name}.expanded")),
                settings,
                name,
            }
        })
        .collect()
}

/// Check every case in `dir` against its `.expanded` text.
///
/// `replace` maps placeholders in the expected text (paths, for instance), and `unreplace`
/// maps them back. With the environment variable `MACRO_FIXTURES=bless`, the expanded files
/// are rewritten from the expansions instead.
///
/// # Panics
///
/// * If an expansion differs (naming every failing case)
pub fn check_cases(
    dir: &Path,
    replace: impl Fn(&str) -> String,
    unreplace: impl Fn(&str) -> String,
    expand: impl Fn(&Case) -> TokenStream,
) {
    let bless = std::env::var("MACRO_FIXTURES").is_ok_and(|value| value == "bless");
    let mut failures = Vec::new();
    let all = cases(dir);
    assert!(!all.is_empty(), "no cases in {}", dir.display());
    for case in &all {
        let actual = expand(case);
        if bless {
            std::fs::write(&case.expanded_path, unreplace(&pretty(&actual))).unwrap();
            continue;
        }
        let expected = replace(&std::fs::read_to_string(&case.expanded_path).unwrap());
        let expected =
            lex(&expected).unwrap_or_else(|error| panic!("{}: expanded: {error}", case.name));
        if let Some((actual, expected)) = first_difference(&actual, &expected) {
            failures.push(format!(
                "{}: first difference\n  actual:   ... {actual} ...\n  expected: ... {expected} ...",
                case.name,
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} expansions differ:\n{}",
        failures.len(),
        all.len(),
        failures.join("\n")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_as_the_compiler_reads() {
        let a = lex("x ::< T > r\"a\" & &y .0.1").unwrap();
        assert!(same_tokens(&a, &lex("x::<T> \"a\" &&y .0 . 1").unwrap()));
        assert!(same_tokens(
            &a,
            &lex("x :: < T > \"a\" & & y . 0.1").unwrap()
        ));
        assert!(!same_tokens(&lex("a::b").unwrap(), &lex("a: :b").unwrap()));
        assert!(!same_tokens(&lex("\"a\"").unwrap(), &lex("\"b\"").unwrap()));
        assert!(!same_tokens(
            &lex("a => b").unwrap(),
            &lex("a = > b").unwrap()
        ));
    }

    #[test]
    fn pretty_text_lexes_back_to_the_same_tokens() {
        let tokens = lex("impl X { fn f(&'a self) -> Vec<u8> { a::b!(c); x.0 } }").unwrap();
        assert!(same_tokens(&tokens, &lex(&pretty(&tokens)).unwrap()));
    }
}
