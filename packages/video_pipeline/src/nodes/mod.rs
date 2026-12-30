//! Ready-made nodes: codecs in a chain, and in-memory ends for tests and probes.

mod decode;
mod encode;
mod memory;

pub use decode::DecodeNode;
pub use encode::{EncodeNode, segment_starts};
pub use memory::{CaptureSink, Captured, MemorySource, NullSink};
