//! The CSS selector subset native renderers resolve action targets with.
//!
//! Supported: selector lists (`a, b`), compound selectors of a tag or `*`,
//! `#id`, `.class` and `[attr]`/`[attr=value]` (`id` and `data-*` attributes),
//! `:scope`, and the descendant (` `) and child (`>`) combinators, including a
//! leading `>` relative to the scope. Anything else is rejected, never guessed.

use crate::{Container, Element};
use alloc::{borrow::ToOwned, string::String, vec::Vec};

/// A selector outside the supported subset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectorError(pub String);

impl core::fmt::Display for SelectorError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "unsupported selector: {:?}", self.0)
    }
}

impl core::error::Error for SelectorError {}

/// One compound selector: every part must match the same element.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compound {
    /// Lowercase tag name; `None` for `*` or no tag.
    pub tag: Option<String>,
    /// `#id`.
    pub id: Option<String>,
    /// `.class` parts.
    pub classes: Vec<String>,
    /// `[name]` and `[name=value]` parts.
    pub attrs: Vec<(String, Option<String>)>,
    /// `:scope`: only the element the selector is resolved from.
    pub scope: bool,
}

/// A compound selector and the combinator joining it to the previous one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// What the element must match.
    pub compound: Compound,
    /// `>`: the previous step must match the parent, not any ancestor.
    pub child: bool,
}

/// A selector list: an element matches if any complex selector does.
pub type SelectorList = Vec<Vec<Step>>;

/// The element tree a selector is matched against.
pub trait SelectorTree {
    /// An element handle.
    type Node: Copy;
    /// The element's authored container.
    fn container(&self, node: Self::Node) -> Option<&Container>;
    /// The element's parent, `None` for a root.
    fn parent(&self, node: Self::Node) -> Option<Self::Node>;
    /// Whether the element is the one the selector is resolved from (`:scope`).
    fn is_scope(&self, node: Self::Node) -> bool;
}

/// Parse a selector list.
///
/// # Errors
///
/// * [`SelectorError`] for syntax outside the supported subset (including
///   commas inside attribute values, pseudo-classes other than `:scope`, and
///   sibling combinators).
// Tokenization is kept together so rejected syntax cannot bypass separator validation.
#[allow(clippy::too_many_lines)]
pub fn parse(selector: &str) -> Result<SelectorList, SelectorError> {
    let bad = || SelectorError(selector.into());
    let mut groups = Vec::new();
    // Commas inside attribute values are deliberately rejected instead of misparsed.
    for group in selector.split(',') {
        let mut segments = Vec::new();
        let mut rest = group.trim();
        let mut child = rest.strip_prefix('>').is_some_and(|tail| {
            segments.push(Step {
                compound: Compound {
                    scope: true,
                    ..Compound::default()
                },
                child: false,
            });
            rest = tail.trim_start();
            true
        });
        while !rest.is_empty() {
            let mut compound = Compound::default();
            let initial = rest;
            if let Some(tail) = rest.strip_prefix(":scope") {
                compound.scope = true;
                rest = tail;
            } else if let Some(tail) = rest.strip_prefix('*') {
                rest = tail;
            } else if rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
                let len = ident_len(rest);
                compound.tag = Some(rest[..len].to_ascii_lowercase());
                rest = &rest[len..];
            }
            loop {
                if rest.starts_with('#') || rest.starts_with('.') {
                    let id = rest.starts_with('#');
                    rest = &rest[1..];
                    let len = ident_len(rest);
                    if len == 0 {
                        return Err(bad());
                    }
                    let value = rest[..len].to_owned();
                    rest = &rest[len..];
                    if id {
                        if compound.id.replace(value).is_some() {
                            return Err(bad());
                        }
                    } else {
                        compound.classes.push(value);
                    }
                } else if let Some(tail) = rest.strip_prefix('[') {
                    let end = tail.find(']').ok_or_else(bad)?;
                    let attr = tail[..end].trim();
                    let (name, value) = if let Some((name, value)) = attr.split_once('=') {
                        let value = value.trim();
                        let value = if value.len() >= 2
                            && (value.starts_with('"') && value.ends_with('"')
                                || value.starts_with('\'') && value.ends_with('\''))
                        {
                            &value[1..value.len() - 1]
                        } else {
                            value
                        };
                        (name.trim(), Some(value.to_owned()))
                    } else {
                        (attr, None)
                    };
                    if name.is_empty()
                        || !name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    {
                        return Err(bad());
                    }
                    compound.attrs.push((name.into(), value));
                    rest = &tail[end + 1..];
                } else {
                    break;
                }
            }
            if rest.len() == initial.len() {
                return Err(bad());
            }
            segments.push(Step { compound, child });
            let had_space = rest.starts_with(char::is_whitespace);
            rest = rest.trim_start();
            if let Some(tail) = rest.strip_prefix('>') {
                rest = tail.trim_start();
                child = true;
                if rest.is_empty() {
                    return Err(bad());
                }
            } else if !rest.is_empty() && !had_space {
                return Err(bad());
            } else {
                child = false;
            }
        }
        if segments.is_empty() {
            return Err(bad());
        }
        groups.push(segments);
    }
    Ok(groups)
}

