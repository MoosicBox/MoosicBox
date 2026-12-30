//! The decoder: syncframes in, planar samples out.

use moosicbox_audio_pipeline::{
    CodecPrivate, ErrorKind, PipelineError, Result,
    models::{Codec, PacketFormat, SampleFormat, StreamSpec},
    nodes::{AudioDecoderFactory, AudioPacketDecoder, DecodedAudio},
};

use crate::{
    bits::{BitReader, crc},
    corrupt,
    downmix::{Downmix, Matrix},
    header::{Ac3Header, FRAMES},
    mantissas::Dither,
    syncframe::{AUDIBLE, Blocks, Coefficients, LFE},
    transform::{BLOCK, Overlap, Transform},
};

/// How a stream is decoded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ac3Options {
    /// How much of the stream's dynamic range control applies: 1 plays the programme as its
    /// maker meant it for a living room, 0 leaves its full range.
    pub dynamic_range_control: f64,
    /// What to mix the programme down to; `None` keeps its channels.
    pub downmix: Option<Downmix>,
}

impl Default for Ac3Options {
    /// The standard's defaults: all of the dynamic range control, and every channel.
    fn default() -> Self {
        Self {
            dynamic_range_control: 1.0,
            downmix: None,
        }
    }
}

/// Decodes packets of one or more whole AC-3 syncframes.
pub struct Ac3Decoder {
    options: Ac3Options,
    transform: Transform,
    dither: Dither,
    overlaps: [Overlap; AUDIBLE],
    /// The last syncframe's channels: its coding mode, and whether it had an LFE.
    channels: Option<(u8, bool)>,
    /// Whether any syncframe was valid.
    started: bool,
}

impl Ac3Decoder {
    /// A decoder for one stream.
    #[must_use]
    pub fn new(options: Ac3Options) -> Self {
        Self {
            options,
            transform: Transform::new(),
            dither: Dither::new(),
            overlaps: [[0.0; BLOCK]; AUDIBLE],
            channels: None,
            started: false,
        }
    }

    /// The matrix from coded channels to those of the output.
    fn matrix(&self, header: &Ac3Header) -> (StreamSpec, Matrix) {
        let spec = header.spec();
        if let Some(downmix) = self.options.downmix {
            let spec = StreamSpec::new(spec.sample_rate, downmix.layout(), spec.source_format);
            return (spec, Matrix::new(header, downmix));
        }
        // Every coded channel to its place in the order of the layout. A channel without a
        // place (there is none) would be silent.
        let mask = header.channels.mask().unwrap_or_default();
        let mut rows = vec![[0.0; AUDIBLE]; usize::from(header.channels.count())];
        for (row, speaker) in rows.iter_mut().zip(mask.positions()) {
            let coded = header.coded_speakers();
            let channel = coded.iter().position(|coded| *coded == speaker);
            row[channel.unwrap_or(LFE)] = 1.0;
        }
        (spec, Matrix { rows })
    }

    /// Decodes one syncframe.
    fn decode_syncframe(
        &mut self,
        header: &Ac3Header,
        data: &[u8],
        output: &mut DecodedAudio,
    ) -> Result<()> {
        // The first CRC covers five eighths of the syncframe, the second one the rest. Neither
        // covers the sync word.
        let words = header.frame_size / 2;
        let (first, second) = data.split_at((words / 2 + words / 8) * 2);
        if crc(&first[2..]) != 0 || crc(second) != 0 {
            return Err(corrupt("an AC-3 syncframe fails its CRC"));
        }
        let channels = (header.coding_mode, header.lfe);
        if self.channels != Some(channels) {
            self.channels = Some(channels);
            self.overlaps = [[0.0; BLOCK]; AUDIBLE];
        }

        let mut bits = BitReader::new(&data[..data.len() - 2]);
        Ac3Header::read(&mut bits)?;
        let mut blocks = Blocks::new(header, bits, self.options.dynamic_range_control);
        let mut coefficients = Coefficients::new();
        let mut samples = [[0.0; BLOCK]; AUDIBLE];
        let (spec, matrix) = self.matrix(header);
        let mut planes: Vec<_> = output.extend(spec, FRAMES as usize)?.collect();
        let coded = header.coded_speakers().len();
        for block in 0..FRAMES as usize / BLOCK {
            blocks.next(&mut self.dither, &mut coefficients)?;
            for channel in (0..coded).chain(header.lfe.then_some(LFE)) {
                self.transform.inverse(
                    &coefficients.bins[channel],
                    coefficients.split[channel],
                    &mut self.overlaps[channel],
                    &mut samples[channel],
                );
            }
            let range = block * BLOCK..(block + 1) * BLOCK;
            for (plane, row) in planes.iter_mut().zip(&matrix.rows) {
                mix(&samples, row, &mut plane[range.clone()]);
            }
        }
        Ok(())
    }

