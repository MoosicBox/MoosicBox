//! Reading the Opus track of a `WebM` (Matroska) file, packet by packet.
//!
//! Only what a packet copy needs is read: the audio track's `CodecID`, `CodecPrivate`
//! (the `OpusHead`), and the frames of its blocks, with each block's `DiscardPadding`
//! (the samples to drop from its end). Blocks may be laced (Xiph, fixed-size, or EBML).
//! Every other element is skipped. `Segment` and `Cluster` elements may have an unknown
//! size (a live recording's): their children are read in place, so where they end
//! doesn't matter.

use std::{collections::VecDeque, io::Read};

use moosicbox_ogg_opus::OpusHead;

use super::RemuxError;

/// The largest element read into memory (a block, the track list).
const MAX_ELEMENT: u64 = 16 * 1024 * 1024;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const CODEC_ID: u32 = 0x86;
const CODEC_PRIVATE: u32 = 0x63A2;
const CLUSTER: u32 = 0x1F43_B675;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const DISCARD_PADDING: u32 = 0x75A2;

/// Matroska's `TrackType` of audio tracks.
const AUDIO_TRACK: u64 = 2;
/// Matroska's `CodecID` of Opus.
const OPUS_CODEC: &str = "A_OPUS";

/// An Opus packet of a `WebM` file's audio track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebmPacket {
    /// The packet.
    pub data: Vec<u8>,
    /// Nanoseconds of audio to drop from its end: its block's `DiscardPadding`, which
    /// belongs to the block's last frame.
    pub discard_padding: Option<i64>,
}

/// The audio track a [`WebmOpusReader`] reads.
struct AudioTrack {
    number: u64,
    head: OpusHead,
}

/// Reads the Opus packets of a `WebM` file's first audio track, in order.
pub struct WebmOpusReader<R> {
    reader: R,
    track: AudioTrack,
    frames: VecDeque<WebmPacket>,
}

impl<R: Read> WebmOpusReader<R> {
    /// Reads `reader`'s headers, up to its track list, and picks its first audio track.
    ///
    /// # Errors
    ///
    /// * [`RemuxError::NoAudioTrack`] if the file has no audio track
    /// * [`RemuxError::NotOpus`] if its first audio track isn't Opus
    /// * [`RemuxError::Invalid`] if it isn't a `WebM` file, it has no track list before
    ///   its first cluster, or the track has no valid `OpusHead`
    /// * [`RemuxError::Io`] if reading fails
    pub fn new(mut reader: R) -> Result<Self, RemuxError> {
        match read_id(&mut reader)? {
            Some(EBML) => {}
            _ => return Err(RemuxError::Invalid("not a WebM file")),
        }
        let size = read_size(&mut reader)?.ok_or(RemuxError::Invalid("unsized EBML header"))?;
        skip(&mut reader, size)?;
        loop {
            let Some(id) = read_id(&mut reader)? else {
                return Err(RemuxError::Invalid("no track list"));
            };
            let size = read_size(&mut reader)?;
            match id {
                SEGMENT => {}
                TRACKS => {
                    let tracks = read_data(&mut reader, size)?;
                    let track = audio_track(&tracks)?;
                    return Ok(Self {
                        reader,
                        track,
                        frames: VecDeque::new(),
                    });
                }
                CLUSTER | SIMPLE_BLOCK | BLOCK_GROUP => {
                    return Err(RemuxError::Invalid("a cluster before the track list"));
                }
                _ => skip(
                    &mut reader,
                    size.ok_or(RemuxError::Invalid("unsized element"))?,
                )?,
            }
        }
    }

    /// The audio track's `OpusHead` (its `CodecPrivate`).
    #[must_use]
    pub const fn head(&self) -> &OpusHead {
        &self.track.head
    }

    /// The next packet of the audio track, or `None` at the end of the file.
    ///
    /// # Errors
    ///
    /// * [`RemuxError::Invalid`] if a block is malformed, or an element other than a
    ///   segment or cluster has an unknown size
    /// * [`RemuxError::Io`] if reading fails, including a file cut off inside an element
    pub fn next_packet(&mut self) -> Result<Option<WebmPacket>, RemuxError> {
        loop {
            if let Some(frame) = self.frames.pop_front() {
                return Ok(Some(frame));
            }
            let Some(id) = read_id(&mut self.reader)? else {
                return Ok(None);
            };
            let size = read_size(&mut self.reader)?;
            match id {
                SEGMENT | CLUSTER => {}
                SIMPLE_BLOCK => {
                    let block = read_data(&mut self.reader, size)?;
                    self.read_block(&block, None)?;
                }
                BLOCK_GROUP => {
                    let group = read_data(&mut self.reader, size)?;
                    let mut block = None;
                    let mut discard_padding = None;
                    for (id, data) in children(&group)? {
                        match id {
                            BLOCK => block = Some(data),
                            DISCARD_PADDING => discard_padding = Some(signed(data)?),
                            _ => {}
                        }
                    }
                    let block =
                        block.ok_or(RemuxError::Invalid("a block group without a block"))?;
                    self.read_block(block, discard_padding)?;
                }
                _ => skip(
                    &mut self.reader,
                    size.ok_or(RemuxError::Invalid("unsized element"))?,
                )?,
            }
        }
    }

