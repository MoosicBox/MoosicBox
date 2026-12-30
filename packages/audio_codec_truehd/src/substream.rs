//! Substreams: the parameters and samples of some channels, and the matrices that make a
//! presentation of them and of the channels of the substreams before.

use std::ops::Range;

use crate::{
    MAX_CHANNELS, MAX_SAMPLES, TrueHdError,
    bits::{BitReader, parity, substream_checksum},
    huffman,
    noise::Generator,
};

/// Coded channels, and the two of noise that matrices can use.
const MATRIX_INPUTS: usize = MAX_CHANNELS + 2;

/// Most matrices of a substream.
const MAX_MATRICES: usize = 15;

/// Most coefficients of a filter over the output.
const MAX_ORDER: usize = 8;
/// Most coefficients of a filter over the difference between output and prediction.
const MAX_FEEDBACK_ORDER: usize = 4;

const RESTART_WORD: u32 = 0x31ea;
/// The restart word of substreams whose noise comes from a table.
const RESTART_WORD_TABLE: u32 = 0x31eb;

/// The first bits of the word that ends a stream.
const END_WORD: u32 = 0xd234 << 2 | 3;

/// The samples of every channel, whichever substream they are from.
#[derive(Debug, Clone)]
pub struct Channels(Vec<[i32; MAX_SAMPLES]>);

impl Default for Channels {
    fn default() -> Self {
        Self(vec![[0; MAX_SAMPLES]; MATRIX_INPUTS])
    }
}

impl Channels {
    pub fn channel(&self, channel: usize) -> &[i32; MAX_SAMPLES] {
        &self.0[channel]
    }
}

/// Which parameters a block can change.
#[derive(Debug, Clone, Copy)]
struct Changes(u32);

impl Changes {
    const ALL: Self = Self(0xff);
    const CHANGES: u32 = 1;
    const OFFSET: u32 = 1 << 1;
    const FEEDBACK: u32 = 1 << 2;
    const PREDICTION: u32 = 1 << 3;
    const STEPS: u32 = 1 << 4;
    const SHIFTS: u32 = 1 << 5;
    const MATRICES: u32 = 1 << 6;
    const LENGTH: u32 = 1 << 7;

    /// Whether the parameter follows in the stream.
    fn has(self, parameter: u32, bits: &mut BitReader<'_>) -> Result<bool, TrueHdError> {
        Ok(self.0 & parameter != 0 && bits.flag()?)
    }
}

/// A linear filter with its last inputs, the newest first.
#[derive(Debug, Clone, Copy, Default)]
struct Filter {
    order: usize,
    shift: u32,
    coefficients: [i32; MAX_ORDER],
    history: [i32; MAX_ORDER],
}

impl Filter {
    fn read(&mut self, bits: &mut BitReader<'_>, max_order: usize) -> Result<(), TrueHdError> {
        let feedback = max_order == MAX_FEEDBACK_ORDER;
        self.order = bits.read_usize(4)?;
        if self.order > max_order {
            return Err(TrueHdError::Invalid("filter order"));
        }
        if self.order == 0 {
            return Ok(());
        }
        self.shift = bits.read(4)?;
        let width = bits.read(5)?;
        let shift = bits.read(3)?;
        if !(1..=16).contains(&width) || width + shift > 16 {
            return Err(TrueHdError::Invalid("filter coefficient width"));
        }
        self.coefficients = [0; MAX_ORDER];
        for coefficient in &mut self.coefficients[..self.order] {
            *coefficient = bits.read_signed(width)? << shift;
        }
        if bits.flag()? {
            if !feedback {
                return Err(TrueHdError::Invalid("filter state"));
            }
            let width = bits.read(4)?;
            let shift = bits.read(4)?;
            for value in &mut self.history[..self.order] {
                *value = bits.read_signed(width)? << shift;
            }
        }
        Ok(())
    }
}

/// How the samples of a channel are coded.
#[derive(Debug, Clone, Copy)]
struct Coding {
    prediction: Filter,
    feedback: Filter,
    offset: i32,
    /// The code book of the most significant bits, or zero for none.
    book: usize,
    /// Bits below those, including the ones that `step` leaves out.
    low_bits: u32,
    /// Least significant bits that are zero.
    step: u32,
}

impl Default for Coding {
    fn default() -> Self {
        Self {
            prediction: Filter::default(),
            feedback: Filter::default(),
            offset: 0,
            book: 0,
            low_bits: 24,
            step: 0,
        }
    }
}

