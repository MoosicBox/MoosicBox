//! Laying out only what changed.
//!
//! A full layout records, for every node with an ID, what it was built from,
//! everything its ancestors asked of it, and where it was placed. When a later
//! document differs only inside such nodes, [`relayout`] lays out just those
//! subtrees again with the recorded inputs and splices them into the previous
//! layout. It does so only when the ancestors would see no difference: every
//! build and intrinsic-width query they made returns the same sizes, and the
//! subtree's overflow is unchanged. Anything it can't prove that for gets
//! `None`, and the caller does a full layout.

use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

use hyperchad_transformer::{Container, Element};
use hyperchad_transformer_models::Position;

use super::{
    CellRect, Draft, Edges, Engine, LayoutError, LayoutOptions, LayoutTree, LeafMeasure,
    LogicalSize, ScrollIndex, TextStyle, clip_axis, clips, hidden, is_inline, node_key, positive,
    scroll_extents, scrollable,
};

fn source_at<'a>(root: &'a Container, path: &[usize]) -> Option<&'a Container> {
    path.iter()
        .try_fold(root, |node, index| node.children.get(*index))
}

/// What a node was built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BuildInputs {
    pub available: LogicalSize,
    pub forced_width: Option<u64>,
    pub forced_height: Option<u64>,
    pub inherited: TextStyle,
    pub depth: usize,
}

/// Everything a parent reads of its child's build. A parent that reads more
/// of a child (its text, for baseline alignment, say) must add it here, or a
/// changed child may be reused where its parent would lay out differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Geometry {
    width: u64,
    height: u64,
    content: CellRect,
    margin: Edges,
    /// How far the node reaches from its margin edge on each axis, counting
    /// content that overflows it, which its parent's extents include.
    reach: (u64, u64),
}

impl Geometry {
    pub(super) fn of(draft: &Draft<'_>) -> Self {
        let outer = (draft.outer_width(), draft.outer_height());
        let overflow = |clipped, margin: i64, offset: i64, extent: u64| {
            if clipped {
                0
            } else {
                positive(margin + offset) + extent
            }
        };
        Self {
            width: draft.rect.width,
            height: draft.rect.height,
            content: draft.content,
            margin: draft.margin,
            reach: (
                outer.0.max(overflow(
                    clips(draft.source.overflow_x),
                    draft.margin.left,
                    draft.content.x,
                    draft.extents.width,
                )),
                outer.1.max(overflow(
                    clips(draft.source.overflow_y),
                    draft.margin.top,
                    draft.content.y,
                    draft.extents.height,
                )),
            ),
        }
    }
}

/// An intrinsic-width query and its answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IntrinsicQuery {
    pub available: LogicalSize,
    pub style: TextStyle,
    pub depth: usize,
    pub width: u64,
}

/// Where a node was placed, and with what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Placement {
    pub inputs: Option<BuildInputs>,
    pub geometry: Geometry,
    pub position: (i64, i64),
    pub origin: (i64, i64),
    pub clip: CellRect,
    pub containing: CellRect,
    pub scrollport: CellRect,
    pub parent_key: Option<String>,
}

/// Everything a layout did with one node with an ID.
#[derive(Debug, Clone, Default)]
pub(super) struct Record {
    builds: Vec<(BuildInputs, Option<Geometry>)>,
    intrinsics: Vec<IntrinsicQuery>,
    placement: Option<Placement>,
}

/// Collects [`Record`]s while laying out.
#[derive(Default)]
pub(super) struct Recorder(BTreeMap<String, Record>);

impl Recorder {
    pub(super) fn build(&mut self, key: String, inputs: &BuildInputs, geometry: Option<Geometry>) {
        let builds = &mut self.0.entry(key).or_default().builds;
        if !builds.iter().any(|(seen, _)| seen == inputs) {
            builds.push((inputs.clone(), geometry));
        }
    }

    pub(super) fn intrinsic(&mut self, key: String, query: IntrinsicQuery) {
        let intrinsics = &mut self.0.entry(key).or_default().intrinsics;
        if !intrinsics.contains(&query) {
            intrinsics.push(query);
        }
    }

    pub(super) fn placed(&mut self, key: &str, placement: Placement) {
        self.0.entry(key.to_owned()).or_default().placement = Some(placement);
    }

