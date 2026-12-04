//! Screen-space structural paint primitives. No egui layout allocation occurs here.

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, epaint::Vertex, pos2};
use hyperchad_color::Color;
use hyperchad_transformer::{Container, models::LayoutOverflow};

/// Convert straight-alpha document color; opacity is applied by the painter once.
pub(super) fn color(value: Color) -> Color32 {
    Color32::from_rgba_unmultiplied(value.r, value.g, value.b, value.a.unwrap_or(255))
}

/// CSS-normalized independent corner radii in TL, TR, BR, BL order.
pub(super) fn radii(node: &Container, rect: Rect, scale: f32) -> [f32; 4] {
    normalize_radii(
        [
            node.calculated_border_top_left_radius.unwrap_or(0.0) * scale,
            node.calculated_border_top_right_radius.unwrap_or(0.0) * scale,
            node.calculated_border_bottom_right_radius.unwrap_or(0.0) * scale,
            node.calculated_border_bottom_left_radius.unwrap_or(0.0) * scale,
        ],
        rect.width(),
        rect.height(),
    )
}

fn normalize_radii(mut radii: [f32; 4], width: f32, height: f32) -> [f32; 4] {
    for radius in &mut radii {
        *radius = if radius.is_finite() {
            radius.max(0.0)
        } else {
            0.0
        };
    }
    let mut factor = 1.0_f32;
    for (length, sum) in [
        (width, radii[0] + radii[1]),
        (width, radii[3] + radii[2]),
        (height, radii[0] + radii[3]),
        (height, radii[1] + radii[2]),
    ] {
        if sum > 0.0 {
            factor = factor.min(length.max(0.0) / sum);
        }
    }
    radii.map(|radius| radius * factor)
}

/// Quarter-circle samples, including both tangent endpoints.
fn arc(center: Pos2, radius: f32, start: f32, end: f32) -> Vec<Pos2> {
    (0_u16..=12)
        .map(|step| {
            let angle = (end - start).mul_add(f32::from(step) / 12.0, start);
            center + egui::vec2(angle.cos(), angle.sin()) * radius
        })
        .collect()
}

fn corners(rect: Rect, radii: [f32; 4]) -> [Vec<Pos2>; 4] {
    use std::f32::consts::{FRAC_PI_2, PI};
    [
        arc(
            pos2(rect.left() + radii[0], rect.top() + radii[0]),
            radii[0],
            PI,
            PI + FRAC_PI_2,
        ),
        arc(
            pos2(rect.right() - radii[1], rect.top() + radii[1]),
            radii[1],
            PI + FRAC_PI_2,
            PI * 2.0,
        ),
        arc(
            pos2(rect.right() - radii[2], rect.bottom() - radii[2]),
            radii[2],
            0.0,
            FRAC_PI_2,
        ),
        arc(
            pos2(rect.left() + radii[3], rect.bottom() - radii[3]),
            radii[3],
            FRAC_PI_2,
            PI,
        ),
    ]
}

