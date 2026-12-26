//! Analyzers: pass audio through unchanged while measuring it.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use moosicbox_audio_pipeline_models::{NodeDescriptor, PortKind};
use moosicbox_fft::{Complex, FftError, RealFft, Window, spectrum as fft_spectrum};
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
            StreamEvent::Format(_) | StreamEvent::Retract { .. } => {}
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

/// Per channel peak and RMS levels of `block`.
#[must_use]
pub fn block_levels(
    block: &crate::AudioBlock,
) -> Vec<moosicbox_audio_pipeline_models::ChannelLevel> {
    block
        .planes()
        .map(|plane| {
            let (peak, sum) = plane.iter().fold((0.0f32, 0.0f64), |(peak, sum), sample| {
                (
                    peak.max(sample.abs()),
                    f64::from(*sample).mul_add(f64::from(*sample), sum),
                )
            });
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            let rms = if plane.is_empty() {
                0.0
            } else {
                (sum / plane.len() as f64).sqrt() as f32
            };
            moosicbox_audio_pipeline_models::ChannelLevel { peak, rms }
        })
        .collect()
}

/// The lowest frequency a [`spectrum`] band starts at.
pub const SPECTRUM_MIN_HZ: f64 = 20.0;
/// The level a [`spectrum`] magnitude of 0.0 stands for, in dBFS.
pub const SPECTRUM_FLOOR_DB: f64 = -90.0;

/// The magnitude spectrum of `samples` (mono, at `rate`) in `bands` bands.
///
/// The bands are logarithmically spaced from [`SPECTRUM_MIN_HZ`] to the Nyquist frequency,
/// each 0.0 (at or below [`SPECTRUM_FLOOR_DB`]) to 1.0 (a full scale sine), measured
/// through a Hann window over the last power of two samples (at most 4096).
#[must_use]
pub fn spectrum(samples: &[f32], rate: u32, bands: usize) -> Vec<f32> {
    let mut out = vec![0.0; bands];
    if samples.len() < 16 || bands == 0 || rate == 0 {
        return out;
    }
    let n = (samples.len().min(4096) + 1).next_power_of_two() / 2;
    // n is an even power of two, which a real FFT always accepts.
    let Ok(magnitudes) = hann_magnitudes(&samples[samples.len() - n..]) else {
        return out;
    };
    // A full scale sine's bin reaches n/2 times the window's coherent gain.
    #[allow(clippy::cast_precision_loss)]
    let full_scale = n as f64 * Window::Hann.coherent_gain() / 2.0;
    let nyquist = f64::from(rate) / 2.0;
    let hz_per_bin = fft_spectrum::bin_frequency(1, n, f64::from(rate));
    let ratio = (nyquist / SPECTRUM_MIN_HZ).max(1.0);
    for (band, slot) in out.iter_mut().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let (lo, hi) = (
            SPECTRUM_MIN_HZ * ratio.powf(band as f64 / bands as f64),
            SPECTRUM_MIN_HZ * ratio.powf((band + 1) as f64 / bands as f64),
        );
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (first, last) = (
            ((lo / hz_per_bin).floor() as usize).max(1),
            ((hi / hz_per_bin).ceil() as usize).min(n / 2),
        );
        let peak = magnitudes[first..last.max(first + 1).min(n / 2 + 1)]
            .iter()
            .copied()
            .fold(0.0f64, f64::max);
        let db = 20.0 * (peak / full_scale).max(1e-12).log10();
        #[allow(clippy::cast_possible_truncation)]
        let level = ((db - SPECTRUM_FLOOR_DB) / -SPECTRUM_FLOOR_DB).clamp(0.0, 1.0) as f32;
        *slot = level;
    }
    out
}

/// The magnitudes of the non-negative-frequency bins of `samples` through a Hann window.
fn hann_magnitudes(samples: &[f32]) -> Result<Vec<f64>, FftError> {
    let mut signal: Vec<f64> = samples.iter().copied().map(f64::from).collect();
    Window::Hann.apply(&mut signal);
    let fft = RealFft::new(signal.len())?;
    let mut bins = vec![Complex::ZERO; fft.spectrum_len()];
    fft.forward(&signal, &mut bins)?;
    Ok(fft_spectrum::magnitudes(&bins))
}

#[cfg(test)]
mod spectrum_tests {
    use super::*;

    #[test]
    fn a_sine_peaks_in_its_band() {
        let rate = 48_000;
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let sine: Vec<f32> = (0..4096)
            .map(|i| {
                (std::f64::consts::TAU * 1_000.0 * f64::from(i) / f64::from(rate)).sin() as f32
            })
            .collect();
        let bands = spectrum(&sine, rate, 32);
        let loudest = bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        // 1 kHz on a log scale from 20 Hz to 24 kHz: band 32 * ln(50) / ln(1200).
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let expected = (32.0 * 50f64.ln() / 1_200f64.ln()).floor() as usize;
        assert!(
            loudest.abs_diff(expected) <= 1,
            "{loudest} vs {expected}: {bands:?}"
        );
        assert!(bands[loudest] > 0.95, "{bands:?}");
        assert!(bands[2] < 0.3, "{bands:?}");
        assert!(
            spectrum(&[0.0; 1024], rate, 8)
                .iter()
                .all(|band| *band == 0.0)
        );
    }

