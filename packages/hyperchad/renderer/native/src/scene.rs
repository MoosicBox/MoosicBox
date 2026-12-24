//! Describes the laid-out document to a platform toolkit as protocol frames.
//!
//! [`SceneBuilder::build`] turns the calculated roots and their geometry into the
//! tree a toolkit should show; [`SceneBuilder::frame`] diffs it against the tree
//! the toolkit already has and returns the patches between them.
//!
//! Geometry must be projected without scroll offsets: toolkits scroll natively,
//! so every rect is relative to its parent's border box as laid out.
//!
//! Known gaps: `position: fixed` and `sticky` nodes inside a scroll container
//! scroll with it, and canvases and file inputs are drawn as empty boxes.

use std::collections::BTreeMap;

use hyperchad_renderer_native_protocol::{
    self as protocol, BorderSide, Content, Control, Frame, Image, ImageFit, Node, NodeData, NodeId,
    Patch, Rect, Scroll, ScrollAxes, Style, Text, TextAlign, TextFieldKind, TextWrap,
};
use hyperchad_transformer::{
    Container, Element, Input,
    layout::font::{TextFontWeight, resolve_text_weight},
    models::{self, LayoutOverflow, TextDecorationLine, TextOverflow, Visibility, WhiteSpace},
};

use crate::document::ElementKey;
use crate::geometry::{GeometrySnapshot, NodeGeometry};

/// The weight a toolkit draws when the app sets none.
const DEFAULT_WEIGHT: u16 = 400;
/// The font size a toolkit draws when layout left none.
const DEFAULT_FONT_SIZE: f32 = 14.0;

/// The tree a toolkit should show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneTree {
    roots: Vec<NodeId>,
    nodes: BTreeMap<NodeId, SceneTreeNode>,
    background: Option<protocol::Color>,
    title: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct SceneTreeNode {
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    node: Node,
}

impl SceneTree {
    /// The number of nodes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether node `id` scrolls.
    #[must_use]
    pub fn scrolls(&self, id: NodeId) -> bool {
        self.nodes
            .get(&id)
            .is_some_and(|node| node.node.data.scroll.is_some())
    }

    /// Whether the tree has no nodes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// A node.
    #[must_use]
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id).map(|node| &node.node)
    }
}

/// Text style inherited down the tree, as a browser inherits it.
#[derive(Clone, Debug, Default)]
struct Inherited {
    size: Option<f32>,
    color: Option<hyperchad_color::Color>,
    families: Option<Vec<String>>,
    weight: Option<TextFontWeight>,
    decoration: Vec<TextDecorationLine>,
    align: Option<models::TextAlign>,
    white_space: Option<WhiteSpace>,
}

impl Inherited {
    fn resolve(&self, node: &Container) -> Self {
        let weight = node.font_weight.map_or(self.weight, |authored| {
            resolve_text_weight(
                authored,
                self.weight.unwrap_or(TextFontWeight::CompatibilityDefault),
                Some(DEFAULT_WEIGHT),
            )
            .ok()
        });
        Self {
            size: node.calculated_font_size.or(self.size),
            color: node.color.or(self.color),
            families: node.font_family.clone().or_else(|| self.families.clone()),
            weight,
            decoration: node
                .text_decoration
                .as_ref()
                .map_or_else(|| self.decoration.clone(), |d| d.line.clone()),
            align: node.text_align.or(self.align),
            white_space: node.white_space.or(self.white_space),
        }
    }

    fn text(&self, content: String, wrap: TextWrap) -> Text {
        Text {
            content,
            families: self.families.clone().unwrap_or_default(),
            size: self.size.unwrap_or(DEFAULT_FONT_SIZE),
            weight: match self.weight {
                Some(TextFontWeight::Absolute(weight)) => weight,
                Some(TextFontWeight::CompatibilityDefault) | None => DEFAULT_WEIGHT,
            },
            italic: false,
            color: self.color.map_or(
                protocol::Color {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 255,
                },
                color,
            ),
            line_height: None,
            align: match self.align {
                Some(models::TextAlign::Center) => TextAlign::Center,
                Some(models::TextAlign::End) => TextAlign::End,
                Some(models::TextAlign::Justify) => TextAlign::Justify,
                Some(models::TextAlign::Start) | None => TextAlign::Start,
            },
            wrap,
            underline: self.decoration.contains(&TextDecorationLine::Underline),
            strikethrough: self.decoration.contains(&TextDecorationLine::LineThrough),
        }
    }
}

const fn color(color: hyperchad_color::Color) -> protocol::Color {
    protocol::Color {
        r: color.r,
        g: color.g,
        b: color.b,
        a: match color.a {
            Some(a) => a,
            None => 255,
        },
    }
}

fn side(border: Option<(hyperchad_color::Color, f32)>) -> BorderSide {
    border.map_or_else(BorderSide::default, |(c, width)| BorderSide {
        width,
        color: color(c),
    })
}

