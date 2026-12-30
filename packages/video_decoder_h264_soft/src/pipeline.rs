//! The decoder as a backend of the video pipeline.

use moosicbox_video_pipeline::{
    DecoderFactory, EncodedVideoPacket, ErrorKind, FramePool, PipelineError, Result, VideoDecoder,
    VideoFrame, models::Epoch,
};
use moosicbox_video_pipeline_models::{
    Capabilities, ColorInfo, ColorPrimaries, FrameSpec, MatrixCoefficients, Timestamp,
    TransferCharacteristics, VideoCodec, VideoStreamSpec,
};

use crate::{
    BACKEND_NAME, DecodedPicture, DecoderOptions, H264Decoder, H264Error, Packet, capabilities,
};

impl From<H264Error> for PipelineError {
    /// Damage is an [`ErrorKind::Decode`] error, which a pipeline may skip; streams this
    /// decoder will never decode are [`ErrorKind::Unsupported`].
    fn from(error: H264Error) -> Self {
        let kind = match error {
            H264Error::Damaged(_) => ErrorKind::Decode,
            H264Error::Config(_) | H264Error::Unsupported(_) => ErrorKind::Unsupported,
            H264Error::Buffer { .. } => ErrorKind::Internal,
        };
        Self::from_source(kind, error)
    }
}

/// Opens [`H264Decoder`]s for a pipeline's
/// [`CodecRegistry`](moosicbox_video_pipeline::CodecRegistry), under the name
/// [`BACKEND_NAME`].
///
/// ```rust
/// use moosicbox_video_decoder_h264_soft::H264DecoderFactory;
/// use moosicbox_video_pipeline::CodecRegistry;
///
/// let mut registry = CodecRegistry::new();
/// registry.register_decoder(H264DecoderFactory::default());
/// assert_eq!(registry.decoder_capabilities()[0].backend, "h264-soft");
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct H264DecoderFactory {
    options: DecoderOptions,
}

impl H264DecoderFactory {
    /// Opens decoders that work as `options` say.
    #[must_use]
    pub const fn new(options: DecoderOptions) -> Self {
        Self { options }
    }
}

impl DecoderFactory for H264DecoderFactory {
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
    /// * [`ErrorKind::Unsupported`] if the stream is of another codec or uses something this
    ///   decoder does not handle, or its configuration is no `avcC` record
    /// * [`ErrorKind::Decode`] if its configuration is damaged
    fn open(&self, stream: &VideoStreamSpec) -> Result<Box<dyn VideoDecoder>> {
        if stream.codec != VideoCodec::H264 {
            let error = H264Error::Unsupported(format!("the codec is {}", stream.codec));
            return Err(error.into());
        }
        Ok(Box::new(PipelineDecoder {
            decoder: H264Decoder::new(stream.config.as_ref(), self.options)?,
            container: stream.clone(),
            stream: stream.clone(),
            last: None,
        }))
    }
}

/// A [`H264Decoder`] behind the pipeline's trait.
struct PipelineDecoder {
    decoder: H264Decoder,
    /// The stream as its container describes it.
    container: VideoStreamSpec,
    /// The same, corrected by the picture received last.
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

    fn convert(&self, picture: &DecodedPicture, pool: &FramePool) -> Result<VideoFrame> {
        // Only a picture whose first slice was lost has no time.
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
        Ok(sent?)
    }

    fn receive(&mut self, pool: &FramePool) -> Result<Option<VideoFrame>> {
        let Some(picture) = self.decoder.receive()? else {
            return Ok(None);
        };
        let frame = self.convert(&picture, pool)?;
        self.stream.frame = *frame.spec();
        Ok(Some(frame))
    }

    fn flush(&mut self) -> Result<()> {
        Ok(self.decoder.flush()?)
    }

    fn reset(&mut self) {
        self.decoder.reset();
        self.last = None;
    }
}
