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
    driver.settle_on(&["sign-in", "docs", "mail"]);

    driver.click("sign-in");
    driver.click("docs");
    assert_eq!(
        driver.app.drain_navigation(),
        ["https://example.com/sign-in", "https://example.com/docs"]
    );
    assert!(driver.app.take_diagnostics().is_empty());

    // Other schemes could start any program: they are refused, not opened.
    driver.click("mail");
    assert!(driver.app.drain_navigation().is_empty());
    assert!(!driver.app.take_diagnostics().is_empty());
}
