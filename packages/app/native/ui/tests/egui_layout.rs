//! Headless egui layout snapshots of the real app views.
//!
//! Each view is built by this crate's own templates from fixture data (a small
//! library captured from a seeded `moosicbox_server`, no server at test time),
//! then laid out and painted by the production egui frame through the renderer's
//! `feedback` seam. The semantic tree with rounded rectangles is compared against
//! `tests/snapshots/egui_layout/<view>.txt`.
//!
//! Set `EGUI_LAYOUT_BLESS=1` to write the snapshots instead of comparing. The
//! snapshots record the default UI, whose `youtube` feature adds a (hidden)
//! reconnect banner to every page, so they're only compared with it.
//!
//! The fixture library was captured with FLAC tracks, so it only parses with
//! the `flac` feature.
#![cfg(feature = "flac")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "youtube")]
use std::{fmt::Write as _, path::PathBuf};

use hyperchad::transformer::{
    Container,
    layout::{
        Calc, LayoutError, LayoutErrorKind,
        calc::{Calculator, CalculatorDefaults},
    },
    models::Visibility,
};
use hyperchad_renderer_egui::{
    eframe::egui, feedback::FeedbackApp, font_metrics::EguiFontMetrics, interaction::Node,
    layout::EguiCalc,
};
use moosicbox_app_models::{Connection, ConnectionStatus};
use moosicbox_app_native_ui::{
    albums, artists, downloads,
    downloads::DownloadTab,
    playlists::LikedItems,
    settings,
    state::{PlaybackState, State},
};
use moosicbox_downloader::{
    DownloadApiSource,
    api::models::{ApiDownloadItem, ApiDownloadTask, ApiDownloadTaskState},
};
use moosicbox_menu_models::api::ApiAlbumVersion;
use moosicbox_music_api_models::AudioQualityTier;
use moosicbox_music_models::{
    AlbumSort, ApiSource,
    api::{ApiAlbum, ApiArtist},
    id::Id,
};
use moosicbox_paging::Page;
use moosicbox_session_models::RepeatMode;
use serde::Deserialize;

/// The native app's default window size.
const WIDTH: f32 = 1000.0;
const HEIGHT: f32 = 600.0;
const MAX_FRAMES: u32 = 40;

/// The app's egui calculator settings (`hyperchad_app`'s `EguiCalculator`),
/// scrollbar gutters included.
#[derive(Clone, Default)]
struct AppCalc(Option<std::sync::Arc<Calculator<EguiFontMetrics>>>);

impl EguiCalc for AppCalc {
    fn with_context(self, context: egui::Context) -> Self {
        const DELTA: f32 = 14.0 / 16.0;
        Self(Some(std::sync::Arc::new(
            Calculator::new(
                EguiFontMetrics::new(context),
                CalculatorDefaults {
                    font_size: 16.0 * DELTA,
                    font_margin_top: 0.0,
                    font_margin_bottom: 0.0,
                    h1_font_size: 32.0 * DELTA,
                    h1_font_margin_top: 21.44 * DELTA,
                    h1_font_margin_bottom: 21.44 * DELTA,
                    h2_font_size: 24.0 * DELTA,
                    h2_font_margin_top: 19.92 * DELTA,
                    h2_font_margin_bottom: 19.92 * DELTA,
                    h3_font_size: 18.72 * DELTA,
                    h3_font_margin_top: 18.72 * DELTA,
                    h3_font_margin_bottom: 18.72 * DELTA,
                    h4_font_size: 16.0 * DELTA,
                    h4_font_margin_top: 21.28 * DELTA,
                    h4_font_margin_bottom: 21.28 * DELTA,
                    h5_font_size: 13.28 * DELTA,
                    h5_font_margin_top: 22.1776 * DELTA,
                    h5_font_margin_bottom: 22.1776 * DELTA,
                    h6_font_size: 10.72 * DELTA,
                    h6_font_margin_top: 24.9776 * DELTA,
                    h6_font_margin_bottom: 24.9776 * DELTA,
                    plain_headings: false,
                    plain_lists: false,
                },
            )
            .with_scrollbar_size(hyperchad_renderer_egui::scrollbar::SCROLLBAR_GUTTER_WIDTH),
        )))
    }
}

impl Calc for AppCalc {
    fn calc(&self, container: &mut Container) -> bool {
        self.try_calc(container).unwrap_or(false)
    }

    fn try_calc(&self, container: &mut Container) -> Result<bool, LayoutError> {
        self.0.as_ref().map_or_else(
            || {
                Err(LayoutError {
                    path: Vec::new(),
                    kind: LayoutErrorKind::CheckedLayoutUnsupported,
                })
            },
            |calculator| calculator.try_calc(container),
        )
    }
}

