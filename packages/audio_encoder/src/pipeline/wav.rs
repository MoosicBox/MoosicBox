//! RIFF WAVE.

use super::range::FrameBudget;
use super::{
    ByteOut, Data, Emitter, ErrorKind, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
    PipelineError, PortKind, Processor, Result, SampleFormat, StreamEvent, StreamSpec, byte_format,
    encode_error, pcm_spec, processor_descriptor, range::RangePlan, require,
};

/// RIFF WAVE with integer PCM (16, 24, or 32 bit). Streamed, the header declares an
/// unknown length, which decoders accept; for a range encode it declares the exact length,
/// and is written only when the range starts in it.
pub struct WavEncoder {
    format: OutputFormat,
    bytes_per_sample: usize,
    header: Option<Vec<u8>>,
    range: Option<(RangePlan, StreamSpec)>,
    budget: Option<FrameBudget>,
    output: ByteOut,
}

impl WavEncoder {
    pub fn new(format: OutputFormat, sample_format: SampleFormat) -> Result<Self> {
        let bytes_per_sample = match sample_format {
            SampleFormat::S16 => 2,
            SampleFormat::S24 => 3,
            SampleFormat::S32 => 4,
            other => {
                return Err(PipelineError::new(
                    ErrorKind::Unsupported,
                    format!("WAV output in {other:?} is not supported"),
                ));
            }
        };
        Ok(Self {
            format,
            bytes_per_sample,
            header: None,
            range: None,
            budget: None,
            output: ByteOut::starting_at(0, 0),
        })
    }

    /// Encodes `plan`'s range of an encoding of `spec` audio.
    pub(super) const fn for_range(mut self, plan: RangePlan, spec: StreamSpec) -> Self {
        self.output = ByteOut::for_range(&plan);
        self.budget = Some(FrameBudget::new(&plan));
        self.range = Some((plan, spec));
        self
    }
}

impl Processor for WavEncoder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("wav_encoder", PortKind::Pcm, PortKind::Bytes)
            .with_config("bits", &(self.bytes_per_sample * 8))
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        if let Some((_, want)) = &self.range
            && let Some(constraint) =
                require(&spec, Some(&[want.sample_rate]), Some(&[want.channels]))
        {
            return Ok(Negotiated::Requires(constraint));
        }
        let channels = u32::from(spec.channels.count());
        let bytes = u32::try_from(self.bytes_per_sample).unwrap_or(2);
        let block_align = channels * bytes;
        // Streamed: the largest sizes, which decoders read as "until the end".
        let data_len = match &self.range {
            Some((plan, _)) => u32::try_from(plan.total_frames * u64::from(block_align))
                .map_err(|_| encode_error("too long for a WAV header"))?,
            None => u32::MAX - 36,
        };
        let mut header = Vec::with_capacity(44);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&data_len.saturating_add(36).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&u16::try_from(channels).unwrap_or(2).to_le_bytes());
        header.extend_from_slice(&spec.sample_rate.to_le_bytes());
        header.extend_from_slice(&(spec.sample_rate * block_align).to_le_bytes());
        header.extend_from_slice(&u16::try_from(block_align).unwrap_or(4).to_le_bytes());
        header.extend_from_slice(&u16::try_from(bytes * 8).unwrap_or(16).to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&data_len.to_le_bytes());
        // A range that starts past the header starts at a frame, without it.
        let in_range = self
            .range
            .as_ref()
            .is_none_or(|(plan, _)| plan.output_start == 0);
        self.header = in_range.then_some(header);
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
        let mut bytes = self.header.take().unwrap_or_default();
        let scale = f64::from((1u32 << (self.bytes_per_sample * 8 - 1)) - 1);
        bytes.reserve(frames * block.channels() * self.bytes_per_sample);
        for frame in 0..frames {
            for channel in 0..block.channels() {
                let sample = f64::from(block.plane(channel)[frame].clamp(-1.0, 1.0));
                #[allow(clippy::cast_possible_truncation)]
                let value = (sample * scale).round() as i32;
                bytes.extend_from_slice(&value.to_le_bytes()[..self.bytes_per_sample]);
            }
        }
        self.output.emit(out, bytes)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::EndOfStream) {
            let mut bytes = self.header.take().unwrap_or_default();
            if let Some((_, spec)) = &self.range
                && let Some(budget) = &self.budget
            {
                // Silence owed to reach the promised length.
                let block_align = usize::from(spec.channels.count()) * self.bytes_per_sample;
                bytes.resize(bytes.len() + budget.shortfall()? * block_align, 0);
            }
            self.output.emit(out, bytes)?;
        }
        if matches!(event, StreamEvent::EndOfStream) {
            self.output.finish()?;
        }
        out.emit_event(event.clone())
    }
}
