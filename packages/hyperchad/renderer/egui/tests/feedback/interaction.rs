//! MoosicBox interaction flows driven through the production frame and router.

use eframe::egui;
use hyperchad_actions::{Action, ActionTrigger, ActionType, logic::Value};
use hyperchad_transformer::Container;

use crate::{driver::Driver, fixture};

/// Bind a custom action that reports the event value to `id`'s `trigger`.
fn report(root: &mut Container, id: &str, trigger: ActionTrigger, name: &str) {
    fixture::find_mut(root, id)
        .unwrap_or_else(|| panic!("missing element {id}"))
        .actions
        .push(Action {
            trigger,
            effect: ActionType::Parameterized {
                action: Box::new(ActionType::Custom {
                    action: name.to_owned(),
                }),
                value: hyperchad_actions::logic::CalcValue::EventValue.into(),
            }
            .into(),
        });
}

/// One request as the application router received it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Received {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    body: String,
}

type Log = std::sync::Arc<std::sync::Mutex<Vec<Received>>>;

/// A router answering every `paths` request with `html`, recording each request.
fn recording_router(paths: &[&str], html: &'static str) -> (hyperchad_router::Router, Log) {
    let log = Log::default();
    let mut router = hyperchad_router::Router::new();
    for path in paths {
        let log = log.clone();
        router = router.with_route(*path, move |request: hyperchad_router::RouteRequest| {
            log.lock().unwrap().push(Received {
                method: request.method.to_string(),
                path: request.path.clone(),
                query: request.query.clone().into_iter().collect(),
                body: request
                    .body
                    .as_ref()
                    .map(|body| String::from_utf8_lossy(body).into_owned())
                    .unwrap_or_default(),
            });
            async move {
                hyperchad_renderer::View {
                    primary: Some(fixture::parse(html)),
                    ..Default::default()
                }
            }
        });
    }
    (router, log)
}

fn take(log: &Log) -> Vec<Received> {
    std::mem::take(&mut *log.lock().unwrap())
}

fn received(method: &str, path: &str, query: &[(&str, &str)], body: &str) -> Received {
    Received {
        method: method.into(),
        path: path.into(),
        query: query
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        body: body.into(),
    }
}

fn type_text(driver: &mut Driver, id: &str, text: &str) {
    driver.click(id);
    driver.step(vec![egui::Event::Key {
        key: egui::Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    }]);
    driver.step(vec![egui::Event::Text(text.to_owned())]);
}

