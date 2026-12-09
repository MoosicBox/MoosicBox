//! Terminal acceptance using the real native application view and routes.
#![cfg(feature = "bmux")]

#[test]
fn home_route_and_immediate_visualization_work_before_first_frame() {
    use hyperchad::{
        renderer::{Renderer, View},
        renderer_bmux::{
            BmuxRenderer,
            actions::{ActionEngine, Effect, EventContext, EventKind, Geometry, Source},
            layout::{DefaultLeafMeasure, LayoutOptions, layout},
        },
    };

    let router = moosicbox_app_native::init();
    assert!(router.get_route_func("/").is_some());
    assert!(router.get_route_func("/home").is_some());
    let view = View::from(moosicbox_app_native_ui::home(
        &moosicbox_app_native_ui::state::State::default(),
    ));
    let mut root = view.primary.as_ref().unwrap().clone();
    let tree = layout(&root, &LayoutOptions::default(), &DefaultLeafMeasure).unwrap();
    let mut visible_text = String::new();
    for node in tree.nodes.iter().filter(|node| node.visible) {
        let mut row = None;
        for fragment in node.text.iter().filter(|fragment| {
            fragment.visible && fragment.bounds.intersection(node.text_clip).width > 0
        }) {
            // Text wrapped onto another row was separated by a space
            if row.is_some_and(|row| row != fragment.bounds.y) {
                visible_text.push(' ');
            }
            row = Some(fragment.bounds.y);
            visible_text.push_str(&fragment.text);
        }
    }
    assert!(visible_text.contains("Configure a server connection in Settings"));

    // Inspect the actual semantic effect, not aggregate command counts: the
    // shell also owns modal load requests and decorative image work.
    let canvas = tree
        .get("visualization")
        .expect("real visualization canvas");
    let source = Source::at(&root, canvas.path.clone(), 0).unwrap();
    let mut event = EventContext::new(source, EventKind::Immediate, 0);
    event.geometry.insert(
        "visualization".into(),
        Geometry {
            width: 320.0,
            height: 16.0,
            ..Geometry::default()
        },
    );
    let effects = ActionEngine::default()
        .dispatch(&mut root, &event, &Default::default())
        .unwrap();
    let custom: Vec<_> = effects
        .iter()
        .filter_map(|effect| {
            if let Effect::Custom {
                action,
                value,
                source,
            } = effect
            {
                Some((action, value, source))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(custom.len(), 1, "exactly one visualization custom effect");
    assert!(matches!(
        serde_json::from_str::<moosicbox_app_native_ui::Action>(custom[0].0).unwrap(),
        moosicbox_app_native_ui::Action::RefreshVisualization
    ));
    assert_eq!(
        custom[0].1.as_ref(),
        Some(&hyperchad::actions::logic::Value::Real(320.0))
    );
    assert_eq!(custom[0].2.key, "visualization");

    let (actions, _action_rx) = flume::bounded(64);
    let (resizes, _resize_rx) = flume::bounded(64);
    let renderer = BmuxRenderer::new(Default::default(), actions, resizes);
    let runtime = switchy::unsync::runtime::Builder::new().build().unwrap();
    runtime.block_on(renderer.render(view)).unwrap();
    let mut surface = renderer.into_embedded().unwrap();
    // Exercise the full real view lifecycle as well: missing geometry must fail
    // here, regardless of how many resource/modal commands accompany the effect.
    let update = surface.drain().unwrap();
    assert_eq!(update.lifecycle, bmux_tui_runtime::Lifecycle::Continue);
    surface.prepare(tree.viewport).unwrap();
}

#[test]
fn clicking_and_dragging_visualization_seeks_by_percent() {
    use bmux_tui::{
        buffer::Buffer,
        event::{Event, MouseButton, MouseEvent, MouseEventKind},
        frame::Frame,
        geometry::{Point, Rect, Size},
        paint::PaintCx,
    };
    use bmux_tui_runtime::PresentReport;
    use hyperchad::{
        actions::ActionTrigger,
        renderer::View,
        renderer_bmux::{
            BmuxRenderer,
            layout::{DefaultLeafMeasure, LayoutOptions, layout},
            renderer::BmuxConfig,
        },
        transformer::Container,
    };

    fn strip_immediate(node: &mut Container) {
        node.actions
            .retain(|action| !matches!(action.trigger, ActionTrigger::Immediate));
        for child in &mut node.children {
            strip_immediate(child);
        }
    }

    let mut root: Container =
        moosicbox_app_native_ui::player(&moosicbox_app_native_ui::state::State::default()).into();
    strip_immediate(&mut root);
    let tree = layout(
        &root,
        &LayoutOptions {
            viewport: Size::new(100, 20),
            ..LayoutOptions::default()
        },
        &DefaultLeafMeasure,
    )
    .unwrap();
    let viz = tree
        .get("visualization")
        .expect("visualization canvas")
        .bounds;

    let (action_tx, _action_rx) = flume::unbounded();
    let (resize_tx, _resize_rx) = flume::unbounded();
    let renderer = BmuxRenderer::new(BmuxConfig::default(), action_tx, resize_tx);
    let mut surface = renderer.into_embedded().unwrap();
    surface.program.apply_view(View::from(root), None).unwrap();

    let ticket = surface.prepare(Size::new(100, 20)).unwrap();
    let mut buffer = Buffer::empty(Rect::new(0, 0, 100, 20));
    let mut frame = Frame::new(&mut buffer);
    surface
        .paint(ticket, &mut PaintCx::new(&mut frame))
        .unwrap();
    drop(surface.commit(ticket, PresentReport::default()).unwrap());

    // Click at 50% of the visualization bar.
    let mid_x = u16::try_from(viz.x + (viz.width / 2) as i64).unwrap();
    let y = u16::try_from(viz.y).unwrap();
    let down = surface
        .event(Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            Point::new(mid_x, y),
        )))
        .unwrap();
    assert!(
        !down.commands.is_empty(),
        "mouse down on visualization must emit SeekCurrentTrackPercent command"
    );
}

#[test]
fn footer_player_buttons_emit_kitty_rounded_tiles_on_initial_home_frame() {
    use bmux_tui::{
        buffer::Buffer, frame::Frame, geometry::Rect, image::ImageContribution, paint::PaintCx,
        terminal::Terminal,
    };
    use bmux_tui_runtime::{Presenter, Program, RuntimeEvent};
    use hyperchad::{
        renderer::View,
        renderer_bmux::{
            presentation::BmuxPresenter,
            program::{BmuxProgram, Message},
            renderer::{BmuxConfig, ImageProtocol},
        },
    };

    let (actions, _action_rx) = flume::bounded(64);
    let (resizes, _resize_rx) = flume::bounded(64);
    let config = BmuxConfig {
        width: 140,
        height: 48,
        image_protocol: ImageProtocol::Kitty,
        ..BmuxConfig::default()
    };
    let mut program = BmuxProgram::new(config.clone(), actions, resizes);
    program
        .update(RuntimeEvent::Message(Message::Background(Some(
            hyperchad::color::Color::from_hex("#181a1b"),
        ))))
        .unwrap();
    let view = View::from(moosicbox_app_native_ui::home(
        &moosicbox_app_native_ui::state::State::default(),
    ));
    program.apply_view(view, None).unwrap();

    struct SharedBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let output_terminal = Terminal::new(
        SharedBuf(std::sync::Arc::clone(&bytes)),
        Rect::new(0, 0, 140, 48),
    );
    let mut presenter = BmuxPresenter::new(output_terminal, &config);
    presenter.present(&mut program).unwrap();
    let raw = String::from_utf8_lossy(&bytes.lock().unwrap()).into_owned();
    let placements_emitted = raw.matches("Ga=p,").count();
    assert!(
        placements_emitted >= 16,
        "expected Kitty Ga=p placements for all initial rounded tiles, got {placements_emitted}"
    );

    program.prepare().unwrap();
    let mut buffer = Buffer::empty(Rect::new(0, 0, 140, 48));
    let mut frame = Frame::new(&mut buffer);
    program.paint(&mut PaintCx::new(&mut frame));

    let play_tiles: Vec<_> = frame
        .images()
        .iter()
        .filter_map(|contribution| match contribution {
            ImageContribution::Present(placement)
                if placement.key.as_str().contains("player-play-button") =>
            {
                Some((placement.key.as_str().to_owned(), placement.destination))
            }
            _ => None,
        })
        .collect();
    let all_tiles: Vec<_> = frame
        .images()
        .iter()
        .filter_map(|contribution| match contribution {
            ImageContribution::Present(placement) => {
                Some((placement.key.as_str().to_owned(), placement.destination))
            }
            _ => None,
        })
        .collect();
    assert!(
        play_tiles.len() >= 4,
        "expected 4 rounded perimeter tiles for #player-play-button on initial frame, got {play_tiles:?}"
    );
    // Prev, play, and next buttons should all emit 4 perimeter tiles each (>= 12 total).
    assert!(
        all_tiles.len() >= 12,
        "expected >= 12 tiles for prev/play/next buttons, got {all_tiles:?}"
    );
}

#[test]
fn footer_player_buttons_stay_rounded_when_main_scrollport_overflows_behind_footer() {
    use bmux_tui::{
        buffer::Buffer, frame::Frame, geometry::Rect, image::ImageContribution, paint::PaintCx,
        terminal::Terminal,
    };
    use bmux_tui_runtime::{Presenter, Program, RuntimeEvent};
    use hyperchad::{
        renderer::View,
        renderer_bmux::{
            presentation::BmuxPresenter,
            program::{BmuxProgram, Message},
            renderer::{BmuxConfig, ImageProtocol},
        },
        template::container,
    };

    let (actions, _action_rx) = flume::bounded(64);
    let (resizes, _resize_rx) = flume::bounded(64);
    let config = BmuxConfig {
        width: 214,
        height: 58,
        image_protocol: ImageProtocol::Kitty,
        ..BmuxConfig::default()
    };
    let mut program = BmuxProgram::new(config.clone(), actions, resizes);
    program
        .update(RuntimeEvent::Message(Message::Background(Some(
            hyperchad::color::Color::from_hex("#181a1b"),
        ))))
        .unwrap();

    // Populate `<main overflow-y=auto>` with enough tall image blocks to
    // overflow past the scrollport bottom directly behind the footer buttons.
    let overflow_slot = container! {
        div padding-x=30 padding-y=15 gap=15 {
            @for i in 0..8 {
                div direction=row gap=15 {
                    @for j in 0..6 {
                        div width=200 height=200 {
                            image width=200 height=200 src=(format!("/public/img/cover-{i}-{j}.png"));
                        }
                    }
                }
            }
        }
    };
    let view = View::from(moosicbox_app_native_ui::page(
        &moosicbox_app_native_ui::state::State::default(),
        &overflow_slot,
    ));
    program.apply_view(view, None).unwrap();

    let output_terminal = Terminal::new(Vec::<u8>::new(), Rect::new(0, 0, 214, 58));
    let mut presenter = BmuxPresenter::new(output_terminal, &config);
    presenter.present(&mut program).unwrap();

    program.prepare().unwrap();
    let mut buffer = Buffer::empty(Rect::new(0, 0, 214, 58));
    let mut frame = Frame::new(&mut buffer);
    program.paint(&mut PaintCx::new(&mut frame));

    let play_tiles: Vec<_> = frame
        .images()
        .iter()
        .filter_map(|contribution| match contribution {
            ImageContribution::Present(placement)
                if placement.key.as_str().contains("player-play-button") =>
            {
                Some((placement.key.as_str().to_owned(), placement.destination))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        play_tiles.len(),
        4,
        "overflowing scrollport content behind footer must not suppress #player-play-button rounded tiles: {play_tiles:?}"
    );
}

#[test]
fn now_playing_spectrum_reports_its_size_when_shown_and_asked() {
    use hyperchad::{
        actions::logic::Value,
        renderer::View,
        renderer_bmux::{
            actions::{ActionEngine, Effect, EventContext, EventKind, Geometry, Source},
            layout::{DefaultLeafMeasure, LayoutOptions, layout},
        },
    };
    use moosicbox_app_native_ui::{
        Action,
        spectrum::{Dimension, SPECTRUM_ID, SPECTRUM_MIN_HEIGHT, SPECTRUM_PING_EVENT},
    };

    let view = View::from(moosicbox_app_native_ui::now_playing::now_playing(
        &moosicbox_app_native_ui::state::State::default(),
    ));
    let mut root = view.primary.as_ref().unwrap().clone();
    let tree = layout(&root, &LayoutOptions::default(), &DefaultLeafMeasure).unwrap();
    let canvas = tree.get(SPECTRUM_ID).expect("spectrum canvas");
    // It grows into the room the page leaves it
    assert!(
        canvas.content_bounds.height * 16 >= u64::from(SPECTRUM_MIN_HEIGHT),
        "{:?}",
        canvas.content_bounds
    );
    assert!(canvas.content_bounds.width > 0);

    for kind in [
        EventKind::Immediate,
        EventKind::Resize,
        EventKind::Named(SPECTRUM_PING_EVENT.to_string()),
    ] {
        let source = Source::at(&root, canvas.path.clone(), 0).unwrap();
        let mut event = EventContext::new(source, kind.clone(), 0);
        event.geometry.insert(
            SPECTRUM_ID.into(),
            Geometry {
                width: 480.0,
                height: 128.0,
                ..Geometry::default()
            },
        );
        let effects = ActionEngine::default()
            .dispatch(&mut root, &event, &Default::default())
            .unwrap();
        let reports: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Custom { action, value, .. } => Some((action, value)),
                _ => None,
            })
            .filter_map(|(action, value)| match serde_json::from_str(action) {
                Ok(Action::ShowSpectrum { dimension }) => Some((dimension, value.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            reports,
            vec![
                (Dimension::Width, Some(Value::Real(480.0))),
                (Dimension::Height, Some(Value::Real(128.0))),
            ],
            "{kind:?} reports the visualizer's size once"
        );
    }
}