/// Background and independent colored/weighted borders with rounded corners,
/// painted over the border box `rect` (CSS `background-clip: border-box`): the
/// borders sit inside it, around the padding box.
/// Border tessellation splits each corner between its two adjacent sides; there
/// are no full-rect strokes that would overwrite differently colored neighbors.
///
/// `clips` are the rounded overflow clips of ancestors ([`RoundedClip`]).
pub(super) fn box_paint(
    painter: &egui::Painter,
    node: &Container,
    rect: Rect,
    scale: f32,
    clips: &[RoundedClip],
) {
    if !rect.is_positive() {
        return;
    }
    let radii = radii(node, rect, scale);
    let outer = corners(rect, radii);
    if let Some(fill) = node.background {
        painter.add(clipped_polygon(
            outer.iter().flatten().copied().collect(),
            color(fill),
            clips,
        ));
    }
    let borders = [
        node.calculated_border_top,
        node.calculated_border_right,
        node.calculated_border_bottom,
        node.calculated_border_left,
    ];
    let mut widths =
        borders.map(|border| border.map_or(0.0, |(_, width)| (width * scale).max(0.0)));
    for (first, second, length) in [(1, 3, rect.width()), (0, 2, rect.height())] {
        let total = widths[first] + widths[second];
        if total > length {
            let factor = length / total;
            widths[first] *= factor;
            widths[second] *= factor;
        }
    }
    let inner_rect = Rect::from_min_max(
        pos2(rect.left() + widths[3], rect.top() + widths[0]),
        pos2(rect.right() - widths[1], rect.bottom() - widths[2]),
    );
    // Elliptical inner radii retain the outer curve's center for unequal widths.
    let mut inner = corners(inner_rect, radii);
    for (index, points) in inner.iter_mut().enumerate() {
        let (horizontal, vertical) = match index {
            0 => (widths[3], widths[0]),
            1 => (widths[1], widths[0]),
            2 => (widths[1], widths[2]),
            3 => (widths[3], widths[2]),
            _ => unreachable!(),
        };
        let origin = match index {
            0 => pos2(rect.left() + radii[0], rect.top() + radii[0]),
            1 => pos2(rect.right() - radii[1], rect.top() + radii[1]),
            2 => pos2(rect.right() - radii[2], rect.bottom() - radii[2]),
            3 => pos2(rect.left() + radii[3], rect.bottom() - radii[3]),
            _ => unreachable!(),
        };
        for (point, outside) in points.iter_mut().zip(&outer[index]) {
            let delta = *outside - origin;
            let radius = radii[index];
            *point = if radius > 0.0 {
                origin
                    + egui::vec2(
                        delta.x * (radius - horizontal).max(0.0) / radius,
                        delta.y * (radius - vertical).max(0.0) / radius,
                    )
            } else {
                match index {
                    0 => inner_rect.left_top(),
                    1 => inner_rect.right_top(),
                    2 => inner_rect.right_bottom(),
                    3 => inner_rect.left_bottom(),
                    _ => unreachable!(),
                }
            };
            *point = inner_rect.clamp(*point);
        }
    }
    for (side, border) in borders.iter().enumerate() {
        let Some((border_color, width)) = border else {
            continue;
        };
        if *width <= 0.0 {
            continue;
        }
        let start = side;
        let end = (side + 1) % 4;
        let outside: Vec<_> = outer[start][6..]
            .iter()
            .chain(&outer[end][..=6])
            .copied()
            .collect();
        let inside: Vec<_> = inner[start][6..]
            .iter()
            .chain(&inner[end][..=6])
            .copied()
            .collect();
        let mut mesh = egui::Mesh::default();
        for (&outside, &inside) in outside.iter().zip(&inside) {
            mesh.colored_vertex(outside, color(*border_color));
            mesh.colored_vertex(inside, color(*border_color));
        }
        for index in 0..(outside.len() - 1) {
            let index = u32::try_from(index * 2).expect("bounded corner tessellation");
            mesh.add_triangle(index, index + 1, index + 2);
            mesh.add_triangle(index + 1, index + 3, index + 2);
        }
        painter.add(Shape::mesh(clip_mesh(&mesh, clips)));
    }
}

/// A rounded clip: the inner border edge of a box with a border radius, as a
/// convex screen-space outline.
///
/// Content is clipped to it like CSS clips the content of an `overflow: hidden`
/// box (or an image) with rounded corners. Rectangular clipping stays with
/// egui's clip rect. Text and native widgets are clipped by the rectangle only.
#[derive(Clone, Debug, PartialEq)]
pub struct RoundedClip {
    /// Inner border edge.
    pub rect: Rect,
    /// Inner corner radii in TL, TR, BR, BL order.
    pub radii: [f32; 4],
    /// Convex outline of `rect` with `radii`.
    pub outline: Vec<Pos2>,
}

