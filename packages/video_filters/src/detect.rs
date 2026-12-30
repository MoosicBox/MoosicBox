//! Telling progressive, interlaced, and telecined video apart.
//!
//! A [`ContentDetector`] is shown frames in order, a sample of a title or all of it, and
//! says what they are. It believes the decoder's [`FieldInfo`] first: a frame flagged
//! progressive is progressive, and repeat-field flags on progressive frames mean film. Only
//! frames flagged interlaced (or all of them, when flags are not to be trusted) are looked
//! at, because encoders flag film and progressive video as interlaced all the time.

use std::collections::VecDeque;

use moosicbox_video_pipeline_models::{FieldInfo, FieldOrder};

use crate::{
    error::Result,
    fields::Field,
    frame::FrameRef,
    rows::Threads,
    telecine::{combing, field_differences, is_unchanged},
};

/// What a run of video holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContentKind {
    /// Whole frames, shown evenly.
    Progressive,
    /// Whole film frames whose flags repeat fields to fill 60 a second (soft telecine).
    /// Showing them evenly is all it takes.
    SoftTelecine,
    /// Film whose fields were repeated before encoding: needs inverse telecine. The order is
    /// the fields' order.
    Telecine(FieldOrder),
    /// Every field its own instant: needs deinterlacing. The order is the fields' order.
    Interlaced(FieldOrder),
}

/// How a [`ContentDetector`] judges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetectorOptions {
    /// Whether a frame flagged progressive is taken to be.
    pub trust_flags: bool,
    /// Judge the last this many frames; `None` for all of them.
    pub window: Option<usize>,
    /// The threads that measure a frame.
    pub threads: Threads,
}

impl Default for DetectorOptions {
    fn default() -> Self {
        Self {
            trust_flags: true,
            window: None,
            threads: Threads::default(),
        }
    }
}

/// What one frame looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FrameKind {
    /// Flagged progressive, without a repeated field.
    FlaggedProgressive,
    /// Flagged progressive, with its first field repeated.
    FlaggedFilm,
    /// Nothing moved, so there is nothing to see. `None` neighbours count as this too.
    Still,
    /// Moved, and both fields show the same instant.
    Progressive,
    /// Moved, and the top field is older than the bottom one.
    TopFirst,
    /// Moved, and the bottom field is older than the top one.
    BottomFirst,
}

/// A frame's kind, and the field it repeats from the frame before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observation {
    /// What the frame looks like.
    pub kind: FrameKind,
    /// The field that is unchanged from the frame before while the other one changed, as in
    /// telecined film.
    pub repeated: Option<Field>,
}

/// How many frames of each kind were seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DetectorCounts {
    /// [`FrameKind::FlaggedProgressive`] frames.
    pub flagged_progressive: usize,
    /// [`FrameKind::FlaggedFilm`] frames.
    pub flagged_film: usize,
    /// [`FrameKind::Still`] frames.
    pub still: usize,
    /// [`FrameKind::Progressive`] frames.
    pub progressive: usize,
    /// [`FrameKind::TopFirst`] frames.
    pub top_first: usize,
    /// [`FrameKind::BottomFirst`] frames.
    pub bottom_first: usize,
    /// Frames repeating their top field.
    pub repeated_top: usize,
    /// Frames repeating their bottom field.
    pub repeated_bottom: usize,
}

impl DetectorCounts {
    const fn count(&mut self, observation: Observation, add: bool) {
        let kind = match observation.kind {
            FrameKind::FlaggedProgressive => &mut self.flagged_progressive,
            FrameKind::FlaggedFilm => &mut self.flagged_film,
            FrameKind::Still => &mut self.still,
            FrameKind::Progressive => &mut self.progressive,
            FrameKind::TopFirst => &mut self.top_first,
            FrameKind::BottomFirst => &mut self.bottom_first,
        };
        Self::change(kind, add);
        match observation.repeated {
            Some(Field::Top) => Self::change(&mut self.repeated_top, add),
            Some(Field::Bottom) => Self::change(&mut self.repeated_bottom, add),
            None => {}
        }
    }

    const fn change(count: &mut usize, add: bool) {
        *count = if add {
            *count + 1
        } else {
            count.saturating_sub(1)
        };
    }

