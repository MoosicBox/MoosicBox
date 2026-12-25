//! Notifications for a `HyperChad` app on Android and iOS: shown by the app
//! itself, or pushed to the phone by the app's server.
//!
//! The app shows a [`Notification`] with [`show`], in a [`Channel`] it
//! defines with [`define_channel`] (Android lets the user turn each channel
//! on and off; iOS ignores them). A notification can name one of the app's
//! pages, which its tap opens, whichever toolkit shows the app.
//!
//! Push is the server's half. [`register_push`] asks every push provider the
//! app has for its registration: Apple's push service on iOS, built in; on
//! Android, a provider plugin such as `hyperchad_notifications_fcm`
//! (Firebase Cloud Messaging). Each answers with an [`Event::Registered`]
//! naming the provider and an opaque token, which the app hands its server;
//! the server sends to it with the provider's backend (`hyperchad_push`). A
//! pushed message whose data has a `title` shows as a notification even when
//! the app isn't running; its `body`, `page`, `channel`, `id` and `group` say
//! the rest (see [`Notification`]). The app gets every pushed message that
//! arrives while it runs as an [`Event::Message`].
//!
//! A notification goes away once it has done its job: when the user taps it,
//! when the app shows the page it opens, however the user got there (see
//! [`clear_on_page_shown`]), and when the server pushes a message whose data
//! has [`CLEAR`] with its id, a silent one that shows nothing: for when the
//! user acted on it somewhere else.
//!
//! [`on_event`] hands the app its events: permission answers, registrations,
//! pushed messages and taps on notifications, including the tap that started
//! the app.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The plugin's name on the platform.
pub const PLUGIN: &str = "notifications";

/// How much a channel's notifications interrupt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Importance {
    /// Only in the notification shade, collapsed.
    Min,
    /// In the shade and the status bar, silently.
    Low,
    /// With the phone's notification sound.
    #[default]
    Default,
    /// With a sound, and peeking onto the screen.
    High,
}

/// A kind of notification the user can turn on and off (an Android
/// notification channel).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    /// The id notifications name it by.
    pub id: String,
    /// What the user sees in the app's notification settings.
    pub name: String,
    pub description: Option<String>,
    pub importance: Importance,
}

/// A notification to show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    /// Showing another notification with the same id replaces it, and
    /// [`cancel`] takes it away.
    pub id: String,
    pub title: String,
    pub body: Option<String>,
    /// The app's page its tap opens (a path, such as `/games/42`); without
    /// one, the tap just opens the app.
    pub page: Option<String>,
    /// Its [`Channel`]'s id; without one, the plugin's own `default` channel.
    pub channel: Option<String>,
    /// Notifications in the same group are shown together.
    pub group: Option<String>,
    /// Anything the app wants back with [`Event::Opened`].
    pub data: BTreeMap<String, String>,
}

/// A push provider's registration of this device: what the app's server
/// sends to.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Registration {
    /// The provider, as the server's backends name it: `fcm`, `apns`, …
    pub provider: String,
    /// The device's address with the provider; opaque to the app.
    pub token: String,
}

/// A pushed message that arrived while the app ran.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Message {
    pub provider: String,
    pub data: BTreeMap<String, String>,
}

/// Something the notifications told the app.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "event", content = "payload", rename_all = "camelCase")]
pub enum Event {
    /// Whether the app may show notifications, after [`request_permission`]
    /// (and whenever the answer changes).
    #[serde(rename_all = "camelCase")]
    Permission { granted: bool },
    /// A push provider registered the device (again: tokens change, and the
    /// server should keep only the latest).
    Registered(Registration),
    /// A push provider couldn't register the device.
    #[serde(rename_all = "camelCase")]
    RegistrationFailed { provider: String, error: String },
    /// A pushed message arrived while the app ran.
    Message(Message),
    /// The user tapped a notification. Its page, if it named one, is already
    /// open.
    #[serde(rename_all = "camelCase")]
    Opened {
        id: Option<String>,
        page: Option<String>,
        #[serde(default)]
        data: BTreeMap<String, String>,
    },
}

/// Defines `channel`, or updates its name and description. Define channels
/// before showing notifications in them.
pub fn define_channel(channel: &Channel) {
    hyperchad_platform::send(PLUGIN, "defineChannel", channel);
}

