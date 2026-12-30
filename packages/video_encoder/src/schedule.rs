//! Where keyframes go, and when packets are decoded and shown.

use std::collections::VecDeque;

use moosicbox_video_pipeline_models::{
    EncoderSettings, KeyframePolicy, Rational, Rounding, Timestamp,
};

use crate::{EncodeError, InputFrame};

/// Decides which frames are keyframes: the first, those asked for, and the longest interval's.
///
/// Backends follow it and never choose one themselves, so
/// segments of different runs and rungs begin on the same frames.
#[derive(Debug, Clone)]
pub struct KeySchedule {
    max_interval: u32,
    /// Frames since the last keyframe, itself included; 0 before the first frame.
    since: u32,
}

impl KeySchedule {
    /// A schedule following `policy`.
    #[must_use]
    pub const fn new(policy: &KeyframePolicy) -> Self {
        Self {
            max_interval: policy.max_interval.get(),
            since: 0,
        }
    }

    /// Whether the next frame is a keyframe, given whether one is asked for.
    pub const fn next(&mut self, force: bool) -> bool {
        let key = force || self.since == 0 || self.since >= self.max_interval;
        self.since = if key { 1 } else { self.since + 1 };
        key
    }
}

/// The times of one packet, in the settings' time base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketTimes {
    /// When it is shown.
    pub pts: Timestamp,
    /// When it is decoded.
    pub dts: Timestamp,
    /// How long it is shown.
    pub duration: Timestamp,
}

#[derive(Debug, Clone, Copy)]
struct Arrival {
    index: u64,
    pts: i64,
    duration: i64,
}

/// Carries timestamps from frames to packets.
///
/// Packets leave in decoding order. The n-th packet is decoded when the n-th frame was shown,
/// less one frame when B-frames reorder, which is what a B-frame that nothing refers to needs.
/// A packet's times depend only on the frames, so a run started at a later segment gives the
/// same ones.
#[derive(Debug, Clone)]
pub struct Timeline {
    base: Rational,
    /// Ticks from decoding to showing.
    delay: i64,
    next: u64,
    last_pts: Option<i64>,
    /// Frames whose packets have not left, in display order.
    waiting: VecDeque<Arrival>,
    /// The presentation times that the next packets are decoded by.
    slots: VecDeque<i64>,
}

impl Timeline {
    /// The timeline of an encoder opened with `settings` that codes `b_frames` B-frames in a
    /// row, none of them referred to.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Frame`] if one frame is longer than a timestamp holds
    pub fn new(settings: &EncoderSettings, b_frames: u8) -> Result<Self, EncodeError> {
        let delay = if b_frames == 0 {
            0
        } else {
            Timestamp::new(1, settings.frame_rate.inverse())
                .rescale_with(settings.time_base, Rounding::Up)
                .ok_or_else(|| EncodeError::Frame("the frame rate is out of range".into()))?
                .ticks()
        };
        Ok(Self {
            base: settings.time_base,
            delay,
            next: 0,
            last_pts: None,
            waiting: VecDeque::new(),
            slots: VecDeque::new(),
        })
    }

    /// Notes the next frame and returns its index, counted from 0.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Frame`] if its time does not fit the time base or is not after the
    ///   frame before
    pub fn push(&mut self, frame: &InputFrame<'_>) -> Result<u64, EncodeError> {
        let ticks = |time: Timestamp| {
            time.rescale(self.base)
                .map(Timestamp::ticks)
                .ok_or_else(|| EncodeError::Frame(format!("time {time:?} is out of range")))
        };
        let (pts, duration) = (ticks(frame.pts())?, ticks(frame.duration())?);
        if let Some(last) = self.last_pts.filter(|&last| pts <= last) {
            return Err(EncodeError::Frame(format!(
                "its time {pts} does not follow {last}"
            )));
        }
        let index = self.next;
        self.next += 1;
        self.last_pts = Some(pts);
        self.slots.push_back(pts);
        self.waiting.push_back(Arrival {
            index,
            pts,
            duration,
        });
        Ok(index)
    }

