//! The reference toolkit tree: applies [`Frame`]s exactly as a toolkit must.
//!
//! Toolkits are tested by applying the same frames to their own tree and to a
//! [`Scene`] and comparing the two. Tests of the runtime use a `Scene` as a
//! headless toolkit.

use std::collections::BTreeMap;

use crate::{Color, Content, Control, Frame, Node, NodeData, NodeId, Patch, Rect};

/// Why a frame could not be applied. The scene is unchanged when this happens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyError {
    /// The frame starts from another revision; the toolkit must request a reset.
    Base {
        /// The scene's revision.
        current: u64,
        /// The frame's base revision.
        base: u64,
    },
    /// A patch names a node that does not exist.
    Unknown(NodeId),
    /// An insert names a node that already exists.
    Duplicate(NodeId),
    /// An insert or move names a position past the end of the siblings.
    Index {
        /// The node being placed.
        id: NodeId,
        /// The requested position.
        index: u32,
    },
    /// A move would place a node inside its own subtree.
    Cycle(NodeId),
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Base { current, base } => {
                write!(f, "frame starts at revision {base}, scene is at {current}")
            }
            Self::Unknown(id) => write!(f, "unknown node {}", id.0),
            Self::Duplicate(id) => write!(f, "node {} already exists", id.0),
            Self::Index { id, index } => write!(f, "node {} placed past the end at {index}", id.0),
            Self::Cycle(id) => write!(f, "node {} moved into its own subtree", id.0),
        }
    }
}

impl std::error::Error for ApplyError {}

/// A node in the scene.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneNode {
    /// Its parent; `None` for a root.
    pub parent: Option<NodeId>,
    /// Its children, in paint order.
    pub children: Vec<NodeId>,
    /// Where it is.
    pub rect: Rect,
    /// Everything else.
    pub data: NodeData,
    /// Its scroll offset, if it is a scroll container.
    pub scroll: (f32, f32),
}

/// A toolkit's tree, without any drawing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    revision: u64,
    roots: Vec<NodeId>,
    nodes: BTreeMap<NodeId, SceneNode>,
    background: Option<Color>,
    title: Option<String>,
    focus: Option<NodeId>,
}

impl Scene {
    /// An empty scene at revision 0.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The revision of the last frame applied.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The root nodes, in paint order.
    #[must_use]
    pub fn roots(&self) -> &[NodeId] {
        &self.roots
    }

    /// A node.
    #[must_use]
    pub fn node(&self, id: NodeId) -> Option<&SceneNode> {
        self.nodes.get(&id)
    }

    /// Every node, by id.
    #[must_use]
    pub const fn nodes(&self) -> &BTreeMap<NodeId, SceneNode> {
        &self.nodes
    }

    /// The window background.
    #[must_use]
    pub const fn background(&self) -> Option<Color> {
        self.background
    }

    /// The window title.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The focused text field.
    #[must_use]
    pub const fn focus(&self) -> Option<NodeId> {
        self.focus
    }

    /// A node's rect in window coordinates: its own rect offset by its ancestors'
    /// positions and scroll offsets.
    #[must_use]
    pub fn window_rect(&self, id: NodeId) -> Option<Rect> {
        let node = self.nodes.get(&id)?;
        let mut rect = node.rect;
        let mut parent = node.parent;
        while let Some(id) = parent {
            let ancestor = self.nodes.get(&id)?;
            rect.x += ancestor.rect.x - ancestor.scroll.0;
            rect.y += ancestor.rect.y - ancestor.scroll.1;
            parent = ancestor.parent;
        }
        Some(rect)
    }

    /// Applies a frame, all of it or none of it.
    ///
    /// # Errors
    ///
    /// * [`ApplyError::Base`] if the frame does not start at this scene's revision
    ///   (a reset frame starts anywhere)
    /// * Another [`ApplyError`] if a patch is invalid for the scene
    pub fn apply(&mut self, frame: &Frame) -> Result<(), ApplyError> {
        if !frame.reset && frame.base != self.revision {
            return Err(ApplyError::Base {
                current: self.revision,
                base: frame.base,
            });
        }
        let mut next = if frame.reset {
            Self::default()
        } else {
            self.clone()
        };
        for patch in &frame.patches {
            next.patch(patch)?;
        }
        next.revision = frame.revision;
        *self = next;
        Ok(())
    }

    fn siblings_mut(&mut self, parent: Option<NodeId>) -> Result<&mut Vec<NodeId>, ApplyError> {
        match parent {
            None => Ok(&mut self.roots),
            Some(id) => self
                .nodes
                .get_mut(&id)
                .map(|node| &mut node.children)
                .ok_or(ApplyError::Unknown(id)),
        }
    }

