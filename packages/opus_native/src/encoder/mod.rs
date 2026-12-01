//! Native Opus audio encoding.
//!
//! CELT, Hybrid and Auto streams code through a pure-Rust port of libopus's
//! fixed-point encoder ([`fix`]: `opus_encode` over the CELT and SILK
//! cores); explicit SILK streams through the libopus SILK core with the
//! native standalone-SILK decisions. No platform codec is used.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
// Codec dimensions bound these conversions. Floating-point input is converted
// once to Q12; all subsequent analysis and quantization uses integer arithmetic.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap
)]

mod adaptive;
pub use adaptive::{EncoderControl, EncoderMode};

mod celt;
mod fix;
#[cfg(test)]
mod fix_tests;
mod packet;
#[cfg(feature = "silk")]
mod resample;
#[cfg(feature = "silk")]
mod silk;
/// The libopus SILK encoder core (`silk/fix`), shared by the Opus layer
/// port and the standalone SILK encoder.
#[path = "silk/fix/mod.rs"]
pub(crate) mod silk_fix;

use crate::{Channels, Error, Result, SampleRate};

#[cfg(feature = "silk")]
fn entropy(error: crate::range::RangeEncoderError) -> Error {
    Error::Unsupported(format!("SILK encoder entropy coding: {error}"))
}

/// Input framing and bitrate configuration for a native Opus encoder.
#[derive(Debug, Clone, Copy)]
pub struct EncoderConfig {
    /// Input PCM sample rate: 8, 12, 16, 24 or 48 kHz.
    pub sample_rate: SampleRate,
    /// Number of interleaved input channels.
    pub channels: Channels,
    /// Target packet bitrate, including the Opus TOC byte, in bits/s.
    /// Packets have libopus's constant (CBR) size: the nearest byte, padded
    /// (code 3) where the coded frames are shorter, as libopus pads.
    pub bitrate: u32,
    /// Input samples per channel: 2.5, 5, 10, 20, 40, 60, 80, 100 or 120 ms
    /// at the input rate. Like libopus, packets longer than a coded frame
    /// carry several frames (20 ms CELT/hybrid frames, 20 ms SILK frames).
    pub frame_size: usize,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            sample_rate: SampleRate::Hz48000,
            channels: Channels::Stereo,
            bitrate: 128_000,
            frame_size: 960,
        }
    }
}

/// Stateful, pure-Rust PCM-to-Opus encoder.
///
/// [`Self::new`] selects CELT. Feature-gated constructors select SILK or hybrid.
/// [`Self::new_auto`] lets the encoder choose the mode, as libopus does.
///
/// Supply exactly one frame of normalized interleaved PCM to [`Self::encode`].
/// The caller must trim the initial [`Self::lookahead`] samples and the padded
/// final packet using container granule positions, rather than dropping packets.
#[derive(Clone)]
pub struct Encoder {
    config: EncoderConfig,
    /// The Opus layer port coding a CELT, Hybrid or Auto stream.
    opus: Option<Box<fix::OpusEncoder>>,
    /// The requested controls of a Hybrid or Auto stream, and whether
    /// [`Self::set_control`] may change them (Auto).
    opus_control: Option<(EncoderControl, bool)>,
    #[cfg(feature = "silk")]
    silk: Option<silk::SilkEncoder>,
    /// Native 24/48 kHz input conversion for the search-coded SILK path.
    #[cfg(feature = "silk")]
    silk_input: Option<resample::SilkInput>,
    #[cfg(feature = "silk")]
    silk_input_delay: usize,
    /// Input held back so search-coded SILK has libopus's encoder delay.
    #[cfg(feature = "silk")]
    silk_delay_line: Vec<f32>,
    /// libopus's SILK path delay at the input rate (its lookahead) when the
    /// libopus SILK core codes the stream; zero otherwise.
    #[cfg(feature = "silk")]
    silk_core_delay: usize,
    /// `dc_reject` filter state per channel.
    #[cfg(feature = "silk")]
    silk_dc_memory: [i32; 2],
    finished: bool,
    started: bool,
    /// libopus CBR packet size (TOC included) that SILK packets are padded
    /// to.
    packet_bytes: usize,
    /// libopus's effective CBR bitrate for the packet size, reported by
    /// [`Self::bitrate`].
    effective_bitrate: u32,
}

