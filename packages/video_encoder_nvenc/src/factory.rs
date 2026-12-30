//! What the device can do, and the factories for the pipeline's codec registry.

use moosicbox_video_encoder::{EncodeError, PipelineEncoder};
use moosicbox_video_pipeline::{EncoderFactory, Result as PipelineResult, VideoEncoder};
use moosicbox_video_pipeline_models::{
    BackendKind, Capabilities, CodecProfile, EncoderSettings, FrameSpec, PixelFormat,
    RateControlMode, Unsupported, VideoCodec,
};
use switchy_thread::sync::Arc;

use crate::{
    driver::Driver,
    encoder::NvencEncoder,
    ffi::{
        CAPS_HEIGHT_MAX, CAPS_HEIGHT_MIN, CAPS_NUM_MAX_BFRAMES, CAPS_SUPPORT_10BIT_ENCODE,
        CAPS_SUPPORTED_RATECONTROL_MODES, CAPS_WIDTH_MAX, CAPS_WIDTH_MIN, PARAMS_RC_CBR,
        PARAMS_RC_VBR,
    },
    params::codec_guid,
    session::Session,
};

/// The codecs NVENC can have.
const CODECS: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1];

/// The name of the backend for `codec`.
const fn backend_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "nvenc-h264",
        VideoCodec::Hevc => "nvenc-hevc",
        VideoCodec::Av1 => "nvenc-av1",
        _ => "nvenc",
    }
}

/// What a device can do with a codec.
#[derive(Debug, Clone)]
pub struct Limits {
    pub capabilities: Capabilities,
    min_width: u32,
    min_height: u32,
}

impl Limits {
    /// Checks that `frame` is not smaller than the device encodes.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Unavailable`] if it is
    pub fn check_minimum(&self, frame: &FrameSpec) -> Result<(), Unsupported> {
        if frame.width.get() >= self.min_width && frame.height.get() >= self.min_height {
            return Ok(());
        }
        Err(Unsupported::Unavailable(format!(
            "{}x{} is smaller than its {}x{}",
            frame.width, frame.height, self.min_width, self.min_height
        )))
    }
}

/// Asks the driver what the session's device can do with `codec`.
///
/// # Errors
///
/// * [`EncodeError::Unsupported`] if it does not encode the codec
/// * [`EncodeError::Backend`] if the driver fails
pub fn codec_capabilities(session: &Session, codec: VideoCodec) -> Result<Limits, EncodeError> {
    let guid = codec_guid(codec).ok_or(Unsupported::Codec(codec))?;
    if !session.codecs()?.contains(&guid) {
        return Err(Unsupported::Unavailable(format!("the GPU does not encode {codec}")).into());
    }
    let get = |capability| session.capability(guid, capability);

    let mut formats = vec![PixelFormat::Nv12, PixelFormat::Yuv420p];
    let mut profiles = match codec {
        VideoCodec::H264 => vec![
            CodecProfile::H264ConstrainedBaseline,
            CodecProfile::H264Main,
            CodecProfile::H264High,
        ],
        VideoCodec::Hevc => vec![CodecProfile::HevcMain],
        _ => vec![CodecProfile::Av1Main],
    };
    // Version 12.0 of the API has no 10-bit H.264.
    if codec != VideoCodec::H264 && get(CAPS_SUPPORT_10BIT_ENCODE)? != 0 {
        formats.extend([PixelFormat::P010, PixelFormat::Yuv420p10]);
        if codec == VideoCodec::Hevc {
            profiles.push(CodecProfile::HevcMain10);
        }
    }
    let modes = get(CAPS_SUPPORTED_RATECONTROL_MODES)?;
    let mut rate_controls = Vec::new();
    if modes & PARAMS_RC_VBR != 0 {
        rate_controls.extend([RateControlMode::ConstantQuality, RateControlMode::Vbr]);
    }
    if modes & PARAMS_RC_CBR != 0 {
        rate_controls.push(RateControlMode::Cbr);
    }
    Ok(Limits {
        capabilities: Capabilities {
            codecs: [codec].into(),
            pixel_formats: formats.into_iter().collect(),
            profiles: profiles.into_iter().collect(),
            rate_controls: rate_controls.into_iter().collect(),
            max_width: get(CAPS_WIDTH_MAX)?,
            max_height: get(CAPS_HEIGHT_MAX)?,
            max_b_frames: u8::try_from(get(CAPS_NUM_MAX_BFRAMES)?).unwrap_or(u8::MAX),
            ..Capabilities::new(backend_name(codec), BackendKind::Hardware)
        },
        min_width: get(CAPS_WIDTH_MIN)?,
        min_height: get(CAPS_HEIGHT_MIN)?,
    })
}

/// Opens NVENC encoders of one codec for the pipeline's codec registry.
///
/// The driver is loaded and asked once, when the factory is made. Where it is missing, the
/// factory exists all the same and says why it is of no use.
#[derive(Debug, Clone)]
pub struct NvencFactory {
    codec: VideoCodec,
    device: i32,
    found: Result<(Arc<Driver>, Capabilities), Unsupported>,
}

impl NvencFactory {
    /// The factories for H.264, HEVC and AV1 on device number `device` (0 for the first).
    #[must_use]
    pub fn all(device: i32) -> Vec<Self> {
        Self::with_driver(&Driver::load().map(Arc::new), device)
    }

    pub(crate) fn with_driver(driver: &Result<Arc<Driver>, Unsupported>, device: i32) -> Vec<Self> {
        let session = driver
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|driver| Ok((driver, Session::open(Arc::clone(driver), device)?)));
        CODECS
            .into_iter()
            .map(|codec| {
                let found = match &session {
                    Ok((driver, session)) => match codec_capabilities(session, codec) {
                        Ok(limits) => Ok((Arc::clone(driver), limits.capabilities)),
                        Err(EncodeError::Unsupported(reason)) => Err(reason),
                        Err(error) => Err(Unsupported::Unavailable(error.to_string())),
                    },
                    Err(reason) => Err(reason.clone()),
                };
                Self {
                    codec,
                    device,
                    found,
                }
            })
            .collect()
    }

    /// Opens an encoder for `settings`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Unsupported`] if NVENC is unavailable, or `settings` are for another
    ///   codec than the factory's
    /// * Otherwise see [`NvencEncoder::open`]
    pub fn open_native(&self, settings: &EncoderSettings) -> Result<NvencEncoder, EncodeError> {
        let (driver, _) = self.found.as_ref().map_err(Clone::clone)?;
        if settings.codec != self.codec {
            return Err(Unsupported::Codec(settings.codec).into());
        }
        NvencEncoder::open(Arc::clone(driver), self.device, settings)
    }
}

impl EncoderFactory for NvencFactory {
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
