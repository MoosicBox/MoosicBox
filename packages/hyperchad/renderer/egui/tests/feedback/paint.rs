//! Headless paint assertions for fonts, text overflow, clipping, cursors,
//! stacking and scrollbars, driven through the production frame.

use eframe::egui::{self, epaint::Shape};
use hyperchad_renderer_egui::text_layout::FontRegistry;
use hyperchad_transformer::Container;

use crate::driver::Driver;

/// Parses production HTML and gives every element a unique numeric ID.
pub fn view(html: &str) -> Container {
    fn number(node: &mut Container, next: &mut usize) {
        node.id = *next;
        *next += 1;
        for child in &mut node.children {
            number(child, next);
        }
    }
    let html = html.lines().map(str::trim).collect::<String>();
    let mut root = Container::try_from(html).expect("test HTML must parse");
    number(&mut root, &mut 1);
    root
}

/// Runs frames until geometry is stable and returns the last frame's output.
pub fn render(html: &str) -> (Driver, egui::FullOutput) {
    let mut driver = Driver::new(view(html));
    for _ in 0..6 {
        driver.step(vec![]);
    }
    let output = driver.step(vec![]);
    (driver, output)
}

/// Every painted text shape, flattened, in paint order.
pub fn texts(output: &egui::FullOutput) -> Vec<egui::epaint::TextShape> {
    fn collect(shape: &Shape, result: &mut Vec<egui::epaint::TextShape>) {
        match shape {
            Shape::Text(text) => result.push(text.clone()),
            Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, result);
                }
            }
            _ => {}
        }
    }
    let mut result = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut result);
    }
    result
}

fn text<'a>(texts: &'a [egui::epaint::TextShape], value: &str) -> &'a egui::epaint::TextShape {
    texts
        .iter()
        .find(|text| text.galley.job.text == value)
        .unwrap_or_else(|| panic!("no painted text {value:?}"))
}

#[test]
fn headings_paint_bold_and_body_text_regular_with_the_measured_width() {
    let (mut driver, output) = render(
        r##"
        <div sx-dir="col" sx-width="600" sx-height="400" sx-color="#000000">
            <div sx-dir="row"><h1 id="heading">Albums</h1></div>
            <div sx-dir="row"><div id="body">Albums</div></div>
            <div sx-dir="row"><h2 id="light" sx-font-weight="300">Albums</h2></div>
        </div>
        "##,
    );
    assert!(
        driver.app.take_diagnostics().is_empty(),
        "no layout or paint failures"
    );
    let painted = texts(&output);
    let registry = FontRegistry::for_context(&driver.ctx);
    let fonts: Vec<_> = painted
        .iter()
        .filter(|text| text.galley.job.text == "Albums")
        .map(|text| text.galley.job.sections[0].format.font_id.clone())
        .collect();
    assert_eq!(fonts.len(), 3, "{painted:?}");
    assert_eq!(
        fonts[0],
        registry.resolve(None, Some(700), fonts[0].size).unwrap(),
        "h1 is bold by default"
    );
    assert_eq!(
        fonts[1],
        registry.resolve(None, Some(400), fonts[1].size).unwrap(),
        "body text is regular"
    );
    assert_eq!(
        fonts[2],
        registry.resolve(None, Some(300), fonts[2].size).unwrap(),
        "an authored heading weight wins"
    );
    // Measurement used the same bold face: the heading's calculated width is
    // the painted galley's width.
    let geometry = driver.app.geometry();
    let heading = painted
        .iter()
        .find(|text| text.galley.job.sections[0].format.font_id == fonts[0])
        .unwrap();
    assert!(
        (geometry["heading"].width() - heading.galley.size().x).abs() < 0.5,
        "{} vs {}",
        geometry["heading"].width(),
        heading.galley.size().x
    );
}

