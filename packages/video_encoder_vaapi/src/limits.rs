//! What a driver can encode.

use core::ffi::c_int;

use moosicbox_video_encoder::EncodeError;
use moosicbox_video_pipeline_models::{
    BackendKind, Capabilities, CodecProfile, EncoderSettings, FrameSpec, PixelFormat,
    RateControlMode, Unsupported, VideoCodec,
};

use crate::{
    driver::Display,
    ffi::{
        CONFIG_ENC_AV1_EXT1, CONFIG_ENC_AV1_EXT2, CONFIG_ENC_HEVC_BLOCK_SIZES,
        CONFIG_ENC_HEVC_FEATURES, CONFIG_ENC_PACKED_HEADERS, CONFIG_ENC_QUALITY_RANGE,
        CONFIG_MAX_PICTURE_HEIGHT, CONFIG_MAX_PICTURE_WIDTH, CONFIG_PREDICTION_DIRECTION,
        CONFIG_RATE_CONTROL, CONFIG_RT_FORMAT, ENTRYPOINT_ENC_SLICE, ENTRYPOINT_ENC_SLICE_LP,
        INVALID_ID, PREDICTION_DIRECTION_BI_NOT_EMPTY, PROFILE_AV1_PROFILE0,
        PROFILE_H264_CONSTRAINED_BASELINE, PROFILE_H264_HIGH, PROFILE_H264_MAIN, PROFILE_HEVC_MAIN,
        PROFILE_HEVC_MAIN10, RC_CBR, RC_CQP, RC_QVBR, RC_VBR, RT_FORMAT_YUV420,
        RT_FORMAT_YUV420_10, SURFACE_ALIGNMENT_SIZE, SURFACE_MAX_HEIGHT, SURFACE_MAX_WIDTH,
        SURFACE_MIN_HEIGHT, SURFACE_MIN_WIDTH,
    },
};

/// The largest side assumed where the driver names none.
const DEFAULT_SIDE: u32 = 4_096;

/// The largest AV1 frame that fits one tile, which is all that is made.
const AV1_TILE: (u32, u32) = (4_096, 2_304);

/// The name of the backend for `codec`.
pub const fn backend_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "vaapi-h264",
        VideoCodec::Hevc => "vaapi-hevc",
        VideoCodec::Av1 => "vaapi-av1",
        _ => "vaapi",
    }
}

/// The profiles of `codec`, best first, with their `VAProfile`s.
const fn profiles(codec: VideoCodec) -> &'static [(CodecProfile, c_int)] {
    match codec {
        VideoCodec::H264 => &[
            (CodecProfile::H264High, PROFILE_H264_HIGH),
            (CodecProfile::H264Main, PROFILE_H264_MAIN),
            (
                CodecProfile::H264ConstrainedBaseline,
                PROFILE_H264_CONSTRAINED_BASELINE,
            ),
        ],
        VideoCodec::Hevc => &[
            (CodecProfile::HevcMain, PROFILE_HEVC_MAIN),
            (CodecProfile::HevcMain10, PROFILE_HEVC_MAIN10),
        ],
        VideoCodec::Av1 => &[(CodecProfile::Av1Main, PROFILE_AV1_PROFILE0)],
        _ => &[],
    }
}

/// One profile the driver encodes, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offer {
    pub profile: CodecProfile,
    pub va_profile: c_int,
    pub entrypoint: c_int,
    /// `VA_RT_FORMAT` bits.
    pub formats: u32,
    /// `VA_RC` bits.
    pub rate_controls: u32,
    /// `VA_ENC_PACKED_HEADER` bits: the headers the driver takes from us.
    pub packed_headers: u32,
    /// The number of quality levels, if they can be chosen.
    pub quality_range: Option<u32>,
    /// Whether predicted HEVC slices need both reference lists.
    pub two_lists: bool,
    pub max_size: (Option<u32>, Option<u32>),
    pub hevc_features: Option<u32>,
    pub hevc_block_sizes: Option<u32>,
    pub av1_ext1: Option<u32>,
    pub av1_ext2: Option<u32>,
}

impl Offer {
    /// The surface format for `bit_depth`.
    const fn format(bit_depth: u8) -> u32 {
        if bit_depth > 8 {
            RT_FORMAT_YUV420_10
        } else {
            RT_FORMAT_YUV420
        }
    }