/// Whether an axis scrolls: always for `scroll`, and for `auto` while its content
/// reaches past it (`max` is how far it can scroll).
fn scrolls(overflow: LayoutOverflow, max: f32) -> bool {
    overflow == LayoutOverflow::Scroll || (overflow == LayoutOverflow::Auto && max > 0.0)
}

const fn clips(overflow: LayoutOverflow) -> bool {
    matches!(
        overflow,
        LayoutOverflow::Scroll | LayoutOverflow::Auto | LayoutOverflow::Hidden
    )
}

fn style(node: &Container, geometry: &NodeGeometry<ElementKey>) -> Style {
    Style {
        background: node.background.map(color),
        borders: [
            side(node.calculated_border_top),
            side(node.calculated_border_right),
            side(node.calculated_border_bottom),
            side(node.calculated_border_left),
        ],
        radii: [
            node.calculated_border_top_left_radius.unwrap_or(0.0),
            node.calculated_border_top_right_radius.unwrap_or(0.0),
            node.calculated_border_bottom_right_radius.unwrap_or(0.0),
            node.calculated_border_bottom_left_radius.unwrap_or(0.0),
        ],
        padding: [
            node.calculated_padding_top.unwrap_or(0.0),
            node.calculated_padding_right.unwrap_or(0.0),
            node.calculated_padding_bottom.unwrap_or(0.0),
            node.calculated_padding_left.unwrap_or(0.0),
        ],
        opacity: node.calculated_opacity.unwrap_or(1.0).clamp(0.0, 1.0),
        visible: geometry.visible && node.visibility != Some(Visibility::Hidden),
        clip: clips(node.overflow_x) || clips(node.overflow_y),
    }
}

fn wrap(node: &Container, inherited: &Inherited) -> TextWrap {
    match inherited.white_space {
        Some(WhiteSpace::Preserve) => TextWrap::NoWrap,
        _ if node.text_overflow == Some(TextOverflow::Ellipsis) => TextWrap::Ellipsis,
        _ => TextWrap::Wrap,
    }
}

/// The labels of a select's options, and which one is chosen.
fn options(node: &Container, selected: Option<&str>) -> (Vec<String>, Option<u32>) {
    let mut labels = Vec::new();
    let mut chosen = None;
    for option in &node.children {
        let Element::Option { value, .. } = &option.element else {
            continue;
        };
        let label = text_of(option);
        let value = value.clone().unwrap_or_else(|| label.clone());
        if selected == Some(value.as_str()) {
            chosen = u32::try_from(labels.len()).ok();
        }
        labels.push(label);
    }
    (labels, chosen)
}

/// The text a node holds, concatenated in document order.
fn text_of(node: &Container) -> String {
    match &node.element {
        Element::Raw { value } | Element::Text { value } => value.clone(),
        _ => node.children.iter().map(text_of).collect(),
    }
}

/// Collapses runs of whitespace to one space, as HTML does, unless `policy`
/// preserves it. Text is measured and drawn after this, so both see one string.
#[must_use]
pub fn normalize_whitespace(text: &str, policy: WhiteSpace) -> String {
    match policy {
        WhiteSpace::Preserve | WhiteSpace::PreserveWrap => text.to_owned(),
        WhiteSpace::Normal => {
            let mut result = String::with_capacity(text.len());
            let mut previous_space = false;
            for character in text.chars() {
                let space = matches!(character, ' ' | '\t' | '\n' | '\r' | '\u{000c}');
                if !space || !previous_space {
                    result.push(if space { ' ' } else { character });
                }
                previous_space = space;
            }
            result
        }
    }
}

/// What `node` shows: for a canvas, what the app drew on it (by its id).
fn node_content(
    node: &Container,
    inherited: &Inherited,
    canvases: &crate::canvas::Canvases,
) -> Content {
    match node.element {
        Element::Canvas => Content::Canvas(
            node.str_id
                .as_deref()
                .and_then(|id| canvases.ops(id))
                .unwrap_or_default(),
        ),
        _ => content(node, inherited),
    }
}

