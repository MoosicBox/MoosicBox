//! MP3 frames.

use mp3lame_encoder::{
    Bitrate, Builder, Encoder, FlushGap, InterleavedPcm, MonoPcm, Quality, VbrMode,
};

use super::range::FrameBudget;
use super::{
    ByteOut, ChannelLayout, Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
    PortKind, Processor, RateControl, Result, StreamEvent, StreamSpec, bitrate, byte_format,
    encode_error, pcm_spec, processor_descriptor, range::RangePlan, require,
};

const RATES: &[u32] = &[
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000,
];
const LAYOUTS: &[ChannelLayout] = &[ChannelLayout::Mono, ChannelLayout::Stereo];
const BITRATES: &[(u32, Bitrate)] = &[
    (8, Bitrate::Kbps8),
    (16, Bitrate::Kbps16),
    (24, Bitrate::Kbps24),
    (32, Bitrate::Kbps32),
    (40, Bitrate::Kbps40),
    (48, Bitrate::Kbps48),
    (64, Bitrate::Kbps64),
    (80, Bitrate::Kbps80),
    (96, Bitrate::Kbps96),
    (112, Bitrate::Kbps112),
    (128, Bitrate::Kbps128),
    (160, Bitrate::Kbps160),
    (192, Bitrate::Kbps192),
    (224, Bitrate::Kbps224),
    (256, Bitrate::Kbps256),
    (320, Bitrate::Kbps320),
];

/// The supported bitrate nearest to `bits_per_second`.
fn nearest_bitrate(bits_per_second: u32) -> Bitrate {
    let kbps = bits_per_second / 1_000;
    BITRATES
        .iter()
        .min_by_key(|(rate, _)| rate.abs_diff(kbps))
        .map_or(Bitrate::Kbps320, |(_, bitrate)| *bitrate)
}

/// MP3 frames (LAME).
pub struct Mp3Encoder {
    format: OutputFormat,
    encoder: Option<Encoder>,
    mono: bool,
    pcm: Vec<i16>,
    range: Option<(RangePlan, StreamSpec)>,
    budget: Option<FrameBudget>,
    output: ByteOut,
}

impl Mp3Encoder {
    pub const fn new(format: OutputFormat) -> Self {
        Self {
            format,
            encoder: None,
            mono: false,
            pcm: Vec::new(),
            range: None,
            budget: None,
            output: ByteOut::starting_at(0, 0),
        }
    }

    /// Encodes `plan`'s range of a range-addressable encoding of `spec` audio (see
    /// `range`): CBR at `spec`'s rate with self-contained frames and no adaptive state that
    /// a restart could not rebuild.
    pub(super) const fn for_range(mut self, plan: RangePlan, spec: StreamSpec) -> Self {
        self.output = ByteOut::for_range(&plan);
        self.budget = Some(FrameBudget::new(&plan));
        self.range = Some((plan, spec));
        self
    }
}

/// Makes LAME's frames self-contained and its state rebuildable by a short pre-roll.
fn fix_layout(builder: &mut Builder) -> Result<()> {
    // SAFETY: `as_ptr` is the builder's live LAME handle; these setters only store a flag
    // in it before `build` initializes the encoder.
    let (reservoir, ath) = unsafe {
        let flags = builder.as_ptr();
        (
            mp3lame_encoder::ffi::lame_set_disable_reservoir(flags, 1),
            // No ATH auto-adjustment: its loudness tracking outlives any pre-roll.
            mp3lame_encoder::ffi::lame_set_athaa_type(flags, 0),
        )
    };
    if reservoir != 0 || ath != 0 {
        return Err(encode_error(
            "MP3: LAME rejected the range profile settings",
        ));
    }
    Ok(())
}

