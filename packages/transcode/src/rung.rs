//! One video rung: frames in, fMP4 segments out.
//!
//! An encoder's rate control remembers what it has encoded, so an encoder that ran on from
//! one segment to the next would make another segment in a run that started there. Every
//! segment therefore gets an encoder of its own, and is the same in every run.

use std::{num::NonZeroU32, ops::Range};

use bytes::Bytes;
use moosicbox_mp4::{Fragment, SampleEntry, TimedSample, Track, TrackFragment, VideoEntry};
use moosicbox_transcode_models::{Progress, SegmentTimeline, UnitGrid, VideoRung};
use moosicbox_video_pipeline::{
    BackendPreference, CodecRegistry, Data, EncodedVideoPacket, EncoderFactory, ErrorKind, Format,
    FrameConstraint, Item, Negotiated, NodeDescriptor, PipelineError, PortKind, Result, Sink,
    VideoEncoder, VideoFrame,
    models::{CodecConfig, EncoderSettings, FrameSpec, Rational, Timestamp},
    node::frame_stream,
};
use switchy_thread::sync::Arc;

use crate::{
    error::{SinkError, node_error},
    segmenter::Finished,
    sink::{InitSegment, MediaSegment, SegmentSink, StreamInfo},
};

/// The only track of a rendition's files.
pub const TRACK_ID: u32 = 1;

#[allow(clippy::needless_pass_by_value)] // for `map_err`
fn mux_error(error: moosicbox_mp4::Error) -> PipelineError {
    PipelineError::from_source(ErrorKind::Internal, error)
}

#[allow(clippy::needless_pass_by_value)] // for `map_err`
fn sink_error(error: SinkError) -> PipelineError {
    node_error(ErrorKind::Io, format!("the segment was not taken: {error}"))
}

/// A track clock in which every frame lasts a whole number of ticks, with at least 10 000 of
/// them a second.
pub fn timescale(frame_rate: Rational) -> NonZeroU32 {
    let num = frame_rate.reduced().num();
    num.checked_mul(10_000u32.div_ceil(num))
        .and_then(NonZeroU32::new)
        .unwrap_or(NonZeroU32::MIN)
}

/// The encoder backend in use.
struct Backend {
    factory: Arc<dyn EncoderFactory>,
    settings: EncoderSettings,
    config: CodecConfig,
    /// The encoder opened to choose the backend, for the first segment.
    ready: Option<Box<dyn VideoEncoder>>,
}

struct Current {
    index: u64,
    units: Range<u64>,
    encoder: Box<dyn VideoEncoder>,
    packets: Vec<EncodedVideoPacket>,
}

impl Current {
    fn receive(&mut self) -> Result<()> {
        while let Some(packet) = self.encoder.receive()? {
            self.packets.push(packet);
        }
        Ok(())
    }
}

/// What a rung needs to know of its job.
pub struct RungContext {
    pub codecs: Arc<CodecRegistry>,
    pub preference: BackendPreference,
    pub sink: Arc<dyn SegmentSink>,
    pub timeline: SegmentTimeline,
    pub grid: UnitGrid,
    pub frame_rate: Rational,
    /// The source's frames.
    pub source: FrameSpec,
    /// The first segment the rung makes.
    pub first: u64,
    pub cancelled: Arc<Finished>,
}

/// Encodes a rung's frames, one per unit of the output's grid, and hands its segments to the
/// host.
pub struct RungSink {
    rung: VideoRung,
    context: RungContext,
    frame: FrameSpec,
    timescale: NonZeroU32,
    backend: Option<Backend>,
    current: Option<Current>,
}

impl RungSink {
    pub fn new(rung: VideoRung, context: RungContext) -> Self {
        Self {
            frame: rung.output_frame(&context.source),
            timescale: timescale(context.frame_rate),
            rung,
            context,
            backend: None,
            current: None,
        }
    }

    /// Picks the encoder and sends the header.
    fn open(&self) -> Result<Backend> {
        let context = &self.context;
        let settings = self.rung.encoder_settings(
            self.frame,
            context.frame_rate,
            context.timeline.segment_seconds(),
        );
        let (selected, settings) = context
            .codecs
            .open_encoder_any_layout(&settings, &context.preference)?;
        for (backend, reason) in &selected.rejected {
            log::debug!("rung {}: not {backend}: {reason}", self.rung.id);
        }
        let config = selected.codec.config().clone();
        let entry = VideoEntry::new(config.clone(), &settings.frame).map_err(mux_error)?;
        let track = Track::new(TRACK_ID, self.timescale, SampleEntry::Video(entry));
        let init = moosicbox_mp4::InitSegment::new(vec![track])
            .with_duration(context.timeline.duration())
            .to_vec()
            .map_err(mux_error)?;
        let peak_kbps = self.rung.rate_control.peak_kbps();
        context.sink.progress(Progress::RenditionStarted {
            rendition: self.rung.id.clone(),
            segment: context.first,
            backend: selected.backend.clone(),
        });
        context
            .sink
            .init(InitSegment {
                rendition: self.rung.id.clone(),
                backend: selected.backend,
                stream: StreamInfo::Video {
                    config: config.clone(),
                    frame: self.frame,
                    frame_rate: context.frame_rate,
                    peak_kbps: peak_kbps.map_or(0, NonZeroU32::get),
                },
                data: init.into(),
            })
            .map_err(sink_error)?;
        Ok(Backend {
            factory: selected.factory,
            settings,
            config,
            ready: Some(selected.codec),
        })
    }

