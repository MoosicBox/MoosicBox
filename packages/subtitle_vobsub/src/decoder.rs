//! From subpicture units to pictures.

use std::collections::VecDeque;

use moosicbox_video_filters::{OverlayColor, SubtitleBitmap, SubtitlePicture};
use moosicbox_video_pipeline_models::{Rational, Timestamp};

use crate::{
    VobSubConfig,
    unit::{Area, Command, Sequence, decode_lines},
};

/// How many pixels the pictures of one unit may have together: a fade of a whole DVD screen in
/// 160 steps.
const MAX_PIXELS: usize = 1 << 26;

/// Why a subpicture unit could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VobSubError {
    /// The unit is damaged. The decoder stays usable, and what came before the damage is used.
    #[error("damaged VobSub subtitles: {0}")]
    Damaged(String),
}

fn damaged(what: &str) -> VobSubError {
    VobSubError::Damaged(what.to_string())
}

/// What the control sequences so far have set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Display {
    shown: bool,
    forced: bool,
    colors: [u8; 4],
    opacity: [u8; 4],
    area: Area,
    lines: Option<[usize; 2]>,
}

/// Decodes a `VobSub` track.
///
/// Call [`send`](Self::send) with each packet in order and [`receive`](Self::receive) until it
/// returns `None` after each. After a seek, call [`reset`](Self::reset).
#[derive(Debug)]
pub struct VobSubDecoder {
    config: VobSubConfig,
    /// The start of a unit whose rest is still to come.
    unit: Vec<u8>,
    start: Option<Timestamp>,
    pictures: VecDeque<SubtitlePicture>,
}

impl VobSubDecoder {
    /// A decoder for a track with this screen and these colours.
    #[must_use]
    pub const fn new(config: VobSubConfig) -> Self {
        Self {
            config,
            unit: vec![],
            start: None,
            pictures: VecDeque::new(),
        }
    }

    /// Takes a subpicture unit shown from `pts` on, as Matroska blocks hold them, or the next
    /// part of one, as the packets of a DVD do (without the byte that numbers the stream).
    /// A unit has the time of its first part.
    ///
    /// # Errors
    ///
    /// * [`VobSubError::Damaged`] if the unit is damaged; the pictures before the damage are
    ///   still there
    pub fn send(&mut self, data: &[u8], pts: Timestamp) -> Result<(), VobSubError> {
        let start = *self.start.get_or_insert(pts);
        self.unit.extend_from_slice(data);
        let Some(size) = self.unit.first_chunk() else {
            return Ok(());
        };
        let size = usize::from(u16::from_be_bytes(*size));
        if self.unit.len() < size {
            return Ok(());
        }
        // Whatever follows it is padding: units start with a packet.
        let mut unit = std::mem::take(&mut self.unit);
        self.start = None;
        unit.truncate(size);
        self.decode(&unit, start)
    }

    /// The next picture, or `None` until more packets are sent.
    pub fn receive(&mut self) -> Option<SubtitlePicture> {
        self.pictures.pop_front()
    }

    /// Forgets everything but the configuration, for a seek.
    pub fn reset(&mut self) {
        self.unit.clear();
        self.start = None;
        self.pictures.clear();
    }

    /// Carries out the control sequences of a unit. Each that changes what is shown, such as
    /// a step of a fade, ends the picture before and makes a new one.
    fn decode(&mut self, unit: &[u8], start: Timestamp) -> Result<(), VobSubError> {
        let control = unit
            .get(2..)
            .and_then(<[u8]>::first_chunk)
            .ok_or_else(|| damaged("a unit without a header"))?;
        let mut next = Some(usize::from(u16::from_be_bytes(*control)));
        let mut display = Display::default();
        let mut open = false;
        let mut pixels = 0;
        while let Some(at) = next {
            let sequence = Sequence::read(unit, at)
                .ok_or_else(|| damaged("a control sequence that cannot be read"))?;
            next = sequence.next;
            let before = display;
            for command in sequence.commands {
                match command {
                    Command::Show { forced } => {
                        display.shown = true;
                        display.forced |= forced;
                    }
                    Command::Hide => display.shown = false,
                    Command::Colors(colors) => display.colors = colors,
                    Command::Opacity(opacity) => display.opacity = opacity,
                    Command::Area(area) => display.area = area,
                    Command::Lines(lines) => display.lines = Some(lines),
                }
            }
            if display == before {
                continue;
            }
            let time = delayed(start, sequence.delay).ok_or_else(|| damaged("its time"))?;
            if open && let Some(picture) = self.pictures.back_mut() {
                picture.end = Some(time);
            }
            open = display.shown;
            if !display.shown {
                continue;
            }
            let picture = self.picture(unit, &display, time);
            pixels += picture
                .bitmaps
                .iter()
                .map(|bitmap| bitmap.indices.len())
                .sum::<usize>();
            self.pictures.push_back(picture);
            if pixels > MAX_PIXELS {
                return Err(damaged("a unit of too many pictures"));
            }
        }
        Ok(())
    }

    fn picture(&self, unit: &[u8], display: &Display, start: Timestamp) -> SubtitlePicture {
        let config = &self.config;
        let Area {
            x,
            y,
            width,
            height,
        } = display.area;
        // What lies on the screen.
        let shown_width = width.min(config.width.saturating_sub(x));
        let shown_height = height.min(config.height.saturating_sub(y));
        let mut bitmaps = vec![];
        if let Some(lines) = display.lines
            && shown_width > 0
            && shown_height > 0
        {
            // Both come from 12 bits.
            let (width, shown) = (width as usize, shown_width as usize);
            let mut indices = decode_lines(unit, lines, width, shown_height as usize);
            if shown < width {
                indices = indices
                    .chunks_exact(width)
                    .flat_map(|line| &line[..shown])
                    .copied()
                    .collect();
            }
            let color = |value: usize| OverlayColor {
                alpha: display.opacity[value] * 17,
                ..config.palette[usize::from(display.colors[value])]
            };
            bitmaps.push(SubtitleBitmap {
                x,
                y,
                width: shown_width,
                height: shown_height,
                indices,
                palette: (0..4).map(color).collect(),
                forced: display.forced,
            });
        }
        SubtitlePicture {
            start,
            end: None,
            canvas_width: config.width,
            canvas_height: config.height,
            bitmaps,
        }
    }
}

/// `start` and `delay` ticks of 1024/90000 s, in the ticks of `start`.
fn delayed(start: Timestamp, delay: u16) -> Option<Timestamp> {
    let delay = Timestamp::new(i64::from(delay) * 1_024, Rational::MPEG_CLOCK);
    start.checked_add_ticks(delay.rescale(start.base())?.ticks())
}
