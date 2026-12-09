//! Full native pages must paint opaque cells through navigation and partial updates.
#![cfg(feature = "bmux")]

use bmux_tui_runtime::{Program, RuntimeEvent};
use hyperchad::{
    renderer::View,
    renderer_bmux::{
        program::{BmuxProgram, Message},
        renderer::BmuxConfig,
    },
    transformer::{Container, Element},
};
use moosicbox_app_models::Connection;

#[test]
fn settings_navigation_and_connection_fragments_keep_opaque_backgrounds() {
    let (actions, _) = flume::bounded(8);
    let (resize, _) = flume::bounded(8);
    let mut program = BmuxProgram::new(BmuxConfig::default(), actions, resize);
    program
        .update(RuntimeEvent::Message(Message::Background(Some(
            hyperchad::color::Color::from_hex("#181a1b"),
        ))))
        .unwrap();
    program.set_graphics_available(false);
    let state = moosicbox_app_native_ui::state::State::default();
    let connections = vec![
        Connection {
            name: "Disconnected A".into(),
            api_url: "http://127.0.0.1:1".into(),
            profile: None,
            token: None,
        },
        Connection {
            name: "Disconnected B".into(),
            api_url: "http://127.0.0.1:2".into(),
            profile: None,
            token: None,
        },
    ];
    let settings: Container = moosicbox_app_native_ui::settings::settings(
        &state,
        "Desktop",
        &moosicbox_app_native_ui::settings::Connections::new(
            &connections,
            Some(&moosicbox_app_models::ServerSelection::Named(
                connections[0].name.clone(),
            )),
        ),
        &[],
        "1.2.3",
    )
    .into();
    let home: Container = moosicbox_app_native_ui::page(
        &state,
        &vec![Container {
            element: Element::Raw {
                value: "Home".into(),
            },
            ..Default::default()
        }],
    )
    .into();
    for page in [home.clone(), settings.clone(), home, settings] {
        program.apply_view(View::from(page), None).unwrap();
        assert_opaque(&mut program);
    }
    let fragment: Container = moosicbox_app_native_ui::settings::connections_content(
        &moosicbox_app_native_ui::settings::Connections::new(
            &connections,
            Some(&moosicbox_app_models::ServerSelection::Named(
                connections[1].name.clone(),
            )),
        ),
    )
    .into();
    program
        .apply_view(View::from(fragment), Some("settings-connections"))
        .unwrap();
    assert_opaque(&mut program);
}

fn assert_opaque(program: &mut BmuxProgram) {
    program.prepare().unwrap();
    // A sidebar's background must cover the full main-content region, not
    // merely its navigation labels, even on a sparse disconnected Home page.
    let options = hyperchad::renderer_bmux::layout::LayoutOptions::default();
    let tree = hyperchad::renderer_bmux::layout::layout(
        program.state.root(),
        &options,
        &program.controls.measurer(program.state.root()),
    )
    .unwrap();
    let find = |element: Element| {
        tree.nodes
            .iter()
            .find(|node| {
                let mut source = program.state.root();
                for index in &node.path {
                    source = &source.children[*index];
                }
                source.element == element
            })
            .unwrap()
    };
    let aside = find(Element::Aside);
    let footer = find(Element::Footer);
    assert_eq!(aside.bounds.y, 0);
    // Down to the player bar along the bottom
    assert_eq!(footer.bounds.bottom(), i64::from(options.viewport.height));
    assert_eq!(aside.bounds.bottom(), footer.bounds.y);
    assert!(aside.bounds.height > 10);
    let mut buffer = bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
    let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
    program.paint(&mut bmux_tui::paint::PaintCx::new(&mut frame));
    for cell in buffer.cells() {
        assert!(
            cell.style.bg.is_some(),
            "transparent cell: {:?}",
            cell.symbol
        );
    }
    program.commit_prepared();
}
