//! Fragmented MP4 (ISO BMFF) packaging of AAC frames.
//!
//! An initialization segment describes the track, and media segments (a
//! `moof` and an `mdat` each) hold runs of frames. Together, in order, they
//! are one playable fragmented MP4.

use std::ops::Range;

use super::adts::{AacTrack, FRAME_SAMPLES};

/// The one track's id.
const TRACK_ID: u32 = 1;

/// The unity transformation matrix of `mvhd` and `tkhd`.
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// The initialization segment (`ftyp` + `moov`) for `track`.
#[must_use]
pub fn init_segment(track: &AacTrack) -> Vec<u8> {
    let mut out = vec![];
    write_box(&mut out, *b"ftyp", |out| {
        out.extend_from_slice(b"iso6");
        put_u32(out, 0);
        for brand in [b"iso6", b"isom", b"cmfc", b"dash", b"mp41"] {
            out.extend_from_slice(brand);
        }
    });
    write_box(&mut out, *b"moov", |out| {
        mvhd(out, track);
        write_box(out, *b"trak", |out| {
            tkhd(out);
            write_box(out, *b"mdia", |out| {
                mdhd(out, track);
                hdlr(out);
                write_box(out, *b"minf", |out| {
                    write_full_box(out, *b"smhd", 0, 0, |out| put_u32(out, 0));
                    dinf(out);
                    stbl(out, track);
                });
            });
        });
        write_box(out, *b"mvex", |out| {
            write_full_box(out, *b"mehd", 1, 0, |out| {
                put_u64(out, track.frame_count() as u64 * u64::from(FRAME_SAMPLES));
            });
            write_full_box(out, *b"trex", 0, 0, |out| {
                put_u32(out, TRACK_ID);
                // Sample description 1, frames of 1024 samples, sizes given per
                // frame, and every frame a sync sample
                put_u32(out, 1);
                put_u32(out, FRAME_SAMPLES);
                put_u32(out, 0);
                put_u32(out, 0);
            });
        });
    });
    out
}

/// The media segment (`moof` + `mdat`) holding `frames` of `track`, numbered
/// `sequence` (from 1).
#[must_use]
pub fn media_segment(track: &AacTrack, sequence: u32, frames: Range<usize>) -> Vec<u8> {
    let mut out = vec![];
    let mut data_offset_at = 0;
    write_box(&mut out, *b"moof", |out| {
        write_full_box(out, *b"mfhd", 0, 0, |out| put_u32(out, sequence));
        write_box(out, *b"traf", |out| {
            // Default base is moof: offsets count from the start of the moof
            write_full_box(out, *b"tfhd", 0, 0x02_0000, |out| put_u32(out, TRACK_ID));
            write_full_box(out, *b"tfdt", 1, 0, |out| {
                put_u64(out, frames.start as u64 * u64::from(FRAME_SAMPLES));
            });
            // Data offset, and each sample's duration and size
            write_full_box(out, *b"trun", 0, 0x00_0301, |out| {
                put_u32(out, to_u32(frames.len()));
                data_offset_at = out.len();
                put_u32(out, 0);
                for index in frames.clone() {
                    put_u32(out, FRAME_SAMPLES);
                    put_u32(out, to_u32(track.frame(index).len()));
                }
            });
        });
    });
    // The first frame follows the moof and the mdat's header
    let data_offset = to_u32(out.len() + 8);
    out[data_offset_at..data_offset_at + 4].copy_from_slice(&data_offset.to_be_bytes());
    write_box(&mut out, *b"mdat", |out| {
        for index in frames {
            out.extend_from_slice(track.frame(index));
        }
    });
    out
}

