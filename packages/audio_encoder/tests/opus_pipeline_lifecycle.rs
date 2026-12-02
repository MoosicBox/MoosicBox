#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "opus")]
//! The pipeline Opus encoder's stream lifecycle: the audible clock (final granule minus
//! pre-skip) is exactly the input length however the input is chunked or resampled,
//! controls never move it and a rejected control leaves the bytes untouched, the bytes
//! are exactly the stream encoder's, family one input is reordered before multistream
//! coding, partial tails decode to their exact length at every rate and packet duration,
//! and a failing sink or bad input fails the run, naming the node, for good.

use std::{io::Cursor, num::NonZeroU32};

use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_encoder::{
    opus_stream::{
        EncoderControl, EncoderMode, MultistreamLayout, OpusEncodeConfig, OpusEncodeMode,
        OpusMultistreamEncodeConfig, OpusStreamEncoder,
    },
    pipeline::opus::{OpusControls, OpusEncoder, OpusSettings},
};
use moosicbox_audio_pipeline::{
    Chain, Data, Emitter, ErrorKind, FormatInfo, Item, Negotiated, PipelineError, Processor, Pull,
    Result, SeekTarget, Segment, Sink, Source, StreamEvent,
    models::{
        ChannelLayout, Epoch, Format, MediaPos, NodeDescriptor, NodeId, PortKind, SampleFormat,
        StreamSpec,
    },
    nodes::{CaptureHandle, CaptureSink, MemorySource},
    segment::{processor_descriptor, sink_descriptor, source_descriptor},
};
use moosicbox_ogg_opus::OggOpusReader;
use symphonia::core::formats::probe::Hint;

/// `channels` planes of `frames` frames; channel `c` is a sine at `330 + 110c` Hz.
fn planes(rate: u32, channels: usize, frames: usize) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|channel| {
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            (0..frames)
                .map(|i| {
                    let t = i as f64 / f64::from(rate);
                    ((std::f64::consts::TAU * (330.0 + 110.0 * channel as f64) * t).sin() * 0.2)
                        as f32
                })
                .collect()
        })
        .collect()
}

const fn stereo(rate: u32) -> StreamSpec {
    StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::F32)
}

const fn layout(channels: usize) -> ChannelLayout {
    if channels == 1 {
        ChannelLayout::Mono
    } else {
        ChannelLayout::Stereo
    }
}

/// Emits `planes` in blocks of exactly `chunks` frames (zero-frame blocks included).
struct ChunkSource {
    spec: StreamSpec,
    planes: Vec<Vec<f32>>,
    chunks: Vec<usize>,
    next: usize,
    position: usize,
}

impl ChunkSource {
    fn new(spec: StreamSpec, planes: Vec<Vec<f32>>, chunks: &[usize]) -> Self {
        assert_eq!(chunks.iter().sum::<usize>(), planes[0].len());
        Self {
            spec,
            planes,
            chunks: chunks.to_vec(),
            next: 0,
            position: 0,
        }
    }

    /// Silence or a tone, `chunks` frames at a time.
    fn of(spec: StreamSpec, chunks: &[usize], silent: bool) -> Self {
        let frames = chunks.iter().sum();
        let channels = usize::from(spec.channels.count());
        let planes = if silent {
            vec![vec![0.0; frames]; channels]
        } else {
            planes(spec.sample_rate, channels, frames)
        };
        Self::new(spec, planes, chunks)
    }
}

impl Source for ChunkSource {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("chunk_source", PortKind::Pcm)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Pcm(self.spec)))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        let Some(&frames) = self.chunks.get(self.next) else {
            return Ok(Pull::End);
        };
        let rate = NonZeroU32::new(self.spec.sample_rate).unwrap();
        let mut block =
            out.pool()
                .block(self.spec, frames, MediaPos::new(self.position as u64, rate));
        for (channel, plane) in block.planes_mut().enumerate() {
            plane.copy_from_slice(&self.planes[channel][self.position..self.position + frames]);
        }
        self.next += 1;
        self.position += frames;
        out.emit(Data::Pcm(block))?;
        Ok(if self.next == self.chunks.len() {
            Pull::End
        } else {
            Pull::More
        })
    }
}

