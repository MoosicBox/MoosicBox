//! Audio devices for the audio pipeline (spec/audio-pipeline Phase 8).
//!
//! [`DeviceInfo`] describes an output device with every format it supports (any channel
//! count, K13); a [`Device`] pairs it with a factory for its sink. With the `cpal`
//! feature, [`scan_devices`] lists the system's outputs and each one's sink is a
//! [`RtRingSink`] whose ring is played by the CPAL callback, which copies samples out of
//! the ring and does nothing else: no locks, logging, allocation, or user code (K15).
//! The CPAL stream is not `Send`, so it lives on a thread of its own for its whole life;
//! only its lifecycle runs there, never the audio data path.

use std::{collections::BTreeSet, sync::Arc};

#[cfg(any(feature = "cpal", test))]
use moosicbox_audio_pipeline::models::{ChannelLayout, SampleFormat};
use moosicbox_audio_pipeline::{PipelineError, Sink, models::StreamSpec};

/// An output device and the formats it can play.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// A stable identifier (`cpal:<name>`).
    pub id: String,
    /// The device's name.
    pub name: String,
    /// Every rate and layout the device plays.
    pub supported: Vec<StreamSpec>,
    /// What the device prefers.
    pub default_spec: StreamSpec,
}

impl DeviceInfo {
    /// The format to open the device in for audio at `rate` Hz, so it is resampled as
    /// little as possible: the supported format at the [`closest_rate`] to it, with the
    /// default format's channels. Without a rate, or when no supported format has those
    /// channels, the default format.
    #[must_use]
    pub fn spec_for_rate(&self, rate: Option<u32>) -> StreamSpec {
        let channels = self.default_spec.channels;
        let candidates = || {
            self.supported
                .iter()
                .filter(move |spec| spec.channels == channels)
        };
        rate.and_then(|rate| closest_rate(candidates().map(|spec| spec.sample_rate), rate))
            .filter(|chosen| *chosen != self.default_spec.sample_rate)
            .and_then(|chosen| candidates().find(|spec| spec.sample_rate == chosen))
            .copied()
            .unwrap_or(self.default_spec)
    }
}

/// The rate among `rates` to play audio at `wanted` Hz at, resampling as little as
/// possible.
///
/// That is `wanted` itself if it is there; else a rate related to it by a whole factor
/// (the lowest above it, as 88.2 kHz for 44.1 kHz audio, else the highest below it, as
/// 48 kHz for 96 kHz audio); else the nearest above it, so no detail is lost; else the
/// highest there is. `None` if `rates` is empty or `wanted` is zero.
#[must_use]
pub fn closest_rate(rates: impl IntoIterator<Item = u32>, wanted: u32) -> Option<u32> {
    if wanted == 0 {
        return None;
    }
    let rates: BTreeSet<u32> = rates.into_iter().filter(|rate| *rate > 0).collect();
    if rates.contains(&wanted) {
        return Some(wanted);
    }
    let related = |rate: &&u32| rate.is_multiple_of(wanted) || wanted.is_multiple_of(**rate);
    rates
        .range(wanted..)
        .find(related)
        .or_else(|| rates.range(..wanted).rev().find(related))
        .or_else(|| rates.range(wanted..).next())
        .or_else(|| rates.last())
        .copied()
}

/// Makes a sink playing to a device.
pub type DeviceSinkFactory =
    Arc<dyn Fn(StreamSpec) -> Result<Box<dyn Sink>, PipelineError> + Send + Sync>;