impl Encoder {
    /// Construct a constant-rate CELT encoder.
    ///
    /// Like libopus, the bitrate is a request rather than a validated range:
    /// it is clamped to 500..=300,000 bits/s per channel, and packets have
    /// libopus's CBR size, the nearest byte. A frame holds at most 1,275
    /// bytes after its TOC; as in libopus, larger packets are padded.
    /// [`Self::bitrate`] reports the effective value. Packets with fewer than
    /// three bytes cannot carry CELT data; at such rates, as in libopus, each
    /// packet is a TOC-only packet which decoders conceal, with libopus's TOC
    /// (its initial fullband hybrid mode, or fullband CELT below 10 ms).
    ///
    /// Packets of 40..=120 ms carry two to six 20 ms CELT frames with
    /// libopus's per-frame budget and code 1/3 framing.
    ///
    /// Stereo input below libopus's stereo threshold (about 17.8 kbit/s at
    /// 20 ms) is coded, as libopus codes it, as a mono stream of the
    /// `(L+R)/2` downmix, which decoders output on both channels.
    ///
    /// # Errors
    /// * Returns `InvalidArgument` for a zero bitrate or a frame duration
    ///   libopus rejects (anything but 2.5/5/10/20/40/60/80/100/120 ms).
    pub fn new(config: EncoderConfig) -> Result<Self> {
        let size = frame_size_48k(config)?;
        let config = EncoderConfig {
            bitrate: requested_bitrate(config)?,
            ..config
        };
        let mut encoder = Self::shell(config);
        encoder.effective_bitrate =
            packet::cbr_bitrate(packet::cbr_bytes(config.bitrate, size).max(1), size);
        encoder.attach_opus(
            config,
            fix::APPLICATION_RESTRICTED_LOWDELAY,
            fix::MODE_CELT_ONLY,
        )?;
        Ok(encoder)
    }

    /// An encoder with `config` and nothing to code with yet.
    const fn shell(config: EncoderConfig) -> Self {
        Self {
            config,
            opus: None,
            opus_control: None,
            #[cfg(feature = "silk")]
            silk: None,
            #[cfg(feature = "silk")]
            silk_input: None,
            #[cfg(feature = "silk")]
            silk_input_delay: 0,
            #[cfg(feature = "silk")]
            silk_delay_line: Vec::new(),
            #[cfg(feature = "silk")]
            silk_core_delay: 0,
            #[cfg(feature = "silk")]
            silk_dc_memory: [0; 2],
            finished: false,
            started: false,
            packet_bytes: 0,
            effective_bitrate: config.bitrate,
        }
    }

    /// Code the stream with the Opus layer port: libopus's `opus_encode`
    /// at `application`, CBR at the requested bitrate, `force_mode`.
    fn attach_opus(
        &mut self,
        config: EncoderConfig,
        application: i32,
        force_mode: i32,
    ) -> Result<()> {
        let rate = match config.sample_rate {
            SampleRate::Hz8000 => 8000,
            SampleRate::Hz12000 => 12000,
            SampleRate::Hz16000 => 16000,
            SampleRate::Hz24000 => 24000,
            SampleRate::Hz48000 => 48000,
        };
        let mut opus =
            fix::OpusEncoder::new(rate, channel_count(config.channels) as i32, application)
                .map_err(|e| Error::Unsupported(format!("Opus encoder: {e:?}")))?;
        opus.set_bitrate(requested_bitrate(config)? as i32);
        opus.set_vbr(false);
        opus.set_force_mode(force_mode);
        self.opus = Some(Box::new(opus));
        Ok(())
    }

