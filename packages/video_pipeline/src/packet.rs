//! Compressed video packets.

use bytes::Bytes;
use moosicbox_audio_pipeline_models::Epoch;
use moosicbox_video_pipeline_models::Timestamp;

/// One coded picture (or, from a container, one sample) of a video stream.
///
/// Packets travel in decoding order; `pts` says when the picture is shown. Cloning shares
/// the bytes.
#[derive(Debug, Clone)]
pub struct EncodedVideoPacket {
    /// The coded bytes, framed as the stream's codec configuration says.
    pub data: Bytes,
    /// When the picture is shown.
    pub pts: Timestamp,
    /// When the picture must be decoded. `None` when the source does not say (Matroska
    /// stores presentation times only); encoders always set it, muxers need it.
    pub dts: Option<Timestamp>,
    /// How long the picture is shown, when known.
    pub duration: Option<Timestamp>,
    /// Whether decoding can start at this packet.
    pub keyframe: bool,
    /// The epoch it belongs to; the pipeline stamps it when the packet is emitted.
    pub epoch: Epoch,
}

impl EncodedVideoPacket {
    /// A packet holding `data`, shown at `pts`: not a keyframe, with no decoding time or
    /// duration.
    #[must_use]
    pub fn new(data: impl Into<Bytes>, pts: Timestamp) -> Self {
        Self {
            data: data.into(),
            pts,
            dts: None,
            duration: None,
            keyframe: false,
            epoch: Epoch::INITIAL,
        }
    }

    /// The same packet with decoding time `dts`.
    #[must_use]
    pub const fn with_dts(mut self, dts: Timestamp) -> Self {
        self.dts = Some(dts);
        self
    }

    /// The same packet lasting `duration`.
    #[must_use]
    pub const fn with_duration(mut self, duration: Timestamp) -> Self {
        self.duration = Some(duration);
        self
    }

    /// The same packet, a keyframe or not.
    #[must_use]
    pub const fn with_keyframe(mut self, keyframe: bool) -> Self {
        self.keyframe = keyframe;
        self
    }
}
