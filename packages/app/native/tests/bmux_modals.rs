//! Clicking outside the app's modals must close them, not fail their actions.
#![cfg(feature = "bmux")]

use hyperchad::{
    actions::ActionTrigger,
    renderer_bmux::actions::{ActionEngine, EventContext, EventKind, FormValues, Source},
    transformer::Container,
};

fn click_outside_handlers(root: &Container, path: &mut Vec<usize>, found: &mut Vec<Vec<usize>>) {
    if root
        .actions
        .iter()
        .any(|action| matches!(action.trigger, ActionTrigger::ClickOutside))
    {
        found.push(path.clone());
    }
    for (index, child) in root.children.iter().enumerate() {
        path.push(index);
        click_outside_handlers(child, path, found);
        path.pop();
    }
}

#[test]
fn clicking_outside_modals_runs_their_handlers() {
    let mut root: Container =
        moosicbox_app_native_ui::home(&moosicbox_app_native_ui::state::State::default()).into();
    let mut handlers = vec![];
    click_outside_handlers(&root, &mut vec![], &mut handlers);
    assert!(!handlers.is_empty(), "the page has modals");

    for path in handlers {
        let event = EventContext::new(
            Source::at(&root, path.clone(), 0).unwrap(),
            EventKind::ClickOutside,
            0,
        );
        ActionEngine::default()
            .dispatch(&mut root, &event, &FormValues::default())
            .unwrap_or_else(|e| panic!("click outside {path:?} failed: {e:?}"));
    }
}