impl Coding {
    fn read(&mut self, bits: &mut BitReader<'_>, changes: Changes) -> Result<(), TrueHdError> {
        if changes.has(Changes::PREDICTION, bits)? {
            self.prediction.read(bits, MAX_ORDER)?;
        }
        if changes.has(Changes::FEEDBACK, bits)? {
            self.feedback.read(bits, MAX_FEEDBACK_ORDER)?;
        }
        if changes.has(Changes::OFFSET, bits)? {
            self.offset = bits.read_signed(15)?;
        }
        self.book = bits.read_usize(2)?;
        self.low_bits = bits.read(5)?;
        Ok(())
    }

    /// Checks what more than one field decides.
    const fn check(&self) -> Result<(), TrueHdError> {
        if self.prediction.order + self.feedback.order > MAX_ORDER {
            return Err(TrueHdError::Invalid("sum of filter orders"));
        }
        if self.low_bits > 24 || self.step > self.low_bits {
            return Err(TrueHdError::Invalid("sample width"));
        }
        Ok(())
    }

    /// What the code of a sample is relative to.
    const fn center(&self) -> i32 {
        let width = self.low_bits - self.step;
        let middle = match self.book {
            0 => 1 << width >> 1,
            book => 1 << (width + 2) >> book,
        };
        self.offset - middle
    }

    /// Turns differences into samples.
    fn predict(&mut self, samples: &mut [i32]) {
        // Both filters take the shift of the first, if it has any coefficients.
        let shift = if self.prediction.order == 0 {
            self.feedback.shift
        } else {
            self.prediction.shift
        };
        let mask = !0 << self.step;
        let (outputs, differences) = (&mut self.prediction, &mut self.feedback);
        if outputs.order == 0 && differences.order == 0 {
            // Nothing is predicted, but later filters start with these samples.
            for &sample in &samples[samples.len().saturating_sub(MAX_ORDER)..] {
                push(&mut outputs.history, sample);
                push(&mut differences.history, sample);
            }
            return;
        }
        for sample in samples {
            let sum = weigh(outputs) + weigh(differences);
            #[allow(clippy::cast_possible_truncation)] // as wide as samples, unless damaged
            let prediction = (sum >> shift) as i32;
            *sample = sample.wrapping_add(prediction & mask);
            push(&mut outputs.history, *sample);
            push(&mut differences.history, sample.wrapping_sub(prediction));
        }
    }
}

fn weigh(filter: &Filter) -> i64 {
    filter.coefficients[..filter.order]
        .iter()
        .zip(&filter.history)
        .map(|(&coefficient, &value)| i64::from(coefficient) * i64::from(value))
        .sum()
}

fn push(history: &mut [i32; MAX_ORDER], value: i32) {
    history.copy_within(..MAX_ORDER - 1, 1);
    history[0] = value;
}

/// Replaces a channel with a weighted sum of all.
#[derive(Debug, Clone, Copy, Default)]
struct Matrix {
    output: usize,
    /// In Q14.
    coefficients: [i32; MATRIX_INPUTS],
    /// Whether the least significant bit is in the stream.
    has_low_bit: bool,
    noise_shift: u32,
}

/// Where the noise of a substream comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Noise {
    /// Two more channels for the matrices.
    Channels { shift: u32 },
    /// A value for every matrix and sample.
    Table,
}

/// Parameters from a restart header on.
#[derive(Debug, Clone)]
struct Restart {
    noise: Noise,
    generator: Generator,
    /// The channels in this substream, if it has any.
    own: Range<usize>,
    /// The channels that the matrices work on, and the presentation has.
    channels: usize,
    max_shift: i32,
    checked: bool,
    /// The channel of the presentation that each matrix channel is for.
    outputs: [usize; MAX_CHANNELS],
    changes: Changes,
    /// Samples of a block.
    length: usize,
    codings: [Coding; MAX_CHANNELS],
    matrices: [Matrix; MAX_MATRICES],
    matrix_count: usize,
    shifts: [i32; MAX_CHANNELS],
}

