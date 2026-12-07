#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "opus", feature = "aac"))]
//! Characterization of the containers YouTube serves (spec/media Phase 0 spike): Opus in
//! WebM, AAC in MP4 next to an H.264 video track, and AAC in plain and fragmented MP4,
//! through the pipeline decode nodes (`SymphoniaDemuxer -> SymphoniaDecoder`).
//!
//! What holds:
//!
//! * AAC in MP4 decodes and seeks with a video track first in the container: the demuxer
//!   skips the video track and never fails because of it.
//! * The probe sniffs the container, so the extension hint does not change the result.
//! * An MP4 with its `moov` atom at the end cannot be read from a source that can't seek;
//!   a fast-start or fragmented MP4 can.
//! * Opus in WebM decodes and seeks, with or without a VP9 track first. symphonia's
//!   Matroska reader describes the channels as `Channels::Discrete`; `moosicbox_opus`
//!   takes the speaker layout from the `OpusHead` when the counts agree (spec/media
//!   Phase 2; the Phase 0 spike found it rejected).
//!
//! The fixtures and how they were made are in `tests/fixtures/README.md`.

use std::{fs::File, num::NonZeroU32, path::PathBuf, time::Duration};

use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_pipeline::{
    Chain, Data, ErrorKind, Item, PipelineError, Pull, SeekTarget, Segment, StreamEvent,
    models::{ChannelLayout, Epoch, MediaPos, PortKind},
    nodes::{CaptureHandle, CaptureSink},
};
use pretty_assertions::assert_eq;
use symphonia::core::{
    formats::probe::Hint,
    io::{MediaSource, ReadOnlySource},
};

/// 2 s of 48 kHz audio plus the AAC encoder's 1024 priming and 256 padding frames (the
/// decoder isn't gapless by default, so they stay).
const AAC_FRAMES: usize = 97_280;
/// Frames decoded after seeking an AAC fixture to 1 s.
const AAC_FRAMES_AFTER_1S: usize = 49_280;
/// A sine at FFmpeg's default amplitude of 1/8, as AAC decodes it.
const AAC_PEAK: f32 = 0.126;

/// 2 s of 48 kHz Opus plus one 20 ms packet's worth of frames the decoder doesn't trim
/// (it isn't gapless by default).
const OPUS_FRAMES: usize = 96_960;
/// Frames decoded after seeking an Opus fixture to 1 s: everything after the first
/// second of what the decoder produces (positions count decoded frames, the codec delay's
/// included, so a seek lands where playing from the start would be; spec/youtube Phase 9).
const OPUS_FRAMES_AFTER_1S: usize = OPUS_FRAMES - 48_000;
/// A sine at FFmpeg's default amplitude of 1/8, as Opus decodes it (FFmpeg's own decode
/// of the same file peaks at -20.9 dBFS).
const OPUS_PEAK: f32 = 0.0897;

/// Every extension hint the server could give today, and none.
const HINTS: [Option<&str>; 7] = [
    Some("mp4"),
    Some("m4a"),
    Some("webm"),
    Some("mkv"),
    Some("opus"),
    Some("flac"),
    None,
];

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

const fn rate() -> NonZeroU32 {
    NonZeroU32::new(48_000).unwrap()
}

#[derive(Debug, Clone, Copy)]
enum Input {
    /// The file, which can seek.
    Seekable,
    /// The file through a source that can't seek, like a plain HTTP body.
    Forward,
}

fn segment(name: &str, extension: Option<&str>, input: Input) -> (Segment, CaptureHandle) {
    let mut hint = Hint::new();
    if let Some(extension) = extension {
        hint.with_extension(extension);
    }
    let file = File::open(fixture(name)).unwrap();
    let source: Box<dyn MediaSource> = match input {
        Input::Seekable => Box::new(file),
        Input::Forward => Box::new(ReadOnlySource::new(file)),
    };
    let mut chain = Chain::new(SymphoniaDemuxer::new(source, hint));
    chain.push(SymphoniaDecoder::new(DecodeOptions::default()));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    (chain.into_segment(sink).unwrap(), captured)
}

/// What reached the sink.
#[derive(Debug, Default)]
struct Decoded {
    frames: usize,
    first_pts: Option<MediaPos>,
    rates: Vec<u32>,
    layouts: Vec<ChannelLayout>,
    peak: f32,
    end_of_streams: usize,
}

impl Decoded {
    fn collect(&mut self, items: Vec<Item>) {
        for item in items {
            match item {
                Item::Data(Data::Pcm(block)) => {
                    self.first_pts.get_or_insert(block.pts());
                    let spec = block.spec();
                    if !self.rates.contains(&spec.sample_rate) {
                        self.rates.push(spec.sample_rate);
                    }
                    if !self.layouts.contains(&spec.channels) {
                        self.layouts.push(spec.channels);
                    }
                    self.frames += block.frames();
                    self.peak = block
                        .plane(0)
                        .iter()
                        .fold(self.peak, |peak, sample| peak.max(sample.abs()));
                }
                Item::Event(StreamEvent::EndOfStream) => self.end_of_streams += 1,
                _ => {}
            }
        }
    }