/// A change to the controls in effect.
type Change = fn(EncoderControl) -> EncoderControl;

/// Changes the encoder's controls as the audio passes: after `frames` frames, applies
/// `change` to the controls then in effect.
struct Trigger {
    controls: OpusControls,
    changes: Vec<(usize, Change)>,
    seen: usize,
}

impl Processor for Trigger {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("trigger", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let before = self.seen;
        self.seen += data.frames() as usize;
        for (after, change) in &self.changes {
            if before < *after && self.seen >= *after {
                self.controls
                    .set(change(self.controls.control().expect("negotiated")));
            }
        }
        out.emit(data)
    }
}

/// Builds `source -> [before] -> encoder -> sink`.
fn segment(
    source: impl Source,
    before: Option<Trigger>,
    encoder: OpusEncoder,
    sink: impl Sink,
) -> Segment {
    let mut chain = Chain::new(source);
    if let Some(before) = before {
        chain.push(before);
    }
    chain.push(encoder);
    chain.into_segment(sink).unwrap()
}

/// The captured bytes, checking that they arrived contiguously and that the stream
/// ended exactly once.
fn bytes_of(captured: &CaptureHandle) -> Vec<u8> {
    let mut bytes = vec![];
    let mut ends = 0;
    for item in captured.take() {
        match item {
            Item::Data(Data::Bytes(chunk)) => {
                assert_eq!(chunk.offset, bytes.len() as u64, "chunks are contiguous");
                bytes.extend_from_slice(&chunk.data);
            }
            Item::Event(StreamEvent::EndOfStream) => ends += 1,
            _ => {}
        }
    }
    assert_eq!(ends, 1, "the stream ends once");
    bytes
}

fn encode(source: impl Source, before: Option<Trigger>, encoder: OpusEncoder) -> Vec<u8> {
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    let mut segment = segment(source, before, encoder, sink);
    segment.run_to_end().unwrap();
    // Finishing again delivers nothing more.
    segment.finish().unwrap();
    bytes_of(&captured)
}

fn default_encoder() -> OpusEncoder {
    OpusEncoder::new(OpusSettings::default().output_format())
}

/// The audible length: the final page's granule position minus the pre-skip.
fn audible(bytes: &[u8]) -> u64 {
    let last = bytes.windows(4).rposition(|w| w == b"OggS").unwrap();
    assert_eq!(
        bytes[last + 5] & 0x04,
        0x04,
        "the last page ends the stream"
    );
    let granule = u64::from_le_bytes(bytes[last + 6..last + 14].try_into().unwrap());
    // The OpusHead packet fills the first page after its 28 header bytes.
    assert_eq!(&bytes[28..36], b"OpusHead");
    let pre_skip = u16::from_le_bytes(bytes[38..40].try_into().unwrap());
    granule - u64::from(pre_skip)
}

/// The audio packets of an Ogg Opus stream.
fn packets(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut reader = OggOpusReader::new(Cursor::new(bytes)).unwrap();
    let mut packets = vec![];
    while let Some(packet) = reader.next_packet().unwrap() {
        packets.push(packet.data);
    }
    packets
}

/// The coding mode a packet's TOC byte names.
fn packet_mode(packet: &[u8]) -> EncoderMode {
    match packet[0] >> 3 {
        0..=11 => EncoderMode::Silk,
        12..=15 => EncoderMode::Hybrid,
        _ => EncoderMode::Celt,
    }
}

/// Decodes through the pipeline (gapless), optionally after seeking to frame `seek` of
/// the 48 kHz output; returns the decoded planes.
fn decode(bytes: Vec<u8>, seek: Option<u64>) -> Vec<Vec<f32>> {
    let mut hint = Hint::new();
    hint.with_extension("opus");
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    if let Some(frame) = seek {
        segment
            .seek(
                SeekTarget::Position(MediaPos::new(frame, NonZeroU32::new(48_000).unwrap())),
                Epoch(1),
            )
            .unwrap();
    }
    segment.run_to_end().unwrap();
    let mut planes: Vec<Vec<f32>> = vec![];
    for item in captured.take() {
        if let Item::Data(Data::Pcm(block)) = item {
            assert_eq!(block.spec().sample_rate, 48_000);
            planes.resize(block.channels(), vec![]);
            for (plane, samples) in planes.iter_mut().zip(block.planes()) {
                plane.extend_from_slice(samples);
            }
        }
    }
    planes
}

