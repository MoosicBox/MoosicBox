//! Native response and paint ownership regression tests (no window or renderer).
use super::*;
use crate::{document::ViewOrigin, geometry::GeometryTransform};
use egui::{Rect, pos2, vec2};

#[derive(Default)]
struct Adapter(usize);
impl WidgetAdapter for Adapter {
    fn reconcile(&mut self, _: &Document, _: &[MutationSummary]) -> Result<(), String> {
        Ok(())
    }
    fn paint_node(
        &mut self,
        ui: &mut egui::Ui,
        stamp: ElementStamp,
        _: &Container,
        _: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> Result<NodeOutput, String> {
        self.0 += 1;
        Ok(NodeOutput {
            response: ui.interact(
                geometry.content_box,
                egui::Id::unique(stamp.key),
                egui::Sense::click(),
            ),
            value: Some("adapter-value".to_owned()),
        })
    }
}

fn document(node: Container) -> (Document, ElementStamp) {
    let mut document = Document::new();
    document
        .apply_view(
            hyperchad_renderer::View {
                primary: Some(node),
                ..Default::default()
            },
            ViewOrigin::Navigation,
        )
        .unwrap();
    let stamp = document.stamp(document.root_keys()[0]).unwrap();
    (document, stamp)
}

fn geometry(stamp: ElementStamp) -> NodeGeometry<ElementKey> {
    let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(120.0, 40.0));
    NodeGeometry {
        key: stamp.key,
        container_id: 0,
        parent: None,
        containing_block: None,
        margin_box: rect,
        padding_box: rect,
        content_box: rect,
        border_box: rect,
        scrollbar_gutter: eframe::egui::Vec2::ZERO,
        paint_clip: rect,
        descendant_clip: rect,
        transform: GeometryTransform {
            origin: rect.min,
            scale: 1.0,
        },
        scroll_extent: Rect::from_min_size(pos2(0.0, 0.0), rect.size()),
        scroll_max: egui::Vec2::ZERO,
        scroll_offset: egui::Vec2::ZERO,
        visible: true,
        fixed: false,
    }
}

#[test]
fn button_does_not_paint_descendant_text_or_allocate_child_layout() {
    let authored = Container {
        element: Element::Button { r#type: None },
        children: vec![Container {
            element: Element::Text {
                value: "one label".to_owned(),
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let (document, stamp) = document(authored.clone());
    let context = egui::Context::default();
    let mut painter =
        WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
    painter.reconcile(&document, &[]).unwrap();
    let mut text_shapes = 0;
    let _ = {
        let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
            ctx.root_ui(|ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let output = painter
                        .paint_node(ui, stamp, &authored, &authored, &geometry(stamp))
                        .unwrap()
                        .unwrap();
                    assert_eq!(output.response.rect, geometry(stamp).border_box);
                    assert_eq!(output.value, None);
                })
            });
        });
        output.textures_delta.clear();
        output
    };
    // A structural button has no native label widget. Descendant traversal is
    // the only code that may emit its text, verified below using the shape list.
    let output = {
        let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
            ctx.root_ui(|ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    painter
                        .paint_node(ui, stamp, &authored, &authored, &geometry(stamp))
                        .unwrap();
                })
            });
        });
        output.textures_delta.clear();
        output
    };
    for shape in output.shapes {
        if matches!(shape.shape, egui::Shape::Text(_)) {
            text_shapes += 1;
        }
    }
    assert_eq!(text_shapes, 0);
    assert_eq!(painter.forms.0, 0);
}

#[test]
fn textarea_delegates_exactly_once_and_preserves_changed_value() {
    let authored = Container {
        element: Element::Textarea {
            value: "native".to_owned(),
            placeholder: None,
            name: None,
            rows: None,
            cols: None,
        },
        ..Default::default()
    };
    let (document, stamp) = document(authored.clone());
    let mut painter =
        WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
    painter.reconcile(&document, &[]).unwrap();
    let context = egui::Context::default();
    let _ = {
        let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
            ctx.root_ui(|ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let result = painter
                        .paint_node(ui, stamp, &authored, &authored, &geometry(stamp))
                        .unwrap()
                        .unwrap();
                    assert_eq!(result.value.as_deref(), Some("adapter-value"));
                })
            });
        });
        output.textures_delta.clear();
        output
    };
    assert_eq!(painter.forms.0, 1);
    assert_eq!(painter.resources.0, 0);
    assert_eq!(painter.canvas.0, 0);
}