#[test]
fn unknown_family_and_weight_render_with_fallback_faces() {
    let (mut driver, output) = render(
        r##"
        <div sx-dir="col" sx-width="600" sx-height="400" sx-color="#000000">
            <div sx-font-family="Missing Sans" sx-font-weight="800">Fallback</div>
            <div sx-font-family="monospace">Mono</div>
        </div>
        "##,
    );
    assert!(driver.app.take_diagnostics().is_empty());
    let painted = texts(&output);
    let registry = FontRegistry::for_context(&driver.ctx);
    let fallback = &text(&painted, "Fallback").galley.job.sections[0]
        .format
        .font_id;
    assert_eq!(
        *fallback,
        registry.resolve(None, Some(700), fallback.size).unwrap()
    );
    let mono = &text(&painted, "Mono").galley.job.sections[0].format.font_id;
    assert_eq!(
        *mono,
        registry
            .resolve(Some(&["Hack".to_owned()]), None, mono.size)
            .unwrap()
    );
}

fn ends_with_ellipsis(text: &egui::epaint::TextShape) -> bool {
    text.galley
        .rows
        .last()
        .and_then(|row| row.glyphs.last())
        .is_some_and(|glyph| glyph.chr == '…')
}

#[test]
fn text_overflow_ellipsis_comes_from_the_block_container_like_css() {
    const LONG: &str = "A very long album title that cannot fit in the box";
    let (mut driver, output) = render(&format!(
        r##"
        <div sx-dir="col" sx-width="600" sx-height="400" sx-color="#000000">
            <div id="ellipsis" sx-max-width="200" sx-overflow-x="hidden" sx-white-space="preserve" sx-text-overflow="ellipsis">{LONG} 1</div>
            <div sx-max-width="200" sx-overflow-x="hidden" sx-white-space="preserve" sx-text-overflow="ellipsis"><a href="/a">{LONG} 2</a></div>
            <div sx-max-width="200" sx-overflow-x="hidden" sx-white-space="preserve" sx-text-overflow="ellipsis"><div>{LONG} 3</div></div>
            <div sx-max-width="200" sx-overflow-x="hidden" sx-white-space="preserve">{LONG} 4</div>
            <div sx-max-width="200" sx-white-space="preserve" sx-text-overflow="ellipsis">{LONG} 5</div>
            <div sx-max-width="200" sx-overflow-x="hidden" sx-text-overflow="ellipsis">{LONG} 6</div>
            <div sx-max-width="200" sx-overflow-x="hidden" sx-white-space="preserve" sx-text-overflow="ellipsis">Short 7</div>
        </div>
        "##
    ));
    assert!(driver.app.take_diagnostics().is_empty());
    let painted = texts(&output);
    let find = |suffix: &str| {
        painted
            .iter()
            .find(|text| text.galley.job.text.ends_with(suffix))
            .unwrap_or_else(|| panic!("no painted text ending {suffix:?}: {painted:?}"))
    };
    let block = driver.app.geometry()["ellipsis"];
    for case in [" 1", " 2"] {
        let text = find(case);
        assert!(ends_with_ellipsis(text), "case{case} is ellipsized");
        assert_eq!(text.galley.rows.len(), 1);
        assert!(
            text.pos.x + text.galley.size().x <= block.right() + 0.5,
            "case{case} ends inside the block: {} > {}",
            text.pos.x + text.galley.size().x,
            block.right()
        );
    }
    // Not inherited by a block child, and only with clipped, unwrapped lines.
    for case in [" 3", " 4", " 5", " 6", " 7"] {
        assert!(
            !ends_with_ellipsis(find(case)),
            "case{case} is not ellipsized"
        );
    }
}

/// Every painted shape, flattened, in paint order.
pub fn shapes(output: &egui::FullOutput) -> Vec<Shape> {
    fn collect(shape: &Shape, result: &mut Vec<Shape>) {
        if let Shape::Vec(shapes) = shape {
            for shape in shapes {
                collect(shape, result);
            }
        } else {
            result.push(shape.clone());
        }
    }
    let mut result = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut result);
    }
    result
}

