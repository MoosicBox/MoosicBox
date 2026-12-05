//! Images naming a placeholder show it until their own pixels load, and in
//! their place when those fail to.

use super::*;

const PLACEHOLDER: &str = "/album.svg";

/// No queued loads.
const NOTHING: [(String, String); 0] = [];

fn program() -> BmuxProgram {
    let (actions, _) = flume::bounded(8);
    let (resize, _) = flume::bounded(8);
    let mut program = BmuxProgram::new(BmuxConfig::default(), actions, resize);
    program.set_graphics_available(true);
    program
}

fn cover(key: &str, source: &str, size: i64) -> Container {
    Container {
        str_id: Some(key.into()),
        width: Some(hyperchad_transformer::Number::Integer(size)),
        height: Some(hyperchad_transformer::Number::Integer(size)),
        element: Element::Image {
            source: Some(source.into()),
            alt: Some(format!("{key} art")),
            fit: None,
            source_set: None,
            sizes: None,
            loading: None,
            placeholder: Some(PLACEHOLDER.into()),
        },
        ..Default::default()
    }
}

fn page(children: Vec<Container>) -> View {
    View::from(Container {
        children,
        ..Default::default()
    })
}

fn png() -> Vec<u8> {
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        16,
        16,
        image::Rgba([91, 113, 157, 255]),
    ))
    .write_to(&mut encoded, image::ImageFormat::Png)
    .unwrap();
    encoded.into_inner()
}

/// The queued resource loads, in order, as (key, source).
fn queued(program: &BmuxProgram) -> Vec<(String, String)> {
    program
        .pending
        .iter()
        .filter_map(|work| match work {
            Work::Resource { key, source, .. } => Some((key.clone(), source.clone())),
            _ => None,
        })
        .collect()
}

fn complete(program: &mut BmuxProgram, key: &str, result: Result<HostResponse, Error>) {
    let generation = program.resource_epochs[key];
    let source = program.resources[key].clone();
    program
        .pending
        .retain(|work| !matches!(work, Work::Resource { key: queued, .. } if queued == key));
    program
        .complete(
            generation,
            Completion::Resource {
                key: key.into(),
                source,
            },
            result,
        )
        .unwrap();
}

fn load(program: &mut BmuxProgram, key: &str) {
    complete(program, key, Ok(HostResponse::Bytes(png())));
}

fn fail(program: &mut BmuxProgram, key: &str) {
    complete(program, key, Err(std::io::Error::other("HTTP 404").into()));
}

/// The graphics resource the image `key` paints.
fn shown(program: &BmuxProgram, key: &str) -> String {
    let element = &program.state.find_node(key).unwrap().element;
    program.shown_resource(key, element).into_owned()
}

/// Paints the prepared scene, returning its image count and text.
fn paint(program: &mut BmuxProgram) -> (usize, String) {
    program.prepare().unwrap();
    let area = bmux_tui::geometry::Rect::new(0, 0, 80, 24);
    let mut buffer = bmux_tui::buffer::Buffer::empty(area);
    let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
    program.paint(&mut PaintCx::new(&mut frame));
    let images = frame.images().len();
    drop(frame);
    let text = buffer
        .cells()
        .iter()
        .map(|cell| cell.symbol.as_str())
        .collect();
    (images, text)
}

#[test]
fn images_share_one_placeholder_shown_until_their_pixels_load() {
    let mut program = program();
    program
        .apply_view(
            page(vec![cover("a", "/a.png", 64), cover("b", "/b.png", 64)]),
            None,
        )
        .unwrap();
    program.prepare().unwrap();
    let placeholder = placeholder_key(PLACEHOLDER);
    // One load for the placeholder, ahead of the images showing it
    assert_eq!(
        queued(&program),
        [
            (placeholder.clone(), PLACEHOLDER.to_owned()),
            ("a".to_owned(), "/a.png".to_owned()),
            ("b".to_owned(), "/b.png".to_owned()),
        ]
    );
    let (images, text) = paint(&mut program);
    assert_eq!(images, 0);
    assert!(text.contains("a art"), "alt text until something loads");

    load(&mut program, &placeholder);
    assert_eq!(shown(&program, "a"), placeholder);
    assert_eq!(shown(&program, "b"), placeholder);
    let (images, text) = paint(&mut program);
    assert_eq!(images, 2, "both images show the placeholder");
    assert!(!text.contains("art"));
    // It never sizes the images it stands in for
    assert!(program.measure_image(Some(&"a".to_owned())).is_none());

    load(&mut program, "a");
    assert_eq!(shown(&program, "a"), "a");
    assert_eq!(shown(&program, "b"), placeholder);
    // One shared graphics entry, charged once against the graphics budget
    assert_eq!(program.graphics.len(), 2);
    program.schedule_resources().unwrap();
    assert_eq!(
        queued(&program),
        [("b".to_owned(), "/b.png".to_owned())],
        "nothing loads twice"
    );
}