fn audible_signal(planes: &[Vec<f32>]) -> bool {
    planes
        .iter()
        .all(|plane| plane.iter().any(|x| x.abs() > 0.001))
}

#[test]
fn auto_controls_keep_the_output_clock_and_rejections_change_nothing() {
    let auto = OpusSettings {
        mode: OpusEncodeMode::Auto,
        bitrate: Some(192_000),
        ..OpusSettings::default()
    }
    .output_format();

    // The bitrate drops twice while silent fullband stereo plays; the native Auto mode
    // (libopus's mode decision) codes it as CELT throughout, and the clock is untouched.
    let encoder = OpusEncoder::new(auto.clone());
    let controls = encoder.controls();
    let trigger = Trigger {
        controls: controls.clone(),
        changes: vec![
            (960, |c| EncoderControl {
                bitrate: 64_000,
                ..c
            }),
            (1_920, |c| EncoderControl {
                bitrate: 32_000,
                ..c
            }),
        ],
        seen: 0,
    };
    let bytes = encode(
        ChunkSource::of(stereo(48_000), &[960, 960, 537], true),
        Some(trigger),
        encoder,
    );
    assert_eq!(controls.take_rejection(), None);
    assert_eq!(controls.control().unwrap().bitrate, 32_000);
    assert_eq!(controls.active_mode(), Some(EncoderMode::Celt));
    assert!(
        packets(&bytes)
            .iter()
            .all(|p| packet_mode(p) == EncoderMode::Celt)
    );
    assert_eq!(audible(&bytes), 2_457);

    // A rejected control is transactional: the stream, and the controls in effect, are
    // exactly what they are without it, also through the resampler.
    for (rate, chunks) in [(48_000, [960, 1_497]), (44_100, [1, 2_456])] {
        let encode_with = |reject: bool| {
            let encoder = OpusEncoder::new(auto.clone());
            let controls = encoder.controls();
            let trigger = reject.then(|| Trigger {
                controls: controls.clone(),
                changes: vec![(chunks[0], |c| EncoderControl { bitrate: 0, ..c })],
                seen: 0,
            });
            let bytes = encode(
                ChunkSource::of(stereo(rate), &chunks, true),
                trigger,
                encoder,
            );
            (bytes, controls)
        };
        let (rejected, controls) = encode_with(true);
        assert!(controls.take_rejection().is_some(), "{rate}: reported");
        let (accepted, plain) = encode_with(false);
        assert_eq!(plain.take_rejection(), None);
        assert_eq!(controls.control(), plain.control(), "{rate}");
        assert_eq!(rejected, accepted, "{rate}");
        assert_eq!(
            audible(&rejected),
            2_457 * 48_000 / u64::from(rate),
            "{rate}"
        );
    }
}

#[test]
fn an_empty_first_block_changes_nothing() {
    for rate in [48_000, 44_100] {
        let tone = |chunks: &[usize]| {
            encode(
                ChunkSource::new(stereo(rate), planes(rate, 2, 2_457), chunks),
                None,
                default_encoder(),
            )
        };
        let bytes = tone(&[0, 2_457]);
        assert_eq!(bytes, tone(&[2_457]), "{rate}");
        assert_eq!(audible(&bytes), 2_457 * 48_000 / u64::from(rate), "{rate}");
    }
}

#[test]
fn resampled_arbitrary_chunks_keep_the_exact_audible_clock() {
    let mut first: Option<Vec<u8>> = None;
    for chunks in [vec![2_457], vec![1, 7, 19, 2_430], vec![960, 960, 537]] {
        let bytes = encode(
            ChunkSource::of(stereo(44_100), &chunks, false),
            None,
            default_encoder(),
        );
        assert_eq!(audible(&bytes), 2_457 * 48_000 / 44_100, "{chunks:?}");
        let planes = decode(bytes.clone(), None);
        assert_eq!(planes[0].len(), 2_674, "{chunks:?}");
        assert!(audible_signal(&planes), "{chunks:?}");
        // How the input is split does not change the encoding.
        match &first {
            Some(first) => assert_eq!(&bytes, first, "{chunks:?}"),
            None => first = Some(bytes),
        }
    }
}