    /// The packet for one frame from the Opus layer port, on the input
    /// rounded to 16 bits (nearest, ties away from zero, as the native SILK
    /// path and the pinned C references convert float PCM).
    fn encode_opus(opus: &mut fix::OpusEncoder, pcm: &[f32], frame_size: usize) -> Result<Vec<u8>> {
        let samples: Vec<i16> = pcm
            .iter()
            .map(|&x| (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16)
            .collect();
        opus.encode(&samples, frame_size, packet::MAX_PACKET_BYTES)
            .map_err(|e| Error::Unsupported(format!("Opus encoder: {e:?}")))
    }

    /// Construct an explicit mono/stereo SILK encoder.
    ///
    /// Like libopus, the bitrate is a request rather than a validated range:
    /// it is clamped to the native SILK range (see [`Self::bitrate`] for the
    /// effective value), rounded to libopus's CBR packet size. The upper
    /// bound is 128,000 bits/s; the lower bound is libopus's 5,000 bits/s per
    /// channel from 20 ms, and for 10 ms the lowest rate at which native SILK
    /// fits every frame (7,200 bits/s mono, 10,400 stereo). As in libopus,
    /// CBR packets are padded to exactly their size. Apart from 10 ms stereo
    /// below libopus's stereo threshold, the libopus SILK encoder core codes
    /// the input at libopus's internal rate, at most wideband (24/48 kHz
    /// resampled as `silk_Encode` resamples it), with libopus's framing (one
    /// 40/60 ms SILK frame, two for 80/120 ms).
    ///
    /// # Errors
    /// * Returns `InvalidArgument` for a zero bitrate or an illegal duration.
    /// * Returns `Unsupported` for 2.5 and 5 ms frames, which SILK cannot
    ///   code. libopus silently codes such forced-SILK frames as CELT; an
    ///   explicit native mode never changes its coding mode.
    #[cfg(feature = "silk")]
    pub fn new_silk(mut config: EncoderConfig) -> Result<Self> {
        let size = frame_size_48k(config)?;
        config.bitrate = requested_bitrate(config)?;
        if size < 480 {
            return Err(Error::Unsupported(
                "native SILK encoder requires 10..=120 ms frames".into(),
            ));
        }
        config.bitrate = packet::cbr_bitrate(
            packet::cbr_bytes(
                config.bitrate.clamp(
                    silk_minimum_bitrate(config.channels, size),
                    SILK_MAX_BITRATE,
                ),
                size,
            ),
            size,
        );
        let converted = matches!(
            config.sample_rate,
            SampleRate::Hz24000 | SampleRate::Hz48000
        );
        let internal = if converted {
            let rate = config.sample_rate as usize;
            if !config.frame_size.is_multiple_of(rate / 100) {
                return Err(adaptive::unavailable(
                    "resampled SILK input requires whole 10 ms frames",
                ));
            }
            EncoderConfig {
                sample_rate: SampleRate::Hz16000,
                frame_size: config.frame_size * 16000 / rate,
                ..config
            }
        } else {
            config
        };
        let mut silk = silk::SilkEncoder::new(internal)?;
        let libopus = config.sample_rate as usize / 400 + config.sample_rate as usize / 250;
        let mut encoder = Self::shell(config);
        // The libopus SILK core (see `SilkEncoder::enable_core`) codes the
        // input at libopus's internal rate, capped at wideband; its whole path
        // (resampler, encoder and decoder) has libopus's delay.
        let core = silk.enable_core(config)?;
        if core {
            encoder.silk_core_delay = libopus;
        }
        encoder.config = config;
        encoder.effective_bitrate = config.bitrate;
        // libopus pads CBR SILK packets to their size too.
        encoder.packet_bytes = packet::cbr_bytes(config.bitrate, size);
        encoder.silk = Some(silk);
        if converted && !core {
            // 10 ms stereo below libopus's stereo threshold: the search path
            // keeps its native conversion.
            let input = resample::SilkInput::new(
                channel_count(config.channels),
                config.sample_rate as u32,
            )?;
            // Characterize actual decoder conversion, including SILK's one-sample
            // output delay. Dispersive phase is not a scaled same-rate delay.
            let mut output =
                crate::silk::resampler::SilkResampler::new(16000, config.sample_rate as u32)?;
            let mut impulse = vec![0_i16; 160];
            impulse[1] = 16384;
            let response = output.process(&impulse)?;
            let peak = response
                .iter()
                .enumerate()
                .max_by_key(|(_, value)| value.unsigned_abs())
                .map_or(0, |(index, _)| index);
            encoder.silk_input_delay = input.lookahead() + peak;
            encoder.silk_input = Some(input);
        } else if encoder.silk_core_delay == 0 {
            // The search path's own delay: the decoder's SILK output delay.
            encoder.silk_input_delay = match config.sample_rate {
                SampleRate::Hz8000 => 5,
                SampleRate::Hz12000 => 10,
                _ => 13,
            };
        }
        if encoder.silk_core_delay == 0 {
            // libopus delays its input by its lookahead before SILK; native
            // SILK alone delays less. Hold back the difference so packets and
            // their alignment match.
            encoder.silk_delay_line = vec![
                0.0;
                libopus.saturating_sub(encoder.silk_input_delay)
                    * channel_count(config.channels)
            ];
        }
        Ok(encoder)
    }

    /// Construct a hybrid encoder: libopus's `opus_encode` (application
    /// AUDIO, CBR, complexity 9) with the mode forced to hybrid at libopus's
    /// automatic bandwidth, at least superwideband (fullband at 48 kHz from
    /// moderate rates; superwideband at 24 kHz).
    ///
    /// Like libopus, the bitrate is a request rather than a validated range:
    /// it is clamped to 500..=300,000 bits/s per channel and packets have
    /// libopus's CBR size (the nearest byte; frames hold at most 1,275 bytes
    /// and larger packets are padded). libopus codes forced hybrid as SILK
    /// when the packet rate is below 15,000 bits/s; requests below that floor
    /// are raised to it, since an explicit native mode never changes its
    /// coding mode (nor does any other libopus demotion: see
    /// `OpusEncoder::set_strict_mode`). [`Self::bitrate`] reports the
    /// effective value. Packets of 40..=120 ms carry two to six 20 ms hybrid
    /// frames, as in libopus, and stereo input below libopus's stereo
    /// threshold is coded as a mono stream, as libopus codes it. Digitally
    /// silent hybrid frames drop their SILK gain at once (an approved
    /// departure; stereo turns mid-only from the second silent frame).
    ///
    /// # Errors
    /// * Returns `InvalidArgument` for a zero bitrate or an illegal duration.
    /// * Returns `Unsupported` for 8/12/16 kHz input or 2.5/5 ms frames.
    ///   libopus silently codes such forced-hybrid requests as SILK or CELT;
    ///   an explicit native mode never changes its coding mode.
    #[cfg(feature = "hybrid")]
    pub fn new_hybrid(mut config: EncoderConfig) -> Result<Self> {
        let size = frame_size_48k(config)?;
        config.bitrate = requested_bitrate(config)?;
        if !matches!(
            config.sample_rate,
            SampleRate::Hz24000 | SampleRate::Hz48000
        ) || size < 480
        {
            return Err(Error::Unsupported(
                "native hybrid encoder requires 24/48 kHz and 10..=120 ms frames".into(),
            ));
        }
        let bytes = packet::cbr_bytes(config.bitrate, size).max(hybrid_minimum_bytes(size));
        config.bitrate = packet::cbr_bitrate(bytes, size);
        let control = EncoderControl {
            mode: EncoderMode::Hybrid,
            bitrate: config.bitrate,
            bandwidth: crate::Bandwidth::Fullband,
        };
        Self::new_opus_stream(config, control, false)
    }

    /// A stream coded by the Opus layer port at application AUDIO, CBR at
    /// `config.bitrate` (already a CBR packet rate), with `control`'s mode
    /// and (unless Auto) bandwidth, strict about forced modes and with the
    /// approved silence departures.
    #[cfg(feature = "hybrid")]
    fn new_opus_stream(
        config: EncoderConfig,
        control: EncoderControl,
        controllable: bool,
    ) -> Result<Self> {
        let size = frame_size_48k(config)?;
        let mut encoder = Self::shell(config);
        encoder.packet_bytes = packet::cbr_bytes(config.bitrate, size);
        encoder.attach_opus(config, fix::APPLICATION_AUDIO, fix::OPUS_AUTO)?;
        let opus = encoder
            .opus
            .as_mut()
            .ok_or_else(|| adaptive::unavailable("missing Opus encoder"))?;
        opus.set_strict_mode(true);
        opus.set_silence_coding(
            silk_fix::SilenceCoding::Native,
            silk_fix::SilenceCoding::GainOnly,
        );
        if controllable {
            Self::apply_opus_control(opus, control);
        } else if control.mode == EncoderMode::Hybrid {
            // libopus's automatic bandwidth; strict mode keeps it hybrid.
            opus.set_force_mode(fix::MODE_HYBRID);
            opus.set_bitrate(control.bitrate as i32);
        }
        encoder.opus_control = Some((control, controllable));
        Ok(encoder)
    }

    /// Set the Opus layer port's forced mode, bitrate and bandwidth for a
    /// validated `control` (a SILK request is capped at wideband).
    #[cfg(feature = "hybrid")]
    fn apply_opus_control(opus: &mut fix::OpusEncoder, control: EncoderControl) {
        use crate::Bandwidth;
        opus.set_force_mode(match control.mode {
            EncoderMode::Auto => fix::OPUS_AUTO,
            EncoderMode::Celt => fix::MODE_CELT_ONLY,
            EncoderMode::Silk => fix::MODE_SILK_ONLY,
            EncoderMode::Hybrid => fix::MODE_HYBRID,
        });
        opus.set_bitrate(control.bitrate as i32);
        let bandwidth = match control.bandwidth {
            Bandwidth::SuperWideband | Bandwidth::Fullband if control.mode == EncoderMode::Silk => {
                Bandwidth::Wideband
            }
            bandwidth => bandwidth,
        };
        opus.set_bandwidth(fix_bandwidth(bandwidth));
    }

    /// [`Self::set_control`] for a stream coded by the Opus layer port.
    #[cfg(feature = "hybrid")]
    fn set_opus_control(&mut self, control: EncoderControl, controllable: bool) -> Result<()> {
        if self.finished {
            return Err(adaptive::unavailable("cannot control a finished encoder"));
        }
        if !controllable {
            return Err(adaptive::unavailable(
                "explicit constructors keep their controls",
            ));
        }
        let control = self.opus_stream_control(control)?;
        let opus = self
            .opus
            .as_mut()
            .ok_or_else(|| adaptive::unavailable("missing Opus encoder"))?;
        Self::apply_opus_control(opus, control);
        self.config.bitrate = control.bitrate;
        self.effective_bitrate = control.bitrate;
        self.packet_bytes = packet::cbr_bytes(control.bitrate, frame_size_48k(self.config)?);
        self.opus_control = Some((control, true));
        Ok(())
    }

    /// Validate an Auto stream's runtime `control` and return it with the
    /// CBR packet rate it codes at.
    #[cfg(feature = "hybrid")]
    fn opus_stream_control(&self, control: EncoderControl) -> Result<EncoderControl> {
        let config = self.config;
        let size = frame_size_48k(config)?;
        let bitrate = requested_bitrate(EncoderConfig {
            bitrate: control.bitrate,
            ..config
        })?;
        let wide_input = matches!(
            config.sample_rate,
            SampleRate::Hz24000 | SampleRate::Hz48000
        );
        let minimum_bytes = match control.mode {
            EncoderMode::Hybrid => {
                if !wide_input
                    || size < 480
                    || !matches!(
                        control.bandwidth,
                        crate::Bandwidth::SuperWideband | crate::Bandwidth::Fullband
                    )
                {
                    return Err(adaptive::unavailable(
                        "hybrid requires 24/48 kHz input, 10..=120 ms frames and a superwideband or fullband request",
                    ));
                }
                hybrid_minimum_bytes(size)
            }
            EncoderMode::Silk => {
                if size < 480 {
                    return Err(adaptive::unavailable("SILK requires 10..=120 ms frames"));
                }
                1
            }
            EncoderMode::Celt | EncoderMode::Auto => 1,
        };
        let bytes = packet::cbr_bytes(bitrate, size).max(minimum_bytes);
        Ok(EncoderControl {
            bitrate: packet::cbr_bitrate(bytes, size),
            ..control
        })
    }

    /// Construct an encoder whose coding mode is chosen by the encoder:
    /// libopus's `opus_encode` (application AUDIO, CBR, complexity 9) with
    /// automatic mode, bandwidth and stereo decisions at any input rate and
    /// frame duration. At 8/12/16 kHz low rates code SILK (narrowband to
    /// wideband) and higher ones band-limited CELT; at 24/48 kHz low rates
    /// code SILK or hybrid and higher ones CELT, with libopus's hysteresis,
    /// redundant transition frames and internal-rate switching.
    ///
    /// [`Self::set_control`] may change the mode, bandwidth and bitrate at
    /// any frame boundary. [`Self::control`] reports the request and
    /// [`Self::active_mode`] the mode of the last coded frame. Like
    /// libopus, the bitrate is clamped to 500..=300,000 bits/s per channel
    /// and rounded to its CBR packet size; [`Self::bitrate`] reports the
    /// effective value.
    ///
    /// # Errors
    /// * Returns `InvalidArgument` for a zero bitrate or an illegal duration.
    /// * Returns `Unsupported` without the `hybrid` feature.
    pub fn new_auto(config: EncoderConfig) -> Result<Self> {
        #[cfg(not(feature = "hybrid"))]
        {
            let _ = config;
            Err(adaptive::unavailable(
                "adaptive encoding requires the hybrid feature",
            ))
        }
        #[cfg(feature = "hybrid")]
        Self::new_auto_hybrid(config)
    }

    #[cfg(feature = "hybrid")]
    fn new_auto_hybrid(mut config: EncoderConfig) -> Result<Self> {
        let size = frame_size_48k(config)?;
        config.bitrate = packet::cbr_bitrate(
            packet::cbr_bytes(requested_bitrate(config)?, size).max(1),
            size,
        );
        let control = EncoderControl {
            mode: EncoderMode::Auto,
            bitrate: config.bitrate,
            bandwidth: crate::Bandwidth::Fullband,
        };
        Self::new_opus_stream(config, control, false).map(|mut encoder| {
            encoder.opus_control = Some((control, true));
            encoder
        })
    }

    /// Apply controls at the next frame boundary, without consuming input.
    /// Invalid controls leave configuration and predictive state unchanged.
    ///
    /// # Errors
    /// * Rejects controls after finishing or on explicit predictive constructors.
    /// * Rejects unqualified bandwidth, bitrate and mode transitions.
    pub fn set_control(&mut self, control: EncoderControl) -> Result<()> {
        #[cfg(feature = "hybrid")]
        if let Some((_, controllable)) = self.opus_control {
            return self.set_opus_control(control, controllable);
        }
        if self.finished {
            return Err(adaptive::unavailable("cannot control a finished encoder"));
        }
        if let Some(opus) = self.opus.as_mut() {
            // Explicit CELT: bitrate and bandwidth controls, as libopus's.
            if control.mode != EncoderMode::Celt {
                return Err(adaptive::unavailable(
                    "explicit constructors keep their mode",
                ));
            }
            let size = frame_size_48k(self.config)?;
            let bitrate = packet::cbr_bitrate(
                packet::cbr_bytes(
                    requested_bitrate(EncoderConfig {
                        bitrate: control.bitrate,
                        ..self.config
                    })?,
                    size,
                )
                .max(1),
                size,
            );
            opus.set_bitrate(bitrate as i32);
            opus.set_bandwidth(fix_bandwidth(control.bandwidth));
            self.config.bitrate = bitrate;
            self.effective_bitrate = bitrate;
            self.packet_bytes = packet::cbr_bytes(bitrate, size);
            return Ok(());
        }
        Err(adaptive::unavailable(
            "explicit SILK keeps its constructor controls",
        ))
    }

    /// Requested runtime controls. Explicit constructors report their fixed mode.
    #[must_use]
    pub const fn control(&self) -> EncoderControl {
        if let Some((control, _)) = self.opus_control {
            return control;
        }
        EncoderControl {
            bitrate: self.effective_bitrate,
            bandwidth: match (self.active_mode(), self.config.sample_rate) {
                (EncoderMode::Silk, SampleRate::Hz8000) => crate::Bandwidth::Narrowband,
                (EncoderMode::Silk, SampleRate::Hz12000) => crate::Bandwidth::Mediumband,
                (EncoderMode::Silk, _) => crate::Bandwidth::Wideband,
                _ => crate::Bandwidth::Fullband,
            },
            mode: self.active_mode(),
        }
    }

    /// Actual coding mode of the most recently encoded frame (or initial mode).
    #[must_use]
    pub const fn active_mode(&self) -> EncoderMode {
        if let Some(opus) = &self.opus {
            return match opus.last_mode() {
                fix::MODE_SILK_ONLY => EncoderMode::Silk,
                fix::MODE_HYBRID => EncoderMode::Hybrid,
                _ => EncoderMode::Celt,
            };
        }
        EncoderMode::Silk
    }

    /// Encoder configuration, with the effective bitrate.
    #[must_use]
    pub const fn config(&self) -> EncoderConfig {
        EncoderConfig {
            bitrate: self.effective_bitrate,
            ..self.config
        }
    }

    /// Effective target bitrate in bits/s, after the constructor's clamping.
    ///
    /// Constructors accept any positive bitrate, as libopus does, clamp it to
    /// what the selected coding mode can use, and round it to libopus's CBR
    /// packet size (the nearest byte). This reports libopus's effective CBR
    /// rate for that packet size; packets have exactly that size, padded
    /// where the coded frames are shorter.
    #[must_use]
    pub const fn bitrate(&self) -> u32 {
        self.effective_bitrate
    }

    /// Algorithmic delay in input samples per channel: libopus's lookahead
    /// (`OPUS_GET_LOOKAHEAD`: Fs/400 for explicit CELT, Fs/400 + Fs/250 for
    /// Hybrid, Auto and the libopus SILK core), or the native SILK path's.
    #[must_use]
    pub const fn lookahead(&self) -> usize {
        if let Some(opus) = &self.opus {
            return opus.lookahead() as usize;
        }
        #[cfg(feature = "silk")]
        if self.silk_core_delay > 0 {
            return self.silk_core_delay;
        }
        #[cfg(feature = "silk")]
        return self.silk_input_delay
            + self.silk_delay_line.len() / channel_count(self.config.channels);
        #[cfg(not(feature = "silk"))]
        0
    }

    /// Encode one complete frame of normalized, interleaved PCM.
    ///
    /// # Errors
    /// * Returns `Unsupported` for a finished encoder, wrong input length,
    ///   non-finite PCM, or PCM outside -1..=1.
    /// * Returns an error if entropy coding exceeds the configured packet budget.
    ///   State is unchanged on error.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        if self.finished
            || pcm.len() != self.config.frame_size * channel_count(self.config.channels)
            || pcm.iter().any(|x| !x.is_finite() || x.abs() > 1.0)
        {
            return Err(Error::Unsupported(
                "invalid encoder PCM frame or encoder already finished".into(),
            ));
        }
        let mut next = self.clone();
        let packet = next.encode_frame(pcm)?;
        next.started = true;
        *self = next;
        Ok(packet)
    }

