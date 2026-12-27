//! Shared helpers for the player's Opus integration tests: encoding on the audio
//! pipeline, and playing Ogg Opus bytes through the player's own track path (the file
//! opened by [`moosicbox_player::session::open_track`], fed through a [`Sequencer`]).
#![allow(dead_code)]

use std::{
    io::Cursor,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_pipeline::{
    Chain, Data, Item, PipelineError, Processor, Sink, StreamEvent,
    models::{ChannelLayout, NodeDescriptor, PortKind, SampleFormat, StreamSpec, TrackTag},
    nodes::{CaptureSink, MemorySource, SequencedTrack, Sequencer},
    segment::sink_descriptor,
};
use moosicbox_music_models::{AudioFormat, PlaybackQuality};
use moosicbox_player::session::{TrackLocation, open_track};
use symphonia::core::formats::probe::Hint;

/// A decoded block as the output received it: its channel count and interleaved samples.
pub type Block = (usize, Vec<f32>);

/// The decode options the local player plays with.
pub fn player_decode_options() -> DecodeOptions {
    DecodeOptions {
        decoder: symphonia::core::codecs::audio::AudioDecoderOptions::default().verify(true),
    }
}

/// An Ogg Opus file that is removed when dropped.
pub struct TempOpus(PathBuf);

impl TempOpus {
    pub fn new(bytes: &[u8]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "moosicbox_player_opus_{}_{}.opus",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }

    pub fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for TempOpus {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Plays `bytes` as a local Ogg Opus track through the player (from `seek` seconds, or
/// the start) into `sink`. The track is opened exactly as the player opens a local file.
///
/// # Errors
///
/// * If the track cannot be opened, decoding fails, or `sink` fails
pub fn play_into(
    bytes: &[u8],
    seek: Option<f64>,
    sink: impl Sink,
    quality: AudioFormat,
) -> Result<(), PipelineError> {
    let file = Arc::new(TempOpus::new(bytes));
    let (sequencer, control) = Sequencer::new(StreamSpec::new(
        48_000,
        ChannelLayout::Stereo,
        SampleFormat::F32,
    ));
    let opened = Arc::clone(&file);
    control.append([SequencedTrack {
        tag: TrackTag(1),
        start: seek.map_or(Duration::ZERO, Duration::from_secs_f64),
        open: Arc::new(move |start, _| {
            open_track(
                &TrackLocation::File(opened.path()),
                moosicbox_music_api::models::StreamFormat::from_audio_format(AudioFormat::Opus),
                PlaybackQuality::new(quality),
                player_decode_options(),
                start,
            )
        }),
        crossfade_into: false,
    }]);
    let result = Chain::new(sequencer)
        .into_segment(sink)?
        .run_to_end()
        .map(drop);
    drop(file);
    result
}

/// The decoded blocks of [`play_into`] with a capturing output.
///
/// # Errors
///
/// * See [`play_into`]
pub fn play_blocks_result(bytes: &[u8], seek: Option<f64>) -> Result<Vec<Block>, PipelineError> {
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    play_into(bytes, seek, sink, AudioFormat::Source)?;
    Ok(blocks(captured.take()))
}

/// The decoded blocks the player outputs for `bytes`.
pub fn play_blocks(bytes: &[u8], seek: Option<f64>) -> Vec<Block> {
    play_blocks_result(bytes, seek).unwrap()
}

/// The decoded audio the player outputs for `bytes`, one plane per channel.
pub fn play(bytes: &[u8], seek: Option<f64>) -> Vec<Vec<f32>> {
    planes(&play_blocks(bytes, seek))
}

/// The decoded blocks among captured items, after exactly one end of stream.
pub fn blocks(items: Vec<Item>) -> Vec<Block> {
    let ends = items
        .iter()
        .filter(|item| matches!(item, Item::Event(StreamEvent::EndOfStream)))
        .count();
    assert_eq!(ends, 1, "a played track ends exactly once");
    items
        .into_iter()
        .filter_map(|item| match item {
            Item::Data(Data::Pcm(block)) => {
                let mut pcm = vec![0.0; block.frames() * block.channels()];
                block.write_interleaved(&mut pcm);
                Some((block.channels(), pcm))
            }
            _ => None,
        })
        .collect()
}

/// Deinterleaves `blocks` (all with the same channel count) into planes.
pub fn planes(blocks: &[Block]) -> Vec<Vec<f32>> {
    let Some(channels) = blocks.first().map(|(channels, _)| *channels) else {
        return vec![];
    };
    let mut planes = vec![Vec::new(); channels];
    for (count, pcm) in blocks {
        assert_eq!(*count, channels, "the channel count changed mid-track");
        for frame in pcm.chunks_exact(channels) {
            for (plane, sample) in planes.iter_mut().zip(frame) {
                plane.push(*sample);
            }
        }
    }
    planes
}

/// Decodes `bytes` from memory on the pipeline (demuxer and decoder, no player), into
/// planes.
///
/// # Errors
///
/// * If demuxing or decoding fails
pub fn decode_memory(bytes: Vec<u8>) -> Result<Vec<Vec<f32>>, PipelineError> {
    let mut hint = Hint::new();
    hint.with_extension("opus");
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::new(player_decode_options()));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink)?.run_to_end()?;
    Ok(planes(&blocks(captured.take())))
}

/// Encodes `planes` (`spec`) through `processors` then `encoder`, delivered in blocks of
/// `block_frames`, and returns the encoded bytes.
///
/// # Errors
///
/// * If any node fails
pub fn encode_result(
    spec: StreamSpec,
    planes: Vec<Vec<f32>>,
    block_frames: usize,
    processors: Vec<Box<dyn Processor>>,
    encoder: impl Processor,
) -> Result<Vec<u8>, PipelineError> {
    let source = MemorySource::new(spec, planes)?.with_block_frames(block_frames);
    let mut chain = Chain::new(source);
    for processor in processors {
        chain.push_boxed(processor);
    }
    chain.push(encoder);
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    chain.into_segment(sink)?.run_to_end()?;
    Ok(captured.take_bytes())
}

/// Re-encodes Ogg Opus `bytes`: decoded from memory, then passed through `processors`
/// and encoded by `encoder`.
///
/// # Errors
///
/// * If any node fails
pub fn transcode(
    bytes: Vec<u8>,
    processors: Vec<Box<dyn Processor>>,
    encoder: impl Processor,
) -> Result<Vec<u8>, PipelineError> {
    let mut hint = Hint::new();
    hint.with_extension("opus");
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::new(player_decode_options()));
    for processor in processors {
        chain.push_boxed(processor);
    }
    chain.push(encoder);
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    chain.into_segment(sink)?.run_to_end()?;
    Ok(captured.take_bytes())
}

/// A stream spec of `channels` at `rate`.
pub const fn spec(rate: u32, channels: usize) -> StreamSpec {
    #[allow(clippy::cast_possible_truncation)]
    StreamSpec::new(
        rate,
        ChannelLayout::from_count(channels as u16),
        SampleFormat::F32,
    )
}

/// The Ogg CRC of `bytes` (the checksum field zeroed).
pub fn ogg_crc(bytes: &[u8]) -> u32 {
    let mut crc = 0_u32;
    for byte in bytes {
        crc ^= u32::from(*byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Recomputes the CRC of the page at `bytes[start..end]`.
pub fn recrc(bytes: &mut [u8], start: usize, end: usize) {
    bytes[start + 22..start + 26].fill(0);
    let crc = ogg_crc(&bytes[start..end]);
    bytes[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
}

/// An output that accepts nothing: it counts the audio it was given and fails on it.
pub struct FailingOutput {
    pub writes: Arc<AtomicUsize>,
    pub ends: Arc<AtomicUsize>,
}

impl Sink for FailingOutput {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("failing_output", PortKind::Pcm)
    }

    fn negotiate(
        &mut self,
        input: &moosicbox_audio_pipeline::FormatInfo,
    ) -> moosicbox_audio_pipeline::Result<moosicbox_audio_pipeline::Negotiated> {
        Ok(moosicbox_audio_pipeline::Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> moosicbox_audio_pipeline::Result<()> {
        match item {
            Item::Data(Data::Pcm(_)) => {
                self.writes.fetch_add(1, Ordering::SeqCst);
                Err(PipelineError::from_source(
                    moosicbox_audio_pipeline::ErrorKind::Io,
                    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "output rejected PCM"),
                ))
            }
            Item::Event(StreamEvent::EndOfStream) => {
                self.ends.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Plays `bytes` into a [`FailingOutput`] and checks the failure stops playback: the
/// pipeline fails naming the output, after exactly one write and no end of stream.
pub fn assert_output_failure_propagates(bytes: &[u8]) {
    let writes = Arc::new(AtomicUsize::new(0));
    let ends = Arc::new(AtomicUsize::new(0));
    let error = play_into(
        bytes,
        None,
        FailingOutput {
            writes: Arc::clone(&writes),
            ends: Arc::clone(&ends),
        },
        AudioFormat::Source,
    )
    .expect_err("an output failure must not become a successful end of stream");
    // The sequencer is node 0; the output is the next node.
    assert_eq!(
        error.node,
        Some(moosicbox_audio_pipeline::models::NodeId(1)),
        "{error}"
    );
    assert!(error.message.contains("output rejected PCM"), "{error}");
    assert_eq!(
        writes.load(Ordering::SeqCst),
        1,
        "must stop at the first output error"
    );
    assert_eq!(
        ends.load(Ordering::SeqCst),
        0,
        "failed playback must not reach a successful end of stream"
    );
}