fn ident_len(text: &str) -> usize {
    text.bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        .count()
}

impl Compound {
    /// Whether `node` matches every part; `scope` says whether it is the
    /// element the selector is resolved from.
    #[must_use]
    pub fn matches(&self, node: &Container, scope: bool) -> bool {
        if self.scope && !scope {
            return false;
        }
        if self
            .id
            .as_ref()
            .is_some_and(|id| node.str_id.as_ref() != Some(id))
        {
            return false;
        }
        if self
            .classes
            .iter()
            .any(|class| !node.classes.contains(class))
        {
            return false;
        }
        if self
            .tag
            .as_ref()
            .is_some_and(|tag| tag_name(&node.element) != tag)
        {
            return false;
        }
        self.attrs.iter().all(|(name, expected)| {
            let value = match name.as_str() {
                "id" => node.str_id.as_deref(),
                name if name.starts_with("data-") => node.data.get(&name[5..]).map(String::as_str),
                _ => None,
            };
            value.is_some_and(|value| expected.as_ref().is_none_or(|e| e == value))
        })
    }
}

/// Whether `node` matches the complex selector `chain`.
///
/// Matches right to left through the ancestors. `step` runs before each
/// attempt with the remaining chain, so callers can bound the work; its error
/// aborts the match.
///
/// # Errors
///
/// * Whatever `step` returns.
pub fn matches_chain<T: SelectorTree, E>(
    tree: &T,
    node: T::Node,
    chain: &[Step],
    step: &mut impl FnMut(&[Step]) -> Result<(), E>,
) -> Result<bool, E> {
    step(chain)?;
    let Some(last) = chain.last() else {
        return Ok(true);
    };
    let Some(container) = tree.container(node) else {
        return Ok(false);
    };
    if !last.compound.matches(container, tree.is_scope(node)) {
        return Ok(false);
    }
    if chain.len() == 1 {
        return Ok(true);
    }
    let rest = &chain[..chain.len() - 1];
    let mut ancestor = tree.parent(node);
    while let Some(current) = ancestor {
        if matches_chain(tree, current, rest, step)? {
            return Ok(true);
        }
        if last.child {
            break;
        }
        ancestor = tree.parent(current);
    }
    Ok(false)
}

/// Whether `node` matches any selector of `list`, without a work bound.
#[must_use]
pub fn matches<T: SelectorTree>(tree: &T, node: T::Node, list: &SelectorList) -> bool {
    list.iter().any(|chain| {
        matches_chain(tree, node, chain, &mut |_| {
            Ok::<_, core::convert::Infallible>(())
        })
        .unwrap_or_else(|never| match never {})
    })
}