    /// Whether frames of `bit_depth` can be coded, and in this profile at that depth: HEVC
    /// Main 10 is used for 10 bits only.
    const fn takes(&self, bit_depth: u8) -> bool {
        let depth_of_profile = match self.profile {
            CodecProfile::HevcMain10 => bit_depth == 10,
            CodecProfile::Av1Main => true,
            _ => bit_depth == 8,
        };
        depth_of_profile && self.formats & Self::format(bit_depth) != 0
    }
}

/// What a driver can do with one codec.
#[derive(Debug, Clone)]
pub struct Limits {
    pub capabilities: Capabilities,
    offers: Vec<Offer>,
    min_size: (u32, u32),
    /// What the sides of surfaces must be multiples of.
    pub alignment: (u32, u32),
}

impl Limits {
    /// Asks the driver what it can do with `codec`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Unsupported`] if it does not encode the codec
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn query(display: &Display, codec: VideoCodec) -> Result<Self, EncodeError> {
        let available = display.profiles()?;
        let mut offers = Vec::new();
        for (profile, va_profile) in profiles(codec) {
            if available.contains(va_profile)
                && let Some(offer) = offer(display, *profile, *va_profile)?
                && (offer.takes(8) || offer.takes(10))
            {
                offers.push(offer);
            }
        }
        let Some(first) = offers.first() else {
            return Err(Unsupported::Unavailable(format!(
                "the GPU's driver ({}) does not encode {codec}",
                display.vendor()
            ))
            .into());
        };
        let surfaces = Surfaces::query(display, first)?;
        let mut formats = Vec::new();
        if offers.iter().any(|offer| offer.takes(8)) {
            formats.extend([PixelFormat::Nv12, PixelFormat::Yuv420p]);
        }
        if offers.iter().any(|offer| offer.takes(10)) {
            formats.extend([PixelFormat::P010, PixelFormat::Yuv420p10]);
        }
        let (mut max_width, mut max_height) = (
            first.max_size.0.unwrap_or(surfaces.max_size.0),
            first.max_size.1.unwrap_or(surfaces.max_size.1),
        );
        if codec == VideoCodec::Av1 {
            max_width = max_width.min(AV1_TILE.0);
            max_height = max_height.min(AV1_TILE.1);
        }
        Ok(Self {
            capabilities: Capabilities {
                codecs: [codec].into(),
                pixel_formats: formats.into_iter().collect(),
                profiles: offers.iter().map(|offer| offer.profile).collect(),
                rate_controls: rate_modes(first.rate_controls).into_iter().collect(),
                max_width,
                max_height,
                max_b_frames: 0,
                ..Capabilities::new(backend_name(codec), BackendKind::Hardware)
            },
            offers,
            min_size: surfaces.min_size,
            alignment: surfaces.alignment,
        })
    }

    /// The profile to encode `settings` with: the one asked for or the best.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Profile`] if the profile asked for does not go with the frames
    /// * [`Unsupported::PixelFormat`] if no profile takes the frames
    /// * [`Unsupported::Unavailable`] if the frames are smaller than the driver encodes, or
    ///   of a size it cannot code exactly
    pub fn choose(&self, settings: &EncoderSettings) -> Result<Offer, Unsupported> {
        self.check_size(settings.codec, &settings.frame)?;
        let format = settings.frame.format;
        let fitting = |offer: &&Offer| {
            settings
                .profile
                .is_none_or(|profile| profile == offer.profile)
                && offer.takes(format.bit_depth())
        };
        self.offers.iter().find(fitting).copied().ok_or_else(|| {
            settings
                .profile
                .map_or(Unsupported::PixelFormat(format), Unsupported::Profile)
        })
    }

    fn check_size(&self, codec: VideoCodec, frame: &FrameSpec) -> Result<(), Unsupported> {
        let (width, height) = (frame.width.get(), frame.height.get());
        let (min_width, min_height) = self.min_size;
        if width < min_width || height < min_height {
            return Err(Unsupported::Unavailable(format!(
                "{width}x{height} is smaller than its {min_width}x{min_height}"
            )));
        }
        // H.264 and HEVC crop what is coded beyond the picture. AV1 has nothing that decoders
        // would follow.
        let (across, down) = self.alignment;
        if codec == VideoCodec::Av1
            && (!width.is_multiple_of(across) || !height.is_multiple_of(down))
        {
            return Err(Unsupported::Unavailable(format!(
                "this GPU codes AV1 in multiples of {across}x{down} only, not {width}x{height}"
            )));
        }
        Ok(())
    }
}