/// A device and a way to play to it.
#[derive(Clone)]
pub struct Device {
    /// What the device is.
    pub info: DeviceInfo,
    factory: DeviceSinkFactory,
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Device {
    /// A device described by `info`, played through sinks from `factory`.
    #[must_use]
    pub fn new(info: DeviceInfo, factory: DeviceSinkFactory) -> Self {
        Self { info, factory }
    }

    /// A sink playing to the device in its default format.
    ///
    /// # Errors
    ///
    /// * If the device cannot be opened
    pub fn open(&self) -> Result<Box<dyn Sink>, PipelineError> {
        (self.factory)(self.info.default_spec)
    }

    /// A sink playing to the device at the supported rate closest to `rate` Hz (see
    /// [`DeviceInfo::spec_for_rate`]), so audio at that rate plays without resampling
    /// when the device can. Opens it in its default format without a rate, or if it
    /// refuses the chosen one.
    ///
    /// # Errors
    ///
    /// * If the device cannot be opened in its default format either
    pub fn open_at(&self, rate: Option<u32>) -> Result<Box<dyn Sink>, PipelineError> {
        let spec = self.info.spec_for_rate(rate);
        if spec == self.info.default_spec {
            return self.open();
        }
        (self.factory)(spec).or_else(|error| {
            log::warn!(
                "{}: could not open at {} Hz ({error}), using its default format",
                self.info.name,
                spec.sample_rate
            );
            self.open()
        })
    }

    /// A sink playing to the device in `spec` (one of [`DeviceInfo::supported`]).
    ///
    /// # Errors
    ///
    /// * If the device cannot play `spec` or cannot be opened
    pub fn open_with(&self, spec: StreamSpec) -> Result<Box<dyn Sink>, PipelineError> {
        if !self.info.supported.iter().any(|supported| {
            supported.sample_rate == spec.sample_rate && supported.channels == spec.channels
        }) {
            return Err(PipelineError::new(
                moosicbox_audio_pipeline::ErrorKind::Unsupported,
                format!("{} cannot play {spec:?}", self.info.name),
            ));
        }
        (self.factory)(spec)
    }
}

/// The rates offered within a device's supported range.
#[cfg(any(feature = "cpal", test))]
const RATES: &[u32] = &[
    8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
    352_800, 384_000,
];

/// The specs for `channels` channels at every common rate in `min..=max`.
#[cfg(any(feature = "cpal", test))]
fn specs_in(channels: u16, min: u32, max: u32) -> impl Iterator<Item = StreamSpec> {
    RATES
        .iter()
        .copied()
        .filter(move |rate| (min..=max).contains(rate))
        .map(move |rate| {
            StreamSpec::new(rate, ChannelLayout::from_count(channels), SampleFormat::F32)
        })
}

/// Whether `name` is that of the entry backends list for whatever output the system's
/// default is (ALSA and Android do), rather than of a device.
#[must_use]
pub fn is_system_default(name: &str) -> bool {
    let name = name.to_lowercase();
    ["default audio device", "default device"]
        .iter()
        .any(|default| name.starts_with(default))
}

#[cfg(feature = "cpal")]
pub use self::cpal_device::{cpal_sink, default_device, scan_devices};

#[cfg(feature = "cpal")]
mod cpal_device {
    use std::{sync::mpsc, time::Duration};

    use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
    use moosicbox_audio_pipeline::{
        ErrorKind, PipelineError, RtConsumer, SinkClock, models::StreamSpec, nodes::RtRingSink,
        rt_ring,
    };

    use super::{Device, DeviceInfo, specs_in};

    /// Buffered audio between the output segment and the device.
    const RING: Duration = Duration::from_millis(150);
    /// The largest callback converted for a non-`f32` device without allocating.
    const SCRATCH_FRAMES: usize = 16_384;

    fn device_error(message: impl std::fmt::Display) -> PipelineError {
        PipelineError::new(ErrorKind::Device, message.to_string())
    }

    fn describe(device: &cpal::Device) -> Option<DeviceInfo> {
        let name = device.description().map_or_else(
            |_| "(Unknown)".into(),
            |description| description.to_string(),
        );
        let default = device.default_output_config().ok()?;
        let mut supported: Vec<StreamSpec> = device
            .supported_output_configs()
            .ok()?
            .flat_map(|range| {
                specs_in(
                    range.channels(),
                    range.min_sample_rate(),
                    range.max_sample_rate(),
                )
            })
            .collect();
        supported.sort_by_key(|spec| (spec.channels.count(), spec.sample_rate));
        supported.dedup();
        let default_spec = StreamSpec::new(
            default.sample_rate(),
            moosicbox_audio_pipeline::models::ChannelLayout::from_count(default.channels()),
            moosicbox_audio_pipeline::models::SampleFormat::F32,
        );
        if !supported.contains(&default_spec) {
            supported.push(default_spec);
        }
        Some(DeviceInfo {
            id: format!("cpal:{name}"),
            name,
            supported,
            default_spec,
        })
    }

