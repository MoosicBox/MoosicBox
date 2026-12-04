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

#[test]
fn route_handlers_run_on_the_supplied_app_runtime() {
    let threads = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = threads.clone();
    let router = router().with_route("/where", move |_| {
        let recorded = recorded.clone();
        async move {
            recorded
                .lock()
                .unwrap()
                .push(std::thread::current().name().map(str::to_owned));
            page("where", "/")
        }
    });
    let runtime = switchy_async::runtime::Builder::new()
        .thread_name("app-runtime")
        .build()
        .unwrap();
    let handle = runtime.handle();
    let (stop, stopped) = flume::bounded::<()>(1);
    let driving = std::thread::Builder::new()
        .name("app-runtime".into())
        .spawn(move || runtime.block_on(async move { stopped.recv_async().await }))
        .unwrap();

    let root = parse(
        r#"<div id="start" sx-width="300" sx-height="200"><a id="to-where" href="/where" sx-width="100" sx-height="30">Where</a></div>"#,
    );
    let mut driver = Driver::with_router(root.clone(), router.clone());
    driver.app = hyperchad_renderer_egui::feedback::FeedbackApp::new(
        root,
        crate::driver::FixtureCalc::default(),
    )
    .with_router(router, "/".to_owned())
    .with_route_runtime(Some(handle));
    driver.settle_on(&["to-where"]);
    driver.click("to-where");
    showing(&mut driver, "where");
    assert_eq!(
        *threads.lock().unwrap(),
        [Some("app-runtime".to_owned())],
        "the handler ran off the App runtime"
    );
    stop.send(()).unwrap();
    let _ = driving.join();
}

#[test]
fn redirects_are_followed_and_a_newer_navigation_supersedes_an_older_one() {
    let (release, released) = flume::unbounded::<()>();
    let router = router()
        .with_route("/moved", |_| async {
            hyperchad_renderer::View {
                response: hyperchad_renderer::ResponseMetadata {
                    navigation: Some(hyperchad_renderer::ResponseNavigation::Internal(
                        "/artists".into(),
                    )),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .with_route("/slow", move |_| {
            let released = released.clone();
            async move {
                let _ = released.recv_async().await;
                page("slow", "/")
            }
        });
    let root = parse(
        r#"<div id="start" sx-width="300" sx-height="200">
            <a id="to-moved" href="/moved" sx-width="100" sx-height="30">Moved</a>
            <a id="to-slow" href="/slow" sx-width="100" sx-height="30">Slow</a>
            <a id="to-albums" href="/albums" sx-width="100" sx-height="30">Albums</a>
        </div>"#,
    );
    let mut driver = Driver::with_router(root.clone(), router.clone());
    driver.settle_on(&["to-moved"]);
    driver.click("to-moved");
    showing(&mut driver, "artists");

    let mut driver = Driver::with_router(root, router);
    driver.settle_on(&["to-slow", "to-albums"]);
    driver.click("to-slow");
    driver.click("to-albums");
    showing(&mut driver, "albums");
    release.send(()).unwrap();
    for _ in 0..20 {
        driver.step(vec![]);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(driver.app.geometry().contains_key("albums"));
    assert!(!driver.app.geometry().contains_key("slow"));
}

/// What the App's `navigate_send` hands to `Renderer::render`: the view,
/// stamped when its navigation started.
fn app_navigation(router: &Router, path: &str) -> hyperchad_renderer::View {
    switchy_async::runtime::Builder::new()
        .build()
        .unwrap()
        .block_on(router.navigate_send(path))
        .unwrap();
    match router.receiver.try_recv() {
        Ok(hyperchad_renderer::Content::View(view)) => *view,
        other => panic!("expected a view from {path}: {other:?}"),
    }
}

/// `Renderer::render`: the App's views enter the document mailbox as navigations.
fn render(driver: &mut Driver, view: hyperchad_renderer::View) {
    driver
        .app
        .submit(hyperchad_renderer_egui::runtime::DocumentCommand::Apply {
            view,
            origin: hyperchad_renderer_egui::document::ViewOrigin::Navigation,
        })
        .unwrap();
    for _ in 0..5 {
        driver.step(vec![]);
    }
}

#[test]
fn the_newest_navigation_wins_across_app_renders_and_link_navigations() {
    let (release, released) = flume::unbounded::<()>();
    let router = router()
        .with_route("/status", |_| async {
            hyperchad_renderer::View::builder()
                .with_fragment(hyperchad_renderer::ReplaceContainer {
                    selector: hyperchad_transformer::models::Selector::Id("link-home".into()),
                    container: parse(
                        r#"<div id="updated" sx-width="50" sx-height="20">Updated</div>"#,
                    ),
                })
                .build()
        })
        .with_route("/slow", move |_| {
            let released = released.clone();
            async move {
                let _ = released.recv_async().await;
                page("slow", "/")
            }
        });
    let root = parse(
        r#"<div id="start" sx-width="300" sx-height="200">
            <a id="to-slow" href="/slow" sx-width="100" sx-height="30">Slow</a>
            <a id="to-albums" href="/albums" sx-width="100" sx-height="30">Albums</a>
        </div>"#,
    );

    // An App navigation that started before a link was followed arrives
    // last: its page is dropped.
    let mut driver = Driver::with_router(root.clone(), router.clone());
    driver.settle_on(&["to-albums"]);
    let late = app_navigation(&router, "/artists");
    driver.click("to-albums");
    showing(&mut driver, "albums");
    render(&mut driver, late);
    assert!(driver.app.geometry().contains_key("albums"));
    assert!(!driver.app.geometry().contains_key("artists"));

    // A link followed before an App navigation started loses to the App page,
    // and an older partial update still applies to it.
    let mut driver = Driver::with_router(root, router.clone());
    driver.settle_on(&["to-slow"]);
    let older = app_navigation(&router, "/status");
    driver.click("to-slow");
    let newer = app_navigation(&router, "/");
    assert!(older.sequence < newer.sequence);
    render(&mut driver, newer);
    showing(&mut driver, "home");
    release.send(()).unwrap();
    for _ in 0..20 {
        driver.step(vec![]);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(driver.app.geometry().contains_key("home"));
    assert!(!driver.app.geometry().contains_key("slow"));
    let diagnostics = driver.app.take_diagnostics();
    assert!(
        diagnostics.is_empty(),
        "a superseded navigation is dropped silently: {diagnostics:?}"
    );
    render(&mut driver, older);
    assert!(driver.app.geometry().contains_key("updated"));
}