/// The pipeline's rate controls that the driver's modes serve.
fn rate_modes(modes: u32) -> Vec<RateControlMode> {
    let mut served = Vec::new();
    // Without a cap the quantiser is constant; with one, the driver has to control the rate.
    if modes & RC_CQP != 0 && modes & (RC_QVBR | RC_VBR) != 0 {
        served.push(RateControlMode::ConstantQuality);
    }
    if modes & RC_VBR != 0 {
        served.push(RateControlMode::Vbr);
    }
    if modes & RC_CBR != 0 {
        served.push(RateControlMode::Cbr);
    }
    served
}

/// How the driver encodes `profile`; `None` if it only decodes it.
fn offer(
    display: &Display,
    profile: CodecProfile,
    va_profile: c_int,
) -> Result<Option<Offer>, EncodeError> {
    let entrypoints = display.entrypoints(va_profile)?;
    let Some(entrypoint) = [ENTRYPOINT_ENC_SLICE, ENTRYPOINT_ENC_SLICE_LP]
        .into_iter()
        .find(|entrypoint| entrypoints.contains(entrypoint))
    else {
        return Ok(None);
    };
    let [
        formats,
        rate_controls,
        packed_headers,
        quality_range,
        directions,
        max_width,
        max_height,
        hevc_features,
        hevc_block_sizes,
        av1_ext1,
        av1_ext2,
    ] = display.attributes(
        va_profile,
        entrypoint,
        [
            CONFIG_RT_FORMAT,
            CONFIG_RATE_CONTROL,
            CONFIG_ENC_PACKED_HEADERS,
            CONFIG_ENC_QUALITY_RANGE,
            CONFIG_PREDICTION_DIRECTION,
            CONFIG_MAX_PICTURE_WIDTH,
            CONFIG_MAX_PICTURE_HEIGHT,
            CONFIG_ENC_HEVC_FEATURES,
            CONFIG_ENC_HEVC_BLOCK_SIZES,
            CONFIG_ENC_AV1_EXT1,
            CONFIG_ENC_AV1_EXT2,
        ],
    )?;
    Ok(Some(Offer {
        profile,
        va_profile,
        entrypoint,
        formats: formats.unwrap_or(0),
        rate_controls: rate_controls.unwrap_or(0),
        packed_headers: packed_headers.unwrap_or(0),
        quality_range: quality_range.filter(|range| *range > 1),
        two_lists: directions.unwrap_or(0) & PREDICTION_DIRECTION_BI_NOT_EMPTY != 0,
        max_size: (max_width, max_height),
        hevc_features,
        hevc_block_sizes,
        av1_ext1,
        av1_ext2,
    }))
}

/// What the driver says of the surfaces it encodes from.
struct Surfaces {
    min_size: (u32, u32),
    max_size: (u32, u32),
    alignment: (u32, u32),
}

impl Surfaces {
    fn query(display: &Display, offer: &Offer) -> Result<Self, EncodeError> {
        let mut config = INVALID_ID;
        // SAFETY: without attributes the driver takes its defaults; it writes one id.
        let status = unsafe {
            (display.va().create_config)(
                display.raw(),
                offer.va_profile,
                offer.entrypoint,
                core::ptr::null_mut(),
                0,
                &raw mut config,
            )
        };
        display.check(status, "creating a configuration")?;
        let attributes = display.surface_attributes(config);
        // SAFETY: made above, and not used any more.
        display.freed(
            unsafe { (display.va().destroy_config)(display.raw(), config) },
            "configuration",
        );
        let attributes = attributes?;
        let get = |kind| {
            (attributes.iter())
                .find(|attribute| attribute.kind == kind)
                .and_then(|attribute| u32::try_from(attribute.integer).ok())
                .filter(|value| *value > 0)
        };
        // The logarithms of both sides, 4 bits each.
        let alignment = get(SURFACE_ALIGNMENT_SIZE).unwrap_or(0);
        Ok(Self {
            min_size: (
                get(SURFACE_MIN_WIDTH).unwrap_or(1),
                get(SURFACE_MIN_HEIGHT).unwrap_or(1),
            ),
            max_size: (
                get(SURFACE_MAX_WIDTH).unwrap_or(DEFAULT_SIDE),
                get(SURFACE_MAX_HEIGHT).unwrap_or(DEFAULT_SIDE),
            ),
            alignment: (1 << (alignment & 0xF), 1 << (alignment >> 4 & 0xF)),
        })
    }
}

