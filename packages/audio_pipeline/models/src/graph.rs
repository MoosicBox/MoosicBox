//! The pipeline graph: identifiers, port kinds, formats on edges, and the serializable
//! description of a built pipeline.

use alloc::{
    collections::BTreeMap,
    string::{String, ToString},
    vec::Vec,
};

use crate::{
    codec::{Codec, Container},
    spec::StreamSpec,
};

/// Identifies a node within one pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NodeId(pub u32);

/// Identifies a queue (a cross-segment hand-off) within one pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QueueId(pub u32);

/// Identifies an edge (a connection between two nodes) within one pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EdgeId(pub u32);

/// Identifies a segment (a run of nodes on one executor) within one pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SegmentId(pub u32);

/// What flows along an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum PortKind {
    /// Raw bytes (files, HTTP bodies, muxed output).
    Bytes,
    /// Compressed codec packets.
    Packets,
    /// Decoded audio.
    Pcm,
}

/// The role of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum NodeKind {
    /// Produces data (no input port).
    Source,
    /// Transforms data (one input, one output).
    Processor,
    /// Consumes data (no output port).
    Sink,
}

/// Where a segment runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum ExecutorKind {
    /// A dedicated thread, for long-lived blocking work (demux, decode, encode).
    Thread,
    /// The async runtime's blocking pool, for short-lived blocking jobs.
    Blocking,
    /// An async task, for non-blocking I/O sources.
    Async,
    /// Driven by its consumer's polling (no thread or task of its own).
    Inline,
}

/// The compressed stream on a packets edge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct PacketFormat {
    /// The codec.
    pub codec: Codec,
    /// The decoded signal the packets represent.
    pub spec: StreamSpec,
    /// Frames per packet, when fixed.
    pub frames_per_packet: Option<u32>,
}

/// The byte stream on a bytes edge. Fields are `None` until known (before probing).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct ByteFormat {
    /// The container, when known.
    pub container: Option<Container>,
    /// The codec inside it, when known.
    pub codec: Option<Codec>,
    /// The MIME type, when known.
    pub mime_type: Option<String>,
    /// Total length in bytes, when known.
    pub len: Option<u64>,
}

/// The format on an edge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum Format {
    /// Bytes.
    Bytes(ByteFormat),
    /// Compressed packets.
    Packets(PacketFormat),
    /// Decoded audio.
    Pcm(StreamSpec),
}

impl Format {
    /// The port kind this format flows on.
    #[must_use]
    pub const fn port_kind(&self) -> PortKind {
        match self {
            Self::Bytes(_) => PortKind::Bytes,
            Self::Packets(_) => PortKind::Packets,
            Self::Pcm(_) => PortKind::Pcm,
        }
    }
}

/// What a node is, for descriptions and snapshots.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct NodeDescriptor {
    /// A short type name (`"symphonia_decoder"`, `"resample"`, ...).
    pub name: String,
    /// Its role.
    pub kind: NodeKind,
    /// Input port kind (`None` for sources).
    pub input: Option<PortKind>,
    /// Output port kind (`None` for sinks).
    pub output: Option<PortKind>,
    /// Inserted automatically by format negotiation rather than by the caller.
    pub auto: bool,
    /// Human-readable configuration (`"to_rate" => "48000"`, ...).
    pub config: BTreeMap<String, String>,
}

impl NodeDescriptor {
    /// A descriptor with no configuration, not auto-inserted.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        kind: NodeKind,
        input: Option<PortKind>,
        output: Option<PortKind>,
    ) -> Self {
        Self {
            name: name.into(),
            kind,
            input,
            output,
            auto: false,
            config: BTreeMap::new(),
        }
    }

    /// Adds a configuration entry.
    #[must_use]
    pub fn with_config(mut self, key: impl Into<String>, value: &(impl ToString + ?Sized)) -> Self {
        self.config.insert(key.into(), value.to_string());
        self
    }

    /// Marks the node as auto-inserted.
    #[must_use]
    pub const fn auto(mut self) -> Self {
        self.auto = true;
        self
    }
}

/// An edge in a pipeline description.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct EdgeDescription {
    /// The edge.
    pub id: EdgeId,
    /// Upstream node.
    pub from: NodeId,
    /// Downstream node.
    pub to: NodeId,
    /// What flows along it.
    pub kind: PortKind,
    /// The negotiated format, once known.
    pub format: Option<Format>,
    /// The queue carrying it across segments, if it crosses one.
    pub queue: Option<QueueId>,
}

/// A segment in a pipeline description.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct SegmentDescription {
    /// The segment.
    pub id: SegmentId,
    /// Where it runs.
    pub executor: ExecutorKind,
    /// Its nodes, upstream first.
    pub nodes: Vec<NodeId>,
}

/// A queue in a pipeline description.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct QueueDescription {
    /// The queue.
    pub id: QueueId,
    /// What its capacity counts.
    pub unit: CostUnit,
    /// Capacity in `unit`s.
    pub capacity: u64,
}

/// What a queue's capacity counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum CostUnit {
    /// Audio frames (PCM edges).
    Frames,
    /// Bytes (bytes and packets edges).
    Bytes,
}

/// The full shape of a built pipeline: nodes (including auto-inserted converters), edges
/// with their negotiated formats, segments with their executors, and queues.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct PipelineDescription {
    /// Nodes by id.
    pub nodes: BTreeMap<NodeId, NodeDescriptor>,
    /// Edges, upstream first.
    pub edges: Vec<EdgeDescription>,
    /// Segments, upstream first.
    pub segments: Vec<SegmentDescription>,
    /// Queues by id.
    pub queues: BTreeMap<QueueId, QueueDescription>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{ChannelLayout, SampleFormat};
    use pretty_assertions::assert_eq;

    #[test]
    fn format_port_kinds() {
        let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32);
        assert_eq!(Format::Pcm(spec).port_kind(), PortKind::Pcm);
        assert_eq!(
            Format::Packets(PacketFormat {
                codec: Codec::Opus,
                spec,
                frames_per_packet: Some(960),
            })
            .port_kind(),
            PortKind::Packets
        );
        assert_eq!(
            Format::Bytes(ByteFormat::default()).port_kind(),
            PortKind::Bytes
        );
    }

    #[test]
    fn descriptor_builder() {
        let descriptor = NodeDescriptor::new(
            "resample",
            NodeKind::Processor,
            Some(PortKind::Pcm),
            Some(PortKind::Pcm),
        )
        .with_config("to_rate", &48_000)
        .auto();
        assert!(descriptor.auto);
        assert_eq!(descriptor.config["to_rate"], "48000");
    }
}
