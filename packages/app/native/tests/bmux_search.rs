//! Search modal actions and album filter editing must survive real app updates.
#![cfg(feature = "bmux")]

use hyperchad::{
    renderer_bmux::actions::{ActionEngine, Effect, EventContext, EventKind, FormValues, Source},
    transformer::Container,
};

fn path_to(root: &Container, id: &str) -> Option<Vec<usize>> {
    if root.str_id.as_deref() == Some(id) {
        return Some(Vec::new());
    }
    root.children.iter().enumerate().find_map(|(index, child)| {
        let mut path = path_to(child, id)?;
        path.insert(0, index);
        Some(path)
    })
}

fn at_path<'a>(mut root: &'a Container, path: &[usize]) -> &'a Container {
    for index in path {
        root = &root.children[*index];
    }
    root
}

#[test]
fn terminal_album_scale_keeps_wide_and_narrow_layouts_usable() {
    use bmux_tui::geometry::Size;
    use hyperchad::{
        renderer::View,
        renderer_bmux::{
            layout::{self, DefaultLeafMeasure, LayoutOptions},
            state::ViewState,
        },
        transformer::{Element, models::SwapStrategy},
    };
    use moosicbox_app_native_ui::{ALBUM_ART_SIZE, albums, state::State};
    use moosicbox_music_models::{AlbumSort, api::ApiAlbum};

    let root: Container =
        albums::albums(&State::default(), &[], AlbumSort::NameAsc, false, None).into();
    let mut state = ViewState::from_root(root).unwrap();
    let cards: Container = albums::show_albums(
        "http://example.invalid",
        (0..12)
            .map(|id| ApiAlbum {
                album_id: id.into(),
                contains_cover: true,
                ..Default::default()
            })
            .collect::<Vec<_>>()
            .iter(),
        ALBUM_ART_SIZE,
    )
    .into();
    let mut grid = at_path(state.root(), &path_to(state.root(), "albums").unwrap()).clone();
    grid.children = cards.children;
    state
        .apply_response(View::from(grid), Some("albums"), SwapStrategy::This)
        .unwrap();
    for (columns, rows) in [(80, 24), (140, 40), (180, 50)] {
        let tree = layout::layout(
            state.root(),
            &LayoutOptions {
                viewport: Size::new(columns, rows),
                ..Default::default()
            },
            &DefaultLeafMeasure,
        )
        .unwrap();
        let grid = tree.get("albums").unwrap();
        let covers: Vec<_> = tree
            .nodes
            .iter()
            .filter(|node| {
                matches!(&at_path(state.root(), &node.path).element,
                Element::Image { source: Some(source), .. } if source.contains("/files/albums/"))
            })
            .collect();
        assert_eq!(covers.len(), 12);
        let first_y = covers[0].bounds.y;
        let first_row = covers
            .iter()
            .filter(|cover| cover.bounds.y == first_y)
            .count();
        eprintln!(
            "{columns}x{rows}: {first_row} covers per row, grid {:?}",
            grid.bounds
        );
        assert!(first_row >= 1, "narrow panes retain useful grid space");
        if columns == 180 {
            assert_eq!(first_row, 5, "typical viewport is close to desktop density");
        }
        for cover in covers {
            assert_eq!(cover.bounds.width, 25);
            assert_eq!(cover.bounds.height, 13);
            assert!(cover.bounds.x >= grid.bounds.x);
            assert!(
                cover.bounds.right() <= grid.bounds.right(),
                "artwork must not overflow horizontally"
            );
        }
        let filter = tree.get("albums-filter").unwrap();
        assert!(
            filter.bounds.y < i64::from(rows - 10),
            "filter remains above footer"
        );
    }
}