    /// The records of placed nodes; others weren't part of the layout.
    pub(super) fn finish(self) -> BTreeMap<String, Record> {
        self.0
            .into_iter()
            .filter(|(_, record)| record.placement.is_some())
            .collect()
    }
}

/// Where one document differs from another; see [`changes`].
#[derive(Debug, Default)]
pub struct Changes(Vec<(Vec<usize>, bool)>);

/// Finds where `new_root` differs from `old_root`, for [`relayout`].
///
/// Both roots are borrowed mutably only to compare nodes apart from their
/// children; they're left as they were.
#[must_use]
pub fn changes(old_root: &mut Container, new_root: &mut Container) -> Changes {
    let mut changes = Vec::new();
    diff(old_root, new_root, &mut Vec::new(), &mut changes);
    Changes(changes)
}

/// Lays out `new_root` by laying out again only what `changes` found
/// different since `previous`, a layout of `old_root` with the same `options`
/// and measurements.
///
/// Returns `None` when that can't be shown to match a full layout; lay out in
/// full then.
///
/// # Errors
///
/// * The errors of a full layout, for the subtrees laid out again
pub fn relayout(
    previous: &LayoutTree,
    old_root: &Container,
    new_root: &Container,
    changes: &Changes,
    options: &LayoutOptions,
    measurer: &impl LeafMeasure,
) -> Result<Option<LayoutTree>, LayoutError> {
    let Some(boundaries) = boundaries(previous, old_root, new_root, &changes.0) else {
        log::debug!("bmux relayout: a change isn't inside a node with an ID: {changes:?}");
        return Ok(None);
    };
    let mut tree = previous.clone();
    let mut records = (*previous.records).clone();
    // Later subtrees first, so splicing one doesn't move another
    let mut ordered = boundaries
        .into_iter()
        .map(|path| {
            let start = previous.at_path(&path).map(|node| node.paint_order);
            (start, path)
        })
        .collect::<Vec<_>>();
    ordered.sort_by_key(|(start, _)| std::cmp::Reverse(*start));
    for (_, path) in ordered {
        if !splice(
            &mut tree,
            &mut records,
            old_root,
            new_root,
            &path,
            options,
            measurer,
        )? {
            log::debug!("bmux relayout: the node at {path:?} doesn't fit where it was");
            return Ok(None);
        }
    }
    tree.scroll_index = Arc::new(ScrollIndex::build(new_root, &tree));
    tree.records = Arc::new(records);
    #[cfg(test)]
    assert_matches_full_layout(&tree, new_root, options, measurer);
    Ok(Some(tree))
}

/// In tests, every incremental layout, wherever it comes from, must equal a
/// full layout of the same document.
#[cfg(test)]
fn assert_matches_full_layout(
    tree: &LayoutTree,
    root: &Container,
    options: &LayoutOptions,
    measurer: &impl LeafMeasure,
) {
    let full = super::layout(root, options, measurer).expect("laid out incrementally, so in full");
    assert_eq!(
        format!("{tree:?}"),
        format!("{full:?}"),
        "an incremental layout differs from a full one",
    );
}

/// Appends the paths where `new` differs from `old`, each with whether the
/// node itself differs (rather than only its children).
fn diff(
    old: &mut Container,
    new: &mut Container,
    path: &mut Vec<usize>,
    out: &mut Vec<(Vec<usize>, bool)>,
) {
    if old == new {
        return;
    }
    let old_children = std::mem::take(&mut old.children);
    let new_children = std::mem::take(&mut new.children);
    let same_node = old == new;
    old.children = old_children;
    new.children = new_children;
    if !same_node || old.children.len() != new.children.len() {
        out.push((path.clone(), !same_node));
        return;
    }
    for (index, (old, new)) in old.children.iter_mut().zip(&mut new.children).enumerate() {
        path.push(index);
        diff(old, new, path, out);
        path.pop();
    }
}

