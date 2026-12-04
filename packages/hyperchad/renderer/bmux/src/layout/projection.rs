//! Immutable geometry with indexed, transactional viewport projections.

use super::{
    Arc, BTreeMap, BTreeSet, CellRect, InlineFragment, LayoutTree, ResolvedNode, ScrollOffset,
    Size, clip_axis, signed,
};

/// Deterministic work performed while building a viewport candidate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectionWork {
    pub spatial_entries: usize,
    /// Ancestor/node geometry cache misses during candidate construction.
    pub geometry_nodes: usize,
    pub scrollports: usize,
    pub projected_nodes: usize,
    pub projected_fragments: usize,
    pub projected_regions: usize,
}

/// Immutable full geometry and indexes, shared without copy-on-write mutation.
#[derive(Clone)]
pub struct RetainedLayout(Arc<Backing>);

struct Backing {
    tree: Arc<LayoutTree>,
    parents: Vec<Option<usize>>,
    descendant_dependencies: Vec<Option<usize>>,
    groups: BTreeMap<Option<usize>, Spatial>,
    artwork: BTreeMap<Option<usize>, Spatial>,
    fixed_artwork: Spatial,
}

#[derive(Clone, Copy)]
enum Item {
    Bounds(usize),
    Content(usize),
    Text(usize, usize),
    Region(usize, usize),
    Port(usize),
}

struct Entry {
    bounds: CellRect,
    item: Item,
}

/// Balanced bounding-volume hierarchy over entries, split recursively at the
/// median of the longer axis (stable sort, first half left). Stored flat: entries
/// in leaf order plus internal nodes in preorder, where a left child directly
/// follows its parent. Construction makes two allocations instead of two per node.
#[derive(Default)]
struct Spatial {
    entries: Vec<Entry>,
    nodes: Vec<SpatialNode>,
}

struct SpatialNode {
    bounds: CellRect,
    right: usize,
}

/// A subtree: an internal node index (meaningful only for ranges of two or
/// more entries) and its contiguous entry range.
#[derive(Clone, Copy)]
struct Subtree {
    node: usize,
    start: usize,
    end: usize,
}

enum SpatialView<'a> {
    Empty,
    Leaf(&'a Entry),
    Branch(Subtree, Subtree),
}

impl Spatial {
    const fn root(&self) -> Subtree {
        Subtree {
            node: 0,
            start: 0,
            end: self.entries.len(),
        }
    }

    const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn bounds(&self) -> CellRect {
        self.subtree_bounds(self.root())
    }

    fn subtree_bounds(&self, subtree: Subtree) -> CellRect {
        match subtree.end - subtree.start {
            0 => CellRect::default(),
            1 => self.entries[subtree.start].bounds,
            _ => self.nodes[subtree.node].bounds,
        }
    }

    fn view(&self, subtree: Subtree) -> SpatialView<'_> {
        match subtree.end - subtree.start {
            0 => SpatialView::Empty,
            1 => SpatialView::Leaf(&self.entries[subtree.start]),
            len => {
                let middle = subtree.start + len / 2;
                SpatialView::Branch(
                    Subtree {
                        node: subtree.node + 1,
                        start: subtree.start,
                        end: middle,
                    },
                    Subtree {
                        node: self.nodes[subtree.node].right,
                        start: middle,
                        end: subtree.end,
                    },
                )
            }
        }
    }

    fn build(mut entries: Vec<Entry>) -> Self {
        let mut nodes = Vec::with_capacity(entries.len().saturating_sub(1));
        Self::build_range(&mut entries, &mut nodes);
        Self { entries, nodes }
    }

    fn build_range(entries: &mut [Entry], nodes: &mut Vec<SpatialNode>) {
        if entries.len() < 2 {
            return;
        }
        let bounds = entries
            .iter()
            .map(|entry| entry.bounds)
            .reduce(CellRect::union)
            .unwrap_or_default();
        if bounds.width > bounds.height {
            entries.sort_by_key(|entry| entry.bounds.x + signed(entry.bounds.width) / 2);
        } else {
            entries.sort_by_key(|entry| entry.bounds.y + signed(entry.bounds.height) / 2);
        }
        let index = nodes.len();
        nodes.push(SpatialNode { bounds, right: 0 });
        let (left, right) = entries.split_at_mut(entries.len() / 2);
        Self::build_range(left, nodes);
        nodes[index].right = nodes.len();
        Self::build_range(right, nodes);
    }

    fn query(&self, window: CellRect, work: &mut ProjectionWork, found: &mut Vec<Item>) {
        self.query_subtree(self.root(), window, work, found);
    }

    fn query_subtree(
        &self,
        subtree: Subtree,
        window: CellRect,
        work: &mut ProjectionWork,
        found: &mut Vec<Item>,
    ) {
        work.spatial_entries += 1;
        if !intersects(self.subtree_bounds(subtree), window) {
            return;
        }
        match self.view(subtree) {
            SpatialView::Empty => {}
            SpatialView::Leaf(entry) => found.push(entry.item),
            SpatialView::Branch(left, right) => {
                self.query_subtree(left, window, work, found);
                self.query_subtree(right, window, work, found);
            }
        }
    }
}

fn intersects(a: CellRect, b: CellRect) -> bool {
    let intersection = a.intersection(b);
    intersection.width > 0 && intersection.height > 0
}

impl RetainedLayout {
    /// Index artwork identities once per complete layout baseline. Unknown keys,
    /// hidden ancestry and empty content boxes are excluded. `new` continues to
    /// construct ordinary projections without artwork indexing.
    #[must_use]
    pub fn with_artwork(tree: Arc<LayoutTree>, artwork_keys: &[String]) -> Self {
        let mut backing = Self::backing(tree);
        let tree = &backing.tree;
        let mut owners = vec![None; tree.nodes.len()];
        let mut hidden = vec![false; tree.nodes.len()];
        let mut fixed = vec![false; tree.nodes.len()];
        for ordinal in 0..tree.nodes.len() {
            let flags = &tree.scroll_index.nodes[ordinal];
            let parent = backing.parents[ordinal];
            hidden[ordinal] = !tree.nodes[ordinal].visible || parent.is_some_and(|p| hidden[p]);
            fixed[ordinal] = flags.fixed || parent.is_some_and(|p| fixed[p]);
            owners[ordinal] = if flags.fixed {
                None
            } else {
                parent.and_then(|p| {
                    let flags = &tree.scroll_index.nodes[p];
                    if flags.scroll.x() || flags.scroll.y() {
                        Some(p)
                    } else {
                        owners[p]
                    }
                })
            };
        }
        let mut entries = BTreeMap::<Option<usize>, Vec<Entry>>::new();
        let mut fixed_entries = Vec::new();
        let mut indexed = BTreeSet::new();
        for key in artwork_keys {
            let Some(&ordinal) = tree.indices.get(key) else {
                continue;
            };
            if !indexed.insert(ordinal) {
                continue;
            }
            let bounds = tree.nodes[ordinal].content_bounds;
            if hidden[ordinal] || bounds.width == 0 || bounds.height == 0 {
                continue;
            }
            let entry = Entry {
                bounds,
                item: Item::Content(ordinal),
            };
            if fixed[ordinal] && owners[ordinal].is_none() {
                fixed_entries.push(entry);
            } else {
                entries.entry(owners[ordinal]).or_default().push(entry);
            }
        }
        for &port in tree.scroll_index.scrollports.iter().rev() {
            let group = Spatial::build(entries.remove(&Some(port)).unwrap_or_default());
            if !group.is_empty() {
                let flags = &tree.scroll_index.nodes[port];
                let mut bounds = group.bounds();
                if flags.clip.x() {
                    bounds.x = tree.nodes[port].content_bounds.x;
                    bounds.width = tree.nodes[port].content_bounds.width;
                }
                if flags.clip.y() {
                    bounds.y = tree.nodes[port].content_bounds.y;
                    bounds.height = tree.nodes[port].content_bounds.height;
                }
                let entry = Entry {
                    bounds,
                    item: Item::Port(port),
                };
                if fixed[port] && owners[port].is_none() {
                    fixed_entries.push(entry);
                } else {
                    entries.entry(owners[port]).or_default().push(entry);
                }
            }
            backing.artwork.insert(Some(port), group);
        }
        backing.artwork.insert(
            None,
            Spatial::build(entries.remove(&None).unwrap_or_default()),
        );
        backing.fixed_artwork = Spatial::build(fixed_entries);
        Self(Arc::new(backing))
    }