#[test]
fn bytes_match_the_stream_encoder() {
    let pcm = planes(48_000, 2, 2_457);
    let interleaved: Vec<f32> = (0..2_457).flat_map(|i| [pcm[0][i], pcm[1][i]]).collect();
    let mut direct = OpusStreamEncoder::new(Vec::new(), OpusEncodeConfig::default()).unwrap();
    direct.write(&interleaved).unwrap();
    let expected = direct.finish().unwrap().unwrap();
    for block in [1, 480, 2_457] {
        let source = MemorySource::new(stereo(48_000), pcm.clone())
            .unwrap()
            .with_block_frames(block);
        assert_eq!(encode(source, None, default_encoder()), expected, "{block}");
    }
}

#[test]
fn family_one_positioned_pcm_is_reordered_before_multistream_encoding() {
    let config = OpusMultistreamEncodeConfig {
        sample_rate: 48_000,
        frame_size: 960,
        layout: MultistreamLayout::new(2, 1, vec![0, 2, 1]).unwrap(),
        bitrates: vec![64_000, 64_000],
        mapping_family: 1,
    };
    // Front left, front right, centre, each distinct.
    let planes: Vec<Vec<f32>> = (0..3_u16)
        .map(|channel| {
            (0..2_457_u16)
                .map(|frame| (f32::from(frame) * f32::from(channel + 1) * 0.03).sin() * 0.1)
                .collect()
        })
        .collect();
    // Vorbis order is left, centre, right.
    let pcm: Vec<f32> = (0..2_457)
        .flat_map(|frame| [0, 2, 1].map(|channel| planes[channel][frame]))
        .collect();
    let mut direct = OpusStreamEncoder::new_multistream(Vec::new(), config.clone()).unwrap();
    direct.write(&pcm).unwrap();
    let expected = direct.finish().unwrap().unwrap();

    let spec = StreamSpec::new(48_000, ChannelLayout::Discrete(3), SampleFormat::F32);
    let source = MemorySource::new(spec, planes).unwrap();
    assert_eq!(
        encode(source, None, OpusEncoder::multistream(config)),
        expected
    );
}

#[test]
fn partial_tail_decodes_with_exact_length() {
    for channels in [1, 2] {
        let spec = StreamSpec::new(48_000, layout(channels), SampleFormat::F32);
        let source = MemorySource::new(spec, planes(48_000, channels, 2_457)).unwrap();
        let bytes = encode(source, None, default_encoder());
        assert_eq!(audible(&bytes), 2_457);
        let planes = decode(bytes, None);
        assert_eq!(planes.len(), channels);
        assert!(planes.iter().all(|plane| plane.len() == 2_457));
        assert!(audible_signal(&planes));
    }
}

#[test]
fn input_rate_and_short_frame_clock_matrix() {
    for rate in [8_000_u32, 12_000, 16_000, 24_000, 48_000] {
        for frame_tenths_ms in [25, 50, 100, 200] {
            for channels in [1, 2] {
                let case = format!("rate={rate} frame={frame_tenths_ms} channels={channels}");
                let frame_size = rate as usize * frame_tenths_ms as usize / 10_000;
                let frames = frame_size * 5 + frame_size / 3;
                let settings = OpusSettings {
                    frame_tenths_ms,
                    ..OpusSettings::default()
                };
                let spec = StreamSpec::new(rate, layout(channels), SampleFormat::F32);
                let source = MemorySource::new(spec, planes(rate, channels, frames)).unwrap();
                let bytes = encode(source, None, OpusEncoder::new(settings.output_format()));
                // Coded at the input rate (no resampler), decoded at 48 kHz.
                let count = frames * (48_000 / rate) as usize;
                assert_eq!(audible(&bytes), count as u64, "{case}");
                let decoded = decode(bytes.clone(), None);
                assert_eq!(decoded.len(), channels, "{case}");
                assert!(decoded.iter().all(|p| p.len() == count), "{case}");
                assert!(audible_signal(&decoded), "{case}");

                // A seek lands exactly: the rest decodes to the same samples.
                let target = count / 2;
                let sought = decode(bytes, Some(target as u64));
                assert_eq!(sought.len(), channels, "{case}");
                for (channel, plane) in sought.iter().enumerate() {
                    assert!(plane[..] == decoded[channel][target..], "{case}");
                }
            }
        }
    }
}

