//! Where decoded sound belongs.
//!
//! Containers round packets' times, Matroska usually to milliseconds. Taken as they are, they
//! would tear the sound at every packet; and counting on from a segment's first packet would
//! shift the segment by the rounding of that one, which is a click at each boundary. So the
//! packets of a segment vote on where its sound starts, and the result is moved to where
//! counting from the title's first packet puts it, if that is no further than rounding goes.

use std::{num::NonZeroU32, ops::Range, time::Duration};

use moosicbox_audio_pipeline::{AudioBlock, ErrorKind, PipelineError, Result, models::MediaPos};
use moosicbox_video_pipeline::models::{Rational, Timestamp};

/// A track's sample clock.
pub struct Clock {
    rate: NonZeroU32,
    /// Where the track's first packet is.
    first: i64,
    /// What to take off positions.
    delay: i64,
}

fn unfit() -> PipelineError {
    PipelineError::new(
        ErrorKind::Unsupported,
        "a time does not fit the sample rate",
    )
}

impl Clock {
    /// The clock of a track of `rate` samples a second.
    ///
    /// # Errors
    ///
    /// * If 1/25 s is not a whole number of samples, or times do not fit
    pub fn new(rate: u32, first: Option<Timestamp>, delay: Duration) -> Result<Self> {
        let rate = NonZeroU32::new(rate)
            .filter(|x| x.get() % 25 == 0)
            .ok_or_else(|| {
                PipelineError::new(ErrorKind::Unsupported, format!("sound at {rate} Hz"))
            })?;
        let first = match first {
            Some(first) => first
                .rescale(Rational::per_second(rate.get()))
                .ok_or_else(unfit)?
                .ticks(),
            None => 0,
        };
        Ok(Self {
            rate,
            first,
            delay: i64::try_from(MediaPos::from_duration(delay, rate).frames())
                .map_err(|_| unfit())?,
        })
    }

    /// The position of each of `pieces`, given as the position their packet has and their
    /// length.
    fn place(&self, pieces: &[(i64, i64)]) -> Vec<i64> {
        let rate = i64::from(self.rate.get());
        // More than rounding, and longer than any gap that is better closed than heard.
        let jump = rate / 100;
        let rounding = rate / 1_000 + 1;
        let mut placed = Vec::with_capacity(pieces.len());
        while let Some(rest) = pieces.get(placed.len()..).filter(|x| !x.is_empty()) {
            let anchor = rest[0].0;
            let mut offsets = vec![];
            let mut length = 0;
            let mut count = 0;
            let mut last = None;
            for (at, frames) in rest {
                // Packets of a lace may repeat the time of the first.
                if last != Some(*at) {
                    let offset = at - length;
                    if (offset - anchor).abs() > jump {
                        break;
                    }
                    offsets.push(offset);
                    last = Some(*at);
                }
                length += frames;
                count += 1;
            }
            let run = &rest[..count];
            offsets.sort_unstable();
            let mut start = offsets[offsets.len() / 2];
            // The last one may have been trimmed.
            let (frames, whole) = (run[0].1, &run[..count - 1]);
            if frames > 0 && whole.iter().all(|x| x.1 == frames) {
                let steps = (start - self.first + frames / 2).div_euclid(frames);
                let exact = self.first + steps * frames;
                if (exact - start).abs() <= rounding {
                    start = exact;
                }
            }
            for (_, frames) in run {
                placed.push(start);
                start += frames;
            }
        }
        placed
    }
}

