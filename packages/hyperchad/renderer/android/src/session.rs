//! One app window: the shared native session, measuring text with Android's
//! own text layout.

use hyperchad_renderer_native::session::MOBILE_CALCULATOR_DEFAULTS;
pub use hyperchad_renderer_native::session::{AppConfig, AppRoutes, InputQueue};
use hyperchad_transformer::layout::calc::{Calculator, CalculatorDefaults};

use crate::text::AndroidFontMetrics;

/// The browser's text and heading defaults, in density-independent pixels.
pub const ANDROID_CALCULATOR_DEFAULTS: CalculatorDefaults = MOBILE_CALCULATOR_DEFAULTS;

/// An Android app window.
pub type Session = hyperchad_renderer_native::session::Session<AndroidFontMetrics>;

/// Starts `app`, measuring text with `metrics`.
///
/// # Errors
///
/// * If the wake pipe, route coordinator or async runtime cannot be created
pub fn start(app: AppConfig, metrics: AndroidFontMetrics) -> Result<Session, String> {
    // Android's scrollbars overlay the content, so they reserve no gutter.
    Session::new(
        app,
        Calculator::new(metrics, ANDROID_CALCULATOR_DEFAULTS).with_scrollbar_size(0.0),
    )
}
