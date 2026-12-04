//! Text galleys use calculated boxes, not native widget layout.

use crate::text_layout::{FontRegistry, request_job};
use eframe::egui::{self, Align, Color32, Stroke};
use hyperchad_transformer::layout::font::{TextFontFamily, TextFontWeight, TextMeasureRequest};
use hyperchad_transformer::{
    Container, Element,
    models::{
        LayoutOverflow, OverflowWrap, TextAlign, TextDecorationLine, TextDecorationStyle,
        TextOverflow, UserSelect, WhiteSpace,
    },
};

use super::paint::color;

/// Inherited text values only, never a second clone of the calculated DOM.
#[derive(Clone, Default)]
pub(super) struct TextStyle {
    size: Option<f32>,
    color: Option<hyperchad_color::Color>,
    font_family: Option<Vec<String>>,
    font_weights: Vec<hyperchad_transformer::models::FontWeight>,
    text_decoration: Option<hyperchad_transformer::TextDecoration>,
    text_align: Option<TextAlign>,
    white_space: Option<WhiteSpace>,
    overflow_wrap: Option<OverflowWrap>,
    /// Screen-space line end of the nearest block container that ellipsizes
    /// its inline content (`text-overflow: ellipsis`). Not inherited past
    /// block-level descendants, as `text-overflow` is not inherited in CSS.
    ellipsis_edge: Option<f32>,
    /// Whether text here cannot be selected with the pointer (used
    /// `user-select: none`).
    unselectable: bool,
}

impl TextStyle {
    /// The inherited text color (`currentColor`), black by default.
    pub(super) fn foreground(&self) -> Color32 {
        self.color.map_or(Color32::BLACK, color)
    }

    pub(super) fn resolve(node: &Container, parent: Option<&Self>) -> Self {
        let inherited = parent.cloned().unwrap_or_default();
        Self {
            ellipsis_edge: inherited.ellipsis_edge.filter(|_| is_inline(node)),
            size: node.calculated_font_size.or(inherited.size),
            color: node.color.or(inherited.color),
            font_family: node.font_family.clone().or(inherited.font_family),
            font_weights: {
                let mut weights = inherited.font_weights;
                if let Some(weight) = node.font_weight {
                    weights.push(weight);
                }
                weights
            },
            text_decoration: node.text_decoration.clone().or(inherited.text_decoration),
            text_align: node.text_align.or(inherited.text_align),
            white_space: node.white_space.or(inherited.white_space),
            overflow_wrap: node.overflow_wrap.or(inherited.overflow_wrap),
            unselectable: match node.user_select {
                Some(UserSelect::None) => true,
                Some(UserSelect::Text | UserSelect::All) => false,
                Some(UserSelect::Auto) | None => inherited.unselectable || activates(node),
            },
        }
    }

    /// Whether text with this style is selectable with the pointer, as in a
    /// browser: by default (`user-select: auto`) all text is, except the
    /// labels of controls a press activates (buttons, links, summaries),
    /// where a browser starts no selection either; `user-select: none`
    /// prevents it for a subtree and `text`/`all` re-allow it.
    pub(super) const fn selectable(&self) -> bool {
        !self.unselectable
    }

    /// The line end inline content here ellipsizes at, if any.
    pub(super) const fn ellipsis_edge(&self) -> Option<f32> {
        self.ellipsis_edge
    }

    /// Recomputes the ellipsis line end for `node`'s current `content_box`
    /// from its parent's (`inherited`), as [`Self::resolve`] followed by
    /// [`Self::establish_ellipsis`] would, without resolving the rest again.
    pub(super) fn place_ellipsis(
        &mut self,
        node: &Container,
        inherited: Option<f32>,
        content_box: egui::Rect,
    ) {
        self.ellipsis_edge = inherited.filter(|_| is_inline(node));
        self.establish_ellipsis(node, content_box);
    }

    /// Makes `node` the ellipsis block for its inline content when CSS would:
    /// `text-overflow: ellipsis` on a block container (not a flex container)
    /// whose inline overflow is clipped (`overflow-x` hidden, auto or scroll)
    /// and whose lines do not wrap (`white-space: pre`).
    pub(super) fn establish_ellipsis(&mut self, node: &Container, content_box: egui::Rect) {
        if node.text_overflow == Some(TextOverflow::Ellipsis)
            && !is_text(node)
            && !node.is_flex_container()
            && matches!(
                node.overflow_x,
                LayoutOverflow::Hidden | LayoutOverflow::Auto | LayoutOverflow::Scroll
            )
            && self.white_space == Some(WhiteSpace::Preserve)
        {
            self.ellipsis_edge = Some(content_box.right());
        }
    }
}

