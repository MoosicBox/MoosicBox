//! The decoder: syncframes of AC-3 and E-AC-3 in, planar samples out.

use std::collections::BTreeMap;

use moosicbox_audio_pipeline::{
    CodecPrivate, ErrorKind, PipelineError, Result,
    models::{Codec, PacketFormat, SampleFormat, StreamSpec},
    nodes::{AudioDecoderFactory, AudioPacketDecoder, DecodedAudio},
};

use crate::{
    bits::{BitReader, crc},
    corrupt,
    downmix::{Downmix, Matrix},
    header::{Ac3Header, Substream},
    mantissas::Dither,
    prenoise::Prenoise,
    speakers::{self, Speaker},
    syncframe::{AUDIBLE, Blocks, Coefficients},
    transform::{BLOCK, Overlap, Transform},
};

/// How a stream is decoded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ac3Options {
    /// How much of the stream's dynamic range control applies: 1 plays the programme as its
    /// maker meant it for a living room, 0 leaves its full range.
    pub dynamic_range_control: f64,
    /// What to mix the programme down to; `None` keeps its channels, among them those beyond
    /// 5.1 that an E-AC-3 programme can have.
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

/// Decodes packets of one or more whole syncframes of AC-3 or E-AC-3. The dependent
/// substreams of a syncframe must be in its packet.
pub struct Ac3Decoder {
    options: Ac3Options,
    transform: Transform,
    dither: Dither,
    /// The independent substream, and those that depend on it.
    substreams: Vec<Channels>,
    /// Whether any syncframe was valid.
    started: bool,
}

/// What a substream's channels keep from syncframe to syncframe.
struct Channels {
    /// The coding mode, whether there is an LFE channel, and a custom map.
    layout: (u8, bool, Option<u16>),
    overlaps: [Overlap; AUDIBLE],
    prenoise: Vec<Prenoise>,
}

impl Channels {
    fn new(header: &Ac3Header) -> Self {
        Self {
            layout: Self::layout(header),
            overlaps: [[0.0; BLOCK]; AUDIBLE],
            prenoise: vec![Prenoise::new(); AUDIBLE],
        }
    }

    const fn layout(header: &Ac3Header) -> (u8, bool, Option<u16>) {
        (header.coding_mode, header.lfe, header.map)
    }
}

/// A syncframe's header and all of its bytes.
type Syncframe<'a> = (Ac3Header, &'a [u8]);

/// The samples of a syncframe by coded channel.
type Samples = [Vec<f32>; AUDIBLE];

impl Ac3Decoder {
    /// A decoder for one stream.
    #[must_use]
    pub fn new(options: Ac3Options) -> Self {
        Self {
            options,
            transform: Transform::new(),
            dither: Dither::new(),
            substreams: vec![],
            started: false,
        }
    }

