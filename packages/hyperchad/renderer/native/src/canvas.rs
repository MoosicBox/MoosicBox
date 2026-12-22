//! What the app drew on each canvas, kept as the steps toolkits replay.
//!
//! An app draws on a canvas by sending updates (`render_canvas`): steps that
//! add to what's there. The host keeps each canvas's steps since it was last
//! cleared, and drops steps that later ones hide entirely (drawing erased or
//! painted over), so a canvas an app keeps drawing on doesn't keep growing.

use std::collections::BTreeMap;

use hyperchad_renderer::canvas::{CanvasAction, CanvasUpdate, Pos};
use hyperchad_renderer_native_protocol::{CanvasOp, Color};

/// The most steps kept for one canvas: past this, the oldest go.
const MAX_STEPS: usize = 16_384;

/// The steps of every canvas, by its element id.
#[derive(Debug, Default)]
pub struct Canvases {
    canvases: BTreeMap<String, Canvas>,
}

impl Canvases {
    /// Adds `update`'s steps to its canvas.
    pub fn apply(&mut self, update: &CanvasUpdate) {
        let canvas = self.canvases.entry(update.target.clone()).or_default();
        for action in &update.canvas_actions {
            canvas.apply(action);
        }
    }

    /// The steps to draw the canvas `id`, if the app drew on it.
    #[must_use]
    pub fn ops(&self, id: &str) -> Option<Vec<CanvasOp>> {
        self.canvases
            .get(id)
            .map(|canvas| canvas.steps.iter().map(|step| step.op).collect())
    }
}

#[derive(Clone, Copy, Debug)]
struct Step {
    op: CanvasOp,
    /// What a drawing step covers (min x, min y, max x, max y); none for the
    /// stroke's width and color.
    bounds: Option<[f32; 4]>,
}

#[derive(Debug, Default)]
struct Canvas {
    steps: Vec<Step>,
    width: Option<f32>,
    color: Option<Color>,
}

fn bounds(a: Pos, b: Pos, grow: f32) -> [f32; 4] {
    [
        a.0.min(b.0) - grow,
        a.1.min(b.1) - grow,
        a.0.max(b.0) + grow,
        a.1.max(b.1) + grow,
    ]
}

