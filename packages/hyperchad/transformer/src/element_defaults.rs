//! Default styles an app gives each kind of element.
//!
//! HyperChad is semantic: an element with no authored style looks however its
//! renderer's target natively draws it, such as a browser's blue underlined
//! links or egui's list bullets. With no [`ElementDefaults`], every renderer
//! keeps that native look.
//!
//! An app that wants one look on every renderer declares it once:
//! [`ElementDefaults::plain`] drops a kind's native chrome everywhere, and
//! [`ElementDefaults::style`] fills in the styles an element of that kind
//! leaves unset. Each renderer applies them its own way, the way it applies
//! responsive triggers.

use alloc::collections::BTreeMap;

use crate::{Container, Element};

/// A kind of element an app can give default styles.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ElementKind {
    /// Links (`anchor`).
    Anchor,
    /// Headings (`h1` to `h6`).
    Heading,
    /// Ordered and unordered lists (`ul`, `ol`).
    List,
    /// Fields people type in or pick from: text and password inputs,
    /// textareas and selects.
    TextField,
}

impl ElementKind {
    /// The kind of `element`, if apps can give it default styles.
    #[must_use]
    pub const fn of(element: &Element) -> Option<Self> {
        match element {
            Element::Anchor { .. } => Some(Self::Anchor),
            Element::Heading { .. } => Some(Self::Heading),
            Element::UnorderedList | Element::OrderedList => Some(Self::List),
            Element::Input {
                input: crate::Input::Text { .. } | crate::Input::Password { .. },
                ..
            }
            | Element::Textarea { .. }
            | Element::Select { .. } => Some(Self::TextField),
            _ => None,
        }
    }
}

/// What a plain [`ElementKind::TextField`] authors: no padding or border.
fn plain_field() -> Container {
    let zero = Some(crate::Number::Integer(0));
    let none = Some((
        hyperchad_color::Color {
            r: 0,
            g: 0,
            b: 0,
            a: Some(0),
        },
        crate::Number::Integer(0),
    ));
    Container {
        padding_left: zero.clone(),
        padding_right: zero.clone(),
        padding_top: zero.clone(),
        padding_bottom: zero,
        border_left: none.clone(),
        border_right: none.clone(),
        border_top: none.clone(),
        border_bottom: none,
        ..Default::default()
    }
}

/// What an app sets for one [`ElementKind`].
#[derive(Clone, Debug, Default, PartialEq)]
struct KindDefaults {
    plain: bool,
    style: Option<Container>,
}

/// The default styles an app gives each [`ElementKind`].
///
/// Empty by default, which keeps every renderer's native look.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElementDefaults {
    kinds: BTreeMap<ElementKind, KindDefaults>,
}