#[derive(Deserialize)]
struct Library {
    albums: Vec<ApiAlbum>,
    album: ApiAlbum,
    versions: Vec<ApiAlbumVersion>,
    artists: Vec<ApiArtist>,
    artist: ApiArtist,
}

fn library() -> Library {
    // As the app does at startup; sources must be registered before parsing.
    let _ = ApiSource::register_library();
    serde_json::from_str(include_str!("fixtures/library.json")).expect("fixture library")
}

fn connection() -> Connection {
    Connection {
        name: "Seeded fixture".to_owned(),
        // Never contacted: image loads fail fast and are not part of the layout.
        api_url: "http://127.0.0.1:9".to_owned(),
        profile: None,
        token: None,
    }
}

fn state(playing: bool) -> State {
    let library = library();
    let mut state = State {
        connection: Some(connection()),
        connection_status: ConnectionStatus::Ready,
        ..State::default()
    };
    state.player.playback = playing.then(|| PlaybackState {
        session_id: 1,
        playing: false,
        position: 1,
        seek: 1.25,
        volume: 0.8,
        items: library.versions[0]
            .tracks
            .iter()
            .cloned()
            .map(Into::into)
            .collect(),
        repeat: RepeatMode::default(),
        shuffle: false,
        buffering: false,
    });
    state
}

/// Roots a view the way the renderer receives it.
fn root(containers: Vec<Container>) -> Container {
    containers.into()
}

/// What an `hx-swap="children"` response would put in `id`.
fn fill(root: &mut Container, id: &str, children: Vec<Container>) {
    assert!(
        root.replace_str_id_children_with_elements(children, id)
            .is_some(),
        "missing #{id}"
    );
}

fn show(root: &mut Container, id: &str) {
    set_visibility(root, id, Visibility::Visible);
}

fn set_visibility(root: &mut Container, id: &str, visibility: Visibility) {
    root.find_element_by_str_id_mut(id)
        .unwrap_or_else(|| panic!("missing #{id}"))
        .visibility = Some(visibility);
}

/// The albums page with its grid loaded with `albums`.
fn albums_grid(connected: &State, albums: &[ApiAlbum]) -> Container {
    let sort = AlbumSort::NameAsc;
    let mut grid = root(albums::albums(connected, &[], sort, false, None));
    fill(
        &mut grid,
        "albums",
        albums::albums_list_page(
            connected,
            &Page::WithTotal {
                items: albums.to_vec(),
                offset: 0,
                limit: 100,
                total: 4,
            },
            &[],
            sort,
            None,
            moosicbox_app_native_ui::ALBUM_ART_SIZE,
            "",
        ),
    );
    grid
}

fn views() -> Vec<(&'static str, Container)> {
    let library = library();
    let connected = state(false);

    let home = root(moosicbox_app_native_ui::home(&connected));

    let albums_grid = albums_grid(&connected, &library.albums);

    let album = root(moosicbox_app_native_ui::page(
        &connected,
        &albums::album_page_content(
            &connected,
            &library.album,
            &library.versions,
            library.versions.first(),
            &LikedItems::new(&[library.versions[0].tracks[0].clone().into()]),
        ),
    ));

    let artists_page = root(artists::artists(
        &connected,
        &library.artists,
        false,
        None,
        None,
    ));
    let artist = root(moosicbox_app_native_ui::page(
        &connected,
        &artists::artist_page_content(&connected, &library.artist),
    ));

    // What opening search does: the modal shows and its button hides.
    let mut search_open = root(moosicbox_app_native_ui::home(&connected));
    show(&mut search_open, "search");
    set_visibility(&mut search_open, "search-button", Visibility::Hidden);

    let selected = connection();
    let settings_page = root(settings::settings(
        &connected,
        &selected.name,
        &moosicbox_app_native_ui::settings::Connections::new(
            std::slice::from_ref(&selected),
            Some(&moosicbox_app_models::ServerSelection::Named(
                selected.name.clone(),
            )),
        )
        .with_active(Some(&selected), &ConnectionStatus::Ready),
        &[],
        "1.2.3",
    ));

    let mut queue = root(moosicbox_app_native_ui::home(&state(true)));
    show(&mut queue, "play-queue");

    let now_playing = root(moosicbox_app_native_ui::now_playing::now_playing(&state(
        true,
    )));

    let track = &library.versions[0].tracks[0];
    let task = ApiDownloadTask {
        id: 1,
        state: ApiDownloadTaskState::Started,
        item: ApiDownloadItem::Track {
            source: DownloadApiSource::Api(ApiSource::library()),
            track_id: Id::Number(1),
            quality: AudioQualityTier::Lossless,
            artist_id: Id::Number(1),
            artist: track.artist.clone(),
            album_id: Id::Number(1),
            album: track.album.clone(),
            title: track.title.clone(),
            contains_cover: true,
        },
        // A server's path, with no spaces to wrap at and longer than the
        // card is wide: it's cut short at the card's edge, not past it
        file_path: "/home/listener/.local/moosicbox/downloads/Aurora_Fixture/Sine_Waves_Vol._1/01_-_Opening_Tone.flac".to_owned(),
        progress: 42.0,
        bytes: 55_000,
        total_bytes: Some(131_426),
        error: None,
        outcome: None,
        speed: Some(20_000),
    };
    let downloads_page = root(downloads::downloads(
        &connected,
        &Page::WithTotal {
            items: vec![task],
            offset: 0,
            limit: 30,
            total: 1,
        },
        DownloadTab::Current,
    ));

    vec![
        ("home", home),
        ("albums", albums_grid),
        ("album", album),
        ("artists", artists_page),
        ("artist", artist),
        ("search-open", search_open),
        ("settings", settings_page),
        ("play-queue", queue),
        ("now-playing", now_playing),
        ("downloads", downloads_page),
    ]
}

