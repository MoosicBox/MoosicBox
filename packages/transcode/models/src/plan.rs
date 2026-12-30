//! What to make of one source: a ladder of video rungs and audio renditions.

use alloc::{collections::BTreeSet, string::String, vec::Vec};
use core::{
    fmt,
    num::{NonZeroU8, NonZeroU32},
};

use moosicbox_audio_pipeline_models::ChannelLayout;
use moosicbox_video_pipeline_models::{
    CodecProfile, EncoderSettings, EncoderSpeed, FrameSpec, InvalidSettings, KeyframePolicy,
    PixelFormat, RateControl, Rational, VideoCodec,
};

use crate::timeline::UnitGrid;

/// The name of one rung or audio rendition, unique in its plan.
///
/// ASCII letters, digits, `-`, and `_` only, so a host can use it in a path or URL as it is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "String", into = "String"))]
pub struct RenditionId(String);

impl RenditionId {
    /// The name `id`.
    ///
    /// # Errors
    ///
    /// * [`InvalidPlan::BadId`] if `id` is empty or has a character other than ASCII letters,
    ///   digits, `-`, and `_`
    pub fn new(id: impl Into<String>) -> Result<Self, InvalidPlan> {
        let id = id.into();
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
        if id.is_empty() || !id.bytes().all(plain) {
            return Err(InvalidPlan::BadId(id));
        }
        Ok(Self(id))
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RenditionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for RenditionId {
    type Error = InvalidPlan;

    fn try_from(id: String) -> Result<Self, InvalidPlan> {
        Self::new(id)
    }
}

impl From<RenditionId> for String {
    fn from(id: RenditionId) -> Self {
        id.0
    }
}

/// What to do about interlaced or telecined video, once for all rungs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum FieldProcessing {
    /// The frames are progressive: leave them as they are.
    #[default]
    Progressive,
    /// Make one progressive frame of each interlaced one.
    Deinterlace,
    /// Undo 3:2 pulldown: match fields and drop every fifth frame (29.97 → 23.976).
    InverseTelecine,
}

impl FieldProcessing {
    /// The frame rate after processing a source of `source` frames per second, or `None` when
    /// it cannot be expressed.
    #[must_use]
    pub fn output_rate(self, source: Rational) -> Option<Rational> {
        match self {
            Self::Progressive | Self::Deinterlace => Some(source),
            Self::InverseTelecine => source.checked_mul(Rational::new(4, 5)?),
        }
    }
}

/// One video stream of the ladder.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct VideoRung {
    /// Its name.
    pub id: RenditionId,
    /// The codec.
    pub codec: VideoCodec,
    /// The height to scale down to; a smaller source keeps its own.
    pub height: NonZeroU32,
    /// How bits are spent. A ladder's rungs need a peak ([`RateControl::peak_kbps`]), which
    /// the master playlist advertises.
    pub rate_control: RateControl,
    /// The profile, or the encoder's choice.
    pub profile: Option<CodecProfile>,
    /// The codec's level number, or the encoder's choice.
    pub level: Option<u8>,
    /// Whether to encode 10-bit samples.
    pub ten_bit: bool,
    /// The most consecutive B-frames.
    pub b_frames: u8,
    /// Speed against size.
    pub speed: EncoderSpeed,
}

impl VideoRung {
    /// A rung with 8-bit samples, no B-frames, and the encoder's own choice of the rest.
    #[must_use]
    pub const fn new(
        id: RenditionId,
        codec: VideoCodec,
        height: NonZeroU32,
        rate_control: RateControl,
    ) -> Self {
        Self {
            id,
            codec,
            height,
            rate_control,
            profile: None,
            level: None,
            ten_bit: false,
            b_frames: 0,
            speed: EncoderSpeed::Balanced,
        }
    }

    /// The frames the rung encodes for a source of `source` frames: square pixels, 4:2:0, both
    /// sides even, never larger than the source.
    #[must_use]
    pub fn output_frame(&self, source: &FrameSpec) -> FrameSpec {
        let even = |value: u32| (value & !1).max(2);
        let height = even(self.height.min(source.height).get());
        // source width * sample aspect * height / source height, to the nearest even number.
        let numerator = u128::from(source.width.get())
            * u128::from(source.sample_aspect.num())
            * u128::from(height);
        let denominator = u128::from(source.sample_aspect.den()) * u128::from(source.height.get());
        let pairs = (numerator + denominator) / (2 * denominator);
        let width = u32::try_from(pairs * 2).unwrap_or(u32::MAX - 1).max(2);
        let format = if self.ten_bit {
            PixelFormat::Yuv420p10
        } else {
            PixelFormat::Yuv420p
        };
        FrameSpec {
            format,
            width: NonZeroU32::new(width).unwrap_or(source.width),
            height: NonZeroU32::new(height).unwrap_or(source.height),
            sample_aspect: Rational::ONE,
            color: source.color.resolved_for_height(source.height.get()),
        }
    }