impl Restart {
    /// Reads a restart header, and returns the check of the audio since the last one.
    fn read(bits: &mut BitReader<'_>) -> Result<(Self, u8), TrueHdError> {
        let start = bits.position();
        let word = bits.read(14)?;
        if word != RESTART_WORD && word != RESTART_WORD_TABLE {
            return Err(TrueHdError::Invalid("restart word"));
        }
        // The time of output.
        bits.skip(16)?;
        let first = bits.read_usize(4)?;
        let own = first..bits.read_usize(4)? + 1;
        let channels = bits.read_usize(4)? + 1;
        if own.start > own.end {
            return Err(TrueHdError::Invalid("channel range"));
        }
        if channels.max(own.end) > MAX_CHANNELS {
            return Err(TrueHdError::Unsupported("more than 8 channels"));
        }
        let noise_shift = bits.read(4)?;
        let generator = Generator::new(bits.read(23)?);
        #[allow(clippy::cast_possible_wrap)]
        let max_shift = bits.read(4)? as i32;
        // The largest width of samples, thrice.
        bits.skip(15)?;
        let checked = bits.flag()?;
        let check = bits.read(8)?.to_le_bytes()[0];
        // Timing and dynamic range control.
        bits.skip(16)?;
        let mut outputs = [0; MAX_CHANNELS];
        let mut seen = [false; 64];
        for output in &mut outputs[..channels] {
            *output = bits.read_usize(6)?;
            seen[*output] = true;
        }
        if seen[..channels].contains(&false) {
            return Err(TrueHdError::Invalid("channel order"));
        }
        let checksum = u32::from(bits.restart_checksum(start));
        if bits.read(8)? != checksum {
            return Err(TrueHdError::Invalid("restart header checksum"));
        }
        Ok((
            Self {
                noise: if word == RESTART_WORD {
                    Noise::Channels { shift: noise_shift }
                } else {
                    Noise::Table
                },
                generator,
                own,
                channels,
                max_shift,
                checked,
                outputs,
                changes: Changes::ALL,
                length: 8,
                codings: [Coding::default(); MAX_CHANNELS],
                matrices: [Matrix::default(); MAX_MATRICES],
                matrix_count: 0,
                shifts: [0; MAX_CHANNELS],
            },
            check,
        ))
    }

    /// Reads the parameters that change with a block.
    fn read_parameters(&mut self, bits: &mut BitReader<'_>) -> Result<(), TrueHdError> {
        if self.changes.has(Changes::CHANGES, bits)? {
            self.changes = Changes(bits.read(8)?);
        }
        let changes = self.changes;
        if changes.has(Changes::LENGTH, bits)? {
            self.length = bits.read_usize(9)?;
            if !(8..=MAX_SAMPLES).contains(&self.length) {
                return Err(TrueHdError::Invalid("block length"));
            }
        }
        if changes.has(Changes::MATRICES, bits)? {
            self.read_matrices(bits)?;
        }
        if changes.has(Changes::SHIFTS, bits)? {
            for shift in &mut self.shifts[..self.channels] {
                *shift = bits.read_signed(4)?;
                if *shift > self.max_shift {
                    return Err(TrueHdError::Invalid("output shift"));
                }
            }
        }
        if changes.has(Changes::STEPS, bits)? {
            for coding in &mut self.codings[..self.own.end] {
                coding.step = bits.read(4)?;
            }
        }
        for coding in &mut self.codings[self.own.clone()] {
            if bits.flag()? {
                coding.read(bits, changes)?;
            }
            coding.check()?;
        }
        Ok(())
    }

    fn read_matrices(&mut self, bits: &mut BitReader<'_>) -> Result<(), TrueHdError> {
        self.matrix_count = bits.read_usize(4)?;
        let inputs = match self.noise {
            Noise::Channels { .. } => self.channels + 2,
            Noise::Table => self.channels,
        };
        for matrix in &mut self.matrices[..self.matrix_count] {
            *matrix = Matrix {
                output: bits.read_usize(4)?,
                ..Matrix::default()
            };
            let fraction = bits.read(4)?;
            if matrix.output >= self.channels || fraction > 14 {
                return Err(TrueHdError::Invalid("matrix"));
            }
            matrix.has_low_bit = bits.flag()?;
            for coefficient in &mut matrix.coefficients[..inputs] {
                if bits.flag()? {
                    *coefficient = bits.read_signed(fraction + 2)? << (14 - fraction);
                }
            }
            if self.noise == Noise::Table {
                matrix.noise_shift = bits.read(4)?;
            }
        }
        Ok(())
    }
}

/// The low bits of matrix outputs, from bit 0 for the first matrix.
type LowBits = [u16; MAX_SAMPLES];

