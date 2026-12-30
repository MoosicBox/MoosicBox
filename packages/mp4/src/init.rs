//! The init segment: `ftyp` and `moov`.

use std::{collections::BTreeSet, io::Write, num::NonZeroU32};

use moosicbox_video_pipeline_models::{Rational, Timestamp};

use crate::{
    boxes::{put_u16, put_u32, put_u64, write_box, write_full_box},
    entry::SampleEntry,
    error::{Error, Result},
};

/// The unity transformation matrix of `mvhd` and `tkhd`.
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// The language code for "undetermined".
const UNDETERMINED: [u8; 3] = *b"und";

/// The header of a fragmented MP4 file: its tracks, without samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitSegment {
    /// The tracks.
    pub tracks: Vec<Track>,
    /// How long all of the fragments last, when known.
    pub duration: Option<Timestamp>,
}

/// One track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    /// The number fragments refer to the track by; not zero, and different for each track.
    pub id: u32,
    /// How many ticks a second has in the track's times.
    pub timescale: NonZeroU32,
    /// What the track holds.
    pub entry: SampleEntry,
    /// The language as an ISO 639-2/T code, `und` when undetermined.
    pub language: [u8; 3],
    /// The part of the track to present, `None` for all of it.
    pub edit: Option<Edit>,
}

/// The part of a track to present, which leaves out an encoder's priming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edit {
    /// The presentation time in the track that is time zero, in ticks of its timescale.
    pub start: u64,
    /// How much to present from there, in ticks of the track's timescale; `None` for the rest.
    pub duration: Option<u64>,
}

impl Track {
    /// A track in an undetermined language, all of which is presented.
    #[must_use]
    pub const fn new(id: u32, timescale: NonZeroU32, entry: SampleEntry) -> Self {
        Self {
            id,
            timescale,
            entry,
            language: UNDETERMINED,
            edit: None,
        }
    }

    /// The same track in the language with the ISO 639-2/T code `language`.
    #[must_use]
    pub const fn with_language(mut self, language: [u8; 3]) -> Self {
        self.language = language;
        self
    }

    /// The same track, presenting only `edit`.
    #[must_use]
    pub const fn with_edit(mut self, edit: Edit) -> Self {
        self.edit = Some(edit);
        self
    }

    fn write(&self, out: &mut Vec<u8>, movie_timescale: NonZeroU32) -> Result<()> {
        write_box(out, *b"trak", |out| {
            self.tkhd(out)?;
            if let Some(edit) = self.edit {
                self.edts(out, edit, movie_timescale)?;
            }
            write_box(out, *b"mdia", |out| {
                self.mdhd(out)?;
                self.hdlr(out)?;
                write_box(out, *b"minf", |out| self.minf(out))
            })
        })
    }

    fn tkhd(&self, out: &mut Vec<u8>) -> Result<()> {
        // Enabled, and in the movie
        write_full_box(out, *b"tkhd", 0, 0x00_0003, |out| {
            put_u32(out, 0); // creation time
            put_u32(out, 0); // modification time
            put_u32(out, self.id);
            put_u32(out, 0);
            put_u32(out, 0); // duration: that of the fragments
            out.extend_from_slice(&[0; 8]);
            put_u16(out, 0); // layer
            put_u16(out, 0); // alternate group
            put_u16(out, if self.entry.is_video() { 0 } else { 0x0100 }); // volume
            put_u16(out, 0);
            for value in MATRIX {
                put_u32(out, value);
            }
            let (width, height) = match &self.entry {
                SampleEntry::Video(entry) => (
                    fixed_width(entry.width, entry.sample_aspect)?,
                    u32::from(entry.height) << 16,
                ),
                SampleEntry::Aac(_) | SampleEntry::Opus(_) => (0, 0),
            };
            put_u32(out, width);
            put_u32(out, height);
            Ok(())
        })
    }