    fn place(&mut self, id: NodeId, parent: Option<NodeId>, index: u32) -> Result<(), ApplyError> {
        let siblings = self.siblings_mut(parent)?;
        let position = usize::try_from(index).map_err(|_| ApplyError::Index { id, index })?;
        if position > siblings.len() {
            return Err(ApplyError::Index { id, index });
        }
        siblings.insert(position, id);
        Ok(())
    }

    fn detach(&mut self, id: NodeId) -> Result<(), ApplyError> {
        let parent = self.nodes.get(&id).ok_or(ApplyError::Unknown(id))?.parent;
        self.siblings_mut(parent)?.retain(|sibling| *sibling != id);
        Ok(())
    }

    fn remove_subtree(&mut self, id: NodeId) {
        if let Some(node) = self.nodes.remove(&id) {
            if self.focus == Some(id) {
                self.focus = None;
            }
            for child in node.children {
                self.remove_subtree(child);
            }
        }
    }

    fn node_mut(&mut self, id: NodeId) -> Result<&mut SceneNode, ApplyError> {
        self.nodes.get_mut(&id).ok_or(ApplyError::Unknown(id))
    }

    fn patch(&mut self, patch: &Patch) -> Result<(), ApplyError> {
        match patch {
            Patch::Insert {
                id,
                parent,
                index,
                node: Node { rect, data },
            } => {
                if self.nodes.contains_key(id) {
                    return Err(ApplyError::Duplicate(*id));
                }
                self.place(*id, *parent, *index)?;
                self.nodes.insert(
                    *id,
                    SceneNode {
                        parent: *parent,
                        children: Vec::new(),
                        rect: *rect,
                        data: data.clone(),
                        scroll: (0.0, 0.0),
                    },
                );
            }
            Patch::Remove { id } => {
                self.detach(*id)?;
                self.remove_subtree(*id);
            }
            Patch::Move { id, parent, index } => {
                if !self.nodes.contains_key(id) {
                    return Err(ApplyError::Unknown(*id));
                }
                let mut ancestor = *parent;
                while let Some(current) = ancestor {
                    if current == *id {
                        return Err(ApplyError::Cycle(*id));
                    }
                    ancestor = self
                        .nodes
                        .get(&current)
                        .ok_or(ApplyError::Unknown(current))?
                        .parent;
                }
                self.detach(*id)?;
                self.place(*id, *parent, *index)?;
                self.node_mut(*id)?.parent = *parent;
            }
            Patch::Update { id, data } => self.node_mut(*id)?.data = data.clone(),
            Patch::SetRect { id, rect } => self.node_mut(*id)?.rect = *rect,
            Patch::SetScroll { id, x, y } => self.node_mut(*id)?.scroll = (*x, *y),
            Patch::SetBackground { color } => self.background = *color,
            Patch::SetTitle { title } => self.title.clone_from(title),
            Patch::Focus { id } => {
                if let Some(id) = id
                    && !self.nodes.contains_key(id)
                {
                    return Err(ApplyError::Unknown(*id));
                }
                self.focus = *id;
            }
        }
        Ok(())
    }

    /// A canonical text form of the scene, which every toolkit's scene model
    /// reproduces for the same frames (the parity corpus in `fixtures/corpus`).
    ///
    /// One line each for the revision, background, title and focus, then one per
    /// node in tree order, indented two spaces per level:
    ///
    /// ```text
    /// node <id> rect <x> <y> <w> <h> scroll <x> <y> [bg <rgba>] [opacity <f>]
    ///     [hidden] [clip] [interactive] [scrolls <axes> <w> <h>] <content>
    /// ```
    ///
    /// Floats are their `f32` bits in hex (`3f800000` is 1), so every language
    /// writes them alike; colors are `rrggbbaa`; strings are quoted with `\`,
    /// `"` and newlines escaped. Content is `none`, `text "<content>" <size>
    /// <weight> <color>`, `image "<source>"`, `button <enabled>`,
    /// `link "<href>"`, `field <kind> "<value>"`, `checkbox <checked>` or
    /// `select <selected|-> "<option>"...`.
    #[must_use]
    pub fn dump(&self) -> String {
        use std::fmt::Write as _;

        let mut out = String::new();
        let _ = writeln!(out, "revision {}", self.revision);
        let _ = writeln!(
            out,
            "background {}",
            self.background.map_or_else(|| "-".to_owned(), dump_color)
        );
        let _ = writeln!(
            out,
            "title {}",
            self.title
                .as_deref()
                .map_or_else(|| "-".to_owned(), dump_quote)
        );
        let _ = writeln!(
            out,
            "focus {}",
            self.focus
                .map_or_else(|| "-".to_owned(), |id| id.0.to_string())
        );
        for root in &self.roots {
            dump_node(self, *root, 0, &mut out);
        }
        out
    }