#[test]
fn search_button_opens_modal_focuses_and_selects_input() {
    let mut root: Container = moosicbox_app_native_ui::search::search(
        &moosicbox_app_native_ui::state::State::default(),
        &[],
        false,
        false,
    )
    .into();
    let source = Source::at(&root, path_to(&root, "search-button").unwrap(), 0).unwrap();
    let event = EventContext::new(source, EventKind::Click, 0);
    let mut engine = ActionEngine::default();
    let effects = engine
        .dispatch(&mut root, &event, &FormValues::new())
        .unwrap();
    use hyperchad::transformer::models::Visibility;
    for (id, visibility) in [
        ("search", Visibility::Visible),
        ("search-button", Visibility::Hidden),
    ] {
        assert_eq!(
            at_path(&root, &path_to(&root, id).unwrap()).visibility,
            Some(visibility),
        );
    }
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Focus { source, focused: true } if source.key == "search-input"
    )));
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Select { source } if source.key == "search-input"
    )));
}

#[test]
fn album_filter_retains_text_focus_and_editing_across_grid_updates() {
    use bmux_tui::event::Event;
    use hyperchad::{
        renderer::View,
        renderer_bmux::{
            controls::{ControlValue, Controls},
            layout::{self, LayoutOptions},
            state::ViewState,
        },
        transformer::{Element, Input, models::SwapStrategy},
    };

    let root: Container = moosicbox_app_native_ui::albums::albums_page_content(
        &[],
        moosicbox_music_models::AlbumSort::NameAsc,
        false,
        None,
    )
    .into();
    fn filter_path(node: &Container) -> Option<Vec<usize>> {
        if matches!(&node.element, Element::Input { input: Input::Text { placeholder, .. }, .. } if placeholder.as_deref() == Some("Filter..."))
        {
            return Some(Vec::new());
        }
        node.children.iter().enumerate().find_map(|(index, child)| {
            let mut path = filter_path(child)?;
            path.insert(0, index);
            Some(path)
        })
    }
    let filter_path = filter_path(&root).expect("album filter");
    let filter_key = layout::node_key(at_path(&root, &filter_path), &filter_path);
    let mut state = ViewState::from_root(root).unwrap();
    let mut controls = Controls::new();
    controls.reconcile(state.root());
    controls.focus(Some(filter_key.as_str()));

    for text in ["a", "b", "c"] {
        let tree = layout::layout(
            state.root(),
            &LayoutOptions::default(),
            &controls.measurer(state.root()),
        )
        .unwrap();
        controls.prepare(&tree);
        controls.event(&Event::Paste(text.into()));
        let edited = controls.value(&filter_key);

        // The real filter action replaces #albums, not the toolbar. Use the
        // actual loading fragment, then simulate the resulting grid response.
        let loading: Container = moosicbox_app_native_ui::albums::load_albums(
            96,
            moosicbox_music_models::AlbumSort::NameAsc,
            &[],
            false,
            "abc",
        )
        .into();
        let loading = at_path(&loading, &path_to(&loading, "albums").unwrap()).clone();
        let grid = Container {
            str_id: Some("albums".into()),
            ..Container::default()
        };
        for response in [loading, grid] {
            let report = state
                .apply_response(View::from(response), Some("albums"), SwapStrategy::This)
                .unwrap();
            controls.reconcile_report(state.root(), &report);
            assert_eq!(controls.value(&filter_key), edited);
            assert_eq!(controls.focused(), Some(filter_key.as_str()));
        }
    }
    assert_eq!(
        controls.value(&filter_key),
        Some(ControlValue::Text("abc".into()))
    );

    // A real external value change must still replace the local edit.
    let mut replacement = at_path(state.root(), &filter_path).clone();
    let Element::Input {
        input: Input::Text { value, .. },
        ..
    } = &mut replacement.element
    else {
        panic!("filter must be a text input");
    };
    *value = Some("server".into());
    let report = state
        .apply_response(
            View::from(replacement),
            Some(filter_key.as_str()),
            SwapStrategy::This,
        )
        .unwrap();
    controls.reconcile_report(state.root(), &report);
    assert_eq!(
        controls.value(&filter_key),
        Some(ControlValue::Text("server".into()))
    );
}