    fn edts(&self, out: &mut Vec<u8>, edit: Edit, movie_timescale: NonZeroU32) -> Result<()> {
        const TOO_LONG: Error = Error::Invalid("the edit is too long");
        // Zero is all there is, with fragments
        let duration = match edit.duration {
            None => 0,
            Some(0) => return Err(Error::Invalid("the edit presents nothing")),
            Some(ticks) => i64::try_from(ticks)
                .ok()
                .and_then(|x| {
                    Timestamp::new(x, seconds(self.timescale)).rescale(seconds(movie_timescale))
                })
                .and_then(|x| u64::try_from(x.ticks()).ok())
                .ok_or(TOO_LONG)?,
        };
        let start = i64::try_from(edit.start).map_err(|_| TOO_LONG)?;
        write_box(out, *b"edts", |out| {
            write_full_box(out, *b"elst", 1, 0, |out| {
                put_u32(out, 1);
                put_u64(out, duration);
                put_u64(out, start.cast_unsigned());
                put_u16(out, 1); // at normal speed
                put_u16(out, 0);
                Ok(())
            })
        })
    }

    fn mdhd(&self, out: &mut Vec<u8>) -> Result<()> {
        write_full_box(out, *b"mdhd", 0, 0, |out| {
            put_u32(out, 0); // creation time
            put_u32(out, 0); // modification time
            put_u32(out, self.timescale.get());
            put_u32(out, 0); // duration: that of the fragments
            // Three letters of five bits, counted from the one before `a`
            let mut language = 0;
            for letter in self.language {
                if !letter.is_ascii_lowercase() {
                    return Err(Error::Invalid("a language is not three lowercase letters"));
                }
                language = language << 5 | u16::from(letter - 0x60);
            }
            put_u16(out, language);
            put_u16(out, 0);
            Ok(())
        })
    }

    fn hdlr(&self, out: &mut Vec<u8>) -> Result<()> {
        write_full_box(out, *b"hdlr", 0, 0, |out| {
            put_u32(out, 0);
            let (kind, name): (_, &[u8]) = if self.entry.is_video() {
                (b"vide", b"VideoHandler\0")
            } else {
                (b"soun", b"SoundHandler\0")
            };
            out.extend_from_slice(kind);
            out.extend_from_slice(&[0; 12]);
            out.extend_from_slice(name);
            Ok(())
        })
    }

    fn minf(&self, out: &mut Vec<u8>) -> Result<()> {
        if self.entry.is_video() {
            write_full_box(out, *b"vmhd", 0, 1, |out| {
                put_u64(out, 0);
                Ok(())
            })?;
        } else {
            write_full_box(out, *b"smhd", 0, 0, |out| {
                put_u32(out, 0);
                Ok(())
            })?;
        }
        write_box(out, *b"dinf", |out| {
            write_full_box(out, *b"dref", 0, 0, |out| {
                put_u32(out, 1);
                // The samples are in this file
                write_full_box(out, *b"url ", 0, 1, |_| Ok(()))
            })
        })?;
        write_box(out, *b"stbl", |out| {
            write_full_box(out, *b"stsd", 0, 0, |out| {
                put_u32(out, 1);
                self.entry.write(out)
            })?;
            // The samples are in the fragments
            for kind in [b"stts", b"stsc", b"stco"] {
                write_full_box(out, *kind, 0, 0, |out| {
                    put_u32(out, 0);
                    Ok(())
                })?;
            }
            write_full_box(out, *b"stsz", 0, 0, |out| {
                put_u64(out, 0);
                Ok(())
            })
        })
    }
}

impl InitSegment {
    /// The header for fragments of `tracks`, of unknown length.
    #[must_use]
    pub const fn new(tracks: Vec<Track>) -> Self {
        Self {
            tracks,
            duration: None,
        }
    }

    /// The same header for fragments that last `duration` in all.
    #[must_use]
    pub const fn with_duration(mut self, duration: Timestamp) -> Self {
        self.duration = Some(duration);
        self
    }

