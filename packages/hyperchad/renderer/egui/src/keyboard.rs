//! Soft keyboard input as egui events, for hosts whose keyboard reports its
//! text rather than keys (Android's `GameActivity`).

use eframe::egui::{Event, Key, Modifiers};

/// A press or release of `key`, without modifiers.
pub const fn key(key: Key, pressed: bool) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

/// The egui events that turn `before` into `after`: a backspace for each
/// character after their common prefix, then the rest of `after`.
pub fn text_events(before: &str, after: &str) -> Vec<Event> {
    let common = before
        .char_indices()
        .zip(after.chars())
        .find(|((_, a), b)| a != b)
        .map_or_else(|| before.len().min(after.len()), |((index, _), _)| index);
    let common = if after.is_char_boundary(common) {
        common
    } else {
        0
    };
    let mut events = Vec::new();
    for _ in before[common..].chars() {
        events.push(key(Key::Backspace, true));
        events.push(key(Key::Backspace, false));
    }
    let added = &after[common..];
    if !added.is_empty() {
        events.push(Event::Text(added.to_owned()));
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn describe(events: &[Event]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Key { pressed: true, .. } => Some("<".to_owned()),
                Event::Text(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn text_events_type_the_difference() {
        assert_eq!(describe(&text_events("", "abc")), "abc");
        assert_eq!(describe(&text_events("ab", "abc")), "c");
        assert_eq!(describe(&text_events("abc", "ab")), "<");
        assert_eq!(describe(&text_events("helo", "hello")), "<lo");
        assert_eq!(describe(&text_events("café", "cafés")), "s");
        assert_eq!(describe(&text_events("ab", "ab")), "");
    }
}
