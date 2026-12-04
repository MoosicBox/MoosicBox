//! The spectrum visualizer's bars: how they follow the measured spectrum
//! from frame to frame, and how they're drawn on a canvas.
//!
//! Everything here is pure: [`Bars::frame`] takes the bars as they are, the
//! latest spectrum and the canvas size, and gives the canvas actions to draw
//! the next frame.

use hyperchad::renderer::{
    Color,
    canvas::{CanvasAction, Pos},
};

/// The fewest bars drawn, however narrow the canvas.
pub const MIN_BARS: usize = 16;
/// The most bars drawn, however wide the canvas.
pub const MAX_BARS: usize = 64;
/// The narrowest a bar with its gap may be, in canvas units.
const MIN_BAR_PITCH: f32 = 8.0;
/// How much of the way to a louder level a bar rises each frame.
const ATTACK: f32 = 0.6;
/// How far a bar falls each frame toward a quieter level (of the canvas
/// height).
const DECAY: f32 = 0.04;
/// How many frames a peak marker holds before it drops.
const PEAK_HOLD: u32 = 12;
/// How far a dropping peak marker falls each frame.
const PEAK_DECAY: f32 = 0.02;
/// The height of a peak marker, in canvas units.
const PEAK_HEIGHT: f32 = 2.0;
/// The height of a resting bar, in canvas units.
const IDLE_HEIGHT: f32 = 2.0;
/// The share of a bar's pitch left as the gap after it.
const GAP: f32 = 0.25;
/// Levels below this are silence.
const SILENT: f32 = 0.001;

/// The colours the bars are drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// The bars.
    pub bar: Color,
    /// The peak markers.
    pub peak: Color,
    /// The resting bars, when there's nothing to show.
    pub idle: Color,
}

/// A bar's peak marker.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Peak {
    level: f32,
    /// Frames left before it drops.
    hold: u32,
}

/// What was last drawn, so an unchanged frame isn't drawn again.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Drawn {
    Nothing,
    Idle { width: f32, height: f32 },
    Moving,
}

/// The visualizer's bars, each with its level (0 to 1) and peak marker.
#[derive(Debug, Clone)]
pub struct Bars {
    levels: Vec<f32>,
    peaks: Vec<Peak>,
    drawn: Drawn,
}

impl Default for Bars {
    fn default() -> Self {
        Self::new()
    }
}

impl Bars {
    /// No bars, nothing drawn yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            levels: vec![],
            peaks: vec![],
            drawn: Drawn::Nothing,
        }
    }

    /// Forgets what was drawn, so the next frame draws everything (for a
    /// canvas that was just shown again).
    pub const fn redraw(&mut self) {
        self.drawn = Drawn::Nothing;
    }

    /// Whether every bar and peak marker has come to rest.
    #[must_use]
    pub fn is_resting(&self) -> bool {
        self.levels.iter().all(|x| *x <= 0.0) && self.peaks.iter().all(|x| x.level <= 0.0)
    }

    /// Moves the bars one frame toward `spectrum` (band levels from 0 to 1,
    /// empty for silence) and gives the actions drawing them on a canvas
    /// `width` by `height`, or `None` when the canvas already shows them.
    pub fn frame(
        &mut self,
        spectrum: &[f32],
        width: f32,
        height: f32,
        palette: Palette,
    ) -> Option<Vec<CanvasAction>> {
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let count = bar_count(width);
        if self.levels.len() != count {
            self.levels = vec![0.0; count];
            self.peaks = vec![Peak::default(); count];
            self.drawn = Drawn::Nothing;
        }
        self.step(&resample(spectrum, count));

        if self.is_resting() {
            let idle = Drawn::Idle { width, height };
            if self.drawn == idle {
                return None;
            }
            self.drawn = idle;
            return Some(self.draw_idle(width, height, palette.idle));
        }
        self.drawn = Drawn::Moving;
        Some(self.draw(width, height, palette))
    }

    /// Moves each bar toward its `targets` level: quickly up, slowly down,
    /// its peak marker holding a while before it drops.
    fn step(&mut self, targets: &[f32]) {
        for ((level, peak), target) in self.levels.iter_mut().zip(&mut self.peaks).zip(targets) {
            let target = target.clamp(0.0, 1.0);
            *level = if target > *level {
                (target - *level).mul_add(ATTACK, *level)
            } else {
                (*level - DECAY).max(target)
            };
            if *level < SILENT {
                *level = 0.0;
            }

            if *level >= peak.level {
                *peak = Peak {
                    level: *level,
                    hold: PEAK_HOLD,
                };
            } else if peak.hold > 0 {
                peak.hold -= 1;
            } else {
                peak.level = (peak.level - PEAK_DECAY).max(*level);
                if peak.level < SILENT {
                    peak.level = 0.0;
                }
            }
        }
    }

    /// The left and right edges of each bar.
    fn columns(&self, width: f32) -> impl Iterator<Item = (f32, f32)> {
        #[allow(clippy::cast_precision_loss)]
        let pitch = width / self.levels.len() as f32;
        let gap = (pitch * GAP).max(1.0).min(pitch / 2.0);
        (0..self.levels.len()).map(move |i| {
            #[allow(clippy::cast_precision_loss)]
            let left = i as f32 * pitch;
            (left, left + pitch - gap)
        })
    }

    fn draw(&self, width: f32, height: f32, palette: Palette) -> Vec<CanvasAction> {
        let mut actions = Vec::with_capacity(self.levels.len() * 2 + 3);
        actions.push(CanvasAction::Clear);

        actions.push(CanvasAction::StrokeColor(palette.bar));
        for ((left, right), level) in self.columns(width).zip(&self.levels) {
            if *level > 0.0 {
                let top = top(*level, height);
                actions.push(CanvasAction::FillRect(Pos(left, top), Pos(right, height)));
            }
        }

        actions.push(CanvasAction::StrokeColor(palette.peak));
        for ((left, right), peak) in self.columns(width).zip(&self.peaks) {
            if peak.level > 0.0 {
                let top = top(peak.level, height).min(height - PEAK_HEIGHT);
                actions.push(CanvasAction::FillRect(
                    Pos(left, top),
                    Pos(right, top + PEAK_HEIGHT),
                ));
            }
        }
        actions
    }

    fn draw_idle(&self, width: f32, height: f32, color: Color) -> Vec<CanvasAction> {
        let top = height - IDLE_HEIGHT.min(height);
        std::iter::once(CanvasAction::Clear)
            .chain(std::iter::once(CanvasAction::StrokeColor(color)))
            .chain(
                self.columns(width).map(|(left, right)| {
                    CanvasAction::FillRect(Pos(left, top), Pos(right, height))
                }),
            )
            .collect()
    }
}