/// Controls a press activates, and elements it drags (`fx-drop`). Browsers
/// start no text selection on them: a press clicks or drags instead.
fn activates(node: &Container) -> bool {
    matches!(
        node.element,
        Element::Button { .. } | Element::Anchor { href: Some(_), .. } | Element::Summary
    ) || node
        .actions
        .iter()
        .any(|action| action.trigger == hyperchad_actions::ActionTrigger::Drop)
}

const fn is_text(node: &Container) -> bool {
    matches!(node.element, Element::Text { .. } | Element::Raw { .. })
}

/// Inline-level in the HTML renderer: text runs, and spans/anchors that are not
/// flex containers. Their text shares the line boxes of the enclosing block.
fn is_inline(node: &Container) -> bool {
    is_text(node)
        || (matches!(node.element, Element::Span | Element::Anchor { .. })
            && !node.is_flex_container())
}

fn resolved_weight(style: &TextStyle, baseline: Option<u16>) -> Result<TextFontWeight, String> {
    style.font_weights.iter().try_fold(
        TextFontWeight::CompatibilityDefault,
        |inherited, authored| {
            hyperchad_transformer::layout::font::resolve_text_weight(*authored, inherited, baseline)
                .map_err(|error| error.to_string())
        },
    )
}

/// Laid-out text, ready to paint at `origin`.
pub(super) struct TextRun {
    pub(super) origin: egui::Pos2,
    pub(super) galley: std::sync::Arc<egui::Galley>,
    pub(super) color: Color32,
}

/// Paints a text node's run with `painter`.
#[cfg(test)]
pub(super) fn paint_text(
    painter: &egui::Painter,
    node: &Container,
    style: &TextStyle,
    value: &str,
    rect: egui::Rect,
    scale: f32,
) -> Result<(), String> {
    let run = text_run(painter, node, style, value, rect, scale)?;
    painter.galley(run.origin, run.galley, run.color);
    Ok(())
}

/// Paints a text node's run, selectable with the pointer like browser text:
/// click-drag selects (also across text nodes), a double or triple click
/// selects a word or line, Ctrl/Cmd+C copies, a click elsewhere or Escape
/// deselects. This is egui's label selection. On a touch screen a drag pans
/// instead, so text is selected with clicks only, like egui labels.
///
/// The selection widget is separate from the node's structural response,
/// so text never becomes a native click owner.
pub(super) fn paint_selectable_text(ui: &egui::Ui, id: egui::Id, run: TextRun) {
    let mut sense = if ui.input(egui::InputState::has_touch_screen) {
        egui::Sense::click()
    } else {
        egui::Sense::click_and_drag()
    };
    sense -= egui::Sense::FOCUSABLE;
    let response = ui.interact(run.galley.rect.translate(run.origin.to_vec2()), id, sense);
    egui::text_selection::LabelSelectionState::label_text_selection(
        ui,
        &response,
        run.origin,
        run.galley,
        run.color,
        Stroke::NONE,
    );
}

