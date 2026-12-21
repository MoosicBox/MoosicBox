//! The iOS host for `HyperChad` apps.
//!
//! The app's routes, layout and actions run in Rust on the shared native runtime
//! (`hyperchad_renderer_native::session`); an iOS toolkit (the bundled `UIKit`
//! and `SwiftUI` toolkits, or Flutter) mirrors the result with real iOS views.
//! The two speak the native protocol through the runtime's C interface
//! (`hyperchad_renderer_native::ffi`), declared for Swift in
//! `toolkit/Sources/CHyperChad/include/hyperchad.h`, which an app's static
//! library exports with [`export_app!`]:
//!
//! ```rust,ignore
//! use hyperchad_renderer_ios::{AppConfig, AppEnvironment, AppRoutes};
//!
//! hyperchad_renderer_ios::export_app!(|_env: &AppEnvironment| AppConfig {
//!     routes: AppRoutes::Bundled(my_app::router()),
//!     initial_route: "/".to_owned(),
//!     background: None,
//!     live: None,
//!     responsive_triggers: std::collections::BTreeMap::new(),
//! });
//! ```
//!
//! The toolkit watches the session's wake descriptor on its frame thread, calls
//! `hyperchad_frame`, applies the returned frame to its views on the main thread
//! and passes user input back with `hyperchad_input` from any thread.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub use hyperchad_renderer_native::ffi::*;

/// Exports the C interface the iOS toolkits call (`hyperchad.h`) for the app
/// `$app` (an expression of type `impl FnOnce(&AppEnvironment) -> AppConfig`)
/// from the app's own static library.
#[macro_export]
macro_rules! export_app {
    ($app:expr) => {
        $crate::__export_ffi_app!($app);
    };
    ($app:expr, $setup:expr) => {
        $crate::__export_ffi_app!($app, $setup);
    };
}

#[doc(hidden)]
pub use hyperchad_renderer_native::export_ffi_app as __export_ffi_app;
