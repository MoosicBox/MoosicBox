//! The encoder: frames in, packets out in decoding order.

use std::{collections::VecDeque, fmt};

use moosicbox_video_codec_config::{av1, avc, hevc};
use moosicbox_video_encoder::{
    EncodeError, EncodedPacket, Encoder, InputFrame, KeySchedule, Timeline, check,
};
use moosicbox_video_pipeline_models::{CodecConfig, EncoderSettings, Unsupported, VideoCodec};
use switchy_thread::sync::Arc;

use crate::{
    driver::Driver,
    factory::codec_capabilities,
    ffi::TUNING_INFO_HIGH_QUALITY,
    params::{codec_guid, configure, initialize_params, preset_guid, shape},
    session::{Session, Shape, Submitted},
};

/// Buffer pairs beyond those that hold B-frames back.
const SPARE_PAIRS: usize = 2;

/// An encoder on an NVIDIA GPU.
pub struct NvencEncoder {
    settings: EncoderSettings,
    config: CodecConfig,
    session: Session,
    shape: Shape,
    /// Buffer pairs that can take a frame.
    free: VecDeque<usize>,
    /// Buffer pairs whose frames the driver holds, in the order submitted.
    held: VecDeque<usize>,
    schedule: KeySchedule,
    timeline: Timeline,
    packets: VecDeque<EncodedPacket>,
    flushed: bool,
}

impl fmt::Debug for NvencEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NvencEncoder")
            .field("settings", &self.settings)
            .field("held", &self.held.len())
            .field("packets", &self.packets.len())
            .field("flushed", &self.flushed)
            .finish_non_exhaustive()
    }
}

impl NvencEncoder {
    /// Opens an encoder for `settings` on device number `device`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Settings`] if the settings contradict themselves
    /// * [`EncodeError::Unsupported`] if the device is missing or cannot do what they ask for
    /// * [`EncodeError::NoLevel`] if no level allows the stream
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn open(
        driver: Arc<Driver>,
        device: i32,
        settings: &EncoderSettings,
    ) -> Result<Self, EncodeError> {
        settings.validate()?;
        let guid = codec_guid(settings.codec).ok_or(Unsupported::Codec(settings.codec))?;
        let mut session = Session::open(driver, device)?;
        let limits = codec_capabilities(&session, settings.codec)?;
        check(settings, &limits.capabilities)?;
        limits.check_minimum(&settings.frame)?;

        let shape = shape(settings)?;
        let preset = preset_guid(settings.speed);
        let mut config = Box::new(session.preset(guid, preset, TUNING_INFO_HIGH_QUALITY)?);
        configure(&mut config, settings)?;
        session.initialize(initialize_params(settings)?, &mut config)?;
        let pairs = usize::from(settings.keyframes.b_frames) + SPARE_PAIRS;
        session.create_buffers(&shape, pairs)?;
        let headers = session.headers()?;
        let config = match settings.codec {
            VideoCodec::H264 => avc::AvcConfig::from_annex_b(&headers)?.to_codec_config()?,
            VideoCodec::Hevc => hevc::HevcConfig::from_annex_b(&headers)?.to_codec_config()?,
            _ => av1::Av1Config::from_temporal_unit(&headers)?.to_codec_config(),
        };
        // AV1 units leave in display order: what is reordered stays inside them.
        let reordered = match settings.codec {
            VideoCodec::Av1 => 0,
            _ => settings.keyframes.b_frames,
        };
        Ok(Self {
            settings: *settings,
            config,
            session,
            shape,
            free: (0..pairs).collect(),
            held: VecDeque::new(),
            schedule: KeySchedule::new(&settings.keyframes),
            timeline: Timeline::new(settings, reordered)?,
            packets: VecDeque::new(),
            flushed: false,
        })
    }

    /// Reads the outputs of every frame the driver held.
    fn collect(&mut self) -> Result<(), EncodeError> {
        while let Some(pair) = self.held.pop_front() {
            let coded = self.session.read(pair)?;
            self.free.push_back(pair);
            let times = self.timeline.take(coded.index)?;
            let data = match self.settings.codec {
                VideoCodec::H264 => avc::sample(&coded.data)?,
                VideoCodec::Hevc => hevc::sample(&coded.data)?,
                _ => av1::sample(&coded.data)?,
            };
            self.packets.push_back(EncodedPacket {
                data,
                pts: times.pts,
                dts: times.dts,
                duration: times.duration,
                key: coded.key,
            });
        }
        Ok(())
    }
}

impl Encoder for NvencEncoder {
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
        let pair = self.free.pop_front().ok_or_else(|| {
            EncodeError::Backend("the driver holds more frames than it should".into())
        })?;
        self.held.push_back(pair);
        match self.session.submit(pair, &self.shape, frame, index, key)? {
            Submitted::Coded => self.collect(),
            Submitted::Held => Ok(()),
        }
    }

    fn receive(&mut self) -> Option<EncodedPacket> {
        self.packets.pop_front()
    }

    fn flush(&mut self) -> Result<(), EncodeError> {
        if self.flushed {
            return Ok(());
        }
        self.flushed = true;
        self.session.finish()?;
        self.collect()
    }
}