fn mvhd(out: &mut Vec<u8>, track: &AacTrack) {
    write_full_box(out, *b"mvhd", 0, 0, |out| {
        put_u32(out, 0); // creation time
        put_u32(out, 0); // modification time
        put_u32(out, track.sample_rate);
        put_u32(out, 0); // duration: the fragments hold it
        put_u32(out, 0x0001_0000); // rate 1.0
        put_u16(out, 0x0100); // volume 1.0
        out.extend_from_slice(&[0; 10]);
        for value in MATRIX {
            put_u32(out, value);
        }
        out.extend_from_slice(&[0; 24]);
        put_u32(out, TRACK_ID + 1); // next track id
    });
}

fn tkhd(out: &mut Vec<u8>) {
    // Enabled, in the movie
    write_full_box(out, *b"tkhd", 0, 0x00_0003, |out| {
        put_u32(out, 0); // creation time
        put_u32(out, 0); // modification time
        put_u32(out, TRACK_ID);
        put_u32(out, 0);
        put_u32(out, 0); // duration: the fragments hold it
        out.extend_from_slice(&[0; 8]);
        put_u16(out, 0); // layer
        put_u16(out, 1); // alternate group
        put_u16(out, 0x0100); // volume 1.0
        put_u16(out, 0);
        for value in MATRIX {
            put_u32(out, value);
        }
        put_u32(out, 0); // width
        put_u32(out, 0); // height
    });
}

fn mdhd(out: &mut Vec<u8>, track: &AacTrack) {
    write_full_box(out, *b"mdhd", 0, 0, |out| {
        put_u32(out, 0); // creation time
        put_u32(out, 0); // modification time
        put_u32(out, track.sample_rate);
        put_u32(out, 0); // duration: the fragments hold it
        put_u16(out, 0x55C4); // language: und
        put_u16(out, 0);
    });
}

fn hdlr(out: &mut Vec<u8>) {
    write_full_box(out, *b"hdlr", 0, 0, |out| {
        put_u32(out, 0);
        out.extend_from_slice(b"soun");
        out.extend_from_slice(&[0; 12]);
        out.extend_from_slice(b"SoundHandler\0");
    });
}

fn dinf(out: &mut Vec<u8>) {
    write_box(out, *b"dinf", |out| {
        write_full_box(out, *b"dref", 0, 0, |out| {
            put_u32(out, 1);
            // The media data is in this file
            write_full_box(out, *b"url ", 0, 1, |_| {});
        });
    });
}

fn stbl(out: &mut Vec<u8>, track: &AacTrack) {
    write_box(out, *b"stbl", |out| {
        write_full_box(out, *b"stsd", 0, 0, |out| {
            put_u32(out, 1);
            mp4a(out, track);
        });
        // The samples are all in the fragments
        write_full_box(out, *b"stts", 0, 0, |out| put_u32(out, 0));
        write_full_box(out, *b"stsc", 0, 0, |out| put_u32(out, 0));
        write_full_box(out, *b"stsz", 0, 0, |out| {
            put_u32(out, 0);
            put_u32(out, 0);
        });
        write_full_box(out, *b"stco", 0, 0, |out| put_u32(out, 0));
    });
}

fn mp4a(out: &mut Vec<u8>, track: &AacTrack) {
    write_box(out, *b"mp4a", |out| {
        out.extend_from_slice(&[0; 6]);
        put_u16(out, 1); // data reference index
        out.extend_from_slice(&[0; 8]);
        put_u16(out, u16::from(track.channels));
        put_u16(out, 16); // sample size
        put_u32(out, 0);
        // A 16.16 fixed point rate; rates above 65535 Hz don't fit, and the
        // decoder config below has the real one
        put_u32(
            out,
            u16::try_from(track.sample_rate).map_or(0, |rate| u32::from(rate) << 16),
        );
        esds(out, track);
    });
}