#[test]
fn custom_link_has_native_role_name_and_clipped_geometry() {
    let authored = Container {
        element: Element::Anchor {
            target: None,
            href: Some("/album".to_owned()),
        },
        children: vec![Container {
            element: Element::Text {
                value: "Album".to_owned(),
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let (document, stamp) = document(authored.clone());
    let context = egui::Context::default();
    context.enable_accesskit();
    let mut painter =
        WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
    painter.reconcile(&document, &[]).unwrap();
    let mut projected = geometry(stamp);
    projected.paint_clip = Rect::from_min_max(pos2(30.0, 25.0), pos2(100.0, 55.0));
    let output = {
        let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
            ctx.root_ui(|ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    painter
                        .paint_node(ui, stamp, &authored, &authored, &projected)
                        .unwrap();
                })
            });
        });
        output.textures_delta.clear();
        output
    };
    let update = output
        .platform_output
        .accesskit_update
        .expect("native accessibility update");
    let node = update
        .nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| node.role() == egui::accesskit::Role::Link)
        .expect("link semantic node");
    assert_eq!(node.label(), Some("Album"));
    assert_eq!(
        node.bounds(),
        Some(egui::accesskit::Rect {
            x0: 30.0,
            y0: 25.0,
            x1: 100.0,
            y1: 55.0
        })
    );
}

#[test]
fn frame_trait_forwards_disclosure_policy_and_suppresses_native_select_text() {
    let authored = Container {
        element: Element::Select {
            name: None,
            selected: None,
            multiple: None,
            disabled: None,
            autofocus: None,
        },
        children: vec![Container {
            element: Element::Option {
                value: Some("x".to_owned()),
                disabled: None,
            },
            children: vec![Container {
                element: Element::Text {
                    value: "Choice".to_owned(),
                },
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let (document, stamp) = document(authored);
    let option = document.children(stamp.key)[0];
    let text = document.children(option)[0];
    let mut painter =
        WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
    let frame_painter: &mut dyn FramePainter = &mut painter;
    frame_painter.reconcile(&document, &[]).unwrap();
    let mut roots = document.roots().to_vec();
    frame_painter.prepare_layout(&document, &mut roots).unwrap();
    assert!(frame_painter.allows_node(stamp.key));
    assert!(!frame_painter.allows_node(option));
    assert!(!frame_painter.allows_node(text));
}

#[test]
fn closed_details_paints_native_fallback_with_expanded_semantics() {
    let authored = Container {
        element: Element::Details { open: None },
        ..Default::default()
    };
    let (document, stamp) = document(authored.clone());
    let context = egui::Context::default();
    context.enable_accesskit();
    let mut painter =
        WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
    painter.reconcile(&document, &[]).unwrap();
    let output = {
        let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
            ctx.root_ui(|ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    assert!(
                        painter
                            .paint_node(ui, stamp, &authored, &authored, &geometry(stamp))
                            .unwrap()
                            .is_some()
                    );
                })
            });
        });
        output.textures_delta.clear();
        output
    };
    let update = output.platform_output.accesskit_update.unwrap();
    let node = update
        .nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| node.role() == egui::accesskit::Role::Button)
        .unwrap();
    assert_eq!(node.label(), Some("Details"));
    assert_eq!(node.is_expanded(), Some(false));
}

#[test]
fn raw_source_is_literal_native_text_without_angle_or_entity_heuristics() {
    for value in ["<strong>not HTML</strong>", "a < b &amp; c > d"] {
        let authored = Container {
            element: Element::Raw {
                value: value.to_owned(),
            },
            ..Default::default()
        };
        let (document, stamp) = document(authored.clone());
        let context = egui::Context::default();
        let mut painter =
            WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
        painter.reconcile(&document, &[]).unwrap();
        let mut calculated = authored.clone();
        calculated.calculated_text_wrap_width = Some(geometry(stamp).content_box.width());
        let output = {
            let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
                ctx.root_ui(|ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        assert!(
                            painter
                                .paint_node(ui, stamp, &authored, &calculated, &geometry(stamp))
                                .unwrap()
                                .is_some()
                        );
                    })
                });
            });
            output.textures_delta.clear();
            output
        };
        assert!(output.shapes.iter().any(
            |shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == value)
        ));
    }
}