    fn begin(&mut self, unit: u64) -> Result<Current> {
        let RungContext { timeline, grid, .. } = &self.context;
        let (index, units) = grid
            .start(unit)
            .map(|start| timeline.segment_at(start))
            .and_then(|index| Some((index, timeline.units(index, *grid)?)))
            .filter(|(_, units)| units.start == unit)
            .ok_or_else(|| {
                node_error(
                    ErrorKind::Internal,
                    format!("frame {unit} starts no segment"),
                )
            })?;
        let backend = self.backend.as_mut().ok_or_else(|| {
            node_error(ErrorKind::Internal, "a rung takes frames of a known format")
        })?;
        let encoder = match backend.ready.take() {
            Some(encoder) => encoder,
            None => backend.factory.open(&backend.settings)?,
        };
        if *encoder.config() != backend.config {
            return Err(node_error(
                ErrorKind::Encode,
                "the encoder's configuration is not the one in the header",
            ));
        }
        Ok(Current {
            index,
            packets: vec![],
            units,
            encoder,
        })
    }

    fn encode(&mut self, mut frame: VideoFrame) -> Result<()> {
        let unit = u64::try_from(frame.pts().ticks())
            .map_err(|_| node_error(ErrorKind::Internal, "a frame before the title's start"))?;
        let mut current = match self.current.take() {
            Some(current) => current,
            None => self.begin(unit)?,
        };
        // The scaled picture has square pixels up to the rounding of its width.
        frame.set_sample_aspect(self.frame.sample_aspect);
        frame.set_color(self.frame.color);
        current.encoder.send(frame, unit == current.units.start)?;
        current.receive()?;
        if unit + 1 < current.units.end {
            self.current = Some(current);
            return Ok(());
        }
        current.encoder.flush()?;
        current.receive()?;
        self.deliver(current)
    }

    fn deliver(&self, current: Current) -> Result<()> {
        let Current {
            index,
            units,
            packets,
            ..
        } = current;
        let count = units.end - units.start;
        if packets.len() as u64 != count || !packets[0].keyframe {
            return Err(node_error(
                ErrorKind::Encode,
                format!(
                    "the encoder made {} packets of the {count} frames of segment {index}, or \
                     did not start it with a keyframe",
                    packets.len()
                ),
            ));
        }
        let grid = self.context.grid;
        let at = |unit| {
            grid.start(unit)
                .ok_or_else(|| node_error(ErrorKind::Internal, "a frame's time does not fit"))
        };
        let samples = units
            .clone()
            .zip(packets)
            .map(|(unit, packet)| {
                Ok(TimedSample {
                    data: packet.data,
                    pts: packet.pts,
                    // One frame is decoded per unit, whatever delay the encoder reorders with:
                    // decoding times then join from segment to segment and never precede the
                    // title. The presentation offsets of B-frames may be negative.
                    dts: at(unit)?,
                    duration: Timestamp::new(1, grid.unit_seconds()),
                    keyframe: packet.keyframe,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let data = fragment(index, self.timescale, samples).map_err(mux_error)?;
        let bytes = data.len() as u64;
        self.context
            .sink
            .segment(MediaSegment {
                rendition: self.rung.id.clone(),
                index,
                start: at(units.start)?,
                duration: at(count)?,
                data,
            })
            .map_err(sink_error)?;
        self.context.sink.progress(Progress::SegmentFinished {
            rendition: self.rung.id.clone(),
            segment: index,
            bytes,
        });
        Ok(())
    }
}

/// Segment `index` of a rendition, holding `samples`.
pub fn fragment(
    index: u64,
    timescale: NonZeroU32,
    samples: Vec<TimedSample>,
) -> moosicbox_mp4::Result<Bytes> {
    let track = TrackFragment::from_timed(TRACK_ID, timescale, samples)?;
    Fragment {
        // Numbered from one, and by the segment, so that every run numbers it the same.
        sequence: u32::try_from(index + 1).unwrap_or(u32::MAX),
        tracks: vec![track],
    }
    .to_vec()
    .map(Into::into)
}

impl Sink for RungSink {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::sink("rung", PortKind::Frames).with_config("id", &self.rung.id)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        let input = frame_stream(input)?.frame;
        if self.backend.is_none() {
            self.backend = Some(self.open()?);
        }
        let Some(backend) = &self.backend else {
            return Err(node_error(ErrorKind::Internal, "the rung has no encoder"));
        };
        let constraint = FrameConstraint::exactly(&backend.settings.frame);
        Ok(if constraint.allows(&input) {
            Negotiated::Output(Format::Frames(moosicbox_video_pipeline::FrameStreamSpec {
                frame: input,
                frame_rate: Some(self.context.frame_rate),
                time_base: self.context.grid.unit_seconds(),
            }))
        } else {
            Negotiated::Requires(constraint)
        })
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        match item {
            Item::Data(_) if self.context.cancelled.is_set() => Err(PipelineError::cancelled()),
            Item::Data(Data::Frame(frame)) => self.encode(frame),
            // A segment is delivered with its last frame. What there is of one at the end of
            // the stream is a part, left behind by a job that stopped.
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn frames_last_whole_ticks() {
        for (num, den, expected) in [
            (24_000, 1_001, 24_000),
            (25, 1, 10_000),
            (30, 1, 10_020),
            (50_000, 2_000, 10_000),
        ] {
            let rate = Rational::new(num, den).unwrap();
            let scale = timescale(rate).get();
            assert_eq!(scale, expected);
            let frame = Timestamp::new(1, rate.inverse())
                .rescale(Rational::per_second(scale))
                .unwrap();
            assert_eq!(frame, Timestamp::new(1, rate.inverse()));
        }
    }
}