    /// Flush the analysis overlap, returning one padded packet if audio was supplied.
    /// Repeated calls return an empty vector. Empty streams produce no packets.
    ///
    /// Container writers must retain the original input sample count when
    /// computing the final granule position: flush padding is not input audio.
    ///
    /// # Errors
    /// * Returns an error if the final packet exceeds its entropy budget; state
    ///   is unchanged and flushing can be retried.
    pub fn finish(&mut self) -> Result<Vec<Vec<u8>>> {
        if self.finished {
            return Ok(Vec::new());
        }
        let mut next = self.clone();
        let mut packets = Vec::new();
        if self.started {
            let silence = vec![0.0; self.config.frame_size * channel_count(self.config.channels)];
            for _ in 0..self.lookahead().div_ceil(self.config.frame_size) {
                packets.push(next.encode_frame(&silence)?);
            }
        }
        next.finished = true;
        *self = next;
        Ok(packets)
    }

    /// Code one validated frame.
    fn encode_frame(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        let frame_size = self.config.frame_size;
        if let Some(opus) = self.opus.as_mut() {
            return Self::encode_opus(opus, pcm, frame_size);
        }
        #[cfg(feature = "silk")]
        {
            let packet = self.encode_silk(pcm)?;
            // CBR: like libopus (`opus_packet_pad`), pad short packets to
            // exactly their size.
            if packet.len() < self.packet_bytes {
                return packet::pad(&packet, self.packet_bytes);
            }
            Ok(packet)
        }
        #[cfg(not(feature = "silk"))]
        Err(adaptive::unavailable("missing encoder"))
    }

