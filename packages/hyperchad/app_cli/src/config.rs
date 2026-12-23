//! What an app and its plugins declare in their `Cargo.toml`s.
//!
//! An app's crate declares the app under `[package.metadata.hyperchad.app]`;
//! a plugin's crate (or the app's own, for its own platform code) declares its
//! Kotlin and Swift under `[package.metadata.hyperchad.plugin]`.

use std::{collections::BTreeMap, path::PathBuf};

use serde::Deserialize;

/// `[package.metadata.hyperchad.app]`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct AppConfig {
    /// The name people see. Default: the crate's name.
    pub name: Option<String>,
    /// Android's application id and iOS's bundle id. Default: the crate's
    /// name as `com.example.<name>`.
    pub id: Option<String>,
    /// The icon, square and full-bleed: an SVG or PNG file (1024 pixels or
    /// more), relative to the crate.
    pub icon: Option<PathBuf>,
    /// Link schemes that open the app: `scheme://host/path?query` goes to the
    /// app's page `/host/path?query`.
    pub url_schemes: Vec<String>,
    /// Cargo features per toolkit (`android-egui = ["egui"]`).
    pub features: BTreeMap<String, Vec<String>>,
    pub android: AndroidConfig,
    pub ios: IosConfig,
}

/// When an Android app may use plain HTTP: `true`, `false` (the default) or
/// `"debug"` (only debug builds, for a development server on the host).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cleartext {
    #[default]
    Never,
    Always,
    Debug,
}

impl Cleartext {
    pub const fn allowed(self, release: bool) -> bool {
        match self {
            Self::Never => false,
            Self::Always => true,
            Self::Debug => !release,
        }
    }
}

impl<'de> Deserialize<'de> for Cleartext {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Flag(bool),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Flag(true) => Ok(Self::Always),
            Raw::Flag(false) => Ok(Self::Never),
            Raw::Text(text) if text == "debug" => Ok(Self::Debug),
            Raw::Text(text) => Err(serde::de::Error::custom(format!(
                "cleartext is true, false or \"debug\", not {text:?}"
            ))),
        }
    }
}

/// `[package.metadata.hyperchad.app.android]`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct AndroidConfig {
    /// The application id, if not the app's `id`.
    pub id: Option<String>,
    /// Default 26.
    pub min_sdk: Option<u32>,
    /// Default 36.
    pub target_sdk: Option<u32>,
    /// Beyond `INTERNET`, which every app has; plugins add their own.
    pub permissions: Vec<String>,
    pub cleartext: Cleartext,
    /// The window's theme before the app draws. Default: a dark Material theme
    /// without an action bar.
    pub theme: Option<String>,
    /// An adaptive icon: a foreground (an SVG or PNG on a 108-unit canvas,
    /// its middle 66 always shown) over a background color. Without it the
    /// launcher shows `icon` as is.
    pub adaptive_icon: Option<AdaptiveIcon>,
    /// The status bar's icon for the app's notifications (an SVG or PNG on a
    /// square canvas): Android draws only its shape, in white, so it should
    /// be a silhouette on a transparent background. Without it notifications
    /// show the launcher icon, as a square.
    pub notification_icon: Option<PathBuf>,
    /// String resources (`@string/<name>`), for libraries that read their
    /// configuration from them: Firebase's `google_app_id`, say.
    pub strings: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AdaptiveIcon {
    pub foreground: PathBuf,
    /// `#rrggbb`.
    pub background: String,
}

/// `[package.metadata.hyperchad.app.ios]`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct IosConfig {
    /// The bundle id, if not the app's `id`.
    pub id: Option<String>,
    /// The name under the home screen icon, if not the app's `name`.
    pub display_name: Option<String>,
    /// Default 16.0.
    pub min_version: Option<String>,
    /// `UIBackgroundModes`; plugins add their own.
    pub background_modes: Vec<String>,
    /// System frameworks the app's Rust uses; plugins add their own.
    pub frameworks: Vec<String>,
}

/// `[package.metadata.hyperchad.plugin]`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PluginConfig {
    /// The name the app's Rust addresses it by.
    pub name: String,
    pub android: Option<PluginAndroid>,
    pub ios: Option<PluginIos>,
}

/// A plugin's Kotlin: an Android library's `src/main` (`java/`,
/// `AndroidManifest.xml`, `res/`) under `source`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PluginAndroid {
    /// Relative to the crate.
    pub source: PathBuf,
    /// Its `com.hyperchad.platform.HyperChadPlugin`s, by class name.
    #[serde(default)]
    pub classes: Vec<String>,
    /// Maven coordinates it uses.
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// Other plugins whose Kotlin it uses, by name (a push provider uses the
    /// notifications plugin's, say). Their crates must be among the app's
    /// dependencies too.
    #[serde(default)]
    pub plugins: Vec<String>,
}

/// A plugin's Swift: the `.swift` files in `source`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PluginIos {
    /// Relative to the crate.
    pub source: PathBuf,
    /// Its `HyperChadPlugin`s, by class name.
    #[serde(default)]
    pub classes: Vec<String>,
    #[serde(default)]
    pub frameworks: Vec<String>,
    #[serde(default)]
    pub background_modes: Vec<String>,
}