impl RoundedClip {
    /// The rounded inner border edge of `node` (border box `border_box`);
    /// `None` when it has no corner radius.
    #[must_use]
    pub fn inner(node: &Container, border_box: Rect, scale: f32) -> Option<Self> {
        if !border_box.is_positive() {
            return None;
        }
        let outer = radii(node, border_box, scale);
        if outer.iter().all(|radius| *radius <= 0.0) {
            return None;
        }
        let width = |border: Option<(Color, f32)>| {
            border.map_or(0.0, |(_, width)| (width * scale).max(0.0))
        };
        let [top, right, bottom, left] = [
            width(node.calculated_border_top),
            width(node.calculated_border_right),
            width(node.calculated_border_bottom),
            width(node.calculated_border_left),
        ];
        let rect = Rect::from_min_max(
            pos2(border_box.left() + left, border_box.top() + top),
            pos2(border_box.right() - right, border_box.bottom() - bottom),
        );
        if !rect.is_positive() {
            return None;
        }
        let radii = normalize_radii(
            [
                outer[0] - left.max(top),
                outer[1] - right.max(top),
                outer[2] - right.max(bottom),
                outer[3] - left.max(bottom),
            ],
            rect.width(),
            rect.height(),
        );
        if radii.iter().all(|radius| *radius <= 0.0) {
            return None;
        }
        Some(Self {
            rect,
            radii,
            outline: outline(rect, radii),
        })
    }

    /// The clip `node` imposes on its descendants: its rounded inner border
    /// edge, when it clips overflow on either axis.
    #[must_use]
    pub fn overflow(node: &Container, border_box: Rect, scale: f32) -> Option<Self> {
        let clips = |overflow| {
            matches!(
                overflow,
                LayoutOverflow::Hidden | LayoutOverflow::Auto | LayoutOverflow::Scroll
            )
        };
        if clips(node.overflow_x) || clips(node.overflow_y) {
            Self::inner(node, border_box, scale)
        } else {
            None
        }
    }

    /// Corner radii for an egui rounded rect drawn exactly over this clip, when
    /// they fit egui's integer corner radius.
    #[must_use]
    pub fn corner_radius_for(&self, rect: Rect) -> Option<egui::CornerRadius> {
        let same =
            (rect.min - self.rect.min).length() < 0.5 && (rect.max - self.rect.max).length() < 0.5;
        let fits = self
            .radii
            .iter()
            .all(|radius| *radius <= f32::from(u8::MAX));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let radius = |value: f32| value.round() as u8;
        (same && fits).then(|| egui::CornerRadius {
            nw: radius(self.radii[0]),
            ne: radius(self.radii[1]),
            se: radius(self.radii[2]),
            sw: radius(self.radii[3]),
        })
    }
}

/// Convex outline of `rect` with corner `radii`, without repeated points.
fn outline(rect: Rect, radii: [f32; 4]) -> Vec<Pos2> {
    let mut points: Vec<Pos2> = Vec::new();
    for point in corners(rect, radii).into_iter().flatten() {
        if points.last().is_none_or(|last| last.distance(point) > 0.01) {
            points.push(point);
        }
    }
    while points.len() > 1 && points[0].distance(points[points.len() - 1]) <= 0.01 {
        points.pop();
    }
    points
}

fn cross(a: egui::Vec2, b: egui::Vec2) -> f32 {
    a.x.mul_add(b.y, -(a.y * b.x))
}

/// Clips a convex polygon to a convex outline (Sutherland–Hodgman),
/// interpolating texture coordinates and colors along cut edges.
fn clip_vertices(mut polygon: Vec<Vertex>, outline: &[Pos2]) -> Vec<Vertex> {
    if outline.len() < 3 {
        return polygon;
    }
    let area: f32 = outline
        .iter()
        .zip(outline.iter().cycle().skip(1))
        .map(|(a, b)| cross(a.to_vec2(), b.to_vec2()))
        .sum();
    let orientation = area.signum();
    for (index, &start) in outline.iter().enumerate() {
        let end = outline[(index + 1) % outline.len()];
        let side = |point: Pos2| orientation * cross(end - start, point - start);
        let input = std::mem::take(&mut polygon);
        for (index, &current) in input.iter().enumerate() {
            let previous = input[(index + input.len() - 1) % input.len()];
            let (current_side, previous_side) = (side(current.pos), side(previous.pos));
            if (current_side >= 0.0) != (previous_side >= 0.0) {
                let t = previous_side / (previous_side - current_side);
                polygon.push(lerp_vertex(previous, current, t));
            }
            if current_side >= 0.0 {
                polygon.push(current);
            }
        }
        if polygon.len() < 3 {
            return Vec::new();
        }
    }
    polygon
}