fn content(node: &Container, inherited: &Inherited) -> Content {
    match &node.element {
        Element::Raw { value } | Element::Text { value } => Content::Text(inherited.text(
            normalize_whitespace(value, inherited.white_space.unwrap_or_default()),
            wrap(node, inherited),
        )),
        Element::Image {
            source, alt, fit, ..
        } => source.as_ref().map_or(Content::None, |source| {
            Content::Image(Image {
                source: source.clone(),
                fit: match fit {
                    Some(models::ImageFit::Contain) => ImageFit::Contain,
                    Some(models::ImageFit::Cover) => ImageFit::Cover,
                    Some(models::ImageFit::None) => ImageFit::None,
                    Some(models::ImageFit::Fill | models::ImageFit::Default) | None => {
                        ImageFit::Fill
                    }
                },
                alt: alt.clone(),
            })
        }),
        Element::Button { .. } => Content::Control(Control::Button { enabled: true }),
        Element::Anchor {
            href: Some(href), ..
        } => Content::Control(Control::Link { href: href.clone() }),
        Element::Input { input, .. } => match input {
            Input::Text { value, placeholder } | Input::Password { value, placeholder } => {
                Content::Control(Control::TextField {
                    kind: if matches!(input, Input::Password { .. }) {
                        TextFieldKind::Password
                    } else {
                        TextFieldKind::Text
                    },
                    value: value.clone().unwrap_or_default(),
                    placeholder: placeholder.clone(),
                    enabled: true,
                    text: inherited.text(String::new(), TextWrap::NoWrap),
                })
            }
            Input::Checkbox { checked } => Content::Control(Control::Checkbox {
                checked: checked.unwrap_or(false),
                enabled: true,
            }),
            Input::File | Input::Hidden { .. } => Content::None,
        },
        Element::Textarea {
            value, placeholder, ..
        } => Content::Control(Control::TextField {
            kind: TextFieldKind::Multiline,
            value: value.clone(),
            placeholder: placeholder.clone(),
            enabled: true,
            text: inherited.text(String::new(), TextWrap::Wrap),
        }),
        Element::Select {
            selected, disabled, ..
        } => {
            let (labels, chosen) = options(node, selected.as_deref());
            let label = chosen
                .and_then(|index| labels.get(index as usize))
                .cloned()
                .unwrap_or_default();
            Content::Control(Control::Select {
                options: labels,
                selected: chosen,
                enabled: *disabled != Some(true),
                text: inherited.text(label, TextWrap::NoWrap),
            })
        }
        _ => Content::None,
    }
}

/// Whether a tap fires `route`: one fired by clicks (htmx's default), or one
/// fired when revealed, which a tap retries ("load more"). A route fired on
/// load, input or an event doesn't make its box tappable.
pub(crate) fn tap_fires(route: &hyperchad_transformer::models::Route) -> bool {
    matches!(route.trigger_event(), None | Some("click" | "revealed"))
}

/// Whether the runtime handles taps on a node itself.
fn interactive(node: &Container) -> bool {
    node.route.as_ref().is_some_and(tap_fires)
        || !node.actions.is_empty()
        || matches!(
            node.element,
            Element::Button { .. }
                | Element::Anchor { .. }
                | Element::Summary
                | Element::Details { .. }
        )
}

/// Whether `a` and `b` are the same kind of content (and of control), which a
/// toolkit shows with the same kind of view.
fn same_kind(a: &Content, b: &Content) -> bool {
    match (a, b) {
        (Content::Control(a), Content::Control(b)) => {
            core::mem::discriminant(a) == core::mem::discriminant(b)
        }
        _ => core::mem::discriminant(a) == core::mem::discriminant(b),
    }
}

fn relative(rect: emath::Rect, parent: Option<emath::Rect>) -> Rect {
    let origin = parent.map_or(emath::Pos2::ZERO, |parent| parent.min);
    Rect {
        x: rect.min.x - origin.x,
        y: rect.min.y - origin.y,
        width: rect.width(),
        height: rect.height(),
    }
}

/// Builds scene trees and the frames between them, keeping node ids stable.
#[derive(Debug, Default)]
pub struct SceneBuilder {
    ids: BTreeMap<ElementKey, NodeId>,
    keys: BTreeMap<NodeId, ElementKey>,
    next_id: u64,
    current: SceneTree,
    revision: u64,
    sent: bool,
    canvases: crate::canvas::Canvases,
    reused: Vec<NodeId>,
}

impl SceneBuilder {
    /// A builder whose toolkit has no tree yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The element a node shows.
    #[must_use]
    pub fn key(&self, id: NodeId) -> Option<ElementKey> {
        self.keys.get(&id).copied()
    }

    /// The node showing an element, if the toolkit has one.
    #[must_use]
    pub fn id(&self, key: ElementKey) -> Option<NodeId> {
        self.ids.get(&key).copied()
    }

    /// The nodes the last [`Self::build`] gave to new elements: the toolkit's
    /// views for them keep what they had, such as a scroll offset, until told
    /// otherwise.
    #[must_use]
    pub fn reused(&self) -> &[NodeId] {
        &self.reused
    }

    /// What the app drew on each canvas, which the next tree shows.
    pub const fn canvases_mut(&mut self) -> &mut crate::canvas::Canvases {
        &mut self.canvases
    }

    /// The revision of the last frame produced.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The tree the toolkit has after the last frame.
    #[must_use]
    pub const fn current(&self) -> &SceneTree {
        &self.current
    }

