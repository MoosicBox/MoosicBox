//! libopus-equivalent CBR packet sizing and packet framing.
//!
//! These mirror `opus_encode_native`'s CBR byte rounding and frame splitting,
//! `encode_multiframe_packet`'s per-frame budget and the repacketizer's
//! `opus_repacketizer_out_range_impl` (without extensions or self-delimiting),
//! so native packets have the sizes and frame-count codes libopus produces.

use crate::{Error, Result};

/// Largest Opus frame, including its TOC byte (RFC 6716 section 3.4, R2).
pub(super) const MAX_FRAME_BYTES: usize = 1276;

/// Largest CBR packet libopus forms: `opus_encode_native` bounds its output
/// buffer to six maximal frames. The native encoder behaves as if the caller
/// supplied at least this much space.
pub(super) const MAX_PACKET_BYTES: usize = MAX_FRAME_BYTES * 6;

/// libopus's `12 * Fs / frame_size`, exact for every legal duration.
const fn frame_rate12(frame_size_48k: usize) -> usize {
    576_000 / frame_size_48k
}

/// CBR packet size in bytes (TOC included) for a bitrate already clamped by
/// `OPUS_SET_BITRATE`: the nearest byte, bounded by [`MAX_PACKET_BYTES`].
pub(super) const fn cbr_bytes(bitrate: u32, frame_size_48k: usize) -> usize {
    let rate12 = frame_rate12(frame_size_48k);
    let bytes = (12 * bitrate as usize / 8 + rate12 / 2) / rate12;
    if bytes > MAX_PACKET_BYTES {
        MAX_PACKET_BYTES
    } else {
        bytes
    }
}

/// libopus's effective CBR bitrate for a packet size (`st->bitrate_bps`).
pub(super) const fn cbr_bitrate(bytes: usize, frame_size_48k: usize) -> u32 {
    (bytes * frame_rate12(frame_size_48k) * 8 / 12) as u32
}

/// Bitrate whose truncated per-frame size is exactly `bytes`.
pub(super) const fn frame_bitrate(bytes: usize, frame_size_48k: usize) -> u32 {
    (bytes * 384_000 / frame_size_48k) as u32
}

/// Whether libopus emits a TOC-only "PLC" packet because the budget cannot
/// code anything useful (`opus_encode_native`).
pub(super) const fn libopus_plc(bytes: usize, frame_size_48k: usize) -> bool {
    let frame_rate = 48_000 / frame_size_48k;
    let bitrate = cbr_bitrate(bytes, frame_size_48k) as usize;
    bytes < 3
        || bitrate < 3 * frame_rate * 8
        || (frame_rate < 50 && (bytes * frame_rate < 300 || bitrate < 2400))
}

/// libopus's `max_rate` (`frame_rate * max_data_bytes * 8`, with the
/// integer frame rate) for a CBR packet.
pub(super) const fn libopus_max_rate(bytes: usize, frame_size_48k: usize) -> usize {
    48_000 / frame_size_48k * bytes * 8
}

/// Constituent-frame budget of a CBR multi-frame packet, from libopus's
/// `encode_multiframe_packet` path: each frame may use the smaller of its
/// share of the bitrate and an equal share of the packet after the worst-case
/// framing overhead, and at most one maximal frame.
pub(super) const fn multiframe_frame_bytes(
    packet_bytes: usize,
    frames: usize,
    frame_size_48k: usize,
) -> usize {
    let header = if frames == 2 { 3 } else { 2 + (frames - 1) * 2 };
    let sum = (frames + packet_bytes).saturating_sub(header);
    let bitrate = cbr_bitrate(packet_bytes, frame_size_48k * frames) as usize;
    let share = 3 * bitrate / (3 * 8 * 48_000 / frame_size_48k);
    let bytes = if share < sum / frames {
        share
    } else {
        sum / frames
    };
    if bytes > MAX_FRAME_BYTES {
        MAX_FRAME_BYTES
    } else {
        bytes
    }
}

fn invalid(message: &str) -> Error {
    Error::Unsupported(format!("Opus packet framing: {message}"))
}

fn push_size(size: usize, output: &mut Vec<u8>) {
    if size < 252 {
        output.push(size as u8);
    } else {
        let first = 252 + (size & 3);
        output.push(first as u8);
        output.push(((size - first) >> 2) as u8);
    }
}

