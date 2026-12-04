//! Scrollbars for scroll containers: geometry, paint, dragging and keys.
//!
//! Offsets are document units, like the geometry's.

use std::collections::BTreeMap;

use eframe::egui::{self, Color32, Pos2, Rect, Vec2, pos2};

use crate::geometry::{GeometrySnapshot, NodeGeometry};

/// Scrollbar thickness in document units (scaled by zoom).
///
/// egui's layout calculator reserves exactly this gutter
/// (`Calculator::with_scrollbar_size`), so a bar paints inside the gutter
/// between the padding box and the border. A bar without a reserved gutter
/// overlays the inner edge of the padding box instead.
pub const SCROLLBAR_GUTTER_WIDTH: f32 = 10.0;

/// Shortest thumb, in document units, so it stays grabbable.
const MIN_THUMB_LENGTH: f32 = 20.0;

/// Arrow-key step, in document units (about three lines, as in browsers).
const LINE_STEP: f32 = 40.0;

/// Fraction of the visible size a page key scrolls, as in browsers.
const PAGE_FRACTION: f32 = 0.875;

/// One painted scrollbar of a scroll container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrollbar {
    /// 0 for the horizontal bar, 1 for the vertical bar.
    pub axis: usize,
    /// The full track, in screen points.
    pub track: Rect,
    /// The thumb, in screen points.
    pub thumb: Rect,
}

impl Scrollbar {
    /// The bars of a node that scrolls on an axis (nonzero maximum offset).
    #[must_use]
    pub fn of<K>(node: &NodeGeometry<K>) -> Vec<Self> {
        let scale = node.transform.scale;
        let width = SCROLLBAR_GUTTER_WIDTH * scale;
        let scrolls = [node.scroll_max.x > 0.0, node.scroll_max.y > 0.0];
        // Bars sit in the gutter the calculator reserved past the padding box;
        // without one (or one too thin) they overlay the padding's inner edge.
        let reserved = |gutter: f32| if gutter + 0.01 >= width { gutter } else { 0.0 };
        let outer = Rect::from_min_max(
            node.padding_box.min,
            node.padding_box.max
                + egui::vec2(
                    reserved(node.scrollbar_gutter.x),
                    reserved(node.scrollbar_gutter.y),
                ),
        );
        let mut bars = Vec::new();
        for axis in [1, 0] {
            if !scrolls[axis] {
                continue;
            }
            let other = 1 - axis;
            let corner = if scrolls[other] { width } else { 0.0 };
            let track = if axis == 1 {
                Rect::from_min_max(
                    pos2(outer.right() - width, outer.top()),
                    pos2(outer.right(), outer.bottom() - corner),
                )
            } else {
                Rect::from_min_max(
                    pos2(outer.left(), outer.bottom() - width),
                    pos2(outer.right() - corner, outer.bottom()),
                )
            };
            if !track.is_positive() {
                continue;
            }
            let visible = node.content_box.size()[axis] / scale;
            let total = visible + node.scroll_max[axis];
            let length = track.size()[axis];
            let thumb_length = (length * visible / total)
                .max(MIN_THUMB_LENGTH * scale)
                .min(length);
            let start = (length - thumb_length) * node.scroll_offset[axis] / node.scroll_max[axis];
            let mut thumb = track;
            thumb.min[axis] = track.min[axis] + start;
            thumb.max[axis] = thumb.min[axis] + thumb_length;
            bars.push(Self { axis, track, thumb });
        }
        bars
    }

    /// The offset that puts the thumb's start at `thumb_start` (screen points
    /// along the axis), clamped to the node's scroll range.
    #[must_use]
    pub fn offset_for_thumb_start<K>(&self, node: &NodeGeometry<K>, thumb_start: f32) -> f32 {
        let axis = self.axis;
        let travel = self.track.size()[axis] - self.thumb.size()[axis];
        if travel <= 0.0 {
            return node.scroll_offset[axis];
        }
        ((thumb_start - self.track.min[axis]) / travel * node.scroll_max[axis])
            .clamp(0.0, node.scroll_max[axis])
    }

