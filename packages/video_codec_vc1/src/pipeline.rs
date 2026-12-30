//! The decoder as a backend of the video pipeline.

use moosicbox_video_pipeline::{
    DecoderFactory, EncodedVideoPacket, ErrorKind, FramePool, PipelineError, Result, VideoDecoder,
    VideoFrame, models::Epoch,
};
use moosicbox_video_pipeline_models::{
    Capabilities, ColorInfo, ColorPrimaries, FrameSpec, MatrixCoefficients, Timestamp,
    TransferCharacteristics, VideoCodec, VideoStreamSpec,
};

use crate::{BACKEND_NAME, DecodedPicture, Packet, Vc1Decoder, Vc1Error, capabilities};

impl From<Vc1Error> for PipelineError {
    /// Damage is an [`ErrorKind::Decode`] error, which a pipeline may skip; streams this
    /// decoder will never decode are [`ErrorKind::Unsupported`].
    fn from(error: Vc1Error) -> Self {
        let kind = match error {
            Vc1Error::Damaged(_) => ErrorKind::Decode,
            Vc1Error::Config(_) | Vc1Error::Unsupported(_) => ErrorKind::Unsupported,
            Vc1Error::Buffer { .. } => ErrorKind::Internal,
        };
        Self::from_source(kind, error)
    }
}

/// Opens [`Vc1Decoder`]s for a pipeline's
/// [`CodecRegistry`](moosicbox_video_pipeline::CodecRegistry), under the name
/// [`BACKEND_NAME`].
///
/// ```rust
/// use moosicbox_video_codec_vc1::Vc1DecoderFactory;
/// use moosicbox_video_pipeline::CodecRegistry;
///
/// let mut registry = CodecRegistry::new();
/// registry.register_decoder(Vc1DecoderFactory);
/// assert_eq!(registry.decoder_capabilities()[0].backend, "vc1");
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Vc1DecoderFactory;

impl DecoderFactory for Vc1DecoderFactory {
    fn name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn capabilities(&self) -> Capabilities {
        capabilities()
    }

    /// Opens a decoder for `stream`.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Unsupported`] if the stream is of another codec or profile, or its
    ///   configuration has no sequence header
    /// * [`ErrorKind::Decode`] if its configuration is damaged
    fn open(&self, stream: &VideoStreamSpec) -> Result<Box<dyn VideoDecoder>> {
        if stream.codec != VideoCodec::Vc1 {
            let error = Vc1Error::Unsupported(format!("the codec is {}", stream.codec));
            return Err(error.into());
        }
        let mut decoder = PipelineDecoder {
            decoder: Vc1Decoder::new(stream.config.as_ref())?,
            container: stream.clone(),
            stream: stream.clone(),
            last: None,
        };
        decoder.update_stream();
        Ok(Box::new(decoder))
    }
}

/// A [`Vc1Decoder`] behind the pipeline's trait.
struct PipelineDecoder {
    decoder: Vc1Decoder,
    /// The stream as its container describes it.
    container: VideoStreamSpec,
    /// The same, corrected by the headers in effect.
    stream: VideoStreamSpec,
    /// When the picture of the packet sent last is shown, and its epoch.
    last: Option<(Timestamp, Epoch)>,
}

impl PipelineDecoder {
    /// The stream's headers know the pictures best, but the container's colours stand where
    /// they name none.
    const fn describe(&self, mut frame: FrameSpec) -> FrameSpec {
        frame.color = with_fallback(frame.color, self.container.frame.color);
        frame
    }

    fn update_stream(&mut self) {
        if let Some(frame) = self.decoder.spec() {
            self.stream.frame = self.describe(frame);
            self.stream.frame_rate = self
                .container
                .frame_rate
                .or_else(|| self.decoder.frame_rate());
        }
    }

    fn convert(&self, picture: &DecodedPicture, pool: &FramePool) -> Result<VideoFrame> {
        // Only the later pictures of a packet with several have no time.
        let pts = picture
            .pts()
            .or_else(|| self.last.map(|(pts, _)| pts))
            .unwrap_or_else(|| Timestamp::zero(self.stream.time_base));
        let mut frame = pool.frame(self.describe(*picture.spec()), pts)?;
        for (index, plane) in frame.planes_mut().iter_mut().flatten().enumerate() {
            picture.copy_plane(index, plane.data, plane.stride)?;
        }
        frame.set_duration(picture.duration());
        frame.set_field(picture.field());
        if let Some((_, epoch)) = self.last {
            frame.set_epoch(epoch);
        }
        Ok(frame)
    }
}

/// `color` with what it leaves unspecified taken from `fallback`.
const fn with_fallback(color: ColorInfo, fallback: ColorInfo) -> ColorInfo {
    ColorInfo {
        matrix: match color.matrix {
            MatrixCoefficients::Unspecified => fallback.matrix,
            matrix => matrix,
        },
        primaries: match color.primaries {
            ColorPrimaries::Unspecified => fallback.primaries,
            primaries => primaries,
        },
        transfer: match color.transfer {
            TransferCharacteristics::Unspecified => fallback.transfer,
            transfer => transfer,
        },
        range: color.range,
    }
}

impl VideoDecoder for PipelineDecoder {
    fn spec(&self) -> &VideoStreamSpec {
        &self.stream
    }

    fn send(&mut self, packet: EncodedVideoPacket) -> Result<()> {
        let sent = self.decoder.send(&Packet {
            data: &packet.data,
            pts: Some(packet.pts),
            duration: packet.duration,
        });
        self.last = Some((packet.pts, packet.epoch));
        self.update_stream();
        Ok(sent?)
    }

    fn receive(&mut self, pool: &FramePool) -> Result<Option<VideoFrame>> {
        self.decoder
            .receive()?
            .map(|picture| self.convert(&picture, pool))
            .transpose()
    }

    fn flush(&mut self) -> Result<()> {
        self.decoder.flush();
        Ok(())
    }

    fn reset(&mut self) {
        // Where the stream starts again may have no headers of its own, and what was decoded
        // last may have had others.
        match &self.container.config {
            Some(config) => {
                if let Ok(decoder) = Vc1Decoder::new(Some(config)) {
                    self.decoder = decoder;
                }
            }
            None => self.decoder.reset(),
        }
        self.last = None;
        self.update_stream();
    }
}