#[test]
fn production_html_raw_labels_emit_visible_white_glyph_meshes() {
    let parsed = Container::try_from("<div><h1>Heading</h1><span>Name</span><span>Enabled</span><button>Submit</button><a href='/next'>Continue</a></div>").unwrap();
    let (document, _) = document(parsed);
    let raw_keys: Vec<_> = document.keys().into_iter().filter(|key| matches!(&document.get(*key).unwrap().element, Element::Raw { value } if !value.trim().is_empty())).collect();
    assert_eq!(
        raw_keys.len(),
        5,
        "fixture must exercise real production parser Raw nodes"
    );
    let context = egui::Context::default();
    let mut painter =
        WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
    painter.reconcile(&document, &[]).unwrap();
    let output = {
        let mut output = context.run_pass(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0))),
                ..Default::default()
            },
            |ctx| {
                ctx.root_ui(|ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        for (index, &key) in raw_keys.iter().enumerate() {
                            let stamp = document.stamp(key).unwrap();
                            let authored = document.get(key).unwrap();
                            let mut calculated = authored.clone();
                            calculated.color = Some(hyperchad_color::Color {
                                r: 255,
                                g: 255,
                                b: 255,
                                a: None,
                            });
                            calculated.calculated_text_wrap_width =
                                Some(geometry(stamp).content_box.width());
                            calculated.calculated_font_size = Some(20.0);
                            let mut projected = geometry(stamp);
                            let offset =
                                egui::vec2(0.0, f32::from(u16::try_from(index).unwrap()) * 45.0);
                            projected.content_box = projected.content_box.translate(offset);
                            projected.border_box = projected.content_box;
                            projected.padding_box = projected.content_box;
                            projected.paint_clip = projected.content_box;
                            painter
                                .paint_node(ui, stamp, authored, &calculated, &projected)
                                .unwrap();
                        }
                    })
                });
            },
        );
        output.textures_delta.clear();
        output
    };
    let labels: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(labels.len(), 5);
    for label in labels {
        assert!(!label.galley.is_empty());
        assert_eq!(
            label.galley.job.sections[0].format.color,
            egui::Color32::WHITE
        );
        assert!(label.galley.mesh_bounds.is_positive());
    }
    let primitives = context.tessellate(output.shapes, output.pixels_per_point);
    let visible_glyph_vertices = primitives
        .iter()
        .filter_map(|primitive| match &primitive.primitive {
            egui::epaint::Primitive::Mesh(mesh) => Some((primitive.clip_rect, mesh)),
            egui::epaint::Primitive::Callback(_) => None,
        })
        .flat_map(|(clip, mesh)| {
            mesh.vertices.iter().filter(move |vertex| {
                vertex.color == egui::Color32::WHITE
                    && vertex.uv != egui::epaint::WHITE_UV
                    && clip.contains(vertex.pos)
            })
        })
        .count();
    assert!(
        visible_glyph_vertices > 20,
        "actual clipped glyph meshes must contain opaque white vertices, not just semantic nodes"
    );
}

fn paint_once(
    painter: &mut WidgetPainter<Adapter, Adapter, Adapter>,
    context: &egui::Context,
    stamp: ElementStamp,
    node: &Container,
) -> egui::FullOutput {
    let mut output = context.run_pass(egui::RawInput::default(), |ctx| {
        ctx.root_ui(|ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                painter
                    .paint_node(ui, stamp, node, node, &geometry(stamp))
                    .unwrap();
            })
        });
    });
    output.textures_delta.clear();
    output
}