#[test]
fn form_submits_to_its_own_route_target_and_swap() {
    let (router, log) = recording_router(
        &["/search", "/clear"],
        r#"<div id="hit" sx-width="100" sx-height="20">found</div>"#,
    );
    let root = fixture::parse(
        r##"
        <div id="root" sx-width="640" sx-height="480" sx-padding="20" sx-gap="10">
            <div id="results" sx-width="200" sx-height="30"></div>
            <form id="search" hx-post="/search?page=1" hx-target="#results" hx-swap="children" sx-gap="10">
                <input id="query" type="text" name="query" value="abc" sx-width="200" sx-height="30" />
                <button id="go" sx-width="100" sx-height="30">Go</button>
                <button id="clear" hx-get="/clear" hx-target="#results" hx-swap="children" sx-width="100" sx-height="30">Clear</button>
            </form>
        </div>
        "##,
    );
    let mut driver = Driver::with_router(root, router);
    driver.settle_on(&["query", "go", "clear"]);

    driver.click("go");
    driver.step_until("search response", |driver| {
        driver.app.geometry().contains_key("hit")
    });
    assert_eq!(
        take(&log),
        [received("POST", "/search", &[("page", "1")], "query=abc")]
    );
    // The response went into the form's target, leaving the form in place.
    assert!(driver.app.geometry().contains_key("search"));

    // A routed button in the form sends only its own route.
    driver.click("clear");
    driver.step_until("clear request", |_| !log.lock().unwrap().is_empty());
    for _ in 0..10 {
        driver.step(vec![]);
    }
    assert_eq!(take(&log), [received("GET", "/clear", &[], "")]);

    // Enter in the field submits through the form's route too.
    type_text(&mut driver, "query", "xyz");
    driver.step(vec![egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    driver.step_until("submit on enter", |_| !log.lock().unwrap().is_empty());
    assert_eq!(
        take(&log),
        [received("POST", "/search", &[("page", "1")], "query=xyz")]
    );
    assert!(driver.app.take_diagnostics().is_empty());
}

#[test]
fn input_and_change_routes_send_the_value_and_honour_delay() {
    let (router, log) = recording_router(&["/search", "/rename", "/filter"], "<div></div>");
    let root = fixture::parse(
        r#"
        <div id="root" sx-width="640" sx-height="480" sx-padding="20" sx-gap="10">
            <input id="search" type="text" name="query" hx-post="/search" hx-trigger="input delay:300ms" hx-swap="none" sx-width="200" sx-height="30" />
            <input id="name" type="text" name="name" value="Old" hx-patch="/rename" hx-trigger="change" hx-swap="none" sx-width="200" sx-height="30" />
            <input id="enabled" type="checkbox" name="enabled" hx-get="/filter" hx-trigger="change" hx-swap="none" sx-width="24" sx-height="24" />
            <div id="elsewhere" sx-width="200" sx-height="30"></div>
        </div>
        "#,
    );
    let mut driver = Driver::with_router(root, router);
    driver.settle_on(&["search", "name", "enabled", "elsewhere"]);

    // Search as you type: one request once typing has paused for 300ms.
    driver.click("search");
    driver.step(vec![egui::Event::Text("a".into())]);
    for _ in 0..10 {
        driver.step(vec![]);
    }
    driver.step(vec![egui::Event::Text("b".into())]);
    for _ in 0..12 {
        driver.step(vec![]);
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(take(&log).is_empty(), "fired before the value settled");
    driver.step_until("debounced search", |_| !log.lock().unwrap().is_empty());
    assert_eq!(take(&log), [received("POST", "/search", &[], "query=ab")]);

    // A change route fires once the edit is committed, not per keystroke.
    type_text(&mut driver, "name", "New");
    for _ in 0..5 {
        driver.step(vec![]);
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(take(&log).is_empty(), "change fired while still editing");
    driver.click("elsewhere");
    driver.step_until("rename on blur", |_| !log.lock().unwrap().is_empty());
    assert_eq!(take(&log), [received("PATCH", "/rename", &[], "name=New")]);
    // Leaving again without editing commits nothing new.
    driver.click("name");
    driver.click("elsewhere");
    for _ in 0..5 {
        driver.step(vec![]);
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(take(&log).is_empty());

    driver.click("enabled");
    driver.step_until("checkbox change", |_| !log.lock().unwrap().is_empty());
    assert_eq!(
        take(&log),
        [received("GET", "/filter", &[("enabled", "on")], "")]
    );
    let diagnostics = driver.app.take_diagnostics();
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn releasing_a_control_a_response_replaced_mid_click_is_not_a_failure() {
    let html = r#"
        <div id="root" sx-width="640" sx-height="480" sx-padding="20">
            <input id="enabled" type="checkbox" name="enabled" sx-width="24" sx-height="24" />
        </div>
    "#;
    let mut driver = Driver::new(fixture::parse(html));
    driver.settle_on(&["enabled"]);
    let pos = driver.app.geometry()["enabled"].center();
    driver.step(vec![egui::Event::PointerMoved(pos)]);
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    driver.step(vec![button(true)]);
    // A response re-renders the page while the button is held.
    driver
        .app
        .submit(hyperchad_renderer_egui::runtime::DocumentCommand::Apply {
            view: hyperchad_renderer::View {
                primary: Some(fixture::parse(html)),
                ..Default::default()
            },
            origin: hyperchad_renderer_egui::document::ViewOrigin::Navigation,
        })
        .unwrap();
    driver.step(vec![]);
    driver.step(vec![button(false)]);
    driver.step(vec![]);
    assert_eq!(driver.app.take_diagnostics(), Vec::<String>::new());
}

#[test]
fn delayed_load_waits_and_a_reinserted_loader_keeps_polling() {
    const LOADER: &str = r#"<div id="status" hx-get="/status" hx-trigger="load delay:200ms" sx-width="100" sx-height="20"></div>"#;
    let (router, log) = recording_router(&["/status"], LOADER);
    let root = fixture::parse(&format!(
        r#"<div id="root" sx-width="640" sx-height="480">{LOADER}</div>"#
    ));
    let mut driver = Driver::with_router(root, router);
    driver.settle_on(&["status"]);
    // 200ms is 12 frames of driver time; real time passes as well.
    for _ in 0..6 {
        driver.step(vec![]);
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    driver.step(vec![]);
    assert!(take(&log).is_empty(), "load fired before its delay");

    // Each response re-inserts the loader, which checks back again, past the
    // budget that stops immediate loops.
    let mut seen = 0;
    driver.step_until("repeated polling", |_| {
        seen += take(&log).len();
        seen >= 6
    });
    assert!(driver.app.take_diagnostics().is_empty());
}

#[test]
fn held_mouse_down_follows_the_pointer_until_release() {
    let mut root = fixture::parse(
        r#"
        <div id="root" sx-width="640" sx-height="480" sx-padding="20">
            <div id="seek" sx-width="400" sx-height="20"></div>
        </div>
        "#,
    );
    fixture::find_mut(&mut root, "seek")
        .expect("seek bar")
        .actions
        .push(Action {
            trigger: ActionTrigger::MouseDown,
            effect: ActionType::Parameterized {
                action: Box::new(ActionType::Custom {
                    action: "seek".to_owned(),
                }),
                value: hyperchad_actions::logic::CalcValue::MouseX { target: None }.into(),
            }
            .into(),
        });
    let mut driver = Driver::new(root);
    driver.settle_on(&["seek"]);
    let seek = driver.app.geometry()["seek"];
    let at = |x: f32| egui::pos2(x, seek.center().y);
    let button = |x: f32, pressed| egui::Event::PointerButton {
        pos: at(x),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let xs = |driver: &mut Driver| {
        driver
            .app
            .drain_actions()
            .into_iter()
            .map(|(name, value)| {
                assert_eq!(name, "seek");
                match value {
                    Some(Value::Real(x)) => x,
                    other => panic!("seek reported {other:?}"),
                }
            })
            .collect::<Vec<_>>()
    };
    driver.step(vec![
        egui::Event::PointerMoved(at(100.0)),
        button(100.0, true),
    ]);
    assert_eq!(xs(&mut driver), [100.0]);
    // Held still, it repeats on every frame (16.7ms of driver time).
    driver.step(vec![]);
    driver.step(vec![]);
    assert_eq!(xs(&mut driver), [100.0, 100.0]);
    // Dragging reports where the pointer is now.
    driver.step(vec![egui::Event::PointerMoved(at(250.0))]);
    assert_eq!(xs(&mut driver), [250.0]);
    driver.step(vec![button(250.0, false)]);
    let _ = xs(&mut driver);
    for _ in 0..4 {
        driver.step(vec![]);
    }
    assert!(xs(&mut driver).is_empty(), "repeated after release");
}

#[test]
fn scroll_into_view_scrolls_the_container_to_the_element() {
    let items = (0..12)
        .map(|index| {
            format!(r#"<div id="item-{index}" sx-width="200" sx-height="40">Item {index}</div>"#)
        })
        .collect::<String>();
    let mut root = fixture::parse(&format!(
        r#"
        <div id="root" sx-width="640" sx-height="480" sx-padding="20" sx-gap="10">
            <button id="now-playing" sx-width="160" sx-height="30">Now playing</button>
            <div id="queue" sx-overflow-y="auto" sx-width="240" sx-height="120">{items}</div>
        </div>
        "#
    ));
    fixture::find_mut(&mut root, "now-playing")
        .expect("button")
        .actions
        .push(Action {
            trigger: ActionTrigger::Click,
            effect: ActionType::scroll_into_view_by_id(hyperchad_actions::Target::literal(
                "item-8",
            ))
            .into(),
        });
    let mut driver = Driver::new(root);
    driver.settle_on(&["now-playing", "queue", "item-0"]);
    assert!(!driver.app.geometry().contains_key("item-8"));

    driver.click("now-playing");
    driver.step(vec![]);
    driver.step(vec![]);
    let geometry = driver.app.geometry();
    let (queue, item) = (geometry["queue"], geometry["item-8"]);
    assert!(
        (item.top() - queue.top()).abs() < 0.5,
        "{item:?} in {queue:?}"
    );
    assert!(driver.app.take_diagnostics().is_empty());
}

fn reported(driver: &mut Driver, name: &str) -> Vec<String> {
    driver
        .app
        .drain_actions()
        .into_iter()
        .filter(|(action, _)| action == name)
        .map(|(_, value)| match value {
            Some(Value::String(value)) => value,
            other => panic!("{name} reported {other:?}"),
        })
        .collect()
}

#[test]
fn global_shortcuts_use_browser_key_names_and_skip_typing() {
    let mut root = fixture::parse(
        r#"
        <div id="root" sx-width="640" sx-height="480" sx-padding="20">
            <input id="search" type="text" name="query" sx-width="200" sx-height="30" />
        </div>
        "#,
    );
    report(
        &mut root,
        "root",
        ActionTrigger::Event("shortcut".into()),
        "shortcut",
    );
    report(
        &mut root,
        "root",
        ActionTrigger::Event("key-down".into()),
        "key-down",
    );
    report(
        &mut root,
        "root",
        ActionTrigger::Event("key-up".into()),
        "key-up",
    );
    let mut driver = Driver::new(root);
    driver.settle_on(&["search"]);

    driver.key(egui::Key::Slash, egui::Modifiers::NONE);
    driver.key(egui::Key::Space, egui::Modifiers::NONE);
    let actions = driver.app.drain_actions();
    let names = |name: &str| {
        actions
            .iter()
            .filter(|(action, _)| action == name)
            .map(|(_, value)| value.clone())
            .collect::<Vec<_>>()
    };
    let keys = vec![
        Some(Value::String("/".into())),
        Some(Value::String(" ".into())),
    ];
    assert_eq!(names("shortcut"), keys);
    assert_eq!(names("key-down"), keys);
    assert_eq!(names("key-up"), keys);

    driver.key(egui::Key::K, egui::Modifiers::CTRL);
    assert_eq!(reported(&mut driver, "key-down"), ["k"]);

    driver.click("search");
    let _ = driver.app.drain_actions();
    driver.key(egui::Key::Escape, egui::Modifiers::NONE);
    let actions = driver.app.drain_actions();
    assert!(
        actions.iter().all(|(name, _)| name != "shortcut"),
        "typing fired a shortcut: {actions:?}"
    );
    assert!(
        actions.contains(&("key-down".to_owned(), Some(Value::String("Escape".into())))),
        "{actions:?}"
    );
}

#[test]
fn web_links_and_navigate_are_handed_to_the_host_browser() {
    let mut root = fixture::parse(
        r#"
        <div id="root" sx-width="640" sx-height="480" sx-padding="20" sx-gap="10">
            <a id="sign-in" href="https://example.com/sign-in" sx-width="200" sx-height="30">Sign in</a>
            <button id="docs" sx-width="200" sx-height="30">Docs</button>
            <a id="mail" href="mailto:someone@example.com" sx-width="200" sx-height="30">Mail</a>
            <a id="new-tab" href="https://example.com/new" target="_blank" sx-width="200" sx-height="30">New tab</a>
        </div>
        "#,
    );
    fixture::find_mut(&mut root, "docs")
        .expect("docs button")
        .actions
        .push(Action {
            trigger: ActionTrigger::Click,
            effect: ActionType::Navigate {
                url: "https://example.com/docs".into(),
            }
            .into(),
        });
    let mut driver = Driver::with_router(root, hyperchad_router::Router::new());
    driver.settle_on(&["sign-in", "docs", "mail", "new-tab"]);

    driver.click("sign-in");
    driver.click("docs");
    // `target="_blank"` opens a new browsing context: the system browser.
    driver.click("new-tab");
    assert_eq!(
        driver.app.drain_navigation(),
        [
            "https://example.com/sign-in",
            "https://example.com/docs",
            "https://example.com/new"
        ]
    );
    assert!(driver.app.take_diagnostics().is_empty());

    // Other schemes could start any program: they are refused, not opened.
    driver.click("mail");
    assert!(driver.app.drain_navigation().is_empty());
    assert!(!driver.app.take_diagnostics().is_empty());
}

/// Like the album grid's cover: hovering it shows its hidden play overlay
/// (`fx-hover=fx { show_last_child() }`), whose button can then be clicked.
#[test]
fn hovering_a_cover_reveals_its_overlay() {
    let mut root = fixture::parse(
        r##"
        <div id="root" sx-width="640" sx-height="480" sx-padding="20">
            <a id="card" href="/album" sx-width="200">
                <div id="cover" sx-width="200" sx-height="200" sx-position="relative">
                    <div id="art" sx-width="200" sx-height="200" sx-background="#444"></div>
                    <div id="overlay" sx-width="200" sx-height="200" sx-position="absolute" sx-visibility="hidden">
                        <button id="play" sx-position="absolute" sx-bottom="5%" sx-left="5%" sx-width="50" sx-height="50" sx-background="#fff"></button>
                    </div>
                </div>
            </a>
        </div>
        "##,
    );
    fixture::find_mut(&mut root, "cover")
        .expect("cover")
        .actions
        .push(Action {
            trigger: ActionTrigger::Hover,
            effect: ActionType::show_last_child().into(),
        });
    let mut driver = Driver::new(root);
    driver.settle_on(&["card", "cover", "art"]);
    assert!(!driver.app.geometry().contains_key("play"));

    let center = driver.app.geometry()["art"].center();
    driver.step(vec![egui::Event::PointerMoved(center)]);
    driver.step(vec![]);
    driver.step(vec![]);
    assert!(
        driver.app.geometry().contains_key("play"),
        "{:?} {:?}",
        driver.app.geometry().keys().collect::<Vec<_>>(),
        driver.app.take_diagnostics()
    );
}