    /// The settings to open an encoder with, for frames `frame` at `frame_rate` in segments of
    /// `segment_seconds`. Packets are timed in frames.
    #[must_use]
    pub fn encoder_settings(
        &self,
        frame: FrameSpec,
        frame_rate: Rational,
        segment_seconds: Rational,
    ) -> EncoderSettings {
        EncoderSettings {
            codec: self.codec,
            frame,
            frame_rate,
            time_base: frame_rate.inverse(),
            profile: self.profile,
            level: self.level,
            rate_control: self.rate_control,
            buffer_kbits: None,
            keyframes: KeyframePolicy::for_segments(segment_seconds, frame_rate, self.b_frames),
            speed: self.speed,
        }
    }
}

/// The codecs audio renditions are made in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum AudioRenditionCodec {
    /// Opus, in 20 ms packets.
    Opus,
    /// AAC-LC, in packets of 1024 samples.
    Aac,
}

impl AudioRenditionCodec {
    /// The rate every rendition is encoded at.
    pub const SAMPLE_RATE: u32 = 48_000;

    /// Samples per channel in a packet.
    #[must_use]
    pub const fn packet_samples(self) -> u32 {
        match self {
            Self::Opus => 960,
            Self::Aac => 1_024,
        }
    }

    /// The grid of the codec's packets.
    #[must_use]
    pub const fn grid(self) -> UnitGrid {
        let unit = match self {
            Self::Opus => Rational::new(960, Self::SAMPLE_RATE),
            Self::Aac => Rational::new(1_024, Self::SAMPLE_RATE),
        };
        match unit {
            Some(unit) => UnitGrid::new(unit),
            None => UnitGrid::new(Rational::ONE),
        }
    }
}

/// One audio stream of the ladder: a source track in one codec and layout.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct AudioRendition {
    /// Its name.
    pub id: RenditionId,
    /// The source's track, by the number its container gives it.
    pub track: u64,
    /// The codec.
    pub codec: AudioRenditionCodec,
    /// The channels to mix to.
    pub layout: ChannelLayout,
    /// The bitrate in kbit/s.
    pub kbps: NonZeroU32,
}

/// A subtitle track drawn into the video, for players that cannot draw its bitmaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct BurnIn {
    /// The source's track, by the number its container gives it.
    pub track: u64,
    /// Whether to draw only what is marked to be shown even when subtitles are off (foreign
    /// dialogue, signs).
    pub forced_only: bool,
}

/// What to make of one source.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct LadderPlan {
    /// The length of a segment in whole seconds: every rendition is cut at its multiples.
    pub segment_seconds: NonZeroU8,
    /// What to do about interlacing, once for all rungs.
    pub fields: FieldProcessing,
    /// The subtitles to draw into every rung: all show the same, so that players can switch.
    pub subtitles: Option<BurnIn>,
    /// The video rungs.
    pub rungs: Vec<VideoRung>,
    /// The audio renditions.
    pub audio: Vec<AudioRendition>,
}

impl LadderPlan {
    /// A plan without renditions, for a progressive source.
    #[must_use]
    pub const fn new(segment_seconds: NonZeroU8) -> Self {
        Self {
            segment_seconds,
            fields: FieldProcessing::Progressive,
            subtitles: None,
            rungs: Vec::new(),
            audio: Vec::new(),
        }
    }

    /// The length of a segment.
    #[must_use]
    pub fn segment_length(&self) -> Rational {
        Rational::from_nonzero(self.segment_seconds.into(), NonZeroU32::MIN)
    }

