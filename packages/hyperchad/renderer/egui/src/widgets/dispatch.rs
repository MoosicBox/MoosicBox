//! Exhaustive native element dispatch.
use super::{
    Container, Document, Element, ElementKey, ElementStamp, FramePainter, MutationSummary,
    NodeGeometry, NodeOutput, WidgetAdapter, WidgetPainter, egui, paint, text,
};
use egui::accesskit::Role;
use hyperchad_transformer::models::Cursor;

impl<F: WidgetAdapter, R: WidgetAdapter, C: WidgetAdapter> FramePainter for WidgetPainter<F, R, C> {
    fn reconcile(
        &mut self,
        document: &Document,
        mutations: &[MutationSummary],
    ) -> Result<(), String> {
        // Disclosures, native children and list markers derive from the
        // authored tree alone: only a new document revision changes them.
        let changed = self.reconciled != Some(document.revision());
        if changed {
            self.reconcile_disclosures(document);
        }
        self.forms.reconcile(document, mutations)?;
        self.resources.reconcile(document, mutations)?;
        self.canvas.reconcile(document, mutations)?;
        if !changed {
            return Ok(());
        }
        self.reconciled = Some(document.revision());
        self.text_styles
            .retain(|key, _| document.get(*key).is_some());
        self.native_children.clear();
        self.list_markers.clear();
        self.opacity.retain(|key, _| document.get(*key).is_some());
        self.rounded_clips
            .retain(|key, _| document.get(*key).is_some());
        self.cursors.retain(|key, _| document.get(*key).is_some());
        self.debug_logged
            .retain(|key, _| document.get(*key).is_some());
        for key in document.keys() {
            let mut ancestor = document.parent(key);
            while let Some(parent) = ancestor {
                if document.get(parent).is_some_and(|node| {
                    matches!(
                        node.element,
                        Element::Select { .. }
                            | Element::Option { .. }
                            | Element::Textarea { .. }
                            | Element::Input { .. }
                    )
                }) {
                    self.native_children.insert(key);
                    break;
                }
                ancestor = document.parent(parent);
            }
            let Some(node) = document.get(key) else {
                continue;
            };
            if !self.plain_lists
                && matches!(node.element, Element::OrderedList | Element::UnorderedList)
            {
                let ordered = matches!(node.element, Element::OrderedList);
                let mut ordinal = 0;
                for child in document.children(key) {
                    if document
                        .get(child)
                        .is_some_and(|node| matches!(node.element, Element::ListItem))
                    {
                        ordinal += 1;
                        self.list_markers.insert(
                            child,
                            if ordered {
                                format!("{ordinal}.")
                            } else {
                                "•".to_owned()
                            },
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn apply_canvas(
        &mut self,
        document: &Document,
        command: crate::canvas::CanvasCommand,
    ) -> Result<ElementStamp, String> {
        self.canvas.apply_canvas(document, command)
    }

    fn focus(&mut self, ctx: &egui::Context, stamp: ElementStamp) -> Result<(), String> {
        self.forms.focus(ctx, stamp)
    }

    fn blur(&mut self, ctx: &egui::Context, stamp: ElementStamp) -> Result<(), String> {
        self.forms.blur(ctx, stamp)
    }

    fn select_all(&mut self, ctx: &egui::Context, stamp: ElementStamp) -> Result<(), String> {
        self.forms.select_all(ctx, stamp)
    }

    fn set_element_defaults(
        &mut self,
        defaults: &hyperchad_transformer::element_defaults::ElementDefaults,
    ) {
        use hyperchad_transformer::element_defaults::ElementKind;

        self.plain_headings = defaults.is_plain(ElementKind::Heading);
        self.plain_lists = defaults.is_plain(ElementKind::List);
        // List markers derive from these; collect them again.
        self.reconciled = None;
    }

    fn take_changes(&mut self) -> Vec<(ElementStamp, crate::events::EventValue)> {
        let mut changes = self.forms.take_changes();
        changes.extend(self.resources.take_changes());
        changes.extend(self.canvas.take_changes());
        changes
    }

    fn pending_resources(&self) -> usize {
        self.forms.pending_resources()
            + self.resources.pending_resources()
            + self.canvas.pending_resources()
    }

    #[cfg(feature = "feedback")]
    fn canvas_revision(&self) -> u64 {
        self.canvas.canvas_revision()
    }

    fn prepare_layout(
        &mut self,
        document: &Document,
        roots: &mut [Container],
    ) -> Result<(), String> {
        self.calculated_text_paths.clear();
        if !self.plain_headings {
            crate::text_layout::apply_user_agent_weights(roots);
        }
        Self::prepare_layout(self, document, roots)?;
        apply_intrinsic_sizes(document, &document.root_keys(), roots, &self.resources);
        Ok(())
    }

    fn take_layout_invalidation(&mut self) -> bool {
        let resources = self.resources.take_layout_invalidation();
        std::mem::take(&mut self.disclosure_toggled) || resources
    }

    fn allows_node(&self, key: ElementKey) -> bool {
        Self::allows_node(self, key)
    }

    fn prepare_node(
        &mut self,
        stamp: ElementStamp,
        _authored: &Container,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> Result<(), String> {
        if geometry.key != stamp.key {
            return Err("widget identity does not match geometry".to_owned());
        }
        let parent = geometry
            .parent
            .map(|parent| {
                self.calculated_text_paths
                    .get(&parent)
                    .cloned()
                    .ok_or("calculated editor ancestor was not prepared")
            })
            .transpose()?;
        let path = std::sync::Arc::new(super::TextPath {
            node: calculated.clone_without_children(),
            parent,
        });
        if matches!(
            &calculated.element,
            Element::Input {
                input: hyperchad_transformer::Input::Text { .. }
                    | hyperchad_transformer::Input::Password { .. },
                ..
            } | Element::Textarea { .. }
        ) {
            let mut references = Vec::new();
            let mut current = Some(&path);
            while let Some(step) = current {
                references.push(&step.node);
                current = step.parent.as_ref();
            }
            references.reverse();
            self.forms.set_calculated_text_path(stamp, &references)?;
        }
        self.calculated_text_paths.insert(stamp.key, path);
        let own = calculated.calculated_opacity.unwrap_or(1.0);
        if !own.is_finite() {
            return Err("nonfinite native widget opacity".to_owned());
        }
        let parent = geometry
            .parent
            .and_then(|key| self.opacity.get(&key))
            .copied()
            .unwrap_or(1.0);
        self.opacity.insert(stamp.key, parent * own.clamp(0.0, 1.0));
        let style = text::TextStyle::resolve(
            calculated,
            geometry.parent.and_then(|key| self.text_styles.get(&key)),
        );
        self.text_styles.insert(stamp.key, style);
        self.inherit_cursor(calculated, geometry);
        Ok(())
    }

    fn place_node(
        &mut self,
        stamp: ElementStamp,
        authored: &Container,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> Result<(), String> {
        if geometry.key != stamp.key {
            return Err("widget identity does not match geometry".to_owned());
        }
        let inherited = geometry
            .parent
            .and_then(|key| self.text_styles.get(&key))
            .and_then(text::TextStyle::ellipsis_edge);
        if let Some(style) = self.text_styles.get_mut(&stamp.key) {
            style.place_ellipsis(calculated, inherited, geometry.content_box);
        }
        self.rounded_clips(calculated, geometry);
        if matches!(calculated.element, Element::Image { .. }) {
            self.resources.prepare_node(stamp, authored, geometry)?;
        }
        Ok(())
    }

    fn paint_node(
        &mut self,
        ui: &mut egui::Ui,
        stamp: ElementStamp,
        authored: &Container,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> Result<Option<NodeOutput>, String> {
        if !self.allows_node(stamp.key) {
            return Ok(None);
        }
        if geometry.key != stamp.key {
            return Err("widget identity does not match geometry".to_owned());
        }
        let parent_opacity = geometry
            .parent
            .and_then(|key| self.opacity.get(&key))
            .copied()
            .unwrap_or(1.0);
        let own_opacity = calculated.calculated_opacity.unwrap_or(1.0);
        if !own_opacity.is_finite() {
            return Err("nonfinite native widget opacity".to_owned());
        }
        let opacity = parent_opacity * own_opacity.clamp(0.0, 1.0);
        self.opacity.insert(stamp.key, opacity);
        let mut text_style = text::TextStyle::resolve(
            calculated,
            geometry.parent.and_then(|key| self.text_styles.get(&key)),
        );
        text_style.establish_ellipsis(calculated, geometry.content_box);
        self.text_styles.insert(stamp.key, text_style.clone());
        let clips = self.rounded_clips(calculated, geometry);
        let cursor = self.inherit_cursor(calculated, geometry).or_else(|| {
            // Browsers show the text cursor over selectable text.
            (matches!(authored.element, Element::Raw { .. } | Element::Text { .. })
                && text_style.selectable())
            .then_some(Cursor::Text)
        });
        // Even fully clipped ancestors prepare inherited state for escaping children.
        if geometry.visible_bounds().is_none() {
            return Ok(None);
        }
        ui.multiply_opacity(opacity);
        let painter = ui
            .painter()
            .with_clip_rect(geometry.paint_clip.intersect(ui.clip_rect()));
        paint::box_paint(
            &painter,
            calculated,
            geometry.border_box,
            geometry.transform.scale,
            &clips,
        );
        // Content egui paints itself (text, native widgets) is clipped to the
        // ancestors' rounded corners after painting; images clip themselves.
        let own_paint = paint::next_shape(ui.ctx(), ui.layer_id());
        let (output, structural) = match &authored.element {
            Element::Input { .. }
            | Element::Textarea { .. }
            | Element::Select { .. }
            | Element::Option { .. } => {
                self.forms.set_rounded_clips(stamp, &clips);
                let output = self
                    .forms
                    .paint_node(ui, stamp, authored, calculated, geometry)?;
                (output, false)
            }
            Element::Image { .. } => {
                self.resources.set_rounded_clips(stamp, &clips);
                let output = self
                    .resources
                    .paint_node(ui, stamp, authored, calculated, geometry)?;
                (output, false)
            }
            Element::Canvas => {
                self.canvas.set_rounded_clips(stamp, &clips);
                let output = self
                    .canvas
                    .paint_node(ui, stamp, authored, calculated, geometry)?;
                (output, false)
            }
            _ => {
                let semantics =
                    self.paint_structure(ui, stamp, authored, calculated, geometry, &text_style)?;
                let output =
                    self.structural_response(ui, &painter, stamp, authored, geometry, semantics);
                (output, true)
            }
        };
        if !matches!(authored.element, Element::Image { .. }) {
            paint::clip_shapes_since(ui.ctx(), ui.layer_id(), own_paint, &clips);
        }
        if authored.debug == Some(true) {
            self.debug_outline(ui, stamp, calculated, geometry);
        }
        apply_cursor(ui, geometry, cursor, structural.then_some(&output.response));
        Ok(Some(output))
    }
}

/// Gives each image of the fresh calculated forest the natural size of its
/// decoded resource, for the calculator to size it like an HTML `<img>`.
fn apply_intrinsic_sizes(
    document: &Document,
    keys: &[ElementKey],
    nodes: &mut [Container],
    resources: &impl WidgetAdapter,
) {
    for (&key, node) in keys.iter().zip(nodes) {
        if matches!(node.element, Element::Image { .. }) {
            node.intrinsic_size = resources.intrinsic_size(key).map(|size| (size.x, size.y));
        }
        apply_intrinsic_sizes(
            document,
            &document.children(key),
            &mut node.children,
            resources,
        );
    }
}

/// Sets the pointer cursor when the pointer is over this node. Nodes paint
/// back to front, so the topmost node under the pointer sets it last.
///
/// An authored (inherited) `cursor` wins. Without one, a structural node shows
/// the hand when it is an enabled click target and the arrow otherwise, while
/// native controls keep the cursor egui gives them.
fn apply_cursor(
    ui: &egui::Ui,
    geometry: &NodeGeometry<ElementKey>,
    cursor: Option<Cursor>,
    structural: Option<&egui::Response>,
) {
    let Some(bounds) = geometry.visible_bounds() else {
        return;
    };
    if !ui
        .ctx()
        .pointer_hover_pos()
        .is_some_and(|pointer| bounds.contains(pointer))
    {
        return;
    }
    let icon = match (cursor.and_then(cursor_icon), structural) {
        (Some(icon), _) => icon,
        (None, Some(response)) if response.sense.senses_click() && response.enabled() => {
            egui::CursorIcon::PointingHand
        }
        (None, Some(_)) => egui::CursorIcon::Default,
        (None, None) => return,
    };
    ui.ctx().set_cursor_icon(icon);
}

/// The egui cursor for a CSS `cursor` value; `auto` has none.
const fn cursor_icon(cursor: Cursor) -> Option<egui::CursorIcon> {
    use egui::CursorIcon as Icon;
    Some(match cursor {
        Cursor::Auto => return None,
        Cursor::Pointer => Icon::PointingHand,
        Cursor::Text => Icon::Text,
        Cursor::Crosshair => Icon::Crosshair,
        Cursor::Move => Icon::Move,
        Cursor::NotAllowed => Icon::NotAllowed,
        Cursor::NoDrop => Icon::NoDrop,
        Cursor::Grab => Icon::Grab,
        Cursor::Grabbing => Icon::Grabbing,
        Cursor::AllScroll => Icon::AllScroll,
        Cursor::ColResize => Icon::ResizeColumn,
        Cursor::RowResize => Icon::ResizeRow,
        Cursor::NResize => Icon::ResizeNorth,
        Cursor::EResize => Icon::ResizeEast,
        Cursor::SResize => Icon::ResizeSouth,
        Cursor::WResize => Icon::ResizeWest,
        Cursor::NeResize => Icon::ResizeNorthEast,
        Cursor::NwResize => Icon::ResizeNorthWest,
        Cursor::SeResize => Icon::ResizeSouthEast,
        Cursor::SwResize => Icon::ResizeSouthWest,
        Cursor::EwResize => Icon::ResizeHorizontal,
        Cursor::NsResize => Icon::ResizeVertical,
        Cursor::NeswResize => Icon::ResizeNeSw,
        Cursor::ZoomIn => Icon::ZoomIn,
        Cursor::ZoomOut => Icon::ZoomOut,
    })
}

/// The layer debug outlines paint in: above the document (which paints in the
/// background layer), below popups.
fn debug_layer() -> egui::LayerId {
    egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::unique("hyperchad-debug-outlines"),
    )
}

/// Outline color of `debug` elements.
pub(super) const DEBUG_OUTLINE: egui::Color32 = egui::Color32::from_rgb(255, 0, 255);

impl<F, R, C> WidgetPainter<F, R, C> {
    /// A `debug` element: the HTML renderer logs it whenever it renders it
    /// (`element_to_html: DEBUG`); this logs it once per generation and draws
    /// a one-point outline over its border box, above all document content
    /// like a CSS `outline`, so it can be found on screen. Neither changes
    /// layout.
    fn debug_outline(
        &mut self,
        ui: &egui::Ui,
        stamp: ElementStamp,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) {
        if self.debug_logged.insert(stamp.key, stamp.generation) != Some(stamp.generation) {
            log::info!("HyperChad egui: DEBUG {calculated}");
        }
        ui.ctx()
            .layer_painter(debug_layer())
            .with_clip_rect(geometry.paint_clip)
            .rect_stroke(
                geometry.border_box,
                0.0,
                egui::Stroke::new(1.0, DEBUG_OUTLINE),
                egui::StrokeKind::Inside,
            );
    }

    /// The node's computed `cursor` (inherited through the DOM, as in CSS).
    fn inherit_cursor(
        &mut self,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> Option<Cursor> {
        // User-agent styles: links, and buttons through the HTML renderer's
        // `remove-button-styles` class, show the pointer.
        let user_agent = matches!(
            calculated.element,
            Element::Button { .. } | Element::Anchor { href: Some(_), .. }
        )
        .then_some(Cursor::Pointer);
        let cursor = calculated.cursor.or(user_agent).or_else(|| {
            geometry
                .parent
                .and_then(|key| self.cursors.get(&key))
                .copied()
        });
        if let Some(cursor) = cursor {
            self.cursors.insert(geometry.key, cursor);
        } else {
            self.cursors.remove(&geometry.key);
        }
        cursor
    }

    /// Returns the rounded clips that apply to this node and records the clips
    /// for its descendants. Clips follow the containing-block chain, like the
    /// rectangular clip: a fixed node escapes them.
    fn rounded_clips(
        &mut self,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> Vec<paint::RoundedClip> {
        let inherited = geometry
            .containing_block
            .and_then(|key| self.rounded_clips.get(&key))
            .cloned()
            .unwrap_or_default();
        let mut descendants = inherited.clone();
        if let Some(clip) =
            paint::RoundedClip::overflow(calculated, geometry.border_box, geometry.transform.scale)
        {
            descendants.push(clip);
        }
        self.rounded_clips.insert(geometry.key, descendants);
        inherited
    }

    fn paint_summary(
        &self,
        painter: &egui::Painter,
        stamp: ElementStamp,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> (Role, bool) {
        self.summary_owners
            .get(&stamp.key)
            .map_or((Role::GenericContainer, false), |owner| {
                let open = self.disclosure.get(owner).is_some_and(|state| state.open);
                let size = 5.0 * geometry.transform.scale;
                let center = egui::pos2(
                    geometry
                        .transform
                        .scale
                        .mul_add(-8.0, geometry.content_box.left()),
                    (calculated.calculated_font_size.unwrap_or(14.0) * geometry.transform.scale)
                        .mul_add(0.5, geometry.content_box.top()),
                );
                let points = if open {
                    vec![
                        center + egui::vec2(-size, -size * 0.5),
                        center + egui::vec2(size, -size * 0.5),
                        center + egui::vec2(0.0, size * 0.5),
                    ]
                } else {
                    vec![
                        center + egui::vec2(-size * 0.5, -size),
                        center + egui::vec2(size * 0.5, 0.0),
                        center + egui::vec2(-size * 0.5, size),
                    ]
                };
                painter.add(egui::Shape::convex_polygon(
                    points,
                    calculated.color.map_or(egui::Color32::BLACK, paint::color),
                    egui::Stroke::NONE,
                ));
                (Role::Button, true)
            })
    }
    fn paint_details(
        &self,
        painter: &egui::Painter,
        stamp: ElementStamp,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> (Role, bool) {
        if self
            .summary_owners
            .values()
            .any(|owner| *owner == stamp.key)
        {
            (Role::Group, false)
        } else {
            let open = self
                .disclosure
                .get(&stamp.key)
                .is_some_and(|state| state.open);
            let summary_rect = egui::Rect::from_min_size(
                geometry.padding_box.min,
                egui::vec2(
                    geometry.padding_box.width(),
                    24.0 * geometry.transform.scale,
                ),
            );
            painter.text(
                summary_rect.left_center(),
                egui::Align2::LEFT_CENTER,
                if open { "▾ Details" } else { "▸ Details" },
                egui::FontId::proportional(
                    calculated.calculated_font_size.unwrap_or(14.0) * geometry.transform.scale,
                ),
                calculated.color.map_or(egui::Color32::BLACK, paint::color),
            );
            (Role::Button, true)
        }
    }
    fn paint_structure(
        &self,
        ui: &egui::Ui,
        stamp: ElementStamp,
        authored: &Container,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
        text_style: &text::TextStyle,
    ) -> Result<(Role, bool), String> {
        let painter = &ui
            .painter()
            .with_clip_rect(geometry.paint_clip.intersect(ui.clip_rect()));
        Ok(match &authored.element {
            // Raw is also the production HTML parser's ordinary text-run node.
            // Native policy is literal text for BOTH variants, not HTML execution
            // or reparsing: provenance is absent, so angle/entity heuristics would
            // corrupt legitimate text. HTML-only unescaped markup has no native
            // interpretation; its source is deliberately displayed verbatim.
            Element::Raw { value } | Element::Text { value } => {
                let run = text::text_run(
                    painter,
                    calculated,
                    text_style,
                    value,
                    geometry.content_box,
                    geometry.transform.scale,
                )?;
                if text_style.selectable() {
                    text::paint_selectable_text(
                        ui,
                        egui::Id::unique(("hyperchad-text-selection", stamp.key)),
                        run,
                    );
                } else {
                    painter.galley(run.origin, run.galley, run.color);
                }
                (Role::Label, false)
            }
            Element::Button { .. } => (Role::Button, true),
            Element::Anchor { href, .. } => (Role::Link, href.is_some()),
            Element::Summary => self.paint_summary(painter, stamp, calculated, geometry),
            Element::Heading { .. } => (Role::Heading, false),
            Element::OrderedList | Element::UnorderedList => (Role::List, false),
            Element::ListItem => {
                if let Some(marker) = self.list_markers.get(&stamp.key) {
                    let size =
                        calculated.calculated_font_size.unwrap_or(14.0) * geometry.transform.scale;
                    painter.text(
                        geometry.content_box.left_top() - egui::vec2(size * 0.4, 0.0),
                        egui::Align2::RIGHT_TOP,
                        marker,
                        egui::FontId::proportional(size),
                        // The marker takes the item's (inherited) color.
                        text_style.foreground(),
                    );
                }
                (Role::ListItem, false)
            }
            Element::Table => (Role::Table, false),
            Element::THead | Element::TBody => (Role::RowGroup, false),
            Element::TR => (Role::Row, false),
            Element::TH { .. } => (Role::ColumnHeader, false),
            Element::TD { .. } => (Role::Cell, false),
            Element::Aside => (Role::Complementary, false),
            Element::Main => (Role::Main, false),
            Element::Header => (Role::Header, false),
            Element::Footer => (Role::Footer, false),
            Element::Form { .. } => (Role::Form, false),
            Element::Details { .. } => self.paint_details(painter, stamp, calculated, geometry),
            Element::Div | Element::Span | Element::Section => (Role::GenericContainer, false),
            Element::Input { .. }
            | Element::Textarea { .. }
            | Element::Select { .. }
            | Element::Option { .. }
            | Element::Image { .. }
            | Element::Canvas => unreachable!("adapter nodes dispatch before structural painting"),
        })
    }
    fn structural_response(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        stamp: ElementStamp,
        authored: &Container,
        geometry: &NodeGeometry<ElementKey>,
        semantics: (Role, bool),
    ) -> NodeOutput {
        let (role, interactive) = semantics;
        if authored
            .data
            .get("disabled")
            .is_some_and(|value| value != "false")
            && matches!(authored.element, Element::Button { .. })
        {
            ui.disable();
        }
        let bounds = geometry.visible_bounds().expect("visibility checked above");
        let bounds = if matches!(authored.element, Element::Details { .. }) && interactive {
            bounds.intersect(egui::Rect::from_min_size(
                geometry.padding_box.min,
                egui::vec2(
                    geometry.padding_box.width(),
                    24.0 * geometry.transform.scale,
                ),
            ))
        } else {
            bounds
        };
        // Hover-only descendants cannot steal the parent's click/focus response.
        let mut response = ui.interact(
            bounds,
            egui::Id::unique(stamp.key),
            if interactive {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            },
        );
        let disclosure_owner = self.summary_owners.get(&stamp.key).copied().or_else(|| {
            (matches!(authored.element, Element::Details { .. }) && interactive)
                .then_some(stamp.key)
        });
        if let Some(owner) = disclosure_owner
            && response.clicked()
            && let Some(state) = self.disclosure.get_mut(&owner)
        {
            state.open = !state.open;
            // Its content shows or hides: lay the document out again
            self.disclosure_toggled = true;
            response.mark_changed();
            ui.ctx().request_repaint();
        }
        let name = if matches!(authored.element, Element::Details { .. }) && interactive {
            "Details".to_owned()
        } else {
            accessible_name(authored)
        };
        self.response_accessibility(
            &response,
            authored,
            bounds,
            (role, interactive),
            &name,
            disclosure_owner,
        );
        if interactive && response.has_focus() {
            painter.rect_stroke(
                bounds.shrink(1.0),
                0.0,
                ui.visuals().selection.stroke,
                egui::StrokeKind::Inside,
            );
        }
        NodeOutput {
            response,
            value: None,
        }
    }
    fn response_accessibility(
        &self,
        response: &egui::Response,
        authored: &Container,
        bounds: egui::Rect,
        semantics: (Role, bool),
        name: &str,
        disclosure_owner: Option<ElementKey>,
    ) {
        let (role, interactive) = semantics;
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                if matches!(authored.element, Element::Anchor { .. }) {
                    egui::Role::Link
                } else if interactive {
                    egui::Role::Button
                } else {
                    egui::Role::Label
                },
                response.enabled(),
                name,
            )
        });
        response.ctx.accesskit_node_builder(response.id, |node| {
            node.set_role(role);
            node.set_label(name.to_owned());
            if let Some(owner) = disclosure_owner
                && let Some(state) = self.disclosure.get(&owner)
            {
                node.set_expanded(state.open);
            }
            node.set_bounds(egui::accesskit::Rect {
                x0: f64::from(bounds.left()),
                y0: f64::from(bounds.top()),
                x1: f64::from(bounds.right()),
                y1: f64::from(bounds.bottom()),
            });
            if let Element::Heading { size } = &authored.element {
                use hyperchad_transformer::HeaderSize;
                node.set_level(match size {
                    HeaderSize::H1 => 1,
                    HeaderSize::H2 => 2,
                    HeaderSize::H3 => 3,
                    HeaderSize::H4 => 4,
                    HeaderSize::H5 => 5,
                    HeaderSize::H6 => 6,
                });
            }
        });
    }
}

fn accessible_name(node: &Container) -> String {
    fn append(node: &Container, output: &mut String) {
        match &node.element {
            Element::Text { value } | Element::Raw { value } => output.push_str(value),
            Element::Image { alt: Some(alt), .. } => output.push_str(alt),
            _ => {} // Native control values are excluded from names.
        }
        for child in &node.children {
            append(child, output);
        }
    }
    let mut result = String::new();
    append(node, &mut result);
    result.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_button_name_includes_literal_raw_text() {
        let node = Container {
            element: Element::Button { r#type: None },
            children: vec![
                Container {
                    element: Element::Text {
                        value: " Play ".to_owned(),
                    },
                    ..Container::default()
                },
                Container {
                    element: Element::Span,
                    children: vec![Container {
                        element: Element::Text {
                            value: " album".to_owned(),
                        },
                        ..Container::default()
                    }],
                    ..Container::default()
                },
                Container {
                    element: Element::Raw {
                        value: "<b>not rendered</b>".to_owned(),
                    },
                    ..Container::default()
                },
            ],
            ..Container::default()
        };
        assert_eq!(accessible_name(&node), "Play album<b>not rendered</b>");
    }
}