/// Lay out and paint `view` until its geometry stops changing.
fn render(view: Container) -> (Vec<(String, Node)>, Vec<String>) {
    let mut app = FeedbackApp::new(view, AppCalc::default());
    let ctx = egui::Context::default();
    let mut previous = None;
    let mut stable = 0;
    for frame in 0..MAX_FRAMES {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(WIDTH, HEIGHT),
            )),
            time: Some(f64::from(frame) / 60.0),
            predicted_dt: 1.0 / 60.0,
            focused: true,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.frame_ui(ui));
        output.textures_delta.clear();
        let geometry = app.geometry();
        if previous.as_ref() == Some(&geometry) && !geometry.is_empty() {
            stable += 1;
            if stable >= 2 {
                break;
            }
        } else {
            stable = 0;
        }
        previous = Some(geometry);
    }
    let nodes = app.semantic_nodes(&ctx);
    // Image loads finish asynchronously (and app images need the app's router),
    // so their diagnostics are timing dependent and say nothing about layout.
    let diagnostics = app
        .take_diagnostics()
        .into_iter()
        .filter(|message| !message.starts_with("image "))
        .collect();
    (nodes, diagnostics)
}

#[cfg(feature = "youtube")]
fn clip(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 40 {
        format!("{}…", text.chars().take(40).collect::<String>())
    } else {
        text
    }
}