/// The outermost nodes with an ID to lay out again so every change is
/// inside one, or `None` if a change isn't inside any.
fn boundaries(
    previous: &LayoutTree,
    old_root: &Container,
    new_root: &Container,
    changes: &[(Vec<usize>, bool)],
) -> Option<Vec<Vec<usize>>> {
    let mut found: Vec<Vec<usize>> = Vec::new();
    for (path, node_changed) in changes {
        // A node that changed itself may lay out differently in its parent
        let deepest = if *node_changed {
            path.len().checked_sub(1)?
        } else {
            path.len()
        };
        let boundary = (1..=deepest).rev().map(|len| &path[..len]).find(|prefix| {
            let (Some(old), Some(new)) = (source_at(old_root, prefix), source_at(new_root, prefix))
            else {
                return false;
            };
            new.str_id.is_some()
                && old.str_id == new.str_id
                && previous.records.contains_key(&node_key(new, prefix))
        })?;
        found.push(boundary.to_vec());
    }
    found.sort();
    found.dedup();
    let outermost = found
        .iter()
        .filter(|path| {
            !found
                .iter()
                .any(|other| other.len() < path.len() && path.starts_with(other))
        })
        .cloned()
        .collect();
    Some(outermost)
}

/// Lays out the subtree at `path` again and puts it in `tree` in place of the
/// old one. Returns whether it could.
fn splice(
    tree: &mut LayoutTree,
    records: &mut BTreeMap<String, Record>,
    old_root: &Container,
    new_root: &Container,
    path: &[usize],
    options: &LayoutOptions,
    measurer: &impl LeafMeasure,
) -> Result<bool, LayoutError> {
    let (Some(old), Some(new)) = (source_at(old_root, path), source_at(new_root, path)) else {
        return Ok(false);
    };
    let key = node_key(new, path);
    let Some(record) = records.get(&key) else {
        return Ok(false);
    };
    let Some(placement) = &record.placement else {
        return Ok(false);
    };
    if !self_contained(old) || !self_contained(new) || in_table(new_root, path) {
        return Ok(false);
    }
    let engine = Engine {
        options,
        measurer,
        extents: BTreeMap::new(),
        unscrolled: true,
        recorder: RefCell::default(),
    };
    let Some(draft) = rebuild(&engine, record, placement, new, path)? else {
        return Ok(false);
    };
    let part = place(&engine, tree, placement, draft, new_root)?;
    let Some(&start) = tree.indices.get(&key) else {
        return Ok(false);
    };
    // Ancestors' scrollable extents include the subtree's overflow
    if part.nodes.first().map(|node| overflow(new, node))
        != tree.nodes.get(start).map(|node| overflow(old, node))
    {
        return Ok(false);
    }
    replace_nodes(tree, records, start, path, part);
    records.extend(engine.recorder.into_inner().finish());
    Ok(true)
}

/// Builds `new` again for each time its parent built it, and measures it
/// for each intrinsic width its ancestors asked for. Returns the build to
/// place if every answer is the same as before, so the parent's layout is.
fn rebuild<'a>(
    engine: &Engine<'_, impl LeafMeasure>,
    record: &Record,
    placement: &Placement,
    new: &'a Container,
    path: &[usize],
) -> Result<Option<Draft<'a>>, LayoutError> {
    let Some(inputs) = &placement.inputs else {
        return Ok(None);
    };
    let mut placed = None;
    for (build, geometry) in &record.builds {
        let draft = engine.node(
            new,
            path,
            build.available,
            build.forced_width,
            build.forced_height,
            &build.inherited,
            build.depth,
        )?;
        if draft.as_ref().map(Geometry::of) != *geometry {
            return Ok(None);
        }
        if build == inputs {
            placed = draft;
        }
    }
    for query in &record.intrinsics {
        if engine.intrinsic(new, path, query.available, &query.style, query.depth)? != query.width {
            return Ok(None);
        }
    }
    // A parent that adjusted the node after building it (stretching a table
    // row, say) placed something other than the build
    let Some(mut draft) = placed.filter(|draft| Geometry::of(draft) == placement.geometry) else {
        return Ok(None);
    };
    draft.rect.x = placement.position.0;
    draft.rect.y = placement.position.1;
    Ok(Some(draft))
}

/// Places `draft` where the old subtree was, as the nodes of a partial tree.
fn place(
    engine: &Engine<'_, impl LeafMeasure>,
    tree: &LayoutTree,
    placement: &Placement,
    draft: Draft<'_>,
    root: &Container,
) -> Result<LayoutTree, LayoutError> {
    let mut part = LayoutTree {
        root_key: tree.root_key.clone(),
        viewport: tree.viewport,
        nodes: Vec::new(),
        indices: BTreeMap::new(),
        scroll_index: Arc::default(),
        records: Arc::default(),
    };
    engine.resolve(
        draft,
        placement.origin,
        placement.clip,
        placement.containing,
        placement.scrollport,
        placement.parent_key.clone(),
        &mut part,
    )?;
    let extents = scroll_extents(root, &part);
    for node in &mut part.nodes {
        if let Some(extents) = extents.get(&node.key) {
            node.content_extents = *extents;
        }
    }
    Ok(part)
}