    /// The patches that build this scene from nothing, as a reset frame would.
    #[must_use]
    pub fn rebuild(&self) -> Vec<Patch> {
        fn insert(scene: &Scene, id: NodeId, index: usize, patches: &mut Vec<Patch>) {
            let Some(node) = scene.nodes.get(&id) else {
                return;
            };
            patches.push(Patch::Insert {
                id,
                parent: node.parent,
                index: u32::try_from(index).unwrap_or(u32::MAX),
                node: Node {
                    rect: node.rect,
                    data: node.data.clone(),
                },
            });
            if node.scroll != (0.0, 0.0) {
                patches.push(Patch::SetScroll {
                    id,
                    x: node.scroll.0,
                    y: node.scroll.1,
                });
            }
            for (index, child) in node.children.iter().enumerate() {
                insert(scene, *child, index, patches);
            }
        }
        let mut patches = vec![
            Patch::SetBackground {
                color: self.background,
            },
            Patch::SetTitle {
                title: self.title.clone(),
            },
        ];
        for (index, root) in self.roots.iter().enumerate() {
            insert(self, *root, index, &mut patches);
        }
        if self.focus.is_some() {
            patches.push(Patch::Focus { id: self.focus });
        }
        patches
    }
}

fn dump_float(value: f32) -> String {
    format!("{:08x}", value.to_bits())
}

fn dump_color(color: Color) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        color.r, color.g, color.b, color.a
    )
}

