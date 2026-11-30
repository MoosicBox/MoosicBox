//! Sample-rate conversion (rubato FFT resampler, planar, allocation-free in steady state).
//!
//! The output is aligned with the input: the resampler's own delay is measured once
//! when it is configured and that many leading output frames are dropped, and at the end
//! of stream the tail is flushed and trimmed so exactly `round(input_frames × out / in)`
//! frames come out. Positions stay in **source** time: an output block's `pts` is the
//! source position of its first frame, mapped from its output index, never recomputed at
//! the output rate.

use std::num::NonZeroU32;

use moosicbox_audio_pipeline_models::{MediaPos, NodeDescriptor, PortKind, StreamSpec, TrackTag};
use rubato::{FftFixedIn, Resampler as _};

use crate::{
    buffer::{AudioBlock, BlockPool},
    error::{ErrorKind, PipelineError, Result},
    nodes::transform::{BlockTransform, TransformNode},
    segment::processor_descriptor,
};

/// Input frames per resampler chunk.
const CHUNK: usize = 1024;

fn rubato_error(error: impl std::error::Error + Send + Sync + 'static) -> PipelineError {
    PipelineError::from_source(ErrorKind::Internal, error)
}

fn new_resampler(from: u32, to: u32, channels: usize) -> Result<FftFixedIn<f32>> {
    FftFixedIn::new(from as usize, to as usize, CHUNK, 2, channels).map_err(rubato_error)
}

/// The resampler's delay in output frames, measured with an impulse.
fn measure_delay(from: u32, to: u32) -> Result<usize> {
    let mut probe = new_resampler(from, to, 1)?;
    let mut input = vec![vec![0.0f32; CHUNK]];
    input[0][0] = 1.0;
    let mut output = probe.output_buffer_allocate();
    let mut produced = 0;
    let mut best = (0, 0.0f32);
    for round in 0..8 {
        probe
            .process_into_buffer(&input, &mut output, None)
            .map_err(rubato_error)?;
        for (index, sample) in output[0].iter().enumerate() {
            if sample.abs() > best.1 {
                best = (produced + index, sample.abs());
            }
        }
        produced += output[0].len();
        if round == 0 {
            input[0][0] = 0.0;
        }
    }
    Ok(best.0)
}

struct State {
    resampler: FftFixedIn<f32>,
    from: NonZeroU32,
    to: NonZeroU32,
    output_spec: StreamSpec,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
    delay: usize,
    /// Leading output frames still to drop (the resampler's delay).
    to_skip: usize,
    /// Input frames accepted since the last reset.
    frames_in: u64,
    /// Output frames emitted since the last reset.
    frames_out: u64,
    /// Where each run of input starts (input frame index, track, source position), so
    /// output keeps each input frame's track and position across track boundaries.
    marks: std::collections::VecDeque<InputMark>,
}

#[derive(Debug, Clone, Copy)]
struct InputMark {
    at: u64,
    track: TrackTag,
    pts: MediaPos,
}

impl State {
    fn reset(&mut self) -> Result<()> {
        self.resampler = new_resampler(self.from.get(), self.to.get(), self.input.len())?;
        for channel in &mut self.input {
            channel.clear();
        }
        self.to_skip = self.delay;
        self.frames_in = 0;
        self.frames_out = 0;
        self.marks.clear();
        Ok(())
    }

    /// Output frames owed for all input so far.
    fn expected_out(&self) -> u64 {
        let numerator = u128::from(self.frames_in) * u128::from(self.to.get());
        let denominator = u128::from(self.from.get());
        u64::try_from((numerator + denominator / 2) / denominator).unwrap_or(u64::MAX)
    }

