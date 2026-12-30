//! The ends of the two chains a segment's sound goes through, and the cut between them.

use std::{collections::VecDeque, num::NonZeroU32};

use moosicbox_audio_pipeline::{
    AudioBlock, Data, Emitter, EncodedPacket, ErrorKind, FormatInfo, Item, Negotiated,
    PipelineError, Processor, Pull, Result, Sink, Source,
    models::{ChannelLayout, Format, MediaPos, NodeDescriptor, PortKind, SampleFormat, StreamSpec},
    segment::{processor_descriptor, sink_descriptor, source_descriptor},
};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use crate::segmenter::Finished;

/// Samples per channel given to the resampler at a time.
const BLOCK: usize = 4_096;

type Shared<T> = Arc<Mutex<Vec<T>>>;

fn push<T>(shared: &Shared<T>, value: T) {
    shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(value);
}

fn take<T>(shared: &Shared<T>) -> Vec<T> {
    std::mem::take(&mut *shared.lock().unwrap_or_else(PoisonError::into_inner))
}

fn unexpected() -> PipelineError {
    PipelineError::new(ErrorKind::Internal, "data of another kind than agreed")
}

/// A segment's packets.
pub struct Packets {
    format: FormatInfo,
    waiting: VecDeque<EncodedPacket>,
    cancelled: Arc<Finished>,
    decoded: bool,
    /// The first packet that did not decode.
    failure: Option<PipelineError>,
}

impl Packets {
    pub const fn new(
        format: FormatInfo,
        packets: VecDeque<EncodedPacket>,
        cancelled: Arc<Finished>,
    ) -> Self {
        Self {
            format,
            waiting: packets,
            cancelled,
            decoded: false,
            failure: None,
        }
    }
}

impl Source for Packets {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("matroska_audio", PortKind::Packets)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(self.format.clone())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if self.cancelled.is_set() {
            return Err(PipelineError::cancelled());
        }
        let Some(packet) = self.waiting.pop_front() else {
            // A damaged packet is a moment's silence, but this is no sound this decoder knows.
            return match self.failure.take() {
                Some(failure) if !self.decoded => Err(failure),
                _ => Ok(Pull::End),
            };
        };
        match out.emit(Data::Packet(packet)) {
            Ok(()) => self.decoded = true,
            Err(error) if error.kind == ErrorKind::Decode => {
                log::debug!("passed over an audio packet: {error}");
                self.failure.get_or_insert(error);
            }
            Err(error) => return Err(error),
        }
        Ok(Pull::More)
    }
}

/// Keeps decoded sound.
#[derive(Default)]
pub struct Collect(Shared<AudioBlock>);

impl Collect {
    pub fn blocks(&self) -> Shared<AudioBlock> {
        Arc::clone(&self.0)
    }

    pub fn take(blocks: &Shared<AudioBlock>) -> Vec<AudioBlock> {
        take(blocks)
    }
}

impl Sink for Collect {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("collect", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        match item {
            Item::Data(Data::Pcm(block)) => push(&self.0, block),
            Item::Data(_) => return Err(unexpected()),
            Item::Event(_) => {}
        }
        Ok(())
    }
}

/// Sound in memory.
pub struct Pcm {
    rate: u32,
    layout: ChannelLayout,
    planes: Vec<Vec<f32>>,
    at: usize,
    cancelled: Option<Arc<Finished>>,
}

impl Pcm {
    pub const fn new(rate: u32, layout: ChannelLayout, planes: Vec<Vec<f32>>) -> Self {
        Self {
            rate,
            layout,
            planes,
            at: 0,
            cancelled: None,
        }
    }

    pub fn with_cancel(mut self, cancelled: Arc<Finished>) -> Self {
        self.cancelled = Some(cancelled);
        self
    }

    const fn spec(&self) -> StreamSpec {
        StreamSpec::new(self.rate, self.layout, SampleFormat::F32)
    }
}

impl Source for Pcm {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("segment_pcm", PortKind::Pcm)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(Format::Pcm(self.spec()).into())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if self.cancelled.as_ref().is_some_and(|x| x.is_set()) {
            return Err(PipelineError::cancelled());
        }
        let left = self.planes.first().map_or(0, Vec::len) - self.at;
        let frames = left.min(BLOCK);
        if frames == 0 {
            return Ok(Pull::End);
        }
        let rate = NonZeroU32::new(self.rate).ok_or_else(unexpected)?;
        let position = MediaPos::new(self.at as u64, rate);
        let mut block = out.pool().block(self.spec(), frames, position);
        for (plane, source) in block.planes_mut().zip(&self.planes) {
            plane.copy_from_slice(&source[self.at..self.at + frames]);
        }
        self.at += frames;
        out.emit(Data::Pcm(block))?;
        Ok(Pull::More)
    }
}

/// Lets a part of the sound through, counted in samples.
pub struct Cut {
    skip: usize,
    take: usize,
}

impl Cut {
    pub const fn new(skip: usize, take: usize) -> Self {
        Self { skip, take }
    }
}

impl Processor for Cut {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("cut", PortKind::Pcm, PortKind::Pcm)
            .with_config("skip", &self.skip)
            .with_config("take", &self.take)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(mut block) = data else {
            return Err(unexpected());
        };
        let skip = self.skip.min(block.frames());
        self.skip -= skip;
        block.trim_start(skip);
        block.truncate(self.take);
        self.take -= block.frames();
        if block.is_empty() {
            return Ok(());
        }
        out.emit(Data::Pcm(block))
    }
}

/// Keeps encoded packets.
#[derive(Default)]
pub struct Capture(Shared<EncodedPacket>);

impl Capture {
    pub fn packets(&self) -> Shared<EncodedPacket> {
        Arc::clone(&self.0)
    }

    pub fn take(packets: &Shared<EncodedPacket>) -> Vec<EncodedPacket> {
        take(packets)
    }
}

impl Sink for Capture {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("capture", PortKind::Packets)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        match item {
            Item::Data(Data::Packet(packet)) => push(&self.0, packet),
            Item::Data(_) => return Err(unexpected()),
            Item::Event(_) => {}
        }
        Ok(())
    }
}
