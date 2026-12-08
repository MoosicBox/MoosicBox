//! Repeatable input driver around the production context-only frame seam.

use eframe::egui;
#[cfg(test)]
use hyperchad_renderer_egui::feedback::FeedbackApp;
use hyperchad_renderer_egui::{font_metrics::EguiFontMetrics, layout::EguiCalc};
use hyperchad_transformer::{
    Container,
    layout::{
        Calc,
        calc::{Calculator, CalculatorDefaults},
    },
};

#[derive(Clone, Default)]
pub struct FixtureCalc(Option<egui::Context>);

impl EguiCalc for FixtureCalc {
    fn with_context(self, context: egui::Context) -> Self {
        Self(Some(context))
    }
}

impl Calc for FixtureCalc {
    fn calc(&self, container: &mut Container) -> bool {
        self.try_calc(container).expect("fixture checked layout")
    }

    fn try_calc(
        &self,
        container: &mut Container,
    ) -> Result<bool, hyperchad_transformer::layout::LayoutError> {
        let context = self
            .0
            .clone()
            .ok_or_else(|| hyperchad_transformer::layout::LayoutError {
                path: Vec::new(),
                kind: hyperchad_transformer::layout::LayoutErrorKind::CheckedLayoutUnsupported,
            })?;
        Calculator::new(
            EguiFontMetrics::new(context),
            CalculatorDefaults {
                font_size: 14.0,
                font_margin_top: 0.0,
                font_margin_bottom: 0.0,
                h1_font_size: 28.0,
                h1_font_margin_top: 0.0,
                h1_font_margin_bottom: 0.0,
                h2_font_size: 24.0,
                h2_font_margin_top: 0.0,
                h2_font_margin_bottom: 0.0,
                h3_font_size: 20.0,
                h3_font_margin_top: 0.0,
                h3_font_margin_bottom: 0.0,
                h4_font_size: 18.0,
                h4_font_margin_top: 0.0,
                h4_font_margin_bottom: 0.0,
                h5_font_size: 16.0,
                h5_font_margin_top: 0.0,
                h5_font_margin_bottom: 0.0,
                h6_font_size: 14.0,
                h6_font_margin_top: 0.0,
                h6_font_margin_bottom: 0.0,
                plain_headings: false,
                plain_lists: false,
            },
        )
        .with_scrollbar_size(hyperchad_renderer_egui::scrollbar::SCROLLBAR_GUTTER_WIDTH)
        .try_calc(container)
    }
}

#[cfg(test)]
pub struct Driver {
    pub app: FeedbackApp<FixtureCalc>,
    pub ctx: egui::Context,
    frame: u32,
}

#[cfg(test)]
impl Driver {
    pub fn new(view: Container) -> Self {
        Self {
            app: FeedbackApp::new(view, FixtureCalc::default()),
            ctx: egui::Context::default(),
            frame: 0,
        }
    }

    pub fn step(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(super::fixture::WIDTH, super::fixture::HEIGHT),
            )),
            time: Some(f64::from(self.frame) / 60.0),
            predicted_dt: 1.0 / 60.0,
            events,
            focused: true,
            ..Default::default()
        };
        self.frame += 1;
        let mut output = self.ctx.run_ui(input, |ui| self.app.frame_ui(ui));
        // Headless driver inspects shapes, not a GPU texture backend.
        output.textures_delta.clear();
        output
    }

    /// Drive a view with the real application router at `/`.
    pub fn with_router(view: Container, router: hyperchad_router::Router) -> Self {
        let mut driver = Self::new(view.clone());
        driver.app =
            FeedbackApp::new(view, FixtureCalc::default()).with_router(router, "/".to_owned());
        driver
    }

    pub fn settle(&mut self) {
        self.settle_on(&[
            super::fixture::BUTTON_ID,
            super::fixture::INPUT_ID,
            super::fixture::CHECKBOX_ID,
            super::fixture::LINK_ID,
        ]);
    }

    /// Step until the named elements have stable visible geometry.
    pub fn settle_on(&mut self, ids: &[&str]) {
        let required = ids.iter().copied().map(str::to_owned).collect::<Vec<_>>();
        for _ in 0..12 {
            self.step(vec![]);
            if self.app.ready(&self.ctx, &required) {
                return;
            }
        }
        panic!(
            "production fixture failed readiness: {:?}; diagnostics: {:?}",
            self.app.geometry(),
            self.app.take_diagnostics()
        );
    }

    /// Press and release one key in separate frames.
    pub fn key(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        for pressed in [true, false] {
            self.step(vec![egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers,
            }]);
        }
    }

    /// Step frames, giving background route handlers real time, until `done`.
    pub fn step_until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        for _ in 0..400 {
            self.step(vec![]);
            if done(self) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!(
            "timed out waiting for {what}; diagnostics: {:?}",
            self.app.take_diagnostics()
        );
    }

    pub fn click(&mut self, id: &str) {
        // A route response applied at the end of the last frame is projected
        // on the next one: give it a frame before giving up on the element.
        let mut rect = self.app.geometry().get(id).copied();
        for _ in 0..2 {
            if rect.is_some() {
                break;
            }
            self.step(vec![]);
            rect = self.app.geometry().get(id).copied();
        }
        let rect = rect.unwrap_or_else(|| panic!("missing semantic geometry {id}"));
        assert!(rect.is_finite() && rect.is_positive());
        let pos = rect.center();
        self.step(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.step(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
    }
}
