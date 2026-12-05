//! Streaming native FLAC.

use flacenc::{
    bitsink::ByteSink,
    component::{BitRepr as _, Stream, StreamInfo},
    config,
    error::{Verified, Verify as _},
    source::{Fill as _, FrameBuf},
};

use super::{
    ByteOut, Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat, PortKind,
    Processor, Result, SampleFormat, StreamEvent, byte_format, encode_error, pcm_spec,
    processor_descriptor,
};

const BLOCK: usize = 4_096;

/// The highest compression level, as in libFLAC (`flac -8`).
const MAX_LEVEL: u8 = 8;

/// The encoder settings for compression `level` (0 fastest to 8 smallest), in the spirit
/// of libFLAC's presets: 0 to 2 use only fixed predictors (0 codes stereo channels
/// independently), 3 to 8 add LPC of rising order. `None` keeps flacenc's defaults.
fn level_config(level: Option<u8>) -> config::Encoder {
    let mut config = config::Encoder::default();
    config.block_size = BLOCK;
    let Some(level) = level else {
        return config;
    };
    let stereo = &mut config.stereo_coding;
    let independent = level == 0;
    stereo.use_leftside = !independent;
    stereo.use_rightside = !independent;
    stereo.use_midside = !independent;
    let subframe = &mut config.subframe_coding;
    if level <= 2 {
        subframe.use_lpc = false;
        subframe.fixed.max_order = if level < 2 { 2 } else { 4 };
    } else {
        subframe.use_lpc = true;
        subframe.qlpc.lpc_order = match level {
            3 => 6,
            4..=6 => 8,
            _ => 12,
        };
    }
    config
}

/// A single native FLAC stream (flacenc): one `fLaC` header, then one frame per block
/// (fixes K5, where every batch was a whole stream).
pub struct FlacEncoder {
    format: OutputFormat,
    config: Option<Verified<config::Encoder>>,
    info: Option<StreamInfo>,
    framebuf: Option<FrameBuf>,
    channels: usize,
    bits: usize,
    pending: Vec<i32>,
    frame_number: usize,
    header_written: bool,
    output: ByteOut,
}

impl FlacEncoder {
    /// An encoder for `format`, at its compression level.
    ///
    /// # Errors
    ///
    /// * If the compression level is above 8
    pub fn new(format: OutputFormat) -> Result<Self> {
        if let Some(level) = format.params.compression_level
            && level > MAX_LEVEL
        {
            return Err(encode_error(format!(
                "FLAC compression levels are 0 to {MAX_LEVEL}, not {level}"
            )));
        }
        Ok(Self {
            format,
            config: None,
            info: None,
            framebuf: None,
            channels: 2,
            bits: 16,
            pending: Vec::new(),
            frame_number: 0,
            header_written: false,
            output: ByteOut::starting_at(0, 0),
        })
    }

    fn flac_error(error: impl std::fmt::Debug) -> moosicbox_audio_pipeline::PipelineError {
        encode_error(format!("FLAC: {error:?}"))
    }

    fn write_header(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        if self.header_written {
            return Ok(());
        }
        let mut info = self
            .info
            .clone()
            .ok_or_else(|| encode_error("the FLAC encoder was not configured"))?;
        // Streamed, so written before any frame: fixed-size blocks (the last may be
        // shorter), and frame sizes and the total length stated as unknown (0).
        info.set_block_sizes(BLOCK, BLOCK)
            .map_err(Self::flac_error)?;
        info.set_frame_sizes(0, 0).map_err(Self::flac_error)?;
        info.set_total_samples(0);
        let mut sink = ByteSink::new();
        Stream::with_stream_info(info)
            .write(&mut sink)
            .map_err(Self::flac_error)?;
        self.header_written = true;
        self.output.emit(out, sink.as_slice().to_vec())
    }

    /// Encodes `frames` frames from the front of the pending samples as one FLAC frame.
    fn encode_frame(&mut self, frames: usize, out: &mut Emitter<'_>) -> Result<()> {
        let (Some(config), Some(info), Some(framebuf)) =
            (&self.config, &mut self.info, &mut self.framebuf)
        else {
            return Err(encode_error("the FLAC encoder was not configured"));
        };
        framebuf.resize(frames);
        framebuf
            .fill_interleaved(&self.pending[..frames * self.channels])
            .map_err(Self::flac_error)?;
        let frame = flacenc::encode_fixed_size_frame(config, framebuf, self.frame_number, info)
            .map_err(Self::flac_error)?;
        info.update_frame_info(&frame);
        self.frame_number += 1;
        let mut sink = ByteSink::new();
        frame.write(&mut sink).map_err(Self::flac_error)?;
        self.pending.drain(..frames * self.channels);
        self.output.emit(out, sink.as_slice().to_vec())
    }
}

impl Processor for FlacEncoder {
    fn descriptor(&self) -> NodeDescriptor {
        let descriptor = processor_descriptor("flac_encoder", PortKind::Pcm, PortKind::Bytes)
            .with_config("bits", &self.bits);
        match self.format.params.compression_level {
            Some(level) => descriptor.with_config("compression_level", &level),
            None => descriptor,
        }
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        self.channels = usize::from(spec.channels.count());
        if !(1..=8).contains(&self.channels) {
            return Err(encode_error(format!(
                "FLAC carries 1 to 8 channels, not {}",
                self.channels
            )));
        }
        self.bits = match spec.source_format {
            SampleFormat::U8 | SampleFormat::S16 => 16,
            SampleFormat::S24 | SampleFormat::S32 | SampleFormat::F32 | SampleFormat::F64 => 24,
        };
        self.config = Some(
            level_config(self.format.params.compression_level)
                .into_verified()
                .map_err(|(_, e)| Self::flac_error(e))?,
        );
        self.info = Some(
            StreamInfo::new(spec.sample_rate as usize, self.channels, self.bits)
                .map_err(Self::flac_error)?,
        );
        self.framebuf = Some(FrameBuf::with_size(self.channels, BLOCK).map_err(Self::flac_error)?);
        Ok(Negotiated::Output(byte_format(&self.format)))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return Err(encode_error("an encoder takes decoded audio"));
        };
        self.write_header(out)?;
        let scale = f64::from((1u32 << (self.bits - 1)) - 1);
        let start = self.pending.len();
        self.pending
            .resize(start + block.frames() * self.channels, 0);
        for (channel, plane) in block.planes().enumerate() {
            for (frame, sample) in plane.iter().enumerate() {
                #[allow(clippy::cast_possible_truncation)]
                let value = (f64::from(sample.clamp(-1.0, 1.0)) * scale).round() as i32;
                self.pending[start + frame * self.channels + channel] = value;
            }
        }
        while self.pending.len() >= BLOCK * self.channels {
            self.encode_frame(BLOCK, out)?;
        }
        Ok(())
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::EndOfStream) && self.config.is_some() {
            self.write_header(out)?;
            let frames = self.pending.len() / self.channels;
            if frames > 0 {
                self.encode_frame(frames, out)?;
            }
        }
        out.emit_event(event.clone())
    }
}