#[test]
fn album_filter_change_sends_search_query_param() {
    use hyperchad::renderer_bmux::actions::ControlValue;

    let mut root: Container = moosicbox_app_native_ui::albums::albums_page_content(
        &[],
        moosicbox_music_models::AlbumSort::NameAsc,
        false,
        None,
    )
    .into();
    let path = path_to(&root, "albums-filter").expect("albums-filter");
    let source = Source::at(&root, path, 0).unwrap();
    let event = EventContext::new(source.clone(), EventKind::Change, 0);
    let mut values = FormValues::new();
    values.insert(source.key, ControlValue::Text("miles davis".into()));

    let mut engine = ActionEngine::default();
    let effects = engine.dispatch(&mut root, &event, &values).unwrap();
    let request = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Request(request) => Some(request),
            _ => None,
        })
        .expect("album filter change must emit a route request");

    assert_eq!(request.method, "GET");
    assert!(
        request.url.starts_with("/albums-list-start?"),
        "unexpected url: {}",
        request.url
    );
    assert!(
        request.url.contains("&search=miles+davis")
            || request.url.contains("&search=miles%20davis"),
        "expected search query param in url, got: {}",
        request.url
    );
}

#[test]
fn search_input_change_sends_query_form_body() {
    use hyperchad::renderer_bmux::actions::{ControlValue, RequestBody};

    let mut root: Container = moosicbox_app_native_ui::search::search(
        &moosicbox_app_native_ui::state::State::default(),
        &[],
        true,
        false,
    )
    .into();
    let path = path_to(&root, "search-input").expect("search-input");
    let source = Source::at(&root, path, 0).unwrap();
    let event = EventContext::new(source.clone(), EventKind::Change, 0);
    let mut values = FormValues::new();
    values.insert(source.key, ControlValue::Text("miles davis".into()));

    let mut engine = ActionEngine::default();
    let effects = engine.dispatch(&mut root, &event, &values).unwrap();
    let request = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Request(request) => Some(request),
            _ => None,
        })
        .expect("search input change must emit a route request");

    assert_eq!(request.method, "POST");
    assert_eq!(request.url, "/search");
    assert!(
        matches!(
            &request.body,
            RequestBody::UrlEncoded(body) if body == "query=miles+davis" || body == "query=miles%20davis"
        ),
        "expected url-encoded query body, got: {:?}",
        request.body
    );
}