/// The lowercase HTML tag name selectors match an element by.
#[must_use]
pub const fn tag_name(element: &Element) -> &'static str {
    match element {
        Element::Div => "div",
        Element::Raw { .. } | Element::Text { .. } => "#text",
        Element::Aside => "aside",
        Element::Main => "main",
        Element::Header => "header",
        Element::Footer => "footer",
        Element::Section => "section",
        Element::Form { .. } => "form",
        Element::Span => "span",
        Element::Input { .. } => "input",
        Element::Button { .. } => "button",
        Element::Image { .. } => "img",
        Element::Anchor { .. } => "a",
        Element::Heading { .. } => "heading",
        Element::UnorderedList => "ul",
        Element::OrderedList => "ol",
        Element::ListItem => "li",
        Element::Table => "table",
        Element::THead => "thead",
        Element::TH { .. } => "th",
        Element::TBody => "tbody",
        Element::TR => "tr",
        Element::TD { .. } => "td",
        #[cfg(feature = "canvas")]
        Element::Canvas => "canvas",
        Element::Textarea { .. } => "textarea",
        Element::Details { .. } => "details",
        Element::Summary => "summary",
        Element::Select { .. } => "select",
        Element::Option { .. } => "option",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nodes addressed by their child-index path from `root`.
    struct Tree<'a> {
        root: &'a Container,
        scope: &'a [usize],
    }

    impl<'a> SelectorTree for Tree<'a> {
        type Node = &'a [usize];
        fn container(&self, path: &'a [usize]) -> Option<&Container> {
            let mut node = self.root;
            for index in path {
                node = node.children.get(*index)?;
            }
            Some(node)
        }
        fn parent(&self, path: &'a [usize]) -> Option<&'a [usize]> {
            path.split_last().map(|(_, parent)| parent)
        }
        fn is_scope(&self, path: &'a [usize]) -> bool {
            path == self.scope
        }
    }

    fn node(id: &str, classes: &[&str], children: Vec<Container>) -> Container {
        Container {
            str_id: Some(id.into()),
            classes: classes.iter().map(|class| (*class).to_owned()).collect(),
            children,
            ..Container::default()
        }
    }

    #[test]
    fn compound_descendant_child_list_and_attribute_selectors() {
        let mut card = node(
            "card",
            &["album", "wide"],
            vec![node("title", &["label"], vec![])],
        );
        card.data.insert("kind".into(), "lp".into());
        let root = node(
            "root",
            &["grid"],
            vec![
                card,
                node("other", &["album"], vec![node("deep", &[], vec![])]),
            ],
        );
        let paths: [&[usize]; 5] = [&[], &[0], &[0, 0], &[1], &[1, 0]];
        let tree = Tree {
            root: &root,
            scope: &[1],
        };
        let select = |selector: &str| -> Vec<&str> {
            let list = parse(selector).unwrap();
            paths
                .iter()
                .filter(|path| matches(&tree, path, &list))
                .map(|path| tree.container(path).unwrap().str_id.as_deref().unwrap())
                .collect()
        };
        assert_eq!(select("div.album#card"), ["card"]);
        assert_eq!(select(".album.wide"), ["card"]);
        assert_eq!(select(".grid .label"), ["title"]);
        assert_eq!(select(".grid > .label"), Vec::<&str>::new());
        assert_eq!(select("#root > .album"), ["card", "other"]);
        assert_eq!(select("#title, #deep"), ["title", "deep"]);
        assert_eq!(select("[data-kind]"), ["card"]);
        assert_eq!(select("[data-kind='lp'] > *"), ["title"]);
        assert_eq!(select("[data-kind=ep]"), Vec::<&str>::new());
        assert_eq!(select(":scope > div"), ["deep"]);
        assert_eq!(select("> div"), ["deep"]);
        for bad in [
            "",
            "div:hover",
            "a + b",
            "a ~ b",
            ".",
            "#a#b",
            "a >",
            "[x=y",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }
}
