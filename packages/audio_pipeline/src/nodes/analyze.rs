//! Analyzers: pass audio through unchanged while measuring it.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use moosicbox_audio_pipeline_models::{NodeDescriptor, PortKind};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use crate::{
    error::Result,
    item::{Data, FormatInfo, StreamEvent},
    node::{Negotiated, Processor, pcm_spec},
    segment::{Emitter, processor_descriptor},
};

/// Channels a [`Meter`] reports.
pub const METER_CHANNELS: usize = 8;

/// The latest levels a [`Meter`] measured, readable from any thread without locking.
#[derive(Debug, Clone, Default)]
pub struct MeterHandle {
    inner: Arc<MeterLevels>,
}

#[derive(Debug, Default)]
struct MeterLevels {
    peak: [AtomicU32; METER_CHANNELS],
    rms: [AtomicU32; METER_CHANNELS],
    channels: AtomicU32,
    blocks: AtomicU64,
}

/// One channel's level over the latest block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    /// Largest absolute sample (1.0 = full scale).
    pub peak: f32,
    /// Root mean square.
    pub rms: f32,
}

impl MeterHandle {
    /// Each channel's level over the latest block (up to [`METER_CHANNELS`] channels).
    #[must_use]
    pub fn levels(&self) -> Vec<Level> {
        let channels = self.inner.channels.load(Ordering::Relaxed) as usize;
        (0..channels.min(METER_CHANNELS))
            .map(|channel| Level {
                peak: f32::from_bits(self.inner.peak[channel].load(Ordering::Relaxed)),
                rms: f32::from_bits(self.inner.rms[channel].load(Ordering::Relaxed)),
            })
            .collect()
    }

    /// Blocks measured so far.
    #[must_use]
    pub fn blocks(&self) -> u64 {
        self.inner.blocks.load(Ordering::Relaxed)
    }
}

/// Measures each block's per-channel peak and RMS level.
#[derive(Debug, Default)]
pub struct Meter {
    handle: MeterHandle,
}

impl Meter {
    /// A meter and the handle reading it.
    #[must_use]
    pub fn new() -> (Self, MeterHandle) {
        let meter = Self::default();
        let handle = meter.handle.clone();
        (meter, handle)
    }
}

impl Processor for Meter {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("meter", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        pcm_spec(input)?;
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        if let Data::Pcm(block) = &data
            && !block.is_empty()
        {
            let levels = &self.handle.inner;
            for (channel, plane) in block.planes().enumerate().take(METER_CHANNELS) {
                let (peak, sum) = plane.iter().fold((0.0f32, 0.0f64), |(peak, sum), sample| {
                    (
                        peak.max(sample.abs()),
                        f64::from(*sample).mul_add(f64::from(*sample), sum),
                    )
                });
                #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
                let rms = (sum / plane.len() as f64).sqrt() as f32;
                levels.peak[channel].store(peak.to_bits(), Ordering::Relaxed);
                levels.rms[channel].store(rms.to_bits(), Ordering::Relaxed);
            }
            levels.channels.store(
                u32::try_from(block.channels()).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
            levels.blocks.fetch_add(1, Ordering::Relaxed);
        }
        out.emit(data)
    }
}

/// How a [`WaveformAnalyzer`] sizes its buckets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Buckets {
    /// About this many buckets over the track (needs the track's duration; falls back to
    /// 10 ms buckets when it is unknown).
    Count(usize),
    /// Buckets of this many frames.
    Frames(usize),
}

#[derive(Debug, Default)]
struct WaveformState {
    peaks: Vec<f32>,
    complete: bool,
}

/// The peaks a [`WaveformAnalyzer`] has produced.
#[derive(Debug, Clone, Default)]
pub struct WaveformHandle {
    state: Arc<Mutex<WaveformState>>,
}

impl WaveformHandle {
    /// The peaks so far: one value per bucket, the largest absolute sample across all
    /// channels (1.0 = full scale).
    #[must_use]
    pub fn peaks(&self) -> Vec<f32> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .peaks
            .clone()
    }

    /// Whether the end of stream was reached (the last partial bucket is included).
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .complete
    }
}

/// Summarizes audio as a waveform: the peak level of each bucket of frames.
///
/// Every frame counts exactly once, whatever the block sizes (the legacy `visualize` sized
/// its output by buffer capacity instead of frames, K20).
#[derive(Debug)]
pub struct WaveformAnalyzer {
    buckets: Buckets,
    frames_per_bucket: usize,
    current_peak: f32,
    current_frames: usize,
    handle: WaveformHandle,
}

impl WaveformAnalyzer {
    /// An analyzer and the handle reading its peaks.
    #[must_use]
    pub fn new(buckets: Buckets) -> (Self, WaveformHandle) {
        let handle = WaveformHandle::default();
        (
            Self {
                buckets,
                frames_per_bucket: match buckets {
                    Buckets::Frames(frames) => frames.max(1),
                    Buckets::Count(_) => 0,
                },
                current_peak: 0.0,
                current_frames: 0,
                handle: handle.clone(),
            },
            handle,
        )
    }