    /// The node showing `key`: its own, or else the node the toolkit
    /// shows at the same place, when that node's element is gone and
    /// showed the same kind of content. A swap that replaces a page
    /// with a nearly identical one (most of them) gives every element
    /// a new key; reusing the toolkit's nodes for them turns what
    /// would rebuild every view into updates of the few that changed.
    /// Fields keep their own nodes.
    fn node_for(
        &mut self,
        key: ElementKey,
        parent: Option<NodeId>,
        tree: &SceneTree,
        geometry: &GeometrySnapshot<ElementKey>,
        content: &Content,
    ) -> NodeId {
        if let Some(id) = self.ids.get(&key) {
            return *id;
        }
        let current = &self.current;
        // The node at this place in the toolkit's tree: the one after those
        // already built under the same parent.
        let (siblings, built) = parent.map_or(
            (Some(current.roots.as_slice()), tree.roots.len()),
            |parent| {
                (
                    current
                        .nodes
                        .get(&parent)
                        .map(|node| node.children.as_slice()),
                    tree.nodes
                        .get(&parent)
                        .map_or(0, |node| node.children.len()),
                )
            },
        );
        // A field's toolkit view holds what the user entered, which
        // mustn't show up in another field.
        if matches!(
            content,
            Content::Control(
                Control::TextField { .. } | Control::Checkbox { .. } | Control::Select { .. }
            )
        ) {
            return self.allocate(key);
        }
        let reusable = siblings
            .and_then(|siblings| siblings.get(built))
            .copied()
            .filter(|candidate| {
                !tree.nodes.contains_key(candidate)
                    && self.keys.get(candidate).is_some_and(|old| {
                        geometry.node(*old).is_none()
                            && current
                                .nodes
                                .get(candidate)
                                .is_some_and(|node| same_kind(&node.node.data.content, content))
                    })
            });
        let Some(id) = reusable else {
            return self.allocate(key);
        };
        if let Some(old) = self.keys.insert(id, key) {
            self.ids.remove(&old);
        }
        self.ids.insert(key, id);
        self.reused.push(id);
        id
    }

    fn allocate(&mut self, key: ElementKey) -> NodeId {
        self.next_id += 1;
        let id = NodeId(self.next_id);
        self.ids.insert(key, id);
        self.keys.insert(id, key);
        id
    }

    /// The tree a toolkit should show for `roots`, laid out and projected into
    /// `geometry` without scroll offsets. `key` names the element at a path of
    /// child indices from the roots.
    #[allow(clippy::too_many_lines)]
    pub fn build(
        &mut self,
        roots: &[Container],
        geometry: &GeometrySnapshot<ElementKey>,
        key: impl Fn(&[usize]) -> Option<ElementKey>,
        background: Option<hyperchad_color::Color>,
        title: Option<String>,
    ) -> SceneTree {
        struct Walk<'a, F> {
            builder: &'a mut SceneBuilder,
            geometry: &'a GeometrySnapshot<ElementKey>,
            key: F,
            tree: SceneTree,
        }