/// A solid 16x16 PNG in a fresh temporary directory, as a `file://` source.
fn png_source(name: &str) -> String {
    let directory = std::env::temp_dir().join(format!(
        "hyperchad-egui-paint-{}-{name}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("cover.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([200, 40, 40, 255]))
        .save(&path)
        .unwrap();
    format!("file://{}", path.display())
}

/// Steps until `done` holds for a frame's shapes (image loads are threaded).
fn step_until(driver: &mut Driver, done: impl Fn(&[Shape]) -> bool) -> Vec<Shape> {
    for _ in 0..400 {
        let painted = shapes(&driver.step(vec![]));
        if done(&painted) {
            return painted;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!(
        "condition not reached; diagnostics: {:?}",
        driver.app.take_diagnostics()
    );
}

fn textured(shape: &Shape) -> bool {
    match shape {
        Shape::Rect(rect) => rect.brush.is_some(),
        Shape::Mesh(mesh) => mesh.texture_id != egui::TextureId::default(),
        _ => false,
    }
}

#[test]
fn images_lay_out_from_their_natural_aspect_ratio_and_fill_their_box() {
    let directory = std::env::temp_dir().join(format!(
        "hyperchad-egui-paint-{}-natural",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("wide.png");
    image::RgbaImage::from_pixel(32, 16, image::Rgba([40, 40, 200, 255]))
        .save(&path)
        .unwrap();
    let source = format!("file://{}", path.display());
    let mut driver = Driver::new(view(&format!(
        r##"
        <div sx-dir="col" sx-width="600" sx-height="400">
            <img id="by-width" src="{source}" sx-width="120" />
            <img id="by-height" src="{source}" sx-height="30" />
            <img id="natural" src="{source}" />
            <img id="authored" src="{source}" sx-width="50" sx-height="50" />
        </div>
        "##
    )));
    step_until(&mut driver, |shapes| {
        shapes.iter().filter(|shape| textured(shape)).count() == 4
    });
    // The natural size arrives with the decoded image and lays it out again.
    for _ in 0..4 {
        driver.step(vec![]);
    }
    let geometry = driver.app.geometry();
    assert_eq!(geometry["by-width"].size(), egui::vec2(120.0, 60.0));
    assert_eq!(geometry["by-height"].size(), egui::vec2(60.0, 30.0));
    assert_eq!(geometry["natural"].size(), egui::vec2(32.0, 16.0));
    assert_eq!(geometry["authored"].size(), egui::vec2(50.0, 50.0));
    // `object-fit` unset is fill: the texture covers the whole box, also the
    // square one, with the whole image.
    let painted = shapes(&driver.step(vec![]));
    let authored = geometry["authored"];
    assert!(
        painted.iter().any(|shape| match shape {
            Shape::Rect(rect) => rect.brush.is_some() && rect.rect == authored,
            Shape::Mesh(mesh) =>
                mesh.texture_id != egui::TextureId::default()
                    && egui::Rect::from_points(
                        &mesh
                            .vertices
                            .iter()
                            .map(|vertex| vertex.pos)
                            .collect::<Vec<_>>()
                    ) == authored,
            _ => false,
        }),
        "{painted:?}"
    );
}

#[test]
fn image_with_border_radius_paints_as_a_rounded_texture() {
    let source = png_source("own");
    let mut driver = Driver::new(view(&format!(
        r##"
        <div sx-dir="col" sx-width="600" sx-height="400">
            <img id="cover" src="{source}" sx-width="120" sx-height="120" sx-border-radius="100%" />
        </div>
        "##
    )));
    let painted = step_until(&mut driver, |shapes| shapes.iter().any(textured));
    let cover = driver.app.geometry()["cover"];
    let image = painted.iter().find(|shape| textured(shape)).unwrap();
    let Shape::Rect(rect) = image else {
        panic!("a rounded image over its own box is an anti-aliased rounded rect: {image:?}");
    };
    assert_eq!(rect.rect, cover);
    assert_eq!(rect.corner_radius, egui::CornerRadius::same(60));
}

#[test]
fn rounded_overflow_hidden_clips_descendant_images_and_backgrounds() {
    let source = png_source("descendant");
    let mut driver = Driver::new(view(&format!(
        r##"
        <div sx-dir="col" sx-width="600" sx-height="400">
            <div id="frame" sx-width="100" sx-height="100" sx-border-radius="50" sx-overflow-x="hidden" sx-overflow-y="hidden">
                <div sx-width="100" sx-height="40" sx-background="#00ff00"></div>
                <img src="{source}" sx-fit="fill" sx-width="100" sx-height="120" />
            </div>
        </div>
        "##
    )));
    let painted = step_until(&mut driver, |shapes| shapes.iter().any(textured));
    let frame = driver.app.geometry()["frame"];
    let inside = |point: egui::Pos2| point.distance(frame.center()) <= 50.0 + 0.05;
    let Some(Shape::Mesh(image)) = painted.iter().find(|shape| textured(shape)) else {
        panic!("a descendant image is clipped as a mesh");
    };
    assert!(!image.vertices.is_empty());
    assert!(
        image.vertices.iter().all(|vertex| inside(vertex.pos)),
        "image vertices outside the rounded clip"
    );
    // Texture coordinates are interpolated over the image's own 120pt box
    // (40pt below the frame top), not stretched over the clipped shape.
    for vertex in &image.vertices {
        assert!((vertex.uv.y - (vertex.pos.y - frame.top() - 40.0) / 120.0).abs() < 0.01);
        assert!((vertex.uv.x - (vertex.pos.x - frame.left()) / 100.0).abs() < 0.01);
    }
    let green = painted
        .iter()
        .find_map(|shape| match shape {
            Shape::Path(path) if path.fill == egui::Color32::from_rgb(0, 255, 0) => Some(path),
            _ => None,
        })
        .expect("clipped child background");
    assert!(green.points.iter().all(|point| inside(*point)));
    assert!(green.points.len() > 4, "the background follows the curve");
}

#[test]
fn rounded_clips_and_ellipses_follow_their_boxes_when_a_wheel_scrolls_them() {
    const LONG: &str = "A very long album title that cannot fit in the box";
    let mut driver = Driver::new(view(&format!(
        r##"
        <div sx-dir="col" sx-width="600" sx-height="400" sx-color="#000000">
            <div id="pane" sx-dir="col" sx-width="300" sx-height="200" sx-overflow-y="auto">
                <div sx-height="80"></div>
                <div id="frame" sx-width="100" sx-height="100" sx-border-radius="50" sx-overflow-x="hidden" sx-overflow-y="hidden">
                    <div sx-width="100" sx-height="100" sx-background="#00ff00"></div>
                </div>
                <div id="ellipsis" sx-max-width="200" sx-overflow-x="hidden" sx-white-space="preserve" sx-text-overflow="ellipsis">{LONG}</div>
                <div sx-height="300"></div>
            </div>
        </div>
        "##
    )));
    for _ in 0..4 {
        driver.step(vec![]);
    }
    let before = driver.app.geometry()["frame"];
    let pane = driver.app.geometry()["pane"];
    driver.step(vec![egui::Event::PointerMoved(pane.center())]);
    driver.step(vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -60.0),
        modifiers: egui::Modifiers::NONE,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
    }]);
    let output = driver.step(vec![]);
    let geometry = driver.app.geometry();
    let frame = geometry["frame"];
    assert!(
        frame.top() < before.top() - 30.0,
        "the wheel scrolled the frame"
    );
    let inside = |point: egui::Pos2| point.distance(frame.center()) <= 50.0 + 0.05;
    let painted = shapes(&output);
    let green = painted
        .iter()
        .find_map(|shape| match shape {
            Shape::Path(path) if path.fill == egui::Color32::from_rgb(0, 255, 0) => Some(path),
            _ => None,
        })
        .expect("clipped child background");
    assert!(
        green.points.iter().all(|point| inside(*point)),
        "the clip moved with its box"
    );
    let block = geometry["ellipsis"];
    let text = texts(&output)
        .into_iter()
        .find(|text| text.galley.job.text == LONG)
        .expect("the ellipsized title");
    assert!(ends_with_ellipsis(&text));
    assert!(
        text.pos.y >= block.top() - 0.5,
        "the title moved with its box"
    );
    assert!(text.pos.x + text.galley.size().x <= block.right() + 0.5);
    assert!(driver.app.take_diagnostics().is_empty());
}

/// The cursor egui is asked to show with the pointer at `point`.
fn cursor_at(driver: &mut Driver, point: egui::Pos2) -> egui::CursorIcon {
    driver.step(vec![egui::Event::PointerMoved(point)]);
    driver.step(vec![]).platform_output.cursor_icon
}

#[test]
fn authored_cursor_is_inherited_and_the_topmost_node_wins() {
    let mut driver = Driver::new(view(
        r##"
        <div sx-dir="col" sx-width="600" sx-height="400" sx-color="#000000">
            <div id="grab" sx-cursor="grab" sx-height="40"><span id="grab-child">Drag me</span></div>
            <div id="resize" sx-cursor="col-resize" sx-height="40">
                <div id="auto" sx-cursor="auto" sx-height="20">Auto</div>
            </div>
            <button id="button" sx-width="120" sx-height="30">Play</button>
            <button id="busy" sx-cursor="not-allowed" sx-width="120" sx-height="30">Busy</button>
            <a id="link" href="/albums" sx-height="20">Albums</a>
            <canvas id="canvas" sx-cursor="crosshair" sx-width="100" sx-height="40"></canvas>
            <div id="plain" sx-height="20">Plain</div>
        </div>
        "##,
    ));
    for _ in 0..4 {
        driver.step(vec![]);
    }
    let geometry = driver.app.geometry();
    for (id, expected) in [
        ("grab", egui::CursorIcon::Grab),
        ("grab-child", egui::CursorIcon::Grab),
        ("auto", egui::CursorIcon::Default),
        ("button", egui::CursorIcon::PointingHand),
        ("busy", egui::CursorIcon::NotAllowed),
        ("link", egui::CursorIcon::PointingHand),
        ("canvas", egui::CursorIcon::Crosshair),
        ("plain", egui::CursorIcon::Default),
    ] {
        let rect = geometry
            .get(id)
            .unwrap_or_else(|| panic!("missing {id}: {geometry:?}"));
        assert_eq!(cursor_at(&mut driver, rect.center()), expected, "{id}");
    }
    let resize = geometry["resize"];
    assert_eq!(
        cursor_at(
            &mut driver,
            egui::pos2(resize.center().x, resize.bottom() - 5.0)
        ),
        egui::CursorIcon::ResizeColumn
    );
}

/// A 200pt scroll pane holding ten 50pt rows (300pt of scroll range).
fn scroll_pane() -> Driver {
    let rows: String = (0..10)
        .map(|row| format!(r#"<div id="row-{row}" sx-height="50">Row {row}</div>"#))
        .collect();
    let mut driver = Driver::new(view(&format!(
        r##"
        <div sx-dir="col" sx-width="600" sx-height="400" sx-color="#000000">
            <div id="pane" sx-width="300" sx-height="200" sx-overflow-y="auto">{rows}</div>
        </div>
        "##
    )));
    for _ in 0..4 {
        driver.step(vec![]);
    }
    driver
}

/// The pane's scroll offset, from the position of a row that stays visible.
fn scrolled(driver: &mut Driver) -> f32 {
    for _ in 0..3 {
        driver.step(vec![]);
    }
    let geometry = driver.app.geometry();
    let pane = geometry["pane"];
    (0..10)
        .find_map(|row| {
            let rect = geometry.get(&format!("row-{row}"))?;
            #[allow(clippy::cast_precision_loss)]
            let offset = 50.0 * row as f32 - (rect.bottom() - 50.0 - pane.top());
            (rect.height() >= 49.9).then_some(offset)
        })
        .expect("a fully visible row")
}

fn thumb(output: &egui::FullOutput) -> egui::Rect {
    shapes(output)
        .iter()
        .find_map(|shape| match shape {
            Shape::Rect(rect)
                if rect.fill == egui::Color32::from_rgba_unmultiplied(160, 160, 160, 150)
                    || rect.fill == egui::Color32::from_rgba_unmultiplied(160, 160, 160, 220) =>
            {
                Some(rect.rect)
            }
            _ => None,
        })
        .expect("a painted scrollbar thumb")
}

#[test]
fn scroll_containers_paint_a_scrollbar_thumb() {
    let mut driver = scroll_pane();
    let output = driver.step(vec![]);
    let pane = driver.app.geometry()["pane"];
    let thumb = thumb(&output);
    assert!(
        (thumb.right() - (pane.right() - 1.0)).abs() < 0.01,
        "{thumb:?} {pane:?}"
    );
    assert!((thumb.top() - (pane.top() + 1.0)).abs() < 0.01);
    // 200 visible of 500: the thumb is 40% of the track.
    assert!((thumb.height() + 2.0 - 80.0).abs() < 0.01, "{thumb:?}");
    assert!(
        (thumb.width() + 2.0 - hyperchad_renderer_egui::scrollbar::SCROLLBAR_GUTTER_WIDTH).abs()
            < 0.01
    );
}

#[test]
fn dragging_the_thumb_and_clicking_the_track_scroll_the_pane() {
    let mut driver = scroll_pane();
    let start = thumb(&driver.step(vec![])).center();
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    driver.step(vec![egui::Event::PointerMoved(start)]);
    driver.step(vec![press(start, true)]);
    let end = start + egui::vec2(0.0, 30.0);
    for step in 1..=6 {
        #[allow(clippy::cast_precision_loss)]
        let point = start + egui::vec2(0.0, 5.0 * step as f32);
        driver.step(vec![egui::Event::PointerMoved(point)]);
    }
    driver.step(vec![press(end, false)]);
    // 30pt of thumb travel over a 120pt track travel is a quarter of 300pt.
    let after_drag = scrolled(&mut driver);
    assert!((after_drag - 75.0).abs() < 0.5, "{after_drag}");

    // A click on the track below the thumb pages down (87.5% of 200pt).
    let pane = driver.app.geometry()["pane"];
    let below = egui::pos2(pane.right() - 3.0, pane.bottom() - 5.0);
    driver.step(vec![egui::Event::PointerMoved(below)]);
    driver.step(vec![press(below, true)]);
    driver.step(vec![press(below, false)]);
    assert!((scrolled(&mut driver) - 250.0).abs() < 0.5);
}

#[test]
fn navigation_keys_scroll_the_hovered_pane() {
    let mut driver = scroll_pane();
    let pane = driver.app.geometry()["pane"];
    driver.step(vec![egui::Event::PointerMoved(pane.center())]);
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    for (pressed, expected) in [
        (egui::Key::PageDown, 175.0),
        (egui::Key::ArrowUp, 135.0),
        (egui::Key::End, 300.0),
        (egui::Key::Home, 0.0),
        (egui::Key::ArrowDown, 40.0),
    ] {
        driver.step(vec![key(pressed)]);
        assert!(
            (scrolled(&mut driver) - expected).abs() < 0.5,
            "{pressed:?}: {}",
            scrolled(&mut driver)
        );
    }
}