    /// Index an existing complete layout without cloning its nodes. Rebuild after
    /// source, viewport, metrics or intrinsic geometry changes, not on scrolling.
    #[must_use]
    pub fn new(tree: Arc<LayoutTree>) -> Self {
        Self(Arc::new(Self::backing(tree)))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one-time construction of immutable geometry indexes"
    )]
    fn backing(tree: Arc<LayoutTree>) -> Backing {
        let parents: Vec<_> = tree
            .nodes
            .iter()
            .map(|node| {
                node.parent_key
                    .as_ref()
                    .and_then(|key| tree.indices.get(key))
                    .copied()
            })
            .collect();
        let mut owners = vec![None; tree.nodes.len()];
        let mut dependencies = vec![None; tree.nodes.len()];
        let mut entries: BTreeMap<Option<usize>, Vec<Entry>> = BTreeMap::new();
        for (ordinal, node) in tree.nodes.iter().enumerate() {
            let flags = &tree.scroll_index.nodes[ordinal];
            owners[ordinal] = if flags.fixed {
                None
            } else {
                parents[ordinal].and_then(|parent| {
                    let parent_flags = &tree.scroll_index.nodes[parent];
                    if parent_flags.scroll.x() || parent_flags.scroll.y() {
                        Some(parent)
                    } else {
                        owners[parent]
                    }
                })
            };
            let group = entries.entry(owners[ordinal]).or_default();
            if node.visible {
                group.push(Entry {
                    bounds: node.bounds,
                    item: Item::Bounds(ordinal),
                });
                group.push(Entry {
                    bounds: node.content_bounds,
                    item: Item::Content(ordinal),
                });
                group.extend(
                    node.hit_regions
                        .iter()
                        .enumerate()
                        .map(|(index, &bounds)| Entry {
                            bounds,
                            item: Item::Region(ordinal, index),
                        }),
                );
            }
            let text_owner = if flags.scroll.x() || flags.scroll.y() {
                Some(ordinal)
            } else {
                owners[ordinal]
            };
            if node.visible {
                entries
                    .entry(text_owner)
                    .or_default()
                    .extend(node.text.iter().enumerate().map(|(index, fragment)| Entry {
                        bounds: fragment.bounds,
                        item: Item::Text(ordinal, index),
                    }));
            }
            dependencies[ordinal] = flags.dependency;
        }
        // Dependency summaries exclude the port itself, exactly as legacy
        // admission does. They include offscreen descendants, never a node budget.
        let mut descendant_dependencies: Vec<Option<usize>> = vec![None; tree.nodes.len()];
        for ordinal in (0..tree.nodes.len()).rev() {
            if let Some(parent) = parents[ordinal] {
                descendant_dependencies[parent] =
                    match (descendant_dependencies[parent], dependencies[ordinal]) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                dependencies[parent] = match (dependencies[parent], dependencies[ordinal]) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
        }
        let mut groups = BTreeMap::new();
        for &port in tree.scroll_index.scrollports.iter().rev() {
            let group = Spatial::build(entries.remove(&Some(port)).unwrap_or_default());
            let flags = &tree.scroll_index.nodes[port];
            let mut bounds = group.bounds();
            // Descendants can overflow on the other axis; only constrain axes
            // actually clipped by this port. This keeps portal queries sound.
            if flags.clip.x() {
                bounds.x = tree.nodes[port].content_bounds.x;
                bounds.width = tree.nodes[port].content_bounds.width;
            }
            if flags.clip.y() {
                bounds.y = tree.nodes[port].content_bounds.y;
                bounds.height = tree.nodes[port].content_bounds.height;
            }
            entries.entry(owners[port]).or_default().push(Entry {
                bounds,
                item: Item::Port(port),
            });
            groups.insert(Some(port), group);
        }
        groups.insert(
            None,
            Spatial::build(entries.remove(&None).unwrap_or_default()),
        );
        Backing {
            tree,
            parents,
            descendant_dependencies,
            groups,
            artwork: BTreeMap::new(),
            fixed_artwork: Spatial::default(),
        }
    }

    /// Project absolute requested offsets. Unsupported positioned dependencies
    /// return `None`; callers must then perform ordinary full layout.
    #[allow(clippy::must_use_candidate)]
    pub fn project(&self, offsets: &BTreeMap<String, ScrollOffset>) -> Option<ViewportProjection> {
        self.project_counted(offsets).0
    }

    /// Like `project`, retaining admission work even when projection rejects.
    #[must_use]
    pub fn project_counted(
        &self,
        offsets: &BTreeMap<String, ScrollOffset>,
    ) -> (Option<ViewportProjection>, ProjectionWork) {
        let mut work = ProjectionWork::default();
        let candidate = self.project_from(offsets, None, &mut work);
        (candidate, work)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "transactionally construct and populate the sparse viewport candidate"
    )]
    fn project_from(
        &self,
        offsets: &BTreeMap<String, ScrollOffset>,
        previous: Option<&ViewportProjection>,
        work: &mut ProjectionWork,
    ) -> Option<ViewportProjection> {
        let backing = &self.0;
        let mut positions = BTreeMap::new();
        let mut changed = 0;
        for &ordinal in &backing.tree.scroll_index.scrollports {
            work.scrollports += 1;
            let source = &backing.tree.nodes[ordinal];
            let flags = &backing.tree.scroll_index.nodes[ordinal];
            let requested = offsets.get(&source.key).copied().unwrap_or_default();
            let next = ScrollOffset {
                x: if flags.scroll.x() {
                    requested.x.min(
                        source
                            .content_extents
                            .width
                            .saturating_sub(source.content_bounds.width),
                    )
                } else {
                    0
                },
                y: if flags.scroll.y() {
                    requested.y.min(
                        source
                            .content_extents
                            .height
                            .saturating_sub(source.content_bounds.height),
                    )
                } else {
                    0
                },
            };
            let before = previous.map_or(source.scroll_offset, |projection| {
                projection.offset(ordinal)
            });
            if next != before {
                changed += 1;
                let depth = source.path.len();
                // Exclude this node's own dependency from its descendant summary.
                if backing.descendant_dependencies[ordinal].is_some_and(|anchor| anchor <= depth) {
                    return None;
                }
            }
            if next != source.scroll_offset {
                positions.insert(ordinal, next);
            }
        }
        if changed > 1 {
            return None;
        }
        let mut projection = ViewportProjection {
            retained: self.clone(),
            positions: Arc::new(positions),
            cache: Arc::new(Cache::default()),
        };
        let mut candidates = BTreeMap::<usize, Candidates>::new();
        projection.query_group(None, &mut candidates, work);
        let mut geometry = BTreeMap::new();
        let mut nodes = Vec::new();
        let mut ordinals = Vec::new();
        for (ordinal, candidates) in candidates {
            let scalar = projection.geometry(ordinal, &mut geometry);
            let source = &backing.tree.nodes[ordinal];
            let bounds_visible = intersects(scalar.bounds, scalar.clip)
                || intersects(scalar.content_bounds, scalar.clip);
            let regions: Vec<_> = candidates
                .regions
                .into_iter()
                .filter_map(|index| {
                    let rect = source.hit_regions[index].translated(scalar.dx, scalar.dy);
                    intersects(rect, scalar.clip).then_some(rect)
                })
                .collect();
            let text: Vec<_> = candidates
                .text
                .into_iter()
                .filter_map(|index| {
                    let fragment = &source.text[index];
                    let bounds = fragment.bounds.translated(scalar.tx, scalar.ty);
                    if !intersects(bounds, scalar.text_clip) {
                        return None;
                    }
                    let mut fragment = fragment.clone();
                    fragment.bounds = bounds;
                    Some(fragment)
                })
                .collect();
            if !bounds_visible && regions.is_empty() && text.is_empty() {
                continue;
            }
            work.projected_nodes += 1;
            work.projected_regions += regions.len();
            work.projected_fragments += text.len();
            let mut node = projection.make_node(ordinal, scalar, regions, text, false);
            // The compact cache intentionally has no full-document adjacency.
            node.children.clear();
            nodes.push(node);
            ordinals.push(ordinal);
        }
        work.geometry_nodes += geometry.len();
        projection.cache = Arc::new(Cache {
            nodes,
            ordinals,
            work: *work,
        });
        Some(projection)
    }
}