/// What a substream leaves behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decoded {
    pub samples: usize,
    /// Samples at the end that only fill the last access unit of a stream.
    pub padding: usize,
    /// Whether the audio up to a restart header was what the encoder had, if there was one.
    pub verified: Option<bool>,
}

/// The decoder of one substream.
#[derive(Debug, Clone)]
pub struct Substream {
    restart: Option<Restart>,
    /// The check of the audio since the last restart header, if all of it was decoded.
    check: Option<u32>,
    noise: [i8; 256],
}

impl Default for Substream {
    fn default() -> Self {
        Self {
            restart: None,
            check: None,
            noise: [0; 256],
        }
    }
}

impl Substream {
    /// Waits for the next restart header.
    pub const fn reset(&mut self) {
        self.restart = None;
        self.check = None;
    }

    /// Whether the audio data in `data` can be decoded.
    pub fn is_ready(&self, data: &[u8]) -> bool {
        self.restart.is_some() || data.first().is_some_and(|&byte| byte >> 6 == 0b11)
    }

    /// The channels of the presentation, and the output that each matrix channel is for.
    pub fn outputs(&self) -> &[usize] {
        self.restart
            .as_ref()
            .map_or(&[], |restart| &restart.outputs[..restart.channels])
    }

    /// Decodes the substream's part of an access unit of `samples` samples. The channels of the
    /// `top` substream become those of the presentation.
    pub fn decode(
        &mut self,
        data: &[u8],
        checked: bool,
        samples: usize,
        channels: &mut Channels,
        top: bool,
    ) -> Result<Decoded, TrueHdError> {
        let mut data = data;
        if checked {
            let (audio, check) = data.split_last_chunk::<2>().ok_or(TrueHdError::Truncated)?;
            if parity(audio) ^ 0xa9 != check[0] || substream_checksum(audio) != check[1] {
                return Err(TrueHdError::Invalid("substream checksum"));
            }
            data = audio;
        }
        let mut bits = BitReader::new(data);
        let mut decoded = Decoded {
            samples: 0,
            padding: 0,
            verified: None,
        };
        loop {
            if bits.flag()? {
                if bits.flag()? {
                    let (restart, check) = Restart::read(&mut bits)?;
                    // Only what comes out is checked.
                    let sum = std::mem::replace(&mut self.check, top.then_some(0));
                    let expected = sum.map(|sum| {
                        sum.to_le_bytes()
                            .into_iter()
                            .fold(0, |check, byte| check ^ byte)
                    });
                    if let Some(expected) = expected {
                        decoded.verified =
                            Some(decoded.verified != Some(false) && expected == check);
                    }
                    self.restart = Some(restart);
                    if decoded.samples != 0 {
                        self.fill_noise(samples);
                    }
                }
                self.restart
                    .as_mut()
                    .ok_or(TrueHdError::Invalid("start without a restart header"))?
                    .read_parameters(&mut bits)?;
            }
            if decoded.samples == 0 {
                self.fill_noise(samples);
            }
            let restart = self
                .restart
                .as_mut()
                .ok_or(TrueHdError::Invalid("start without a restart header"))?;
            let start = decoded.samples;
            let end = start + restart.length;
            if end > samples {
                return Err(TrueHdError::Invalid("number of samples"));
            }
            let low_bits = read_block(&mut bits, restart, channels, start)?;
            if top {
                apply_matrices(restart, &self.noise, samples, channels, &low_bits, start);
                let sum = shift_outputs(restart, channels, start);
                if let Some(check) = &mut self.check {
                    *check ^= sum;
                }
            }
            decoded.samples = end;
            if bits.flag()? {
                break;
            }
        }
        // The end of a stream follows on the next 16 bits.
        let align = bits.position().next_multiple_of(16) - bits.position();
        if bits.skip(align).is_ok() && bits.remaining() >= 32 && bits.read(18)? == END_WORD {
            let has_padding = bits.flag()?;
            let padding = bits.read_usize(13)?;
            if has_padding {
                decoded.padding = padding.min(decoded.samples);
            }
        }
        Ok(decoded)
    }

    /// Makes the noise of an access unit, for substreams that take it from the table.
    fn fill_noise(&mut self, samples: usize) {
        if let Some(restart) = &mut self.restart
            && restart.noise == Noise::Table
        {
            for noise in &mut self.noise[..samples.next_power_of_two()] {
                *noise = restart.generator.table_value();
            }
        }
    }
}