#[test]
fn failed_image_shows_its_placeholder() {
    let mut program = program();
    program
        .apply_view(page(vec![cover("a", "/missing.png", 64)]), None)
        .unwrap();
    program.prepare().unwrap();
    let placeholder = placeholder_key(PLACEHOLDER);
    fail(&mut program, "a");
    load(&mut program, &placeholder);
    assert_eq!(shown(&program, "a"), placeholder);
    let (images, _) = paint(&mut program);
    assert_eq!(images, 1);
    // Neither the failed image nor its placeholder loads again
    assert_eq!(queued(&program), NOTHING);
}

#[test]
fn failed_placeholder_leaves_the_alt_text() {
    let mut program = program();
    program
        .apply_view(page(vec![cover("a", "/a.png", 64)]), None)
        .unwrap();
    program.prepare().unwrap();
    fail(&mut program, &placeholder_key(PLACEHOLDER));
    assert_eq!(shown(&program, "a"), "a");
    let (images, text) = paint(&mut program);
    assert_eq!(images, 0);
    assert!(text.contains("a art"));
    assert_eq!(queued(&program), [("a".to_owned(), "/a.png".to_owned())]);
}

#[test]
fn image_with_its_pixels_does_not_load_its_placeholder() {
    let mut program = program();
    program
        .graphics
        .register_rgba("a", 1, 1, vec![255; 4])
        .unwrap();
    program
        .apply_view(page(vec![cover("a", "/a.png", 64)]), None)
        .unwrap();
    program.prepare().unwrap();
    assert_eq!(queued(&program), NOTHING);
    assert!(
        !program
            .resources
            .contains_key(&placeholder_key(PLACEHOLDER))
    );
}

#[test]
fn placeholder_already_loaded_as_an_image_is_reused() {
    let mut program = program();
    program
        .apply_view(page(vec![cover("default", PLACEHOLDER, 64)]), None)
        .unwrap();
    program.prepare().unwrap();
    // The default image itself names its placeholder: one fetch serves both
    assert_eq!(
        queued(&program),
        [(placeholder_key(PLACEHOLDER), PLACEHOLDER.to_owned())]
    );
    load(&mut program, &placeholder_key(PLACEHOLDER));
    program
        .apply_view(
            page(vec![
                cover("default", PLACEHOLDER, 64),
                cover("b", "/b.png", 64),
            ]),
            None,
        )
        .unwrap();
    program.prepare().unwrap();
    assert_eq!(queued(&program), [("b".to_owned(), "/b.png".to_owned())]);
    assert_eq!(shown(&program, "default"), "default");
    assert_eq!(shown(&program, "b"), placeholder_key(PLACEHOLDER));
}

#[test]
fn placeholder_decodes_for_the_largest_box_showing_it() {
    let mut program = program();
    program
        .apply_view(
            page(vec![
                cover("small", "/a.png", 32),
                cover("large", "/b.png", 96),
            ]),
            None,
        )
        .unwrap();
    program.prepare().unwrap();
    let large = program.resource_display_size("large").unwrap();
    let small = program.resource_display_size("small").unwrap();
    assert!(large.0 > small.0 && large.1 > small.1);
    assert_eq!(
        program.resource_display_size(&placeholder_key(PLACEHOLDER)),
        Some(large)
    );
}

#[test]
fn page_without_the_placeholder_drops_its_load() {
    let mut program = program();
    program
        .apply_view(page(vec![cover("a", "/a.png", 64)]), None)
        .unwrap();
    program.prepare().unwrap();
    let placeholder = placeholder_key(PLACEHOLDER);
    assert!(program.resources.contains_key(&placeholder));
    let mut plain = cover("c", "/c.png", 64);
    if let Element::Image { placeholder, .. } = &mut plain.element {
        *placeholder = None;
    }
    program.apply_view(page(vec![plain]), None).unwrap();
    program.prepare().unwrap();
    assert!(!program.resources.contains_key(&placeholder));
    assert_eq!(queued(&program), [("c".to_owned(), "/c.png".to_owned())]);
}