    /// One packet of the standalone SILK encoder: `dc_reject` for the
    /// libopus core, the delay line and input conversion of the native
    /// search path.
    #[cfg(feature = "silk")]
    fn encode_silk(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        let filtered;
        let pcm = if self.silk_core_delay > 0 {
            filtered = self.silk_dc_reject(pcm);
            filtered.as_slice()
        } else {
            pcm
        };
        let delayed;
        let pcm = if self.silk_delay_line.is_empty() {
            pcm
        } else {
            // Shift the input through libopus's encoder delay.
            self.silk_delay_line.extend_from_slice(pcm);
            delayed = self
                .silk_delay_line
                .drain(..pcm.len())
                .collect::<Vec<f32>>();
            delayed.as_slice()
        };
        let converted;
        let pcm = if let Some(input) = &mut self.silk_input {
            converted = input.process(pcm)?;
            converted.as_slice()
        } else {
            pcm
        };
        self.silk
            .as_mut()
            .ok_or_else(|| adaptive::unavailable("missing SILK state"))?
            .encode(pcm)
    }

    /// libopus's fixed-point `dc_reject` (3 Hz), applied by the audio
    /// application ahead of SILK, on the 16-bit input grid.
    #[cfg(feature = "silk")]
    #[cfg(feature = "silk")]
    fn silk_dc_reject(&mut self, pcm: &[f32]) -> Vec<f32> {
        let channels = channel_count(self.config.channels);
        let rate = self.config.sample_rate as i32;
        let shift = 31 - (rate / 12).leading_zeros() as i32;
        let mut out = Vec::with_capacity(pcm.len());
        for frame in pcm.chunks_exact(channels) {
            for (channel, &sample) in frame.iter().enumerate() {
                #[allow(clippy::cast_possible_truncation)]
                let x = ((f64::from(sample) * 32768.0)
                    .round()
                    .clamp(-32768.0, 32767.0) as i32)
                    << 14;
                let memory = &mut self.silk_dc_memory[channel];
                let y = x - *memory;
                *memory += (x - *memory + (1 << (shift - 1))) >> shift;
                let value = ((y + (1 << 13)) >> 14).clamp(-32767, 32767);
                #[allow(clippy::cast_precision_loss)]
                out.push(value as f32 / 32768.0);
            }
        }
        out
    }
}