/// The sound of `blocks` between two instants, in 1/25 s, as one plane per channel. Where there
/// is none it is silent.
///
/// # Errors
///
/// * If the sample rate changes
pub fn arrange(
    blocks: &[AudioBlock],
    clock: &Clock,
    steps: Range<i64>,
    channels: usize,
) -> Result<Vec<Vec<f32>>> {
    if blocks
        .iter()
        .any(|x| x.spec().sample_rate != clock.rate.get())
    {
        return Err(PipelineError::new(
            ErrorKind::Unsupported,
            "the sample rate changes within a segment",
        ));
    }
    let pieces = blocks
        .iter()
        .map(|block| {
            let at = i64::try_from(block.pts().rescale(clock.rate).frames());
            Some((at.ok()?, i64::try_from(block.frames()).ok()?))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(unfit)?;
    let step = i64::from(clock.rate.get() / 25);
    let start = steps.start * step;
    let length = usize::try_from(steps.end * step - start).map_err(|_| unfit())?;
    let mut planes = vec![vec![0.0; length]; channels];
    for (block, at) in blocks.iter().zip(clock.place(&pieces)) {
        let at = at - clock.delay - start;
        // What is cut off the block, and where the rest goes.
        let cut = usize::try_from(-at).unwrap_or(0).min(block.frames());
        let at = usize::try_from(at).unwrap_or(0).min(length);
        let frames = (block.frames() - cut).min(length - at);
        for (plane, source) in planes.iter_mut().zip(block.planes()) {
            plane[at..at + frames].copy_from_slice(&source[cut..cut + frames]);
        }
    }
    Ok(planes)
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline::models::{ChannelLayout, SampleFormat, StreamSpec};
    use pretty_assertions::assert_eq;

    use super::*;

    fn clock(rate: u32, first_millis: i64) -> Clock {
        let first = Timestamp::new(first_millis, Rational::MILLISECONDS);
        Clock::new(rate, Some(first), Duration::ZERO).unwrap()
    }

    /// Packets `range` of `frames` samples each, at times rounded to milliseconds.
    fn rounded(rate: i64, frames: i64, range: Range<i64>) -> Vec<(i64, i64)> {
        range
            .map(|k| {
                let millis = (k * frames * 1_000 + rate / 2) / rate;
                ((millis * rate + 500) / 1_000, frames)
            })
            .collect()
    }

    #[test]
    fn rounded_times_are_made_exact_from_any_packet_on() {
        for (rate, frames) in [
            (48_000, 1_536),
            (44_100, 1_152),
            (44_100, 1_024),
            (48_000, 80),
        ] {
            let clock = clock(u32::try_from(rate).unwrap(), 0);
            for start in [0, 1, 7, 1_000, 123_456] {
                let placed = clock.place(&rounded(rate, frames, start..start + 200));
                let exact: Vec<_> = (start..start + 200).map(|k| k * frames).collect();
                assert_eq!(placed, exact, "{rate} Hz, {frames} from {start}");
            }
        }
    }

    #[test]
    fn a_shift_that_is_not_rounding_stays() {
        // 10 ms off the grid of 32 ms.
        let shifted: Vec<_> = rounded(48_000, 1_536, 100..200)
            .into_iter()
            .map(|(at, frames)| (at + 480, frames))
            .collect();
        assert_eq!(clock(48_000, 0).place(&shifted)[0], 100 * 1_536 + 480);
    }

    #[test]
    fn gaps_and_repeats_start_anew_and_repeated_times_go_on() {
        let clock = clock(48_000, 0);
        let packet = |k: i64| (k * 1_536, 1_536);
        // Packet 3 is missing.
        assert_eq!(
            clock.place(&[packet(1), packet(2), packet(4)]),
            [1_536, 3_072, 6_144]
        );
        // A lace of three with the time of its first, then the next.
        assert_eq!(
            clock.place(&[packet(1), packet(1), packet(1), packet(4)]),
            [1_536, 3_072, 4_608, 6_144]
        );
        assert_eq!(clock.place(&[]), [0i64; 0]);
    }

    #[test]
    fn sound_is_cut_to_the_window_and_the_rest_is_silent() {
        let rate = NonZeroU32::new(100).unwrap();
        let block = |at: u64, values: &[f32]| {
            let spec = StreamSpec::new(100, ChannelLayout::Mono, SampleFormat::F32);
            AudioBlock::from_planes(spec, &[values.to_vec()], MediaPos::new(at, rate))
        };
        let blocks = [
            block(0, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
            block(10, &[7.0, 8.0, 9.0, 10.0, 11.0, 12.0]),
            block(40, &[13.0]),
        ];
        // Four samples a step.
        let planes = arrange(&blocks, &clock(100, 0), 1..3, 1).unwrap();
        assert_eq!(planes, [[5.0, 6.0, 0.0, 0.0, 0.0, 0.0, 7.0, 8.0]]);
        let early = arrange(&blocks, &clock(100, 0), -1..1, 1).unwrap();
        assert_eq!(early, [[0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0]]);
        // A codec delay of 40 ms moves everything four samples ahead.
        let delayed = Clock::new(100, None, Duration::from_millis(40)).unwrap();
        let planes = arrange(&blocks, &delayed, 0..1, 1).unwrap();
        assert_eq!(planes, [[5.0, 6.0, 0.0, 0.0]]);
    }

    #[test]
    fn rates_that_change_or_do_not_divide_are_refused() {
        assert!(Clock::new(44_101, None, Duration::ZERO).is_err());
        assert!(Clock::new(0, None, Duration::ZERO).is_err());
        let spec = StreamSpec::new(48_000, ChannelLayout::Mono, SampleFormat::F32);
        let at = MediaPos::zero(NonZeroU32::new(48_000).unwrap());
        let block = AudioBlock::from_planes(spec, &[vec![0.0]], at);
        assert!(arrange(&[block], &clock(44_100, 0), 0..1, 1).is_err());
    }
}
