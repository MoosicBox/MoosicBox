//! The audio codecs jobs work with: nodes of the audio pipeline, behind factories.

use std::fmt::Debug;

use moosicbox_audio_pipeline::{ErrorKind, FormatInfo, PipelineError, Processor, Result};
use moosicbox_matroska::Track;
use moosicbox_mp4::SampleEntry;
use moosicbox_transcode_models::AudioRendition;
use switchy_thread::sync::Arc;

/// A decoder, ready for a track's packets.
pub struct AudioDecoder {
    /// Packets in, sound out.
    ///
    /// The position of each block it emits is that of the packet the sound is of, plus the
    /// sound before it in that packet; the container's codec delay is not taken off. A packet
    /// it fails on with [`ErrorKind::Decode`] is passed over, and is silent.
    pub node: Box<dyn Processor>,
    /// The format to start it with.
    pub input: FormatInfo,
}

/// Opens decoders of one backend.
pub trait AudioDecoderFactory: Debug + Send + Sync + 'static {
    /// The backend's name.
    fn name(&self) -> &str;

    /// Opens a decoder for `track`, or returns `None` when it is not for this backend.
    ///
    /// Every segment gets one of its own.
    ///
    /// # Errors
    ///
    /// * If the track is for this backend, but cannot be decoded
    fn open(&self, track: &Track) -> Result<Option<AudioDecoder>>;
}

/// An encoder, ready for sound at 48 kHz in the rendition's layout.
pub struct AudioEncoder {
    /// Sound in, packets of
    /// [`packet_samples`](moosicbox_transcode_models::AudioRenditionCodec::packet_samples)
    /// samples out, the first one for the first sound it is given.
    pub node: Box<dyn Processor>,
    /// What the packets are, for the header. An Opus pre-skip is ignored.
    pub entry: SampleEntry,
    /// How many samples the sound that comes out of a decoder lags behind what the encoder was
    /// given (Opus: the pre-skip; AAC: the encoder delay).
    pub delay: u32,
}

/// Opens encoders of one backend.
pub trait AudioEncoderFactory: Debug + Send + Sync + 'static {
    /// The backend's name.
    fn name(&self) -> &str;

    /// Opens an encoder for `rendition`, or returns `None` when it is not for this backend.
    ///
    /// Every segment gets one of its own, and all must have the same `entry`.
    ///
    /// # Errors
    ///
    /// * If the rendition is for this backend, but cannot be encoded
    fn open(&self, rendition: &AudioRendition) -> Result<Option<AudioEncoder>>;
}

/// The audio codecs there are, those to try first in front.
#[derive(Debug, Clone, Default)]
pub struct AudioBackends {
    /// The decoders.
    pub decoders: Vec<Arc<dyn AudioDecoderFactory>>,
    /// The encoders.
    pub encoders: Vec<Arc<dyn AudioEncoderFactory>>,
}

impl AudioBackends {
    /// The first backend that decodes `track`.
    pub(super) fn decoder_for(&self, track: &Track) -> Result<Arc<dyn AudioDecoderFactory>> {
        first(
            &self.decoders,
            |factory| factory.open(track),
            || format!("nothing decodes {}", track.codec_id),
        )
        .map(|(factory, _)| factory)
    }

    /// The first backend that encodes `rendition`, and an encoder.
    pub(super) fn encoder_for(
        &self,
        rendition: &AudioRendition,
    ) -> Result<(Arc<dyn AudioEncoderFactory>, AudioEncoder)> {
        first(
            &self.encoders,
            |factory| factory.open(rendition),
            || format!("nothing encodes {:?}", rendition.codec),
        )
    }
}

/// The first of `factories` that opens; if none does, why the first that tried did not.
fn first<F: ?Sized, T>(
    factories: &[Arc<F>],
    open: impl Fn(&F) -> Result<Option<T>>,
    nothing: impl FnOnce() -> String,
) -> Result<(Arc<F>, T)> {
    let mut failure = None;
    for factory in factories {
        match open(factory) {
            Ok(Some(opened)) => return Ok((Arc::clone(factory), opened)),
            Ok(None) => {}
            Err(error) => failure = failure.or(Some(error)),
        }
    }
    Err(failure.unwrap_or_else(|| PipelineError::new(ErrorKind::Unsupported, nothing())))
}