const fn channel_count(channels: Channels) -> usize {
    match channels {
        Channels::Mono => 1,
        Channels::Stereo => 2,
    }
}

/// Largest useful native SILK bitrate; higher requests are clamped. libopus
/// likewise caps each SILK channel's target rate (at 80 kbit/s) and pads.
#[cfg(feature = "silk")]
const SILK_MAX_BITRATE: u32 = 128_000;

/// Lowest native SILK bitrate; lower requests are clamped up to it.
///
/// libopus never targets less than 5 kbit/s per SILK channel
/// (`MIN_TARGET_RATE_BPS` in `enc_API.c`), so its forced-SILK streams below
/// that carry almost nothing. From 20 ms the native floor is libopus's,
/// 5 kbit/s per channel. Ten-millisecond packets need more: mono 7.2 kbit/s
/// (9 bytes; at 8 bytes a loud chirp does not fit) and stereo 10.4 kbit/s
/// (13 bytes, which low-rate stereo input codes as a mono downmix).
#[cfg(feature = "silk")]
const fn silk_minimum_bitrate(channels: Channels, frame_size_48k: usize) -> u32 {
    match (channels, frame_size_48k) {
        (Channels::Mono, 480) => 7_200,
        (Channels::Stereo, 480) => 10_400,
        (Channels::Mono, _) => 5_000,
        (Channels::Stereo, _) => 10_000,
    }
}

