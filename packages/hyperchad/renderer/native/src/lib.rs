//! Toolkit-neutral runtime for native `HyperChad` renderers.
//!
//! A native renderer keeps one document on its UI thread, projects geometry from
//! `HyperChad`'s calculated layout, routes input through that geometry, runs actions
//! and completes route and form requests. None of that depends on how pixels are
//! drawn, so it lives here and each UI toolkit (egui today; Android and iOS hosts
//! next) supplies only painting, platform input and text measurement.
//!
//! Coordinates are logical points in [`emath`] types, which carry no GUI toolkit.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub use emath;

/// Persistent shared-handler action execution.
pub mod action_runtime;
/// What the app drew on each canvas, as steps toolkits replay.
pub mod canvas;
/// UI-owned document reconciliation and stable element identities.
pub mod document;
/// Persistent ordered event routing and native input contracts.
pub mod events;
#[cfg(all(feature = "ffi", unix))]
pub mod ffi;
#[doc(hidden)]
#[cfg(all(feature = "ffi", unix))]
pub use hyperchad_platform as __platform;
/// Captured form submissions and control value events.
pub mod forms;
/// Shared calculated geometry projection.
pub mod geometry;
/// The core loop a platform toolkit drives: protocol inputs in, frames out.
pub mod host;
/// Images an app ships itself, with SVGs rasterized for its toolkit.
#[cfg(feature = "app")]
pub mod images;
/// Scoped asynchronous route and form completion transport.
pub mod routing;
/// Nonblocking document command transport.
pub mod runtime;
/// The laid-out document described to a platform toolkit as protocol frames.
pub mod scene;
/// One app window for a platform host (Android, iOS).
#[cfg(all(feature = "app", unix))]
pub mod session;
/// The pipe a platform toolkit watches to know when to run a frame.
#[cfg(all(feature = "app", unix))]
pub mod wake;