    /// Runs one full input chunk, emitting what it produced (minus delay, up to `limit`
    /// total output frames).
    fn run_chunk(
        &mut self,
        pool: &BlockPool,
        out: &mut Vec<AudioBlock>,
        limit: Option<u64>,
    ) -> Result<()> {
        self.resampler
            .process_into_buffer(&self.input, &mut self.output, None)
            .map_err(rubato_error)?;
        for channel in &mut self.input {
            channel.clear();
        }
        let produced = self.output[0].len();
        let skip = self.to_skip.min(produced);
        self.to_skip -= skip;
        let mut frames = produced - skip;
        if let Some(limit) = limit {
            let room = usize::try_from(limit.saturating_sub(self.frames_out)).unwrap_or(usize::MAX);
            frames = frames.min(room);
        }
        let (from, to) = (u128::from(self.from.get()), u128::from(self.to.get()));
        let mut emitted = 0;
        while emitted < frames {
            let first = self.frames_out + emitted as u64;
            // The input frame this output frame comes from.
            let input = u64::try_from(u128::from(first) * from / to).unwrap_or(u64::MAX);
            while self.marks.len() > 1 && self.marks[1].at <= input {
                self.marks.pop_front();
            }
            let mark = self.marks.front().copied().unwrap_or_else(|| InputMark {
                at: 0,
                track: TrackTag::default(),
                pts: MediaPos::zero(self.from),
            });
            // Split where the next run of input (a new track, or a jump) starts.
            let run_end = self.marks.get(1).map_or(u64::MAX, |next| {
                u64::try_from((u128::from(next.at) * to).div_ceil(from)).unwrap_or(u64::MAX)
            });
            let count = usize::try_from(run_end.saturating_sub(first))
                .unwrap_or(usize::MAX)
                .clamp(1, frames - emitted);
            let into_run = u128::from(input - mark.at) * u128::from(mark.pts.rate().get()) / from;
            let pts = mark
                .pts
                .advance(u64::try_from(into_run).unwrap_or(u64::MAX));
            let mut block = pool.block(self.output_spec, count, pts);
            block.set_track(mark.track);
            for (channel, plane) in block.planes_mut().enumerate() {
                plane
                    .copy_from_slice(&self.output[channel][skip + emitted..skip + emitted + count]);
            }
            out.push(block);
            emitted += count;
        }
        self.frames_out += frames as u64;
        Ok(())
    }
}

/// Converts decoded audio to a fixed sample rate.
pub struct Resample {
    to: NonZeroU32,
    state: Option<State>,
    passthrough: bool,
}

impl Resample {
    /// A converter to `to` Hz.
    ///
    /// # Errors
    ///
    /// * If `to` is 0
    pub fn new(to: u32) -> Result<Self> {
        Ok(Self {
            to: NonZeroU32::new(to)
                .ok_or_else(|| PipelineError::new(ErrorKind::Unsupported, "sample rate 0"))?,
            state: None,
            passthrough: true,
        })
    }

    /// A processor converting to `to` Hz.
    ///
    /// # Errors
    ///
    /// * If `to` is 0
    pub fn node(to: u32) -> Result<TransformNode<Self>> {
        Ok(TransformNode::new(Self::new(to)?))
    }
}