    fn assert_whole_aac(&self, what: &str) {
        assert_eq!(self.frames, AAC_FRAMES, "{what}");
        assert_eq!(self.first_pts, Some(MediaPos::new(0, rate())), "{what}");
        assert_eq!(self.rates, [48_000], "{what}");
        assert_eq!(self.layouts, [ChannelLayout::Stereo], "{what}");
        assert!((self.peak - AAC_PEAK).abs() < 0.01, "{what}: {}", self.peak);
        assert_eq!(self.end_of_streams, 1, "{what}");
    }

    fn assert_whole_opus(&self, what: &str) {
        assert_eq!(self.frames, OPUS_FRAMES, "{what}");
        assert_eq!(self.first_pts, Some(MediaPos::new(0, rate())), "{what}");
        assert_eq!(self.rates, [48_000], "{what}");
        assert_eq!(self.layouts, [ChannelLayout::Stereo], "{what}");
        assert!(
            (self.peak - OPUS_PEAK).abs() < 0.005,
            "{what}: {}",
            self.peak
        );
        assert_eq!(self.end_of_streams, 1, "{what}");
    }
}

fn decode(name: &str, extension: Option<&str>, input: Input) -> Result<Decoded, PipelineError> {
    let (mut segment, captured) = segment(name, extension, input);
    segment.start()?;
    segment.run_to_end()?;
    let mut decoded = Decoded::default();
    decoded.collect(captured.take());
    Ok(decoded)
}

/// Decodes the first block, seeks to `to`, and decodes the rest.
fn decode_after_seek(name: &str, to: Duration) -> (MediaPos, Decoded) {
    let (mut segment, captured) = segment(name, None, Input::Seekable);
    segment.start().unwrap();
    let mut before = Decoded::default();
    while before.frames == 0 {
        assert_eq!(segment.step().unwrap(), Pull::More, "nothing decoded");
        before.collect(captured.take());
    }
    let landed = segment
        .seek(SeekTarget::Time(to), Epoch(1))
        .unwrap()
        .expect("the demuxer reports where the seek landed");
    segment.run_to_end().unwrap();
    let mut after = Decoded::default();
    after.collect(captured.take());
    (landed, after)
}

#[test_log::test]
fn aac_in_mp4_with_a_video_track_first_decodes_whatever_the_hint() {
    for hint in HINTS {
        decode("h264_aac.mp4", hint, Input::Seekable)
            .unwrap()
            .assert_whole_aac(&format!("{hint:?}"));
    }
}

#[test_log::test]
fn aac_in_mp4_with_a_video_track_seeks() {
    let (landed, decoded) = decode_after_seek("h264_aac.mp4", Duration::from_secs(1));
    assert_eq!(landed, MediaPos::new(48_000, rate()));
    assert_eq!(decoded.first_pts, Some(MediaPos::new(48_000, rate())));
    assert_eq!(decoded.frames, AAC_FRAMES_AFTER_1S);
    assert_eq!(decoded.end_of_streams, 1);
}

#[test_log::test]
fn audio_only_and_fragmented_mp4_decode_and_seek() {
    for name in ["sine_aac.m4a", "sine_aac_fragmented.m4a"] {
        for hint in HINTS {
            decode(name, hint, Input::Seekable)
                .unwrap()
                .assert_whole_aac(&format!("{name} {hint:?}"));
        }
        let (landed, decoded) = decode_after_seek(name, Duration::from_secs(1));
        assert_eq!(landed, MediaPos::new(48_000, rate()), "{name}");
        assert_eq!(decoded.frames, AAC_FRAMES_AFTER_1S, "{name}");
    }
}

#[test_log::test]
fn a_forward_only_source_needs_the_moov_atom_up_front() {
    // Fast start (moov first) and fragmented MP4 stream from the front.
    for name in ["h264_aac.mp4", "sine_aac_fragmented.m4a"] {
        decode(name, None, Input::Forward)
            .unwrap()
            .assert_whole_aac(name);
    }
    // With the moov atom at the end, the reader would have to seek to it.
    let error = decode("sine_aac.m4a", None, Input::Forward).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(error.message.contains("missing moov atom"), "{error:?}");
}

#[test_log::test]
fn opus_in_webm_decodes_whatever_the_hint_and_input() {
    for name in ["sine_opus.webm", "vp9_opus.webm"] {
        for input in [Input::Seekable, Input::Forward] {
            for hint in HINTS {
                let what = format!("{name} {input:?} {hint:?}");
                // The container probes, the Opus track is selected (past the VP9 one), and
                // the decoder takes its speaker layout from the `OpusHead`.
                decode(name, hint, input)
                    .unwrap_or_else(|error| panic!("{what}: {error:?}"))
                    .assert_whole_opus(&what);
            }
        }
    }
}

#[test_log::test]
fn opus_in_webm_seeks() {
    for name in ["sine_opus.webm", "vp9_opus.webm"] {
        let (landed, decoded) = decode_after_seek(name, Duration::from_secs(1));
        assert_eq!(landed, MediaPos::new(48_000, rate()), "{name}");
        assert_eq!(
            decoded.first_pts,
            Some(MediaPos::new(48_000, rate())),
            "{name}"
        );
        assert_eq!(decoded.frames, OPUS_FRAMES_AFTER_1S, "{name}");
        assert_eq!(decoded.layouts, [ChannelLayout::Stereo], "{name}");
        assert_eq!(decoded.end_of_streams, 1, "{name}");
    }
}