impl Mp3Encoder {
    /// Encodes the interleaved samples in `self.pcm`.
    fn encode_pcm(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        if self.pcm.is_empty() {
            return Ok(());
        }
        let encoder = self
            .encoder
            .as_mut()
            .ok_or_else(|| encode_error("the MP3 encoder was not configured"))?;
        let channels = if self.mono { 1 } else { 2 };
        let mut frames = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(
            self.pcm.len() / channels,
        ));
        if self.mono {
            encoder
                .encode_to_vec(MonoPcm(self.pcm.as_slice()), &mut frames)
                .map_err(lame_error)?;
        } else {
            encoder
                .encode_to_vec(InterleavedPcm(self.pcm.as_slice()), &mut frames)
                .map_err(lame_error)?;
        }
        self.output.emit(out, frames)
    }
}

fn lame_error(error: impl std::fmt::Debug) -> moosicbox_audio_pipeline::PipelineError {
    encode_error(format!("MP3: {error:?}"))
}

impl Processor for Mp3Encoder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("mp3_encoder", PortKind::Pcm, PortKind::Bytes)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        let (rates, layouts) = match &self.range {
            Some((_, want)) => (
                std::slice::from_ref(&want.sample_rate),
                std::slice::from_ref(&want.channels),
            ),
            None => (RATES, LAYOUTS),
        };
        if let Some(constraint) = require(&spec, Some(rates), Some(layouts)) {
            return Ok(Negotiated::Requires(constraint));
        }
        self.mono = spec.channels == ChannelLayout::Mono;
        let mut builder = Builder::new().ok_or_else(|| encode_error("MP3: no LAME builder"))?;
        builder
            .set_num_channels(if self.mono { 1 } else { 2 })
            .map_err(lame_error)?;
        builder
            .set_sample_rate(spec.sample_rate)
            .map_err(lame_error)?;
        match self.format.params.rate_control {
            _ if let Some((plan, _)) = &self.range => {
                builder
                    .set_brate(nearest_bitrate(plan.kbps * 1_000))
                    .map_err(lame_error)?;
                fix_layout(&mut builder)?;
            }
            Some(RateControl::VariableQuality { quality }) => {
                builder.set_vbr_mode(VbrMode::Mtrh).map_err(lame_error)?;
                let quality = match quality {
                    90.. => Quality::Best,
                    70..90 => Quality::SecondBest,
                    50..70 => Quality::NearBest,
                    30..50 => Quality::VeryNice,
                    _ => Quality::Nice,
                };
                builder.set_vbr_quality(quality).map_err(lame_error)?;
            }
            _ => {
                builder
                    .set_brate(nearest_bitrate(bitrate(&self.format).unwrap_or(320_000)))
                    .map_err(lame_error)?;
            }
        }
        builder.set_quality(Quality::Best).map_err(lame_error)?;
        // A stream cannot go back to fill in a VBR/LAME tag frame.
        builder.set_to_write_vbr_tag(false).map_err(lame_error)?;
        self.encoder = Some(builder.build().map_err(lame_error)?);
        Ok(Negotiated::Output(byte_format(&self.format)))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return Err(encode_error("an encoder takes decoded audio"));
        };
        let frames = match &mut self.budget {
            Some(budget) => budget.take(block.frames())?,
            None => block.frames(),
        };
        self.pcm.resize(block.frames() * block.channels(), 0);
        block.write_interleaved(&mut self.pcm);
        self.pcm.truncate(frames * block.channels());
        self.encode_pcm(out)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::EndOfStream)
            && let Some(budget) = self.budget
            && self.encoder.is_some()
        {
            // Silence owed to reach the promised length.
            let channels = if self.mono { 1 } else { 2 };
            self.pcm.clear();
            self.pcm.resize(budget.shortfall()? * channels, 0);
            self.encode_pcm(out)?;
        }
        if matches!(event, StreamEvent::EndOfStream)
            && let Some(encoder) = &mut self.encoder
        {
            let mut tail = Vec::with_capacity(7_200);
            encoder
                .flush_to_vec::<FlushGap>(&mut tail)
                .map_err(lame_error)?;
            self.output.emit(out, tail)?;
            self.output.finish()?;
        }
        out.emit_event(event.clone())
    }
}
