//! Egui-based renderer for `HyperChad` applications.
//!
//! This crate provides desktop rendering capabilities for `HyperChad` using the egui framework.
//! It implements the `hyperchad_renderer::Renderer` trait to render `HyperChad` UI elements
//! as native desktop applications through egui's immediate mode GUI system.
//!
//! # Features
//!
//! One native backend owns document and interaction state on the UI thread;
//! asynchronous producers submit ordered commands without blocking frames.
//!
//! * **wgpu** - Render with Wgpu (enabled by default). Without it, eframe's
//!   always-compiled Glow (OpenGL) renderer is used.
//! * **wayland** - Enable Wayland support on Linux
//! * **x11** - Enable X11 support on Linux
//! * **profiling**, **profiling-puffin**, **profiling-tracing**,
//!   **profiling-tracy** - Emit `profiling` scopes for each frame, layout pass
//!   and document update, and mark frame boundaries, with the chosen backend
//! * **feedback** - Native screenshot capture and observation for tests
//!
//! # Example
//!
//! Open a native window. Actions and resizes arrive on the receivers;
//! `hyperchad_app`'s `AppBuilder::build_default_egui` wires all of this for you,
//! and `hyperchad_app::renderer::egui::EguiCalculator` is a ready-made calculator.
//!
//! ```rust,no_run
//! use std::sync::Arc;
//!
//! use hyperchad_renderer::{Renderer as _, ToRenderRunner as _};
//! use hyperchad_renderer_egui::{EguiRenderer, layout::EguiCalc};
//! use hyperchad_router::{ClientInfo, Router};
//!
//! type BoxError = Box<dyn std::error::Error + Send>;
//!
//! fn open_window<C: EguiCalc + Clone + Send + Sync + 'static>(
//!     router: Router,
//!     calculator: C,
//! ) -> Result<(), BoxError> {
//!     let runtime = switchy_async::Builder::new()
//!         .build()
//!         .map_err(|error| Box::new(error) as BoxError)?;
//!     let (action_tx, _action_rx) = flume::unbounded();
//!     let (resize_tx, _resize_rx) = flume::unbounded();
//!
//!     let mut renderer = EguiRenderer::new(
//!         router,
//!         action_tx,
//!         resize_tx,
//!         Arc::new(ClientInfo::default()),
//!         calculator,
//!     );
//!     runtime.block_on(renderer.init(
//!         800.0,
//!         600.0,
//!         None,
//!         None,
//!         None,
//!         Some("My App"),
//!         None,
//!         None,
//!     ))?;
//!
//!     // Blocks until the window closes.
//!     renderer.to_runner(runtime.handle())?.run()
//! }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

/// The native document renderer and its event-loop runner.
pub use backend::{EguiRenderRunner, EguiRenderer};

/// Font metrics utilities for text measurement.
///
/// This module provides egui-specific implementations of font metrics,
/// enabling text measurement and layout calculations using egui's font system.
pub mod font_metrics;

/// Immutable font registry and shared measurement/painting resolver.
pub mod text_layout;

/// Layout calculation traits and utilities.
///
/// This module provides the `EguiCalc` trait that extends the base layout
/// calculation trait with egui-specific context handling for layout calculations.
pub mod layout;

pub use eframe;

/// Running on Android, in a `GameActivity`.
#[cfg(all(feature = "android", target_os = "android"))]
pub mod android;
/// Soft keyboard text as egui events.
#[cfg(any(test, all(feature = "android", target_os = "android")))]
mod keyboard;

/// The toolkit-neutral native runtime: document, events, actions, geometry,
/// routing and command transport.
pub use hyperchad_renderer_native::{action_runtime, document, events, geometry, routing, runtime};

/// UI-owned document frame core and canonical native renderer.
pub mod backend;
/// Retained canvas command application and painting.
pub mod canvas;
/// Generation-checked image resource state and worker completions.
pub mod resources;
/// Scrollbars: geometry, paint, thumb dragging and keyboard scrolling.
pub mod scrollbar;
/// Projected native widgets and state adapters.
pub mod widgets;

/// Production frame host and opt-in screenshot inspection.
pub mod feedback;

/// Opt-in native observation and correlated screenshot protocol.
#[cfg(feature = "feedback")]
pub mod interaction;

#[cfg(test)]
mod facade_tests {
    #[test]
    fn canonical_root_types_are_backend_types() {
        use std::any::TypeId;

        assert_eq!(
            TypeId::of::<crate::EguiRenderer<()>>(),
            TypeId::of::<crate::backend::EguiRenderer<()>>()
        );
        assert_eq!(
            TypeId::of::<crate::EguiRenderRunner<()>>(),
            TypeId::of::<crate::backend::EguiRenderRunner<()>>()
        );
    }
}