    /// Writes the init segment to `output`.
    ///
    /// # Errors
    ///
    /// * As [`Self::to_vec`]
    /// * If writing fails
    pub fn write_to(&self, output: &mut impl Write) -> Result<()> {
        output.write_all(&self.to_vec()?)?;
        Ok(())
    }

    /// The bytes of the init segment.
    ///
    /// # Errors
    ///
    /// * If there are no tracks, or their ids are zero or not unique
    /// * If a track's codec cannot go into MP4, or its configuration, dimensions, language or
    ///   edit are invalid
    /// * If the duration is negative or too long
    pub fn to_vec(&self) -> Result<Vec<u8>> {
        // Edits of a single track are then exact
        let timescale = self
            .tracks
            .first()
            .ok_or(Error::Invalid("a file without tracks"))?
            .timescale;
        let ids: BTreeSet<_> = self.tracks.iter().map(|x| x.id).collect();
        if ids.len() != self.tracks.len() || ids.contains(&0) {
            return Err(Error::Invalid("track ids are not unique, or zero"));
        }
        let mut out = vec![];
        write_box(&mut out, *b"ftyp", |out| {
            out.extend_from_slice(b"iso6");
            put_u32(out, 0);
            for brand in [b"iso6", b"isom", b"mp41", b"dash"] {
                out.extend_from_slice(brand);
            }
            // CMAF files have one track
            if self.tracks.len() == 1 {
                out.extend_from_slice(b"cmfc");
            }
            Ok(())
        })?;
        write_box(&mut out, *b"moov", |out| {
            let next_id = ids.last().map_or(1, |x| x.saturating_add(1));
            mvhd(out, timescale, next_id)?;
            for track in &self.tracks {
                track.write(out, timescale)?;
            }
            write_box(out, *b"mvex", |out| self.mvex(out, timescale))
        })?;
        Ok(out)
    }

    fn mvex(&self, out: &mut Vec<u8>, timescale: NonZeroU32) -> Result<()> {
        if let Some(duration) = self.duration {
            let ticks = duration
                .rescale(seconds(timescale))
                .and_then(|x| u64::try_from(x.ticks()).ok())
                .ok_or(Error::Invalid("the duration is negative or too long"))?;
            write_full_box(out, *b"mehd", 1, 0, |out| {
                put_u64(out, ticks);
                Ok(())
            })?;
        }
        for track in &self.tracks {
            write_full_box(out, *b"trex", 0, 0, |out| {
                put_u32(out, track.id);
                put_u32(out, 1); // sample description index
                // Default duration, size and flags: the fragments give them all
                out.extend_from_slice(&[0; 12]);
                Ok(())
            })?;
        }
        Ok(())
    }
}

fn mvhd(out: &mut Vec<u8>, timescale: NonZeroU32, next_id: u32) -> Result<()> {
    write_full_box(out, *b"mvhd", 0, 0, |out| {
        put_u32(out, 0); // creation time
        put_u32(out, 0); // modification time
        put_u32(out, timescale.get());
        put_u32(out, 0); // duration: that of the fragments
        put_u32(out, 0x0001_0000); // rate 1.0
        put_u16(out, 0x0100); // volume 1.0
        out.extend_from_slice(&[0; 10]);
        for value in MATRIX {
            put_u32(out, value);
        }
        out.extend_from_slice(&[0; 24]);
        put_u32(out, next_id);
        Ok(())
    })
}

/// The time base of a clock with `timescale` ticks a second.
pub const fn seconds(timescale: NonZeroU32) -> Rational {
    Rational::from_nonzero(NonZeroU32::MIN, timescale)
}

/// The width in square pixels, as 16.16 fixed point.
fn fixed_width(width: u16, aspect: Rational) -> Result<u32> {
    let width = (u128::from(width) << 16) * u128::from(aspect.num()) / u128::from(aspect.den());
    u32::try_from(width).map_err(|_| Error::Invalid("the picture is too wide"))
}