    const fn forget(&mut self) {
        self.overlaps = [[0.0; BLOCK]; AUDIBLE];
        self.channels = None;
    }

    fn try_decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()> {
        let mut rest = packet;
        loop {
            let header = Ac3Header::parse(rest)?;
            let (syncframe, after) = rest
                .split_at_checked(header.frame_size)
                .ok_or_else(|| corrupt("an AC-3 syncframe is cut short"))?;
            self.decode_syncframe(&header, syncframe, output)?;
            self.started = true;
            rest = after;
            // What follows without a sync word is padding.
            if !rest.starts_with(&[0x0b, 0x77]) {
                return Ok(());
            }
        }
    }
}

/// Adds up the channels of `samples` with the levels of `row`.
#[allow(clippy::cast_possible_truncation)] // to the output's precision
#[allow(clippy::suboptimal_flops)] // `mul_add` is a function call without FMA
fn mix(samples: &[[f32; BLOCK]; AUDIBLE], row: &[f64; AUDIBLE], output: &mut [f32]) {
    for (samples, level) in samples.iter().zip(row).filter(|(_, level)| **level != 0.0) {
        let level = *level as f32;
        for (output, sample) in output.iter_mut().zip(samples) {
            *output += sample * level;
        }
    }
}

impl AudioPacketDecoder for Ac3Decoder {
    fn name(&self) -> &'static str {
        "ac3"
    }

    fn output_spec(&self, input: StreamSpec) -> StreamSpec {
        let channels = self.options.downmix.map_or(input.channels, Downmix::layout);
        StreamSpec::new(input.sample_rate, channels, SampleFormat::F32)
    }

    fn decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()> {
        self.try_decode(packet, output).map_err(|error| {
            self.forget();
            if self.started && error.kind == ErrorKind::Unsupported {
                // A stream that began as AC-3 stays so: anything else in it is damage.
                corrupt(error.message)
            } else {
                error
            }
        })
    }

    fn reset(&mut self) {
        self.forget();
        self.dither = Dither::new();
    }
}

/// Opens [`Ac3Decoder`]s for [`Codec::Ac3`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Ac3DecoderFactory {
    options: Ac3Options,
}

impl Ac3DecoderFactory {
    /// A factory for decoders with `options`.
    #[must_use]
    pub const fn new(options: Ac3Options) -> Self {
        Self { options }
    }
}

impl AudioDecoderFactory for Ac3DecoderFactory {
    fn name(&self) -> &'static str {
        "ac3"
    }

    fn supports(&self, format: &PacketFormat) -> bool {
        format.codec == Codec::Ac3
    }

    fn open(
        &self,
        format: &PacketFormat,
        _private: Option<&CodecPrivate>,
    ) -> Result<Box<dyn AudioPacketDecoder>> {
        if !self.supports(format) {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("{:?} is not AC-3", format.codec),
            ));
        }
        Ok(Box::new(Ac3Decoder::new(self.options)))
    }
}