    /// Queues the frames of `block` when it is the audio track's, the last one with
    /// the block's `discard_padding`.
    fn read_block(&mut self, block: &[u8], discard_padding: Option<i64>) -> Result<(), RemuxError> {
        let mut rest = block;
        let track = vint(&mut rest)?.ok_or(RemuxError::Invalid("a block of no track"))?;
        if track != self.track.number {
            return Ok(());
        }
        // The timecode (two bytes) and the flags.
        let [_, _, flags, ..] = *rest else {
            return Err(RemuxError::Invalid("a truncated block header"));
        };
        rest = &rest[3..];
        let frames = laced_frames(rest, (flags >> 1) & 0b11)?;
        let last = frames.len() - 1;
        self.frames
            .extend(frames.into_iter().enumerate().map(|(i, data)| WebmPacket {
                data: data.to_vec(),
                discard_padding: if i == last { discard_padding } else { None },
            }));
        Ok(())
    }
}

/// The frames of a block's data (after its header), laced as `lacing` says: none
/// (`0`), Xiph (`1`), fixed-size (`2`), or EBML (`3`).
fn laced_frames(data: &[u8], lacing: u8) -> Result<Vec<&[u8]>, RemuxError> {
    if lacing == 0 {
        return Ok(vec![data]);
    }
    let (&count, mut rest) = data
        .split_first()
        .ok_or(RemuxError::Invalid("a laced block without a frame count"))?;
    let count = usize::from(count) + 1;
    let sizes = match lacing {
        1 => {
            let mut sizes = Vec::with_capacity(count);
            for _ in 1..count {
                let mut size = 0_usize;
                loop {
                    let (&byte, tail) = rest
                        .split_first()
                        .ok_or(RemuxError::Invalid("truncated Xiph lacing"))?;
                    rest = tail;
                    size += usize::from(byte);
                    if byte != 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
            sizes
        }
        2 => {
            if rest.len() % count != 0 {
                return Err(RemuxError::Invalid("fixed-size lacing of uneven frames"));
            }
            vec![rest.len() / count; count - 1]
        }
        _ => {
            let mut sizes = Vec::with_capacity(count);
            if count > 1 {
                let first = vint(&mut rest)?.ok_or(RemuxError::Invalid("unsized EBML lace"))?;
                sizes.push(to_usize(first)?);
            }
            for _ in 2..count {
                let difference = signed_vint(&mut rest)?;
                let previous = i64::try_from(*sizes.last().unwrap_or(&0))
                    .map_err(|_| RemuxError::Invalid("an EBML lace too large"))?;
                let size = previous
                    .checked_add(difference)
                    .and_then(|size| u64::try_from(size).ok())
                    .ok_or(RemuxError::Invalid("a negative EBML lace"))?;
                sizes.push(to_usize(size)?);
            }
            sizes
        }
    };
    let laced: usize = sizes.iter().sum();
    if laced > rest.len() {
        return Err(RemuxError::Invalid("lacing larger than its block"));
    }
    let mut frames = Vec::with_capacity(count);
    for size in sizes {
        let (frame, tail) = rest.split_at(size);
        frames.push(frame);
        rest = tail;
    }
    frames.push(rest);
    Ok(frames)
}

/// The first audio track of a track list (the `Tracks` element's data).
fn audio_track(tracks: &[u8]) -> Result<AudioTrack, RemuxError> {
    for (id, entry) in children(tracks)? {
        if id != TRACK_ENTRY {
            continue;
        }
        let mut number = None;
        let mut kind = None;
        let mut codec = None;
        let mut private = None;
        for (id, data) in children(entry)? {
            match id {
                TRACK_NUMBER => number = Some(unsigned(data)?),
                TRACK_TYPE => kind = Some(unsigned(data)?),
                CODEC_ID => codec = Some(String::from_utf8_lossy(data).into_owned()),
                CODEC_PRIVATE => private = Some(data),
                _ => {}
            }
        }
        if kind != Some(AUDIO_TRACK) {
            continue;
        }
        let codec = codec.unwrap_or_default();
        if codec != OPUS_CODEC {
            return Err(RemuxError::NotOpus(codec));
        }
        let number = number.ok_or(RemuxError::Invalid("an audio track without a number"))?;
        let private = private.ok_or(RemuxError::Invalid("an Opus track without an OpusHead"))?;
        let head =
            OpusHead::parse(private).map_err(|_| RemuxError::Invalid("an invalid OpusHead"))?;
        return Ok(AudioTrack { number, head });
    }
    Err(RemuxError::NoAudioTrack)
}

/// The child elements of a master element's data, as `(id, data)`.
fn children(mut data: &[u8]) -> Result<Vec<(u32, &[u8])>, RemuxError> {
    let mut children = vec![];
    while !data.is_empty() {
        let id = read_id(&mut data)?.ok_or(RemuxError::Invalid("a truncated element"))?;
        let size = read_size(&mut data)?.ok_or(RemuxError::Invalid("an unsized child"))?;
        let size = to_usize(size)?;
        if size > data.len() {
            return Err(RemuxError::Invalid("a child larger than its parent"));
        }
        let (child, rest) = data.split_at(size);
        children.push((id, child));
        data = rest;
    }
    Ok(children)
}

/// The next element id (with its length marker, as Matroska names them), or `None` at
/// the end of `reader`.
fn read_id(reader: &mut impl Read) -> Result<Option<u32>, RemuxError> {
    let mut first = [0_u8];
    if reader.read(&mut first)? == 0 {
        return Ok(None);
    }
    let length = first[0].leading_zeros() + 1;
    if length > 4 {
        return Err(RemuxError::Invalid("an element id longer than four bytes"));
    }
    let mut id = u32::from(first[0]);
    for _ in 1..length {
        let mut byte = [0_u8];
        reader.read_exact(&mut byte)?;
        id = (id << 8) | u32::from(byte[0]);
    }
    Ok(Some(id))
}

/// The next element size, or `None` for an unknown size (all value bits set).
fn read_size(reader: &mut impl Read) -> Result<Option<u64>, RemuxError> {
    let mut first = [0_u8];
    reader.read_exact(&mut first)?;
    let length = first[0].leading_zeros() + 1;
    if length > 8 {
        return Err(RemuxError::Invalid(
            "an element size longer than eight bytes",
        ));
    }
    let marker = 0x80_u8 >> (length - 1);
    let mut value = u64::from(first[0] & !marker);
    let mut unknown = value == u64::from(marker - 1);
    for _ in 1..length {
        let mut byte = [0_u8];
        reader.read_exact(&mut byte)?;
        unknown &= byte[0] == 0xFF;
        value = (value << 8) | u64::from(byte[0]);
    }
    Ok((!unknown).then_some(value))
}

/// An unsigned variable-size integer read off the front of `data`, `None` when it is
/// the reserved all-ones value.
fn vint(data: &mut &[u8]) -> Result<Option<u64>, RemuxError> {
    read_size(data)
}

/// A signed variable-size integer (an EBML lace's size difference) read off the front
/// of `data`: the unsigned value less half its range.
fn signed_vint(data: &mut &[u8]) -> Result<i64, RemuxError> {
    let before = data.len();
    let value = read_size(data)?.ok_or(RemuxError::Invalid("a reserved EBML lace size"))?;
    let length = u32::try_from(before - data.len()).unwrap_or(8);
    let bias = (1_i64 << (7 * length - 1)) - 1;
    let value = i64::try_from(value).map_err(|_| RemuxError::Invalid("an EBML lace too large"))?;
    Ok(value - bias)
}

/// An unsigned integer element's value.
fn unsigned(data: &[u8]) -> Result<u64, RemuxError> {
    if data.len() > 8 {
        return Err(RemuxError::Invalid("an integer longer than eight bytes"));
    }
    Ok(data
        .iter()
        .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte)))
}