#[derive(Default)]
struct Candidates {
    regions: BTreeSet<usize>,
    text: BTreeSet<usize>,
}

#[derive(Default)]
struct Cache {
    nodes: Vec<ResolvedNode>,
    ordinals: Vec<usize>,
    work: ProjectionWork,
}

/// A candidate/committed viewport. Cloning shares immutable cache and backing;
/// reprojection never mutates either the preceding frame or the full layout.
#[derive(Clone)]
pub struct ViewportProjection {
    retained: RetainedLayout,
    positions: Arc<BTreeMap<usize, ScrollOffset>>,
    cache: Arc<Cache>,
}

#[derive(Clone, Copy)]
struct Geometry {
    dx: i64,
    dy: i64,
    tx: i64,
    ty: i64,
    bounds: CellRect,
    content_bounds: CellRect,
    clip: CellRect,
    text_clip: CellRect,
}

/// An artwork identity admitted for resource scheduling, never for paint/input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtworkCandidate {
    pub key: String,
    /// Positive-area intersection with the current viewport after clipping.
    /// A zero directional gap alone does not establish visibility.
    pub visible: bool,
    pub distance_cells: u64,
}

/// Bounded discovery. Truncated results are not guaranteed globally nearest.
#[derive(Debug, Default)]
pub struct ArtworkCandidates {
    pub candidates: Vec<ArtworkCandidate>,
    pub visited: usize,
    pub truncated: bool,
}

struct ArtworkQuery {
    result: ArtworkCandidates,
    budget: usize,
    limit: usize,
    selected: Option<usize>,
    window: CellRect,
    viewport: CellRect,
    direction: (i8, i8),
    geometry: BTreeMap<usize, Geometry>,
}

impl ArtworkQuery {
    const fn visit(&mut self) -> bool {
        if self.result.visited == self.budget {
            self.result.truncated = true;
            false
        } else {
            self.result.visited += 1;
            true
        }
    }
}

impl ViewportProjection {
    /// Discover visible artwork and at most one viewport of directional
    /// lookahead within one scroll context. Only that context's clip is relaxed;
    /// nested scrollports and ancestor clips remain authoritative.
    ///
    /// Every spatial, geometry (including cache hits), and portal visit consumes
    /// budget. Exhaustion returns partial results with `truncated` set. Neither
    /// visible projection caches nor hit geometry are changed.
    /// Returns `None` for invalid directions or unknown/non-scrollport keys.
    #[allow(clippy::must_use_candidate)]
    pub fn artwork_candidates(
        &self,
        scrollport: Option<&str>,
        direction: (i8, i8),
        visit_budget: usize,
        candidate_limit: usize,
    ) -> Option<ArtworkCandidates> {
        if !matches!(direction, (-1..=1, 0) | (0, 1 | -1)) {
            return None;
        }
        let selected = if let Some(key) = scrollport {
            let ordinal = *self.retained.0.tree.indices.get(key)?;
            let flags = &self.retained.0.tree.scroll_index.nodes[ordinal];
            if !flags.scroll.x() && !flags.scroll.y() {
                return None;
            }
            Some(ordinal)
        } else {
            None
        };
        let screen = CellRect::new(
            0,
            0,
            u64::from(self.viewport().width),
            u64::from(self.viewport().height),
        );
        let mut query = ArtworkQuery {
            result: ArtworkCandidates::default(),
            budget: visit_budget,
            limit: candidate_limit,
            selected: None,
            window: screen,
            viewport: screen,
            direction,
            geometry: BTreeMap::new(),
        };
        if candidate_limit == 0 {
            query.result.truncated = true;
            return Some(query.result);
        }
        let viewport = if let Some(ordinal) = selected {
            let Some(geometry) = self.artwork_geometry(ordinal, &mut query) else {
                return Some(query.result);
            };
            geometry.content_bounds
        } else {
            screen
        };
        query.viewport = viewport;
        query.window = match direction {
            (0, 1) => viewport.union(viewport.translated(0, signed(viewport.height))),
            (0, -1) => viewport.union(viewport.translated(0, -signed(viewport.height))),
            (1, 0) => viewport.union(viewport.translated(signed(viewport.width), 0)),
            (-1, 0) => viewport.union(viewport.translated(-signed(viewport.width), 0)),
            _ => viewport,
        };
        query.selected = selected;
        query.geometry.clear();
        self.artwork_group(selected, &mut query);
        if selected.is_none_or(|ordinal| self.retained.0.parents[ordinal].is_none()) {
            // Fixed artwork never uses the expanded lookahead clip.
            query.selected = None;
            query.window = screen;
            query.geometry.clear();
            let fixed = &self.retained.0.fixed_artwork;
            self.artwork_spatial(fixed, fixed.root(), screen, &mut query);
        }
        query
            .result
            .candidates
            .sort_by(|a, b| (a.distance_cells, &a.key).cmp(&(b.distance_cells, &b.key)));
        Some(query.result)
    }