/// One line per node, indented by depth; hidden subtrees collapse to one line.
#[cfg(feature = "youtube")]
#[allow(clippy::cast_possible_truncation)]
fn snapshot(nodes: &[(String, Node)], diagnostics: &[String]) -> String {
    let keys: std::collections::BTreeMap<&str, &Node> = nodes
        .iter()
        .map(|(key, node)| (key.as_str(), node))
        .collect();
    let parents: std::collections::BTreeSet<&str> = nodes
        .iter()
        .filter_map(|(_, node)| node.parent.as_deref())
        .collect();
    let mut out = format!("# {WIDTH}x{HEIGHT} logical, 1 pixel per point\n");
    for diagnostic in diagnostics {
        writeln!(out, "# diagnostic: {diagnostic}").unwrap();
    }
    for (key, node) in nodes {
        let mut depth = 0;
        let mut hidden_ancestor = false;
        let mut parent = node.parent.as_deref();
        while let Some(current) = parent {
            depth += 1;
            let Some(ancestor) = keys.get(current) else {
                break;
            };
            hidden_ancestor |= !ancestor.visible;
            parent = ancestor.parent.as_deref();
        }
        if hidden_ancestor {
            continue;
        }
        let mut line = format!("{}{}", "  ".repeat(depth), node.tag);
        if let Some(id) = &node.id {
            write!(line, "#{id}").unwrap();
        }
        if let Some(href) = &node.href {
            write!(line, " href={href}").unwrap();
        }
        match node.rect_pixels {
            Some([x, y, w, h]) if node.visible => write!(
                line,
                " [{} {} {}x{}]",
                x.round() as i64,
                y.round() as i64,
                w.round() as i64,
                h.round() as i64
            )
            .unwrap(),
            _ => line.push_str(" hidden"),
        }
        let text = clip(&node.text);
        if !parents.contains(key.as_str()) && !text.is_empty() {
            write!(line, " {text:?}").unwrap();
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(feature = "youtube")]
fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots/egui_layout")
        .join(format!("{name}.txt"))
}

#[cfg(feature = "youtube")]
fn first_difference(expected: &str, actual: &str) -> String {
    for (index, (e, a)) in expected.lines().zip(actual.lines()).enumerate() {
        if e != a {
            return format!("line {}:\n  expected: {e}\n  actual:   {a}", index + 1);
        }
    }
    format!(
        "line counts differ: expected {}, actual {}",
        expected.lines().count(),
        actual.lines().count()
    )
}

#[cfg(feature = "youtube")]
#[test]
fn real_views_match_layout_snapshots() {
    let bless = std::env::var_os("EGUI_LAYOUT_BLESS").is_some_and(|v| v == "1");
    let mut failures = Vec::new();
    for (name, view) in views() {
        let (nodes, diagnostics) = render(view);
        assert!(!nodes.is_empty(), "{name}: no semantic nodes");
        let actual = snapshot(&nodes, &diagnostics);
        let path = snapshot_path(name);
        if bless {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &actual).unwrap();
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(expected) if expected == actual => {}
            Ok(expected) => {
                let output = path.with_extension("actual.txt");
                std::fs::write(&output, &actual).unwrap();
                failures.push(format!(
                    "{name}: {} (actual written to {})",
                    first_difference(&expected, &actual),
                    output.display()
                ));
            }
            Err(_) => failures.push(format!(
                "{name}: no snapshot at {}; run with EGUI_LAYOUT_BLESS=1",
                path.display()
            )),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn layout_is_deterministic_across_fresh_contexts() {
    let (first, _) = render(views().remove(1).1);
    let (second, _) = render(views().remove(1).1);
    let strip = |nodes: Vec<(String, Node)>| {
        nodes
            .into_iter()
            .map(|(_, node)| (node.tag, node.id, node.rect_pixels))
            .collect::<Vec<_>>()
    };
    assert_eq!(strip(first), strip(second));
}

/// The views must lay out without diagnostics: a projection failure blanks the
/// whole window (as `visibility: hidden` slots like `#dialog` once did).
#[test]
fn real_views_lay_out_without_diagnostics() {
    for (name, view) in views() {
        let (nodes, diagnostics) = render(view);
        assert!(diagnostics.is_empty(), "{name}: {diagnostics:?}");
        assert!(
            nodes.iter().filter(|(_, node)| node.visible).count() > 10,
            "{name}: almost nothing visible"
        );
    }
}

/// Asserts that every card of the wrapping grid `grid` in `view` is taller
/// than `minimum` and that each line of the grid starts below the line before.
fn assert_grid_cards(view: &str, grid: &str, minimum: f32) {
    let ctx = egui::Context::default();
    // A frame loads the fonts the calculator measures with.
    let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
    output.textures_delta.clear();
    let calc = AppCalc::default().with_context(ctx);
    let (_, mut root) = views()
        .into_iter()
        .find(|(name, _)| *name == view)
        .unwrap_or_else(|| panic!("missing view {view}"));
    root.calculated_width = Some(WIDTH);
    root.calculated_height = Some(HEIGHT);
    calc.try_calc(&mut root)
        .unwrap_or_else(|error| panic!("{view}: {error}"));

    let grid = root
        .find_element_by_str_id(grid)
        .unwrap_or_else(|| panic!("{view}: missing #{grid}"));
    // The bottom of every card so far, and of every line before this one.
    let mut bottom = 0.0_f32;
    let mut above = 0.0_f32;
    let mut previous_x = f32::INFINITY;
    let mut cards = 0;
    for card in grid.relative_positioned_elements() {
        let height = card.calculated_height.expect("card height");
        let (x, y) = (
            card.calculated_x.expect("card x"),
            card.calculated_y.expect("card y"),
        );
        assert!(height > minimum, "{view}: card laid out as {card}");
        if x <= previous_x {
            // A new line.
            above = bottom;
        }
        assert!(y >= above, "{view}: card overlaps the line above: {card}");
        bottom = bottom.max(y + height);
        previous_x = x;
        cards += 1;
    }
    assert!(cards > 0, "{view}: no cards");
}

/// The albums grid's cards hold their cover, a 5px gap and at least two lines
/// of details; the artists grid's hold their picture and name.
#[test]
fn grid_cards_hold_their_cover_and_details() {
    let size = f32::from(moosicbox_app_native_ui::ALBUM_ART_SIZE);
    assert_grid_cards("albums", "albums", size + 5.0 + 28.0);
    assert_grid_cards("artists", "artists", 200.0 + 14.0);
}