    fn push_bucket(&mut self) {
        let peak = self.current_peak;
        self.handle
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .peaks
            .push(peak);
        self.current_peak = 0.0;
        self.current_frames = 0;
    }
}

impl Processor for WaveformAnalyzer {
    fn descriptor(&self) -> NodeDescriptor {
        let descriptor = processor_descriptor("waveform", PortKind::Pcm, PortKind::Pcm);
        match self.buckets {
            Buckets::Count(count) => descriptor.with_config("buckets", &count),
            Buckets::Frames(frames) => descriptor.with_config("frames_per_bucket", &frames),
        }
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        if self.frames_per_bucket == 0 {
            // Until the track's duration is known: 10 ms buckets.
            self.frames_per_bucket = (spec.sample_rate as usize / 100).max(1);
        }
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        if let Data::Pcm(block) = &data {
            let mut offset = 0;
            while offset < block.frames() {
                let take =
                    (self.frames_per_bucket - self.current_frames).min(block.frames() - offset);
                for plane in block.planes() {
                    for sample in &plane[offset..offset + take] {
                        self.current_peak = self.current_peak.max(sample.abs());
                    }
                }
                offset += take;
                self.current_frames += take;
                if self.current_frames == self.frames_per_bucket {
                    self.push_bucket();
                }
            }
        }
        out.emit(data)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        match event {
            StreamEvent::Track(track) => {
                if let (Buckets::Count(count), Some(duration)) = (self.buckets, track.duration) {
                    let frames = usize::try_from(duration.frames()).unwrap_or(usize::MAX);
                    self.frames_per_bucket = frames.div_ceil(count.max(1)).max(1);
                }
            }
            StreamEvent::EndOfStream => {
                if self.current_frames > 0 {
                    self.push_bucket();
                }
                self.handle
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .complete = true;
            }
            StreamEvent::Discontinuity { .. } => {
                let mut state = self
                    .handle
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                state.peaks.clear();
                state.complete = false;
                drop(state);
                self.current_peak = 0.0;
                self.current_frames = 0;
            }
            StreamEvent::Format(_) => {}
        }
        out.emit_event(event.clone())
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline_models::{ChannelLayout, PortKind, SampleFormat, StreamSpec};

    use super::*;
    use crate::{
        Chain,
        nodes::{MemorySource, NullSink},
    };

    fn source(left: Vec<f32>, right: Vec<f32>, block: usize) -> MemorySource {
        MemorySource::new(
            StreamSpec::new(1_000, ChannelLayout::Stereo, SampleFormat::F32),
            vec![left, right],
        )
        .unwrap()
        .with_block_frames(block)
    }

    #[test]
    fn meter_reports_per_channel_peak_and_rms() {
        let mut chain = Chain::new(source(
            vec![0.5, -0.5, 0.5, -0.5],
            vec![0.0, 0.0, 0.0, 1.0],
            4,
        ));
        let (meter, levels) = Meter::new();
        chain.push(meter);
        chain
            .into_segment(NullSink::new(PortKind::Pcm))
            .unwrap()
            .run_to_end()
            .unwrap();
        let levels = levels.levels();
        assert_eq!(levels.len(), 2);
        assert!((levels[0].peak - 0.5).abs() < f32::EPSILON);
        assert!((levels[0].rms - 0.5).abs() < 1e-6);
        assert!((levels[1].peak - 1.0).abs() < f32::EPSILON);
        assert!((levels[1].rms - 0.5).abs() < 1e-6);
    }

    #[test]
    fn waveform_buckets_cover_every_frame_regardless_of_block_size() {
        // 1000 frames over 10 buckets of 100 (the duration comes from the source's track
        // event); bucket i peaks at i / 10 on the right channel.
        let left = vec![0.0; 1_000];
        #[allow(clippy::cast_precision_loss)]
        let right: Vec<f32> = (0..1_000).map(|i| (i / 100) as f32 / 10.0).collect();
        for block in [7, 100, 333, 1_000] {
            let mut chain = Chain::new(source(left.clone(), right.clone(), block));
            let (waveform, peaks) = WaveformAnalyzer::new(Buckets::Count(10));
            chain.push(waveform);
            chain
                .into_segment(NullSink::new(PortKind::Pcm))
                .unwrap()
                .run_to_end()
                .unwrap();
            assert!(peaks.is_complete());
            let expected: Vec<f32> = (0..10u8).map(|i| f32::from(i) / 10.0).collect();
            assert_eq!(peaks.peaks(), expected, "block size {block}");
        }
    }

    #[test]
    fn waveform_includes_the_last_partial_bucket() {
        let mut chain = Chain::new(source(vec![0.1; 250], vec![0.2; 250], 64));
        let (waveform, peaks) = WaveformAnalyzer::new(Buckets::Frames(100));
        chain.push(waveform);
        chain
            .into_segment(NullSink::new(PortKind::Pcm))
            .unwrap()
            .run_to_end()
            .unwrap();
        assert_eq!(peaks.peaks(), vec![0.2, 0.2, 0.2]);
    }
}