    fn artwork_geometry(&self, ordinal: usize, query: &mut ArtworkQuery) -> Option<Geometry> {
        if !query.visit() {
            return None;
        }
        if let Some(&geometry) = query.geometry.get(&ordinal) {
            return Some(geometry);
        }
        let backing = &self.retained.0;
        let source = &backing.tree.nodes[ordinal];
        let flags = &backing.tree.scroll_index.nodes[ordinal];
        let parent = if let Some(parent) = backing.parents[ordinal] {
            Some(self.artwork_geometry(parent, query)?)
        } else {
            None
        };
        let (dx, dy) = if flags.fixed {
            (0, 0)
        } else {
            backing.parents[ordinal]
                .zip(parent)
                .map_or((0, 0), |(parent, geometry)| {
                    let base = backing.tree.nodes[parent].scroll_offset;
                    let next = self.offset(parent);
                    (
                        geometry.dx + signed(base.x) - signed(next.x),
                        geometry.dy + signed(base.y) - signed(next.y),
                    )
                })
        };
        let content_bounds = source.content_bounds.translated(dx, dy);
        let clip = if flags.fixed {
            source.clip
        } else {
            parent.map_or_else(
                || {
                    if query.selected.is_none() || query.selected == Some(ordinal) {
                        query.window
                    } else {
                        source.clip
                    }
                },
                |geometry| geometry.text_clip,
            )
        };
        let mut text_clip = clip;
        let own_clip = if query.selected == Some(ordinal) {
            query.window
        } else {
            content_bounds
        };
        if flags.clip.x() {
            text_clip = clip_axis(text_clip, own_clip, true);
        }
        if flags.clip.y() {
            text_clip = clip_axis(text_clip, own_clip, false);
        }
        let base = source.scroll_offset;
        let next = self.offset(ordinal);
        let geometry = Geometry {
            dx,
            dy,
            tx: dx + signed(base.x) - signed(next.x),
            ty: dy + signed(base.y) - signed(next.y),
            bounds: source.bounds.translated(dx, dy),
            content_bounds,
            clip,
            text_clip,
        };
        query.geometry.insert(ordinal, geometry);
        Some(geometry)
    }

    fn artwork_group(&self, owner: Option<usize>, query: &mut ArtworkQuery) {
        let Some(group) = self.retained.0.artwork.get(&owner) else {
            return;
        };
        let (dx, dy, clip) = if let Some(owner) = owner {
            let Some(geometry) = self.artwork_geometry(owner, query) else {
                return;
            };
            (
                geometry.tx,
                geometry.ty,
                geometry.text_clip.intersection(query.window),
            )
        } else {
            (0, 0, query.window)
        };
        self.artwork_spatial(group, group.root(), clip.translated(-dx, -dy), query);
    }

    fn artwork_spatial(
        &self,
        spatial: &Spatial,
        subtree: Subtree,
        window: CellRect,
        query: &mut ArtworkQuery,
    ) {
        if !query.visit() || !intersects(spatial.subtree_bounds(subtree), window) {
            return;
        }
        match spatial.view(subtree) {
            SpatialView::Empty => {}
            SpatialView::Branch(left, right) => {
                self.artwork_spatial(spatial, left, window, query);
                if query.result.visited < query.budget
                    && query.result.candidates.len() < query.limit
                {
                    self.artwork_spatial(spatial, right, window, query);
                } else {
                    query.result.truncated = true;
                }
            }
            SpatialView::Leaf(entry) => match entry.item {
                Item::Port(ordinal) => {
                    if query.visit() {
                        self.artwork_group(Some(ordinal), query);
                    }
                }
                Item::Content(ordinal) => {
                    let Some(geometry) = self.artwork_geometry(ordinal, query) else {
                        return;
                    };
                    let bounds = geometry
                        .content_bounds
                        .intersection(geometry.clip)
                        .intersection(query.window);
                    if bounds.width == 0 || bounds.height == 0 {
                        return;
                    }
                    if query.result.candidates.len() == query.limit {
                        query.result.truncated = true;
                        return;
                    }
                    let visible = intersects(bounds, query.viewport);
                    let distance = if visible {
                        0
                    } else {
                        match query.direction {
                            (0, 1) => bounds.y.saturating_sub(query.viewport.bottom()),
                            (0, -1) => query.viewport.y.saturating_sub(bounds.bottom()),
                            (1, 0) => bounds.x.saturating_sub(query.viewport.right()),
                            (-1, 0) => query.viewport.x.saturating_sub(bounds.right()),
                            _ => 0,
                        }
                        .max(0)
                        .unsigned_abs()
                    };
                    query.result.candidates.push(ArtworkCandidate {
                        key: self.retained.0.tree.nodes[ordinal].key.clone(),
                        visible,
                        distance_cells: distance,
                    });
                }
                _ => {}
            },
        }
    }

    /// Prepare another transactional candidate from this committed projection.
    #[allow(clippy::must_use_candidate)]
    pub fn reproject(&self, offsets: &BTreeMap<String, ScrollOffset>) -> Option<Self> {
        self.reproject_counted(offsets).0
    }

    /// Like `reproject`, retaining work for rejected candidates too.
    #[must_use]
    pub fn reproject_counted(
        &self,
        offsets: &BTreeMap<String, ScrollOffset>,
    ) -> (Option<Self>, ProjectionWork) {
        let mut work = ProjectionWork::default();
        let candidate = self.retained.project_from(offsets, Some(self), &mut work);
        (candidate, work)
    }

    #[must_use]
    pub fn viewport(&self) -> Size {
        self.retained.0.tree.viewport
    }

    /// Compact paint-order candidates. Text and hit-region vectors contain only
    /// viewport candidates and children are omitted; use `node` for complete
    /// adjacency and arbitrary-node geometry.
    #[must_use]
    pub fn visible_nodes(&self) -> &[ResolvedNode] {
        &self.cache.nodes
    }

    /// Original full-tree ordinals, corresponding one-to-one to visible nodes.
    #[must_use]
    pub fn visible_ordinals(&self) -> &[usize] {
        &self.cache.ordinals
    }

