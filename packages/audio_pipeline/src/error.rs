//! The pipeline's single error type.

use std::sync::Arc;

use moosicbox_audio_pipeline_models::NodeId;

/// What kind of failure an error is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ErrorKind {
    /// Reading or writing bytes failed.
    Io,
    /// A server can't be reached, or can't serve now: what it has may be fine.
    Unreachable,
    /// A format, codec, or operation is not supported.
    Unsupported,
    /// Two nodes could not agree on a format.
    Negotiation,
    /// Decoding failed.
    Decode,
    /// Encoding failed.
    Encode,
    /// An audio device failed.
    Device,
    /// A seek failed.
    Seek,
    /// The pipeline was stopped on request.
    Cancelled,
    /// A queue or stream closed before the data it was waiting for arrived.
    Closed,
    /// A node misbehaved (panicked, broke a protocol rule) or the pipeline was miswired.
    Internal,
}

impl std::fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Io => "I/O",
            Self::Unreachable => "unreachable",
            Self::Unsupported => "unsupported",
            Self::Negotiation => "negotiation",
            Self::Decode => "decode",
            Self::Encode => "encode",
            Self::Device => "device",
            Self::Seek => "seek",
            Self::Cancelled => "cancelled",
            Self::Closed => "closed",
            Self::Internal => "internal",
        })
    }
}

/// An error anywhere in a pipeline.
///
/// Nodes create errors without a node id; the pipeline stamps the id of the node the error
/// came out of as it propagates, so an error raised deep inside a chain is attributed to
/// the node that raised it, not to the upstream node whose `emit` call returned it.
///
/// Cloning is cheap (the source is shared), so one failure can be reported to every waiter.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{kind} error{}: {message}", node.map_or_else(String::new, |n| format!(" in node {}", n.0)))]
pub struct PipelineError {
    /// The node the error came from, once known.
    pub node: Option<NodeId>,
    /// What kind of failure it is.
    pub kind: ErrorKind,
    /// What happened.
    pub message: String,
    #[source]
    source: Option<Arc<dyn std::error::Error + Send + Sync>>,
}

impl PipelineError {
    /// An error of `kind` with `message`.
    #[must_use]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            node: None,
            kind,
            message: message.into(),
            source: None,
        }
    }

    /// An error of `kind` caused by `source`, described by its `Display`.
    #[must_use]
    pub fn from_source(
        kind: ErrorKind,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            node: None,
            kind,
            message: source.to_string(),
            source: Some(Arc::new(source)),
        }
    }

    /// Attributes the error to `node` unless it already names a node.
    #[must_use]
    pub const fn at(mut self, node: NodeId) -> Self {
        if self.node.is_none() {
            self.node = Some(node);
        }
        self
    }

    /// The error for a pipeline stopped on request.
    #[must_use]
    pub fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled, "the pipeline was stopped")
    }

    /// Whether the pipeline was stopped on request rather than failing.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.kind == ErrorKind::Cancelled
    }
}

impl From<std::io::Error> for PipelineError {
    fn from(error: std::io::Error) -> Self {
        Self::from_source(ErrorKind::Io, error)
    }
}

/// What a decoder does when a packet fails to decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorPolicy {
    /// Fail the pipeline on the first error.
    Fail,
    /// Skip the packet, count it as a recovered error, and fail only after
    /// `max_consecutive` failures in a row.
    SkipPacket {
        /// Consecutive failures tolerated before failing.
        max_consecutive: u32,
    },
}

impl Default for ErrorPolicy {
    fn default() -> Self {
        Self::SkipPacket { max_consecutive: 8 }
    }
}

/// Shorthand for results in this crate.
pub type Result<T, E = PipelineError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_attribution_wins() {
        let error = PipelineError::new(ErrorKind::Decode, "bad packet")
            .at(NodeId(3))
            .at(NodeId(1));
        assert_eq!(error.node, Some(NodeId(3)));
        assert_eq!(error.to_string(), "decode error in node 3: bad packet");
    }

    #[test]
    fn io_errors_keep_their_source() {
        let error: PipelineError =
            std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short read").into();
        assert_eq!(error.kind, ErrorKind::Io);
        assert!(std::error::Error::source(&error).is_some());
    }
}
