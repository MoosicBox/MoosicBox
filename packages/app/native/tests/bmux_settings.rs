//! Saved connection forms must have unique, stable control identities.
#![cfg(feature = "bmux")]

use std::collections::{BTreeMap, BTreeSet};

use hyperchad::{
    renderer_bmux::{
        actions::{
            ActionEngine, ControlValue, Effect, EventContext, EventKind, FormValues, RequestBody,
            Source,
        },
        state::ViewState,
    },
    transformer::{Container, Element, Input},
};
use moosicbox_app_models::Connection;

fn fields(root: &Container) -> BTreeMap<String, (String, Option<String>)> {
    fn visit(root: &Container, fields: &mut BTreeMap<String, (String, Option<String>)>) {
        if let Element::Input {
            name: Some(name),
            input: Input::Text { value, .. },
            ..
        } = &root.element
        {
            let id = root.str_id.clone().expect("connection field identity");
            assert!(fields.insert(id, (name.clone(), value.clone())).is_none());
        }
        for child in &root.children {
            visit(child, fields);
        }
    }
    let mut result = BTreeMap::new();
    visit(root, &mut result);
    result
}

#[test]
fn saved_connection_fields_are_unique_and_stable_across_selection_and_reordering() {
    let mut connections: Vec<_> = ["Office", "Office-", "Office_", "音乐 & home"]
        .into_iter()
        .map(|name| Connection {
            name: name.into(),
            api_url: "http://127.0.0.1:8500".into(),
            profile: None,
            token: None,
        })
        .collect();
    let root: Container = moosicbox_app_native_ui::settings::connections_content(
        &moosicbox_app_native_ui::settings::Connections::new(
            &connections,
            Some(&moosicbox_app_models::ServerSelection::Named(
                connections[0].name.clone(),
            )),
        ),
    )
    .into();
    let before = fields(&root);
    assert_eq!(before.len(), connections.len() * 3);
    assert_eq!(
        before
            .values()
            .map(|(name, _)| name.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["api-url", "name", "profile"])
    );
    ViewState::from_root(root).expect("saved connections must not crash duplicate detection");

    connections.reverse();
    let reordered: Container = moosicbox_app_native_ui::settings::connections_content(
        &moosicbox_app_native_ui::settings::Connections::new(
            &connections,
            Some(&moosicbox_app_models::ServerSelection::Named(
                connections[1].name.clone(),
            )),
        ),
    )
    .into();
    assert_eq!(fields(&reordered), before);
    ViewState::from_root(reordered).unwrap();

    let page: Container = moosicbox_app_native_ui::settings::settings(
        &moosicbox_app_native_ui::state::State::default(),
        "Desktop",
        &moosicbox_app_native_ui::settings::Connections::new(
            &connections,
            Some(&moosicbox_app_models::ServerSelection::Named(
                connections[1].name.clone(),
            )),
        ),
        &[],
        "1.2.3",
    )
    .into();
    ViewState::from_root(page).expect("full Settings page must have unique identities");
}

fn find_path(root: &Container, predicate: &impl Fn(&Container) -> bool) -> Option<Vec<usize>> {
    if predicate(root) {
        return Some(Vec::new());
    }
    root.children.iter().enumerate().find_map(|(index, child)| {
        let mut path = find_path(child, predicate)?;
        path.insert(0, index);
        Some(path)
    })
}

fn at_path<'a>(mut root: &'a Container, path: &[usize]) -> &'a Container {
    for &index in path {
        root = &root.children[index];
    }
    root
}

