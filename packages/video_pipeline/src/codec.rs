//! The traits codec backends implement (V2): decoders, encoders, and their factories.
//!
//! Both kinds of codec take input and hand out output separately, because they reorder and
//! look ahead: after each `send`, call `receive` until it returns `None`; after `flush`, do
//! so once more to get everything still held.

use moosicbox_video_pipeline_models::{
    Capabilities, CodecConfig, EncoderSettings, Unsupported, VideoStreamSpec,
};

use crate::{
    error::Result,
    frame::{FramePool, VideoFrame},
    packet::EncodedVideoPacket,
};

/// Turns packets into frames.
pub trait VideoDecoder: Send {
    /// The stream being decoded. Its frame spec is that of the frames handed out, which a
    /// decoder may learn (or see change) only as it decodes.
    fn spec(&self) -> &VideoStreamSpec;

    /// Takes the next packet, in decoding order.
    ///
    /// # Errors
    ///
    /// * If the packet cannot be decoded. The decoder stays usable: the next packets may be
    ///   fine.
    fn send(&mut self, packet: EncodedVideoPacket) -> Result<()>;

    /// The next frame in display order, in memory from `pool` unless it is a device frame,
    /// or `None` until more packets are sent.
    ///
    /// # Errors
    ///
    /// * If decoding fails, as for [`VideoDecoder::send`]
    fn receive(&mut self, pool: &FramePool) -> Result<Option<VideoFrame>>;

    /// Notes that no more packets follow: every frame still held can be received.
    ///
    /// # Errors
    ///
    /// * If decoding what is held fails
    fn flush(&mut self) -> Result<()>;

    /// Drops everything held, to start again at any keyframe (after a seek, or after
    /// [`VideoDecoder::flush`]).
    fn reset(&mut self);
}

/// Turns frames into packets.
///
/// An encoder encodes one run of frames, whose first is always a keyframe: after a seek a
/// new one is opened.
pub trait VideoEncoder: Send {
    /// The decoder configuration of the stream (`avcC`, `hvcC`, `av1C`), for the container's
    /// header. Known from the start, and the same for the same settings.
    fn config(&self) -> &CodecConfig;

    /// Takes the next frame, in display order. With `force_key` it becomes a keyframe that
    /// starts a closed group of pictures, whatever the settings' keyframe policy.
    ///
    /// # Errors
    ///
    /// * If the frame is not what the settings say, or encoding fails
    fn send(&mut self, frame: VideoFrame, force_key: bool) -> Result<()>;

    /// The next packet in decoding order, or `None` until more frames are sent.
    ///
    /// # Errors
    ///
    /// * If encoding fails
    fn receive(&mut self) -> Result<Option<EncodedVideoPacket>>;

    /// Notes that no more frames follow: every packet still held can be received.
    ///
    /// # Errors
    ///
    /// * If encoding what is held fails
    fn flush(&mut self) -> Result<()>;
}

/// Opens decoders of one backend.
pub trait DecoderFactory: Send + Sync {
    /// The backend's name, as preferences list it (`"mpeg2"`, `"h264-rusty"`).
    fn name(&self) -> &'static str;

    /// Whether the backend can run here at all. A hardware backend whose library or device
    /// is missing says so here, so that users learn why it was passed over.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Unavailable`] with what is missing
    fn availability(&self) -> Result<(), Unsupported> {
        Ok(())
    }

    /// What the backend can decode; empty when unavailable.
    fn capabilities(&self) -> Capabilities;

    /// Opens a decoder for `stream`, which the capabilities allow.
    ///
    /// # Errors
    ///
    /// * If the decoder cannot be set up (the registry then tries the next backend)
    fn open(&self, stream: &VideoStreamSpec) -> Result<Box<dyn VideoDecoder>>;
}

/// Opens encoders of one backend.
pub trait EncoderFactory: Send + Sync {
    /// The backend's name, as preferences list it (`"nvenc-av1"`, `"vaapi-hevc"`,
    /// `"rav1e"`).
    fn name(&self) -> &'static str;

    /// Whether the backend can run here at all; see [`DecoderFactory::availability`].
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Unavailable`] with what is missing
    fn availability(&self) -> Result<(), Unsupported> {
        Ok(())
    }

    /// What the backend can encode; empty when unavailable.
    fn capabilities(&self) -> Capabilities;

    /// Opens an encoder with `settings`, which are valid and the capabilities allow.
    ///
    /// # Errors
    ///
    /// * If the encoder cannot be set up (the registry then tries the next backend)
    fn open(&self, settings: &EncoderSettings) -> Result<Box<dyn VideoEncoder>>;
}
