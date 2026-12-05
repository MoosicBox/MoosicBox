//! Fragmented MP4 (ISO BMFF) packaging of AAC frames.
//!
//! An initialization segment describes the track, and media segments (a
//! `moof` and an `mdat` each) hold runs of frames. Together, in order, they
//! are one playable fragmented MP4.
//!
//! The encoder's priming (the silence it puts before the audio) is signalled
//! with an edit list, so players start at the first sample of the audio and
//! consecutive tracks play without a gap.

use bytes::Bytes;

use super::{
    Timing,
    adts::{AacFormat, FRAME_SAMPLES},
};

/// The one track's id.
const TRACK_ID: u32 = 1;

/// The unity transformation matrix of `mvhd` and `tkhd`.
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// The initialization segment (`ftyp` + `moov`) of frames in `format` with
/// `timing`, encoded at about `bitrate` bits per second.
#[must_use]
pub fn init_segment(format: AacFormat, timing: &Timing, bitrate: u32) -> Vec<u8> {
    let mut out = vec![];
    write_box(&mut out, *b"ftyp", |out| {
        out.extend_from_slice(b"iso6");
        put_u32(out, 0);
        for brand in [b"iso6", b"isom", b"cmfc", b"dash", b"mp41"] {
            out.extend_from_slice(brand);
        }
    });
    write_box(&mut out, *b"moov", |out| {
        mvhd(out, format);
        write_box(out, *b"trak", |out| {
            tkhd(out);
            edts(out, timing);
            write_box(out, *b"mdia", |out| {
                mdhd(out, format);
                hdlr(out);
                write_box(out, *b"minf", |out| {
                    write_full_box(out, *b"smhd", 0, 0, |out| put_u32(out, 0));
                    dinf(out);
                    stbl(out, format, bitrate);
                });
            });
        });
        write_box(out, *b"mvex", |out| {
            if let Some(samples) = timing.samples {
                write_full_box(out, *b"mehd", 1, 0, |out| put_u64(out, samples));
            }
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

/// The media segment (`moof` + `mdat`) numbered `sequence` (from 1) holding
/// `frames`, the first of which is frame `first` of the stream.
#[must_use]
pub fn media_segment(sequence: u32, first: usize, frames: &[Bytes]) -> Vec<u8> {
    let mut out = vec![];
    let mut data_offset_at = 0;
    write_box(&mut out, *b"moof", |out| {
        write_full_box(out, *b"mfhd", 0, 0, |out| put_u32(out, sequence));
        write_box(out, *b"traf", |out| {
            // Default base is moof: offsets count from the start of the moof
            write_full_box(out, *b"tfhd", 0, 0x02_0000, |out| put_u32(out, TRACK_ID));
            write_full_box(out, *b"tfdt", 1, 0, |out| {
                put_u64(out, first as u64 * u64::from(FRAME_SAMPLES));
            });
            // Data offset, and each sample's duration and size
            write_full_box(out, *b"trun", 0, 0x00_0301, |out| {
                put_u32(out, to_u32(frames.len()));
                data_offset_at = out.len();
                put_u32(out, 0);
                for frame in frames {
                    put_u32(out, FRAME_SAMPLES);
                    put_u32(out, to_u32(frame.len()));
                }
            });
        });
    });
    // The first frame follows the moof and the mdat's header
    let data_offset = to_u32(out.len() + 8);
    out[data_offset_at..data_offset_at + 4].copy_from_slice(&data_offset.to_be_bytes());
    write_box(&mut out, *b"mdat", |out| {
        for frame in frames {
            out.extend_from_slice(frame);
        }
    });
    out
}

fn mvhd(out: &mut Vec<u8>, format: AacFormat) {
    write_full_box(out, *b"mvhd", 0, 0, |out| {
        put_u32(out, 0); // creation time
        put_u32(out, 0); // modification time
        put_u32(out, format.sample_rate);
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

/// The edit list: the presentation starts after the encoder's priming and
/// lasts as long as the audio (0, the rest of the media, when that isn't
/// known). The movie and media timescales are both the sample rate.
fn edts(out: &mut Vec<u8>, timing: &Timing) {
    write_box(out, *b"edts", |out| {
        write_full_box(out, *b"elst", 1, 0, |out| {
            put_u32(out, 1);
            put_u64(out, timing.samples.unwrap_or(0));
            put_u64(out, u64::from(timing.priming));
            put_u32(out, 0x0001_0000); // rate 1.0
        });
    });
}

fn mdhd(out: &mut Vec<u8>, format: AacFormat) {
    write_full_box(out, *b"mdhd", 0, 0, |out| {
        put_u32(out, 0); // creation time
        put_u32(out, 0); // modification time
        put_u32(out, format.sample_rate);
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

fn stbl(out: &mut Vec<u8>, format: AacFormat, bitrate: u32) {
    write_box(out, *b"stbl", |out| {
        write_full_box(out, *b"stsd", 0, 0, |out| {
            put_u32(out, 1);
            mp4a(out, format, bitrate);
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

fn mp4a(out: &mut Vec<u8>, format: AacFormat, bitrate: u32) {
    write_box(out, *b"mp4a", |out| {
        out.extend_from_slice(&[0; 6]);
        put_u16(out, 1); // data reference index
        out.extend_from_slice(&[0; 8]);
        put_u16(out, u16::from(format.channels));
        put_u16(out, 16); // sample size
        put_u32(out, 0);
        // A 16.16 fixed point rate; rates above 65535 Hz don't fit, and the
        // decoder config below has the real one
        put_u32(
            out,
            u16::try_from(format.sample_rate).map_or(0, |rate| u32::from(rate) << 16),
        );
        esds(out, format, bitrate);
    });
}

fn esds(out: &mut Vec<u8>, format: AacFormat, bitrate: u32) {
    let config = format.audio_specific_config();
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
    use pretty_assertions::assert_eq;

    use super::{super::adts::AdtsReader, *};

    /// The format of AAC-LC at 48 kHz mono.
    fn format() -> AacFormat {
        let mut reader = AdtsReader::new();
        reader.push(&[0xFF, 0xF1, (1 << 6) | (3 << 2), 1 << 6, 1, 0x1F, 0xFC, 0]);
        reader.next_frame().unwrap();
        reader.format().unwrap()
    }

    const TIMING: Timing = Timing {
        priming: 2_048,
        samples: Some(48_000),
    };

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

    /// The body (after the type) of the first box of type `kind` in `bytes`,
    /// at any depth.
    fn find(bytes: &[u8], kind: [u8; 4]) -> &[u8] {
        let at = bytes.windows(4).position(|x| x == kind).unwrap();
        let size = u32::from_be_bytes(bytes[at - 4..at].try_into().unwrap()) as usize;
        &bytes[at + 4..at - 4 + size]
    }

    #[test]
    fn an_init_segment_is_a_file_type_and_a_movie() {
        let init = init_segment(format(), &TIMING, 128_000);

        let kinds: Vec<_> = boxes(&init).into_iter().map(|(kind, _)| kind).collect();
        assert_eq!(kinds, ["ftyp", "moov"]);
        // The decoder config: LC, 48 kHz (index 3), mono
        let config = [0x05, 2, 0x11, 0x88];
        assert!(init.windows(4).any(|x| x == config));
    }

    #[test]
    fn the_edit_list_skips_the_priming() {
        let init = init_segment(format(), &TIMING, 128_000);

        let elst = find(&init, *b"elst");
        // Version 1, one entry: 48000 samples of presentation from media time 2048
        assert_eq!(elst[0], 1);
        assert_eq!(u32::from_be_bytes(elst[4..8].try_into().unwrap()), 1);
        assert_eq!(u64::from_be_bytes(elst[8..16].try_into().unwrap()), 48_000);
        assert_eq!(u64::from_be_bytes(elst[16..24].try_into().unwrap()), 2_048);
        assert_eq!(elst[24..28], [0, 1, 0, 0]);
        let mehd = find(&init, *b"mehd");
        assert_eq!(u64::from_be_bytes(mehd[4..12].try_into().unwrap()), 48_000);
    }

    #[test]
    fn a_media_segment_points_its_run_at_its_frames() {
        let frames = [Bytes::from_static(&[2]), Bytes::from_static(&[3])];

        let segment = media_segment(2, 2, &frames);

        let found = boxes(&segment);
        assert_eq!(found[0].0, "moof");
        assert_eq!(found[1], ("mdat".to_string(), 8 + 2));
        let moof = found[0].1;
        // The mdat holds the frames, where the run's data offset says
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