    #[must_use]
    pub fn work(&self) -> ProjectionWork {
        self.cache.work
    }

    /// Complete transformed node, including offscreen fragments, for explicit
    /// focus/capture and ancestry queries. Cost is this node and its ancestors,
    /// not the number of loaded siblings or descendants.
    #[allow(clippy::must_use_candidate)]
    pub fn node(&self, key: &str) -> Option<ResolvedNode> {
        let &ordinal = self.retained.0.tree.indices.get(key)?;
        let geometry = self.geometry(ordinal, &mut BTreeMap::new());
        let source = &self.retained.0.tree.nodes[ordinal];
        let regions = source
            .hit_regions
            .iter()
            .map(|rect| rect.translated(geometry.dx, geometry.dy))
            .collect();
        let text = source
            .text
            .iter()
            .map(|fragment| {
                let mut fragment = fragment.clone();
                fragment.bounds = fragment.bounds.translated(geometry.tx, geometry.ty);
                fragment
            })
            .collect();
        Some(self.make_node(ordinal, geometry, regions, text, true))
    }

    /// Scalar projected geometry for ancestry/input queries. Omits adjacency,
    /// text and hit regions; unlike `node`, cost is independent of child count.
    #[allow(clippy::must_use_candidate)]
    pub fn geometry_node(&self, key: &str) -> Option<ResolvedNode> {
        let &ordinal = self.retained.0.tree.indices.get(key)?;
        let geometry = self.geometry(ordinal, &mut BTreeMap::new());
        Some(self.make_node(ordinal, geometry, Vec::new(), Vec::new(), false))
    }

    /// Topmost visible source geometry; unlike legacy fallback logic, an empty
    /// filtered region vector never turns an inline span into a bounding-box hit.
    #[allow(clippy::must_use_candidate)]
    pub fn hit_test(&self, x: i64, y: i64) -> Option<&ResolvedNode> {
        self.cache
            .nodes
            .iter()
            .zip(&self.cache.ordinals)
            .rev()
            .find_map(|(node, &ordinal)| {
                let source = &self.retained.0.tree.nodes[ordinal];
                (node.visible
                    && node.clip.contains(x, y)
                    && if source.hit_regions.is_empty() {
                        node.bounds.contains(x, y)
                    } else {
                        node.hit_regions.iter().any(|rect| rect.contains(x, y))
                    })
                .then_some(node)
            })
    }

    fn offset(&self, ordinal: usize) -> ScrollOffset {
        self.positions
            .get(&ordinal)
            .copied()
            .unwrap_or(self.retained.0.tree.nodes[ordinal].scroll_offset)
    }

    fn geometry(&self, ordinal: usize, cache: &mut BTreeMap<usize, Geometry>) -> Geometry {
        if let Some(&geometry) = cache.get(&ordinal) {
            return geometry;
        }
        let backing = &self.retained.0;
        let source = &backing.tree.nodes[ordinal];
        let flags = &backing.tree.scroll_index.nodes[ordinal];
        let parent = backing.parents[ordinal].map(|parent| self.geometry(parent, cache));
        let (dx, dy) = if flags.fixed {
            (0, 0)
        } else {
            backing.parents[ordinal]
                .zip(parent)
                .map_or((0, 0), |(ordinal, geometry)| {
                    let base = backing.tree.nodes[ordinal].scroll_offset;
                    let next = self.offset(ordinal);
                    (
                        geometry.dx + signed(base.x) - signed(next.x),
                        geometry.dy + signed(base.y) - signed(next.y),
                    )
                })
        };
        let base = source.scroll_offset;
        let next = self.offset(ordinal);
        let clip = if flags.fixed {
            source.clip
        } else {
            parent.map_or(source.clip, |geometry| geometry.text_clip)
        };
        let content_bounds = source.content_bounds.translated(dx, dy);
        let mut text_clip = clip;
        if flags.clip.x() {
            text_clip = clip_axis(text_clip, content_bounds, true);
        }
        if flags.clip.y() {
            text_clip = clip_axis(text_clip, content_bounds, false);
        }
        let geometry = Geometry {
            dx,
            dy,
            tx: dx + signed(base.x) - signed(next.x),
            ty: dy + signed(base.y) - signed(next.y),
            bounds: source.bounds.translated(dx, dy),
            content_bounds,
            clip,
            text_clip,
        };
        cache.insert(ordinal, geometry);
        geometry
    }

    fn make_node(
        &self,
        ordinal: usize,
        geometry: Geometry,
        hit_regions: Vec<CellRect>,
        text: Vec<InlineFragment>,
        complete: bool,
    ) -> ResolvedNode {
        let source = &self.retained.0.tree.nodes[ordinal];
        ResolvedNode {
            key: source.key.clone(),
            path: source.path.clone(),
            parent_key: source.parent_key.clone(),
            children: if complete {
                source.children.clone()
            } else {
                Vec::new()
            },
            bounds: geometry.bounds,
            clip: geometry.clip,
            content_bounds: geometry.content_bounds,
            text_clip: geometry.text_clip,
            content_extents: source.content_extents,
            scroll_offset: self.offset(ordinal),
            text_origin: (
                source.text_origin.0 + geometry.tx,
                source.text_origin.1 + geometry.ty,
            ),
            paint_order: source.paint_order,
            visible: source.visible,
            hit_regions,
            text,
            style: source.style.clone(),
            decoration: source.decoration,
        }
    }

    fn query_group(
        &self,
        owner: Option<usize>,
        candidates: &mut BTreeMap<usize, Candidates>,
        work: &mut ProjectionWork,
    ) {
        let backing = &self.retained.0;
        let Some(group) = backing.groups.get(&owner) else {
            return;
        };
        let mut geometry = BTreeMap::new();
        let (dx, dy, clip) = owner.map_or_else(
            || {
                (
                    0,
                    0,
                    CellRect::new(
                        0,
                        0,
                        u64::from(self.viewport().width),
                        u64::from(self.viewport().height),
                    ),
                )
            },
            |ordinal| {
                let geometry = self.geometry(ordinal, &mut geometry);
                (geometry.tx, geometry.ty, geometry.text_clip)
            },
        );
        work.geometry_nodes += geometry.len();
        let mut found = Vec::new();
        group.query(clip.translated(-dx, -dy), work, &mut found);
        for item in found {
            match item {
                Item::Bounds(ordinal) | Item::Content(ordinal) => {
                    candidates.entry(ordinal).or_default();
                }
                Item::Text(ordinal, index) => {
                    candidates.entry(ordinal).or_default().text.insert(index);
                }
                Item::Region(ordinal, index) => {
                    candidates.entry(ordinal).or_default().regions.insert(index);
                }
                Item::Port(ordinal) => self.query_group(Some(ordinal), candidates, work),
            }
        }
    }
}

#[cfg(test)]
mod artwork_tests {
    use super::super::{Axes, LogicalSize, ScrollIndex, ScrollNode};
    use super::*;