/// Frame duration in 48 kHz samples.
///
/// # Errors
/// * Returns `InvalidArgument` for a duration libopus rejects with
///   `OPUS_BAD_ARG`: anything but 2.5/5/10/20/40/60/80/100/120 ms.
fn frame_size_48k(config: EncoderConfig) -> Result<usize> {
    match config
        .frame_size
        .checked_mul(rate_factor(config.sample_rate))
    {
        Some(size @ (120 | 240 | 480 | 960 | 1920 | 2880 | 3840 | 4800 | 5760)) => Ok(size),
        _ => Err(Error::InvalidArgument(format!(
            "frame size {} is not a legal Opus duration at {} Hz",
            config.frame_size, config.sample_rate as u32
        ))),
    }
}

/// Smallest hybrid packet in bytes; lower explicit requests are raised to it.
///
/// libopus limits SILK/hybrid streams to wideband (coding forced hybrid as
/// SILK) when the CBR packet rate, `frame_rate * bytes * 8` with the integer
/// frame rate, is below 15,000 bits/s; this is the smallest packet at or
/// above that rate, for mono and stereo input alike: below libopus's stereo
/// threshold stereo input is coded as a mono stream (see
/// [`libopus_codes_mono`]).
#[cfg(feature = "hybrid")]
const fn hybrid_minimum_bytes(frame_size_48k: usize) -> usize {
    let mut bytes = 1;
    while packet::libopus_max_rate(bytes, frame_size_48k) < 15_000 {
        bytes += 1;
    }
    bytes
}

