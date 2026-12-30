//! From segments to pictures.

use std::collections::{BTreeMap, VecDeque};

use moosicbox_video_filters::{OverlayColor, SubtitleBitmap, SubtitlePicture};
use moosicbox_video_pipeline_models::Timestamp;

use crate::{
    bytes::Bytes,
    object::{INVISIBLE, MAX_SIDE, Object, Rect},
};

/// How many objects may be on the screen at once.
const MAX_SHOWN: u8 = 2;
/// How many objects an epoch may have.
const MAX_OBJECTS: usize = 64;

/// Why segments could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PgsError {
    /// Something is damaged. The decoder stays usable, and what could be read is used.
    #[error("damaged PGS subtitles: {0}")]
    Damaged(String),
}

fn damaged(what: impl Into<String>) -> PgsError {
    PgsError::Damaged(what.into())
}

type Palette = [OverlayColor; 256];

/// An object on the screen.
#[derive(Debug, Clone, Copy)]
struct Shown {
    object: u16,
    forced: bool,
    x: u16,
    y: u16,
    /// The part that is shown, if not all of it: x, y, width, height.
    crop: Option<[u16; 4]>,
}

/// What a display set puts on the screen.
#[derive(Debug, Clone)]
struct Composition {
    pts: Timestamp,
    canvas: (u16, u16),
    palette: u8,
    objects: Vec<Shown>,
}

/// Decodes a PGS track.
///
/// Call [`send`](Self::send) with each packet in order and [`receive`](Self::receive) until it
/// returns `None` after each. After a seek, call [`reset`](Self::reset).
#[derive(Debug, Default)]
pub struct PgsDecoder {
    /// The display set being read, until its end.
    composition: Option<Composition>,
    /// Whether an epoch start or acquisition point was seen, from which all is known.
    started: bool,
    palettes: BTreeMap<u8, Box<Palette>>,
    objects: BTreeMap<u16, Object>,
    pictures: VecDeque<SubtitlePicture>,
}

impl PgsDecoder {
    /// A decoder for a new track.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes a packet of whole segments, shown at `pts`: a Matroska block, the payload of a
    /// PES packet, or a packet of a `.sup` file. A display set may span packets; its picture
    /// starts at the time of the one with its composition.
    ///
    /// # Errors
    ///
    /// * [`PgsError::Damaged`] if a segment is damaged; the others are still used
    pub fn send(&mut self, data: &[u8], pts: Timestamp) -> Result<(), PgsError> {
        let mut result = Ok(());
        let mut bytes = Bytes(data);
        while !bytes.0.is_empty() {
            let segment = bytes
                .u8()
                .zip(bytes.u16())
                .and_then(|(kind, size)| Some((kind, bytes.take(size.into())?)));
            let Some((kind, content)) = segment else {
                let cut = Err(damaged("a segment is cut"));
                return result.and(cut);
            };
            let read = self.segment(kind, content, pts);
            result = result.and(read);
        }
        result
    }

    /// The next picture, or `None` until more packets are sent.
    pub fn receive(&mut self) -> Option<SubtitlePicture> {
        self.pictures.pop_front()
    }

