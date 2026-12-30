//! What flows along edges: packets and frames, and in-band events.

use moosicbox_audio_pipeline_models::Epoch;
use moosicbox_video_pipeline_models::{FrameSpec, Rational, Timestamp, VideoStreamSpec};

use crate::{frame::VideoFrame, packet::EncodedVideoPacket};

/// What kind of data an edge carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PortKind {
    /// Compressed packets.
    Packets,
    /// Decoded frames.
    Frames,
}

/// The decoded frames on an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameStreamSpec {
    /// Every frame's shape.
    pub frame: FrameSpec,
    /// Frames per second when constant, `None` when variable or unknown.
    pub frame_rate: Option<Rational>,
    /// The time base the frames' timestamps are in.
    pub time_base: Rational,
}

/// The format on an edge.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Format {
    /// Compressed packets of this stream.
    Packets(VideoStreamSpec),
    /// Decoded frames of this shape.
    Frames(FrameStreamSpec),
}

impl Format {
    /// The port kind this format flows on.
    #[must_use]
    pub const fn port_kind(&self) -> PortKind {
        match self {
            Self::Packets(_) => PortKind::Packets,
            Self::Frames(_) => PortKind::Frames,
        }
    }
}

impl From<VideoStreamSpec> for Format {
    fn from(stream: VideoStreamSpec) -> Self {
        Self::Packets(stream)
    }
}

impl From<FrameStreamSpec> for Format {
    fn from(frames: FrameStreamSpec) -> Self {
        Self::Frames(frames)
    }
}

/// One unit of data on an edge. Cloning shares the bytes or samples.
#[derive(Debug, Clone)]
pub enum Data {
    /// A compressed packet.
    Packet(EncodedVideoPacket),
    /// A decoded frame.
    Frame(VideoFrame),
}

impl Data {
    /// The port kind this data flows on.
    #[must_use]
    pub const fn port_kind(&self) -> PortKind {
        match self {
            Self::Packet(_) => PortKind::Packets,
            Self::Frame(_) => PortKind::Frames,
        }
    }

    /// The epoch it belongs to.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        match self {
            Self::Packet(packet) => packet.epoch,
            Self::Frame(frame) => frame.epoch(),
        }
    }

    /// Moves the data to `epoch`.
    pub const fn set_epoch(&mut self, epoch: Epoch) {
        match self {
            Self::Packet(packet) => packet.epoch = epoch,
            Self::Frame(frame) => frame.set_epoch(epoch),
        }
    }

    /// When it is shown.
    #[must_use]
    pub const fn pts(&self) -> Timestamp {
        match self {
            Self::Packet(packet) => packet.pts,
            Self::Frame(frame) => frame.pts(),
        }
    }

    /// Bytes carried (packets only).
    #[must_use]
    pub const fn byte_len(&self) -> u64 {
        match self {
            Self::Packet(packet) => packet.data.len() as u64,
            Self::Frame(_) => 0,
        }
    }
}

impl From<EncodedVideoPacket> for Data {
    fn from(packet: EncodedVideoPacket) -> Self {
        Self::Packet(packet)
    }
}

impl From<VideoFrame> for Data {
    fn from(frame: VideoFrame) -> Self {
        Self::Frame(frame)
    }
}

/// A control effect carried in band, ordered with the data around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// The data after this event has this format. Always the first item on an edge; again
    /// whenever the format changes. The pipeline negotiates it with each node in turn, so
    /// processors do not forward it themselves.
    Format(Format),
    /// Everything before this event belongs to an older epoch; stateful nodes reset.
    Discontinuity {
        /// The new epoch.
        epoch: Epoch,
        /// Where the new data starts, when known.
        at: Option<Timestamp>,
    },
    /// No more data will follow in this epoch.
    EndOfStream,
}

/// One item on an edge.
#[derive(Debug, Clone)]
pub enum Item {
    /// Data.
    Data(Data),
    /// An in-band event.
    Event(StreamEvent),
}
