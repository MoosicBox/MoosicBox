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
}

impl ElementKind {
    /// The kind of `element`, if apps can give it default styles.
    #[must_use]
    pub const fn of(element: &Element) -> Option<Self> {
        match element {
            Element::Anchor { .. } => Some(Self::Anchor),
            Element::Heading { .. } => Some(Self::Heading),
            Element::UnorderedList | Element::OrderedList => Some(Self::List),
            _ => None,
        }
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
        if self.kinds.values().all(|kind| kind.style.is_none()) {
            return;
        }
        self.apply_styles(container);
    }

    /// Fills in the default styles `container` (but not its descendants)
    /// leaves unset.
    pub fn apply_to_node(&self, container: &mut Container) {
        if let Some(style) =
            ElementKind::of(&container.element).and_then(|kind| self.style_of(kind))
        {
            container.fill_unset_style(style);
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