    // Exact cell geometry keeps these query regressions independent of text/font
    // measurement. Paths and scroll ownership mirror a complete layout baseline.
    fn node(key: &str, parent: Option<&str>, bounds: CellRect) -> ResolvedNode {
        ResolvedNode {
            key: key.into(),
            path: Vec::new(),
            parent_key: parent.map(str::to_owned),
            children: Vec::new(),
            bounds,
            clip: CellRect::new(0, 0, 20, 10),
            content_bounds: bounds,
            text_clip: CellRect::new(0, 0, 20, 10),
            content_extents: LogicalSize {
                width: bounds.width,
                height: bounds.height,
            },
            scroll_offset: ScrollOffset::default(),
            text_origin: (bounds.x, bounds.y),
            paint_order: 0,
            visible: true,
            hit_regions: Vec::new(),
            text: Vec::new(),
            style: super::super::TextStyle::default(),
            decoration: super::super::BoxDecoration::default(),
        }
    }

    fn fixture(loaded: usize) -> (RetainedLayout, ViewportProjection) {
        let mut nodes = vec![node("root", None, CellRect::new(0, 0, 20, 10))];
        nodes[0].content_extents.height = 100_000;
        for (key, y) in [("visible", 2), ("near", 12), ("later", 22)] {
            nodes.push(node(key, Some("root"), CellRect::new(1, y, 4, 2)));
        }
        for index in 0..loaded {
            nodes.push(node(
                &format!("distant-{index}"),
                Some("root"),
                CellRect::new(1, 100 + i64::try_from(index).unwrap() * 20, 4, 2),
            ));
        }
        let indices: BTreeMap<_, _> = nodes
            .iter()
            .enumerate()
            .map(|(ordinal, node)| (node.key.clone(), ordinal))
            .collect();
        let mut flags: Vec<_> = nodes
            .iter()
            .enumerate()
            .map(|(ordinal, node)| ScrollNode {
                parent: node.parent_key.as_ref().map(|key| indices[key]),
                end: ordinal + 1,
                ..ScrollNode::default()
            })
            .collect();
        flags[0].scroll = Axes::new(false, true);
        flags[0].clip = Axes::new(true, true);
        flags[0].end = nodes.len();
        for (ordinal, node) in nodes.iter_mut().enumerate() {
            node.paint_order = ordinal;
            if ordinal > 0 {
                node.path = vec![ordinal - 1];
            }
        }
        nodes[0].children = nodes.iter().skip(1).map(|node| node.key.clone()).collect();
        let keys = nodes
            .iter()
            .skip(1)
            .map(|node| node.key.clone())
            .collect::<Vec<_>>();
        let tree = Arc::new(LayoutTree {
            root_key: "root".into(),
            viewport: Size::new(20, 10),
            nodes,
            indices,
            scroll_index: Arc::new(ScrollIndex {
                nodes: flags,
                scrollports: vec![0],
            }),
            records: Arc::default(),
        });
        let retained = RetainedLayout::with_artwork(tree, &keys);
        let projection = retained.project(&BTreeMap::new()).unwrap();
        (retained, projection)
    }

    fn identities(result: &ArtworkCandidates) -> Vec<(&str, u64)> {
        result
            .candidates
            .iter()
            .map(|candidate| (candidate.key.as_str(), candidate.distance_cells))
            .collect()
    }

    #[test]
    fn artwork_touching_boundary_is_not_visible_but_partial_intersection_is() {
        let (_, initial) = fixture(0);
        // "near" begins exactly at the bottom of root after this scroll.
        let touching = initial
            .reproject(&BTreeMap::from([(
                "root".into(),
                ScrollOffset { x: 0, y: 2 },
            )]))
            .unwrap();
        let before = format!("{:?}", touching.visible_nodes());
        let hit_before = touching.hit_test(2, 9).map(|node| node.key.clone());
        let down = touching
            .artwork_candidates(Some("root"), (0, 1), 256, 32)
            .unwrap();
        let near = down
            .candidates
            .iter()
            .find(|candidate| candidate.key == "near")
            .unwrap();
        assert_eq!(near.distance_cells, 0);
        assert!(
            !near.visible,
            "half-open boundary contact is lookahead, not visibility"
        );
        let reverse = touching
            .artwork_candidates(Some("root"), (0, -1), 256, 32)
            .unwrap();
        assert!(
            !reverse
                .candidates
                .iter()
                .any(|candidate| candidate.key == "near")
        );
        assert_eq!(format!("{:?}", touching.visible_nodes()), before);
        assert_eq!(
            touching.hit_test(2, 9).map(|node| node.key.clone()),
            hit_before
        );
        let partial = touching
            .reproject(&BTreeMap::from([(
                "root".into(),
                ScrollOffset { x: 0, y: 3 },
            )]))
            .unwrap();
        let down = partial
            .artwork_candidates(Some("root"), (0, 1), 256, 32)
            .unwrap();
        let near = down
            .candidates
            .iter()
            .find(|candidate| candidate.key == "near")
            .unwrap();
        assert_eq!(near.distance_cells, 0);
        assert!(near.visible, "one clipped row is genuinely visible");
    }

    #[test]
    fn artwork_loaded_nodes_do_not_expand_query_work() {
        let (_, small) = fixture(100);
        let (_, large) = fixture(1000);
        for projection in [&small, &large] {
            let result = projection
                .artwork_candidates(Some("root"), (0, 1), 256, 32)
                .unwrap();
            assert_eq!(identities(&result), [("visible", 0), ("near", 2)]);
            assert!(!result.truncated);
            assert!(result.visited <= 256);
        }
        // Tree depth may differ; work must remain bounded, not proportional to
        // loaded siblings. Both baselines must finish well below admission cap.
        let small_work = small
            .artwork_candidates(Some("root"), (0, 1), 256, 32)
            .unwrap()
            .visited;
        let large_work = large
            .artwork_candidates(Some("root"), (0, 1), 256, 32)
            .unwrap()
            .visited;
        assert!(large_work <= small_work + 32);
    }

    #[test]
    fn artwork_direction_reversal_preserves_paint_and_hit_geometry() {
        let (_, initial) = fixture(100);
        let projection = initial
            .reproject(&BTreeMap::from([(
                "root".into(),
                ScrollOffset { x: 0, y: 10 },
            )]))
            .unwrap();
        let before = format!("{:?}", projection.visible_nodes());
        let hit_before = projection.hit_test(2, 3).map(|node| node.key.clone());
        let geometry_before = format!("{:?}", projection.geometry_node("near"));
        let down = projection
            .artwork_candidates(Some("root"), (0, 1), 256, 32)
            .unwrap();
        let up = projection
            .artwork_candidates(Some("root"), (0, -1), 256, 32)
            .unwrap();
        let still = projection
            .artwork_candidates(Some("root"), (0, 0), 256, 32)
            .unwrap();
        assert_eq!(identities(&down), [("near", 0), ("later", 2)]);
        assert_eq!(identities(&up), [("near", 0), ("visible", 6)]);
        assert_eq!(identities(&still), [("near", 0)]);
        assert_eq!(format!("{:?}", projection.visible_nodes()), before);
        assert_eq!(
            projection.hit_test(2, 3).map(|node| node.key.clone()),
            hit_before
        );
        assert_eq!(
            format!("{:?}", projection.geometry_node("near")),
            geometry_before
        );
    }

