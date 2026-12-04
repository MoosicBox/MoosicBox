//! Link navigation history and redirects through the production router path.

use eframe::egui;
use hyperchad_router::Router;

use crate::{driver::Driver, fixture::parse};

/// A page whose root has `id` and a link to `href`.
fn page(id: &str, href: &str) -> hyperchad_renderer::View {
    hyperchad_renderer::View::from(parse(&format!(
        r#"<div id="{id}" sx-width="300" sx-height="200"><a id="link-{id}" href="{href}" sx-width="100" sx-height="30">Next</a></div>"#
    )))
}

fn router() -> Router {
    Router::new()
        .with_route("/", |_| async { page("home", "/albums?page=2") })
        .with_route("/albums", |_| async { page("albums", "/artists") })
        .with_route("/artists", |_| async { page("artists", "/") })
}

fn press(driver: &mut Driver, button: egui::PointerButton) {
    for pressed in [true, false] {
        driver.step(vec![egui::Event::PointerButton {
            pos: egui::pos2(250.0, 150.0),
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }]);
    }
}

fn alt(driver: &mut Driver, key: egui::Key) {
    driver.key(
        key,
        egui::Modifiers {
            alt: true,
            ..egui::Modifiers::NONE
        },
    );
}

fn showing(driver: &mut Driver, id: &'static str) {
    driver.step_until(id, |driver| driver.app.geometry().contains_key(id));
}

#[test]
fn back_and_forward_buttons_and_keys_walk_the_navigation_history() {
    let home = page("home", "/albums?page=2").primary.unwrap();
    let mut driver = Driver::with_router(home, router());
    driver.settle_on(&["link-home"]);

    driver.click("link-home");
    showing(&mut driver, "albums");
    driver.click("link-albums");
    showing(&mut driver, "artists");

    press(&mut driver, egui::PointerButton::Extra1);
    showing(&mut driver, "albums");
    alt(&mut driver, egui::Key::ArrowLeft);
    showing(&mut driver, "home");

    // Nothing further back.
    press(&mut driver, egui::PointerButton::Extra1);
    for _ in 0..10 {
        driver.step(vec![]);
    }
    assert!(driver.app.geometry().contains_key("home"));

    press(&mut driver, egui::PointerButton::Extra2);
    showing(&mut driver, "albums");
    alt(&mut driver, egui::Key::ArrowRight);
    showing(&mut driver, "artists");

    // A new navigation from an earlier entry drops the forward entries.
    press(&mut driver, egui::PointerButton::Extra1);
    showing(&mut driver, "albums");
    driver.click("link-albums");
    showing(&mut driver, "artists");
    press(&mut driver, egui::PointerButton::Extra2);
    for _ in 0..10 {
        driver.step(vec![]);
    }
    assert!(driver.app.geometry().contains_key("artists"));
    assert!(
        driver.app.take_diagnostics().is_empty(),
        "history navigation reported failures"
    );
}