impl ElementDefaults {
    /// No defaults: every renderer keeps its native look.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            kinds: BTreeMap::new(),
        }
    }

    /// Drops the native chrome renderers give `kind`:
    ///
    /// * [`ElementKind::Anchor`]: no link color or underline; a link's text
    ///   looks like the text around it.
    /// * [`ElementKind::Heading`]: no native size, weight or margins; a
    ///   heading's text looks like the text around it.
    /// * [`ElementKind::List`]: no item markers, indent or margins.
    /// * [`ElementKind::TextField`]: no native fill, border or padding; a
    ///   field's text looks like the text around it.
    ///
    /// Styles set with [`Self::style`] and authored on the element still apply.
    #[must_use]
    pub fn plain(mut self, kind: ElementKind) -> Self {
        self.kinds.entry(kind).or_default().plain = true;
        self
    }

    /// Gives every element of `kind` the styles authored on the first
    /// container of `template` (such as `container! { anchor color=#fff }`),
    /// wherever the element doesn't author its own.
    #[must_use]
    pub fn style(
        mut self,
        kind: ElementKind,
        template: impl IntoIterator<Item = Container>,
    ) -> Self {
        self.kinds.entry(kind).or_default().style = template.into_iter().next();
        self
    }

    /// Whether no kind has defaults, so every renderer keeps its native look.
    #[must_use]
    #[allow(
        clippy::missing_const_for_fn,
        reason = "BTreeMap::is_empty is only const on nightly"
    )]
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// Whether `kind` drops its native chrome (see [`Self::plain`]).
    #[must_use]
    pub fn is_plain(&self, kind: ElementKind) -> bool {
        self.kinds.get(&kind).is_some_and(|kind| kind.plain)
    }

    /// The default styles of `kind` (see [`Self::style`]).
    #[must_use]
    pub fn style_of(&self, kind: ElementKind) -> Option<&Container> {
        self.kinds.get(&kind).and_then(|kind| kind.style.as_ref())
    }

    /// The kinds with defaults, with whether each is plain and its styles.
    pub fn iter(&self) -> impl Iterator<Item = (ElementKind, bool, Option<&Container>)> {
        self.kinds
            .iter()
            .map(|(kind, defaults)| (*kind, defaults.plain, defaults.style.as_ref()))
    }

    /// Fills in the default styles `container` and its descendants leave
    /// unset, for renderers that draw the container tree themselves.
    pub fn apply(&self, container: &mut Container) {
        if self.changes_nodes() {
            self.apply_styles(container);
        }
    }

    /// Whether [`Self::apply_to_node`] changes any node: a kind has styles,
    /// or fields are plain.
    #[must_use]
    pub fn changes_nodes(&self) -> bool {
        self.is_plain(ElementKind::TextField)
            || self.kinds.values().any(|kind| kind.style.is_some())
    }

    /// Fills in the default styles `container` (but not its descendants)
    /// leaves unset.
    pub fn apply_to_node(&self, container: &mut Container) {
        if let Some(style) =
            ElementKind::of(&container.element).and_then(|kind| self.style_of(kind))
        {
            container.fill_unset_style(style);
        }
        // A plain field authors no padding or border, so no renderer adds
        // its native ones
        if self.is_plain(ElementKind::TextField)
            && ElementKind::of(&container.element) == Some(ElementKind::TextField)
        {
            container.fill_unset_style(&plain_field());
        }
    }

    fn apply_styles(&self, container: &mut Container) {
        self.apply_to_node(container);
        for child in &mut container.children {
            self.apply_styles(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::TextDecorationLine;
    use crate::{HeaderSize, TextDecoration};
    use hyperchad_color::Color;

    fn anchor(children: Vec<Container>) -> Container {
        Container {
            element: Element::Anchor {
                target: None,
                href: None,
            },
            children,
            ..Default::default()
        }
    }

    #[test]
    fn no_defaults_keep_native_look() {
        let defaults = ElementDefaults::new();
        let mut container = anchor(vec![]);
        defaults.apply(&mut container);

        assert!(defaults.is_empty());
        assert!(!defaults.is_plain(ElementKind::Anchor));
        assert_eq!(container, anchor(vec![]));
    }

    #[test]
    fn styles_fill_only_what_elements_leave_unset() {
        let white = Color::from_hex("#fff");
        let red = Color::from_hex("#f00");
        let defaults = ElementDefaults::new().style(
            ElementKind::Anchor,
            [Container {
                color: Some(white),
                text_decoration: Some(TextDecoration {
                    line: vec![TextDecorationLine::None],
                    ..Default::default()
                }),
                ..Default::default()
            }],
        );
        let mut nested = anchor(vec![]);
        nested.color = Some(red);
        let mut container = Container {
            children: vec![anchor(vec![]), nested],
            ..Default::default()
        };

        defaults.apply(&mut container);

        assert_eq!(container.color, None, "only anchors get anchor defaults");
        assert_eq!(container.children[0].color, Some(white));
        assert_eq!(container.children[1].color, Some(red), "authored wins");
        assert!(container.children[1].text_decoration.is_some());
    }

    #[test]
    fn plain_fields_author_no_padding_or_border() {
        let field = || Container {
            element: Element::Input {
                input: crate::Input::Text {
                    value: None,
                    placeholder: None,
                },
                name: None,
                autofocus: None,
            },
            ..Default::default()
        };
        let mut padded = field();
        padded.padding_left = Some(crate::Number::Integer(8));
        let mut root = Container {
            children: vec![field(), padded],
            ..Default::default()
        };

        ElementDefaults::new()
            .plain(ElementKind::TextField)
            .apply(&mut root);

        assert_eq!(
            root.children[0].padding_top,
            Some(crate::Number::Integer(0))
        );
        assert!(root.children[0].border_bottom.is_some());
        assert_eq!(
            root.children[1].padding_left,
            Some(crate::Number::Integer(8)),
            "authored wins"
        );
        assert_eq!(root.padding_top, None, "only fields are plain fields");
    }

    #[test]
    fn plain_is_per_kind() {
        let defaults = ElementDefaults::new().plain(ElementKind::List);

        assert!(defaults.is_plain(ElementKind::List));
        assert!(!defaults.is_plain(ElementKind::Anchor));
        assert_eq!(
            ElementKind::of(&Element::OrderedList),
            Some(ElementKind::List)
        );
        assert_eq!(
            ElementKind::of(&Element::Heading {
                size: HeaderSize::H2
            }),
            Some(ElementKind::Heading)
        );
        assert_eq!(ElementKind::of(&Element::Div), None);
    }
}