#[test]
fn search_modal_open_type_and_click_search_emits_query() {
    use bmux_tui::{
        buffer::Buffer,
        event::{Event, MouseButton, MouseEvent, MouseEventKind},
        frame::Frame,
        geometry::{Point, Rect, Size},
        paint::PaintCx,
    };
    use bmux_tui_runtime::PresentReport;
    use hyperchad::{
        renderer::View,
        renderer_bmux::{
            controls::Controls,
            layout::{self, LayoutOptions},
            presentation::EmbeddedSurface,
            renderer::{BmuxConfig, BmuxRenderer},
        },
        transformer::Element,
    };
    use moosicbox_app_models::Connection;
    use moosicbox_app_native_ui::state::State;

    fn commit(surface: &mut EmbeddedSurface) -> Buffer {
        let ticket = surface.prepare(Size::new(140, 40)).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 140, 40));
        let mut frame = Frame::new(&mut buffer);
        surface
            .paint(ticket, &mut PaintCx::new(&mut frame))
            .unwrap();
        drop(surface.commit(ticket, PresentReport::default()).unwrap());
        buffer
    }

    let state = State {
        connection: Some(Connection {
            name: "Local".into(),
            api_url: "http://127.0.0.1:8006".into(),
            profile: None,
            token: None,
        }),
        ..State::default()
    };
    let root: Container = moosicbox_app_native_ui::search::search(
        &state,
        &[moosicbox_music_models::ApiSource::library()],
        false,
        false,
    )
    .into();
    let mut controls = Controls::new();
    controls.reconcile(&root);
    let tree = layout::layout(
        &root,
        &LayoutOptions {
            viewport: Size::new(140, 40),
            ..LayoutOptions::default()
        },
        &controls.measurer(&root),
    )
    .unwrap();
    let button = tree.get("search-button").expect("search-button").bounds;

    let (action_tx, _) = flume::unbounded();
    let (resize_tx, _) = flume::unbounded();
    let renderer = BmuxRenderer::new(BmuxConfig::default(), action_tx, resize_tx);
    let mut surface = renderer.into_embedded().unwrap();
    surface.program.apply_view(View::from(root), None).unwrap();
    commit(&mut surface);

    // 1. Click #search-button
    let cx = u16::try_from(button.x + (button.width / 2) as i64).unwrap();
    let cy = u16::try_from(button.y + (button.height / 2) as i64).unwrap();
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        surface
            .event(Event::Mouse(MouseEvent::new(kind, Point::new(cx, cy))))
            .unwrap();
    }
    commit(&mut surface);

    // 2. Paste "hi" into the focused #search-input
    let update = surface.event(Event::Paste("hi".into())).unwrap();
    eprintln!(
        "after paste: focused={:?} value={:?} commands={}",
        surface.program.controls.focused(),
        surface.program.controls.value("search-input"),
        update.commands.len()
    );
    assert_eq!(surface.program.controls.focused(), Some("search-input"));
    assert_eq!(
        surface.program.controls.value("search-input"),
        Some(hyperchad::renderer_bmux::controls::ControlValue::Text(
            "hi".into()
        ))
    );
    assert!(
        !update.commands.is_empty(),
        "typing in #search-input must dispatch a POST /search command"
    );

    // 3. Apply pushed search results fragment (same as search_api_source)
    let results = moosicbox_app_native_ui::search::results_content(
        "http://127.0.0.1:8006",
        &moosicbox_music_models::ApiSource::library(),
        &[
            moosicbox_music_api_models::search::api::ApiGlobalSearchResult::Album(
                moosicbox_music_api_models::search::api::ApiGlobalAlbumSearchResult {
                    artist_id: 1.into(),
                    artist: "Miles Davis".into(),
                    album_id: 2.into(),
                    title: "Kind of Blue".into(),
                    contains_cover: false,
                    blur: false,
                    date_released: None,
                    date_added: None,
                    versions: vec![],
                    api_source: moosicbox_music_models::ApiSource::library(),
                },
            ),
        ],
        &moosicbox_app_native_ui::downloads::VideoDownloads::default(),
    );
    surface
        .program
        .apply_view(View::builder().with_fragments(results).build(), None)
        .unwrap();
    let buffer = commit(&mut surface);
    let mut screen = String::new();
    for y in 0..40_u16 {
        for x in 0..140_u16 {
            if let Some(cell) = buffer.get(Point::new(x, y)) {
                screen.push_str(&cell.symbol);
            }
        }
        screen.push('\n');
    }
    assert!(
        screen.contains("Kind of Blue"),
        "expected search result on screen, got:\n{screen}"
    );
    let open_tree = layout::layout(
        surface.program.state.root(),
        &LayoutOptions {
            viewport: Size::new(140, 40),
            ..LayoutOptions::default()
        },
        &surface
            .program
            .controls
            .measurer(surface.program.state.root()),
    )
    .unwrap();
    let close_bounds = open_tree
        .get("close-search-button")
        .expect("close-search-button")
        .bounds;
    assert!(
        close_bounds.height <= 6,
        "close-search-button must stay compact, got: {close_bounds:?}"
    );
    let _ = Element::Div;
}

