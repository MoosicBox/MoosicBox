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