    /// Checks the plan against itself (independent of the source and of any encoder).
    ///
    /// # Errors
    ///
    /// * [`InvalidPlan::Empty`] if it has no rendition
    /// * [`InvalidPlan::DuplicateId`] if two renditions share a name
    /// * [`InvalidPlan::Rung`] if a rung's settings contradict themselves
    /// * [`InvalidPlan::NoPeak`] if a rung's bitrate is unbounded
    /// * [`InvalidPlan::NoChannels`] if an audio rendition has none
    pub fn validate(&self) -> Result<(), InvalidPlan> {
        if self.rungs.is_empty() && self.audio.is_empty() {
            return Err(InvalidPlan::Empty);
        }
        let mut ids = BTreeSet::new();
        let audio = self.audio.iter().map(|rendition| &rendition.id);
        for id in self.rungs.iter().map(|rung| &rung.id).chain(audio) {
            if !ids.insert(id) {
                return Err(InvalidPlan::DuplicateId(id.clone()));
            }
        }
        for rung in &self.rungs {
            rung.validate()?;
        }
        for rendition in &self.audio {
            if rendition.layout.count() == 0 {
                return Err(InvalidPlan::NoChannels(rendition.id.clone()));
            }
        }
        Ok(())
    }
}

impl VideoRung {
    /// Checks the rung against itself.
    ///
    /// # Errors
    ///
    /// * [`InvalidPlan::Rung`] if its settings contradict themselves
    /// * [`InvalidPlan::NoPeak`] if its bitrate is unbounded
    pub fn validate(&self) -> Result<(), InvalidPlan> {
        // The checks do not depend on the frames' size or rate, only on their depth.
        let source = FrameSpec {
            format: PixelFormat::Yuv420p,
            width: self.height,
            height: self.height,
            sample_aspect: Rational::ONE,
            color: moosicbox_video_pipeline_models::ColorInfo::BT709,
        };
        self.encoder_settings(self.output_frame(&source), Rational::ONE, Rational::ONE)
            .validate()
            .map_err(|reason| InvalidPlan::Rung {
                id: self.id.clone(),
                reason,
            })?;
        if self.rate_control.peak_kbps().is_none() {
            return Err(InvalidPlan::NoPeak(self.id.clone()));
        }
        Ok(())
    }
}

/// Why a plan cannot be carried out.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(
        rename_all = "SCREAMING_SNAKE_CASE",
        rename_all_fields = "SCREAMING_SNAKE_CASE"
    )
)]
pub enum InvalidPlan {
    /// The plan has no rendition.
    Empty,
    /// A rendition's name is empty or has characters that do not belong in a path.
    BadId(String),
    /// Two renditions have this name.
    DuplicateId(RenditionId),
    /// A rung's settings contradict themselves.
    Rung {
        /// The rung.
        id: RenditionId,
        /// The contradiction.
        reason: InvalidSettings,
    },
    /// A rung's bitrate has no bound to advertise.
    NoPeak(RenditionId),
    /// An audio rendition has no channels.
    NoChannels(RenditionId),
}

impl fmt::Display for InvalidPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the plan has no renditions"),
            Self::BadId(id) => write!(
                f,
                "{id:?} is not a rendition name (letters, digits, '-', and '_')"
            ),
            Self::DuplicateId(id) => write!(f, "two renditions are named {id}"),
            Self::Rung { id, reason } => write!(f, "rung {id}: {reason}"),
            Self::NoPeak(id) => write!(f, "rung {id} has no peak bitrate to advertise"),
            Self::NoChannels(id) => write!(f, "audio rendition {id} has no channels"),
        }
    }
}