    #[test]
    fn artwork_horizontal_lookahead_is_one_viewport_and_clips_cross_axis() {
        let (retained, _) = fixture(0);
        let mut tree = (*retained.0.tree).clone();
        tree.nodes[0].content_extents = LogicalSize::new(100_000, 10);
        for node in tree.nodes.iter_mut().skip(1) {
            node.bounds = CellRect::new(node.bounds.y, 1, 2, 2);
            node.content_bounds = node.bounds;
            node.text_origin = (node.bounds.x, node.bounds.y);
        }
        // At x=22 this remains within a single 20-cell lookahead. Move it
        // outside the perpendicular viewport to ensure it is not admitted.
        tree.nodes[3].bounds.y = 12;
        tree.nodes[3].content_bounds.y = 12;
        let mut flags: Vec<_> = tree
            .nodes
            .iter()
            .enumerate()
            .map(|(ordinal, _)| ScrollNode {
                parent: (ordinal > 0).then_some(0),
                end: ordinal + 1,
                ..ScrollNode::default()
            })
            .collect();
        flags[0].scroll = Axes::new(true, false);
        flags[0].clip = Axes::new(true, true);
        tree.scroll_index = Arc::new(ScrollIndex {
            nodes: flags,
            scrollports: vec![0],
        });
        let keys = ["visible", "near", "later"].map(str::to_owned);
        let retained = RetainedLayout::with_artwork(Arc::new(tree), &keys);
        let initial = retained.project(&BTreeMap::new()).unwrap();
        let projection = initial
            .reproject(&BTreeMap::from([(
                "root".into(),
                ScrollOffset { x: 10, y: 0 },
            )]))
            .unwrap();
        let right = projection
            .artwork_candidates(Some("root"), (1, 0), 256, 32)
            .unwrap();
        let left = projection
            .artwork_candidates(Some("root"), (-1, 0), 256, 32)
            .unwrap();
        assert_eq!(identities(&right), [("near", 0)]);
        assert_eq!(identities(&left), [("near", 0), ("visible", 6)]);
    }

    #[test]
    fn artwork_budget_and_candidate_caps_are_hard_limits() {
        let (_, projection) = fixture(1000);
        for budget in [0, 1, 2, 8, 16] {
            let result = projection
                .artwork_candidates(Some("root"), (0, 1), budget, 32)
                .unwrap();
            assert!(result.visited <= budget);
            assert!(result.truncated);
        }
        let capped = projection
            .artwork_candidates(Some("root"), (0, 1), 256, 1)
            .unwrap();
        assert!(capped.candidates.len() <= 1);
        assert!(capped.truncated);
        let zero = projection
            .artwork_candidates(Some("root"), (0, 1), 256, 0)
            .unwrap();
        assert_eq!(zero.candidates, []);
        assert!(zero.truncated);
        assert!(
            projection
                .artwork_candidates(Some("missing"), (0, 1), 256, 32)
                .is_none()
        );
        assert!(
            projection
                .artwork_candidates(Some("near"), (0, 1), 256, 32)
                .is_none()
        );
        assert!(
            projection
                .artwork_candidates(None, (1, 1), 256, 32)
                .is_none()
        );
        assert!(
            projection
                .artwork_candidates(None, (0, 2), 256, 32)
                .is_none()
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "self-contained exact-geometry fixture covering nested clipping, hidden ancestry and fixed artwork"
    )]
    fn artwork_nested_clips_hidden_ancestors_and_fixed_bounds() {
        let (retained, _) = fixture(0);
        let mut tree = (*retained.0.tree).clone();
        let mut flags = Vec::new();
        for source in &tree.scroll_index.nodes {
            flags.push(ScrollNode {
                parent: source.parent,
                end: source.end,
                scroll: Axes::new(source.scroll.x(), source.scroll.y()),
                clip: Axes::new(source.clip.x(), source.clip.y()),
                dependency: source.dependency,
                fixed: source.fixed,
            });
        }
        let mut ports = vec![0];
        let mut add = |key: &str, parent: &str, bounds: CellRect, visible, scroll, fixed| {
            let ordinal = tree.nodes.len();
            let parent_ordinal = tree.indices[parent];
            let mut value = node(key, Some(parent), bounds);
            value.visible = visible;
            value.path = tree.nodes[parent_ordinal].path.clone();
            value.path.push(ordinal);
            value.paint_order = ordinal;
            tree.nodes[parent_ordinal].children.push(key.into());
            tree.indices.insert(key.into(), ordinal);
            tree.nodes.push(value);
            flags.push(ScrollNode {
                parent: Some(parent_ordinal),
                end: ordinal + 1,
                scroll: Axes::new(false, scroll),
                clip: Axes::new(scroll, scroll),
                fixed,
                ..ScrollNode::default()
            });
            if scroll {
                ports.push(ordinal);
            }
        };
        add(
            "nested",
            "root",
            CellRect::new(10, 2, 8, 4),
            true,
            true,
            false,
        );
        add(
            "nested-visible",
            "nested",
            CellRect::new(11, 3, 2, 2),
            true,
            false,
            false,
        );
        add(
            "nested-clipped",
            "nested",
            CellRect::new(11, 8, 2, 2),
            true,
            false,
            false,
        );
        add(
            "hidden",
            "root",
            CellRect::new(1, 12, 4, 4),
            false,
            false,
            false,
        );
        add(
            "hidden-child",
            "hidden",
            CellRect::new(1, 12, 2, 2),
            true,
            false,
            false,
        );
        add(
            "fixed-visible",
            "root",
            CellRect::new(15, 1, 2, 2),
            true,
            false,
            true,
        );
        add(
            "fixed-offscreen",
            "root",
            CellRect::new(15, 12, 2, 2),
            true,
            false,
            true,
        );
        add(
            "clip",
            "root",
            CellRect::new(5, 12, 4, 2),
            true,
            false,
            false,
        );
        add(
            "ancestor-clipped",
            "clip",
            CellRect::new(5, 15, 2, 2),
            true,
            false,
            false,
        );
        add(
            "near-port",
            "root",
            CellRect::new(10, 12, 8, 4),
            true,
            true,
            false,
        );
        add(
            "near-port-visible",
            "near-port",
            CellRect::new(11, 13, 2, 2),
            true,
            false,
            false,
        );
        add(
            "near-port-clipped",
            "near-port",
            CellRect::new(11, 18, 2, 2),
            true,
            false,
            false,
        );
        flags[tree.indices["clip"]].clip = Axes::new(true, true);
        let keys = [
            "nested-visible",
            "nested-clipped",
            "hidden-child",
            "fixed-visible",
            "fixed-offscreen",
            "ancestor-clipped",
            "near-port-visible",
            "near-port-clipped",
        ]
        .map(str::to_owned);
        tree.scroll_index = Arc::new(ScrollIndex {
            nodes: flags,
            scrollports: ports,
        });
        let retained = RetainedLayout::with_artwork(Arc::new(tree), &keys);
        let projection = retained.project(&BTreeMap::new()).unwrap();
        let fixed_before = projection.geometry_node("fixed-visible").unwrap().bounds;
        let hit_before = projection.hit_test(11, 8).map(|node| node.key.clone());
        let paint_before = format!("{:?}", projection.visible_nodes());
        let result = projection
            .artwork_candidates(Some("root"), (0, 1), 256, 32)
            .unwrap();
        assert_eq!(
            identities(&result),
            [
                ("fixed-visible", 0),
                ("nested-visible", 0),
                ("near-port-visible", 3)
            ]
        );
        assert_eq!(
            result
                .candidates
                .iter()
                .map(|candidate| (candidate.key.as_str(), candidate.visible))
                .collect::<Vec<_>>(),
            [
                ("fixed-visible", true),
                ("nested-visible", true),
                ("near-port-visible", false)
            ]
        );
        let nested = projection
            .artwork_candidates(Some("nested"), (0, 1), 256, 32)
            .unwrap();
        assert_eq!(
            identities(&nested),
            [("nested-visible", 0), ("nested-clipped", 2)]
        );
        // Querying one nested scroll context must not admit sibling/fixed images.
        assert!(
            !nested
                .candidates
                .iter()
                .any(|candidate| candidate.key.starts_with("fixed"))
        );
        assert_eq!(
            projection.geometry_node("fixed-visible").unwrap().bounds,
            fixed_before
        );
        assert_eq!(
            projection.hit_test(11, 8).map(|node| node.key.clone()),
            hit_before
        );
        assert_eq!(format!("{:?}", projection.visible_nodes()), paint_before);
    }
}

