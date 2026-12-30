//! The encoder: frames in, packets out.

use std::{collections::VecDeque, fmt, num::NonZeroUsize};

use moosicbox_video_codec_config::av1::{self, Av1Config};
use moosicbox_video_encoder::{
    EncodeError, EncodedPacket, Encoder, InputFrame, PipelineEncoder, Timeline,
};
use moosicbox_video_pipeline::{EncoderFactory, Result as PipelineResult, VideoEncoder};
use moosicbox_video_pipeline_models::{Capabilities, CodecConfig, EncoderSettings, PixelFormat};
use rav1e::prelude::Config;

use crate::{
    coder::{Coder, Unit, start},
    settings::{BACKEND_NAME, capabilities, encoder_config},
};

/// How the encoder runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EncoderOptions {
    /// The threads encoding at once, or as many as `rayon`'s global pool has. The output is
    /// the same for any number.
    ///
    /// These are `rayon`'s OS threads, not `switchy_thread`'s.
    pub threads: Option<NonZeroUsize>,
}

/// A software AV1 encoder.
///
/// Every requested key frame ends the coding run and starts a new one, so nothing after it
/// depends on anything before, the rate control included.
pub struct Av1Encoder {
    settings: EncoderSettings,
    config: CodecConfig,
    coder_config: Config,
    /// The current run, once it has a frame.
    coder: Option<Box<dyn Coder>>,
    timeline: Timeline,
    /// The index of the first frame of the current run.
    run_start: u64,
    planes: [Vec<u8>; 3],
    units: Vec<Unit>,
    packets: VecDeque<EncodedPacket>,
    flushed: bool,
}

impl fmt::Debug for Av1Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Av1Encoder")
            .field("settings", &self.settings)
            .field("packets", &self.packets.len())
            .field("flushed", &self.flushed)
            .finish_non_exhaustive()
    }
}

/// The `av1C` record of the streams `config` gives.
///
/// The crate hands out its sequence header only as part of a coded frame, so this codes a
/// blank one, which is quick at any size.
fn codec_config(settings: &EncoderSettings, config: &Config) -> Result<CodecConfig, EncodeError> {
    let frame = settings.frame.with_format(match settings.frame.format {
        PixelFormat::P010 | PixelFormat::Yuv420p10 => PixelFormat::Yuv420p10,
        _ => PixelFormat::Yuv420p,
    });
    let planes = [0, 1, 2].map(|plane| {
        let (row, rows) = frame.plane_size(plane).unwrap_or_default();
        vec![0; row as usize * rows as usize]
    });
    let mut coder = start(config, frame.format.bit_depth())?;
    let mut units = Vec::new();
    coder.push(&planes, &mut units)?;
    coder.finish(&mut units)?;
    let unit = units
        .first()
        .ok_or_else(|| EncodeError::Backend("no output for a frame".into()))?;
    Ok(Av1Config::from_temporal_unit(&unit.data)?.to_codec_config())
}

impl Av1Encoder {
    /// Opens an encoder for `settings`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Settings`] if the settings contradict themselves
    /// * [`EncodeError::Unsupported`] if this backend cannot do what they ask for
    /// * [`EncodeError::NoLevel`] if no level allows the stream
    /// * [`EncodeError::Backend`] if the crate refuses the settings, such as a level that is
    ///   too low for them
    pub fn open(settings: &EncoderSettings, options: EncoderOptions) -> Result<Self, EncodeError> {
        let coder_config = Config::new()
            .with_encoder_config(encoder_config(settings)?)
            .with_threads(options.threads.map_or(0, NonZeroUsize::get));
        Ok(Self {
            settings: *settings,
            config: codec_config(settings, &coder_config)?,
            coder_config,
            coder: None,
            // Units leave in display order, whatever is reordered inside them.
            timeline: Timeline::new(settings, 0)?,
            run_start: 0,
            planes: Default::default(),
            units: Vec::new(),
            packets: VecDeque::new(),
            flushed: false,
        })
    }
}

impl Encoder for Av1Encoder {
    fn config(&self) -> &CodecConfig {
        &self.config
    }

    fn send(&mut self, frame: &InputFrame<'_>, force_key: bool) -> Result<(), EncodeError> {
        if self.flushed {
            return Err(EncodeError::Flushed);
        }
        frame.expect(&self.settings.frame)?;
        let index = self.timeline.push(frame)?;
        if force_key {
            self.end_run()?;
        }
        frame.copy_planar(&mut self.planes);
        let coder = if let Some(coder) = &mut self.coder {
            coder
        } else {
            self.run_start = index;
            let depth = self.settings.frame.format.bit_depth();
            self.coder.insert(start(&self.coder_config, depth)?)
        };
        coder.push(&self.planes, &mut self.units)?;
        self.keep()
    }

    fn receive(&mut self) -> Option<EncodedPacket> {
        self.packets.pop_front()
    }

    fn flush(&mut self) -> Result<(), EncodeError> {
        self.flushed = true;
        self.end_run()
    }
}

impl Av1Encoder {
    fn end_run(&mut self) -> Result<(), EncodeError> {
        if let Some(mut coder) = self.coder.take() {
            coder.finish(&mut self.units)?;
            self.keep()?;
        }
        Ok(())
    }

    fn keep(&mut self) -> Result<(), EncodeError> {
        for unit in self.units.drain(..) {
            let times = self.timeline.take(self.run_start + unit.index)?;
            self.packets.push_back(EncodedPacket {
                data: av1::sample(&unit.data)?,
                pts: times.pts,
                dts: times.dts,
                duration: times.duration,
                key: unit.key,
            });
        }
        Ok(())
    }
}

/// Opens [`Av1Encoder`]s for the pipeline's codec registry.
#[derive(Debug, Clone, Copy, Default)]
pub struct Av1EncoderFactory {
    options: EncoderOptions,
}

impl Av1EncoderFactory {
    /// A factory whose encoders run with `options`.
    #[must_use]
    pub const fn new(options: EncoderOptions) -> Self {
        Self { options }
    }
}

impl EncoderFactory for Av1EncoderFactory {
    fn name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn capabilities(&self) -> Capabilities {
        capabilities()
    }

    fn open(&self, settings: &EncoderSettings) -> PipelineResult<Box<dyn VideoEncoder>> {
        let encoder = Av1Encoder::open(settings, self.options)?;
        Ok(Box::new(PipelineEncoder::new(encoder, settings.frame_rate)))
    }
}