/// Shows `notification`, replacing any with its id.
pub fn show(notification: &Notification) {
    hyperchad_platform::send(PLUGIN, "show", notification);
}

/// Takes away the notification `id`.
pub fn cancel(id: &str) {
    hyperchad_platform::send(PLUGIN, "cancel", &id);
}

/// Takes away all of the app's notifications.
pub fn cancel_all() {
    hyperchad_platform::send(PLUGIN, "cancelAll", &());
}

/// Asks the user to let the app show notifications, if it hasn't been
/// answered; [`Event::Permission`] says how it went.
pub fn request_permission() {
    hyperchad_platform::send(PLUGIN, "requestPermission", &());
}

/// Whether a notification shows while the app is open (default: yes). An app
/// whose pages already show what its notifications say can turn it off; its
/// [`Event::Message`]s still arrive.
pub fn show_while_open(show: bool) {
    hyperchad_platform::send(PLUGIN, "showWhileOpen", &show);
}

/// Whether showing a page clears the notifications that open it (default:
/// yes): once the user looks at the game a notification is about, say, it has
/// done its job, however they got there.
pub fn clear_on_page_shown(clear: bool) {
    hyperchad_platform::send(PLUGIN, "clearOnPageShown", &clear);
}

/// The data key of a pushed message that clears a notification instead of
/// showing one; its value is the notification's id.
///
/// A server sends one when a notification no longer applies (the user acted
/// on it somewhere else); `hyperchad_push::Message::clear` builds it.
pub const CLEAR: &str = "clear";

/// Asks every push provider to register the device: each answers with
/// [`Event::Registered`] or [`Event::RegistrationFailed`].
pub fn register_push() {
    hyperchad_platform::send(PLUGIN, "registerPush", &());
}

/// Asks every push provider to forget the device (when the user signs out,
/// say).
pub fn unregister_push() {
    hyperchad_platform::send(PLUGIN, "unregisterPush", &());
}

/// Hands the notifications' events to `handler`, on the platform's main
/// thread: it should hand slow work off. Events from before the first
/// handler (the tap that started the app) wait for it.
pub fn on_event(handler: impl Fn(Event) + Send + Sync + 'static) {
    hyperchad_platform::on_typed_event(PLUGIN, handler);
    hyperchad_platform::send(PLUGIN, "listen", &());
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Channel, Event, Importance, Notification, Registration};

    #[test]
    fn notifications_and_channels_have_the_shapes_the_platform_plugins_read() {
        let notification = Notification {
            id: "game-42".to_owned(),
            title: "Your turn".to_owned(),
            page: Some("/games/42".to_owned()),
            channel: Some("turns".to_owned()),
            data: BTreeMap::from([("game".to_owned(), "42".to_owned())]),
            ..Notification::default()
        };
        let json = serde_json::to_value(&notification).unwrap();
        assert_eq!(json["page"], "/games/42");
        assert_eq!(json["channel"], "turns");
        assert_eq!(json["data"]["game"], "42");
        assert!(json["body"].is_null());

        let channel = Channel {
            id: "turns".to_owned(),
            name: "Turns".to_owned(),
            importance: Importance::High,
            ..Channel::default()
        };
        assert_eq!(
            serde_json::to_value(&channel).unwrap()["importance"],
            "high"
        );
    }

    #[test]
    fn events_read_what_the_platform_plugins_send() {
        let event: Event = serde_json::from_value(serde_json::json!({
            "event": "registered",
            "payload": { "provider": "fcm", "token": "abc" },
        }))
        .unwrap();
        assert_eq!(
            event,
            Event::Registered(Registration {
                provider: "fcm".to_owned(),
                token: "abc".to_owned()
            })
        );

        let event: Event = serde_json::from_value(serde_json::json!({
            "event": "opened",
            "payload": { "id": "game-42", "page": "/games/42" },
        }))
        .unwrap();
        assert_eq!(
            event,
            Event::Opened {
                id: Some("game-42".to_owned()),
                page: Some("/games/42".to_owned()),
                data: BTreeMap::new()
            }
        );

        let event: Event = serde_json::from_value(serde_json::json!({
            "event": "permission",
            "payload": { "granted": false },
        }))
        .unwrap();
        assert_eq!(event, Event::Permission { granted: false });
    }
}