/// A signed integer element's value.
fn signed(data: &[u8]) -> Result<i64, RemuxError> {
    if data.len() > 8 {
        return Err(RemuxError::Invalid("an integer longer than eight bytes"));
    }
    let Some(&first) = data.first() else {
        return Ok(0);
    };
    let start = if first & 0x80 == 0 { 0 } else { -1_i64 };
    Ok(data
        .iter()
        .fold(start, |value, byte| (value << 8) | i64::from(*byte)))
}

fn to_usize(value: u64) -> Result<usize, RemuxError> {
    usize::try_from(value).map_err(|_| RemuxError::Invalid("an element too large"))
}

/// The data of an element of `size`, read into memory.
fn read_data(reader: &mut impl Read, size: Option<u64>) -> Result<Vec<u8>, RemuxError> {
    let size = size.ok_or(RemuxError::Invalid("unsized element"))?;
    if size > MAX_ELEMENT {
        return Err(RemuxError::Invalid("an element too large"));
    }
    let mut data = vec![0; to_usize(size)?];
    reader.read_exact(&mut data)?;
    Ok(data)
}

/// Skips `size` bytes of `reader`.
fn skip(reader: &mut impl Read, size: u64) -> Result<(), RemuxError> {
    let skipped = std::io::copy(&mut reader.take(size), &mut std::io::sink())?;
    if skipped < size {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    Ok(())
}
