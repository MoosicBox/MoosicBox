//! The phone's media controls for a `HyperChad` app: Android's media
//! notification and lock screen, iOS's Now Playing (the lock screen and
//! Control Center).
//!
//! The app tells the controls what it plays with [`update`], sending only what
//! changed, and gets the controls' [`Command`]s through [`on_command`]. A
//! platform plugin (`hyperchad_platform`) does the rest: a Media3 session in a
//! foreground service on Android, which keeps playback going in the
//! background; `MPNowPlayingInfoCenter` and remote commands on iOS, with the
//! `audio` background mode. `hyperchad-app` adds both to apps that depend on
//! this crate.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use serde::{Deserialize, Serialize};

/// The plugin's name on the platform.
pub const PLUGIN: &str = "media_session";

/// An item in the queue.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    /// Unique among the queue's items.
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// The item's number on its album, if it has one.
    pub number: u32,
    /// Where its artwork can be fetched (`http(s)`), if it has any.
    pub artwork_url: Option<String>,
    /// In seconds.
    pub duration: f64,
}

/// What changed in what the app plays; each field left `None` stays as it was.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Update {
    pub playing: Option<bool>,
    /// The index of the playing item in the queue.
    pub position: Option<u32>,
    /// Where the playing item is, in seconds.
    pub seek: Option<f64>,
    /// From 0 to 1.
    pub volume: Option<f64>,
    /// The whole queue.
    pub queue: Option<Vec<Item>>,
}

/// A command from the media controls.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(tag = "event", content = "payload", rename_all = "camelCase")]
pub enum Command {
    Play,
    Pause,
    Next,
    Previous,
    /// To this position in the playing item, in seconds.
    Seek(f64),
}

/// Tells the media controls what changed.
pub fn update(update: &Update) {
    hyperchad_platform::send(PLUGIN, "update", update);
}

/// Hands the media controls' commands to `handler`, on the platform's main
/// thread: it should hand slow work off.
pub fn on_command(handler: impl Fn(Command) + Send + Sync + 'static) {
    hyperchad_platform::on_typed_event(PLUGIN, handler);
}

#[cfg(test)]
mod tests {
    use super::{Command, Item, Update};

    #[test]
    fn updates_and_commands_have_the_shapes_the_platform_plugins_read() {
        let update = Update {
            playing: Some(true),
            position: Some(1),
            queue: Some(vec![Item {
                id: "TRACK:1".to_owned(),
                title: "Tone".to_owned(),
                artwork_url: Some("http://x/cover".to_owned()),
                duration: 30.0,
                ..Item::default()
            }]),
            ..Update::default()
        };
        let json = serde_json::to_value(&update).unwrap();
        assert_eq!(json["queue"][0]["artworkUrl"], "http://x/cover");
        assert_eq!(json["position"], 1);
        assert!(json["seek"].is_null());

        let command: Command =
            serde_json::from_value(serde_json::json!({ "event": "seek", "payload": 12.5 }))
                .unwrap();
        assert_eq!(command, Command::Seek(12.5));
        let command: Command =
            serde_json::from_value(serde_json::json!({ "event": "previous", "payload": null }))
                .unwrap();
        assert_eq!(command, Command::Previous);
    }
}