    fn device(device: cpal::Device) -> Option<Device> {
        let info = describe(&device)?;
        Some(Device::new(
            info,
            std::sync::Arc::new(move |spec| {
                Ok(Box::new(cpal_sink(device.clone(), spec)?)
                    as Box<dyn moosicbox_audio_pipeline::Sink>)
            }),
        ))
    }

    /// The system's default output device.
    #[must_use]
    pub fn default_device() -> Option<Device> {
        cpal::default_host()
            .default_output_device()
            .and_then(device)
    }

    /// Every output device of every audio host.
    #[must_use]
    pub fn scan_devices() -> Vec<Device> {
        cpal::ALL_HOSTS
            .iter()
            .filter_map(|id| cpal::host_from_id(*id).ok())
            .filter_map(|host| host.output_devices().ok())
            .flatten()
            .filter_map(device)
            .collect()
    }

    /// A sink playing to `device` in `spec`, through a 150 ms ring.
    ///
    /// # Errors
    ///
    /// * If the device has no output format for `spec`, or its stream cannot be built or
    ///   started
    pub fn cpal_sink(device: cpal::Device, spec: StreamSpec) -> Result<RtRingSink, PipelineError> {
        let device_name = device.description().map_or_else(
            |_| "Audio Output".to_string(),
            |desc| desc.name().to_string(),
        );
        let backend_name = cpal::default_host().id().name().to_string();
        let channels = spec.channels.count();
        let format = device
            .supported_output_configs()
            .map_err(device_error)?
            .filter(|range| {
                range.channels() == channels
                    && (range.min_sample_rate()..=range.max_sample_rate())
                        .contains(&spec.sample_rate)
            })
            .map(|range| range.sample_format())
            .min_by_key(|format| match format {
                cpal::SampleFormat::F32 => 0,
                cpal::SampleFormat::I32 => 1,
                cpal::SampleFormat::I16 => 2,
                _ => 3,
            })
            .ok_or_else(|| device_error(format!("the device cannot play {spec:?}")))?;
        let config = cpal::StreamConfig {
            channels,
            sample_rate: spec.sample_rate,
            buffer_size: cpal::BufferSize::Default,
        };
        let clock = SinkClock::new();
        let ring_frames =
            usize::try_from(u128::from(spec.sample_rate) * RING.as_millis() / 1_000).unwrap_or(1);
        let (producer, consumer) = rt_ring(
            ring_frames,
            usize::from(channels),
            spec.sample_rate,
            clock.clone(),
        );

        // The stream lives on its own thread; report whether it started.
        let (started, ready) = mpsc::channel();
        let stream_clock = clock.clone();
        switchy_thread_spawn(move || {
            let stream = match build_stream(&device, &config, format, consumer) {
                Ok(stream) => stream,
                Err(error) => {
                    let _ = started.send(Err(error));
                    return;
                }
            };
            if let Err(error) = stream.play() {
                let _ = started.send(Err(device_error(error)));
                return;
            }
            let _ = started.send(Ok(()));
            while !stream_clock.is_closed() {
                std::thread::sleep(Duration::from_millis(50));
            }
            drop(stream);
        })?;
        ready
            .recv()
            .map_err(|_| device_error("the device thread exited before starting"))??;
        Ok(RtRingSink::new(producer, clock, spec)
            .with_name("cpal_sink")
            .with_config("device", device_name)
            .with_config("backend", backend_name)
            .with_config("device_format", format!("{format:?}"))
            .with_config("buffer_ms", RING.as_millis().to_string()))
    }

    fn switchy_thread_spawn(f: impl FnOnce() + Send + 'static) -> Result<(), PipelineError> {
        std::thread::Builder::new()
            .name("audio_output: cpal stream".to_string())
            .spawn(f)
            .map(drop)
            .map_err(device_error)
    }

