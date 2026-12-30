//! The decoder as a backend of the video pipeline.

use moosicbox_video_pipeline::{
    DecoderFactory, EncodedVideoPacket, ErrorKind, FramePool, PipelineError, Result, VideoDecoder,
    VideoFrame, models::Epoch,
};
use moosicbox_video_pipeline_models::{
    BackendKind, Capabilities, ColorInfo, ColorPrimaries, FrameSpec, MatrixCoefficients,
    PixelFormat, Timestamp, TransferCharacteristics, VideoCodec, VideoStreamSpec,
};

use crate::{DecodeError, DecodedFrame, DecoderOptions, Mpeg2Decoder};

/// The widest and tallest picture a sequence header can describe.
const MAX_CODED_DIMENSION: u32 = (1 << 14) - 1;

impl From<DecodeError> for PipelineError {
    /// Malformed headers are [`ErrorKind::Decode`] errors, which a pipeline may skip; streams
    /// this decoder will never decode are [`ErrorKind::Unsupported`].
    fn from(error: DecodeError) -> Self {
        let kind = match error {
            DecodeError::InvalidSequence(_) | DecodeError::InvalidPicture(_) => ErrorKind::Decode,
            DecodeError::Unsupported(_)
            | DecodeError::TooLarge { .. }
            | DecodeError::WrongCodec => ErrorKind::Unsupported,
        };
        Self::from_source(kind, error)
    }
}

/// Opens [`Mpeg2Decoder`]s for a pipeline's
/// [`CodecRegistry`](moosicbox_video_pipeline::CodecRegistry), under the name `mpeg2`.
///
/// ```rust
/// use moosicbox_video_codec_mpeg2::Mpeg2DecoderFactory;
/// use moosicbox_video_pipeline::CodecRegistry;
///
/// let mut registry = CodecRegistry::new();
/// registry.register_decoder(Mpeg2DecoderFactory::default());
/// assert_eq!(registry.decoder_capabilities()[0].backend, "mpeg2");
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Mpeg2DecoderFactory {
    options: DecoderOptions,
}

impl Mpeg2DecoderFactory {
    /// The backend's name.
    pub const NAME: &'static str = "mpeg2";

    /// Opens decoders that work as `options` say.
    #[must_use]
    pub const fn new(options: DecoderOptions) -> Self {
        Self { options }
    }
}

impl DecoderFactory for Mpeg2DecoderFactory {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            codecs: [VideoCodec::Mpeg2].into(),
            pixel_formats: [
                PixelFormat::Yuv420p,
                PixelFormat::Yuv422p,
                PixelFormat::Yuv444p,
            ]
            .into(),
            max_width: MAX_CODED_DIMENSION,
            max_height: MAX_CODED_DIMENSION,
            ..Capabilities::new(Self::NAME, BackendKind::Native)
        }
    }

    /// Opens a decoder for `stream`.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Unsupported`] if the stream is for another codec, is scalable, or has
    ///   pictures larger than [`DecoderOptions::max_pixels`]
    /// * [`ErrorKind::Decode`] if the stream's configuration is malformed
    fn open(&self, stream: &VideoStreamSpec) -> Result<Box<dyn VideoDecoder>> {
        Ok(Box::new(PipelineDecoder::open(stream, self.options)?))
    }
}

/// An [`Mpeg2Decoder`] behind the pipeline's trait.
struct PipelineDecoder {
    decoder: Mpeg2Decoder,
    /// The stream as its container describes it.
    container: VideoStreamSpec,
    /// The same, corrected by the sequence header in effect.
    stream: VideoStreamSpec,
    /// When the packet sent last is shown, and its epoch.
    last: Option<(Timestamp, Epoch)>,
}

impl PipelineDecoder {
    fn open(stream: &VideoStreamSpec, options: DecoderOptions) -> Result<Self, DecodeError> {
        if stream.codec != VideoCodec::Mpeg2 {
            return Err(DecodeError::WrongCodec);
        }
        let (width, height) = (stream.frame.width.get(), stream.frame.height.get());
        if u64::from(width) * u64::from(height) > u64::from(options.max_pixels) {
            return Err(DecodeError::TooLarge {
                width,
                height,
                max_pixels: options.max_pixels,
            });
        }
        let mut decoder = Mpeg2Decoder::with_options(options);
        if let Some(config) = &stream.config {
            decoder.configure(config)?;
        }
        let mut this = Self {
            decoder,
            container: stream.clone(),
            stream: stream.clone(),
            last: None,
        };
        this.update_stream();
        Ok(this)
    }

    /// The sequence header knows the pictures best, but the container's colours stand where it
    /// names none.
    const fn describe(&self, mut frame: FrameSpec) -> FrameSpec {
        frame.color = with_fallback(frame.color, self.container.frame.color);
        frame
    }

    fn update_stream(&mut self) {
        if let Some(sequence) = self.decoder.sequence().copied() {
            self.stream.frame = self.describe(sequence.frame);
            // The container's rate is that of coded frames; the header's counts those that
            // 3:2 pulldown adds.
            self.stream.frame_rate = self.container.frame_rate.or(Some(sequence.frame_rate));
        }
    }

    fn convert(&self, decoded: &DecodedFrame, pool: &FramePool) -> Result<VideoFrame> {
        // Only a frame behind an undecodable one in the first packet has no timestamp.
        let pts = decoded
            .pts
            .or_else(|| self.last.map(|(pts, _)| pts))
            .unwrap_or_else(|| Timestamp::zero(self.stream.time_base));
        let mut frame = pool.frame(self.describe(decoded.spec), pts)?;
        for (index, plane) in frame.planes_mut().iter_mut().flatten().enumerate() {
            plane.copy_from(decoded.buffer.plane(index), decoded.buffer.stride(index))?;
        }
        frame.set_duration(Some(decoded.duration));
        frame.set_field(decoded.field);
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
        let sent = self.decoder.send(&packet.data, Some(packet.pts));
        self.last = Some((packet.pts, packet.epoch));
        self.update_stream();
        Ok(sent?)
    }

    fn receive(&mut self, pool: &FramePool) -> Result<Option<VideoFrame>> {
        self.decoder
            .receive()
            .map(|decoded| self.convert(&decoded, pool))
            .transpose()
    }

    fn flush(&mut self) -> Result<()> {
        self.decoder.flush();
        Ok(())
    }

    fn reset(&mut self) {
        self.decoder.reset();
        self.last = None;
        // Where the stream starts again may have no header of its own, and what was decoded
        // last may have had another.
        if let Some(config) = &self.container.config {
            // It was read without an error when the decoder was opened.
            let _ = self.decoder.configure(config);
        }
        self.update_stream();
    }
}
