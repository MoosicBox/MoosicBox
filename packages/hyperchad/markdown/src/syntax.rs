//! Syntax highlighting support for code blocks.
//!
//! This module provides syntax highlighting functionality using the `syntect` library.
//! It is only available when the `syntax-highlighting` feature is enabled.

use std::{collections::BTreeMap, sync::LazyLock};

use hyperchad_color::Color;
use hyperchad_transformer::{Container, Element};
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::{SyntaxDefinition, SyntaxReference, SyntaxSet, SyntaxSetBuilder};
use syntect::util::LinesWithEndings;

/// Grammars for languages that syntect's built-in syntax set doesn't cover.
///
/// syntect bundles an old snapshot of Sublime Text's default packages, so
/// newer grammars ship with this crate as `.sublime-syntax` files and are
/// kept in their own small syntax set. Each grammar must be self-contained
/// (no `include`/`embed` of another syntax's scope).
const EXTRA_SYNTAXES: &[(&str, &str)] =
    &[("TOML", include_str!("../syntaxes/TOML.sublime-syntax"))];

static SYNTAX_SET: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

/// The bundled grammars, built separately from [`SYNTAX_SET`]: merging them
/// into the built-in set would recompile every built-in syntax, which costs
/// far more than compiling these alone.
static EXTRA_SYNTAX_SET: LazyLock<SyntaxSet> = LazyLock::new(|| {
    let mut builder = SyntaxSetBuilder::new();
    for (name, source) in EXTRA_SYNTAXES {
        match SyntaxDefinition::load_from_str(source, true, Some(name)) {
            Ok(syntax) => builder.add(syntax),
            Err(e) => log::error!("Failed to load the bundled {name} syntax: {e}"),
        }
    }
    builder.build()
});

/// Finds the syntax for a language token, along with the set it belongs to
/// (the set has to be passed back to syntect when highlighting).
///
/// Built-in syntaxes win over bundled ones, so a bundled grammar only fills a
/// gap and never replaces one syntect already has.
fn find_syntax(token: &str) -> Option<(&'static SyntaxReference, &'static SyntaxSet)> {
    [&*SYNTAX_SET, &*EXTRA_SYNTAX_SET]
        .into_iter()
        .find_map(|set| set.find_syntax_by_token(token).map(|syntax| (syntax, set)))
}
static THEME_SET: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
static LANGUAGE_ALIASES: LazyLock<BTreeMap<&'static str, &'static str>> = LazyLock::new(|| {
    BTreeMap::from([
        ("bash", "bash"),
        ("c", "c"),
        ("c++", "cpp"),
        ("cpp", "cpp"),
        ("csharp", "cs"),
        ("css", "css"),
        ("dockerfile", "dockerfile"),
        ("go", "go"),
        ("html", "html"),
        ("java", "java"),
        ("javascript", "js"),
        ("js", "js"),
        ("jsx", "jsx"),
        ("json", "json"),
        ("kt", "kotlin"),
        ("kts", "kotlin"),
        ("kotlin", "kotlin"),
        ("md", "markdown"),
        ("markdown", "markdown"),
        ("patch", "diff"),
        ("py", "python"),
        ("python", "python"),
        ("rb", "ruby"),
        ("rs", "rust"),
        ("ruby", "ruby"),
        ("rust", "rust"),
        ("sh", "bash"),
        ("shell", "bash"),
        ("toml", "toml"),
        ("ts", "ts"),
        ("tsx", "tsx"),
        ("typescript", "ts"),
        ("yaml", "yaml"),
        ("yml", "yaml"),
        ("zsh", "bash"),
    ])
});

/// State for buffering code block content during syntax highlighting.
pub struct CodeBlockState {
    /// The language of the code block (if specified).
    pub language: Option<String>,
    /// Buffered code content.
    pub content: String,
}

/// Normalize a Markdown code-fence info string into a syntax token.
#[must_use]
pub fn normalize_language(language: &str) -> Option<String> {
    let token = language
        .split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';' || ch == '{')
        .next()
        .unwrap_or_default()
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();

    if token.is_empty() {
        return None;
    }

    Some(
        LANGUAGE_ALIASES
            .get(token.as_str())
            .copied()
            .unwrap_or(token.as_str())
            .to_owned(),
    )
}

