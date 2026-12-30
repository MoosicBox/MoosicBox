//! Access unit headers and the major sync, which describes the stream.

use crate::{
    TrueHdError,
    bits::{BitReader, parity, sync_checksum},
    speakers::{self, Arrangement, Speaker},
};

const TRUEHD_SYNC: u32 = 0xf872_6fba;
const MLP_SYNC: u32 = 0xf872_6fbb;
const SIGNATURE: u32 = 0xb752;

/// Substreams a stream can have.
pub const MAX_SUBSTREAMS: usize = 4;

/// Bytes before the major sync, or the substream directory.
const HEADER_SIZE: usize = 4;

/// Bytes of a major sync without extra channel information, up to its checksum.
const SYNC_SIZE: usize = 26;

/// Whether `data` starts with an access unit that has a major sync.
pub fn has_major_sync(data: &[u8]) -> bool {
    data.get(HEADER_SIZE..HEADER_SIZE + 4)
        .is_some_and(|word| word == TRUEHD_SYNC.to_be_bytes() || word == MLP_SYNC.to_be_bytes())
}

/// The size in bytes that the header of an access unit states.
pub fn unit_size(data: &[u8]) -> Result<usize, TrueHdError> {
    let header = data.first_chunk::<2>().ok_or(TrueHdError::Truncated)?;
    let size = usize::from(u16::from_be_bytes(*header) & 0xfff) * 2;
    if size <= HEADER_SIZE {
        return Err(TrueHdError::Invalid("access unit size"));
    }
    Ok(size)
}

/// The channels of the presentation that is played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assignment {
    TrueHd {
        /// The highest substream of the 2, 6, and 8 channel presentations.
        tops: [Option<usize>; 3],
        six: u32,
        eight: u32,
        /// Whether the fifth pair of `eight` is above the sides instead of the front.
        eight_on_top: bool,
    },
    Mlp(usize),
}

impl Assignment {
    /// Where `channels` channels that substream `top` completes come out.
    pub fn arrangement(&self, top: usize, channels: usize) -> Arrangement {
        match *self {
            Self::TrueHd {
                tops,
                six,
                eight,
                eight_on_top,
            } => {
                let stereo: &[Speaker] = &[Speaker::Left, Speaker::Right];
                let presentations: [Vec<Speaker>; 3] = [
                    if channels == 1 {
                        vec![Speaker::Center]
                    } else {
                        stereo.to_vec()
                    },
                    speakers::truehd(six).collect(),
                    // The pipeline has no name for the pair above the sides, but for that in front.
                    speakers::truehd(if eight_on_top { eight & 0x1f } else { eight }).collect(),
                ];
                let speakers = tops
                    .iter()
                    .zip(&presentations)
                    .find(|(presentation, speakers)| {
                        **presentation == Some(top) && speakers.len() == channels
                    })
                    .map(|(_, speakers)| speakers.as_slice());
                Arrangement::new(speakers.unwrap_or_default(), channels)
            }
            Self::Mlp(assignment) => Arrangement::new(speakers::mlp(assignment), channels),
        }
    }
}

/// The first part of a major sync, which `TrueHD` and MLP have different fields in.
struct Format {
    rate: u32,
    resolution: u32,
    assignment: Assignment,
}

impl Format {
    fn read_truehd(bits: &mut BitReader<'_>) -> Result<Self, TrueHdError> {
        let rate = bits.read(4)?;
        // Whether the presentations are surround sound or something else.
        bits.skip(8)?;
        let six = bits.read(5)?;
        bits.skip(2)?;
        Ok(Self {
            rate,
            resolution: 24,
            assignment: Assignment::TrueHd {
                tops: [None; 3],
                six,
                eight: bits.read(13)?,
                eight_on_top: false,
            },
        })
    }

    fn read_mlp(bits: &mut BitReader<'_>) -> Result<Self, TrueHdError> {
        let resolution = match bits.read(4)? {
            0 => 16,
            1 => 20,
            2 => 24,
            _ => return Err(TrueHdError::Invalid("word length")),
        };
        // The word length of the second group of channels, which has fewer bits if any.
        bits.skip(4)?;
        let rate = bits.read(4)?;
        let second = bits.read(4)?;
        if second != 0xf && second != rate {
            return Err(TrueHdError::Unsupported("channels with different rates"));
        }
        bits.skip(11)?;
        Ok(Self {
            rate,
            resolution,
            assignment: Assignment::Mlp(bits.read_usize(5)?),
        })
    }
}

/// What a major sync says about the stream until the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MajorSync {
    pub sample_rate: u32,
    /// Bits per sample of the source, where the stream tells.
    pub resolution: u32,
    /// Samples of an access unit.
    pub samples: usize,
    pub substreams: usize,
    /// The substreams that make the presentation with the most channels up to 7.1, from bit 0.
    pub mask: u8,
    pub assignment: Assignment,
}