/// Reads the samples of a block and undoes their prediction.
fn read_block(
    bits: &mut BitReader<'_>,
    restart: &mut Restart,
    channels: &mut Channels,
    start: usize,
) -> Result<LowBits, TrueHdError> {
    let size = if restart.checked {
        Some(bits.read_usize(16)?)
    } else {
        None
    };
    let data = bits.position();
    let mut low_bits = [0; MAX_SAMPLES];
    let has_low_bits = restart.matrices[..restart.matrix_count]
        .iter()
        .any(|matrix| matrix.has_low_bit);
    let centers = restart.codings.map(|coding| coding.center());
    for (sample, low_bits) in low_bits[..restart.length].iter_mut().enumerate() {
        if has_low_bits {
            for (index, matrix) in restart.matrices[..restart.matrix_count].iter().enumerate() {
                if matrix.has_low_bit && bits.flag()? {
                    *low_bits |= 1 << index;
                }
            }
        }
        for channel in restart.own.clone() {
            let coding = &restart.codings[channel];
            let width = coding.low_bits - coding.step;
            let high = match coding.book {
                0 => 0,
                book => huffman::read(bits, book)?,
            };
            #[allow(clippy::cast_possible_wrap)] // at most 24 bits
            let low = bits.read(width)? as i32;
            channels.0[channel][start + sample] =
                ((high << width) + low + centers[channel]) << coding.step;
        }
    }
    if let Some(size) = size {
        if bits.position() - data != size {
            return Err(TrueHdError::Invalid("block size"));
        }
        // A checksum nobody documents.
        bits.skip(8)?;
    }
    let end = start + restart.length;
    for channel in restart.own.clone() {
        restart.codings[channel].predict(&mut channels.0[channel][start..end]);
    }
    Ok(low_bits)
}

/// Makes the channels of the presentation from the coded ones.
fn apply_matrices(
    restart: &mut Restart,
    noise: &[i8; 256],
    samples: usize,
    channels: &mut Channels,
    low_bits: &LowBits,
    start: usize,
) {
    let end = start + restart.length;
    let mut inputs = restart.channels;
    if let Noise::Channels { shift } = restart.noise {
        let [left, right] = &mut channels.0[inputs..inputs + 2] else {
            unreachable!("there is room for noise after the most channels");
        };
        for (left, right) in left[start..end].iter_mut().zip(&mut right[start..end]) {
            [*left, *right] = restart.generator.pair().map(|noise| noise << shift);
        }
        inputs += 2;
    }
    let matrices = &restart.matrices[..restart.matrix_count];
    for (index, matrix) in matrices.iter().enumerate() {
        let mut sums = [0_i64; MAX_SAMPLES];
        let sums = &mut sums[..restart.length];
        for (&coefficient, input) in matrix.coefficients[..inputs].iter().zip(&channels.0) {
            if coefficient != 0 {
                for (sum, &sample) in sums.iter_mut().zip(&input[start..end]) {
                    *sum += i64::from(coefficient) * i64::from(sample);
                }
            }
        }
        if matrix.noise_shift != 0 {
            let stride = matrices.len() - index;
            for (sum, sample) in sums.iter_mut().zip(start..) {
                let position = stride * (2 * sample + 1) + sample;
                let noise = noise[position & (samples.next_power_of_two() - 1)];
                *sum += i64::from(noise) << (7 + matrix.noise_shift);
            }
        }
        let mask = !0 << restart.codings[matrix.output].step;
        let output = &mut channels.0[matrix.output][start..end];
        for ((output, sum), low_bits) in output.iter_mut().zip(sums).zip(low_bits) {
            #[allow(clippy::cast_possible_truncation)] // as wide as samples, unless damaged
            let sum = (*sum >> 14) as i32;
            *output = (sum & mask) + i32::from(low_bits >> index & 1);
        }
    }
}

/// Brings the samples to 24 bits, and returns their contribution to the check.
fn shift_outputs(restart: &Restart, channels: &mut Channels, start: usize) -> u32 {
    let end = start + restart.length;
    let mut check = 0;
    for (channel, &shift) in restart.shifts[..restart.channels].iter().enumerate() {
        let mut sum = 0;
        for sample in &mut channels.0[channel][start..end] {
            *sample = if shift < 0 {
                *sample >> -shift
            } else {
                *sample << shift
            };
            sum ^= *sample;
        }
        check ^= (sum.cast_unsigned() & 0xff_ffff) << channel;
    }
    check
}
