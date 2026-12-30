//! The crate's error type.

use moosicbox_video_pipeline_models::VideoCodec;

/// Why a playlist or codec string cannot be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A text that a playlist cannot hold: empty, or with a line break, a quote, or, for a
    /// URI, a `#` at its start.
    #[error("the {what} cannot be {value:?}")]
    InvalidText {
        /// What the text is for.
        what: &'static str,
        /// The text.
        value: String,
    },
    /// Values that contradict each other or the standard.
    #[error("invalid playlist: {0}")]
    Invalid(&'static str),
    /// Bytes that are not a configuration of the codec.
    #[error("not a decoder configuration record")]
    InvalidConfig,
    /// A codec that HLS does not deliver.
    #[error("{0} has no codec string for HLS")]
    UnsupportedCodec(VideoCodec),
}