/// Highlights code and returns containers with styled spans.
///
/// Takes source code and an optional language identifier, and produces
/// a vector of `Container` elements with syntax highlighting applied.
/// Each token is wrapped in a `Span` element with the appropriate color
/// based on the syntax highlighting theme.
///
/// If the language is not recognized, falls back to plain text syntax.
///
/// # Panics
///
/// Panics if the built-in `base16-ocean.dark` theme cannot be found in
/// the loaded `syntect` theme set.
#[must_use]
pub fn highlight_code_to_containers(code: &str, language: Option<&str>) -> Vec<Container> {
    let normalized_language = language.and_then(normalize_language);
    let (syntax, syntax_set) = normalized_language
        .as_deref()
        .and_then(find_syntax)
        .unwrap_or_else(|| (SYNTAX_SET.find_syntax_plain_text(), &*SYNTAX_SET));

    let theme = &THEME_SET.themes["base16-ocean.dark"];
    let mut highlighter = HighlightLines::new(syntax, theme);

    let mut containers = Vec::new();
    for line in LinesWithEndings::from(code) {
        if let Ok(ranges) = highlighter.highlight_line(line, syntax_set) {
            for (style, text) in ranges {
                containers.push(Container {
                    element: Element::Span,
                    color: Some(Color {
                        r: style.foreground.r,
                        g: style.foreground.g,
                        b: style.foreground.b,
                        a: Some(style.foreground.a),
                    }),
                    children: vec![Container {
                        element: Element::Text {
                            value: text.to_string(),
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                });
            }
        }
    }
    containers
}

#[cfg(test)]
mod tests {
    use hyperchad_color::Color;
    use hyperchad_transformer::Element;
    use syntect::parsing::SyntaxDefinition;

    use super::{
        EXTRA_SYNTAX_SET, EXTRA_SYNTAXES, SYNTAX_SET, find_syntax, highlight_code_to_containers,
        normalize_language,
    };

    fn highlighted(code: &str, language: &str) -> Vec<(String, Color)> {
        highlight_code_to_containers(code, Some(language))
            .into_iter()
            .map(|span| {
                assert_eq!(span.element, Element::Span);
                let Element::Text { value } = &span.children[0].element else {
                    panic!("expected a text child, got {:?}", span.children[0].element);
                };
                (value.clone(), span.color.expect("span should be colored"))
            })
            .collect()
    }

    fn color_of(spans: &[(String, Color)], text: &str) -> Color {
        spans
            .iter()
            .find(|(value, _)| value.contains(text))
            .unwrap_or_else(|| panic!("no span contains {text:?}: {spans:?}"))
            .1
    }

    #[test]
    fn bundled_syntaxes_parse() {
        for (name, source) in EXTRA_SYNTAXES {
            if let Err(e) = SyntaxDefinition::load_from_str(source, true, Some(name)) {
                panic!("bundled {name} syntax should parse: {e}");
            }
        }
    }

    #[test]
    fn bundled_syntaxes_fill_gaps_in_the_built_in_set() {
        for (name, _) in EXTRA_SYNTAXES {
            assert!(
                EXTRA_SYNTAX_SET.find_syntax_by_name(name).is_some(),
                "bundled {name} syntax should be in the extra set"
            );
            // If syntect starts shipping one of these, the bundled copy is
            // never used and should be removed.
            assert!(
                SYNTAX_SET.find_syntax_by_name(name).is_none(),
                "syntect now ships {name}; drop the bundled grammar"
            );
        }
    }

    #[test]
    fn finds_toml_by_token_and_extension() {
        for token in ["toml", "tml"] {
            let (syntax, set) = find_syntax(token).expect("TOML syntax");
            assert_eq!(syntax.name, "TOML");
            assert!(std::ptr::eq(set, &raw const *EXTRA_SYNTAX_SET));
        }
    }

    #[test]
    fn finds_built_in_syntaxes_in_the_built_in_set() {
        let (syntax, set) = find_syntax("rust").expect("Rust syntax");
        assert_eq!(syntax.name, "Rust");
        assert!(std::ptr::eq(set, &raw const *SYNTAX_SET));
    }

    #[test]
    fn highlights_toml() {
        let code =
            "# settings\n[general]\ndefault_mode = \"normal\"\nmouse_support = true\nvolume = 42\n";
        let spans = highlighted(code, "toml");

        let text: String = spans.iter().map(|(value, _)| value.as_str()).collect();
        assert_eq!(text, code);

        let plain = color_of(&highlighted(code, "text"), "default_mode");

        // Sublime's TOML grammar scopes bare keys as unquoted strings, so the
        // theme paints keys and string values alike; each is still colored.
        assert_ne!(
            color_of(&spans, "default_mode"),
            plain,
            "keys should be colored"
        );
        assert_ne!(
            color_of(&spans, "normal"),
            plain,
            "strings should be colored"
        );
        assert_ne!(
            color_of(&spans, "true"),
            plain,
            "booleans should be colored"
        );
        assert_ne!(color_of(&spans, "42"), plain, "numbers should be colored");
        assert_ne!(
            color_of(&spans, "settings"),
            plain,
            "comments should be colored"
        );
        assert_ne!(
            color_of(&spans, "general"),
            plain,
            "table names should be colored"
        );
    }

    #[test]
    fn normalizes_language_aliases() {
        assert_eq!(normalize_language("rs"), Some("rust".to_owned()));
        assert_eq!(normalize_language("rust ignore"), Some("rust".to_owned()));
        assert_eq!(normalize_language(".ts"), Some("ts".to_owned()));
        assert_eq!(normalize_language("zsh"), Some("bash".to_owned()));
        assert_eq!(normalize_language(""), None);
    }
}
