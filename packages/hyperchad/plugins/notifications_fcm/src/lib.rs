//! Firebase Cloud Messaging as a push provider for `hyperchad_notifications`,
//! on Android.
//!
//! Depending on the crate is all an app does in Rust: `hyperchad-app` puts
//! its Kotlin in the app, where it registers with the notifications plugin,
//! so [`hyperchad_notifications::register_push`] registers the device with
//! Firebase and [`hyperchad_notifications::Event::Registered`] brings the
//! token, under the provider [`PROVIDER`]. The app's server sends to it with
//! `hyperchad_push`'s FCM backend.
//!
//! The app gives Firebase its project in its manifest's
//! `[package.metadata.hyperchad.app.android.strings]`, the values from the
//! Firebase console's Android app (or its `google-services.json`):
//! `google_app_id`, `gcm_defaultSenderId`, `google_api_key` and `project_id`.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub use hyperchad_notifications;

/// The provider's name in registrations, as `hyperchad_push` knows it.
pub const PROVIDER: &str = "fcm";
