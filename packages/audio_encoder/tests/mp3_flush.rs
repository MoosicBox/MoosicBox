#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(unix, feature = "mp3"))]
//! The MP3 encoder's end of stream flush (issue #137, "strange error flushing buffer").
//!
//! LAME prints that message to standard error when its bitstream is flushed while no new
//! frame has been completed. The legacy MP3 encoder flushed LAME without a gap after every
//! encoded chunk, so chunks too short to complete a frame printed it. The pipeline
//! encoder flushes once, at the end of the stream. These tests read what LAME writes to
//! standard error while encoding streams of every awkward length and check that it never
//! complains, that the stream is still complete, and that the last samples are in it.
//!
//! This file holds a single test because it redirects the process's standard error.

use std::{
    fs::File,
    io::{Cursor, Read, Seek, SeekFrom},
    os::fd::AsRawFd,
};

use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_encoder::pipeline::{encoder, range::RangeProfile};
use moosicbox_audio_pipeline::{
    Chain, Data, Item, Processor, StreamEvent,
    models::{ChannelLayout, Codec, OutputFormat, PortKind, RateControl, SampleFormat, StreamSpec},
    nodes::{CaptureSink, MemorySource},
};
use symphonia::core::formats::probe::Hint;

const LAME_FLUSH_ERROR: &str = "strange error flushing buffer";

/// Runs `f` with the process's standard error sent to a temporary file and returns what
/// was written there.
fn capture_stderr(f: impl FnOnce()) -> String {
    let mut file: File = tempfile::tempfile().unwrap();
    // SAFETY: plain descriptor duplication; the saved descriptor is restored and closed
    // before returning, and nothing else in this test binary writes to standard error
    // concurrently (the file holds one test).
    let saved = unsafe { libc::dup(2) };
    assert!(saved >= 0, "duplicate standard error");
    assert!(unsafe { libc::dup2(file.as_raw_fd(), 2) } >= 0);
    f();
    unsafe {
        libc::dup2(saved, 2);
        libc::close(saved);
    }
    let mut captured = String::new();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.read_to_string(&mut captured).unwrap();
    captured
}

/// A steady 1 kHz tone (a different level per channel), so a lost tail decodes as silence.
fn tone(rate: u32, channels: usize, frames: usize) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|channel| {
            #[allow(clippy::cast_precision_loss)]
            (0..frames)
                .map(|i| {
                    let t = i as f32 / rate as f32;
                    (2.0 * std::f32::consts::PI * 1_000.0 * t).sin()
                        * if channel == 0 { 0.5 } else { -0.4 }
                })
                .collect()
        })
        .collect()
}

/// Encodes `frames` frames of tone through `processor` in `block` frame batches and
/// returns the bytes, checking the stream ends exactly once.
fn encode(processor: Box<dyn Processor>, spec: StreamSpec, frames: usize, block: usize) -> Vec<u8> {
    let source = MemorySource::new(
        spec,
        tone(spec.sample_rate, spec.channels.count() as usize, frames),
    )
    .unwrap()
    .with_block_frames(block);
    let mut chain = Chain::new(source);
    chain.push_boxed(processor);
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    let mut segment = chain.into_segment(sink).unwrap();
    segment.run_to_end().unwrap();
    segment.finish().unwrap();
    let mut bytes = vec![];
    let mut ends = 0;
    for item in captured.take() {
        match item {
            Item::Data(Data::Bytes(chunk)) => {
                assert_eq!(ends, 0, "bytes after the end of stream");
                assert_eq!(chunk.offset, bytes.len() as u64, "contiguous bytes");
                bytes.extend_from_slice(&chunk.data);
            }
            Item::Event(StreamEvent::EndOfStream) => ends += 1,
            _ => {}
        }
    }
    assert_eq!(ends, 1, "one end of stream");
    bytes
}

/// Decodes MP3 `bytes` without gapless trimming into planes.
fn decode(bytes: Vec<u8>) -> Vec<Vec<f32>> {
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let mut options = DecodeOptions::default();
    options.decoder.gapless = false;
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::new(options));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let mut planes: Vec<Vec<f32>> = vec![];
    for item in captured.take() {
        if let Item::Data(Data::Pcm(block)) = item {
            planes.resize(block.channels(), vec![]);
            for (plane, samples) in planes.iter_mut().zip(block.planes()) {
                plane.extend_from_slice(samples);
            }
        }
    }
    planes
}

/// LAME delays its output by its encoder delay (576 frames) plus the MP3 decoder delay
/// (529 frames); the input's last 10 ms must decode at full level after that.
fn assert_tail_present(label: &str, planes: &[Vec<f32>], rate: u32, frames: usize) {
    const DELAY: usize = 576 + 529;
    let window = rate as usize / 100;
    if frames < window * 2 {
        return;
    }
    for (channel, plane) in planes.iter().enumerate() {
        assert!(
            plane.len() >= frames + DELAY,
            "{label}: channel {channel} decoded {} frames, short of {} input frames",
            plane.len(),
            frames
        );
        let tail = &plane[frames + DELAY - window..frames + DELAY];
        let peak = tail.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert!(
            peak > 0.2,
            "{label}: channel {channel} lost its last 10 ms (peak {peak})"
        );
    }
}