    /// The times of the next packet, which holds frame `index`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if no such frame waits for its packet
    pub fn take(&mut self, index: u64) -> Result<PacketTimes, EncodeError> {
        let arrival = self
            .waiting
            .iter()
            .position(|arrival| arrival.index == index)
            .and_then(|position| self.waiting.remove(position));
        let (Some(arrival), Some(slot)) = (arrival, self.slots.pop_front()) else {
            return Err(EncodeError::Backend(format!(
                "it returned frame {index}, which it was not given or returned before"
            )));
        };
        let time = |ticks| Timestamp::new(ticks, self.base);
        Ok(PacketTimes {
            pts: time(arrival.pts),
            dts: time(slot.saturating_sub(self.delay).min(arrival.pts)),
            duration: time(arrival.duration),
        })
    }

    /// Frames whose packets have not left yet.
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use moosicbox_video_pipeline_models::{
        EncoderSpeed, FrameSpec, PixelFormat, RateControl, VideoCodec,
    };
    use pretty_assertions::assert_eq;

    use crate::Plane;

    use super::*;

    fn policy(max_interval: u32) -> KeyframePolicy {
        KeyframePolicy {
            max_interval: NonZeroU32::new(max_interval).unwrap(),
            closed_gop: true,
            scene_cut: false,
            b_frames: 0,
        }
    }

    fn settings() -> EncoderSettings {
        EncoderSettings {
            codec: VideoCodec::H264,
            frame: FrameSpec::new(PixelFormat::Nv12, 2, 2).unwrap(),
            frame_rate: Rational::new(24_000, 1_001).unwrap(),
            time_base: Rational::MPEG_CLOCK,
            profile: None,
            level: None,
            rate_control: RateControl::ConstantQuality {
                level: 20,
                max_kbps: None,
            },
            buffer_kbits: None,
            keyframes: policy(48),
            speed: EncoderSpeed::Balanced,
        }
    }

    fn frame(index: i64) -> InputFrame<'static> {
        let settings = settings();
        let base = settings.frame_rate.inverse();
        InputFrame::new(
            settings.frame,
            &[
                Plane {
                    data: &[0; 4],
                    stride: 2,
                },
                Plane {
                    data: &[0; 2],
                    stride: 2,
                },
            ],
            Timestamp::new(index, base),
            Timestamp::new(1, base),
        )
        .unwrap()
    }

    #[test]
    fn keyframes_come_first_on_request_and_at_the_interval() {
        let mut schedule = KeySchedule::new(&policy(4));
        let keys: Vec<_> = (0..12)
            .filter(|index| schedule.next(matches!(index, 2 | 3)))
            .collect();
        assert_eq!(keys, [0, 2, 3, 7, 11]);
    }

    fn times(first: i64, order: &[u64], b_frames: u8) -> Vec<(i64, i64)> {
        let mut timeline = Timeline::new(&settings(), b_frames).unwrap();
        for index in 0..order.len() {
            timeline
                .push(&frame(first + i64::try_from(index).unwrap()))
                .unwrap();
        }
        let times = order
            .iter()
            .map(|&index| timeline.take(index).unwrap())
            .map(|times| (times.pts.ticks(), times.dts.ticks()))
            .collect();
        assert_eq!(timeline.waiting(), 0);
        times
    }

    #[test]
    fn decoding_times_increase_and_precede_presentation() {
        for times in [
            times(0, &[0, 1, 2, 3, 4], 0),
            times(0, &[0, 3, 1, 2, 4], 2),
            times(100, &[0, 4, 1, 2, 3, 6, 5], 3),
        ] {
            assert!(
                times.windows(2).all(|pair| pair[0].1 < pair[1].1),
                "{times:?}"
            );
            assert!(times.iter().all(|(pts, dts)| dts <= pts), "{times:?}");
        }
    }

    #[test]
    fn a_run_started_later_gives_the_same_times() {
        let whole = times(0, &[0, 3, 1, 2, 4, 7, 5, 6], 2);
        assert_eq!(times(4, &[0, 3, 1, 2], 2), whole[4..]);
    }

    #[test]
    fn times_that_do_not_advance_and_unknown_frames_are_errors() {
        let mut timeline = Timeline::new(&settings(), 0).unwrap();
        timeline.push(&frame(1)).unwrap();
        assert!(matches!(
            timeline.push(&frame(1)),
            Err(EncodeError::Frame(_))
        ));
        assert!(timeline.take(0).is_ok());
        assert!(matches!(timeline.take(0), Err(EncodeError::Backend(_))));
    }
}
