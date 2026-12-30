//! The factories for the pipeline's codec registry.

use std::path::{Path, PathBuf};

use moosicbox_video_encoder::{EncodeError, PipelineEncoder};
use moosicbox_video_pipeline::{EncoderFactory, Result as PipelineResult, VideoEncoder};
use moosicbox_video_pipeline_models::{
    BackendKind, Capabilities, EncoderSettings, Unsupported, VideoCodec,
};
use switchy_thread::sync::Arc;

use crate::{
    driver::{Display, Driver},
    encoder::VaapiEncoder,
    limits::{Limits, backend_name},
};

/// The render node of the first GPU.
pub const DEFAULT_DEVICE: &str = "/dev/dri/renderD128";

/// The codecs encoded.
const CODECS: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1];

/// Opens VA-API encoders of one codec for the pipeline's codec registry.
///
/// The driver is loaded and asked once, when the factory is made. Where it is missing, the
/// factory exists all the same and says why it is of no use.
#[derive(Debug, Clone)]
pub struct VaapiFactory {
    codec: VideoCodec,
    device: PathBuf,
    found: Result<(Arc<Driver>, Capabilities), Unsupported>,
}

impl VaapiFactory {
    /// The factories for H.264, HEVC and AV1 on the render node `device`, such as
    /// [`DEFAULT_DEVICE`].
    #[must_use]
    pub fn all(device: &Path) -> Vec<Self> {
        Self::with_driver(&Driver::load().map(Arc::new), device)
    }

    pub(crate) fn with_driver(
        driver: &Result<Arc<Driver>, Unsupported>,
        device: &Path,
    ) -> Vec<Self> {
        let display = driver
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|driver| Ok((driver, Display::open(Arc::clone(driver), device)?)));
        CODECS
            .into_iter()
            .map(|codec| {
                let found = match &display {
                    Ok((driver, display)) => match Limits::query(display, codec) {
                        Ok(limits) => Ok((Arc::clone(driver), limits.capabilities)),
                        Err(EncodeError::Unsupported(reason)) => Err(reason),
                        Err(error) => Err(Unsupported::Unavailable(error.to_string())),
                    },
                    Err(reason) => Err(reason.clone()),
                };
                Self {
                    codec,
                    device: device.to_path_buf(),
                    found,
                }
            })
            .collect()
    }

    /// Opens an encoder for `settings`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Unsupported`] if VA-API is unavailable, or `settings` are for another
    ///   codec than the factory's
    /// * Otherwise see [`VaapiEncoder::open`]
    pub fn open_native(&self, settings: &EncoderSettings) -> Result<VaapiEncoder, EncodeError> {
        let (driver, _) = self.found.as_ref().map_err(Clone::clone)?;
        if settings.codec != self.codec {
            return Err(Unsupported::Codec(settings.codec).into());
        }
        VaapiEncoder::open(Arc::clone(driver), &self.device, settings)
    }
}

impl EncoderFactory for VaapiFactory {
    fn name(&self) -> &'static str {
        backend_name(self.codec)
    }

    fn availability(&self) -> Result<(), Unsupported> {
        self.found.as_ref().map(|_| ()).map_err(Clone::clone)
    }

    fn capabilities(&self) -> Capabilities {
        self.found.as_ref().map_or_else(
            |_| Capabilities::new(backend_name(self.codec), BackendKind::Hardware),
            |(_, capabilities)| capabilities.clone(),
        )
    }

    fn open(&self, settings: &EncoderSettings) -> PipelineResult<Box<dyn VideoEncoder>> {
        let encoder = self.open_native(settings)?;
        Ok(Box::new(PipelineEncoder::new(encoder, settings.frame_rate)))
    }
}