impl MajorSync {
    /// Reads a major sync and returns its size.
    fn parse(data: &[u8]) -> Result<(Self, usize), TrueHdError> {
        let mut bits = BitReader::new(data);
        let truehd = bits.read(32)? == TRUEHD_SYNC;
        let format = if truehd {
            Format::read_truehd(&mut bits)?
        } else {
            Format::read_mlp(&mut bits)?
        };
        let base = if format.rate & 8 == 0 { 48_000 } else { 44_100 };
        let factor = format.rate & 7;
        if factor > 2 {
            return Err(TrueHdError::Invalid("sampling rate"));
        }
        if bits.read(16)? != SIGNATURE {
            return Err(TrueHdError::Invalid("major sync signature"));
        }
        let flags = bits.read(16)?;
        // Reserved bits, and the peak data rate.
        bits.skip(32)?;
        let substreams = bits.read_usize(4)?;
        if !(1..=MAX_SUBSTREAMS).contains(&substreams) {
            return Err(TrueHdError::Invalid("number of substreams"));
        }
        bits.skip(4)?;
        let info = bits.read(8)?;
        // Volume control and the like, and whether there is more of it.
        bits.skip(63)?;
        let extra = bits.flag()?;
        let mut size = SYNC_SIZE;
        if extra && truehd {
            size += (bits.read_usize(4)? + 1) * 2;
        }
        let stored = data.get(size..size + 2).ok_or(TrueHdError::Truncated)?;
        if sync_checksum(&data[..size]).to_be_bytes() != *stored {
            return Err(TrueHdError::Invalid("major sync checksum"));
        }

        let all = (1 << substreams.min(3)) - 1;
        let (mask, assignment) = match format.assignment {
            Assignment::TrueHd { six, eight, .. } => {
                // Without substreams that are there, a presentation is not.
                let masks = [1, info >> 2 & 3, info >> 4 & 7]
                    .map(|mask| (mask != 0 && mask & !u32::from(all) == 0).then_some(mask));
                let mask = masks.into_iter().flatten().last();
                let assignment = Assignment::TrueHd {
                    tops: masks.map(|mask| mask.map(|mask| mask.ilog2() as usize)),
                    six,
                    eight,
                    eight_on_top: flags & 0x800 != 0,
                };
                (mask.map_or(1, |mask| mask.to_le_bytes()[0]), assignment)
            }
            assignment @ Assignment::Mlp(_) => (all, assignment),
        };
        Ok((
            Self {
                sample_rate: base << factor,
                resolution: format.resolution,
                samples: 40 << factor,
                substreams,
                mask,
                assignment,
            },
            size + 2,
        ))
    }

    /// The last substream of the presentation, which completes it.
    pub const fn top(&self) -> usize {
        self.mask.ilog2() as usize
    }
}

/// Where a substream is in an access unit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Directory {
    pub start: usize,
    pub end: usize,
    /// Whether a parity byte and a checksum end the substream.
    pub checked: bool,
}

/// The parts of an access unit.
#[derive(Debug, Clone, Copy)]
pub struct Unit {
    /// The stream's description, if this unit has one.
    pub sync: Option<MajorSync>,
    pub substreams: [Directory; MAX_SUBSTREAMS],
}

impl Unit {
    /// Reads the headers of an access unit in a stream described by `current`.
    pub fn parse(data: &[u8], current: Option<&MajorSync>) -> Result<Self, TrueHdError> {
        let size = unit_size(data)?;
        let data = data.get(..size).ok_or(TrueHdError::Truncated)?;
        let (sync, size) = if has_major_sync(data) {
            let (sync, size) = MajorSync::parse(&data[HEADER_SIZE..])?;
            (Some(sync), size)
        } else {
            (None, 0)
        };
        let count = sync
            .as_ref()
            .or(current)
            .ok_or(TrueHdError::Invalid("start without a major sync"))?
            .substreams;

        let start = HEADER_SIZE + size;
        let mut position = start;
        let mut substreams = [Directory::default(); MAX_SUBSTREAMS];
        for directory in &mut substreams[..count] {
            let word = data
                .get(position..)
                .and_then(<[u8]>::first_chunk)
                .ok_or(TrueHdError::Truncated)?;
            let word = u16::from_be_bytes(*word);
            // A second word holds dynamic range control.
            position += if word & 0x8000 == 0 { 2 } else { 4 };
            directory.checked = word & 0x2000 != 0;
            directory.end = usize::from(word & 0xfff) * 2;
        }
        let header = data.get(start..position).ok_or(TrueHdError::Truncated)?;
        let check = parity(&data[..HEADER_SIZE]) ^ parity(header);
        if (check ^ check >> 4) & 0xf != 0xf {
            return Err(TrueHdError::Invalid("access unit header"));
        }
        let mut start = position;
        for directory in &mut substreams[..count] {
            directory.start = start;
            directory.end += position;
            if directory.end < start || directory.end > data.len() {
                return Err(TrueHdError::Invalid("substream size"));
            }
            start = directory.end;
        }
        Ok(Self { sync, substreams })
    }
}
