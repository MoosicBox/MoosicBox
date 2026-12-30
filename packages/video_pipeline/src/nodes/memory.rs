//! In-memory sources and sinks.

use moosicbox_video_pipeline_models::{Rounding, Timestamp};
use switchy_thread::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{
    error::{ErrorKind, PipelineError, Result},
    frame::FramePool,
    item::{Data, Format, FrameStreamSpec, Item, PortKind, StreamEvent},
    node::{Negotiated, NodeDescriptor, Pull, Sink, Source, SourceCaps},
    segment::Emitter,
};

/// Plays packets or frames held in memory. It can seek.
#[derive(Debug, Clone)]
pub struct MemorySource {
    format: Format,
    data: Vec<Data>,
    next: usize,
}

impl MemorySource {
    /// Plays `data`, which is as `format` says.
    ///
    /// # Errors
    ///
    /// * If an item is not of the format's kind
    pub fn new(format: Format, data: impl IntoIterator<Item = impl Into<Data>>) -> Result<Self> {
        let data: Vec<Data> = data.into_iter().map(Into::into).collect();
        if data.iter().any(|d| d.port_kind() != format.port_kind()) {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                format!("a source of {:?} holds other data", format.port_kind()),
            ));
        }
        Ok(Self {
            format,
            data,
            next: 0,
        })
    }

    /// Plays `count` black frames, one after another at the stream's frame rate (25 per
    /// second if it has none).
    ///
    /// # Errors
    ///
    /// * If the frames are too large, or last too long for the time base
    pub fn black_frames(stream: FrameStreamSpec, count: u32) -> Result<Self> {
        let pool = FramePool::default();
        let duration = stream.frame_rate.map_or_else(
            || moosicbox_video_pipeline_models::Rational::per_second(25),
            moosicbox_video_pipeline_models::Rational::inverse,
        );
        let at = |index: u32| {
            Timestamp::new(i64::from(index), duration)
                .rescale_with(stream.time_base, Rounding::Nearest)
                .ok_or_else(|| {
                    PipelineError::new(ErrorKind::Unsupported, "timestamps out of range")
                })
        };
        let black = pool.black_frame(stream.frame, at(0)?)?;
        let frames = (0..count)
            .map(|index| {
                let mut frame = black.clone();
                frame.set_pts(at(index)?);
                frame.set_duration(at(index + 1)?.checked_sub(at(index)?));
                Ok(frame)
            })
            .collect::<Result<Vec<_>>>()?;
        Self::new(stream.into(), frames)
    }
}

impl Source for MemorySource {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::source("memory_source", self.format.port_kind())
    }

    fn start(&mut self) -> Result<Format> {
        Ok(self.format.clone())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        let Some(data) = self.data.get(self.next) else {
            return Ok(Pull::End);
        };
        self.next += 1;
        out.emit(data.clone())?;
        Ok(Pull::More)
    }

    /// Lands on the last frame, or the last keyframe packet, at or before `to` (the first
    /// one, if there is none).
    fn seek(&mut self, to: Timestamp) -> Result<Timestamp> {
        let starts = |data: &Data| match data {
            Data::Packet(packet) => packet.keyframe,
            Data::Frame(_) => true,
        };
        self.next = self
            .data
            .iter()
            .rposition(|data| starts(data) && data.pts() <= to)
            .unwrap_or(0);
        Ok(self.data.get(self.next).map_or(to, Data::pts))
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: true,
            duration: match self.data.last() {
                Some(Data::Frame(frame)) => frame
                    .duration()
                    .and_then(|duration| frame.pts().checked_add(duration)),
                _ => None,
            },
        }
    }
}

/// What a [`CaptureSink`] has received so far.
#[derive(Debug, Clone, Default)]
pub struct Captured {
    items: Arc<Mutex<Vec<Item>>>,
}

impl Captured {
    fn lock(&self) -> MutexGuard<'_, Vec<Item>> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every item, in order.
    #[must_use]
    pub fn items(&self) -> Vec<Item> {
        self.lock().clone()
    }

    /// Every packet or frame, in order.
    #[must_use]
    pub fn data(&self) -> Vec<Data> {
        self.lock()
            .iter()
            .filter_map(|item| match item {
                Item::Data(data) => Some(data.clone()),
                Item::Event(_) => None,
            })
            .collect()
    }

    /// Every event, in order.
    #[must_use]
    pub fn events(&self) -> Vec<StreamEvent> {
        self.lock()
            .iter()
            .filter_map(|item| match item {
                Item::Data(_) => None,
                Item::Event(event) => Some(event.clone()),
            })
            .collect()
    }
}

/// Keeps everything it receives.
#[derive(Debug)]
pub struct CaptureSink {
    kind: PortKind,
    captured: Captured,
}

impl CaptureSink {
    /// A sink for `kind` data, and what it captures.
    #[must_use]
    #[allow(clippy::new_ret_no_self)]
    pub fn new(kind: PortKind) -> (Self, Captured) {
        let captured = Captured::default();
        (
            Self {
                kind,
                captured: captured.clone(),
            },
            captured,
        )
    }
}

impl Sink for CaptureSink {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::sink("capture_sink", self.kind)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        self.captured.lock().push(item);
        Ok(())
    }
}

/// Discards everything (its counters still count).
#[derive(Debug, Clone, Copy)]
pub struct NullSink {
    kind: PortKind,
}

impl NullSink {
    /// A sink for `kind` data.
    #[must_use]
    pub const fn new(kind: PortKind) -> Self {
        Self { kind }
    }
}

impl Sink for NullSink {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::sink("null_sink", self.kind)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, _item: Item) -> Result<()> {
        Ok(())
    }
}