/// The top of a bar at `level` on a canvas `height` high.
fn top(level: f32, height: f32) -> f32 {
    level.mul_add(-height, height)
}

/// How many bars fit a canvas `width` wide.
#[must_use]
pub fn bar_count(width: f32) -> usize {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let fits = (width / MIN_BAR_PITCH).floor().max(0.0) as usize;
    fits.clamp(MIN_BARS, MAX_BARS)
}

/// `spectrum`'s bands merged or spread into `count` bars, each the loudest
/// of the bands it covers.
#[must_use]
pub fn resample(spectrum: &[f32], count: usize) -> Vec<f32> {
    if spectrum.is_empty() {
        return vec![0.0; count];
    }
    let bands = spectrum.len();
    (0..count)
        .map(|bar| {
            let start = bar * bands / count;
            let end = ((bar + 1) * bands / count).max(start + 1).min(bands);
            spectrum[start..end].iter().copied().fold(0.0, f32::max)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PALETTE: Palette = Palette {
        bar: Color {
            r: 0x88,
            g: 0xaa,
            b: 0xff,
            a: None,
        },
        peak: Color::WHITE,
        idle: Color::BLACK,
    };

    /// The filled rectangles drawn after `color` was chosen.
    fn rects_in(actions: &[CanvasAction], color: Color) -> Vec<(Pos, Pos)> {
        let mut current = None;
        let mut rects = vec![];
        for action in actions {
            match action {
                CanvasAction::StrokeColor(c) => current = Some(*c),
                CanvasAction::FillRect(from, to) if current == Some(color) => {
                    rects.push((*from, *to));
                }
                _ => {}
            }
        }
        rects
    }

    fn bars_at(levels: &[f32]) -> Bars {
        Bars {
            levels: levels.to_vec(),
            peaks: levels
                .iter()
                .map(|level| Peak {
                    level: *level,
                    hold: PEAK_HOLD,
                })
                .collect(),
            drawn: Drawn::Moving,
        }
    }

    #[test]
    fn bars_fit_the_canvas_within_limits() {
        assert_eq!(bar_count(0.0), MIN_BARS);
        assert_eq!(bar_count(200.0), 25);
        assert_eq!(bar_count(10_000.0), MAX_BARS);
    }

    #[test]
    fn more_bands_than_bars_keep_the_loudest() {
        assert_eq!(
            resample(&[0.1, 0.5, 0.3, 0.2, 0.9, 0.0], 3),
            vec![0.5, 0.3, 0.9]
        );
    }

    #[test]
    fn fewer_bands_than_bars_spread_out() {
        assert_eq!(resample(&[0.2, 0.8], 4), vec![0.2, 0.2, 0.8, 0.8]);
    }

    #[test]
    fn no_spectrum_is_silence() {
        assert_eq!(resample(&[], 3), vec![0.0; 3]);
    }

    #[test]
    fn bars_rise_quickly_toward_a_louder_level() {
        let mut bars = bars_at(&[0.0]);
        bars.step(&[1.0]);
        assert!((bars.levels[0] - ATTACK).abs() < 1e-6);
        bars.step(&[1.0]);
        assert!(bars.levels[0] > ATTACK && bars.levels[0] < 1.0);
    }

    #[test]
    fn bars_fall_slowly_toward_a_quieter_level() {
        let mut bars = bars_at(&[1.0]);
        bars.step(&[0.0]);
        assert!((bars.levels[0] - (1.0 - DECAY)).abs() < 1e-6);

        // Never below the level they fall toward
        let mut bars = bars_at(&[0.5]);
        bars.step(&[0.49]);
        assert!((bars.levels[0] - 0.49).abs() < 1e-6);
    }

    #[test]
    fn peaks_hold_then_drop() {
        let mut bars = bars_at(&[0.8]);
        for _ in 0..PEAK_HOLD {
            bars.step(&[0.0]);
            assert!((bars.peaks[0].level - 0.8).abs() < 1e-6, "held");
        }
        bars.step(&[0.0]);
        assert!((bars.peaks[0].level - (0.8 - PEAK_DECAY)).abs() < 1e-6);
        assert!(bars.peaks[0].level >= bars.levels[0]);
    }

    #[test]
    fn a_louder_level_lifts_the_peak_and_holds_it_again() {
        let mut bars = bars_at(&[0.2]);
        bars.peaks[0].hold = 0;
        bars.step(&[1.0]);
        assert!((bars.peaks[0].level - bars.levels[0]).abs() < 1e-6);
        assert_eq!(bars.peaks[0].hold, PEAK_HOLD);
    }

    #[test]
    fn silence_comes_to_rest() {
        let mut bars = bars_at(&[1.0, 0.5]);
        for _ in 0..200 {
            bars.step(&[]);
            bars.step(&[0.0, 0.0]);
        }
        assert!(bars.is_resting());
    }

    #[test]
    fn a_frame_draws_bars_from_the_bottom_and_peaks_above_them() {
        let mut bars = Bars::new();
        let width = 160.0;
        let height = 96.0;
        let actions = bars.frame(&[1.0; 20], width, height, PALETTE).unwrap();

        assert!(matches!(actions[0], CanvasAction::Clear));
        let count = bar_count(width);
        let rects = rects_in(&actions, PALETTE.bar);
        assert_eq!(rects.len(), count);
        for (from, to) in &rects {
            assert!((to.1 - height).abs() < 1e-6, "bars stand on the bottom");
            assert!((from.1 - top(ATTACK, height)).abs() < 1e-3);
            assert!(from.0 >= 0.0 && to.0 <= width && to.0 > from.0);
        }
        let peaks = rects_in(&actions, PALETTE.peak);
        assert_eq!(peaks.len(), count);
        for ((bar, _), (peak_top, peak_bottom)) in rects.iter().zip(&peaks) {
            assert!((peak_bottom.1 - peak_top.1 - PEAK_HEIGHT).abs() < 1e-6);
            assert!(peak_top.1 <= bar.1 + 1e-6, "peaks sit on their bars");
        }
    }

    #[test]
    fn bars_are_spread_over_the_whole_width_with_gaps() {
        let mut bars = Bars::new();
        let actions = bars.frame(&[0.5; 64], 512.0, 96.0, PALETTE).unwrap();
        let rects = rects_in(&actions, PALETTE.bar);
        assert_eq!(rects.len(), MAX_BARS);
        for pair in rects.windows(2) {
            assert!(pair[1].0.0 > pair[0].1.0, "a gap between bars");
        }
        assert!(rects.last().unwrap().1.0 <= 512.0);
        assert!(rects.last().unwrap().1.0 > 500.0);
    }

    #[test]
    fn silence_draws_resting_bars_once() {
        let mut bars = Bars::new();
        let actions = bars.frame(&[], 160.0, 96.0, PALETTE).unwrap();
        let rests = rects_in(&actions, PALETTE.idle);
        assert_eq!(rests.len(), bar_count(160.0));
        assert!(
            rests
                .iter()
                .all(|(from, to)| (to.1 - from.1 - IDLE_HEIGHT).abs() < 1e-6)
        );

        assert!(bars.frame(&[], 160.0, 96.0, PALETTE).is_none());

        // Until the canvas is resized, or shown again
        assert!(bars.frame(&[], 320.0, 96.0, PALETTE).is_some());
        bars.redraw();
        assert!(bars.frame(&[], 320.0, 96.0, PALETTE).is_some());
    }

    #[test]
    fn music_after_silence_moves_the_bars_until_they_rest() {
        let mut bars = Bars::new();
        let _ = bars.frame(&[], 160.0, 96.0, PALETTE);
        assert!(bars.frame(&[0.7; 32], 160.0, 96.0, PALETTE).is_some());

        let mut frames = 0;
        while bars.frame(&[], 160.0, 96.0, PALETTE).is_some() {
            frames += 1;
            assert!(frames < 200, "comes to rest");
        }
        assert!(bars.is_resting());
    }

    #[test]
    fn an_unsized_canvas_draws_nothing() {
        assert!(Bars::new().frame(&[1.0], 0.0, 96.0, PALETTE).is_none());
    }
}