/// Lays out a text node and paints its decorations; the caller paints the
/// returned run.
pub(super) fn text_run(
    painter: &egui::Painter,
    node: &Container,
    style: &TextStyle,
    value: &str,
    rect: egui::Rect,
    scale: f32,
) -> Result<TextRun, String> {
    let foreground = style.foreground();
    let size = style.size.unwrap_or(14.0) * scale;
    if !size.is_finite() || size <= 0.0 {
        return Err("native text requires a finite positive calculated font size".to_owned());
    }
    let logical_wrap_width = node.calculated_text_wrap_width.ok_or_else(|| {
        "native text is missing authoritative calculated_text_wrap_width".to_owned()
    })?;
    if logical_wrap_width.is_nan() || logical_wrap_width < 0.0 {
        return Err(
            "native text calculated wrap width must be nonnegative or positive infinity".to_owned(),
        );
    }
    let wrap_width = logical_wrap_width * scale;
    if logical_wrap_width.is_finite() && !wrap_width.is_finite() {
        return Err("native text projected wrap width overflow".to_owned());
    }
    let registry = FontRegistry::for_context(painter.ctx());
    let mut job = request_job(
        &registry,
        &TextMeasureRequest {
            text: value,
            family: style.font_family.as_deref().map_or(
                TextFontFamily::CompatibilityDefault,
                TextFontFamily::Authored,
            ),
            weight: resolved_weight(style, registry.compatibility_weight())?,
            size,
            wrap_width,
            whitespace: style.white_space,
            overflow_wrap: style.overflow_wrap,
        },
    )
    .map_err(|error| error.to_string())?;
    for section in &mut job.sections {
        section.format.color = foreground;
    }
    let decorations = text_decorations(style, size, rect, scale, foreground)?;
    job.halign = match style.text_align {
        None | Some(TextAlign::Start | TextAlign::Justify) => Align::LEFT,
        Some(TextAlign::Center) => Align::Center,
        Some(TextAlign::End) => Align::RIGHT,
    };
    job.justify = matches!(style.text_align, Some(TextAlign::Justify));
    let ellipsis_edge = if matches!(node.text_overflow, Some(TextOverflow::Ellipsis)) {
        Some(rect.right())
    } else {
        style.ellipsis_edge
    };
    // Only a single overflowing line is ellipsized; an overflowing line aligns
    // to the start, as in CSS.
    let ellipsized = ellipsis_edge
        .filter(|edge| rect.right() > edge + 0.01 && !job.text.contains('\n'))
        .map(|edge| {
            job.wrap.max_width = (edge - rect.left()).max(0.0);
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('…');
            job.halign = Align::LEFT;
            job.justify = false;
        })
        .is_some();
    let galley = crate::text_layout::shape(painter.ctx(), job, style.overflow_wrap);
    // Galley row positions already contain horizontal alignment offsets.
    let origin = egui::pos2(
        match style.text_align {
            _ if ellipsized => rect.left(),
            Some(TextAlign::Center) => rect.center().x,
            Some(TextAlign::End) => rect.right(),
            None | Some(TextAlign::Start | TextAlign::Justify) => rect.left(),
        },
        rect.top(),
    );
    for (line, decoration_style, stroke) in decorations {
        for row in &galley.rows {
            let row_rect = row.rect().translate(origin.to_vec2());
            let y = match line {
                TextDecorationLine::Underline => row_rect.bottom() - stroke.width,
                TextDecorationLine::LineThrough => row_rect.center().y,
                TextDecorationLine::Overline => row_rect.top(),
                TextDecorationLine::None | TextDecorationLine::Inherit => continue,
            };
            decoration_line(
                painter,
                row_rect.left(),
                row_rect.right(),
                y,
                decoration_style,
                stroke,
            );
        }
    }
    Ok(TextRun {
        origin,
        galley,
        color: foreground,
    })
}

type Decoration = (TextDecorationLine, TextDecorationStyle, Stroke);

fn text_decorations(
    style: &TextStyle,
    size: f32,
    rect: egui::Rect,
    scale: f32,
    foreground: Color32,
) -> Result<Vec<Decoration>, String> {
    let mut decorations = Vec::new();
    if let Some(decoration) = &style.text_decoration {
        let decoration_style = decoration.style.unwrap_or(TextDecorationStyle::Solid);
        let thickness = decoration.thickness.as_ref().map_or(1.0, |value| {
            value.calc(size / scale, rect.width() / scale, rect.height() / scale)
        }) * scale;
        if !thickness.is_finite() {
            return Err("native text decoration requires finite thickness".to_owned());
        }
        let stroke = Stroke::new(
            thickness.max(0.0),
            decoration.color.map_or(foreground, color),
        );
        for line in &decoration.line {
            match line {
                TextDecorationLine::Underline
                | TextDecorationLine::LineThrough
                | TextDecorationLine::Overline => {
                    decorations.push((*line, decoration_style, stroke));
                }
                TextDecorationLine::Inherit | TextDecorationLine::None => {}
            }
        }
    }
    Ok(decorations)
}