    /// What these counts say, or `None` when too little moved to tell.
    #[must_use]
    pub const fn verdict(&self) -> Option<ContentKind> {
        const ENOUGH: usize = 10;
        let flagged = self.flagged_progressive + self.flagged_film;
        let combed = self.top_first + self.bottom_first;
        let moving = self.progressive + combed;
        // A title is what most of its frames are; a few interlaced ones (a logo, an edit) do
        // not make it interlaced.
        if flagged > 0 && flagged >= 9 * (moving + self.still) {
            // Pulldown repeats a field of every other frame.
            return Some(if self.flagged_film * 4 >= flagged {
                ContentKind::SoftTelecine
            } else {
                ContentKind::Progressive
            });
        }
        if moving < ENOUGH {
            return None;
        }
        // Few combed frames are noise, edits, or fine detail.
        if combed * 10 < moving {
            return Some(ContentKind::Progressive);
        }
        let order = if self.top_first >= self.bottom_first {
            FieldOrder::TopFirst
        } else {
            FieldOrder::BottomFirst
        };
        // Pulldown combs two frames of five and repeats each field once in five; a third one
        // can look combed, because it pairs with the frame before as well as with itself.
        // True interlaced video repeats neither field.
        let repeats = self.repeated_top * 10 >= moving && self.repeated_bottom * 10 >= moving;
        if repeats && combed * 4 <= moving * 3 {
            return Some(ContentKind::Telecine(order));
        }
        Some(ContentKind::Interlaced(order))
    }
}

/// Judges what a run of frames holds.
#[derive(Debug, Clone, Default)]
pub struct ContentDetector {
    options: DetectorOptions,
    counts: DetectorCounts,
    recent: VecDeque<Observation>,
}

impl ContentDetector {
    /// A detector that has seen nothing.
    #[must_use]
    pub const fn new(options: DetectorOptions) -> Self {
        Self {
            options,
            counts: DetectorCounts {
                flagged_progressive: 0,
                flagged_film: 0,
                still: 0,
                progressive: 0,
                top_first: 0,
                bottom_first: 0,
                repeated_top: 0,
                repeated_bottom: 0,
            },
            recent: VecDeque::new(),
        }
    }

    /// Looks at the next frame. `previous` is the frame before it, or `None` at the start
    /// and after a gap.
    ///
    /// # Errors
    ///
    /// * [`FilterError::Mismatch`](crate::FilterError::Mismatch) if the frames differ in size
    ///   or format
    pub fn observe(
        &mut self,
        previous: Option<&FrameRef<'_>>,
        current: &FrameRef<'_>,
        info: FieldInfo,
    ) -> Result<Observation> {
        let observation = if self.options.trust_flags && !info.is_interlaced() {
            Observation {
                kind: if info.repeat_first_field {
                    FrameKind::FlaggedFilm
                } else {
                    FrameKind::FlaggedProgressive
                },
                repeated: None,
            }
        } else if let Some(previous) = previous {
            look(previous, current, self.options.threads)?
        } else {
            Observation {
                kind: FrameKind::Still,
                repeated: None,
            }
        };
        self.counts.count(observation, true);
        if let Some(window) = self.options.window {
            self.recent.push_back(observation);
            while self.recent.len() > window {
                if let Some(oldest) = self.recent.pop_front() {
                    self.counts.count(oldest, false);
                }
            }
        }
        Ok(observation)
    }

    /// How many frames of each kind were seen (in the window, if there is one).
    #[must_use]
    pub const fn counts(&self) -> &DetectorCounts {
        &self.counts
    }

    /// What the frames hold, or `None` when too little moved to tell.
    #[must_use]
    pub const fn verdict(&self) -> Option<ContentKind> {
        self.counts.verdict()
    }
}

/// Judges a frame by its picture.
fn look(previous: &FrameRef<'_>, current: &FrameRef<'_>, threads: Threads) -> Result<Observation> {
    let (_, top, bottom) = field_differences(previous, current, threads)?;
    // Each field has half the samples of a block.
    let (top_still, bottom_still) = (is_unchanged(top * 2), is_unchanged(bottom * 2));
    if top_still && bottom_still {
        return Ok(Observation {
            kind: FrameKind::Still,
            repeated: None,
        });
    }
    let repeated = if top_still && top * 4 <= bottom {
        Some(Field::Top)
    } else if bottom_still && bottom * 4 <= top {
        Some(Field::Bottom)
    } else {
        None
    };

    // When the top field comes first, the previous frame's bottom field is the one before
    // it and combs least; the previous top field is three fields from this bottom one.
    let within = combing(Field::Top, current, current, threads)?.energy;
    let after_bottom = combing(Field::Top, current, previous, threads)?.energy;
    let after_top = combing(Field::Bottom, current, previous, threads)?.energy;
    let kind = if within * 3 < after_bottom.min(after_top) || within == 0 {
        FrameKind::Progressive
    } else if after_bottom * 5 < after_top * 4 {
        FrameKind::TopFirst
    } else if after_top * 5 < after_bottom * 4 {
        FrameKind::BottomFirst
    } else {
        // Combing that is the same whatever is paired is detail of the picture.
        FrameKind::Still
    };
    Ok(Observation { kind, repeated })
}

