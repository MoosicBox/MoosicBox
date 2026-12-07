//! Remuxing a `WebM` Opus stream to Ogg Opus, packet for packet.
//!
//! `YouTube`'s Opus formats (itag 251 and the like) are Opus in `WebM`, which few
//! players tag or play as audio. [`webm_opus_to_ogg`] copies every Opus packet as it is
//! into an Ogg Opus stream (an `.opus` file) through the audio pipeline's Ogg writer
//! ([`OggOpusWriter`]): nothing is decoded or encoded again, so the audio is the
//! source's bit for bit. The `WebM` track's `OpusHead` (its `CodecPrivate`) becomes the
//! Ogg identification header, with the encoder delay as its pre-skip, and the last
//! block's `DiscardPadding` trims the end, so the stream decodes to exactly the samples
//! the `WebM` file held.

mod webm;

use std::io::{BufReader, Read, Write};

use moosicbox_ogg_opus::{OggOpusWriter, OpusTags, ogg_crc, packet_duration};
use thiserror::Error;

pub use webm::{WebmOpusReader, WebmPacket};

/// Opus decodes at 48 kHz: sample counts and Ogg granules are at that rate.
const OPUS_RATE: u64 = 48_000;

/// Errors remuxing a `WebM` Opus stream.
#[derive(Debug, Error)]
pub enum RemuxError {
    /// Reading or writing failed, or the Ogg writer refused a packet.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The input isn't a valid `WebM` file.
    #[error("Invalid WebM: {0}")]
    Invalid(&'static str),
    /// The input has no audio track.
    #[error("The WebM has no audio track")]
    NoAudioTrack,
    /// The input's audio isn't Opus.
    #[error("The WebM's audio is {0:?}, not Opus")]
    NotOpus(String),
    /// The input's audio track has no packets.
    #[error("The WebM's audio track has no packets")]
    Empty,
}

/// What [`webm_opus_to_ogg`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemuxedOpus {
    /// How many packets were copied.
    pub packets: u64,
    /// The samples the stream decodes to (per channel, at 48 kHz): the packets' less the
    /// pre-skip and the end's discard padding.
    pub samples: u64,
    /// The encoder delay the decoder skips, in samples at 48 kHz.
    pub pre_skip: u16,
    /// The channel count.
    pub channels: u8,
}

/// Copies the Opus packets of the `WebM` stream `input` into an Ogg Opus stream written
/// to `output`, with `tags` as its comment header (see the [module docs](self)).
///
/// # Errors
///
/// * [`RemuxError::NoAudioTrack`] if `input` has no audio track, and
///   [`RemuxError::NotOpus`] if its first audio track isn't Opus
/// * [`RemuxError::Empty`] if the track has no packets
/// * [`RemuxError::Invalid`] if `input` isn't a valid `WebM` file, or its padding and
///   pre-skip are longer than its audio
/// * [`RemuxError::Io`] if reading or writing fails, or a packet isn't a valid Opus
///   packet
pub fn webm_opus_to_ogg(
    input: impl Read,
    output: impl Write,
    tags: &OpusTags,
) -> Result<RemuxedOpus, RemuxError> {
    let mut reader = WebmOpusReader::new(BufReader::new(input))?;
    let head = reader.head().clone();
    let pre_skip = head.pre_skip;
    let channels = head.channels;
    let serial = ogg_crc(&head.encode()?);
    let mut writer = OggOpusWriter::new(output, head, tags, serial)?;

    let mut packets = 0_u64;
    let mut decoded = 0_u64;
    let mut end_padding = 0_u64;
    while let Some(packet) = reader.next_packet()? {
        let duration = u64::from(packet_duration(&packet.data)?);
        writer.write_packet(&packet.data)?;
        packets += 1;
        decoded += duration;
        // Only the last packet's padding trims the stream: Ogg can only shorten its last
        // packet.
        end_padding = packet
            .discard_padding
            .map_or(0, padding_samples)
            .min(duration);
    }
    if packets == 0 {
        return Err(RemuxError::Empty);
    }

    let samples = decoded
        .checked_sub(u64::from(pre_skip) + end_padding)
        .ok_or(RemuxError::Invalid("padding longer than the audio"))?;
    writer.finish(samples)?.flush()?;

    Ok(RemuxedOpus {
        packets,
        samples,
        pre_skip,
        channels,
    })
}

/// The samples (at 48 kHz) a `DiscardPadding` of `nanoseconds` drops, to the nearest;
/// none for a negative one (which would drop from the start).
fn padding_samples(nanoseconds: i64) -> u64 {
    u64::try_from(nanoseconds).map_or(0, |nanoseconds| {
        (u128::from(nanoseconds) * u128::from(OPUS_RATE) + 500_000_000)
            .checked_div(1_000_000_000)
            .and_then(|samples| u64::try_from(samples).ok())
            .unwrap_or(u64::MAX)
    })
}

#[cfg(test)]
mod tests;