/// Join single-frame packets into one packet with libopus's framing, padding
/// it to exactly `maximum` bytes when `pad` is set (as CBR does).
///
/// # Errors
/// * Returns `Unsupported` if a packet is not a single code 0 frame, the TOC
///   configurations differ, a frame exceeds 1275 bytes, or the frames do not
///   fit in `maximum` bytes.
pub(super) fn repacketize(packets: &[Vec<u8>], maximum: usize, pad: bool) -> Result<Vec<u8>> {
    let first = packets.first().ok_or_else(|| invalid("no frames"))?;
    let toc = first[0] & 0xfc;
    let mut frames = Vec::with_capacity(packets.len());
    for packet in packets {
        if packet.is_empty() || packet[0] & 0xfc != toc || packet[0] & 3 != 0 {
            return Err(invalid("constituent frames must be code 0 with one TOC"));
        }
        frames.push(&packet[1..]);
    }
    join(toc, &frames, maximum, pad)
}

/// Pad an unpadded packet to exactly `maximum` bytes, as libopus's
/// `opus_packet_pad` does for CBR: its frames are joined again with padding.
///
/// # Errors
/// * Returns `Unsupported` for a malformed or already padded packet, or one
///   that does not fit in `maximum` bytes.
pub(super) fn pad(packet: &[u8], maximum: usize) -> Result<Vec<u8>> {
    let (&toc, data) = packet
        .split_first()
        .ok_or_else(|| invalid("empty packet"))?;
    let read_size = |data: &[u8]| -> Result<(usize, usize)> {
        match data {
            [first, ..] if *first < 252 => Ok((usize::from(*first), 1)),
            [first, second, ..] => Ok((usize::from(*first) + 4 * usize::from(*second), 2)),
            _ => Err(invalid("truncated frame length")),
        }
    };
    let frames: Vec<&[u8]> = match toc & 3 {
        0 => vec![data],
        1 => {
            if data.len() % 2 != 0 {
                return Err(invalid("odd code 1 packet"));
            }
            let (a, b) = data.split_at(data.len() / 2);
            vec![a, b]
        }
        2 => {
            let (length, used) = read_size(data)?;
            let rest = data
                .get(used..)
                .ok_or_else(|| invalid("truncated packet"))?;
            if length > rest.len() {
                return Err(invalid("truncated packet"));
            }
            let (a, b) = rest.split_at(length);
            vec![a, b]
        }
        _ => {
            let (&header, mut rest) = data.split_first().ok_or_else(|| invalid("truncated"))?;
            if header & 0x40 != 0 {
                return Err(invalid("packet is already padded"));
            }
            let count = usize::from(header & 63);
            if count == 0 {
                return Err(invalid("no frames"));
            }
            let mut lengths = Vec::with_capacity(count);
            if header & 0x80 != 0 {
                for _ in 0..count - 1 {
                    let (length, used) = read_size(rest)?;
                    lengths.push(length);
                    rest = &rest[used..];
                }
                let used: usize = lengths.iter().sum();
                lengths.push(
                    rest.len()
                        .checked_sub(used)
                        .ok_or_else(|| invalid("truncated packet"))?,
                );
            } else {
                if rest.len() % count != 0 {
                    return Err(invalid("uneven CBR frames"));
                }
                lengths.resize(count, rest.len() / count);
            }
            let mut frames = Vec::with_capacity(count);
            for length in lengths {
                let (frame, tail) = rest.split_at(length);
                frames.push(frame);
                rest = tail;
            }
            frames
        }
    };
    join(toc & 0xfc, &frames, maximum, true)
}