#[cfg(test)]
mod tests {
    use moosicbox_video_pipeline_models::PixelFormat;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{
        frame::Frame,
        test_util::{film, interlaced, telecined},
    };

    const FORMAT: PixelFormat = PixelFormat::Yuv420p;
    const TOP_FIRST: FieldInfo = FieldInfo {
        order: FieldOrder::TopFirst,
        repeat_first_field: false,
    };

    fn detect(
        options: DetectorOptions,
        frames: impl IntoIterator<Item = (Frame, FieldInfo)>,
    ) -> ContentDetector {
        let mut detector = ContentDetector::new(options);
        let mut previous: Option<Frame> = None;
        for (frame, info) in frames {
            let before = previous.as_ref().map(Frame::as_frame);
            detector
                .observe(before.as_ref(), &frame.as_frame(), info)
                .unwrap();
            previous = Some(frame);
        }
        detector
    }

    fn flagged(info: FieldInfo, frame: impl Fn(usize) -> Frame) -> Vec<(Frame, FieldInfo)> {
        (0..31).map(|n| (frame(n), info)).collect()
    }

    fn slow_film(n: usize) -> Frame {
        film(FORMAT, n)
    }

    #[test]
    fn content_flagged_interlaced_is_judged_by_its_picture() {
        type Make = fn(usize) -> Frame;
        let cases: [(Make, ContentKind); 5] = [
            (slow_film, ContentKind::Progressive),
            (
                |n| telecined(FORMAT, n, Field::Top),
                ContentKind::Telecine(FieldOrder::TopFirst),
            ),
            (
                |n| telecined(FORMAT, n, Field::Bottom),
                ContentKind::Telecine(FieldOrder::BottomFirst),
            ),
            (
                |n| interlaced(FORMAT, n, Field::Top),
                ContentKind::Interlaced(FieldOrder::TopFirst),
            ),
            (
                |n| interlaced(FORMAT, n, Field::Bottom),
                ContentKind::Interlaced(FieldOrder::BottomFirst),
            ),
        ];
        for (make, expected) in cases {
            let detector = detect(DetectorOptions::default(), flagged(TOP_FIRST, make));
            assert_eq!(
                detector.verdict(),
                Some(expected),
                "{:?}",
                detector.counts()
            );
        }
    }

    #[test]
    fn each_field_repeats_once_in_a_pulldown_cycle() {
        let detector = detect(
            DetectorOptions::default(),
            flagged(TOP_FIRST, |n| telecined(FORMAT, n, Field::Top)),
        );
        let counts = detector.counts();
        assert_eq!((counts.repeated_top, counts.repeated_bottom), (6, 6));
        assert_eq!(counts.top_first, 12);
        assert_eq!(counts.progressive, 18);
    }

    #[test]
    fn flags_come_first() {
        let telecined = |n| telecined(FORMAT, n, Field::Top);
        let trusted = detect(
            DetectorOptions::default(),
            flagged(FieldInfo::PROGRESSIVE, telecined),
        );
        assert_eq!(trusted.verdict(), Some(ContentKind::Progressive));
        let options = DetectorOptions {
            trust_flags: false,
            ..DetectorOptions::default()
        };
        let looked = detect(options, flagged(FieldInfo::PROGRESSIVE, telecined));
        assert_eq!(
            looked.verdict(),
            Some(ContentKind::Telecine(FieldOrder::TopFirst))
        );
    }

    #[test]
    fn repeat_flags_on_progressive_frames_mean_film() {
        let frames = (0..24).map(|n| {
            let info = FieldInfo {
                order: FieldOrder::Progressive,
                repeat_first_field: n % 2 == 0,
            };
            (film(FORMAT, n), info)
        });
        let detector = detect(DetectorOptions::default(), frames);
        assert_eq!(detector.verdict(), Some(ContentKind::SoftTelecine));
    }

    #[test]
    fn a_still_picture_says_nothing() {
        let still = flagged(TOP_FIRST, |_| film(FORMAT, 0));
        let detector = detect(DetectorOptions::default(), still);
        assert_eq!(detector.counts().still, 31);
        assert_eq!(detector.verdict(), None);
    }

    #[test]
    fn a_window_forgets_old_frames() {
        let options = DetectorOptions {
            window: Some(15),
            ..DetectorOptions::default()
        };
        let mut frames = flagged(TOP_FIRST, |n| interlaced(FORMAT, n, Field::Top));
        frames.extend(flagged(TOP_FIRST, slow_film));
        let detector = detect(options, frames);
        assert_eq!(detector.verdict(), Some(ContentKind::Progressive));
        assert_eq!(detector.counts().progressive, 15);
    }
}