#[test]
fn native_rate_input_finishes_once() {
    let source = MemorySource::new(stereo(24_000), planes(24_000, 2, 1_200)).unwrap();
    let bytes = encode(source, None, default_encoder());
    let mut ends = 0;
    let mut offset = 0;
    while offset < bytes.len() {
        assert_eq!(&bytes[offset..offset + 4], b"OggS");
        if bytes[offset + 5] & 0x04 != 0 {
            ends += 1;
        }
        let segments = usize::from(bytes[offset + 26]);
        let body: usize = bytes[offset + 27..offset + 27 + segments]
            .iter()
            .map(|len| usize::from(*len))
            .sum();
        offset += 27 + segments + body;
    }
    assert_eq!(ends, 1, "one end-of-stream page");
    let planes = decode(bytes, None);
    assert!(planes.iter().all(|plane| plane.len() == 2_400));
}

/// Fails at a chosen point; counts what it consumed.
struct FailingSink {
    fail_on: Fail,
    chunks: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    items: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[derive(Clone, Copy, Debug)]
enum Fail {
    /// On the nth byte chunk (1-based).
    Chunk(usize),
    /// On the end of stream (the final flush).
    End,
}

impl Sink for FailingSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("failing_sink", PortKind::Bytes)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        self.items.fetch_add(1, SeqCst);
        let failed = match (&item, self.fail_on) {
            (Item::Data(Data::Bytes(_)), Fail::Chunk(n)) => {
                self.chunks.fetch_add(1, SeqCst) + 1 == n
            }
            (Item::Event(StreamEvent::EndOfStream), Fail::End) => true,
            _ => false,
        };
        if failed {
            return Err(PipelineError::new(
                ErrorKind::Io,
                format!("test sink failure on {:?}", self.fail_on),
            ));
        }
        Ok(())
    }
}

fn node_named(segment: &Segment, name: &str) -> NodeId {
    segment
        .describe()
        .nodes
        .into_iter()
        .find_map(|(id, node)| (node.name == name).then_some(id))
        .unwrap()
}

#[test]
fn sink_failures_are_terminal_and_name_the_sink() {
    for fail_on in [Fail::Chunk(1), Fail::Chunk(2), Fail::End] {
        let items = std::sync::Arc::default();
        let sink = FailingSink {
            fail_on,
            chunks: std::sync::Arc::default(),
            items: std::sync::Arc::clone(&items),
        };
        let source = MemorySource::new(stereo(48_000), planes(48_000, 2, 2_457))
            .unwrap()
            .with_block_frames(480);
        let mut segment = segment(source, None, default_encoder(), sink);
        let error = segment.run_to_end().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Io, "{fail_on:?}");
        assert_eq!(
            error.node,
            Some(node_named(&segment, "failing_sink")),
            "{fail_on:?}: {error}"
        );
        // Nothing more flows: no further pulls, no end of stream after the failure.
        let consumed = items.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(segment.step().unwrap(), Pull::End, "{fail_on:?}");
        segment.finish().unwrap();
        assert_eq!(
            items.load(std::sync::atomic::Ordering::SeqCst),
            consumed,
            "{fail_on:?}"
        );
    }
}

#[test]
fn non_finite_pcm_is_an_encode_error_naming_the_encoder() {
    let mut pcm = planes(48_000, 2, 2_457);
    pcm[1][1_000] = f32::NAN;
    let source = MemorySource::new(stereo(48_000), pcm).unwrap();
    let (sink, _captured) = CaptureSink::new(PortKind::Bytes);
    let mut segment = segment(source, None, default_encoder(), sink);
    let error = segment.run_to_end().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Encode, "{error}");
    assert_eq!(
        error.node,
        Some(node_named(&segment, "opus_encoder")),
        "{error}"
    );
    assert_eq!(segment.step().unwrap(), Pull::End);
}