/// libopus's `opus_repacketizer_out_range_impl` for frames sharing `toc`.
fn join(toc: u8, frames: &[&[u8]], maximum: usize, pad: bool) -> Result<Vec<u8>> {
    if frames.is_empty() || frames.len() > 48 {
        return Err(invalid("invalid frame count"));
    }
    if frames.iter().any(|frame| frame.len() >= MAX_FRAME_BYTES) {
        return Err(invalid("frame exceeds 1275 bytes"));
    }
    let count = frames.len();
    let lengths: Vec<usize> = frames.iter().map(|frame| frame.len()).collect();
    let mut output = Vec::with_capacity(maximum);
    let mut total;
    if count == 1 {
        total = lengths[0] + 1;
        output.push(toc);
    } else if count == 2 && lengths[0] == lengths[1] {
        total = 2 * lengths[0] + 1;
        output.push(toc | 1);
    } else {
        total = lengths[0] + lengths[1] + 2 + usize::from(lengths[0] >= 252);
        output.push(toc | 2);
        push_size(lengths[0], &mut output);
    }
    if count > 2 || (pad && total < maximum) {
        output.clear();
        let vbr = lengths.iter().any(|&length| length != lengths[0]);
        if vbr {
            total = 2
                + lengths[..count - 1]
                    .iter()
                    .map(|&length| 1 + usize::from(length >= 252) + length)
                    .sum::<usize>()
                + lengths[count - 1];
            output.extend([toc | 3, count as u8 | 0x80]);
        } else {
            total = count * lengths[0] + 2;
            output.extend([toc | 3, count as u8]);
        }
        if total > maximum {
            return Err(invalid("frames exceed the packet budget"));
        }
        let padding = if pad { maximum - total } else { 0 };
        if padding != 0 {
            output[1] |= 0x40;
            let full = (padding - 1) / 255;
            if total + full + 1 > maximum {
                return Err(invalid("padding exceeds the packet budget"));
            }
            output.extend(std::iter::repeat_n(255, full));
            output.push((padding - 255 * full - 1) as u8);
            total += padding;
        }
        if vbr {
            for &length in &lengths[..count - 1] {
                push_size(length, &mut output);
            }
        }
    }
    if total > maximum {
        return Err(invalid("frames exceed the packet budget"));
    }
    for frame in frames {
        output.extend_from_slice(frame);
    }
    output.resize(total, 0);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cbr_bytes_round_to_the_nearest_byte_like_libopus() {
        // 24.1 kbit/s at 2.5 ms is 7.53 bytes: libopus codes 8 (native once 7).
        assert_eq!(cbr_bytes(24_100, 120), 8);
        assert_eq!(cbr_bytes(24_000, 120), 8);
        assert_eq!(cbr_bytes(23_900, 120), 7);
        assert_eq!(cbr_bytes(16_200, 960), 41);
        assert_eq!(cbr_bytes(600_000, 5760), MAX_PACKET_BYTES);
        assert_eq!(cbr_bitrate(481, 2880), 64_133);
    }

    #[test]
    fn multiframe_budgets_follow_encode_multiframe_packet() {
        // 64 kbit/s: 40 ms is 320 bytes, two 159-byte frames.
        assert_eq!(multiframe_frame_bytes(320, 2, 960), 159);
        // 60 ms is 480 bytes, three 159-byte frames.
        assert_eq!(multiframe_frame_bytes(480, 3, 960), 159);
        // Frames never exceed 1276 bytes.
        assert_eq!(multiframe_frame_bytes(3000, 2, 960), 1276);
    }

    #[test]
    fn padding_matches_the_repacketizer() {
        let frame = |length: usize| {
            let mut packet = vec![0xf8_u8];
            packet.extend((0..length).map(|value| value as u8 | 1));
            packet
        };
        // Code 0 fitting exactly stays code 0.
        assert_eq!(repacketize(&[frame(9)], 10, true).unwrap().len(), 10);
        assert_eq!(repacketize(&[frame(9)], 10, true).unwrap()[0], 0xf8);
        // One byte short: code 3, one frame, no padding flag.
        let packet = repacketize(&[frame(8)], 10, true).unwrap();
        assert_eq!(&packet[..2], &[0xfb, 0x01]);
        // Further short: padding length byte then zeros.
        let packet = repacketize(&[frame(0)], 10, true).unwrap();
        assert_eq!(packet, vec![0xfb, 0x41, 7, 0, 0, 0, 0, 0, 0, 0]);
        // Two equal frames, padded: code 3 CBR with two padding bytes.
        let packet = repacketize(&[frame(158), frame(158)], 320, true).unwrap();
        assert_eq!(&packet[..3], &[0xfb, 0x42, 1]);
        assert_eq!(packet.len(), 320);
        // Unequal frames: code 3 VBR.
        let packet = repacketize(&[frame(3), frame(4), frame(5)], 20, true).unwrap();
        assert_eq!(&packet[..5], &[0xfb, 0xc3, 3, 3, 4]);
        assert_eq!(packet.len(), 20);
        // Large padding uses 255 continuation bytes.
        let packet = repacketize(&[frame(1)], 600, true).unwrap();
        assert_eq!(&packet[..5], &[0xfb, 0x41, 255, 255, 86]);
        assert!(repacketize(&[frame(20)], 10, true).is_err());
    }
}