/// Replaces the nodes of the subtree at `path`, from `start`, with `part`'s.
fn replace_nodes(
    tree: &mut LayoutTree,
    records: &mut BTreeMap<String, Record>,
    start: usize,
    path: &[usize],
    part: LayoutTree,
) {
    let old_len = tree.nodes[start..]
        .iter()
        .take_while(|node| node.path.starts_with(path))
        .count();
    let new_len = part.nodes.len();
    for node in tree.nodes.drain(start..start + old_len) {
        tree.indices.remove(&node.key);
        records.remove(&node.key);
    }
    for index in tree.indices.values_mut() {
        if *index >= start {
            *index = *index - old_len + new_len;
        }
    }
    for node in &mut tree.nodes[start..] {
        node.paint_order = node.paint_order - old_len + new_len;
    }
    tree.nodes.splice(
        start..start,
        part.nodes
            .into_iter()
            .enumerate()
            .map(|(offset, mut node)| {
                node.paint_order = start + offset;
                tree.indices.insert(node.key.clone(), start + offset);
                node
            }),
    );
}

/// Whether laying out `node` depends on nothing outside it but what its
/// [`Record`] holds: nothing in it is positioned outside normal flow,
/// scrolls, or is part of an inline run of its parent.
fn self_contained(node: &Container) -> bool {
    fn contained(node: &Container) -> bool {
        !matches!(
            node.position,
            Some(Position::Absolute | Position::Fixed | Position::Sticky)
        ) && !scrollable(node.overflow_x)
            && !scrollable(node.overflow_y)
            && node.children.iter().all(contained)
    }
    !hidden(node)
        && !is_inline(node)
        && !matches!(node.element, Element::Raw { .. } | Element::Text { .. })
        && contained(node)
}

/// Whether the node at `path` is inside a table, whose layout adjusts cells
/// to each other.
fn in_table(root: &Container, path: &[usize]) -> bool {
    (0..path.len()).any(|len| {
        source_at(root, &path[..len]).is_some_and(|node| {
            matches!(
                node.element,
                Element::Table
                    | Element::THead
                    | Element::TBody
                    | Element::TR
                    | Element::TD { .. }
                    | Element::TH { .. }
            )
        })
    })
}

/// The area a laid-out node adds to its ancestors' scrollable extents.
fn overflow(source: &Container, node: &super::ResolvedNode) -> CellRect {
    let mut content = CellRect::new(
        node.content_bounds.x,
        node.content_bounds.y,
        node.content_extents.width,
        node.content_extents.height,
    );
    if clips(source.overflow_x) {
        content = clip_axis(content, node.content_bounds, true);
    }
    if clips(source.overflow_y) {
        content = clip_axis(content, node.content_bounds, false);
    }
    node.bounds.union(content)
}

#[cfg(test)]
mod tests {
    use hyperchad_transformer::{HeaderSize, Number};
    use hyperchad_transformer_models::{
        AlignItems, JustifyContent, LayoutDirection, LayoutOverflow, TextAlign,
    };

    use super::super::{DefaultLeafMeasure, ScrollOffset, layout};
    use super::*;

    fn text(value: &str) -> Container {
        Container {
            element: Element::Text {
                value: value.into(),
            },
            ..Container::default()
        }
    }

    fn with_id(id: &str, children: Vec<Container>) -> Container {
        Container {
            str_id: Some(id.into()),
            children,
            ..Container::default()
        }
    }

    /// Like the app: a status line, a scrolling grid of album cards and a
    /// player bar.
    fn document() -> Container {
        let cards = (0..24)
            .map(|index| Container {
                width: Some(Number::Integer(160)),
                height: Some(Number::Integer(96)),
                ..with_id(
                    &format!("album-{index}"),
                    vec![text(&format!("Album {index}")), text("Artist")],
                )
            })
            .collect();
        let queue = (0..3)
            .map(|index| text(&format!("Track {index}")))
            .collect();
        Container {
            children: vec![
                with_id("status", vec![text("Connected")]),
                Container {
                    height: Some(Number::Integer(320)),
                    overflow_y: LayoutOverflow::Scroll,
                    direction: LayoutDirection::Row,
                    overflow_x: LayoutOverflow::Wrap { grid: false },
                    ..with_id("main", cards)
                },
                Container {
                    direction: LayoutDirection::Row,
                    ..with_id(
                        "player",
                        vec![
                            with_id("now-playing", vec![text("Song"), text("Artist - Album")]),
                            with_id("progress", vec![text("0:01 / 0:03")]),
                            Container {
                                width: Some(Number::Integer(80)),
                                height: Some(Number::Integer(16)),
                                ..with_id("fixed", vec![text("A")])
                            },
                            with_id("queue", queue),
                        ],
                    )
                },
            ],
            ..Container::default()
        }
    }