// This tests serialization and deferred routing only. Never execute the request:
// the real route updates persistent application STATE.
#[test]
fn saved_connection_save_dispatch_serializes_only_its_own_form() {
    use hyperchad::transformer::models::{Route, Selector};

    let mut connections: Vec<_> = ["Office", "Office-", "Office_", "音乐 & home"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| Connection {
            name: name.into(),
            api_url: format!("http://original-{index}.invalid/api"),
            profile: None,
            token: None,
        })
        .collect();
    for reverse in [false, true] {
        if reverse {
            connections.reverse();
        }
        for (selected, connection) in connections.iter().enumerate() {
            let mut root: Container = moosicbox_app_native_ui::settings::connections_content(
                &moosicbox_app_native_ui::settings::Connections::new(
                    &connections,
                    Some(&moosicbox_app_models::ServerSelection::Named(
                        connection.name.clone(),
                    )),
                ),
            )
            .into();
            ViewState::from_root(root.clone()).unwrap();
            let declared = fields(&root);
            assert_eq!(declared.len(), 12);
            let url = format!("/settings/connections?name={}", connection.name);
            let form_path = find_path(
                &root,
                &|node| matches!(&node.route, Some(Route::Patch { route, .. }) if route == &url),
            )
            .expect("actual connection PATCH form");
            let form = at_path(&root, &form_path);
            let own_fields = fields(form);
            assert_eq!(own_fields.len(), 3);
            let mut values: FormValues = declared
                .keys()
                .map(|key| (key.clone(), ControlValue::Text(format!("POISON-{key}"))))
                .collect();
            for (key, (name, _)) in own_fields {
                let value = match name.as_str() {
                    "name" => format!("Edited connection {selected}"),
                    "api-url" => format!("http://edited-{selected}.invalid/api"),
                    "profile" => format!("profile-{selected}"),
                    _ => panic!("unexpected connection field {name}"),
                };
                values.insert(key, ControlValue::Text(value));
            }
            let mut save_path = form_path.clone();
            save_path.extend(
                find_path(form, &|node| {
                    matches!(&node.element, Element::Button { r#type: Some(kind) } if kind == "submit")
                })
                .expect("actual Save submit button, not Select or Delete"),
            );
            let event = EventContext::new(
                Source::at(&root, save_path, 0).unwrap(),
                EventKind::Click,
                0,
            );
            let effects = ActionEngine::default()
                .dispatch(&mut root, &event, &values)
                .unwrap();
            let [Effect::Request(request)] = effects.as_slice() else {
                panic!("Save must emit exactly one deferred request: {effects:?}");
            };
            assert_eq!(request.method, "PATCH");
            assert_eq!(request.url, url);
            assert_eq!(request.target, Selector::Id("settings-connections".into()));
            assert!(!request.navigation);
            assert_eq!(
                request.body,
                RequestBody::UrlEncoded(format!(
                    "name=Edited+connection+{selected}&api-url=http%3A%2F%2Fedited-{selected}.invalid%2Fapi&profile=profile-{selected}"
                ))
            );
            assert_eq!(fields(&root), declared, "dispatch must not mutate siblings");
        }
    }
}

/// While a sign-in waits, its music service checks back from inside the music
/// services section, which the answer replaces: it must replace the section
/// by its ID, not nest a second one where the check was.
#[test]
fn a_waiting_sign_in_s_check_replaces_the_music_services_section() {
    use hyperchad::{
        renderer::View,
        transformer::models::{Route, SwapStrategy},
    };
    use moosicbox_app_models::{AuthState, MusicApiSettings};

    fn tidal(auth_state: AuthState) -> MusicApiSettings {
        MusicApiSettings {
            id: "Tidal".to_string(),
            name: "Tidal".to_string(),
            logged_in: false,
            account: None,
            account_details: moosicbox_app_models::AccountDetails::default(),
            auth_state,
            supports_scan: true,
            scan_enabled: false,
            run_scan_endpoint: None,
            auth_method: Some(moosicbox_app_models::AuthMethod::Poll),
            settings: vec![],
        }
    }
    fn section(auth_state: AuthState) -> Container {
        Container {
            children: moosicbox_app_native_ui::settings::music_api_settings_section(
                &[tidal(auth_state)],
                None,
            ),
            ..Container::default()
        }
    }
    /// The key of the element that checks back.
    fn check_key(node: &Container, path: &mut Vec<usize>) -> Option<String> {
        if matches!(&node.route, Some(Route::Get { route, .. }) if route == "/settings/music-api-settings")
        {
            return Some(hyperchad::renderer_bmux::layout::node_key(node, path));
        }
        node.children.iter().enumerate().find_map(|(i, child)| {
            path.push(i);
            let key = check_key(child, path);
            path.pop();
            key
        })
    }

    let waiting = section(AuthState::AwaitingAuthorization {
        url: "https://link.tidal.com/ABCDE".to_string(),
        needs_pasted_url: false,
    });
    let failed = section(AuthState::Failed {
        message: "Tidal wouldn't let this sign-in play".to_string(),
    });
    let check = check_key(&waiting, &mut vec![]).expect("a waiting sign-in checks back");

    // As the route answers: the section, by its ID
    let mut state = ViewState::from_root(waiting.clone()).unwrap();
    let mut answer = View::builder()
        .with_fragments(failed.children.clone())
        .build();
    answer.primary = None;
    state
        .apply_response(answer, Some(&check), SwapStrategy::This)
        .expect("the check's answer replaces the section");
    assert!(
        format!("{:?}", state.root()).contains("wouldn't let this sign-in play"),
        "the section shows the sign-in failed"
    );

    // Its wrapper, which has no ID, would nest a second section
    let mut state = ViewState::from_root(waiting).unwrap();
    let wrapped = View::builder().with_fragment(failed).build();
    assert!(
        state
            .apply_response(wrapped, Some(&check), SwapStrategy::This)
            .is_err()
    );
}