#[cfg(test)]
mod spatial_tests {
    use super::*;

    /// The previous boxed hierarchy, kept as an executable specification of
    /// tree shape: flat storage must preserve leaf order and node bounds exactly,
    /// because budgeted artwork traversal depends on visiting order.
    enum Reference {
        Empty,
        Leaf(CellRect, usize),
        Branch(CellRect, Box<Self>, Box<Self>),
    }

    impl Reference {
        fn build(mut entries: Vec<(CellRect, usize)>) -> Self {
            match entries.len() {
                0 => Self::Empty,
                1 => {
                    let (bounds, id) = entries.pop().unwrap();
                    Self::Leaf(bounds, id)
                }
                _ => {
                    let bounds = entries
                        .iter()
                        .map(|entry| entry.0)
                        .reduce(CellRect::union)
                        .unwrap();
                    if bounds.width > bounds.height {
                        entries.sort_by_key(|entry| entry.0.x + signed(entry.0.width) / 2);
                    } else {
                        entries.sort_by_key(|entry| entry.0.y + signed(entry.0.height) / 2);
                    }
                    let right = entries.split_off(entries.len() / 2);
                    Self::Branch(
                        bounds,
                        Box::new(Self::build(entries)),
                        Box::new(Self::build(right)),
                    )
                }
            }
        }

        // Preorder (bounds, leaf id) sequence with the exact visit accounting.
        fn walk(
            &self,
            window: CellRect,
            visited: &mut usize,
            out: &mut Vec<(CellRect, Option<usize>)>,
        ) {
            *visited += 1;
            let bounds = match self {
                Self::Empty => CellRect::default(),
                Self::Leaf(bounds, _) | Self::Branch(bounds, ..) => *bounds,
            };
            if !intersects(bounds, window) {
                return;
            }
            match self {
                Self::Empty => {}
                Self::Leaf(bounds, id) => out.push((*bounds, Some(*id))),
                Self::Branch(bounds, left, right) => {
                    out.push((*bounds, None));
                    left.walk(window, visited, out);
                    right.walk(window, visited, out);
                }
            }
        }
    }

    fn walk(
        spatial: &Spatial,
        subtree: Subtree,
        window: CellRect,
        visited: &mut usize,
        out: &mut Vec<(CellRect, Option<usize>)>,
    ) {
        *visited += 1;
        if !intersects(spatial.subtree_bounds(subtree), window) {
            return;
        }
        match spatial.view(subtree) {
            SpatialView::Empty => {}
            SpatialView::Leaf(entry) => {
                let Item::Bounds(id) = entry.item else {
                    unreachable!("test entries are bounds")
                };
                out.push((entry.bounds, Some(id)));
            }
            SpatialView::Branch(left, right) => {
                out.push((spatial.subtree_bounds(subtree), None));
                walk(spatial, left, window, visited, out);
                walk(spatial, right, window, visited, out);
            }
        }
    }

    #[test]
    fn flat_hierarchy_matches_boxed_shape_order_bounds_and_work() {
        // Deterministic LCG; includes duplicate centers to exercise stable ties.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |modulus: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) % modulus
        };
        for len in [0_usize, 1, 2, 3, 7, 64, 257, 1000] {
            let rects: Vec<_> = (0..len)
                .map(|id| {
                    let rect = CellRect::new(
                        i64::try_from(next(40)).unwrap() * if id % 5 == 0 { 1 } else { 3 },
                        i64::try_from(next(120)).unwrap(),
                        next(9) + 1,
                        next(5) + 1,
                    );
                    (rect, id)
                })
                .collect();
            let reference = Reference::build(rects.clone());
            let spatial = Spatial::build(
                rects
                    .iter()
                    .map(|&(bounds, id)| Entry {
                        bounds,
                        item: Item::Bounds(id),
                    })
                    .collect(),
            );
            assert_eq!(spatial.nodes.len(), len.saturating_sub(1));
            for window in [
                CellRect::new(-10, -10, 1000, 1000),
                CellRect::new(20, 30, 15, 12),
                CellRect::new(500, 500, 3, 3),
            ] {
                let (mut expected, mut actual) = (Vec::new(), Vec::new());
                let (mut expected_visits, mut actual_visits) = (0, 0);
                reference.walk(window, &mut expected_visits, &mut expected);
                walk(
                    &spatial,
                    spatial.root(),
                    window,
                    &mut actual_visits,
                    &mut actual,
                );
                assert_eq!(actual, expected, "len={len} window={window:?}");
                assert_eq!(actual_visits, expected_visits);
                let mut work = ProjectionWork::default();
                let mut found = Vec::new();
                spatial.query(window, &mut work, &mut found);
                assert_eq!(work.spatial_entries, expected_visits);
                let leaves: Vec<_> = expected.iter().filter_map(|(_, id)| *id).collect();
                let found: Vec<_> = found
                    .into_iter()
                    .map(|item| match item {
                        Item::Bounds(id) => id,
                        _ => unreachable!(),
                    })
                    .collect();
                assert_eq!(found, leaves);
            }
        }
    }
}