fn lerp_vertex(a: Vertex, b: Vertex, t: f32) -> Vertex {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let channel = |a: u8, b: u8| {
        (f32::from(b) - f32::from(a))
            .mul_add(t, f32::from(a))
            .round() as u8
    };
    Vertex {
        pos: a.pos + (b.pos - a.pos) * t,
        uv: a.uv + (b.uv - a.uv) * t,
        color: Color32::from_rgba_premultiplied(
            channel(a.color.r(), b.color.r()),
            channel(a.color.g(), b.color.g()),
            channel(a.color.b(), b.color.b()),
            channel(a.color.a(), b.color.a()),
        ),
    }
}

/// Clips a convex polygon to a convex outline.
fn clip_points(points: Vec<Pos2>, outline: &[Pos2]) -> Vec<Pos2> {
    let vertices = points
        .into_iter()
        .map(|pos| Vertex {
            pos,
            uv: egui::epaint::WHITE_UV,
            color: Color32::WHITE,
        })
        .collect();
    clip_vertices(vertices, outline)
        .into_iter()
        .map(|vertex| vertex.pos)
        .collect()
}

/// Clips every triangle of `mesh` to all `clips`, keeping its texture.
fn clip_mesh(mesh: &egui::Mesh, clips: &[RoundedClip]) -> egui::Mesh {
    if clips.is_empty() {
        return mesh.clone();
    }
    let mut clipped = egui::Mesh::with_texture(mesh.texture_id);
    for triangle in mesh.indices.as_chunks::<3>().0 {
        let mut polygon: Vec<Vertex> = triangle
            .iter()
            .map(|&index| mesh.vertices[index as usize])
            .collect();
        for clip in clips {
            polygon = clip_vertices(polygon, &clip.outline);
        }
        if polygon.len() < 3 {
            continue;
        }
        let base = u32::try_from(clipped.vertices.len()).expect("bounded clipped mesh");
        clipped.vertices.extend(&polygon);
        for index in 1..polygon.len() - 1 {
            let index = u32::try_from(index).expect("bounded clipped polygon");
            clipped.add_triangle(base, base + index, base + index + 1);
        }
    }
    clipped
}

/// A textured rectangle (`uv` over `rect`) clipped to all `clips`.
pub fn clipped_image(
    texture: egui::TextureId,
    rect: Rect,
    uv: Rect,
    tint: Color32,
    clips: &[RoundedClip],
) -> Shape {
    if let [clip] = clips
        && let Some(corner_radius) = clip.corner_radius_for(rect)
    {
        // One clip exactly over the image: egui's anti-aliased rounded rect.
        return Shape::Rect(
            egui::epaint::RectShape::filled(rect, corner_radius, tint).with_texture(texture, uv),
        );
    }
    let mut mesh = egui::Mesh::with_texture(texture);
    mesh.add_rect_with_uv(rect, uv, tint);
    Shape::mesh(clip_mesh(&mesh, clips))
}

/// A filled rectangle clipped to all `clips`.
pub fn clipped_rect(rect: Rect, fill: Color32, clips: &[RoundedClip]) -> Shape {
    clipped_polygon(
        vec![
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ],
        fill,
        clips,
    )
}

