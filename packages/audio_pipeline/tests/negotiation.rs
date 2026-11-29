#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "resample")]
//! Automatic format conversion during negotiation (spec/audio-pipeline Phase 4.1).

use std::num::NonZeroU32;

use moosicbox_audio_pipeline::{
    Chain, Data, Emitter, FormatConstraint, FormatInfo, Item, Negotiated, Pull, Result, Sink,
    Source, StreamEvent,
    models::{ChannelLayout, Format, MediaPos, NodeDescriptor, PortKind, SampleFormat, StreamSpec},
    node::pcm_spec,
    nodes::{Gain, MemorySource},
    segment::{sink_descriptor, source_descriptor},
};
use pretty_assertions::assert_eq;
use switchy_thread::sync::{Arc, Mutex};

/// (first position, position rate, frames, channels) per received block.
type BlockLog = Arc<Mutex<Vec<(u64, u32, usize, usize)>>>;

/// A device-like sink that only takes 48 kHz stereo, recording what it receives.
struct DeviceSink {
    formats: Arc<Mutex<Vec<StreamSpec>>>,
    blocks: BlockLog,
}

impl Sink for DeviceSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("device", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        if spec.sample_rate == 48_000 && spec.channels == ChannelLayout::Stereo {
            self.formats.lock().unwrap().push(spec);
            Ok(Negotiated::accept(input))
        } else {
            Ok(Negotiated::Requires(FormatConstraint {
                sample_rates: Some([48_000].into()),
                channels: Some([ChannelLayout::Stereo].into()),
            }))
        }
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if let Item::Data(Data::Pcm(block)) = item {
            assert_eq!(block.spec().sample_rate, 48_000);
            assert_eq!(block.channels(), 2);
            self.blocks.lock().unwrap().push((
                block.pts().frames(),
                block.pts().rate().get(),
                block.frames(),
                block.channels(),
            ));
        }
        Ok(())
    }
}

type Recorded = (Arc<Mutex<Vec<StreamSpec>>>, BlockLog);

fn device() -> (DeviceSink, Recorded) {
    let formats = Arc::new(Mutex::new(vec![]));
    let blocks = Arc::new(Mutex::new(vec![]));
    (
        DeviceSink {
            formats: Arc::clone(&formats),
            blocks: Arc::clone(&blocks),
        },
        (formats, blocks),
    )
}

fn mono(rate: u32, frames: usize) -> MemorySource {
    MemorySource::new(
        StreamSpec::new(rate, ChannelLayout::Mono, SampleFormat::S16),
        vec![vec![0.25; frames]],
    )
    .unwrap()
    .with_block_frames(1_000)
}

#[test]
fn a_sink_requiring_another_format_gets_converters_inserted() {
    let mut chain = Chain::new(mono(44_100, 44_100));
    chain.push(Gain::new());
    let (sink, (formats, blocks)) = device();
    let summary = chain.into_segment(sink).unwrap().run_to_end().unwrap();

    let blocks = blocks.lock().unwrap();
    let frames: usize = blocks.iter().map(|b| b.2).sum();
    assert_eq!(frames, 48_000, "one second at 48 kHz");
    assert!(
        blocks.iter().all(|b| b.1 == 44_100),
        "positions stay in source time"
    );
    assert_eq!(blocks[0].0, 0);
    assert_eq!(
        *formats.lock().unwrap(),
        [StreamSpec::new(
            48_000,
            ChannelLayout::Stereo,
            SampleFormat::S16
        )]
    );

    let auto: Vec<_> = summary
        .description
        .nodes
        .values()
        .filter(|descriptor| descriptor.auto)
        .collect();
    assert_eq!(auto.len(), 1, "{:?}", summary.description.nodes);
    let steps = &auto[0].config["steps"];
    assert!(steps.contains("channel_map"), "{steps}");
    assert!(steps.contains("resample"), "{steps}");
    assert_eq!(auto[0].config["before"], "2");

    let converter = summary
        .nodes
        .values()
        .find(|node| node.descriptor.auto)
        .unwrap();
    assert_eq!(converter.stats.frames_in, 44_100);
    assert_eq!(converter.stats.frames_out, 48_000);
}

#[test]
fn a_sink_already_satisfied_gets_no_converters() {
    let source = MemorySource::new(
        StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32),
        vec![vec![0.0; 4_800], vec![0.0; 4_800]],
    )
    .unwrap();
    let (sink, _) = device();
    let summary = Chain::new(source)
        .into_segment(sink)
        .unwrap()
        .run_to_end()
        .unwrap();
    assert!(summary.description.nodes.values().all(|d| !d.auto));
}

/// Plays `first` frames at one rate, then switches format and plays `second` frames at
/// another (a gapless rate change).
struct RateChange {
    stage: usize,
}

const FIRST: (u32, usize) = (44_100, 30_000);
const SECOND: (u32, usize) = (48_000, 20_000);

impl Source for RateChange {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("rate_change", PortKind::Pcm)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Pcm(spec(FIRST.0))))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        self.stage += 1;
        match self.stage {
            1 => emit(out, FIRST, 0)?,
            2 => {
                out.emit_event(StreamEvent::Format(FormatInfo::new(Format::Pcm(spec(
                    SECOND.0,
                )))))?;
                emit(out, SECOND, 0)?;
            }
            _ => return Ok(Pull::End),
        }
        Ok(Pull::More)
    }
}

fn spec(rate: u32) -> StreamSpec {
    StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::S16)
}

fn emit(out: &mut Emitter<'_>, (rate, frames): (u32, usize), start: u64) -> Result<()> {
    let mut block = out.pool().silent_block(
        spec(rate),
        frames,
        MediaPos::new(start, NonZeroU32::new(rate).unwrap()),
    );
    block.samples_mut().fill(0.1);
    out.emit(Data::Pcm(block))
}

#[test]
fn a_mid_stream_rate_change_reconfigures_without_losing_frames() {
    let (sink, (formats, blocks)) = device();
    let summary = Chain::new(RateChange { stage: 0 })
        .into_segment(sink)
        .unwrap()
        .run_to_end()
        .unwrap();

    // 44.1 kHz part resampled to 48 kHz (flushed exactly at the change), then the 48 kHz
    // part passes straight through with the converter removed.
    let expected_first = (FIRST.1 as u64 * 48_000 + 22_050) / 44_100;
    let blocks = blocks.lock().unwrap();
    let total: u64 = blocks.iter().map(|b| b.2 as u64).sum();
    assert_eq!(total, expected_first + SECOND.1 as u64);
    let first_part: u64 = blocks
        .iter()
        .filter(|b| b.1 == 44_100)
        .map(|b| b.2 as u64)
        .sum();
    assert_eq!(first_part, expected_first);
    assert_eq!(
        formats.lock().unwrap().len(),
        2,
        "renegotiated once per format"
    );
    assert!(
        summary.description.nodes.values().all(|d| !d.auto),
        "the converter is removed once the sink accepts the input"
    );
}