/// Drags over a text node from `from` to `to`, then copies; returns the
/// copied text and the cursor shown while hovering it.
fn drag_select_and_copy(
    node: &Container,
    from: egui::Pos2,
    to: egui::Pos2,
) -> (Option<String>, egui::CursorIcon) {
    use egui::{Event, PointerButton};
    let (document, stamp) = document(node.clone());
    let mut painter =
        WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
    painter.reconcile(&document, &[]).unwrap();
    let context = egui::Context::default();
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut copied = None;
    let mut hover_cursor = None;
    for events in [
        vec![Event::PointerMoved(from)],
        vec![button(from, true)],
        vec![Event::PointerMoved(to)],
        vec![button(to, false)],
        vec![Event::Copy],
    ] {
        let mut output = context.run_pass(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ctx| {
                ctx.root_ui(|ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        painter
                            .paint_node(ui, stamp, node, node, &geometry(stamp))
                            .unwrap();
                    })
                });
            },
        );
        output.textures_delta.clear();
        hover_cursor.get_or_insert(output.platform_output.cursor_icon);
        for command in output.platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                copied = Some(text);
            }
        }
    }
    (copied, hover_cursor.unwrap())
}

#[test]
fn static_text_selects_with_a_drag_and_copies_unless_user_select_none() {
    use hyperchad_transformer::models::UserSelect;
    let text = |user_select| Container {
        element: Element::Text {
            value: "Hello world".to_owned(),
        },
        calculated_font_size: Some(14.0),
        calculated_text_wrap_width: Some(f32::INFINITY),
        user_select,
        ..Default::default()
    };
    let (from, to) = (pos2(10.5, 27.0), pos2(129.0, 27.0));
    let (copied, cursor) = drag_select_and_copy(&text(None), from, to);
    assert_eq!(copied.as_deref(), Some("Hello world"));
    assert_eq!(cursor, egui::CursorIcon::Text);
    let (copied, cursor) = drag_select_and_copy(&text(Some(UserSelect::None)), from, to);
    assert_eq!(copied, None);
    assert_eq!(cursor, egui::CursorIcon::Default);
    // A press on an `fx-drop` element drags it instead.
    let mut draggable = text(None);
    draggable.actions = vec![hyperchad_actions::Action {
        trigger: hyperchad_actions::ActionTrigger::Drop,
        effect: hyperchad_actions::ActionType::NoOp.into(),
    }];
    let (copied, _) = drag_select_and_copy(&draggable, from, to);
    assert_eq!(copied, None);
}

#[test]
fn debug_elements_get_an_outline_over_their_border_box() {
    let outlines = |debug| {
        let node = Container {
            debug,
            ..Default::default()
        };
        let (document, stamp) = document(node.clone());
        let mut painter =
            WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
        painter.reconcile(&document, &[]).unwrap();
        let output = paint_once(&mut painter, &egui::Context::default(), stamp, &node);
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.stroke.color == dispatch::DEBUG_OUTLINE => {
                    Some(rect.rect)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        outlines(Some(true)),
        [Rect::from_min_size(pos2(10.0, 20.0), vec2(120.0, 40.0))]
    );
    assert_eq!(outlines(None), []);
    assert_eq!(outlines(Some(false)), []);
}

#[test]
fn toggling_a_disclosure_asks_for_a_new_layout() {
    use egui::{Event, PointerButton};
    let authored = Container {
        element: Element::Details { open: None },
        children: vec![Container::default()],
        ..Default::default()
    };
    let (document, stamp) = document(authored.clone());
    let body = document.children(stamp.key)[0];
    let mut painter =
        WidgetPainter::new(Adapter::default(), Adapter::default(), Adapter::default());
    painter.reconcile(&document, &[]).unwrap();
    let mut roots = document.roots().to_vec();
    painter.prepare_layout(&document, &mut roots).unwrap();
    assert!(!painter.allows_node(body));
    assert!(!FramePainter::take_layout_invalidation(&mut painter));

    let context = egui::Context::default();
    let at = pos2(20.0, 30.0);
    let button = |pressed| Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [
        vec![Event::PointerMoved(at)],
        vec![button(true)],
        vec![button(false)],
    ] {
        let mut output = context.run_pass(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ctx| {
                ctx.root_ui(|ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        painter
                            .paint_node(ui, stamp, &authored, &authored, &geometry(stamp))
                            .unwrap();
                    })
                });
            },
        );
        output.textures_delta.clear();
    }

    // Opened: laid out again (once), its body showing
    assert!(FramePainter::take_layout_invalidation(&mut painter));
    assert!(!FramePainter::take_layout_invalidation(&mut painter));
    let mut roots = document.roots().to_vec();
    painter.prepare_layout(&document, &mut roots).unwrap();
    assert!(painter.allows_node(body));
    assert_ne!(roots[0].children[0].hidden, Some(true));
}