        impl<F: Fn(&[usize]) -> Option<ElementKey>> Walk<'_, F> {
            fn visit(
                &mut self,
                node: &Container,
                path: &mut Vec<usize>,
                parent: Option<(NodeId, emath::Rect)>,
                inherited: &Inherited,
            ) {
                // Hidden nodes take no space and have no geometry; a select's
                // options are part of its control.
                if node.hidden == Some(true) || matches!(node.element, Element::Option { .. }) {
                    return;
                }
                let Some(key) = (self.key)(path) else {
                    return;
                };
                let Some(geometry) = self.geometry.node(key) else {
                    return;
                };
                let inherited = inherited.resolve(node);
                // `scroll` always scrolls; `auto` only while its content overflows,
                // so a page that fits never nests its inner scrollers in its own.
                let axes = ScrollAxes {
                    x: scrolls(node.overflow_x, geometry.scroll_max.x),
                    y: scrolls(node.overflow_y, geometry.scroll_max.y),
                };
                let scroll = (axes.x || axes.y).then(|| Scroll {
                    axes,
                    content_width: geometry.scroll_extent.width(),
                    content_height: geometry.scroll_extent.height(),
                });
                let data = NodeData {
                    style: style(node, geometry),
                    content: node_content(node, &inherited, &self.builder.canvases),
                    scroll,
                    interactive: interactive(node),
                };
                let id = self.builder.node_for(
                    key,
                    parent.map(|(id, _)| id),
                    &self.tree,
                    self.geometry,
                    &data.content,
                );
                let border_box = geometry.border_box;
                let rect = relative(border_box, parent.map(|(_, rect)| rect));
                let parent_id = parent.map(|(id, _)| id);
                match parent_id {
                    Some(parent) => {
                        if let Some(parent) = self.tree.nodes.get_mut(&parent) {
                            parent.children.push(id);
                        }
                    }
                    None => self.tree.roots.push(id),
                }
                self.tree.nodes.insert(
                    id,
                    SceneTreeNode {
                        parent: parent_id,
                        children: Vec::new(),
                        node: Node { rect, data },
                    },
                );
                // A control draws its own label; its children are its content.
                if matches!(
                    node.element,
                    Element::Select { .. } | Element::Textarea { .. }
                ) {
                    return;
                }
                for (index, child) in node.children.iter().enumerate() {
                    path.push(index);
                    self.visit(child, path, Some((id, border_box)), &inherited);
                    path.pop();
                }
            }
        }

        self.reused.clear();
        let mut walk = Walk {
            builder: self,
            geometry,
            key,
            tree: SceneTree {
                // Without an app background, the page's paints the whole window,
                // as CSS's root (then body) background paints the canvas.
                background: background
                    .or_else(|| {
                        roots.first().and_then(|root| {
                            root.background
                                .or_else(|| root.children.first().and_then(|body| body.background))
                        })
                    })
                    .map(color),
                title,
                ..SceneTree::default()
            },
        };
        let mut path = Vec::new();
        for (index, root) in roots.iter().enumerate() {
            path.push(index);
            walk.visit(root, &mut path, None, &Inherited::default());
            path.pop();
        }
        let tree = walk.tree;
        self.ids.retain(|_, id| tree.nodes.contains_key(id));
        self.keys.retain(|id, _| tree.nodes.contains_key(id));
        tree
    }

    /// The frame that takes the toolkit from its current tree to `next`, or
    /// `None` if nothing changed. The first frame, and the first after
    /// [`Self::reset`], rebuilds the toolkit's tree from nothing.
    pub fn frame(&mut self, next: SceneTree) -> Option<Frame> {
        let reset = !self.sent;
        let patches = if reset {
            diff(&SceneTree::default(), &next)
        } else {
            diff(&self.current, &next)
        };
        if !reset && patches.is_empty() {
            return None;
        }
        let base = self.revision;
        self.revision += 1;
        self.current = next;
        self.sent = true;
        Some(Frame {
            base,
            revision: self.revision,
            reset,
            patches,
        })
    }

    /// A frame of `patches` that leave the tree as it is, such as focus and
    /// scroll changes.
    pub const fn patch_frame(&mut self, patches: Vec<Patch>) -> Frame {
        let base = self.revision;
        self.revision += 1;
        Frame {
            base,
            revision: self.revision,
            reset: false,
            patches,
        }
    }

    /// Makes the next frame rebuild the toolkit's tree, as when it lost track of
    /// a revision and asked for a reset.
    pub const fn reset(&mut self) {
        self.sent = false;
    }
}

/// Where each surviving node's parent is in the toolkit, and the toolkit's sibling
/// lists, as the patches so far leave them.
type Placement = (
    BTreeMap<NodeId, Option<NodeId>>,
    BTreeMap<Option<NodeId>, Vec<NodeId>>,
);

/// Pushes the patches that remove what `new` no longer has, keeping survivors.
fn remove(old: &SceneTree, new: &SceneTree, patches: &mut Vec<Patch>) -> Placement {
    // Where each surviving node is in the toolkit, as the patches so far leave it.
    let mut parents: BTreeMap<NodeId, Option<NodeId>> = old
        .nodes
        .iter()
        .filter(|(id, _)| new.nodes.contains_key(id))
        .map(|(id, node)| (*id, node.parent))
        .collect();
    let mut roots: Vec<NodeId> = old
        .roots
        .iter()
        .copied()
        .filter(|id| new.nodes.contains_key(id))
        .collect();
    // A survivor whose parent is removed would go with it: move it out first, to
    // the end of the toolkit's roots (which still include the removed ones).
    let mut rescued = 0;
    for (id, parent) in &mut parents {
        if parent.is_some_and(|p| !new.nodes.contains_key(&p)) {
            patches.push(Patch::Move {
                id: *id,
                parent: None,
                index: u32::try_from(old.roots.len() + rescued).unwrap_or(u32::MAX),
            });
            rescued += 1;
            roots.push(*id);
            *parent = None;
        }
    }
    // Remove the highest node of every removed subtree; its descendants go with it.
    for (id, node) in &old.nodes {
        let removed = !new.nodes.contains_key(id);
        let parent_removed = node.parent.is_some_and(|p| !new.nodes.contains_key(&p));
        if removed && !parent_removed {
            patches.push(Patch::Remove { id: *id });
        }
    }
    // The toolkit's sibling lists as the patches so far leave them.
    let mut siblings: BTreeMap<Option<NodeId>, Vec<NodeId>> = BTreeMap::new();
    siblings.insert(None, roots);
    for (id, node) in &old.nodes {
        if new.nodes.contains_key(id) {
            siblings.insert(
                Some(*id),
                node.children
                    .iter()
                    .copied()
                    .filter(|child| new.nodes.contains_key(child))
                    .collect(),
            );
        }
    }
    (parents, siblings)
}

