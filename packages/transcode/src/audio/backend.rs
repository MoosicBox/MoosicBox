//! The audio codecs jobs work with: the audio pipeline's packet decoders, and its nodes that
//! encode to packets.

use std::fmt::Debug;

use moosicbox_audio_pipeline::{
    ErrorKind, PipelineError, Processor, Result, nodes::AudioDecoderRegistry,
};
use moosicbox_mp4::SampleEntry;
use moosicbox_transcode_models::AudioRendition;
use switchy_thread::sync::Arc;

/// What an encoder's packets are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEncoding {
    /// The sample entry of the header. An Opus pre-skip is ignored.
    pub entry: SampleEntry,
    /// How many samples the sound that comes out of a decoder lags behind what the encoder was
    /// given (Opus: the pre-skip; AAC: the encoder delay).
    pub delay: u32,
}

/// Opens encoders of one backend.
pub trait AudioEncoderFactory: Debug + Send + Sync + 'static {
    /// The backend's name.
    fn name(&self) -> &str;

    /// What this backend makes of `rendition`, always the same, or `None` when it is not for
    /// this backend.
    ///
    /// # Errors
    ///
    /// * If the rendition is for this backend, but cannot be encoded
    fn describe(&self, rendition: &AudioRendition) -> Result<Option<AudioEncoding>>;

    /// Opens an encoder for `rendition`: sound at 48 kHz in the rendition's layout in, packets
    /// of [`packet_samples`] samples out, the first one for the first sound it is given. What
    /// the packets say to trim is not looked at.
    ///
    /// Every segment gets an encoder of its own. A decoder comes to it from another one, and
    /// leaves it for another one, just before the packets numbered `splices` (from 0). If
    /// packets of the codec refer to earlier ones, these must be coded such that this is not
    /// heard.
    ///
    /// [`packet_samples`]: moosicbox_transcode_models::AudioRenditionCodec::packet_samples
    ///
    /// # Errors
    ///
    /// * If the encoder cannot be opened
    fn open(&self, rendition: &AudioRendition, splices: [u64; 2]) -> Result<Box<dyn Processor>>;
}

/// The audio codecs there are.
#[derive(Debug, Clone, Default)]
pub struct AudioBackends {
    /// The decoders. For a track whose codec has no [`Codec`] of its own, factories find the
    /// [`Track`] in the codec-private data; for Opus and AAC an [`AudioCodecConfig`]; for
    /// others the container's [`Bytes`], if it has any.
    ///
    /// [`AudioCodecConfig`]: moosicbox_audio_pipeline::models::AudioCodecConfig
    /// [`Bytes`]: bytes::Bytes
    /// [`Codec`]: moosicbox_audio_pipeline::models::Codec
    /// [`Track`]: moosicbox_matroska::Track
    pub decoders: AudioDecoderRegistry,
    /// The encoders, those to try first in front.
    pub encoders: Vec<Arc<dyn AudioEncoderFactory>>,
}

impl AudioBackends {
    /// The first backend that encodes `rendition`, and what it makes; if none does, why the
    /// first that tried did not.
    pub(super) fn encoder_for(
        &self,
        rendition: &AudioRendition,
    ) -> Result<(Arc<dyn AudioEncoderFactory>, AudioEncoding)> {
        let mut failure = None;
        for factory in &self.encoders {
            match factory.describe(rendition) {
                Ok(Some(encoding)) => return Ok((Arc::clone(factory), encoding)),
                Ok(None) => {}
                Err(error) => failure = failure.or(Some(error)),
            }
        }
        Err(failure.unwrap_or_else(|| {
            PipelineError::new(
                ErrorKind::Unsupported,
                format!("nothing encodes {:?}", rendition.codec),
            )
        }))
    }
}