    /// The offset after clicking the track at `pointer`: one page toward it.
    #[must_use]
    pub fn offset_for_track_click<K>(&self, node: &NodeGeometry<K>, pointer: Pos2) -> f32 {
        let axis = self.axis;
        let page = node.content_box.size()[axis] / node.transform.scale * PAGE_FRACTION;
        let direction = if pointer[axis] < self.thumb.min[axis] {
            -1.0
        } else if pointer[axis] > self.thumb.max[axis] {
            1.0
        } else {
            0.0
        };
        page.mul_add(direction, node.scroll_offset[axis])
            .clamp(0.0, node.scroll_max[axis])
    }

    /// Paints the track and the thumb; `active` while hovered or dragged.
    pub fn paint(&self, painter: &egui::Painter, active: bool) {
        let radius = self.track.size()[1 - self.axis] / 2.0;
        painter.rect_filled(
            self.track,
            radius,
            Color32::from_rgba_unmultiplied(128, 128, 128, 28),
        );
        painter.rect_filled(
            self.thumb.shrink(1.0),
            radius,
            Color32::from_rgba_unmultiplied(160, 160, 160, if active { 220 } else { 150 }),
        );
    }
}

/// Bars to paint after each node.
///
/// A container's bars go after the last node it scrolls in paint order
/// (descendants through the containing-block chain), so they cover its
/// content but not later, unrelated content.
#[must_use]
pub fn paint_slots<K: Copy + Ord>(
    snapshot: &GeometrySnapshot<K>,
) -> BTreeMap<K, Vec<(K, Scrollbar)>> {
    let mut last: BTreeMap<K, K> = BTreeMap::new();
    for node in snapshot.paint_order() {
        let mut current = Some(node.key);
        while let Some(key) = current {
            let Some(ancestor) = snapshot.node(key) else {
                break;
            };
            if ancestor.scroll_max != Vec2::ZERO {
                last.insert(key, node.key);
            }
            current = ancestor.containing_block;
        }
    }
    let mut slots: BTreeMap<K, Vec<(K, Scrollbar)>> = BTreeMap::new();
    for (container, after) in last {
        let Some(node) = snapshot.node(container) else {
            continue;
        };
        if !node.visible {
            continue;
        }
        for bar in Scrollbar::of(node) {
            slots.entry(after).or_default().push((container, bar));
        }
    }
    slots
}