fn esds(out: &mut Vec<u8>, track: &AacTrack) {
    let config = track.audio_specific_config();
    let bitrate = u32::try_from(track.bitrate()).unwrap_or(u32::MAX);
    write_full_box(out, *b"esds", 0, 0, |out| {
        // ES descriptor: the decoder config and sync layer config descriptors
        out.extend_from_slice(&[0x03, 3 + 19 + 3]);
        put_u16(out, 0); // ES id
        out.push(0); // flags
        // Decoder config descriptor: MPEG-4 audio, an audio stream
        out.extend_from_slice(&[0x04, 13 + 4, 0x40, 0x15]);
        out.extend_from_slice(&[0; 3]); // buffer size
        put_u32(out, bitrate); // max bitrate
        put_u32(out, bitrate); // average bitrate
        // Decoder specific info: the AudioSpecificConfig
        out.extend_from_slice(&[0x05, 2]);
        out.extend_from_slice(&config);
        // Sync layer config descriptor: predefined for MP4
        out.extend_from_slice(&[0x06, 1, 0x02]);
    });
}

/// Writes a box of type `kind` whose body `body` writes.
fn write_box(out: &mut Vec<u8>, kind: [u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    put_u32(out, 0);
    out.extend_from_slice(&kind);
    body(out);
    let size = to_u32(out.len() - start);
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

/// Writes a full box (one with a version and flags).
fn write_full_box(
    out: &mut Vec<u8>,
    kind: [u8; 4],
    version: u8,
    flags: u32,
    body: impl FnOnce(&mut Vec<u8>),
) {
    write_box(out, kind, |out| {
        put_u32(out, (u32::from(version) << 24) | (flags & 0x00FF_FFFF));
        body(out);
    });
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// A size or count as a box field. Segments are a few seconds of audio, far
/// below 4 GiB.
fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pretty_assertions::assert_eq;

    use super::*;

    /// A track of `count` frames of AAC-LC at 48 kHz mono, each holding its
    /// index as one byte.
    fn track(count: u8) -> AacTrack {
        let mut data = vec![];
        for index in 0..count {
            data.extend_from_slice(&[0xFF, 0xF1, (1 << 6) | (3 << 2), 1 << 6, 1, 0x1F, 0xFC]);
            data.push(index);
        }
        AacTrack::from_adts(Bytes::from(data)).unwrap()
    }

    /// The top-level boxes of `bytes`: their types and sizes.
    fn boxes(bytes: &[u8]) -> Vec<(String, usize)> {
        let mut boxes = vec![];
        let mut position = 0;
        while position < bytes.len() {
            let size =
                u32::from_be_bytes(bytes[position..position + 4].try_into().unwrap()) as usize;
            let kind = String::from_utf8_lossy(&bytes[position + 4..position + 8]).to_string();
            boxes.push((kind, size));
            position += size;
        }
        assert_eq!(position, bytes.len());
        boxes
    }

    #[test]
    fn an_init_segment_is_a_file_type_and_a_movie() {
        let init = init_segment(&track(3));

        let kinds: Vec<_> = boxes(&init).into_iter().map(|(kind, _)| kind).collect();
        assert_eq!(kinds, ["ftyp", "moov"]);
        // The decoder config: LC, 48 kHz (index 3), mono
        let config = [0x05, 2, 0x11, 0x88];
        assert!(init.windows(4).any(|x| x == config));
    }

    #[test]
    fn a_media_segment_points_its_run_at_its_frames() {
        let track = track(5);

        let segment = media_segment(&track, 2, 2..4);

        let found = boxes(&segment);
        assert_eq!(found[0].0, "moof");
        assert_eq!(found[1], ("mdat".to_string(), 8 + 2));
        let moof = found[0].1;
        // The mdat holds frames 2 and 3, where the run's data offset says
        assert_eq!(&segment[moof + 8..], [2, 3]);
        let trun = segment.windows(4).position(|x| x == b"trun").unwrap();
        let offset = &segment[trun + 12..trun + 16];
        assert_eq!(
            u32::from_be_bytes(offset.try_into().unwrap()) as usize,
            moof + 8
        );
        // The decode time of frame 2
        let tfdt = segment.windows(4).position(|x| x == b"tfdt").unwrap();
        let time = &segment[tfdt + 8..tfdt + 16];
        assert_eq!(u64::from_be_bytes(time.try_into().unwrap()), 2 * 1_024);
    }
}