/// A filled convex polygon clipped to all `clips`; anti-aliased by egui.
fn clipped_polygon(mut outline: Vec<Pos2>, fill: Color32, clips: &[RoundedClip]) -> Shape {
    for clip in clips {
        outline = clip_points(outline, &clip.outline);
    }
    if outline.len() < 3 {
        return Shape::Noop;
    }
    Shape::convex_polygon(outline, fill, Stroke::NONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corner_normalization_preserves_independence_and_ratios() {
        assert_eq!(
            normalize_radii([40.0, 20.0, 0.0, 10.0], 30.0, 100.0),
            [20.0, 10.0, 0.0, 5.0]
        );
        assert_eq!(
            normalize_radii([f32::NAN, -1.0, 5.0, 2.0], 100.0, 100.0),
            [0.0, 0.0, 5.0, 2.0]
        );
    }

    fn rounded(radius: f32, overflow: LayoutOverflow, border: f32) -> Container {
        let border = (border > 0.0).then_some((
            Color {
                r: 0,
                g: 0,
                b: 0,
                a: None,
            },
            border,
        ));
        Container {
            calculated_border_top_left_radius: Some(radius),
            calculated_border_top_right_radius: Some(radius),
            calculated_border_bottom_right_radius: Some(radius),
            calculated_border_bottom_left_radius: Some(radius),
            calculated_border_top: border,
            calculated_border_right: border,
            calculated_border_bottom: border,
            calculated_border_left: border,
            overflow_x: overflow,
            ..Container::default()
        }
    }

    #[test]
    fn rounded_clip_is_the_inner_border_edge_of_a_clipping_box() {
        let rect = Rect::from_min_size(pos2(10.0, 10.0), egui::vec2(100.0, 100.0));
        assert!(
            RoundedClip::overflow(&rounded(20.0, LayoutOverflow::Expand, 0.0), rect, 1.0).is_none()
        );
        assert!(
            RoundedClip::overflow(&rounded(0.0, LayoutOverflow::Hidden, 0.0), rect, 1.0).is_none()
        );
        let clip =
            RoundedClip::overflow(&rounded(20.0, LayoutOverflow::Hidden, 4.0), rect, 1.0).unwrap();
        assert_eq!(clip.rect, rect.shrink(4.0));
        assert_eq!(clip.radii, [16.0; 4]);
        let zoomed =
            RoundedClip::inner(&rounded(20.0, LayoutOverflow::Expand, 0.0), rect, 2.0).unwrap();
        assert_eq!(zoomed.radii, [40.0; 4]);
        assert_eq!(
            clip.corner_radius_for(rect.shrink(4.0)),
            Some(egui::CornerRadius::same(16))
        );
        assert_eq!(clip.corner_radius_for(rect), None);
    }

    #[test]
    fn mesh_clipping_keeps_vertices_inside_and_interpolates_uv() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(100.0, 100.0));
        let circle =
            RoundedClip::inner(&rounded(50.0, LayoutOverflow::Hidden, 0.0), rect, 1.0).unwrap();
        let mut mesh = egui::Mesh::with_texture(egui::TextureId::User(7));
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        mesh.add_rect_with_uv(rect, uv, Color32::WHITE);
        let clipped = clip_mesh(&mesh, std::slice::from_ref(&circle));
        assert_eq!(clipped.texture_id, egui::TextureId::User(7));
        assert!(clipped.vertices.len() > 8);
        for vertex in &clipped.vertices {
            assert!(vertex.pos.distance(rect.center()) <= 50.01);
            assert!((vertex.uv.x - vertex.pos.x / 100.0).abs() < 1e-4);
            assert!((vertex.uv.y - vertex.pos.y / 100.0).abs() < 1e-4);
        }
        // Content entirely outside the clip disappears.
        let mut outside = egui::Mesh::default();
        outside.add_colored_rect(
            Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(5.0, 5.0)),
            Color32::RED,
        );
        assert_eq!(clip_mesh(&outside, &[circle]).vertices.len(), 0);
    }

    #[test]
    fn absent_alpha_is_opaque_and_explicit_alpha_is_preserved() {
        assert_eq!(
            color(Color {
                r: 20,
                g: 40,
                b: 60,
                a: None
            })
            .a(),
            255
        );
        assert_eq!(
            color(Color {
                r: 20,
                g: 40,
                b: 60,
                a: Some(64)
            })
            .a(),
            64
        );
    }
}