fn decoration_line(
    painter: &egui::Painter,
    left: f32,
    right: f32,
    y: f32,
    style: TextDecorationStyle,
    stroke: Stroke,
) {
    if stroke.width <= 0.0 || right <= left {
        return;
    }
    let point = |x, y| egui::pos2(x, y);
    match style {
        TextDecorationStyle::Inherit | TextDecorationStyle::Solid => {
            painter.line_segment([point(left, y), point(right, y)], stroke);
        }
        TextDecorationStyle::Double => {
            for offset in [-stroke.width, stroke.width] {
                painter.line_segment([point(left, y + offset), point(right, y + offset)], stroke);
            }
        }
        TextDecorationStyle::Dashed | TextDecorationStyle::Dotted => {
            let length = if style == TextDecorationStyle::Dotted {
                stroke.width
            } else {
                stroke.width * 3.0
            };
            let stride = stroke
                .width
                .mul_add(2.0, length)
                .max(0.5)
                .max((right - left) / 4095.0);
            for index in 0_u16..4096 {
                let x = f32::from(index).mul_add(stride, left);
                if x >= right {
                    break;
                }
                if style == TextDecorationStyle::Dotted {
                    painter.circle_filled(
                        point(stroke.width.mul_add(0.5, x), y),
                        stroke.width * 0.5,
                        stroke.color,
                    );
                } else {
                    painter.line_segment([point(x, y), point((x + length).min(right), y)], stroke);
                }
            }
        }
        TextDecorationStyle::Wavy => {
            let step = stroke.width.max(1.0).max((right - left) / 4095.0);
            let mut points = Vec::new();
            for index in 0_u16..4096 {
                let x = f32::from(index).mul_add(step, left);
                if x >= right {
                    break;
                }
                points.push(point(x, ((x - left) / (step * 2.0)).sin().mul_add(step, y)));
            }
            points.push(point(
                right,
                ((right - left) / (step * 2.0)).sin().mul_add(step, y),
            ));
            painter.add(egui::Shape::line(points, stroke));
        }
    }
}