    fn build_stream(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        format: cpal::SampleFormat,
        consumer: RtConsumer,
    ) -> Result<cpal::Stream, PipelineError> {
        let on_error = |error: cpal::Error| log::error!("Audio output stream error: {error}");
        let rate = config.sample_rate;
        let stream = match format {
            cpal::SampleFormat::F32 => {
                let mut consumer = consumer;
                device.build_output_stream(
                    *config,
                    move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                        consumer.fill_with_latency(data, latency_frames(info, rate));
                    },
                    on_error,
                    None,
                )
            }
            cpal::SampleFormat::I32 => converting::<i32>(device, config, consumer, on_error),
            cpal::SampleFormat::I16 => converting::<i16>(device, config, consumer, on_error),
            cpal::SampleFormat::U16 => converting::<u16>(device, config, consumer, on_error),
            cpal::SampleFormat::U8 => converting::<u8>(device, config, consumer, on_error),
            cpal::SampleFormat::F64 => converting::<f64>(device, config, consumer, on_error),
            other => {
                return Err(device_error(format!(
                    "unsupported device sample format {other:?}"
                )));
            }
        };
        stream.map_err(device_error)
    }

    /// A stream for a device whose samples are not `f32`: the callback fills a scratch
    /// buffer allocated up front and converts it, in chunks.
    fn converting<T: cpal::SizedSample + cpal::FromSample<f32> + Send + 'static>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        mut consumer: RtConsumer,
        on_error: impl FnMut(cpal::Error) + Send + 'static,
    ) -> Result<cpal::Stream, cpal::Error> {
        let channels = usize::from(config.channels);
        let rate = config.sample_rate;
        let mut scratch = vec![0.0f32; SCRATCH_FRAMES * channels];
        device.build_output_stream(
            *config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                let latency = latency_frames(info, rate);
                for chunk in data.chunks_mut(scratch.len()) {
                    let samples = &mut scratch[..chunk.len()];
                    consumer.fill_with_latency(samples, latency);
                    for (out, sample) in chunk.iter_mut().zip(samples.iter()) {
                        *out = T::from_sample(*sample);
                    }
                }
            },
            on_error,
            None,
        )
    }

    /// Frames between this callback and the moment its first sample is heard.
    fn latency_frames(info: &cpal::OutputCallbackInfo, rate: u32) -> u64 {
        let timestamp = info.timestamp();
        let latency = timestamp.playback.duration_since(timestamp.callback);
        u64::try_from(latency.as_micros() * u128::from(rate) / 1_000_000).unwrap_or(u64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_formats_cover_every_channel_count_and_rate_in_range() {
        let specs: Vec<_> = specs_in(6, 44_100, 96_000).collect();
        assert_eq!(
            specs
                .iter()
                .map(|spec| spec.sample_rate)
                .collect::<Vec<_>>(),
            vec![44_100, 48_000, 88_200, 96_000]
        );
        assert!(specs.iter().all(|spec| spec.channels.count() == 6));
    }

    const COMMON: [u32; 2] = [44_100, 48_000];
    const HI_RES: [u32; 5] = [44_100, 48_000, 88_200, 96_000, 192_000];

    #[test]
    fn a_supported_rate_is_played_as_is() {
        assert_eq!(closest_rate(HI_RES, 96_000), Some(96_000));
        assert_eq!(closest_rate(HI_RES, 44_100), Some(44_100));
        assert_eq!(closest_rate(COMMON, 48_000), Some(48_000));
    }

    #[test]
    fn an_unsupported_rate_prefers_a_whole_multiple_or_divisor() {
        // 88.2 kHz audio on a 44.1/48 kHz device: halved, not converted to 48 kHz.
        assert_eq!(closest_rate(COMMON, 88_200), Some(44_100));
        assert_eq!(closest_rate(COMMON, 96_000), Some(48_000));
        assert_eq!(closest_rate(COMMON, 192_000), Some(48_000));
        // The lowest multiple above beats a divisor below.
        assert_eq!(closest_rate([44_100, 48_000, 96_000], 24_000), Some(48_000));
        assert_eq!(closest_rate([22_050, 88_200], 44_100), Some(88_200));
        // The highest divisor below.
        assert_eq!(
            closest_rate([44_100, 48_000, 96_000], 192_000),
            Some(96_000)
        );
    }

    #[test]
    fn an_unrelated_rate_goes_up_to_the_nearest_rate_else_the_highest() {
        assert_eq!(closest_rate([48_000, 96_000], 44_100), Some(48_000));
        assert_eq!(closest_rate([32_000, 48_000], 37_800), Some(48_000));
        assert_eq!(closest_rate([22_050, 32_000], 44_000), Some(32_000));
    }

    #[test]
    fn no_rates_or_no_wanted_rate_choose_nothing() {
        assert_eq!(closest_rate([], 44_100), None);
        assert_eq!(closest_rate(COMMON, 0), None);
    }

    fn info(supported: Vec<StreamSpec>, default_spec: StreamSpec) -> DeviceInfo {
        DeviceInfo {
            id: "test".into(),
            name: "test".into(),
            supported,
            default_spec,
        }
    }

    fn stereo(rate: u32) -> StreamSpec {
        StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::F32)
    }

    #[test]
    fn a_device_opens_at_the_tracks_rate_with_its_default_channels() {
        let mut supported: Vec<_> = specs_in(2, 44_100, 96_000).collect();
        supported.extend(specs_in(6, 44_100, 192_000));
        let device = info(supported, stereo(48_000));

        assert_eq!(device.spec_for_rate(Some(96_000)), stereo(96_000));
        assert_eq!(device.spec_for_rate(Some(44_100)), stereo(44_100));
        // 192 kHz is supported only with six channels: halved in stereo.
        assert_eq!(device.spec_for_rate(Some(192_000)), stereo(96_000));
        assert_eq!(device.spec_for_rate(None), stereo(48_000));
    }

    #[test]
    fn a_device_without_other_rates_keeps_its_default() {
        let default_spec = stereo(48_000);
        let device = info(vec![default_spec], default_spec);
        assert_eq!(device.spec_for_rate(Some(44_100)), default_spec);

        let surround = StreamSpec::new(48_000, ChannelLayout::from_count(6), SampleFormat::F32);
        let device = info(specs_in(2, 44_100, 96_000).collect(), surround);
        assert_eq!(
            device.spec_for_rate(Some(96_000)),
            surround,
            "no six channel format but the default"
        );
    }

    #[test]
    fn opening_at_a_rate_uses_the_chosen_format_and_falls_back_to_the_default() {
        let opened = Arc::new(std::sync::Mutex::new(vec![]));
        let device = |refuse: Option<u32>| {
            let opened = Arc::clone(&opened);
            Device::new(
                info(specs_in(2, 44_100, 96_000).collect(), stereo(48_000)),
                Arc::new(move |spec: StreamSpec| {
                    opened.lock().unwrap().push(spec.sample_rate);
                    if refuse == Some(spec.sample_rate) {
                        return Err(PipelineError::new(
                            moosicbox_audio_pipeline::ErrorKind::Device,
                            "busy",
                        ));
                    }
                    Ok(Box::new(moosicbox_audio_pipeline::nodes::NullSink::new(
                        moosicbox_audio_pipeline::models::PortKind::Pcm,
                    )) as Box<dyn Sink>)
                }),
            )
        };

        assert!(device(None).open_at(Some(96_000)).is_ok());
        assert!(device(None).open_at(None).is_ok());
        assert!(device(Some(88_200)).open_at(Some(88_200)).is_ok());
        assert_eq!(*opened.lock().unwrap(), [96_000, 48_000, 88_200, 48_000]);
    }

    #[test]
    fn opening_an_unsupported_format_is_an_error() {
        let stereo = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32);
        let device = Device::new(
            DeviceInfo {
                id: "test".into(),
                name: "test".into(),
                supported: vec![stereo],
                default_spec: stereo,
            },
            Arc::new(|_| {
                Ok(Box::new(moosicbox_audio_pipeline::nodes::NullSink::new(
                    moosicbox_audio_pipeline::models::PortKind::Pcm,
                )) as Box<dyn Sink>)
            }),
        );
        assert!(device.open().is_ok());
        let mono = StreamSpec::new(48_000, ChannelLayout::Mono, SampleFormat::F32);
        assert!(device.open_with(mono).is_err());
    }
}