/// What issue #137 saw: the legacy encoder's settings (320 kbps with an ID3 tag), fed
/// 100 frame chunks with a gapless flush after each, as its `encode_mp3` did. Flushing
/// when no new frame was completed makes LAME print its error. This pins that the capture
/// sees the message, so its absence below means something.
fn legacy_per_chunk_flush_reports_the_error() -> String {
    use mp3lame_encoder::{Bitrate, Builder, FlushNoGap, Id3Tag, InterleavedPcm};

    capture_stderr(|| {
        let mut builder = Builder::new().unwrap();
        builder.set_num_channels(2).unwrap();
        builder.set_sample_rate(44_100).unwrap();
        builder.set_brate(Bitrate::Kbps320).unwrap();
        builder
            .set_id3_tag(Id3Tag {
                album_art: &[],
                title: b"title",
                artist: &[],
                album: b"album",
                year: b"2025",
                comment: &[],
            })
            .unwrap();
        let mut encoder = builder.build().unwrap();
        let pcm = vec![1_000i16; 2 * 100];
        for _ in 0..4 {
            let mut out = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(100));
            encoder
                .encode_to_vec(InterleavedPcm(&pcm), &mut out)
                .unwrap();
            encoder.flush_to_vec::<FlushNoGap>(&mut out).unwrap();
        }
    })
}

#[test]
fn mp3_end_of_stream_flush_is_clean_and_complete() {
    assert!(
        legacy_per_chunk_flush_reports_the_error().contains(LAME_FLUSH_ERROR),
        "the standard error capture sees LAME's flush error"
    );

    let vbr = {
        let mut format = OutputFormat::new(Codec::Mp3);
        format.params.rate_control = Some(RateControl::VariableQuality { quality: 80 });
        format
    };
    let cbr = OutputFormat::new(Codec::Mp3);
    let stereo = |rate| StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::F32);
    let mono = |rate| StreamSpec::new(rate, ChannelLayout::Mono, SampleFormat::F32);

    let mut cases = vec![];
    for (format, name) in [(&cbr, "cbr"), (&vbr, "vbr")] {
        for spec in [stereo(44_100), stereo(48_000), mono(22_050), mono(8_000)] {
            for (frames, block) in [
                (0, 1),
                (1, 1),
                (37, 37),
                (575, 100),
                (1_152, 1_152),
                (1_153, 1_152),
                (2_304, 64),
                (4_410, 4_410),
                (44_100, 1_000),
                (100_000, 4_096),
            ] {
                cases.push((format.clone(), name, spec, frames, block));
            }
        }
    }

    let mut failures = vec![];
    let stderr = capture_stderr(|| {
        for (format, name, spec, frames, block) in &cases {
            let label = format!(
                "{name} {} Hz {:?}, {frames} frames in {block} frame blocks",
                spec.sample_rate, spec.channels
            );
            let result = std::panic::catch_unwind(|| {
                let bytes = encode(encoder(format).unwrap(), *spec, *frames, *block);
                if *frames == 0 {
                    // An empty track: only the flush runs, and it must stay quiet.
                    return;
                }
                assert!(!bytes.is_empty(), "{label}: no MP3 frames");
                let planes = decode(bytes);
                assert_eq!(
                    planes.len(),
                    spec.channels.count() as usize,
                    "{label}: channels"
                );
                assert_tail_present(&label, &planes, spec.sample_rate, *frames);
            });
            if let Err(panic) = result {
                failures.push(
                    panic
                        .downcast_ref::<String>()
                        .cloned()
                        .unwrap_or_else(|| label.clone()),
                );
            }
        }

        // Range encodes pad with silence to their promised length before the flush.
        for frames in [1u64, 37, 1_152, 44_100] {
            let spec = stereo(44_100);
            let profile = RangeProfile::new(&cbr, &spec, frames).unwrap();
            let start = profile.start(0).unwrap();
            let bytes = encode(
                profile.encoder(&start).unwrap(),
                spec,
                usize::try_from(frames).unwrap(),
                1_000,
            );
            if bytes.len() as u64 != profile.len() {
                failures.push(format!(
                    "range of {frames} frames: {} bytes, promised {}",
                    bytes.len(),
                    profile.len()
                ));
            }
        }
    });

    assert!(failures.is_empty(), "{failures:#?}");
    assert!(
        !stderr.contains(LAME_FLUSH_ERROR),
        "LAME reported a flush error:\n{stderr}"
    );
}