    /// Decodes an independent substream's syncframe and those that depend on it.
    fn decode_programme(
        &mut self,
        syncframes: &[Syncframe<'_>],
        output: &mut DecodedAudio,
    ) -> Result<()> {
        let Some((main, _)) = syncframes.first() else {
            return Ok(());
        };
        let samples = self.decode_syncframes(syncframes)?;
        let frames = main.frames as usize;
        if let Some(downmix) = self.options.downmix {
            let spec = StreamSpec::new(main.sample_rate, downmix.layout(), SampleFormat::F32);
            let matrix = Matrix::new(main, downmix);
            for (plane, row) in output.extend(spec, frames)?.zip(&matrix.rows) {
                mix(&samples[0], row, plane);
            }
            return Ok(());
        }
        // A dependent substream's channels take the place of others for the same speakers.
        let mut sources = BTreeMap::new();
        for ((header, _), samples) in syncframes.iter().zip(&samples) {
            for (speaker, samples) in header.coded_speakers().into_iter().zip(samples) {
                if let Some(speaker) = speaker {
                    sources.insert(speaker, samples);
                }
            }
        }
        let mut order: Vec<Speaker> = sources.keys().copied().collect();
        let layout = speakers::arrange(&mut order);
        let spec = StreamSpec::new(main.sample_rate, layout, SampleFormat::F32);
        for (plane, speaker) in output.extend(spec, frames)?.zip(&order) {
            plane.copy_from_slice(sources[speaker]);
        }
        Ok(())
    }

    /// Decodes the syncframes of one programme, a block of each at a time.
    fn decode_syncframes(&mut self, syncframes: &[Syncframe<'_>]) -> Result<Vec<Samples>> {
        let frames = syncframes[0].0.frames as usize;
        self.substreams.truncate(syncframes.len());
        let mut blocks = Vec::with_capacity(syncframes.len());
        for (index, (header, data)) in syncframes.iter().enumerate() {
            check(header, data)?;
            if header.frames as usize != frames || header.sample_rate != syncframes[0].0.sample_rate
            {
                return Err(corrupt("substreams of different lengths or sample rates"));
            }
            let channels = Channels::layout(header);
            match self.substreams.get_mut(index) {
                Some(substream) if substream.layout == channels => {}
                Some(substream) => *substream = Channels::new(header),
                None => self.substreams.push(Channels::new(header)),
            }
            let mut bits = BitReader::new(&data[..data.len() - 2]);
            Ac3Header::read(&mut bits)?;
            let compression = self.options.dynamic_range_control;
            blocks.push(Blocks::new(header, bits, compression)?);
        }

        let mut samples: Vec<Samples> = syncframes
            .iter()
            .map(|(header, _)| {
                header
                    .coded_speakers()
                    .map(|speaker| speaker.map_or_else(Vec::new, |_| vec![0.0; frames]))
            })
            .collect();
        let mut coefficients: Vec<_> = syncframes.iter().map(|_| Coefficients::new()).collect();
        let mut plane = [0.0; BLOCK];
        for block in 0..frames / BLOCK {
            // The gains for all channels together are those of the last substream (clause
            // E.2.8.5).
            let mut gains = [1.0; 2];
            for (blocks, coefficients) in blocks.iter_mut().zip(&mut coefficients) {
                blocks.next(&mut self.dither, coefficients)?;
                gains = coefficients.gains;
            }
            for ((samples, coefficients), substream) in samples
                .iter_mut()
                .zip(&mut coefficients)
                .zip(&mut self.substreams)
            {
                coefficients.amplify(gains);
                for (channel, samples) in samples.iter_mut().enumerate() {
                    if samples.is_empty() {
                        continue;
                    }
                    self.transform.inverse(
                        &coefficients.bins[channel],
                        coefficients.split[channel],
                        &mut substream.overlaps[channel],
                        &mut plane,
                    );
                    samples[block * BLOCK..][..BLOCK].copy_from_slice(&plane);
                }
            }
        }

        for ((blocks, samples), substream) in
            blocks.iter().zip(&mut samples).zip(&mut self.substreams)
        {
            let channels = samples.iter_mut().zip(&mut substream.prenoise);
            // The LFE channel, which is last, has none.
            for ((samples, prenoise), transient) in channels.zip(blocks.transients()) {
                if let Some((location, length)) = transient {
                    prenoise.push(location, length);
                }
                if !samples.is_empty() {
                    prenoise.apply(samples);
                }
            }
        }
        Ok(samples)
    }

    fn forget(&mut self) {
        self.substreams.clear();
    }

    fn try_decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()> {
        let mut rest = packet;
        let mut programme: Vec<Syncframe<'_>> = vec![];
        let mut any = false;
        // Whether dependent substreams belong to the main programme.
        let mut main = false;
        // What follows without a sync word is padding.
        while !any || rest.starts_with(&[0x0b, 0x77]) {
            let header = Ac3Header::parse(rest)?;
            let (syncframe, after) = rest
                .split_at_checked(header.frame_size)
                .ok_or_else(|| corrupt("an AC-3 syncframe is cut short"))?;
            rest = after;
            any = true;
            match header.substream {
                Substream::Independent(0) => {
                    self.decode_programme(&programme, output)?;
                    programme = vec![(header, syncframe)];
                    main = true;
                }
                Substream::Independent(_) => main = false,
                // The independent substream is a down-mix by itself.
                Substream::Dependent(_) if main && self.options.downmix.is_none() => {
                    programme.push((header, syncframe));
                }
                Substream::Dependent(_) => {}
            }
        }
        if programme.is_empty() {
            return Err(corrupt("a packet without the main AC-3 programme"));
        }
        self.decode_programme(&programme, output)?;
        self.started = true;
        Ok(())
    }
}

/// Checks a syncframe's CRCs, neither of which covers the sync word.
fn check(header: &Ac3Header, data: &[u8]) -> Result<()> {
    let valid = if header.enhanced {
        crc(&data[2..]) == 0
    } else {
        // The first one covers five eighths, the second one the rest.
        let words = header.frame_size / 2;
        let (first, second) = data.split_at((words / 2 + words / 8) * 2);
        crc(&first[2..]) == 0 && crc(second) == 0
    };
    if valid {
        Ok(())
    } else {
        Err(corrupt("an AC-3 syncframe fails its CRC"))
    }
}

/// Adds up the channels of `samples` with the levels of `row`.
#[allow(clippy::cast_possible_truncation)] // to the output's precision
#[allow(clippy::suboptimal_flops)] // `mul_add` is a function call without FMA
fn mix(samples: &Samples, row: &[f64; AUDIBLE], output: &mut [f32]) {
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

/// Opens [`Ac3Decoder`]s for [`Codec::Ac3`] and [`Codec::Eac3`].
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
        matches!(format.codec, Codec::Ac3 | Codec::Eac3)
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

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline::models::ChannelLayout;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{
        syncframe::LFE,
        testing::{Random, Syncframe, enhanced, enhanced::Shape},
    };

    /// 5.1 with blocks of three.
    const MAIN: Shape = Shape {
        rate_code: 0,
        blocks_code: 2,
        coding_mode: 7,
        lfe: true,
        stream: (0, 0),
        map: None,
        offset: 12,
        words: 2_048,
        plain: false,
    };
    /// Other surrounds, and a pair behind them.
    const REAR: Shape = Shape {
        coding_mode: 6,
        lfe: false,
        stream: (1, 0),
        map: Some(0b0001_1010_0000_0000),
        ..MAIN
    };

    /// Syncframes of `shape` without transients, as noise before them is another test's.
    fn syncframes(shape: Shape, count: usize, random: &mut Random) -> Vec<Syncframe> {
        let shape = Shape {
            plain: true,
            ..shape
        };
        std::iter::repeat_with(|| enhanced::syncframe(shape, random))
            .flatten()
            .take(count)
            .collect()
    }

    /// What `channel` of `syncframes` sounds like with the gains of `gains`.
    fn expected(syncframes: &[Syncframe], channel: usize, gains: &[Syncframe]) -> Vec<f32> {
        let transform = Transform::new();
        let mut overlap = [0.0; BLOCK];
        let mut samples = vec![];
        for (syncframe, gains) in syncframes.iter().zip(gains) {
            for (block, gains) in syncframe.blocks.iter().zip(&gains.blocks) {
                let gain = gains.gains[usize::from(channel != 1)];
                let bins = block.bins[channel].map(|bin| bin * gain);
                let mut plane = [0.0; BLOCK];
                transform.inverse(&bins, block.split[channel], &mut overlap, &mut plane);
                samples.extend(plane);
            }
        }
        samples
    }

    fn decode(options: Ac3Options, packets: &[Vec<u8>]) -> Result<DecodedAudio> {
        let mut decoder = Ac3Decoder::new(options);
        let mut output = DecodedAudio::new();
        for packet in packets {
            decoder.decode(packet, &mut output)?;
        }
        Ok(output)
    }

    /// Equal but for the constants of hybrid transforms, which the standard rounds to 16 bits.
    /// The random audio is far beyond full scale, so that counts relative to the loudest sample.
    #[track_caller]
    fn assert_close(a: &[f32], b: &[f32]) {
        assert_eq!(a.len(), b.len());
        let loudest = b.iter().fold(0.0, |loudest: f32, b| loudest.max(b.abs()));
        for (a, b) in a.iter().zip(b) {
            assert!((a - b).abs() <= loudest * 1e-4, "{a}, not {b}");
        }
    }

    #[test]
    fn dependent_substreams_add_and_replace_channels() {
        let mut random = Random::new(2);
        let main = syncframes(MAIN, 4, &mut random);
        let rear = syncframes(REAR, 4, &mut random);
        // Another programme, with a substream of its own.
        let shape = Shape {
            coding_mode: 2,
            stream: (0, 1),
            ..MAIN
        };
        let other = syncframes(shape, 4, &mut random);
        let packets: Vec<_> = (0..4)
            .map(|index| {
                let parts = [&main, &rear, &other, &rear];
                parts.map(|part| part[index].data.clone()).concat()
            })
            .collect();
        let output = decode(Ac3Options::default(), &packets).unwrap();
        let spec = output.spec().unwrap();
        assert_eq!(spec.channels, ChannelLayout::Surround7_1);
        assert_eq!(output.frames(), 4 * 768);
        // The rear channels have places of their own, and the surrounds are theirs. All
        // channels have the gains of the last substream.
        let sources = [
            (&main, 0),
            (&main, 2),
            (&main, 1),
            (&main, LFE),
            (&rear, 2),
            (&rear, 3),
            (&rear, 0),
            (&rear, 1),
        ];
        for (plane, (substream, channel)) in output.planes().iter().zip(sources) {
            assert_close(plane, &expected(substream, channel, &rear));
        }

        // By itself the main substream is 5.1, with gains of its own.
        let alone: Vec<_> = main.iter().map(|main| main.data.clone()).collect();
        let output = decode(Ac3Options::default(), &alone).unwrap();
        assert_eq!(output.spec().unwrap().channels, ChannelLayout::Surround5_1);
        for (plane, channel) in output.planes().iter().zip([0, 2, 1, LFE, 3, 4]) {
            assert_close(plane, &expected(&main, channel, &main));
        }
        // That is what a down-mix is made of.
        let options = Ac3Options {
            downmix: Some(Downmix::Stereo),
            ..Ac3Options::default()
        };
        let mixed = decode(options, &packets).unwrap();
        assert_eq!(mixed.planes(), decode(options, &alone).unwrap().planes(),);
    }

    #[test]
    fn substreams_that_do_not_fit_are_corrupt() {
        let mut random = Random::new(3);
        let mut one = |shape| syncframes(shape, 1, &mut random).remove(0).data;
        let main = one(MAIN);
        let fits = |packet: &[u8]| {
            let decoded = decode(Ac3Options::default(), &[packet.to_vec()]);
            decoded.map_or_else(
                |error| {
                    assert_eq!(error.kind, ErrorKind::Decode);
                    false
                },
                |_| true,
            )
        };
        let rear = one(REAR);
        assert!(fits(&[&main[..], &rear].concat()));
        // Nothing to depend on.
        assert!(!fits(&rear));
        let other = one(Shape {
            stream: (0, 1),
            ..MAIN
        });
        assert!(!fits(&other));
        // Another number of blocks, another rate, and a map for other channels.
        for shape in [
            Shape {
                blocks_code: 1,
                ..REAR
            },
            Shape {
                rate_code: 1,
                ..REAR
            },
            Shape {
                coding_mode: 7,
                ..REAR
            },
            Shape { lfe: true, ..REAR },
        ] {
            assert!(!fits(&[&main[..], &one(shape)].concat()), "{shape:?}");
        }
        // Damage anywhere.
        for at in [2, 100, main.len() - 1, main.len() + 700] {
            let mut damaged = [&main[..], &rear].concat();
            damaged[at] ^= 4;
            assert!(!fits(&damaged), "{at}");
        }
    }

    #[test]
    fn audio_before_transients_is_written_over() {
        // All that `audfrm` says is that there is a transient; the rest is random.
        let mut random = Random::new(4);
        let mut changed = 0;
        for _ in 0..200 {
            let shape = Shape {
                coding_mode: 1,
                lfe: false,
                blocks_code: 3,
                ..MAIN
            };
            let Some(syncframe) = enhanced::syncframe(shape, &mut random) else {
                continue;
            };
            let header = Ac3Header::parse(&syncframe.data).unwrap();
            let mut bits = BitReader::new(&syncframe.data);
            Ac3Header::read(&mut bits).unwrap();
            let blocks = Blocks::new(&header, bits, 1.0).unwrap();
            let transient = blocks.transients()[0];
            // Silence before the first syncframe hides nothing in its first half.
            let plain = expected(
                std::slice::from_ref(&syncframe),
                0,
                std::slice::from_ref(&syncframe),
            );
            let mut wanted = plain.clone();
            if let Some((location, length)) = transient {
                let mut prenoise = Prenoise::new();
                prenoise.push(location, length);
                prenoise.apply(&mut wanted);
            }
            changed += u32::from(wanted != plain);
            let output = decode(Ac3Options::default(), &[syncframe.data]).unwrap();
            assert_close(&output.planes()[0], &wanted);
        }
        assert!(changed > 10, "{changed}");
    }
}