const fn inside(inner: [f32; 4], outer: [f32; 4]) -> bool {
    inner[0] >= outer[0] && inner[1] >= outer[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

fn finite(points: [f32; 4]) -> bool {
    points.into_iter().all(f32::is_finite)
}

impl Canvas {
    fn apply(&mut self, action: &CanvasAction) {
        match *action {
            CanvasAction::StrokeSize(width) => {
                if width.is_finite() && width > 0.0 {
                    self.width = Some(width);
                    self.push(CanvasOp::StrokeWidth(width), None);
                }
            }
            CanvasAction::StrokeColor(color) => {
                let color = Color {
                    r: color.r,
                    g: color.g,
                    b: color.b,
                    a: color.a.unwrap_or(255),
                };
                self.color = Some(color);
                self.push(CanvasOp::StrokeColor(color), None);
            }
            CanvasAction::Clear => {
                // What's drawn goes; how the next drawing looks stays.
                self.steps.clear();
                if let Some(width) = self.width {
                    self.push(CanvasOp::StrokeWidth(width), None);
                }
                if let Some(color) = self.color {
                    self.push(CanvasOp::StrokeColor(color), None);
                }
            }
            CanvasAction::Line(a, b) => {
                if finite([a.0, a.1, b.0, b.1]) {
                    let width = self.width.unwrap_or(1.0);
                    self.push(
                        CanvasOp::Line([a.0, a.1], [b.0, b.1]),
                        Some(bounds(a, b, width / 2.0)),
                    );
                }
            }
            CanvasAction::FillRect(a, b) => {
                if finite([a.0, a.1, b.0, b.1]) {
                    let area = bounds(a, b, 0.0);
                    // An opaque fill hides whatever it covers.
                    if self.color.is_none_or(|color| color.a == 255) {
                        self.hide(area);
                    }
                    self.push(CanvasOp::FillRect([a.0, a.1], [b.0, b.1]), Some(area));
                }
            }
            CanvasAction::ClearRect(a, b) => {
                if finite([a.0, a.1, b.0, b.1]) {
                    let area = bounds(a, b, 0.0);
                    self.hide(area);
                    self.push(CanvasOp::ClearRect([a.0, a.1], [b.0, b.1]), Some(area));
                }
            }
        }
    }

    fn push(&mut self, op: CanvasOp, bounds: Option<[f32; 4]>) {
        self.steps.push(Step { op, bounds });
        if self.steps.len() > MAX_STEPS {
            let excess = self.steps.len() - MAX_STEPS;
            self.steps.drain(..excess);
        }
    }

    /// Drops the drawing steps entirely inside `area`, which a step about to
    /// be added erases or paints over, and the width and color steps nothing
    /// is drawn with any more.
    fn hide(&mut self, area: [f32; 4]) {
        self.steps
            .retain(|step| step.bounds.is_none_or(|bounds| !inside(bounds, area)));
        // From the end back: a width or color step is unused when another of
        // its kind comes before the next drawing step. The last of each kind
        // stays: it's how the next drawing looks.
        let mut width_set = false;
        let mut color_set = false;
        let mut keep = vec![true; self.steps.len()];
        for (index, step) in self.steps.iter().enumerate().rev() {
            match step.op {
                CanvasOp::StrokeWidth(_) => {
                    keep[index] = !width_set;
                    width_set = true;
                }
                CanvasOp::StrokeColor(_) => {
                    keep[index] = !color_set;
                    color_set = true;
                }
                CanvasOp::Line(..) => {
                    width_set = false;
                    color_set = false;
                }
                // Fills use the color; erasing uses neither.
                CanvasOp::FillRect(..) => color_set = false,
                CanvasOp::ClearRect(..) => {}
            }
        }
        let mut keep = keep.into_iter();
        self.steps.retain(|_| keep.next().unwrap_or(true));
    }
}

#[cfg(test)]
mod tests {
    use hyperchad_renderer::canvas::{CanvasAction, CanvasUpdate, Pos};
    use hyperchad_renderer_native_protocol::{CanvasOp, Color};

    use super::Canvases;

    fn update(actions: Vec<CanvasAction>) -> CanvasUpdate {
        CanvasUpdate {
            target: "viz".to_owned(),
            canvas_actions: actions,
        }
    }

    const WHITE: Color = Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };

    #[test]
    fn steps_add_up_until_the_canvas_is_cleared() {
        let mut canvases = Canvases::default();
        canvases.apply(&update(vec![
            CanvasAction::StrokeColor(hyperchad_color::Color::WHITE),
            CanvasAction::FillRect(Pos(0.0, 0.0), Pos(2.0, 2.0)),
        ]));
        canvases.apply(&update(vec![CanvasAction::Line(
            Pos(0.0, 5.0),
            Pos(9.0, 5.0),
        )]));
        assert_eq!(
            canvases.ops("viz").unwrap(),
            vec![
                CanvasOp::StrokeColor(WHITE),
                CanvasOp::FillRect([0.0, 0.0], [2.0, 2.0]),
                CanvasOp::Line([0.0, 5.0], [9.0, 5.0]),
            ]
        );

        // The color outlives the clear.
        canvases.apply(&update(vec![CanvasAction::Clear]));
        assert_eq!(
            canvases.ops("viz").unwrap(),
            vec![CanvasOp::StrokeColor(WHITE)]
        );
        assert!(canvases.ops("other").is_none());
    }

    #[test]
    fn drawing_erased_or_painted_over_is_dropped() {
        let mut canvases = Canvases::default();
        canvases.apply(&update(vec![
            CanvasAction::StrokeColor(hyperchad_color::Color::WHITE),
            CanvasAction::FillRect(Pos(0.0, 0.0), Pos(2.0, 10.0)),
            CanvasAction::FillRect(Pos(3.0, 0.0), Pos(5.0, 10.0)),
            CanvasAction::FillRect(Pos(6.0, 0.0), Pos(8.0, 10.0)),
        ]));
        // A cursor sweeping right: erase around it, then repaint the bars.
        for _ in 0..100 {
            canvases.apply(&update(vec![
                CanvasAction::ClearRect(Pos(2.5, 0.0), Pos(8.5, 10.0)),
                CanvasAction::StrokeColor(hyperchad_color::Color::WHITE),
                CanvasAction::FillRect(Pos(3.0, 0.0), Pos(5.0, 10.0)),
                CanvasAction::FillRect(Pos(6.0, 0.0), Pos(8.0, 10.0)),
            ]));
        }
        assert_eq!(
            canvases.ops("viz").unwrap(),
            vec![
                CanvasOp::StrokeColor(WHITE),
                CanvasOp::FillRect([0.0, 0.0], [2.0, 10.0]),
                CanvasOp::ClearRect([2.5, 0.0], [8.5, 10.0]),
                CanvasOp::StrokeColor(WHITE),
                CanvasOp::FillRect([3.0, 0.0], [5.0, 10.0]),
                CanvasOp::FillRect([6.0, 0.0], [8.0, 10.0]),
            ]
        );
    }

    #[test]
    fn drawing_partly_erased_stays() {
        let mut canvases = Canvases::default();
        canvases.apply(&update(vec![
            CanvasAction::FillRect(Pos(0.0, 0.0), Pos(4.0, 4.0)),
            CanvasAction::ClearRect(Pos(2.0, 0.0), Pos(9.0, 9.0)),
        ]));
        assert_eq!(canvases.ops("viz").unwrap().len(), 2);
    }

    #[test]
    fn a_translucent_fill_hides_nothing() {
        let mut canvases = Canvases::default();
        canvases.apply(&update(vec![
            CanvasAction::FillRect(Pos(0.0, 0.0), Pos(4.0, 4.0)),
            CanvasAction::StrokeColor(hyperchad_color::Color {
                r: 0,
                g: 0,
                b: 0,
                a: Some(128),
            }),
            CanvasAction::FillRect(Pos(0.0, 0.0), Pos(9.0, 9.0)),
        ]));
        assert_eq!(canvases.ops("viz").unwrap().len(), 3);
    }
}