fn dump_quote(text: &str) -> String {
    let mut quoted = String::from("\"");
    for character in text.chars() {
        match character {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

fn dump_content(content: &Content) -> String {
    match content {
        Content::None => "none".to_owned(),
        Content::Text(text) => format!(
            "text {} {} {} {}",
            dump_quote(&text.content),
            dump_float(text.size),
            text.weight,
            dump_color(text.color)
        ),
        Content::Image(image) => format!("image {}", dump_quote(&image.source)),
        Content::Canvas(ops) => format!("canvas {}", ops.len()),
        Content::Control(Control::Button { enabled }) => format!("button {enabled}"),
        Content::Control(Control::Link { href }) => format!("link {}", dump_quote(href)),
        Content::Control(Control::TextField { kind, value, .. }) => {
            format!("field {} {}", *kind as u8, dump_quote(value))
        }
        Content::Control(Control::Checkbox { checked, .. }) => format!("checkbox {checked}"),
        Content::Control(Control::Select {
            options, selected, ..
        }) => {
            let mut select = format!(
                "select {}",
                selected.map_or_else(|| "-".to_owned(), |index| index.to_string())
            );
            for option in options {
                select.push(' ');
                select.push_str(&dump_quote(option));
            }
            select
        }
    }
}

fn dump_node(scene: &Scene, id: NodeId, depth: usize, out: &mut String) {
    use std::fmt::Write as _;

    let Some(node) = scene.nodes.get(&id) else {
        return;
    };
    let style = &node.data.style;
    let rect = node.rect;
    let _ = write!(
        out,
        "{:indent$}node {} rect {} {} {} {} scroll {} {}",
        "",
        id.0,
        dump_float(rect.x),
        dump_float(rect.y),
        dump_float(rect.width),
        dump_float(rect.height),
        dump_float(node.scroll.0),
        dump_float(node.scroll.1),
        indent = depth * 2,
    );
    if let Some(background) = style.background {
        let _ = write!(out, " bg {}", dump_color(background));
    }
    if (style.opacity - 1.0).abs() > f32::EPSILON {
        let _ = write!(out, " opacity {}", dump_float(style.opacity));
    }
    if !style.visible {
        out.push_str(" hidden");
    }
    if style.clip {
        out.push_str(" clip");
    }
    if node.data.interactive {
        out.push_str(" interactive");
    }
    if let Some(scroll) = node.data.scroll {
        let axes = match (scroll.axes.x, scroll.axes.y) {
            (true, true) => "xy",
            (true, false) => "x",
            (false, true) => "y",
            (false, false) => "-",
        };
        let _ = write!(
            out,
            " scrolls {axes} {} {}",
            dump_float(scroll.content_width),
            dump_float(scroll.content_height)
        );
    }
    let _ = writeln!(out, " {}", dump_content(&node.data.content));
    for child in &node.children {
        dump_node(scene, *child, depth + 1, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Content, Style};

    fn data() -> NodeData {
        NodeData {
            style: Style::default(),
            content: Content::None,
            scroll: None,
            interactive: false,
        }
    }

    fn insert(id: u64, parent: Option<u64>, index: u32, x: f32) -> Patch {
        Patch::Insert {
            id: NodeId(id),
            parent: parent.map(NodeId),
            index,
            node: Node {
                rect: Rect {
                    x,
                    y: x,
                    width: 10.0,
                    height: 10.0,
                },
                data: data(),
            },
        }
    }

    fn frame(base: u64, revision: u64, patches: Vec<Patch>) -> Frame {
        Frame {
            base,
            revision,
            reset: false,
            patches,
        }
    }

    fn tree() -> Scene {
        let mut scene = Scene::new();
        scene
            .apply(&frame(
                0,
                1,
                vec![
                    insert(1, None, 0, 0.0),
                    insert(2, Some(1), 0, 5.0),
                    insert(3, Some(2), 0, 1.0),
                    insert(4, Some(1), 1, 20.0),
                ],
            ))
            .unwrap();
        scene
    }

    #[test]
    fn inserts_build_a_tree_and_window_rects_follow_ancestors_and_scroll() {
        let mut scene = tree();
        assert_eq!(scene.roots(), [NodeId(1)]);
        assert_eq!(
            scene.node(NodeId(1)).unwrap().children,
            [NodeId(2), NodeId(4)]
        );
        assert_eq!(scene.window_rect(NodeId(3)).unwrap().x, 6.0);
        scene
            .apply(&frame(
                1,
                2,
                vec![Patch::SetScroll {
                    id: NodeId(2),
                    x: 0.0,
                    y: 4.0,
                }],
            ))
            .unwrap();
        assert_eq!(scene.window_rect(NodeId(3)).unwrap().y, 2.0);
    }

    #[test]
    fn remove_takes_the_subtree_and_focus_with_it() {
        let mut scene = tree();
        scene
            .apply(&frame(
                1,
                2,
                vec![
                    Patch::Focus {
                        id: Some(NodeId(3)),
                    },
                    Patch::Remove { id: NodeId(2) },
                ],
            ))
            .unwrap();
        assert!(scene.node(NodeId(3)).is_none());
        assert_eq!(scene.focus(), None);
        assert_eq!(scene.node(NodeId(1)).unwrap().children, [NodeId(4)]);
    }

    #[test]
    fn move_reparents_and_refuses_cycles() {
        let mut scene = tree();
        scene
            .apply(&frame(
                1,
                2,
                vec![Patch::Move {
                    id: NodeId(3),
                    parent: Some(NodeId(4)),
                    index: 0,
                }],
            ))
            .unwrap();
        assert_eq!(scene.node(NodeId(3)).unwrap().parent, Some(NodeId(4)));
        assert_eq!(scene.node(NodeId(2)).unwrap().children, []);
        let cycle = frame(
            2,
            3,
            vec![Patch::Move {
                id: NodeId(1),
                parent: Some(NodeId(3)),
                index: 0,
            }],
        );
        assert_eq!(scene.apply(&cycle), Err(ApplyError::Cycle(NodeId(1))));
    }

    #[test]
    fn a_failed_frame_leaves_the_scene_unchanged() {
        let mut scene = tree();
        let before = scene.clone();
        let bad = frame(
            1,
            2,
            vec![Patch::Remove { id: NodeId(4) }, insert(1, None, 0, 0.0)],
        );
        assert_eq!(scene.apply(&bad), Err(ApplyError::Duplicate(NodeId(1))));
        assert_eq!(scene, before);
        assert_eq!(
            scene.apply(&frame(5, 6, Vec::new())),
            Err(ApplyError::Base {
                current: 1,
                base: 5
            })
        );
        assert_eq!(
            scene.apply(&frame(1, 2, vec![insert(9, Some(1), 7, 0.0)])),
            Err(ApplyError::Index {
                id: NodeId(9),
                index: 7
            })
        );
    }

    #[test]
    fn a_reset_frame_rebuilds_from_nothing_at_any_base() {
        let mut scene = tree();
        scene
            .apply(&Frame {
                base: 99,
                revision: 100,
                reset: true,
                patches: vec![insert(7, None, 0, 0.0)],
            })
            .unwrap();
        assert_eq!(scene.revision(), 100);
        assert_eq!(scene.nodes().len(), 1);
    }

    #[test]
    fn rebuild_reproduces_the_scene() {
        let mut scene = tree();
        scene
            .apply(&frame(
                1,
                2,
                vec![
                    Patch::SetScroll {
                        id: NodeId(2),
                        x: 1.0,
                        y: 2.0,
                    },
                    Patch::SetTitle {
                        title: Some("t".into()),
                    },
                    Patch::Focus {
                        id: Some(NodeId(4)),
                    },
                ],
            ))
            .unwrap();
        let mut copy = Scene::new();
        copy.apply(&Frame {
            base: 0,
            revision: 2,
            reset: true,
            patches: scene.rebuild(),
        })
        .unwrap();
        assert_eq!(copy, scene);
    }
}