    /// The spectrum as computed before `moosicbox_fft`: the same bands over a hand-written
    /// radix-2 complex FFT, kept to check the switch changed nothing.
    fn legacy_spectrum(samples: &[f32], rate: u32, bands: usize) -> Vec<f32> {
        let mut out = vec![0.0; bands];
        if samples.len() < 16 || bands == 0 || rate == 0 {
            return out;
        }
        let n = (samples.len().min(4096) + 1).next_power_of_two() / 2;
        let samples = &samples[samples.len() - n..];
        #[allow(clippy::cast_precision_loss)]
        let window = |i: usize| {
            let x = std::f64::consts::TAU * i as f64 / n as f64;
            (-0.5f64).mul_add(x.cos(), 0.5)
        };
        let mut re: Vec<f64> = samples
            .iter()
            .enumerate()
            .map(|(i, sample)| f64::from(*sample) * window(i))
            .collect();
        let mut im = vec![0.0; n];
        legacy_fft(&mut re, &mut im);
        #[allow(clippy::cast_precision_loss)]
        let full_scale = n as f64 / 4.0;
        let nyquist = f64::from(rate) / 2.0;
        #[allow(clippy::cast_precision_loss)]
        let hz_per_bin = f64::from(rate) / n as f64;
        let ratio = (nyquist / SPECTRUM_MIN_HZ).max(1.0);
        for (band, slot) in out.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let (lo, hi) = (
                SPECTRUM_MIN_HZ * ratio.powf(band as f64 / bands as f64),
                SPECTRUM_MIN_HZ * ratio.powf((band + 1) as f64 / bands as f64),
            );
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let (first, last) = (
                ((lo / hz_per_bin).floor() as usize).max(1),
                ((hi / hz_per_bin).ceil() as usize).min(n / 2),
            );
            let peak = (first..last.max(first + 1).min(n / 2 + 1))
                .map(|bin| re[bin].hypot(im[bin]))
                .fold(0.0f64, f64::max);
            let db = 20.0 * (peak / full_scale).max(1e-12).log10();
            #[allow(clippy::cast_possible_truncation)]
            let level = ((db - SPECTRUM_FLOOR_DB) / -SPECTRUM_FLOOR_DB).clamp(0.0, 1.0) as f32;
            *slot = level;
        }
        out
    }

    fn legacy_fft(re: &mut [f64], im: &mut [f64]) {
        let n = re.len();
        let mut j = 0;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            #[allow(clippy::cast_precision_loss)]
            let angle = -std::f64::consts::TAU / len as f64;
            let (w_im, w_re) = angle.sin_cos();
            for start in (0..n).step_by(len) {
                let (mut cur_re, mut cur_im) = (1.0f64, 0.0f64);
                for k in 0..len / 2 {
                    let (a, b) = (start + k, start + k + len / 2);
                    let t_re = re[b].mul_add(cur_re, -(im[b] * cur_im));
                    let t_im = re[b].mul_add(cur_im, im[b] * cur_re);
                    re[b] = re[a] - t_re;
                    im[b] = im[a] - t_im;
                    re[a] += t_re;
                    im[a] += t_im;
                    let next_re = cur_re.mul_add(w_re, -(cur_im * w_im));
                    cur_im = cur_re.mul_add(w_im, cur_im * w_re);
                    cur_re = next_re;
                }
            }
            len <<= 1;
        }
    }

    #[test]
    fn matches_the_legacy_spectrum() {
        #[allow(clippy::cast_possible_truncation)]
        let tones = |len: usize, rate: u32, tones: &[(f64, f64)]| -> Vec<f32> {
            (0..len)
                .map(|i| {
                    #[allow(clippy::cast_precision_loss)]
                    let t = i as f64 / f64::from(rate);
                    tones
                        .iter()
                        .map(|(hz, amplitude)| amplitude * (std::f64::consts::TAU * hz * t).sin())
                        .sum::<f64>() as f32
                })
                .collect()
        };
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let noise: Vec<f32> = (0..5_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ((state >> 40) as f64 / f64::from(1u32 << 24)).mul_add(0.5, -0.25) as f32
            })
            .collect();
        let signals = [
            (tones(4_096, 48_000, &[(1_000.0, 1.0)]), 48_000),
            (
                tones(
                    5_000,
                    44_100,
                    &[(60.0, 0.5), (3_000.0, 0.1), (15_000.0, 0.01)],
                ),
                44_100,
            ),
            (tones(17, 8_000, &[(440.0, 0.8)]), 8_000),
            (tones(1_500, 22_050, &[(5_512.5, 0.3)]), 22_050),
            (noise, 48_000),
        ];
        for (samples, rate) in &signals {
            for bands in [1, 8, 32, 64] {
                let (new, old) = (
                    spectrum(samples, *rate, bands),
                    legacy_spectrum(samples, *rate, bands),
                );
                assert!(
                    new.iter().zip(&old).all(|(a, b)| (a - b).abs() < 1e-6),
                    "{} samples at {rate} Hz in {bands} bands:\n{new:?}\n{old:?}",
                    samples.len()
                );
            }
        }
    }
}