impl core::error::Error for InvalidPlan {}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{string::ToString as _, vec};
    use pretty_assertions::assert_eq;

    fn non_zero(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).unwrap()
    }

    fn id(id: &str) -> RenditionId {
        RenditionId::new(id).unwrap()
    }

    fn rung(name: &str, height: u32) -> VideoRung {
        VideoRung::new(
            id(name),
            VideoCodec::H264,
            non_zero(height),
            RateControl::Vbr {
                target_kbps: non_zero(1_500),
                max_kbps: non_zero(2_000),
            },
        )
    }

    fn plan() -> LadderPlan {
        LadderPlan {
            rungs: vec![rung("v480", 480), rung("v360", 360)],
            audio: vec![AudioRendition {
                id: id("a1-opus"),
                track: 2,
                codec: AudioRenditionCodec::Opus,
                layout: ChannelLayout::Stereo,
                kbps: non_zero(96),
            }],
            ..LadderPlan::new(NonZeroU8::new(6).unwrap())
        }
    }

    #[test]
    fn names_are_safe_in_paths() {
        assert_eq!(id("v1080-hevc_10").as_str(), "v1080-hevc_10");
        for bad in ["", "..", "a/b", "a b", "é"] {
            assert_eq!(
                RenditionId::new(bad),
                Err(InvalidPlan::BadId(bad.to_string()))
            );
        }
    }

    #[test]
    fn contradicting_plans_are_refused() {
        assert_eq!(plan().validate(), Ok(()));
        assert_eq!(
            LadderPlan::new(NonZeroU8::MIN).validate(),
            Err(InvalidPlan::Empty)
        );

        let mut duplicate = plan();
        duplicate.audio[0].id = id("v480");
        assert_eq!(
            duplicate.validate(),
            Err(InvalidPlan::DuplicateId(id("v480")))
        );

        let mut source_codec = plan();
        source_codec.rungs[1].codec = VideoCodec::Mpeg2;
        assert_eq!(
            source_codec.validate(),
            Err(InvalidPlan::Rung {
                id: id("v360"),
                reason: InvalidSettings::NotADeliveryCodec(VideoCodec::Mpeg2)
            })
        );

        let mut deep = plan();
        deep.rungs[0].profile = Some(CodecProfile::H264High);
        deep.rungs[0].ten_bit = true;
        assert!(matches!(
            deep.validate(),
            Err(InvalidPlan::Rung {
                reason: InvalidSettings::TooDeepForProfile { .. },
                ..
            })
        ));

        let mut unbounded = plan();
        unbounded.rungs[0].rate_control = RateControl::ConstantQuality {
            level: 23,
            max_kbps: None,
        };
        assert_eq!(unbounded.validate(), Err(InvalidPlan::NoPeak(id("v480"))));

        let mut silent = plan();
        silent.audio[0].layout = ChannelLayout::Discrete(0);
        assert_eq!(
            silent.validate(),
            Err(InvalidPlan::NoChannels(id("a1-opus")))
        );
    }

    #[test]
    fn rungs_keep_the_picture_shape_and_never_upscale() {
        let size = |rung: &VideoRung, source: &FrameSpec| {
            let frame = rung.output_frame(source);
            assert_eq!(frame.sample_aspect, Rational::ONE);
            (frame.width.get(), frame.height.get())
        };
        let full_hd = FrameSpec::new(PixelFormat::Yuv420p, 1_920, 1_080).unwrap();
        assert_eq!(size(&rung("a", 720), &full_hd), (1_280, 720));
        assert_eq!(size(&rung("a", 480), &full_hd), (854, 480));
        assert_eq!(size(&rung("a", 2_160), &full_hd), (1_920, 1_080));
        let wide_dvd = FrameSpec::new(PixelFormat::Yuv420p, 720, 480)
            .unwrap()
            .with_sample_aspect(Rational::new(32, 27).unwrap());
        assert_eq!(size(&rung("a", 720), &wide_dvd), (854, 480));
        let odd = FrameSpec::new(PixelFormat::Yuv420p, 1, 1).unwrap();
        assert_eq!(size(&rung("a", 1), &odd), (2, 2));
    }

    #[test]
    fn rung_settings_follow_the_segments() {
        let film = Rational::new(24_000, 1_001).unwrap();
        let source = FrameSpec::new(PixelFormat::Yuv420p, 1_920, 1_080).unwrap();
        let mut rung = rung("a", 720);
        rung.ten_bit = true;
        let frame = rung.output_frame(&source);
        assert_eq!(frame.format, PixelFormat::Yuv420p10);
        let settings = rung.encoder_settings(frame, film, plan().segment_length());
        assert_eq!(settings.time_base, film.inverse());
        assert_eq!(settings.keyframes.max_interval.get(), 144);
        assert!(settings.keyframes.closed_gop && !settings.keyframes.scene_cut);
    }

    #[test]
    fn inverse_telecine_restores_the_film_rate() {
        let ntsc = Rational::new(30_000, 1_001).unwrap();
        assert_eq!(
            FieldProcessing::InverseTelecine.output_rate(ntsc),
            Rational::new(24_000, 1_001)
        );
        assert_eq!(FieldProcessing::Deinterlace.output_rate(ntsc), Some(ntsc));
    }

    #[test]
    fn audio_packets_have_their_codec_length() {
        for codec in [AudioRenditionCodec::Opus, AudioRenditionCodec::Aac] {
            assert_eq!(
                Rational::new(codec.packet_samples(), AudioRenditionCodec::SAMPLE_RATE),
                Some(codec.grid().unit_seconds())
            );
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn plans_round_trip_and_bad_names_do_not_load() {
        let json = serde_json::to_string(&plan()).unwrap();
        assert_eq!(serde_json::from_str::<LadderPlan>(&json).unwrap(), plan());
        let bad = json.replace("v480", "../v480");
        assert!(serde_json::from_str::<LadderPlan>(&bad).is_err());
    }
}