    /// Forgets everything, for a seek. Pictures come again from the next epoch start or
    /// acquisition point on.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn segment(&mut self, kind: u8, content: &[u8], pts: Timestamp) -> Result<(), PgsError> {
        let bytes = Bytes(content);
        match kind {
            0x14 => self
                .read_palette(bytes)
                .ok_or_else(|| damaged("a palette is cut")),
            0x15 => self.read_object(bytes),
            0x16 => {
                // The end of the display set before was lost.
                let before = self.finish();
                let read = self.read_composition(bytes, pts);
                before.and(read)
            }
            0x80 => self.finish(),
            // 0x17 gives the windows, regions of the screen in which decoders draw. Objects
            // lie inside of them, so they say nothing more.
            _ => Ok(()),
        }
    }

    fn read_composition(&mut self, mut bytes: Bytes<'_>, pts: Timestamp) -> Result<(), PgsError> {
        const FORCED: u8 = 0x40;
        const CROPPED: u8 = 0x80;
        let cut = || damaged("a composition is cut");
        let mut read = || {
            let canvas = (bytes.u16()?, bytes.u16()?);
            // The frame rate and a running number.
            bytes.take(3)?;
            let state = bytes.u8()?;
            // Whether only the palette changes, which the palette itself shows.
            bytes.u8()?;
            Some((canvas, state, bytes.u8()?, bytes.u8()?))
        };
        let (canvas, state, palette, count) = read().ok_or_else(cut)?;
        if canvas.0 == 0 || canvas.1 == 0 {
            return Err(damaged("an empty screen"));
        }
        if count > MAX_SHOWN {
            return Err(damaged(format!("{count} objects at once")));
        }
        let mut objects = Vec::with_capacity(count.into());
        for _ in 0..count {
            let mut read = || {
                let object = bytes.u16()?;
                // Its window.
                bytes.u8()?;
                let flags = bytes.u8()?;
                Some(Shown {
                    object,
                    forced: flags & FORCED != 0,
                    x: bytes.u16()?,
                    y: bytes.u16()?,
                    crop: if flags & CROPPED == 0 {
                        None
                    } else {
                        Some([bytes.u16()?, bytes.u16()?, bytes.u16()?, bytes.u16()?])
                    },
                })
            };
            objects.push(read().ok_or_else(cut)?);
        }
        // An epoch start or an acquisition point. Both come with all they need.
        if state & 0xc0 != 0 {
            self.palettes.clear();
            self.objects.clear();
            self.started = true;
        }
        if !self.started && !objects.is_empty() {
            log::debug!("passing over a display set before the first acquisition point");
            return Ok(());
        }
        self.composition = Some(Composition {
            pts,
            canvas,
            palette,
            objects,
        });
        Ok(())
    }

    /// Reads entries, which replace those of the palette with the same number.
    fn read_palette(&mut self, mut bytes: Bytes<'_>) -> Option<()> {
        let id = bytes.u8()?;
        // Its version.
        bytes.u8()?;
        let palette = self
            .palettes
            .entry(id)
            .or_insert_with(|| Box::new([OverlayColor::TRANSPARENT; 256]));
        while !bytes.0.is_empty() {
            let [index, y, v, u, alpha] = bytes.array()?;
            if index != INVISIBLE {
                palette[usize::from(index)] = OverlayColor { y, u, v, alpha };
            }
        }
        Some(())
    }

    fn read_object(&mut self, mut bytes: Bytes<'_>) -> Result<(), PgsError> {
        const FIRST: u8 = 0x80;
        let cut = || damaged("an object is cut");
        let id = bytes.u16().ok_or_else(cut)?;
        // Its version.
        bytes.u8().ok_or_else(cut)?;
        let sequence = bytes.u8().ok_or_else(cut)?;
        if sequence & FIRST != 0 {
            let mut read = || Some((bytes.u24()?, bytes.u16()?, bytes.u16()?));
            let (size, width, height) = read().ok_or_else(cut)?;
            self.objects.remove(&id);
            if width > MAX_SIDE || height > MAX_SIDE {
                return Err(damaged(format!("an object of {width}x{height}")));
            }
            if self.objects.len() == MAX_OBJECTS {
                return Err(damaged("too many objects"));
            }
            let object = Object {
                width,
                height,
                data: vec![],
                // It counts the width and height.
                size: (size as usize).saturating_sub(4),
            };
            self.objects.insert(id, object);
        }
        let object = self
            .objects
            .get_mut(&id)
            .ok_or_else(|| damaged("an object without its start"))?;
        let missing = object.size.saturating_sub(object.data.len());
        object
            .data
            .extend_from_slice(&bytes.0[..bytes.0.len().min(missing)]);
        Ok(())
    }

    /// Makes the picture of the display set that has been read.
    fn finish(&mut self) -> Result<(), PgsError> {
        let Some(composition) = self.composition.take() else {
            return Ok(());
        };
        let mut result = Ok(());
        let mut bitmaps = vec![];
        for shown in &composition.objects {
            match self.bitmap(&composition, shown) {
                Ok(bitmap) => bitmaps.extend(bitmap),
                Err(error) => result = result.and(Err(error)),
            }
        }
        self.pictures.push_back(SubtitlePicture {
            start: composition.pts,
            end: None,
            canvas_width: composition.canvas.0.into(),
            canvas_height: composition.canvas.1.into(),
            bitmaps,
        });
        result
    }

    /// An object as it is on the screen, unless it is beyond its edge.
    fn bitmap(
        &self,
        composition: &Composition,
        shown: &Shown,
    ) -> Result<Option<SubtitleBitmap>, PgsError> {
        let object = self
            .objects
            .get(&shown.object)
            .filter(|object| object.is_complete())
            .ok_or_else(|| damaged(format!("object {} is missing", shown.object)))?;
        let palette = self
            .palettes
            .get(&composition.palette)
            .ok_or_else(|| damaged(format!("palette {} is missing", composition.palette)))?;
        let [left, top, width, height] = shown.crop.unwrap_or([0, 0, object.width, object.height]);
        // What lies inside of both the object and the screen.
        let size = |start: u16, size: u16, whole: u16, place: u16, screen: u16| {
            size.min(whole.saturating_sub(start))
                .min(screen.saturating_sub(place))
        };
        let width = size(left, width, object.width, shown.x, composition.canvas.0);
        let height = size(top, height, object.height, shown.y, composition.canvas.1);
        if width == 0 || height == 0 {
            return Ok(None);
        }
        Ok(Some(SubtitleBitmap {
            x: shown.x.into(),
            y: shown.y.into(),
            width: width.into(),
            height: height.into(),
            indices: object.decode(Rect {
                x: left.into(),
                y: top.into(),
                width: width.into(),
                height: height.into(),
            }),
            palette: palette.to_vec(),
            forced: shown.forced,
        }))
    }
}
