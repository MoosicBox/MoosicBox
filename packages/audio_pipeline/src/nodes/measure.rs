//! Sinks and pass-through nodes for tests and measurement.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use moosicbox_audio_pipeline_models::{NodeDescriptor, PortKind};
use switchy_thread::sync::Mutex;

use crate::{
    error::Result,
    item::{Data, FormatInfo, Item},
    node::{Negotiated, Processor, Sink},
    segment::{Emitter, processor_descriptor, sink_descriptor},
};

/// Discards everything it receives.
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
        sink_descriptor("null_sink", self.kind)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, _item: Item) -> Result<()> {
        Ok(())
    }
}

/// Keeps every item it receives, for inspection.
pub struct CaptureSink {
    kind: PortKind,
    items: Arc<Mutex<Vec<Item>>>,
}

/// Reads what a [`CaptureSink`] captured.
#[derive(Clone)]
pub struct CaptureHandle {
    items: Arc<Mutex<Vec<Item>>>,
}

impl CaptureSink {
    /// A capturing sink for `kind` data and the handle to read it.
    #[must_use]
    pub fn new(kind: PortKind) -> (Self, CaptureHandle) {
        let items = Arc::new(Mutex::new(vec![]));
        (
            Self {
                kind,
                items: Arc::clone(&items),
            },
            CaptureHandle { items },
        )
    }
}

impl Sink for CaptureSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("capture_sink", self.kind)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        self.items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(item);
        Ok(())
    }
}

impl CaptureHandle {
    /// Takes everything captured so far.
    #[must_use]
    pub fn take(&self) -> Vec<Item> {
        std::mem::take(
            &mut *self
                .items
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Takes everything captured so far and concatenates the decoded audio, interleaved.
    #[must_use]
    pub fn take_interleaved(&self) -> Vec<f32> {
        let mut out = vec![];
        for item in self.take() {
            if let Item::Data(Data::Pcm(block)) = item {
                let start = out.len();
                out.resize(start + block.frames() * block.channels(), 0.0);
                block.write_interleaved(&mut out[start..]);
            }
        }
        out
    }

    /// Takes everything captured so far and concatenates the bytes and packet payloads.
    #[must_use]
    pub fn take_bytes(&self) -> Vec<u8> {
        let mut out = vec![];
        for item in self.take() {
            match item {
                Item::Data(Data::Bytes(chunk)) => out.extend_from_slice(&chunk.data),
                Item::Data(Data::Packet(packet)) => out.extend_from_slice(&packet.data),
                _ => {}
            }
        }
        out
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Running totals published by a [`Hasher`] or [`ByteCounter`].
#[derive(Debug, Clone, Default)]
pub struct Totals {
    hash: Arc<AtomicU64>,
    frames: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    items: Arc<AtomicU64>,
}

impl Totals {
    /// The FNV-1a hash so far (hashers only).
    #[must_use]
    pub fn hash(&self) -> u64 {
        self.hash.load(Ordering::Relaxed)
    }

    /// Decoded frames seen.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    /// Bytes seen (bytes and packet payloads).
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// Data items seen.
    #[must_use]
    pub fn items(&self) -> u64 {
        self.items.load(Ordering::Relaxed)
    }

    fn count(&self, data: &Data) {
        self.items.fetch_add(1, Ordering::Relaxed);
        self.frames.fetch_add(data.frames(), Ordering::Relaxed);
        self.bytes.fetch_add(data.byte_len(), Ordering::Relaxed);
    }
}

/// Passes data through unchanged while hashing it (FNV-1a).
///
/// Decoded audio is hashed as interleaved `f32` bits, so the hash does not depend on how
/// the audio is split into blocks; bytes and packets are hashed in order.
pub struct Hasher {
    kind: PortKind,
    state: u64,
    totals: Totals,
}

impl Hasher {
    /// A hasher for `kind` data and its totals.
    #[must_use]
    pub fn new(kind: PortKind) -> (Self, Totals) {
        let totals = Totals::default();
        totals.hash.store(FNV_OFFSET, Ordering::Relaxed);
        (
            Self {
                kind,
                state: FNV_OFFSET,
                totals: totals.clone(),
            },
            totals,
        )
    }

    fn feed(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.state ^= u64::from(*byte);
            self.state = self.state.wrapping_mul(FNV_PRIME);
        }
    }
}

impl Processor for Hasher {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("hasher", self.kind, self.kind)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        match &data {
            Data::Pcm(block) => {
                for frame in 0..block.frames() {
                    for channel in 0..block.channels() {
                        let bits = block.plane(channel)[frame].to_bits();
                        self.feed(&bits.to_le_bytes());
                    }
                }
            }
            Data::Bytes(chunk) => {
                let bytes = chunk.data.clone();
                self.feed(&bytes);
            }
            Data::Packet(packet) => {
                let bytes = packet.data.clone();
                self.feed(&bytes);
            }
        }
        self.totals.hash.store(self.state, Ordering::Relaxed);
        self.totals.count(&data);
        out.emit(data)
    }
}

/// Passes data through unchanged while counting items, frames, and bytes.
pub struct ByteCounter {
    kind: PortKind,
    totals: Totals,
}

impl ByteCounter {
    /// A counter for `kind` data and its totals.
    #[must_use]
    pub fn new(kind: PortKind) -> (Self, Totals) {
        let totals = Totals::default();
        (
            Self {
                kind,
                totals: totals.clone(),
            },
            totals,
        )
    }
}

impl Processor for ByteCounter {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("byte_counter", self.kind, self.kind)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        self.totals.count(&data);
        out.emit(data)
    }
}