impl BlockTransform for Resample {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("resample", PortKind::Pcm, PortKind::Pcm)
            .with_config("to_rate", &self.to)
    }

    fn configure(&mut self, input: &StreamSpec) -> Result<StreamSpec> {
        let from = NonZeroU32::new(input.sample_rate)
            .ok_or_else(|| PipelineError::new(ErrorKind::Unsupported, "sample rate 0"))?;
        let output_spec = StreamSpec {
            sample_rate: self.to.get(),
            ..*input
        };
        if from == self.to {
            self.passthrough = true;
            self.state = None;
            return Ok(output_spec);
        }
        self.passthrough = false;
        let reusable = self.state.as_ref().is_some_and(|state| {
            state.from == from && state.input.len() == usize::from(input.channels.count())
        });
        if reusable {
            if let Some(state) = &mut self.state {
                state.output_spec = output_spec;
            }
            return Ok(output_spec);
        }
        let channels = usize::from(input.channels.count());
        let resampler = new_resampler(from.get(), self.to.get(), channels)?;
        let delay = measure_delay(from.get(), self.to.get())?;
        let output = resampler.output_buffer_allocate();
        self.state = Some(State {
            resampler,
            from,
            to: self.to,
            output_spec,
            input: vec![Vec::with_capacity(CHUNK); channels],
            output,
            delay,
            to_skip: delay,
            frames_in: 0,
            frames_out: 0,
            marks: std::collections::VecDeque::new(),
        });
        Ok(output_spec)
    }

    fn transform(
        &mut self,
        block: AudioBlock,
        pool: &BlockPool,
        out: &mut Vec<AudioBlock>,
    ) -> Result<()> {
        let state = match self.state.as_mut() {
            Some(state) if !self.passthrough => state,
            _ => {
                out.push(block);
                return Ok(());
            }
        };
        // A new run unless this block continues the last one (same track, next position).
        let continues = state.marks.back().is_some_and(|last| {
            last.track == block.track()
                && last.pts.rate() == block.pts().rate()
                && last.pts.frames() + (state.frames_in - last.at) == block.pts().frames()
        });
        if !continues {
            state.marks.push_back(InputMark {
                at: state.frames_in,
                track: block.track(),
                pts: block.pts(),
            });
        }
        let mut offset = 0;
        while offset < block.frames() {
            let room = CHUNK - state.input[0].len();
            let take = room.min(block.frames() - offset);
            for (channel, input) in state.input.iter_mut().enumerate() {
                input.extend_from_slice(&block.plane(channel)[offset..offset + take]);
            }
            offset += take;
            state.frames_in += take as u64;
            if state.input[0].len() == CHUNK {
                state.run_chunk(pool, out, None)?;
            }
        }
        Ok(())
    }

    fn flush(&mut self, pool: &BlockPool, out: &mut Vec<AudioBlock>) -> Result<()> {
        let state = match self.state.as_mut() {
            Some(state) if !self.passthrough => state,
            _ => return Ok(()),
        };
        let expected = state.expected_out();
        let mut rounds = 0;
        while state.frames_out < expected {
            for input in &mut state.input {
                input.resize(CHUNK, 0.0);
            }
            state.run_chunk(pool, out, Some(expected))?;
            rounds += 1;
            if rounds > 64 {
                return Err(PipelineError::new(
                    ErrorKind::Internal,
                    "resampler did not drain",
                ));
            }
        }
        state.reset()
    }

    fn reset(&mut self) {
        if let Some(state) = &mut self.state
            && let Err(error) = state.reset()
        {
            // Rebuilding with an unchanged configuration cannot fail; if it somehow does,
            // fall back to reconfiguring on the next format.
            let _ = error;
            self.state = None;
            self.passthrough = true;
        }
    }

    fn latency_frames(&self) -> u64 {
        self.state
            .as_ref()
            .filter(|_| !self.passthrough)
            .map_or(0, |state| state.input[0].len() as u64)
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline_models::{ChannelLayout, SampleFormat};

    use super::*;

    fn spec(rate: u32) -> StreamSpec {
        StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::S16)
    }

    fn sine_block(rate: u32, start: usize, frames: usize, pool: &BlockPool) -> AudioBlock {
        let rate_nz = NonZeroU32::new(rate).unwrap();
        let mut block = pool.block(spec(rate), frames, MediaPos::new(start as u64, rate_nz));
        for plane in block.planes_mut() {
            for (i, sample) in plane.iter_mut().enumerate() {
                #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
                let t = (start + i) as f64 / f64::from(rate);
                #[allow(clippy::cast_possible_truncation)]
                let value = (0.5 * (std::f64::consts::TAU * 1_000.0 * t).sin()) as f32;
                *sample = value;
            }
        }
        block
    }

    fn run(from: u32, to: u32, frames: usize, block: usize) -> Vec<AudioBlock> {
        let pool = BlockPool::default();
        let mut resample = Resample::new(to).unwrap();
        assert_eq!(resample.configure(&spec(from)).unwrap().sample_rate, to);
        let mut out = vec![];
        let mut start = 0;
        while start < frames {
            let n = block.min(frames - start);
            resample
                .transform(sine_block(from, start, n, &pool), &pool, &mut out)
                .unwrap();
            start += n;
        }
        resample.flush(&pool, &mut out).unwrap();
        out
    }

    #[test]
    fn output_length_is_exact() {
        for (from, to, frames) in [
            (44_100, 48_000, 44_100),
            (48_000, 44_100, 48_000),
            (96_000, 48_000, 12_345),
            (44_100, 96_000, 1_000),
        ] {
            let out = run(from, to, frames, 777);
            let total: usize = out.iter().map(AudioBlock::frames).sum();
            let expected = (frames as u64 * u64::from(to) + u64::from(from) / 2) / u64::from(from);
            assert_eq!(total as u64, expected, "{from} -> {to}");
        }
    }

    #[test]
    fn positions_stay_in_source_time_and_contiguous() {
        let out = run(44_100, 48_000, 44_100, 500);
        let mut emitted = 0u64;
        for block in &out {
            assert_eq!(block.pts().rate().get(), 44_100);
            let expected = MediaPos::new(emitted, NonZeroU32::new(48_000).unwrap())
                .rescale(NonZeroU32::new(44_100).unwrap())
                .frames();
            assert!(
                block.pts().frames().abs_diff(expected) <= 1,
                "{} vs {expected}",
                block.pts().frames()
            );
            emitted += block.frames() as u64;
        }
    }

    #[test]
    fn output_is_aligned_with_input() {
        // A 1 kHz sine at 44.1 kHz resampled to 48 kHz must match a 1 kHz sine generated
        // at 48 kHz (after the edges), so the delay compensation is right.
        let out = run(44_100, 48_000, 44_100, 1_024);
        let samples: Vec<f32> = out.iter().flat_map(|b| b.plane(0).to_vec()).collect();
        for (i, sample) in samples.iter().enumerate().skip(2_000).take(40_000) {
            #[allow(clippy::cast_precision_loss)]
            let t = i as f64 / 48_000.0;
            #[allow(clippy::cast_possible_truncation)]
            let expected = (0.5 * (std::f64::consts::TAU * 1_000.0 * t).sin()) as f32;
            assert!(
                (sample - expected).abs() < 0.01,
                "frame {i}: {sample} vs {expected}"
            );
        }
    }

    #[test]
    fn same_rate_is_passthrough() {
        let pool = BlockPool::default();
        let mut resample = Resample::new(48_000).unwrap();
        resample.configure(&spec(48_000)).unwrap();
        let mut out = vec![];
        resample
            .transform(sine_block(48_000, 0, 100, &pool), &pool, &mut out)
            .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].frames(), 100);
        assert_eq!(resample.latency_frames(), 0);
    }

    #[test]
    fn reset_starts_a_fresh_stream() {
        let pool = BlockPool::default();
        let mut resample = Resample::new(48_000).unwrap();
        resample.configure(&spec(44_100)).unwrap();
        let mut out = vec![];
        resample
            .transform(sine_block(44_100, 0, 3_000, &pool), &pool, &mut out)
            .unwrap();
        resample.reset();
        out.clear();
        resample
            .transform(sine_block(44_100, 22_050, 4_410, &pool), &pool, &mut out)
            .unwrap();
        resample.flush(&pool, &mut out).unwrap();
        assert_eq!(out[0].pts().frames(), 22_050);
        assert_eq!(out.iter().map(AudioBlock::frames).sum::<usize>(), 4_800);
    }

    #[test]
    fn output_keeps_each_tracks_tag_and_position_across_a_boundary() {
        let pool = BlockPool::default();
        let mut resample = Resample::new(48_000).unwrap();
        resample.configure(&spec(44_100)).unwrap();
        let mut out = vec![];
        // Track 1 for 0.1 s from its start, then track 2 from its start.
        for (track, start) in [
            (1, 0),
            (1, 1_470),
            (1, 2_940),
            (2, 0),
            (2, 1_470),
            (2, 2_940),
        ] {
            let mut block = sine_block(44_100, start, 1_470, &pool);
            block.set_track(TrackTag(track));
            resample.transform(block, &pool, &mut out).unwrap();
        }
        resample.flush(&pool, &mut out).unwrap();

        let frames_of = |track| -> usize {
            out.iter()
                .filter(|block| block.track() == TrackTag(track))
                .map(AudioBlock::frames)
                .sum()
        };
        // 4410 frames each at 44.1 kHz are 4800 at 48 kHz.
        assert!(frames_of(1).abs_diff(4_800) <= 1, "{}", frames_of(1));
        assert!(frames_of(2).abs_diff(4_800) <= 1, "{}", frames_of(2));
        // Track 1 entirely before track 2, and track 2 starts again at 0.
        let first_two = out
            .iter()
            .position(|block| block.track() == TrackTag(2))
            .unwrap();
        assert!(
            out[first_two..]
                .iter()
                .all(|block| block.track() == TrackTag(2))
        );
        assert!(
            out[first_two].pts().frames() <= 1,
            "{:?}",
            out[first_two].pts()
        );
        // Positions stay in each track's source time and keep increasing within it.
        for pair in out[..first_two]
            .windows(2)
            .chain(out[first_two..].windows(2))
        {
            assert!(pair[1].pts().frames() > pair[0].pts().frames());
        }
    }
}