#[cfg(test)]
pub mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{
        fake::{self, Device, settings},
        ffi::PACKED_HEADER_SEQUENCE,
    };

    /// A driver from before block sizes and tools could be stated, coding `profile`.
    pub fn offer(profile: CodecProfile) -> Offer {
        Offer {
            profile,
            va_profile: 0,
            entrypoint: ENTRYPOINT_ENC_SLICE,
            formats: RT_FORMAT_YUV420 | RT_FORMAT_YUV420_10,
            rate_controls: RC_CQP | RC_VBR | RC_CBR,
            packed_headers: PACKED_HEADER_SEQUENCE,
            quality_range: None,
            two_lists: false,
            max_size: (None, None),
            hevc_features: None,
            hevc_block_sizes: None,
            av1_ext1: None,
            av1_ext2: None,
        }
    }

    fn limits(device: Device, codec: VideoCodec) -> Result<Limits, EncodeError> {
        Limits::query(&fake::display(device), codec)
    }

    #[test]
    fn capabilities_are_the_drivers() {
        let h264 = limits(Device::Full, VideoCodec::H264).unwrap().capabilities;
        assert_eq!(h264.backend, "vaapi-h264");
        assert_eq!(h264.profiles.len(), 3);
        assert_eq!(h264.rate_controls.len(), 3);
        assert!(!h264.pixel_formats.contains(&PixelFormat::P010));
        assert_eq!((h264.max_width, h264.max_height), (4_096, 4_096));

        let hevc = limits(Device::Full, VideoCodec::Hevc).unwrap().capabilities;
        assert!(hevc.pixel_formats.contains(&PixelFormat::P010));
        assert_eq!(hevc.profiles.len(), 2);

        // Larger AV1 frames would need more than one tile.
        let av1 = limits(Device::Full, VideoCodec::Av1).unwrap().capabilities;
        assert_eq!((av1.max_width, av1.max_height), AV1_TILE);
        assert_eq!(fake::leaked(), 0);
    }

    #[test]
    fn decoders_are_no_encoders() {
        // The older device only decodes HEVC, and does not know AV1.
        for codec in [VideoCodec::Hevc, VideoCodec::Av1] {
            let error = limits(Device::Old, codec).unwrap_err();
            assert!(matches!(error, EncodeError::Unsupported(_)), "{error}");
        }
        assert!(limits(Device::Old, VideoCodec::H264).is_ok());
    }

    #[test]
    fn the_profile_fits_the_frames() {
        let limits = limits(Device::Full, VideoCodec::Hevc).unwrap();
        let mut settings = settings(VideoCodec::Hevc);
        assert_eq!(
            limits.choose(&settings).unwrap().profile,
            CodecProfile::HevcMain
        );
        settings.profile = Some(CodecProfile::HevcMain10);
        assert_eq!(
            limits.choose(&settings),
            Err(Unsupported::Profile(CodecProfile::HevcMain10))
        );
        settings.frame = settings.frame.with_format(PixelFormat::P010);
        assert_eq!(
            limits.choose(&settings).unwrap().profile,
            CodecProfile::HevcMain10
        );
    }

    #[test]
    fn sizes_that_cannot_be_coded_exactly_are_refused() {
        let frame = |width, height| FrameSpec::new(PixelFormat::Nv12, width, height).unwrap();
        let limits = limits(Device::Coarse, VideoCodec::Av1).unwrap();
        assert_eq!(limits.alignment, (64, 16));
        for (codec, width, height, fine) in [
            (VideoCodec::Av1, 1_920, 1_088, true),
            (VideoCodec::Av1, 1_920, 1_080, false),
            (VideoCodec::Av1, 1_280, 720, true),
            (VideoCodec::Hevc, 1_920, 1_080, true),
            (VideoCodec::Hevc, 16, 16, false),
        ] {
            let result = limits.check_size(codec, &frame(width, height));
            assert_eq!(result.is_ok(), fine, "{codec} {width}x{height}");
        }
    }
}
