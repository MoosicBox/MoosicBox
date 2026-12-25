//! The channel between a `HyperChad` app's Rust and its platform plugins: the
//! Kotlin and Swift that do what only the platform can (a media session, the
//! lock screen's controls, a share sheet).
//!
//! A plugin has a name. The app [`send`]s it messages (a method and a JSON
//! payload), which the platform's plugin host hands the plugin on the main
//! thread; the plugin [emits](on_event) events back the same way, which reach
//! the handlers the app registered for that plugin.
//!
//! The channel doesn't go through a toolkit: every toolkit's app (Views,
//! Compose, egui and Flutter on Android; `UIKit`, `SwiftUI` and Flutter on iOS)
//! uses the same plugins. On Android it is JNI to
//! `com.hyperchad.platform.HyperChadPlugins`, on iOS the C functions
//! `hyperchad_plugins_attach` and `hyperchad_plugins_emit`; the host toolkits'
//! export macros export both (see [`export_android_bridge!`] and
//! [`export_c_bridge!`]). Elsewhere messages go nowhere.
//!
//! Messages sent before the platform side attaches wait for it.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
};

#[cfg(target_os = "android")]
pub mod android;
pub mod c;

#[doc(hidden)]
#[cfg(target_os = "android")]
pub use jni;

/// Handles one plugin's events: the event's name and its JSON payload. Called
/// on the platform's main thread, so it should hand slow work off.
pub type EventHandler = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Hands a message (plugin, method, JSON payload) to the platform.
type Transport = Box<dyn Fn(&str, &str, &str) + Send + Sync>;

/// The most messages kept for a platform side that hasn't attached yet.
const MAX_PENDING: usize = 1024;

#[derive(Default)]
struct Channel {
    handlers: BTreeMap<String, Vec<EventHandler>>,
    pending: Vec<(String, String, String)>,
}

static CHANNEL: OnceLock<Mutex<Channel>> = OnceLock::new();
static TRANSPORT: OnceLock<Transport> = OnceLock::new();

fn channel() -> MutexGuard<'static, Channel> {
    CHANNEL
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Sends `plugin` the message `method` with `payload` as JSON.
pub fn send(plugin: &str, method: &str, payload: &impl serde::Serialize) {
    match serde_json::to_string(payload) {
        Ok(json) => send_json(plugin, method, &json),
        Err(e) => log::error!("hyperchad_platform: {plugin}.{method}: {e}"),
    }
}

/// Sends `plugin` the message `method` with a JSON payload.
pub fn send_json(plugin: &str, method: &str, payload: &str) {
    if let Some(transport) = TRANSPORT.get() {
        transport(plugin, method, payload);
        return;
    }
    let mut channel = channel();
    // The platform hasn't attached: keep the message for it.
    if TRANSPORT.get().is_none() {
        if channel.pending.len() == MAX_PENDING {
            channel.pending.remove(0);
        }
        channel
            .pending
            .push((plugin.to_owned(), method.to_owned(), payload.to_owned()));
        return;
    }
    drop(channel);
    send_json(plugin, method, payload);
}

/// The name the platform's plugin host answers to itself: messages to it are
/// about the app as a whole, and reach every plugin.
pub const HOST: &str = "hyperchad";

/// Tells every plugin the app now shows `page` (a path, with any query).
///
/// The renderer calls it when a navigation completes, so a plugin can act on
/// what the user is looking at (clear the notifications about it, say). Plugins
/// get it as `onPageShown` on Android and `pageShown(_:)` on iOS.
pub fn page_shown(page: &str) {
    send(HOST, "pageShown", &page);
}

/// Handles `plugin`'s events with `handler` (see [`EventHandler`]).
pub fn on_event(plugin: &str, handler: impl Fn(&str, &str) + Send + Sync + 'static) {
    channel()
        .handlers
        .entry(plugin.to_owned())
        .or_default()
        .push(Arc::new(handler));
}

/// Handles `plugin`'s events as `T`, an enum serde reads from
/// `{"event": name, "payload": …}`-shaped JSON (adjacently tagged, as
/// `#[serde(tag = "event", content = "payload")]`), with `handler`.
pub fn on_typed_event<T: serde::de::DeserializeOwned>(
    plugin: &str,
    handler: impl Fn(T) + Send + Sync + 'static,
) {
    let name = plugin.to_owned();
    on_event(plugin, move |event, payload| {
        let payload =
            serde_json::from_str::<serde_json::Value>(payload).unwrap_or(serde_json::Value::Null);
        let message = serde_json::json!({ "event": event, "payload": payload });
        match serde_json::from_value(message) {
            Ok(event) => handler(event),
            Err(e) => log::warn!("hyperchad_platform: {name}: unknown event {event}: {e}"),
        }
    });
}

/// Hands `plugin`'s event to its handlers: the platform side calls this.
pub fn emit(plugin: &str, event: &str, payload: &str) {
    let handlers = channel().handlers.get(plugin).cloned().unwrap_or_default();
    if handlers.is_empty() {
        log::debug!("hyperchad_platform: no handler for {plugin}.{event}");
    }
    for handler in handlers {
        handler(event, payload);
    }
}

/// Connects the platform side: messages go through `transport` from now on,
/// starting with those waiting for it. Only the first call counts.
pub fn attach(transport: impl Fn(&str, &str, &str) + Send + Sync + 'static) {
    let mut channel = channel();
    if TRANSPORT.set(Box::new(transport)).is_err() {
        return;
    }
    let pending = std::mem::take(&mut channel.pending);
    drop(channel);
    if let Some(transport) = TRANSPORT.get() {
        for (plugin, method, payload) in pending {
            transport(&plugin, &method, &payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    #[derive(serde::Deserialize, Debug, PartialEq)]
    #[serde(tag = "event", content = "payload", rename_all = "camelCase")]
    enum Command {
        Play,
        Seek(f64),
    }

    // The channel is process-wide, so one test walks it through its life.
    #[test]
    fn messages_wait_for_the_platform_and_events_reach_their_plugin() {
        super::send("media", "update", &serde_json::json!({ "playing": true }));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        super::attach(move |plugin, method, payload| {
            log.lock()
                .unwrap()
                .push(format!("{plugin}.{method} {payload}"));
        });
        super::send_json("media", "clear", "{}");
        super::page_shown("/games/42?zoom=2");
        assert_eq!(
            *sent.lock().unwrap(),
            [
                r#"media.update {"playing":true}"#,
                "media.clear {}",
                r#"hyperchad.pageShown "/games/42?zoom=2""#,
            ]
        );

        let received = Arc::new(Mutex::new(Vec::new()));
        let log = received.clone();
        super::on_typed_event::<Command>("media", move |command| {
            log.lock().unwrap().push(command);
        });
        super::emit("media", "play", "null");
        super::emit("media", "seek", "42.5");
        super::emit("media", "unknown", "null");
        super::emit("other", "play", "null");
        assert_eq!(
            *received.lock().unwrap(),
            [Command::Play, Command::Seek(42.5)]
        );
    }
}