/// The Opus layer port's `BANDWIDTH_*` for `bandwidth`.
const fn fix_bandwidth(bandwidth: crate::Bandwidth) -> i32 {
    match bandwidth {
        crate::Bandwidth::Narrowband => fix::BANDWIDTH_NARROWBAND,
        crate::Bandwidth::Mediumband => fix::BANDWIDTH_MEDIUMBAND,
        crate::Bandwidth::Wideband => fix::BANDWIDTH_WIDEBAND,
        crate::Bandwidth::SuperWideband => fix::BANDWIDTH_SUPERWIDEBAND,
        crate::Bandwidth::Fullband => fix::BANDWIDTH_FULLBAND,
    }
}

/// libopus `OPUS_SET_BITRATE` normalization: zero is invalid, and other
/// requests are clamped to 500..=300,000 bits/s per channel.
///
/// # Errors
/// * Returns `InvalidArgument` for a zero bitrate.
fn requested_bitrate(config: EncoderConfig) -> Result<u32> {
    if config.bitrate == 0 {
        return Err(Error::InvalidArgument("bitrate must be positive".into()));
    }
    Ok(config
        .bitrate
        .clamp(500, 300_000 * channel_count(config.channels) as u32))
}

const fn rate_factor(rate: SampleRate) -> usize {
    match rate {
        SampleRate::Hz8000 => 6,
        SampleRate::Hz12000 => 4,
        SampleRate::Hz16000 => 3,
        SampleRate::Hz24000 => 2,
        SampleRate::Hz48000 => 1,
    }
}