/// The scroll change for a navigation key, if any: the nearest scroll
/// container from `start` (the focused or hovered node) up its
/// containing-block chain that can move in the key's direction.
#[must_use]
pub fn key_scroll<K: Copy + Ord>(
    snapshot: &GeometrySnapshot<K>,
    offsets: &BTreeMap<K, Vec2>,
    start: K,
    key: egui::Key,
) -> Option<(K, Vec2)> {
    let mut current = Some(start);
    while let Some(candidate) = current {
        let node = snapshot.node(candidate)?;
        current = node.containing_block;
        let old = offsets
            .get(&candidate)
            .copied()
            .unwrap_or(node.scroll_offset)
            .clamp(Vec2::ZERO, node.scroll_max);
        let page = node.content_box.size() / node.transform.scale * PAGE_FRACTION;
        let mut next = old;
        match key {
            egui::Key::ArrowUp => next.y -= LINE_STEP,
            egui::Key::ArrowDown => next.y += LINE_STEP,
            egui::Key::ArrowLeft => next.x -= LINE_STEP,
            egui::Key::ArrowRight => next.x += LINE_STEP,
            egui::Key::PageUp => next.y -= page.y,
            egui::Key::PageDown => next.y += page.y,
            egui::Key::Home => next.y = 0.0,
            egui::Key::End => next.y = node.scroll_max.y,
            _ => return None,
        }
        let next = next.clamp(Vec2::ZERO, node.scroll_max);
        if next != old {
            return Some((candidate, next));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::GeometryViewport;
    use hyperchad_transformer::{Container, models::LayoutOverflow};

    fn scroller(offset: Vec2) -> GeometrySnapshot<usize> {
        let tree = Container {
            id: 1,
            calculated_width: Some(200.0),
            calculated_height: Some(100.0),
            overflow_y: LayoutOverflow::Scroll,
            children: vec![Container {
                id: 2,
                calculated_x: Some(0.0),
                calculated_y: Some(0.0),
                calculated_width: Some(200.0),
                calculated_height: Some(400.0),
                ..Container::default()
            }],
            ..Container::default()
        };
        GeometrySnapshot::build(
            &tree,
            GeometryViewport {
                rect: Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 100.0)),
                zoom: 1.0,
            },
            1,
            &BTreeMap::from([(1, offset)]),
            |node| Some(node.id),
        )
        .unwrap()
    }

    #[test]
    fn vertical_bar_thumb_tracks_offset_and_size() {
        let snapshot = scroller(Vec2::ZERO);
        let node = snapshot.node(1).unwrap();
        let bars = Scrollbar::of(node);
        assert_eq!(bars.len(), 1);
        let bar = bars[0];
        assert_eq!(bar.axis, 1);
        assert_eq!(bar.track.right(), 200.0);
        assert_eq!(bar.track.width(), SCROLLBAR_GUTTER_WIDTH);
        assert_eq!(bar.track.height(), 100.0);
        // 100 visible of 400: a quarter-length thumb at the top.
        assert!((bar.thumb.height() - 25.0).abs() < 1e-4);
        assert_eq!(bar.thumb.top(), 0.0);
        let end = scroller(egui::vec2(0.0, 300.0));
        let bar = Scrollbar::of(end.node(1).unwrap())[0];
        assert!((bar.thumb.bottom() - 100.0).abs() < 1e-4);
        // Dragging the thumb start maps linearly back to the offset.
        assert!((bar.offset_for_thumb_start(end.node(1).unwrap(), 37.5) - 150.0).abs() < 1e-3);
        assert_eq!(
            bar.offset_for_thumb_start(end.node(1).unwrap(), 500.0),
            300.0
        );
        // Clicking the track pages toward the pointer.
        assert!(
            (bar.offset_for_track_click(end.node(1).unwrap(), pos2(195.0, 10.0)) - 212.5).abs()
                < 1e-3
        );
        // The content does not scroll: no bar.
        assert_eq!(Scrollbar::of(end.node(2).unwrap()), []);
    }

    #[test]
    fn bars_paint_after_the_last_scrolled_node() {
        let snapshot = scroller(Vec2::ZERO);
        let slots = paint_slots(&snapshot);
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[&2][0].0, 1);
    }

    #[test]
    fn navigation_keys_scroll_the_nearest_container() {
        let snapshot = scroller(egui::vec2(0.0, 100.0));
        let offsets = BTreeMap::from([(1, egui::vec2(0.0, 100.0))]);
        let scroll =
            |key| key_scroll(&snapshot, &offsets, 2, key).map(|(key, offset)| (key, offset.y));
        assert_eq!(scroll(egui::Key::ArrowDown), Some((1, 140.0)));
        assert_eq!(scroll(egui::Key::ArrowUp), Some((1, 60.0)));
        assert_eq!(scroll(egui::Key::PageDown), Some((1, 187.5)));
        assert_eq!(scroll(egui::Key::PageUp), Some((1, 12.5)));
        assert_eq!(scroll(egui::Key::Home), Some((1, 0.0)));
        assert_eq!(scroll(egui::Key::End), Some((1, 300.0)));
        assert_eq!(scroll(egui::Key::ArrowLeft), None);
        assert_eq!(scroll(egui::Key::A), None);
    }
}
