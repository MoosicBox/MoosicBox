//! The encoder: frames in, packets out, one for one.

use std::{collections::VecDeque, fmt, path::Path};

use moosicbox_video_codec_config::{av1, avc, hevc};
use moosicbox_video_encoder::{
    EncodeError, EncodedPacket, Encoder, InputFrame, KeySchedule, Timeline, check,
};
use moosicbox_video_pipeline_models::{CodecConfig, EncoderSettings, Unsupported, VideoCodec};
use switchy_thread::sync::Arc;

use crate::{
    driver::{Display, Driver},
    ffi::{PACKED_HEADER_PICTURE, PACKED_HEADER_SEQUENCE, PACKED_HEADER_SLICE},
    limits::Limits,
    session::Session,
    stream::{Description, Picture},
};

/// The headers written here.
const HEADERS: u32 = PACKED_HEADER_SEQUENCE | PACKED_HEADER_PICTURE | PACKED_HEADER_SLICE;

/// A sample of the grey picture that encoders are tried with.
const GREY: u8 = 0x80;

/// An encoder on a GPU with a VA-API driver.
pub struct VaapiEncoder {
    settings: EncoderSettings,
    config: CodecConfig,
    session: Session,
    description: Description,
    schedule: KeySchedule,
    timeline: Timeline,
    /// Frames since the last keyframe, itself included; 0 before the first frame.
    since: u32,
    keys: u32,
    /// Frames coded, which choose the surface for the next.
    coded: usize,
    packets: VecDeque<EncodedPacket>,
    flushed: bool,
}

impl fmt::Debug for VaapiEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaapiEncoder")
            .field("settings", &self.settings)
            .field("coded", &self.coded)
            .field("packets", &self.packets.len())
            .field("flushed", &self.flushed)
            .finish_non_exhaustive()
    }
}

impl VaapiEncoder {
    /// Opens an encoder for `settings` on the render node `device`.
    ///
    /// It codes one grey picture to see that the driver can do what it claims, and what the
    /// headers look like that end up in the stream.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Settings`] if the settings contradict themselves
    /// * [`EncodeError::Unsupported`] if the device is missing or cannot do what they ask for
    /// * [`EncodeError::NoLevel`] if no level allows the stream
    /// * [`EncodeError::Output`] if the driver's headers cannot be read
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn open(
        driver: Arc<Driver>,
        device: &Path,
        settings: &EncoderSettings,
    ) -> Result<Self, EncodeError> {
        settings.validate()?;
        let display = Display::open(driver, device)?;
        let limits = Limits::query(&display, settings.codec)?;
        check(settings, &limits.capabilities)?;
        let offer = limits.choose(settings)?;
        let mesa = display.vendor().contains("Mesa");
        let (description, shape) = Description::new(settings, &offer, limits.alignment, mesa)?;
        let mut session = Session::new(
            display,
            &offer,
            shape,
            description.rate_control(),
            offer.packed_headers & HEADERS,
        )?;

        session.upload(|planes| {
            planes.luma.fill(GREY);
            planes.chroma.fill(GREY);
            Ok(())
        })?;
        let trial = code(&session, &description, 0, 0, 0)?;
        let config = read_config(settings, &trial)?;
        session.restart()?;
        Ok(Self {
            settings: *settings,
            config,
            session,
            description,
            schedule: KeySchedule::new(&settings.keyframes),
            timeline: Timeline::new(settings, 0)?,
            since: 0,
            keys: 0,
            coded: 0,
            packets: VecDeque::new(),
            flushed: false,
        })
    }
}

/// Codes the uploaded picture, `number` after its keyframe, which came after `keys` others.
fn code(
    session: &Session,
    description: &Description,
    number: u32,
    keys: u32,
    coded: usize,
) -> Result<Vec<u8>, EncodeError> {
    let picture = Picture {
        number,
        keys,
        surface: session.picture(coded),
        reference: session.picture(coded + 1),
        coded: session.coded(),
    };
    session.encode(|parameters| description.describe(&picture, parameters))
}

/// The configuration of the stream that `keyframe` begins, checked against `settings`.
fn read_config(settings: &EncoderSettings, keyframe: &[u8]) -> Result<CodecConfig, EncodeError> {
    let (config, size) = match settings.codec {
        VideoCodec::H264 => {
            let config = avc::AvcConfig::from_annex_b(keyframe)?;
            let info = (config.sps.first())
                .map(|sps| avc::SpsInfo::parse(sps))
                .transpose()?;
            let size = info.map(|info| (info.width, info.height));
            (config.to_codec_config()?, size)
        }
        VideoCodec::Hevc => {
            let config = hevc::HevcConfig::from_annex_b(keyframe)?;
            let info = (config.sps.first())
                .map(|sps| hevc::SpsInfo::parse(sps))
                .transpose()?;
            let size = info.map(|info| (info.width, info.height));
            (config.to_codec_config()?, size)
        }
        _ => {
            let config = av1::Av1Config::from_temporal_unit(keyframe)?;
            let size = Some((config.sequence.width, config.sequence.height));
            (config.to_codec_config(), size)
        }
    };
    let asked = (settings.frame.width.get(), settings.frame.height.get());
    match size {
        Some((width, height)) if (width, height) != asked => {
            Err(Unsupported::Unavailable(format!(
                "the GPU's driver makes {width}x{height} of {}x{}",
                asked.0, asked.1
            ))
            .into())
        }
        _ => Ok(config),
    }
}

impl Encoder for VaapiEncoder {
    fn config(&self) -> &CodecConfig {
        &self.config
    }

    fn send(&mut self, frame: &InputFrame<'_>, force_key: bool) -> Result<(), EncodeError> {
        if self.flushed {
            return Err(EncodeError::Flushed);
        }
        frame.expect(&self.settings.frame)?;
        let index = self.timeline.push(frame)?;
        let key = self.schedule.next(force_key);
        if key {
            self.since = 0;
        }
        self.session.upload(|planes| {
            frame.copy_semi_planar(
                planes.luma,
                planes.luma_pitch,
                planes.chroma,
                planes.chroma_pitch,
            )
        })?;
        let data = code(
            &self.session,
            &self.description,
            self.since,
            self.keys,
            self.coded,
        )?;
        self.since += 1;
        self.keys = self.keys.wrapping_add(key.into());
        self.coded = self.coded.wrapping_add(1);
        let times = self.timeline.take(index)?;
        let data = match self.settings.codec {
            VideoCodec::H264 => avc::sample(&data)?,
            VideoCodec::Hevc => hevc::sample(&data)?,
            _ => av1::sample(&data)?,
        };
        self.packets.push_back(EncodedPacket {
            data,
            pts: times.pts,
            dts: times.dts,
            duration: times.duration,
            key,
        });
        Ok(())
    }

    fn receive(&mut self) -> Option<EncodedPacket> {
        self.packets.pop_front()
    }

    fn flush(&mut self) -> Result<(), EncodeError> {
        // Every packet left with its frame.
        self.flushed = true;
        Ok(())
    }
}
