//! What can go wrong while decoding.

/// Why some of the data given to the decoder could not be decoded.
///
/// The decoder stays usable after any of these: it skips what it could not use and goes on
/// with the next picture. Damage inside a picture's slices is not an error; it is concealed
/// and counted in [`crate::DecodedFrame::damaged_macroblocks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// A sequence header or extension is malformed.
    #[error("invalid MPEG sequence header: {0}")]
    InvalidSequence(&'static str),
    /// A picture header or extension is malformed.
    #[error("invalid MPEG picture header: {0}")]
    InvalidPicture(&'static str),
    /// The stream uses a part of the standard this decoder does not implement.
    #[error("unsupported MPEG-2 feature: {0}")]
    Unsupported(&'static str),
    /// The pictures are larger than [`crate::DecoderOptions::max_pixels`].
    #[error("{width}x{height} pictures exceed the limit of {max_pixels} pixels")]
    TooLarge {
        /// The pictures' width.
        width: u32,
        /// The pictures' height.
        height: u32,
        /// The configured limit.
        max_pixels: u32,
    },
    /// The configuration is for another codec.
    #[error("the codec configuration is not an MPEG-2 sequence header")]
    WrongCodec,
}
