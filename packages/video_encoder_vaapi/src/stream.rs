//! What the codecs' headers have in common.

use moosicbox_video_codec_config::bits::{BitWriter, escape};
use moosicbox_video_encoder::EncodeError;
use moosicbox_video_pipeline_models::{EncoderSettings, Rational, Unsupported, VideoCodec};

use crate::{
    av1::Av1Stream,
    ffi::{
        FrameRate, Id, MISC_FRAME_RATE, MISC_HRD, MISC_QUALITY_LEVEL, MISC_RATE_CONTROL,
        QualityLevel, Zeroed as _,
    },
    h264::H264Stream,
    hevc::{self, HevcStream},
    limits::Offer,
    rate::{Rate, frame_rate, quality_level},
    session::{Header, Parameters, Shape},
};

/// The bits of the picture order count, `frame_num` and order hint in headers.
pub const ORDER_BITS: u32 = 8;

/// A picture to be coded.
#[derive(Debug, Clone, Copy)]
pub struct Picture {
    /// Pictures since the last keyframe, 0 for the keyframe itself.
    pub number: u32,
    /// Keyframes before this picture.
    pub keys: u32,
    /// Where the driver puts it once decoded.
    pub surface: Id,
    /// The surface of the picture before, which it is predicted from unless it is a keyframe.
    pub reference: Id,
    /// Where the driver puts it once coded.
    pub coded: Id,
}

impl Picture {
    /// Whether it is a keyframe.
    pub const fn key(&self) -> bool {
        self.number == 0
    }

    /// `number` in the bits that headers have for it.
    pub const fn order(&self) -> u32 {
        self.number % (1 << ORDER_BITS)
    }
}

/// A stream of one codec: its parameter structures and headers.
enum Stream {
    H264(H264Stream),
    Hevc(HevcStream),
    Av1(Av1Stream),
}

/// What describes a stream whatever its codec.
pub struct Description {
    stream: Stream,
    rate: Rate,
    frame_rate: FrameRate,
    quality: Option<QualityLevel>,
}

impl Description {
    /// The stream for `settings`, coded as `offer` says on surfaces that must be multiples of
    /// `alignment`, and its shape.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Unsupported`] if there is no such codec here
    /// * [`EncodeError::NoLevel`] if no level allows the stream
    pub fn new(
        settings: &EncoderSettings,
        offer: &Offer,
        alignment: (u32, u32),
        mesa: bool,
    ) -> Result<(Self, Shape), EncodeError> {
        let rate = Rate::new(settings, offer.rate_controls);
        let unit = match settings.codec {
            VideoCodec::H264 => 16,
            VideoCodec::Hevc => hevc::min_coding_block(offer),
            _ => 8,
        };
        let (width, height) = (settings.frame.width.get(), settings.frame.height.get());
        let shape = Shape {
            width,
            height,
            surface_width: width.next_multiple_of(unit.max(alignment.0)),
            surface_height: height.next_multiple_of(unit.max(alignment.1)),
            ten_bit: settings.frame.format.bit_depth() > 8,
        };
        let stream = match settings.codec {
            VideoCodec::H264 => {
                Stream::H264(H264Stream::new(settings, offer.profile, &rate, &shape)?)
            }
            VideoCodec::Hevc => Stream::Hevc(HevcStream::new(settings, offer, &rate, &shape)?),
            VideoCodec::Av1 => Stream::Av1(Av1Stream::new(settings, offer, &rate)?),
            codec => return Err(Unsupported::Codec(codec).into()),
        };
        let quality = offer.quality_range.map(|range| {
            let mut level = QualityLevel::zeroed();
            level.quality_level = quality_level(settings.speed, range, mesa);
            level
        });
        let description = Self {
            stream,
            rate,
            frame_rate: frame_rate(settings),
            quality,
        };
        Ok((description, shape))
    }

    /// The `VA_RC` mode of the stream.
    pub const fn rate_control(&self) -> u32 {
        self.rate.mode
    }

    /// Gives the driver all it has to know to code `picture`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn describe(
        &self,
        picture: &Picture,
        parameters: &mut Parameters<'_>,
    ) -> Result<(), EncodeError> {
        if picture.key() {
            match &self.stream {
                Stream::H264(stream) => parameters.add(&stream.sequence())?,
                Stream::Hevc(stream) => parameters.add(&stream.sequence())?,
                Stream::Av1(stream) => parameters.add(&stream.sequence())?,
            }
            if let Some(quality) = self.quality {
                parameters.add_misc(MISC_QUALITY_LEVEL, quality)?;
            }
            if let Some((control, hrd)) = self.rate.control {
                parameters.add_misc(MISC_RATE_CONTROL, control)?;
                parameters.add_misc(MISC_HRD, hrd)?;
            }
            parameters.add_misc(MISC_FRAME_RATE, self.frame_rate)?;
        }
        match &self.stream {
            Stream::H264(stream) => stream.describe(picture, parameters),
            Stream::Hevc(stream) => stream.describe(picture, parameters),
            Stream::Av1(stream) => stream.describe(picture, parameters),
        }
    }
}

/// A NAL unit with its start code: `header` as it is and `payload` with emulation prevention.
/// A payload that does not fill its last byte leaves the rest of it to the slice data.
pub fn nal(header: &[u8], payload: BitWriter) -> Header {
    let unused = payload.bit_len().next_multiple_of(8) - payload.bit_len();
    let mut data = vec![0, 0, 0, 1];
    data.extend_from_slice(header);
    data.extend(escape(&payload.into_bytes()));
    Header {
        bits: data.len() * 8 - unused,
        data,
    }
}

/// `num_units_in_tick` and `time_scale` for a clock that ticks once a frame.
pub const fn frame_clock(rate: Rational) -> (u32, u32) {
    let rate = rate.reduced();
    (rate.den(), rate.num())
}

/// The sample aspect ratio for the drivers that write their own headers: `Extended_SAR` with
/// its two sides, or `None` if they do not fit.
pub fn extended_aspect(aspect: Rational) -> Option<(u8, u32, u32)> {
    let aspect = aspect.reduced();
    (aspect.num() <= 0xFFFF && aspect.den() <= 0xFFFF).then_some((255, aspect.num(), aspect.den()))
}