#[test]
fn translucent_search_backdrop_dims_underlying_page_instead_of_blacking_out() {
    use bmux_tui::{
        buffer::Buffer,
        frame::Frame,
        geometry::{Point, Rect, Size},
        paint::PaintCx,
        style::{Color as TuiColor, Modifier},
    };
    use bmux_tui_runtime::PresentReport;
    use hyperchad::{
        renderer::View,
        renderer_bmux::renderer::{BmuxConfig, BmuxRenderer},
        transformer::{Element, models::Position},
    };

    let root = Container {
        background: Some(hyperchad::color::Color::from_hex("#181a1b")),
        children: vec![
            Container {
                children: vec![Container {
                    element: Element::Text {
                        value: "Underlying page text".into(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            },
            Container {
                str_id: Some("backdrop".into()),
                position: Some(Position::Fixed),
                top: Some(0.into()),
                left: Some(0.into()),
                right: Some(0.into()),
                bottom: Some(0.into()),
                background: Some(hyperchad::color::Color::from_hex("#00000088")),
                children: vec![Container {
                    // Unstyled child must not wipe out the dimmed backdrop
                    width: Some(hyperchad::transformer::Number::IntegerPercent(100)),
                    height: Some(hyperchad::transformer::Number::IntegerPercent(100)),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let (action_tx, _) = flume::unbounded();
    let (resize_tx, _) = flume::unbounded();
    let renderer = BmuxRenderer::new(BmuxConfig::default(), action_tx, resize_tx);
    let mut surface = renderer.into_embedded().unwrap();
    surface.program.apply_view(View::from(root), None).unwrap();
    let ticket = surface.prepare(Size::new(60, 10)).unwrap();
    let mut buffer = Buffer::empty(Rect::new(0, 0, 60, 10));
    let mut frame = Frame::new(&mut buffer);
    surface
        .paint(ticket, &mut PaintCx::new(&mut frame))
        .unwrap();
    drop(surface.commit(ticket, PresentReport::default()).unwrap());

    let cell = buffer.get(Point::new(0, 0)).unwrap();
    assert_eq!(cell.symbol, "U", "underlying text symbol must be preserved");
    assert!(
        cell.style.modifiers.contains(Modifier::DIM),
        "underlying cell must be dimmed by translucent backdrop: {:?}",
        cell.style
    );
    assert_ne!(
        cell.style.bg,
        Some(TuiColor::Rgb(0, 0, 0)),
        "translucent #00000088 over #181a1b must blend instead of painting pitch black"
    );
}

#[test]
fn artist_filter_retains_text_focus_and_editing_across_grid_updates() {
    use bmux_tui::event::Event;
    use hyperchad::{
        renderer::View,
        renderer_bmux::{
            controls::{ControlValue, Controls},
            layout::{self, LayoutOptions},
            state::ViewState,
        },
        transformer::models::SwapStrategy,
    };
    use moosicbox_app_models::Connection;
    use moosicbox_app_native_ui::{artists, state::State};

    let state = State {
        connection: Some(Connection {
            name: "Local".into(),
            api_url: "http://127.0.0.1:8006".into(),
            profile: None,
            token: None,
        }),
        ..State::default()
    };
    let root: Container = artists::artists_page_content(&state, &[], false, None, None).into();
    let mut view_state = ViewState::from_root(root).unwrap();
    let mut controls = Controls::new();
    controls.reconcile(view_state.root());
    controls.focus(Some("artists-filter"));

    for text in ["m", "i", "l"] {
        let tree = layout::layout(
            view_state.root(),
            &LayoutOptions::default(),
            &controls.measurer(view_state.root()),
        )
        .unwrap();
        controls.prepare(&tree);
        controls.event(&Event::Paste(text.into()));
        let edited = controls.value("artists-filter");

        // Same response shape returned by artists_list_route: primary fragment
        // targeting #artists plus #artists-count fragment.
        let view = View::builder()
            .with_primary_fragment(artists::artists_grid("http://127.0.0.1:8006", &[], None))
            .with_fragments(artists::artists_count(0))
            .build();
        let report = view_state
            .apply_response(view, Some(artists::ARTISTS_ID), SwapStrategy::Children)
            .unwrap();
        controls.reconcile_report(view_state.root(), &report);
        assert_eq!(controls.value("artists-filter"), edited);
        assert_eq!(controls.focused(), Some("artists-filter"));
    }
    assert_eq!(
        controls.value("artists-filter"),
        Some(ControlValue::Text("mil".into()))
    );
}