#[cfg(test)]
fn normalize_whitespace(value: &str, white_space: Option<WhiteSpace>) -> String {
    crate::text_layout::normalize_whitespace(value, white_space.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_measured_text(node: &Container, zoom: f32) -> egui::Rect {
        use crate::geometry::{GeometrySnapshot, GeometryViewport};
        use std::collections::BTreeMap;
        let root = Container {
            id: 1,
            calculated_x: Some(0.0),
            calculated_y: Some(0.0),
            calculated_width: Some(200.0),
            calculated_height: Some(300.0),
            children: vec![node.clone()],
            ..Default::default()
        };
        GeometrySnapshot::build(
            &root,
            GeometryViewport {
                rect: egui::Rect::from_min_size(egui::pos2(20.0, 106.76), egui::vec2(400.0, 500.0)),
                zoom,
            },
            1,
            &BTreeMap::new(),
            |node| Some(node.id),
        )
        .unwrap()
        .node(2)
        .unwrap()
        .content_box
    }

    #[test]
    fn measured_projected_text_keeps_authoritative_line_breaks() {
        use crate::font_metrics::EguiFontMetrics;
        use hyperchad_transformer::layout::font::FontMetrics;

        for dpi in [1.0, 1.25, 1.5, 2.0] {
            for zoom in [1.0, 1.25] {
                for (value, constraint, expected_multiline) in [
                    ("My Collection", f32::INFINITY, false),
                    ("Home", f32::INFINITY, false),
                    ("My Collection has several albums", 65.0, true),
                ] {
                    let context = egui::Context::default();
                    context.set_pixels_per_point(dpi);
                    let mut expected_galley = None;
                    let mut projected_width = 0.0;
                    let output = {
                        let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
                            let metrics = EguiFontMetrics::new(ctx.clone());
                            let request = TextMeasureRequest {
                                text: value,
                                family: TextFontFamily::CompatibilityDefault,
                                weight: TextFontWeight::CompatibilityDefault,
                                size: 19.6,
                                wrap_width: constraint,
                                whitespace: None,
                                overflow_wrap: None,
                            };
                            let measured = metrics.measure_text(&request).unwrap();
                            assert_eq!(measured.rows.len() > 1, expected_multiline);
                            let child = Container {
                                id: 2,
                                element: hyperchad_transformer::Element::Text {
                                    value: value.to_owned(),
                                },
                                calculated_x: Some(0.0),
                                calculated_y: Some(0.0),
                                calculated_width: Some(measured.width()),
                                calculated_height: Some(measured.height()),
                                calculated_font_size: Some(request.size),
                                calculated_text_wrap_width: Some(constraint),
                                ..Default::default()
                            };
                            let rect = project_measured_text(&child, zoom);
                            projected_width = rect.width();
                            // Compare against the same authoritative job at paint scale,
                            // not a fresh wrap constraint derived from projected bounds.
                            let projected_request = TextMeasureRequest {
                                size: request.size * zoom,
                                wrap_width: constraint * zoom,
                                ..request
                            };
                            let expected = metrics.layout_request(&projected_request).unwrap();
                            assert_eq!(expected.rows.len(), measured.rows.len());
                            expected_galley = Some(expected);
                            let node = &child;
                            paint_text(
                                &ctx.layer_painter(egui::LayerId::background()),
                                node,
                                &TextStyle::resolve(node, None),
                                value,
                                rect,
                                zoom,
                            )
                            .unwrap();
                        });
                        output.textures_delta.clear();
                        output
                    };
                    let painted = output
                        .shapes
                        .iter()
                        .find_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) => Some(&text.galley),
                            _ => None,
                        })
                        .expect("actual projected text paint");
                    let expected = expected_galley.unwrap();
                    assert_eq!(
                        painted.rows.len(),
                        expected.rows.len(),
                        "{value}, dpi={dpi}, zoom={zoom}, projected_width={projected_width}"
                    );
                    // Egui normalizes finite wrap inputs to integer points before
                    // caching, independently of round_output_to_gui. Compare the
                    // actual measured job, not its pre-normalization input.
                    assert_eq!(painted.job.wrap.max_width, expected.job.wrap.max_width);
                    for (painted_row, measured_row) in painted.rows.iter().zip(&expected.rows) {
                        assert_eq!(painted_row.size, measured_row.size);
                        assert_eq!(painted_row.pos, measured_row.pos);
                    }
                }
            }
        }
    }

    #[test]
    fn c18_collection_intrinsic_width_is_not_a_new_wrap_constraint() {
        use crate::font_metrics::EguiFontMetrics;
        let context = egui::Context::default();
        let output = {
            let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
                let metrics = EguiFontMetrics::new(ctx.clone());
                let measured = metrics.layout_text("My Collection", 19.6, f32::INFINITY);
                assert_eq!(measured.rows.len(), 1);
                // Native C18's calculated text is projected at this nonzero origin;
                // the resulting f32 rectangle width is not the measurement input.
                let node = Container {
                    id: 2,
                    calculated_x: Some(0.0),
                    calculated_y: Some(0.0),
                    calculated_width: Some(120.380_005),
                    calculated_height: Some(23.0),
                    calculated_font_size: Some(19.6),
                    calculated_text_wrap_width: Some(f32::INFINITY),
                    ..Default::default()
                };
                let rect = project_measured_text(&node, 1.0);
                assert_eq!(rect.min, egui::pos2(20.0, 106.76));
                assert!((rect.width() - 120.380_005).abs() < 0.000_02);
                paint_text(
                    &ctx.layer_painter(egui::LayerId::background()),
                    &node,
                    &TextStyle::resolve(&node, None),
                    "My Collection",
                    rect,
                    1.0,
                )
                .unwrap();
            });
            output.textures_delta.clear();
            output
        };
        let painted = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(&text.galley),
                _ => None,
            })
            .unwrap();
        assert_eq!(painted.rows.len(), 1);
        assert_eq!(painted.job.wrap.max_width, f32::INFINITY);
    }

    #[test]
    fn missing_or_invalid_measurement_constraint_is_diagnostic() {
        let context = egui::Context::default();
        let _ = {
            let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
                for width in [None, Some(f32::NAN), Some(-1.0), Some(f32::NEG_INFINITY)] {
                    let node = Container {
                        calculated_font_size: Some(19.6),
                        calculated_text_wrap_width: width,
                        ..Default::default()
                    };
                    assert!(
                        paint_text(
                            &ctx.layer_painter(egui::LayerId::background()),
                            &node,
                            &TextStyle::resolve(&node, None),
                            "My Collection",
                            egui::Rect::from_min_size(
                                egui::pos2(20.0, 106.76),
                                egui::vec2(120.380_005, 23.0)
                            ),
                            1.0,
                        )
                        .is_err()
                    );
                }
            });
            output.textures_delta.clear();
            output
        };
    }

    #[test]
    fn fractional_dpi_width_measurement_matches_actual_painted_galley() {
        use crate::font_metrics::EguiFontMetrics;
        use hyperchad_transformer::layout::font::FontMetrics;

        let value = "Fractional widths wrap several words without rounding drift.";
        for dpi in [1.25, 1.5, 1.75] {
            for width in [73.25, 119.625, 183.375] {
                let context = egui::Context::default();
                context.set_pixels_per_point(dpi);
                let mut measured = None;
                let output = {
                    let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
                        let metrics = EguiFontMetrics::new(ctx.clone());
                        measured = Some(
                            metrics
                                .measure_text(&TextMeasureRequest {
                                    text: value,
                                    family: TextFontFamily::CompatibilityDefault,
                                    weight: TextFontWeight::CompatibilityDefault,
                                    size: 17.375,
                                    wrap_width: width,
                                    whitespace: None,
                                    overflow_wrap: None,
                                })
                                .unwrap(),
                        );
                        ctx.root_ui(|ui| {
                            egui::CentralPanel::default().show(ui, |ui| {
                                let node = Container {
                                    calculated_font_size: Some(17.375),
                                    calculated_text_wrap_width: Some(width),
                                    ..Container::default()
                                };
                                let rect = egui::Rect::from_min_size(
                                    egui::pos2(8.0, 8.0),
                                    egui::vec2(width, 400.0),
                                );
                                paint_text(
                                    ui.painter(),
                                    &node,
                                    &TextStyle::resolve(&node, None),
                                    value,
                                    rect,
                                    1.0,
                                )
                                .unwrap();
                            })
                        });
                    });
                    output.textures_delta.clear();
                    output
                };
                let painted = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) => Some(&text.galley),
                        _ => None,
                    })
                    .expect("actual painted text galley");
                assert!(!painted.job.round_output_to_gui);
                let measured = measured.unwrap();
                assert_eq!(measured.rows.len(), painted.rows.len());
                for (index, (measured, painted_row)) in
                    measured.rows.iter().zip(&painted.rows).enumerate()
                {
                    let bottom = painted
                        .rows
                        .get(index + 1)
                        .map_or_else(|| painted.rect.bottom(), |row| row.pos.y);
                    assert!((measured.width - painted_row.size.x).abs() < 0.0001);
                    assert!((measured.height - (bottom - painted_row.pos.y)).abs() < 0.0001);
                }
                assert!((measured.height() - painted.rect.height()).abs() < 0.0001);
                assert!(painted.mesh_bounds.is_positive());
            }
        }
    }

    #[test]
    fn resolve_inherits_text_properties_without_copying_background() {
        let parent = Container {
            color: Some(hyperchad_color::Color {
                r: 1,
                g: 2,
                b: 3,
                a: None,
            }),
            calculated_font_size: Some(24.0),
            white_space: Some(WhiteSpace::PreserveWrap),
            ..Default::default()
        };
        let inherited = TextStyle::resolve(&parent, None);
        let child = TextStyle::resolve(&Container::default(), Some(&inherited));
        assert_eq!(child.size, Some(24.0));
        assert_eq!(child.color, parent.color);
        assert_eq!(child.white_space, Some(WhiteSpace::PreserveWrap));
    }

    #[test]
    fn relative_weight_uses_registry_baseline_through_shared_resolver() {
        let node = Container {
            font_weight: Some(hyperchad_transformer::models::FontWeight::Bolder),
            ..Default::default()
        };
        let style = TextStyle::resolve(&node, None);
        assert_eq!(
            resolved_weight(&style, Some(300)).unwrap(),
            TextFontWeight::Absolute(400)
        );
        assert_eq!(
            resolved_weight(&style, Some(400)).unwrap(),
            TextFontWeight::Absolute(700)
        );
        assert!(resolved_weight(&style, None).is_err());
    }

    #[test]
    fn inherited_explicit_regular_is_not_compatibility_default() {
        let parent = Container {
            font_weight: Some(hyperchad_transformer::models::FontWeight::Weight400),
            ..Default::default()
        };
        let inherited = TextStyle::resolve(&parent, None);
        let child = TextStyle::resolve(&Container::default(), Some(&inherited));
        assert_eq!(
            resolved_weight(&child, Some(300)).unwrap(),
            TextFontWeight::Absolute(400)
        );
        // An explicit 400 and the unspecified default use the same face.
        assert_eq!(
            FontRegistry::bundled().resolve(None, Some(400), 14.0),
            FontRegistry::bundled().resolve(None, None, 14.0)
        );
    }

    #[test]
    fn painted_text_wraps_like_its_measurement_for_every_overflow_wrap() {
        use crate::font_metrics::EguiFontMetrics;
        use hyperchad_transformer::layout::font::FontMetrics;
        let value = "a supercalifragilisticexpialidocious word";
        for overflow_wrap in [
            None,
            Some(OverflowWrap::Normal),
            Some(OverflowWrap::BreakWord),
            Some(OverflowWrap::Anywhere),
        ] {
            let context = egui::Context::default();
            let mut measured = None;
            let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
                measured = Some(
                    EguiFontMetrics::new(ctx.clone())
                        .measure_text(&TextMeasureRequest {
                            text: value,
                            family: TextFontFamily::CompatibilityDefault,
                            weight: TextFontWeight::CompatibilityDefault,
                            size: 14.0,
                            wrap_width: 80.0,
                            whitespace: None,
                            overflow_wrap,
                        })
                        .unwrap(),
                );
                let node = Container {
                    calculated_font_size: Some(14.0),
                    calculated_text_wrap_width: Some(80.0),
                    overflow_wrap,
                    ..Container::default()
                };
                paint_text(
                    &ctx.layer_painter(egui::LayerId::background()),
                    &node,
                    &TextStyle::resolve(&node, None),
                    value,
                    egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(80.0, 200.0)),
                    1.0,
                )
                .unwrap();
            });
            output.textures_delta.clear();
            let painted = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(&text.galley),
                    _ => None,
                })
                .unwrap();
            let measured = measured.unwrap();
            assert_eq!(painted.rows.len(), measured.rows.len(), "{overflow_wrap:?}");
            for (row, measured) in painted.rows.iter().zip(&measured.rows) {
                assert!(
                    (row.size.x - measured.width).abs() < 1e-4,
                    "{overflow_wrap:?}"
                );
            }
            let normal = matches!(overflow_wrap, None | Some(OverflowWrap::Normal));
            assert_eq!(painted.rows.len() == 3, normal, "{overflow_wrap:?}");
        }
    }

    #[test]
    fn user_select_follows_the_browser_defaults() {
        let node = |element, user_select| Container {
            element,
            user_select,
            ..Default::default()
        };
        let selectable = |path: &[Container]| {
            path.iter()
                .fold(None, |parent: Option<TextStyle>, node| {
                    Some(TextStyle::resolve(node, parent.as_ref()))
                })
                .unwrap()
                .selectable()
        };
        let text = || node(Element::Text { value: "a".into() }, None);
        let link = |href: Option<&str>| Element::Anchor {
            target: None,
            href: href.map(str::to_owned),
        };
        // Text is selectable by default (`auto`), also in a plain anchor.
        assert!(selectable(&[node(Element::Div, None), text()]));
        assert!(selectable(&[node(link(None), None), text()]));
        // Not in a control a press activates.
        assert!(!selectable(&[
            node(Element::Button { r#type: None }, None),
            text()
        ]));
        assert!(!selectable(&[node(link(Some("/a")), None), text()]));
        assert!(!selectable(&[node(Element::Summary, None), text()]));
        // `none` holds for the subtree; `text` and `all` re-allow selection.
        let unselectable = node(Element::Div, Some(UserSelect::None));
        assert!(!selectable(&[unselectable.clone(), text()]));
        assert!(!selectable(&[
            unselectable.clone(),
            node(Element::Span, Some(UserSelect::Auto)),
            text()
        ]));
        assert!(selectable(&[
            unselectable,
            node(Element::Span, Some(UserSelect::Text)),
            text()
        ]));
        assert!(selectable(&[
            node(Element::Button { r#type: None }, Some(UserSelect::All)),
            text()
        ]));
    }

    #[test]
    fn normal_whitespace_collapses_ascii_but_not_nbsp() {
        assert_eq!(
            normalize_whitespace("a \n\tb\u{00a0} c", None),
            "a b\u{00a0} c"
        );
    }

    #[test]
    fn preserved_whitespace_retains_line_breaks_and_indentation() {
        for mode in [WhiteSpace::Preserve, WhiteSpace::PreserveWrap] {
            assert_eq!(normalize_whitespace(" a\n  b", Some(mode)), " a\n  b");
        }
    }
}