    fn at_id<'a>(node: &'a mut Container, id: &str) -> Option<&'a mut Container> {
        if node.str_id.as_deref() == Some(id) {
            return Some(node);
        }
        node.children.iter_mut().find_map(|child| at_id(child, id))
    }

    fn set_text(root: &mut Container, id: &str, value: &str) {
        at_id(root, id).unwrap().children[0] = text(value);
    }

    /// Lays out `edit`ed [`document`] incrementally, checks it against a full
    /// layout, and returns whether it was incremental.
    fn check(scroll: u64, edit: impl Fn(&mut Container)) -> bool {
        let mut options = LayoutOptions {
            viewport: super::super::Size::new(100, 40),
            ..LayoutOptions::default()
        };
        options
            .scroll_offsets
            .insert("main".into(), ScrollOffset { x: 0, y: scroll });
        let mut old = document();
        let previous = layout(&old, &options, &DefaultLeafMeasure).unwrap();
        let mut new = document();
        edit(&mut new);
        let full = layout(&new, &options, &DefaultLeafMeasure).unwrap();
        let unchanged = (old.clone(), new.clone());
        let changes = changes(&mut old, &mut new);
        let incremental = relayout(
            &previous,
            &old,
            &new,
            &changes,
            &options,
            &DefaultLeafMeasure,
        )
        .unwrap();
        assert_eq!((old, new), unchanged, "the roots are left as they were");
        incremental.is_some_and(|tree| {
            assert_eq!(format!("{tree:?}"), format!("{full:?}"));
            true
        })
    }

    #[test]
    fn changes_that_fit_their_box_are_laid_out_alone() {
        for scroll in [0, 48] {
            assert!(check(scroll, |root| set_text(
                root,
                "progress",
                "0:02 / 0:03"
            )));
            assert!(check(scroll, |root| set_text(root, "fixed", "B")));
            assert!(check(scroll, |root| set_text(root, "album-5", "Album X")));
            assert!(check(scroll, |root| set_text(root, "status", "Connectin")));
            assert!(check(scroll, |root| {
                set_text(root, "progress", "0:02 / 0:03");
                set_text(root, "album-20", "Album Y");
            }));
        }
    }

    #[test]
    fn any_other_change_matches_a_full_layout() {
        type Edit = Box<dyn Fn(&mut Container)>;
        let edits: Vec<Edit> = vec![
            Box::new(|root| set_text(root, "progress", "10:01 / 10:03")),
            Box::new(|root| set_text(root, "now-playing", "A much longer song title")),
            Box::new(|root| set_text(root, "status", "Reconnecting to the server")),
            Box::new(|root| at_id(root, "queue").unwrap().children.push(text("Track 3"))),
            Box::new(|root| {
                at_id(root, "queue").unwrap().children.pop();
            }),
            Box::new(|root| at_id(root, "album-3").unwrap().hidden = Some(true)),
            Box::new(|root| at_id(root, "progress").unwrap().hidden = Some(true)),
            Box::new(|root| {
                at_id(root, "progress").unwrap().padding_left = Some(Number::Integer(8));
            }),
            Box::new(|root| {
                at_id(root, "album-7").unwrap().children[0] =
                    text("An album whose title is far too long to fit on one line of its card");
            }),
            Box::new(|root| root.children.push(text("New"))),
            Box::new(|root| root.children[0] = text("Replaced")),
            Box::new(|root| {
                at_id(root, "fixed").unwrap().children[0] = Container {
                    position: Some(Position::Absolute),
                    ..text("Floating")
                };
            }),
        ];
        for scroll in [0, 48] {
            for edit in &edits {
                check(scroll, edit);
            }
        }
    }

    /// Deterministic random numbers for [`random_edits_match_full_layouts`].
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, bound: u64) -> u64 {
            self.next() % bound
        }
        fn index(&mut self, len: usize) -> usize {
            usize::try_from(self.below(len as u64)).unwrap()
        }
        fn chance(&mut self, percent: u64) -> bool {
            self.below(100) < percent
        }
        fn length(&mut self) -> Option<Number> {
            match self.below(5) {
                0 => Some(Number::Integer(i64::try_from(self.below(60) * 8).unwrap())),
                1 => Some(Number::IntegerPercent(
                    i64::try_from(self.below(100)).unwrap(),
                )),
                _ => None,
            }
        }
        fn edge(&mut self) -> Option<Number> {
            self.chance(20)
                .then(|| Number::Integer(i64::try_from(self.below(3) * 8).unwrap()))
        }
        fn element(&mut self) -> Element {
            match self.below(12) {
                0 => Element::Span,
                1 => Element::Heading {
                    size: HeaderSize::H2,
                },
                2 => Element::Button { r#type: None },
                3 => Element::Anchor {
                    target: None,
                    href: Some("/x".into()),
                },
                4 => Element::Details {
                    open: Some(self.chance(50)),
                },
                5 => Element::Section,
                6 => Element::ListItem,
                _ => Element::Div,
            }
        }
        fn justify(&mut self) -> Option<JustifyContent> {
            match self.below(6) {
                0 => Some(JustifyContent::Start),
                1 => Some(JustifyContent::Center),
                2 => Some(JustifyContent::End),
                3 => Some(JustifyContent::SpaceBetween),
                _ => None,
            }
        }
        fn align(&mut self) -> Option<AlignItems> {
            match self.below(5) {
                0 => Some(AlignItems::Start),
                1 => Some(AlignItems::Center),
                2 => Some(AlignItems::End),
                _ => None,
            }
        }
        fn text_align(&mut self) -> Option<TextAlign> {
            match self.below(5) {
                0 => Some(TextAlign::Start),
                1 => Some(TextAlign::Center),
                2 => Some(TextAlign::End),
                _ => None,
            }
        }
        fn words(&mut self) -> String {
            (0..=self.below(12))
                .map(|_| ["a", "song", "album", "0:01", "longer-word", "x"][self.index(6)])
                .collect::<Vec<_>>()
                .join(" ")
        }
    }

    fn random_node(random: &mut Random, depth: usize, ids: &mut usize) -> Container {
        if depth > 3 || random.chance(30) {
            return text(&random.words());
        }
        let mut node = Container {
            element: random.element(),
            justify_content: random.justify(),
            align_items: random.align(),
            text_align: random.text_align(),
            column_gap: random.edge(),
            row_gap: random.edge(),
            min_width: random.chance(15).then(|| random.length()).flatten(),
            max_width: random.chance(15).then(|| random.length()).flatten(),
            min_height: random.chance(10).then(|| random.length()).flatten(),
            max_height: random.chance(10).then(|| random.length()).flatten(),
            padding_right: random.edge(),
            padding_bottom: random.edge(),
            margin_top: random.edge(),
            margin_right: random.edge(),
            direction: if random.chance(50) {
                LayoutDirection::Row
            } else {
                LayoutDirection::Column
            },
            width: random.length(),
            height: random.length(),
            padding_left: random.edge(),
            padding_top: random.edge(),
            margin_left: random.edge(),
            margin_bottom: random.edge(),
            overflow_x: match random.below(6) {
                0 => LayoutOverflow::Wrap { grid: false },
                1 => LayoutOverflow::Hidden,
                _ => LayoutOverflow::Auto,
            },
            overflow_y: if random.chance(10) {
                LayoutOverflow::Scroll
            } else {
                LayoutOverflow::Auto
            },
            flex: random.chance(15).then_some(hyperchad_transformer::Flex {
                grow: Number::Integer(1),
                shrink: Number::Integer(1),
                basis: Some(Number::IntegerPercent(0)),
            }),
            hidden: random.chance(5).then_some(true),
            children: (0..random.below(6))
                .map(|_| random_node(random, depth + 1, ids))
                .collect(),
            ..Container::default()
        };
        if random.chance(60) {
            *ids += 1;
            node.str_id = Some(format!("n{ids}"));
        }
        node
    }

    fn random_edit(random: &mut Random, node: &mut Container) {
        if !node.children.is_empty() && random.chance(70) {
            let index = random.index(node.children.len());
            return random_edit(random, &mut node.children[index]);
        }
        match random.below(10) {
            0 if matches!(node.element, Element::Text { .. }) => *node = text(&random.words()),
            6 => node.justify_content = random.justify(),
            7 => node.align_items = random.align(),
            8 => node.column_gap = random.edge(),
            9 => node.min_width = random.length(),
            1 => node.children.push(text(&random.words())),
            2 if !node.children.is_empty() => {
                node.children.pop();
            }
            3 => node.hidden = random.chance(50).then_some(true),
            4 => node.width = random.length(),
            _ => {
                let words = random.words();
                if let Some(child) = node.children.first_mut() {
                    *child = text(&words);
                } else {
                    node.children.push(text(&words));
                }
            }
        }
    }

    #[test]
    fn random_edits_match_full_layouts() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let mut incremental = 0;
        for case in 0..1500 {
            let mut ids = 0;
            let mut old = Container {
                children: (0..3)
                    .map(|_| random_node(&mut random, 0, &mut ids))
                    .collect(),
                ..Container::default()
            };
            let mut options = LayoutOptions {
                viewport: super::super::Size::new(60, 30),
                ..LayoutOptions::default()
            };
            if random.chance(30) {
                for id in 1..=ids {
                    options.scroll_offsets.insert(
                        format!("n{id}"),
                        ScrollOffset {
                            x: 0,
                            y: random.below(4),
                        },
                    );
                }
            }
            let Ok(previous) = layout(&old, &options, &DefaultLeafMeasure) else {
                continue;
            };
            let mut new = old.clone();
            for _ in 0..=random.below(2) {
                random_edit(&mut random, &mut new);
            }
            let Ok(full) = layout(&new, &options, &DefaultLeafMeasure) else {
                continue;
            };
            let changes = changes(&mut old, &mut new);
            if let Some(tree) = relayout(
                &previous,
                &old,
                &new,
                &changes,
                &options,
                &DefaultLeafMeasure,
            )
            .unwrap()
            {
                incremental += 1;
                assert_eq!(format!("{tree:?}"), format!("{full:?}"), "case {case}");
            }
        }
        // Enough cases are laid out incrementally for this to test anything
        assert!(incremental > 100, "{incremental}");
    }

    /// Rows too narrow for their children, which the row sizes by their
    /// content: what the build and intrinsic-width replays guard against.
    #[test]
    fn crowded_rows_match_full_layouts() {
        let mut random = Random(0x2545_f491_4f6c_dd1d);
        let mut incremental = 0;
        for case in 0..1500 {
            let row = |random: &mut Random, row: u64| Container {
                direction: LayoutDirection::Row,
                overflow_x: if random.chance(30) {
                    LayoutOverflow::Wrap { grid: false }
                } else {
                    LayoutOverflow::Auto
                },
                children: (0..2 + random.below(4))
                    .map(|cell| Container {
                        width: random.chance(20).then_some(Number::Integer(64)),
                        padding_left: random.edge(),
                        ..with_id(&format!("r{row}c{cell}"), vec![text(&random.words())])
                    })
                    .collect(),
                ..Container::default()
            };
            let mut old = Container {
                children: (0..=random.below(3))
                    .map(|index| row(&mut random, index))
                    .collect(),
                ..Container::default()
            };
            let options = LayoutOptions {
                viewport: super::super::Size::new(
                    10 + u16::try_from(random.below(30)).unwrap(),
                    20,
                ),
                ..LayoutOptions::default()
            };
            let previous = layout(&old, &options, &DefaultLeafMeasure).unwrap();
            let mut new = old.clone();
            let row = random.index(new.children.len());
            let cells = &mut new.children[row].children;
            let cell = random.index(cells.len());
            cells[cell].children[0] = text(&random.words());
            let full = layout(&new, &options, &DefaultLeafMeasure).unwrap();
            let changes = changes(&mut old, &mut new);
            if let Some(tree) = relayout(
                &previous,
                &old,
                &new,
                &changes,
                &options,
                &DefaultLeafMeasure,
            )
            .unwrap()
            {
                incremental += 1;
                assert_eq!(format!("{tree:?}"), format!("{full:?}"), "case {case}");
            }
        }
        assert!(incremental > 20, "{incremental}");
    }

    #[test]
    fn an_identical_document_reuses_everything() {
        assert!(check(0, |_| {}));
    }
}
