//! The encoder: frames in, packets out in decoding order.

use std::{collections::VecDeque, fmt, num::NonZeroUsize, thread};

use moosicbox_video_codec_config::avc::{self, AvcConfig, SpsInfo};
use moosicbox_video_encoder::{
    EncodeError, EncodedPacket, Encoder, InputFrame, PipelineEncoder, Timeline,
};
use moosicbox_video_pipeline::{EncoderFactory, Result as PipelineResult, VideoEncoder};
use moosicbox_video_pipeline_models::{Capabilities, CodecConfig, EncoderSettings};
use oxideav_h264::encoder::session::{EncoderSession, SessionConfig, SessionFrame};

use crate::{
    settings::{BACKEND_NAME, capabilities, codec_config, session_config},
    slice::{idr_pic_id, with_idr_pic_id},
};

/// The `idr_pic_id` of a keyframe right after another one with the same number: not 0, which
/// that one has, nor 1, which the next one gets.
const OTHER_IDR_PIC_ID: u32 = 2;

/// How the encoder runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EncoderOptions {
    /// The threads encoding at once, or as many as the machine runs in parallel. The output is
    /// the same for any number.
    ///
    /// These are `oxideav-h264`'s own OS threads, not `switchy_thread`'s: use 1 under the
    /// simulator.
    pub threads: Option<NonZeroUsize>,
}

/// A software H.264 encoder.
///
/// Every requested keyframe ends the coding run and starts a new one, so nothing after it
/// depends on anything before, the rate control included.
pub struct H264Encoder {
    settings: EncoderSettings,
    config: CodecConfig,
    session_config: SessionConfig,
    threads: usize,
    session: EncoderSession,
    /// The parameter sets the slices refer to.
    sps: SpsInfo,
    timeline: Timeline,
    /// The index of the first frame of the current run.
    run_start: u64,
    /// The `idr_pic_id` of the last picture coded, if it was an IDR picture.
    last_idr: Option<u32>,
    planes: [Vec<u8>; 3],
    packets: VecDeque<EncodedPacket>,
    flushed: bool,
}

impl fmt::Debug for H264Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H264Encoder")
            .field("settings", &self.settings)
            .field("packets", &self.packets.len())
            .field("flushed", &self.flushed)
            .finish_non_exhaustive()
    }
}

fn session(config: SessionConfig, threads: usize) -> EncoderSession {
    let mut session = EncoderSession::new(config);
    session.set_threads(threads);
    session
}

impl H264Encoder {
    /// Opens an encoder for `settings`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Settings`] if the settings contradict themselves
    /// * [`EncodeError::Unsupported`] if this backend cannot do what they ask for
    /// * [`EncodeError::NoLevel`] if no level allows the stream
    pub fn open(settings: &EncoderSettings, options: EncoderOptions) -> Result<Self, EncodeError> {
        let session_config = session_config(settings)?;
        let threads = options
            .threads
            .or_else(|| thread::available_parallelism().ok())
            .map_or(1, NonZeroUsize::get);
        let session = session(session_config, threads);
        let config = codec_config(settings, &session)?;
        let sets = AvcConfig::from_annex_b(&session.parameter_sets_annex_b())?;
        let sps = SpsInfo::parse(&sets.sps[0])?;
        Ok(Self {
            settings: *settings,
            config,
            session_config,
            threads,
            session,
            sps,
            timeline: Timeline::new(settings, settings.keyframes.b_frames)?,
            run_start: 0,
            last_idr: None,
            planes: Default::default(),
            packets: VecDeque::new(),
            flushed: false,
        })
    }
}

impl Encoder for H264Encoder {
    fn config(&self) -> &CodecConfig {
        &self.config
    }

    fn send(&mut self, frame: &InputFrame<'_>, force_key: bool) -> Result<(), EncodeError> {
        if self.flushed {
            return Err(EncodeError::Flushed);
        }
        frame.expect(&self.settings.frame)?;
        let index = self.timeline.push(frame)?;
        if force_key && index > self.run_start {
            let rest = self.session.finish();
            self.keep(rest)?;
            self.session = session(self.session_config, self.threads);
            self.run_start = index;
        }
        frame.copy_planar(&mut self.planes);
        let [y, u, v] = &self.planes;
        let coded = self.session.push_frame(y, u, v);
        self.keep(coded)
    }

    fn receive(&mut self) -> Option<EncodedPacket> {
        self.packets.pop_front()
    }

    fn flush(&mut self) -> Result<(), EncodeError> {
        if self.flushed {
            return Ok(());
        }
        self.flushed = true;
        let rest = self.session.finish();
        self.keep(rest)
    }
}

impl H264Encoder {
    fn keep(&mut self, coded: Vec<SessionFrame>) -> Result<(), EncodeError> {
        for picture in coded {
            let mut stream = picture.annex_b;
            let mut id = idr_pic_id(&stream, &self.sps)?;
            if id.is_some() && id == self.last_idr {
                stream = with_idr_pic_id(
                    &stream,
                    &self.sps,
                    self.session_config.cabac,
                    OTHER_IDR_PIC_ID,
                )?;
                id = Some(OTHER_IDR_PIC_ID);
            }
            self.last_idr = id;
            let times = self.timeline.take(self.run_start + picture.display_index)?;
            self.packets.push_back(EncodedPacket {
                data: avc::sample(&stream)?,
                pts: times.pts,
                dts: times.dts,
                duration: times.duration,
                key: id.is_some(),
            });
        }
        Ok(())
    }
}

/// Opens [`H264Encoder`]s for the pipeline's codec registry.
#[derive(Debug, Clone, Copy, Default)]
pub struct H264EncoderFactory {
    options: EncoderOptions,
}

impl H264EncoderFactory {
    /// A factory whose encoders run with `options`.
    #[must_use]
    pub const fn new(options: EncoderOptions) -> Self {
        Self { options }
    }
}

impl EncoderFactory for H264EncoderFactory {
    fn name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn capabilities(&self) -> Capabilities {
        capabilities()
    }

    fn open(&self, settings: &EncoderSettings) -> PipelineResult<Box<dyn VideoEncoder>> {
        let encoder = H264Encoder::open(settings, self.options)?;
        Ok(Box::new(PipelineEncoder::new(encoder, settings.frame_rate)))
    }
}