/// The patches from `old` to `new`, valid in order against `old`.
fn diff(old: &SceneTree, new: &SceneTree) -> Vec<Patch> {
    let mut patches = Vec::new();
    if old.background != new.background || (old.nodes.is_empty() && new.background.is_some()) {
        patches.push(Patch::SetBackground {
            color: new.background,
        });
    }
    if old.title != new.title {
        patches.push(Patch::SetTitle {
            title: new.title.clone(),
        });
    }
    let (mut parents, mut siblings) = remove(old, new, &mut patches);
    let mut stack: Vec<(Option<NodeId>, &[NodeId])> = vec![(None, &new.roots)];
    while let Some((parent, children)) = stack.pop() {
        for (index, id) in children.iter().enumerate() {
            let Some(node) = new.nodes.get(id) else {
                continue;
            };
            let index_u32 = u32::try_from(index).unwrap_or(u32::MAX);
            match old.nodes.get(id) {
                None => {
                    patches.push(Patch::Insert {
                        id: *id,
                        parent,
                        index: index_u32,
                        node: node.node.clone(),
                    });
                    let list = siblings.entry(parent).or_default();
                    list.insert(index.min(list.len()), *id);
                    siblings.insert(Some(*id), Vec::new());
                }
                Some(previous) => {
                    let current = parents.get(id).copied().flatten();
                    let in_place = current == parent
                        && siblings.get(&parent).and_then(|list| list.get(index)) == Some(id);
                    if !in_place {
                        patches.push(Patch::Move {
                            id: *id,
                            parent,
                            index: index_u32,
                        });
                        parents.insert(*id, parent);
                        if let Some(list) = siblings.get_mut(&current) {
                            list.retain(|sibling| sibling != id);
                        }
                        let list = siblings.entry(parent).or_default();
                        list.retain(|sibling| sibling != id);
                        list.insert(index.min(list.len()), *id);
                    }
                    if previous.node.data != node.node.data {
                        patches.push(Patch::Update {
                            id: *id,
                            data: node.node.data.clone(),
                        });
                    }
                    if previous.node.rect != node.node.rect {
                        patches.push(Patch::SetRect {
                            id: *id,
                            rect: node.node.rect,
                        });
                    }
                }
            }
        }
        // Children are visited after all of their parent's siblings are placed;
        // reverse so the stack visits them in document order.
        for id in children.iter().rev() {
            if let Some(node) = new.nodes.get(id) {
                stack.push((Some(*id), &node.children));
            }
        }
    }
    patches
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Document, ViewOrigin};
    use crate::geometry::GeometryViewport;
    use hyperchad_renderer::View;
    use hyperchad_renderer_native_protocol::scene::Scene;

    /// Lays `html` out at 400x300 with a fixed-width text measurer.
    fn laid_out(html: &str) -> (Document, Vec<Container>, GeometrySnapshot<ElementKey>) {
        use hyperchad_transformer::layout::{
            Calc as _,
            calc::{Calculator, CalculatorDefaults},
            font::{FontMetrics, FontMetricsBounds, FontMetricsRow, TextMeasureError},
        };
        struct Fixed;
        impl FontMetrics for Fixed {
            fn measure_text(
                &self,
                request: &hyperchad_transformer::layout::font::TextMeasureRequest<'_>,
            ) -> Result<FontMetricsBounds, TextMeasureError> {
                #[allow(clippy::cast_precision_loss)]
                let width = request.text.chars().count() as f32 * 8.0;
                Ok(FontMetricsBounds {
                    rows: vec![FontMetricsRow {
                        width,
                        height: 16.0,
                    }],
                })
            }
        }
        let defaults = CalculatorDefaults {
            font_size: 14.0,
            font_margin_top: 0.0,
            font_margin_bottom: 0.0,
            h1_font_size: 28.0,
            h1_font_margin_top: 0.0,
            h1_font_margin_bottom: 0.0,
            h2_font_size: 21.0,
            h2_font_margin_top: 0.0,
            h2_font_margin_bottom: 0.0,
            h3_font_size: 18.0,
            h3_font_margin_top: 0.0,
            h3_font_margin_bottom: 0.0,
            h4_font_size: 14.0,
            h4_font_margin_top: 0.0,
            h4_font_margin_bottom: 0.0,
            h5_font_size: 12.0,
            h5_font_margin_top: 0.0,
            h5_font_margin_bottom: 0.0,
            h6_font_size: 10.0,
            h6_font_margin_top: 0.0,
            h6_font_margin_bottom: 0.0,
            plain_headings: false,
            plain_lists: false,
        };
        let mut document = Document::new();
        let container: Container = html.parse().unwrap();
        document
            .apply_view(
                View {
                    primary: Some(container),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        let mut roots: Vec<Container> = document.roots().to_vec();
        for root in &mut roots {
            root.calculated_x = Some(0.0);
            root.calculated_y = Some(0.0);
            root.calculated_width = Some(400.0);
            root.calculated_height = Some(300.0);
            Calculator::new(Fixed, defaults).calc(root);
        }
        let paths = crate::scene::tests::paths(&document);
        let geometry = GeometrySnapshot::build_roots(
            &roots,
            GeometryViewport {
                rect: emath::Rect::from_min_size(emath::Pos2::ZERO, emath::vec2(400.0, 300.0)),
                zoom: 1.0,
            },
            1,
            &BTreeMap::new(),
            |path, _| paths.get(path).copied(),
        )
        .unwrap();
        (document, roots, geometry)
    }

    pub(super) fn paths(document: &Document) -> BTreeMap<Vec<usize>, ElementKey> {
        fn collect(
            document: &Document,
            key: ElementKey,
            path: &mut Vec<usize>,
            paths: &mut BTreeMap<Vec<usize>, ElementKey>,
        ) {
            paths.insert(path.clone(), key);
            for (index, child) in document.children(key).into_iter().enumerate() {
                path.push(index);
                collect(document, child, path, paths);
                path.pop();
            }
        }
        let mut paths = BTreeMap::new();
        for (index, key) in document.root_keys().into_iter().enumerate() {
            collect(document, key, &mut vec![index], &mut paths);
        }
        paths
    }

    fn tree(builder: &mut SceneBuilder, html: &str) -> SceneTree {
        let (document, roots, geometry) = laid_out(html);
        let paths = paths(&document);
        builder.build(
            &roots,
            &geometry,
            |path| paths.get(path).copied(),
            None,
            None,
        )
    }

    fn texts(scene: &Scene) -> Vec<String> {
        let mut texts = Vec::new();
        let mut stack: Vec<NodeId> = scene.roots().iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            let node = scene.node(id).unwrap();
            if let Content::Text(text) = &node.data.content {
                texts.push(text.content.clone());
            }
            stack.extend(node.children.iter().rev());
        }
        texts
    }

    #[test]
    fn the_page_background_paints_the_window_unless_the_app_sets_one() {
        let red = protocol::Color {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        };
        // Parsed HTML has a root of its own: the page's first element is its
        // first child, as a view's body is the first child of its root.
        let html = r##"<div sx-background="#ff0000"><span>a</span></div>"##;
        let mut builder = SceneBuilder::new();
        let next = tree(&mut builder, html);
        let frame = builder.frame(next).unwrap();
        let mut scene = Scene::new();
        scene.apply(&frame).unwrap();
        assert_eq!(scene.background(), Some(red));
        // The app's own window background wins.
        let (document, roots, geometry) = laid_out(r##"<div sx-background="#ff0000"></div>"##);
        let paths = paths(&document);
        let blue = hyperchad_color::Color::from_hex("#0000ff");
        let mut builder = SceneBuilder::new();
        let next = builder.build(
            &roots,
            &geometry,
            |path| paths.get(path).copied(),
            Some(blue),
            None,
        );
        let mut scene = Scene::new();
        scene.apply(&builder.frame(next).unwrap()).unwrap();
        assert_eq!(scene.background().map(|color| color.b), Some(255));
    }

    #[test]
    fn the_first_frame_resets_and_builds_the_whole_tree() {
        let mut builder = SceneBuilder::new();
        let next = tree(
            &mut builder,
            r##"<div sx-background="#ff0000" sx-padding="10"><span sx-color="#00ff00">hello</span></div>"##,
        );
        let frame = builder.frame(next).unwrap();
        assert!(frame.reset);
        let mut scene = Scene::new();
        scene.apply(&frame).unwrap();
        assert_eq!(texts(&scene), ["hello"]);
        let styled = scene
            .nodes()
            .values()
            .find(|node| node.data.style.background.is_some())
            .unwrap();
        assert_eq!(
            styled.data.style.background,
            Some(protocol::Color {
                r: 255,
                g: 0,
                b: 0,
                a: 255
            })
        );
        // The text inherits its span's color.
        let text = scene
            .nodes()
            .values()
            .find_map(|node| match &node.data.content {
                Content::Text(text) => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(text.color.g, 255);
    }

    #[test]
    fn an_unchanged_tree_produces_no_frame() {
        let mut builder = SceneBuilder::new();
        let first = tree(&mut builder, "<div><span>same</span></div>");
        builder.frame(first).unwrap();
        let current = builder.current().clone();
        assert!(builder.frame(current).is_none());
    }

    #[test]
    fn rect_and_content_changes_become_set_rect_and_update() {
        let mut builder = SceneBuilder::new();
        let first = tree(&mut builder, "<div><span>a</span></div>");
        let frame = builder.frame(first.clone()).unwrap();
        let mut scene = Scene::new();
        scene.apply(&frame).unwrap();
        let mut next = first;
        let id = *next.roots.first().unwrap();
        next.nodes.get_mut(&id).unwrap().node.rect.width = 123.0;
        next.nodes.get_mut(&id).unwrap().node.data.style.opacity = 0.5;
        let frame = builder.frame(next).unwrap();
        assert!(!frame.reset);
        assert!(
            frame
                .patches
                .iter()
                .any(|patch| matches!(patch, Patch::SetRect { id: patched, .. } if *patched == id))
        );
        assert!(
            frame
                .patches
                .iter()
                .any(|patch| matches!(patch, Patch::Update { id: patched, .. } if *patched == id))
        );
        scene.apply(&frame).unwrap();
        assert_eq!(scene.node(id).unwrap().rect.width, 123.0);
    }

    /// Diffs between arbitrary reorderings, removals and insertions apply cleanly
    /// and leave the toolkit's tree equal to the target.
    #[test]
    fn diffs_reorder_reparent_insert_and_remove_correctly() {
        fn node() -> Node {
            Node {
                rect: Rect::default(),
                data: NodeData {
                    style: Style::default(),
                    content: Content::None,
                    scroll: None,
                    interactive: false,
                },
            }
        }
        fn shaped(spec: &[(u64, Option<u64>)]) -> SceneTree {
            let mut tree = SceneTree::default();
            for (id, parent) in spec {
                let id = NodeId(*id);
                let parent = parent.map(NodeId);
                match parent {
                    Some(parent) => tree.nodes.get_mut(&parent).unwrap().children.push(id),
                    None => tree.roots.push(id),
                }
                tree.nodes.insert(
                    id,
                    SceneTreeNode {
                        parent,
                        children: Vec::new(),
                        node: node(),
                    },
                );
            }
            tree
        }
        let shapes = [
            shaped(&[
                (1, None),
                (2, Some(1)),
                (3, Some(1)),
                (4, Some(1)),
                (5, Some(4)),
            ]),
            shaped(&[
                (1, None),
                (4, Some(1)),
                (3, Some(1)),
                (2, Some(1)),
                (5, Some(2)),
            ]),
            shaped(&[(1, None), (5, Some(1)), (6, Some(5)), (2, Some(6))]),
            shaped(&[(7, None), (1, None), (2, Some(7)), (3, Some(1))]),
            shaped(&[(3, None)]),
            shaped(&[]),
        ];
        for from in &shapes {
            for to in &shapes {
                let mut scene = Scene::new();
                scene
                    .apply(&Frame {
                        base: 0,
                        revision: 1,
                        reset: true,
                        patches: diff(&SceneTree::default(), from),
                    })
                    .unwrap();
                let frame = Frame {
                    base: 1,
                    revision: 2,
                    reset: false,
                    patches: diff(from, to),
                };
                scene
                    .apply(&frame)
                    .unwrap_or_else(|error| panic!("{error}: {from:?} -> {to:?}"));
                let mut expected = Scene::new();
                expected
                    .apply(&Frame {
                        base: 0,
                        revision: 2,
                        reset: true,
                        patches: diff(&SceneTree::default(), to),
                    })
                    .unwrap();
                assert_eq!(scene.roots(), expected.roots());
                assert_eq!(scene.nodes(), expected.nodes(), "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn a_select_shows_its_option_labels_and_the_chosen_one() {
        let option = |value: &str, label: &str| Container {
            element: Element::Option {
                value: Some(value.into()),
                disabled: None,
            },
            children: vec![Container {
                element: Element::Raw {
                    value: label.into(),
                },
                ..Container::default()
            }],
            ..Container::default()
        };
        let select = Container {
            element: Element::Select {
                name: None,
                selected: Some("b".into()),
                multiple: None,
                disabled: None,
                autofocus: None,
            },
            children: vec![option("a", "A"), option("b", "B")],
            ..Container::default()
        };
        let Content::Control(Control::Select {
            options,
            selected,
            enabled,
            text,
        }) = content(&select, &Inherited::default())
        else {
            panic!("not a select");
        };
        assert_eq!(options, ["A", "B"]);
        assert_eq!(selected, Some(1));
        assert!(enabled);
        assert_eq!(text.content, "B");
    }

    #[test]
    fn controls_and_images_map_to_protocol_content() {
        let mut builder = SceneBuilder::new();
        let next = tree(
            &mut builder,
            r#"<div><input type="text" value="hi" placeholder="name" /><input type="checkbox" checked="checked" /><button>Go</button><img src="/logo.png" alt="logo" /></div>"#,
        );
        let contents: Vec<Content> = next
            .nodes
            .values()
            .map(|n| n.node.data.content.clone())
            .collect();
        assert!(contents.iter().any(|c| matches!(c, Content::Control(Control::TextField { value, placeholder: Some(p), .. }) if value == "hi" && p == "name")));
        assert!(
            contents
                .iter()
                .any(|c| matches!(c, Content::Control(Control::Checkbox { checked: true, .. })))
        );
        assert!(
            contents
                .iter()
                .any(|c| matches!(c, Content::Control(Control::Button { .. })))
        );
        assert!(
            contents.iter().any(
                |c| matches!(c, Content::Image(Image { source, .. }) if source == "/logo.png")
            )
        );
    }
}
