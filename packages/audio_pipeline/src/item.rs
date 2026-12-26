//! What flows along edges: data (bytes, packets, decoded audio) and in-band events.

use std::{any::Any, fmt, sync::Arc};

use bytes::Bytes;
use moosicbox_audio_pipeline_models::{Epoch, Format, MediaPos, PortKind, TrackTag};

use crate::buffer::AudioBlock;

/// A compressed codec packet.
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    /// The packet's bytes.
    pub data: Bytes,
    /// Source position of the packet's first frame.
    pub pts: MediaPos,
    /// Frames the packet decodes to (before trimming).
    pub duration: u32,
    /// Frames to drop from the start of the decoded packet (encoder delay).
    pub trim_start: u32,
    /// Frames to drop from the end of the decoded packet (padding).
    pub trim_end: u32,
    /// Whether decoding can start at this packet.
    pub keyframe: bool,
    /// The epoch it belongs to.
    pub epoch: Epoch,
    /// The track it belongs to.
    pub track: TrackTag,
}

/// A chunk of a byte stream.
#[derive(Debug, Clone)]
pub struct ByteChunk {
    /// The bytes.
    pub data: Bytes,
    /// Offset of the first byte in the stream.
    pub offset: u64,
    /// The epoch it belongs to.
    pub epoch: Epoch,
}

/// One unit of data on an edge.
#[derive(Debug)]
pub enum Data {
    /// Bytes.
    Bytes(ByteChunk),
    /// A compressed packet.
    Packet(EncodedPacket),
    /// Decoded audio.
    Pcm(AudioBlock),
}

impl Data {
    /// The port kind this data flows on.
    #[must_use]
    pub const fn port_kind(&self) -> PortKind {
        match self {
            Self::Bytes(_) => PortKind::Bytes,
            Self::Packet(_) => PortKind::Packets,
            Self::Pcm(_) => PortKind::Pcm,
        }
    }

    /// The epoch it belongs to.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        match self {
            Self::Bytes(chunk) => chunk.epoch,
            Self::Packet(packet) => packet.epoch,
            Self::Pcm(block) => block.epoch(),
        }
    }

    /// Moves the data to `epoch`.
    pub const fn set_epoch(&mut self, epoch: Epoch) {
        match self {
            Self::Bytes(chunk) => chunk.epoch = epoch,
            Self::Packet(packet) => packet.epoch = epoch,
            Self::Pcm(block) => block.set_epoch(epoch),
        }
    }

    /// Frames carried (decoded audio only).
    #[must_use]
    pub const fn frames(&self) -> u64 {
        match self {
            Self::Pcm(block) => block.frames() as u64,
            Self::Bytes(_) | Self::Packet(_) => 0,
        }
    }

    /// Bytes carried (bytes and packets only).
    #[must_use]
    pub const fn byte_len(&self) -> u64 {
        match self {
            Self::Bytes(chunk) => chunk.data.len() as u64,
            Self::Packet(packet) => packet.data.len() as u64,
            Self::Pcm(_) => 0,
        }
    }
}

/// Codec-private setup data that travels with a format (for example a decoder's codec
/// parameters as produced by a demuxer). Opaque to the pipeline; the nodes that agree on
/// its type downcast it.
#[derive(Clone)]
pub struct CodecPrivate(Arc<dyn Any + Send + Sync>);

impl CodecPrivate {
    /// Wraps `value`.
    #[must_use]
    pub fn new<T: Any + Send + Sync>(value: T) -> Self {
        Self(Arc::new(value))
    }

    /// The value, if it is a `T`.
    #[must_use]
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

impl fmt::Debug for CodecPrivate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CodecPrivate(..)")
    }
}

/// A format as it travels in band: the serializable [`Format`] plus optional
/// codec-private data.
#[derive(Debug, Clone)]
pub struct FormatInfo {
    /// The format.
    pub format: Format,
    /// Codec-private data for the next node, if any.
    pub private: Option<CodecPrivate>,
}

impl FormatInfo {
    /// A format with no codec-private data.
    #[must_use]
    pub const fn new(format: Format) -> Self {
        Self {
            format,
            private: None,
        }
    }

    /// Attaches codec-private data.
    #[must_use]
    pub fn with_private(mut self, private: CodecPrivate) -> Self {
        self.private = Some(private);
        self
    }
}

impl From<Format> for FormatInfo {
    fn from(format: Format) -> Self {
        Self::new(format)
    }
}

/// What is known about a track when it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    /// The track's tag in this stream.
    pub tag: TrackTag,
    /// Its duration, when known.
    pub duration: Option<MediaPos>,
}

/// A control effect carried in band, ordered with the data around it.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// The data after this event has this format. Always the first item on an edge; again
    /// whenever the format changes. The pipeline negotiates it with each node in turn, so
    /// nodes do not forward it themselves.
    Format(FormatInfo),
    /// A new track starts with the next data (gapless boundary).
    Track(TrackInfo),
    /// Everything before this event belongs to an older epoch; stateful nodes reset.
    /// `at` is where the new data starts, when known.
    Discontinuity {
        /// The new epoch.
        epoch: Epoch,
        /// Where the new data starts.
        at: Option<MediaPos>,
    },
    /// The queue changed: what was sent of the tracks after `after` (tagged higher) is
    /// taken back. Nodes holding buffered data emit it before forwarding (it may still be
    /// `after`'s); a device drops what it hasn't played of the later tracks.
    Retract {
        /// The last track that still plays.
        after: TrackTag,
        /// Which queue edit this carries out (see
        /// [`SequencerHandle::set_upcoming`](crate::nodes::SequencerHandle::set_upcoming)).
        serial: u64,
    },
    /// No more data will follow. Nodes holding buffered data emit it before forwarding.
    EndOfStream,
}

/// One item on an edge.
#[derive(Debug)]
pub enum Item {
    /// Data.
    Data(Data),
    /// An in-band event.
    Event(StreamEvent),
}
