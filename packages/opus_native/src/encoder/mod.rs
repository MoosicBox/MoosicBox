//! Native Opus audio encoding.
//!
//! The initial encoder targets constant-rate, long-window CELT packets. Analysis,
//! energy quantization, algebraic pulse quantization and entropy coding run in Rust;
//! no platform codec is used. Explicit SILK and hybrid paths use integer LPC
//! and excitation coding. Voiced SILK pitch/LTP optimization is not implemented.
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
mod allocation;
pub use adaptive::{EncoderControl, EncoderMode};

#[cfg(test)]
std::thread_local! {
    static HYBRID_TEST_ENERGY_DB: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
    static RD_UNFACTORED_REFERENCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RD_VERIFY_CANDIDATES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
mod analysis;
mod celt;
#[cfg(feature = "silk")]
mod fix;
#[cfg(all(test, feature = "silk"))]
mod fix_tests;
#[cfg(feature = "hybrid")]
mod hybrid;
mod packet;
mod quantize;
mod resample;
#[cfg(feature = "silk")]
mod silk;

use crate::celt::constants::{CELT_BINS_2_5MS, ENERGY_PROB_MODEL};
use crate::range::{RangeEncoder, RangeEncoderError};
use crate::{Channels, Error, Result, SampleRate};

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
/// [`Self::new_auto`] enables frame-boundary runtime policy without changing input framing.
///
/// Supply exactly one frame of normalized interleaved PCM to [`Self::encode`].
/// The caller must trim the initial [`Self::lookahead`] samples and the padded
/// final packet using container granule positions, rather than dropping packets.
#[derive(Clone)]
// Independent lifecycle and construction flags; none is a combinable mode.
#[allow(clippy::struct_excessive_bools)]
pub struct Encoder {
    config: EncoderConfig,
    adaptive: Option<adaptive::Adaptive>,
    #[cfg(feature = "hybrid")]
    adaptive_low: Vec<f32>,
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
    #[cfg(feature = "hybrid")]
    hybrid: Option<hybrid::LowBand>,
    #[cfg(feature = "hybrid")]
    hybrid_input: Option<resample::Interpolator>,
    #[cfg(feature = "hybrid")]
    practical: Option<Box<hybrid::PracticalSynthesis>>,
    #[cfg(feature = "hybrid")]
    hybrid_energy_db: i32,
    #[cfg(feature = "hybrid")]
    hybrid_tilt_db: i32,
    #[cfg(feature = "hybrid")]
    proposal_amp: f32,
    #[cfg(feature = "hybrid")]
    quick_prefix: bool,
    #[cfg(feature = "hybrid")]
    practical_prefix_bitrate: Option<u32>,
    #[cfg(feature = "hybrid")]
    native_prefix_score: Option<Box<hybrid::NativePrefixScore>>,
    analysis: analysis::Analysis,
    interpolator: resample::Interpolator,
    /// Exclusive CELT end band for non-adaptive CELT packets (21 = fullband).
    celt_end: usize,
    /// Auto constructed outside the adaptive envelope: the mode is fixed.
    auto_fixed: bool,
    finished: bool,
    started: bool,
    /// libopus CBR packet size (TOC included) that packets are padded to;
    /// zero for unpadded constituent frames.
    packet_bytes: usize,
    /// libopus's effective CBR bitrate for the packet size, reported by
    /// [`Self::bitrate`]. `config.bitrate` is the per-frame coding rate.
    effective_bitrate: u32,
    /// Constituent-frame encoder of a multi-frame packet.
    multiframe: Option<Box<Self>>,
    /// Multi-frame packets too small to code: libopus emits TOC-only frames.
    plc: bool,
    /// Stereo input coded as a mono stream of its downmix, as libopus codes
    /// stereo below its stereo threshold. `config` describes the mono stream.
    downmix: bool,
    /// Decoder band energies mirrored for inter-predicted CELT energy coding.
    celt_history: Option<quantize::EnergyHistory>,
    /// Decoder mirror ranking the spreading of CELT frames below ten bytes
    /// per channel by their reconstruction.
    celt_synthesis: Option<Box<CeltSynthesis>>,
    /// The libopus-faithful Opus layer port coding this stream, when the
    /// mode has been switched to it.
    #[cfg(feature = "silk")]
    opus: Option<Box<fix::OpusEncoder>>,
    /// The requested controls of a Hybrid or Auto stream coded by the
    /// Opus layer port, and whether [`Self::set_control`] may change them
    /// (Auto).
    #[cfg(feature = "hybrid")]
    opus_control: Option<(EncoderControl, bool)>,
}

/// A decoder fed every packet, with the input delayed to its output.
#[derive(Clone)]
struct CeltSynthesis {
    decoder: crate::Decoder,
    delayed: Vec<f32>,
}

#[cfg(feature = "hybrid")]
struct PracticalCandidate {
    #[cfg(test)]
    bias: i32,
    /// Ranking distortion: plain or release-weighted SSE, or segmental SSE.
    error: i128,
    encoder: Encoder,
    synthesis: crate::Decoder,
    packet: Vec<u8>,
}

#[derive(Clone)]
// Independent per-packet coding flags; none is a combinable mode.
#[allow(clippy::struct_excessive_bools)]
struct PreparedCeltFrame {
    joint_hybrid: bool,
    range: RangeEncoder,
    spectrum: Vec<Vec<i32>>,
    target_energy: Vec<i32>,
    energy: Vec<i32>,
    transient: bool,
    /// libopus CELT silence: a digitally silent CELT-only frame is coded as
    /// the silence flag alone (the rest of the packet is zero padding).
    silence: bool,
    hybrid: bool,
    channels: usize,
    lm: usize,
    bytes: usize,
    bitrate: u32,
    start: usize,
    end: usize,
}

fn entropy(error: RangeEncoderError) -> Error {
    Error::Unsupported(format!("CELT encoder entropy coding: {error}"))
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
    /// `(L+R)/2` downmix, which decoders output on both channels. Such an
    /// encoder keeps its constructor controls.
    ///
    /// # Errors
    /// * Returns `InvalidArgument` for a zero bitrate or a frame duration
    ///   libopus rejects (anything but 2.5/5/10/20/40/60/80/100/120 ms).
    pub fn new(config: EncoderConfig) -> Result<Self> {
        #[allow(unused_mut)]
        let mut encoder = Self::new_native_celt(config)?;
        #[cfg(feature = "silk")]
        encoder.attach_opus(
            config,
            fix::APPLICATION_RESTRICTED_LOWDELAY,
            fix::MODE_CELT_ONLY,
        )?;
        Ok(encoder)
    }

    /// Code the stream with the Opus layer port: libopus's `opus_encode`
    /// at `application`, CBR at the requested bitrate, `force_mode`.
    #[cfg(feature = "silk")]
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
    #[cfg(feature = "silk")]
    fn encode_opus(opus: &mut fix::OpusEncoder, pcm: &[f32], frame_size: usize) -> Result<Vec<u8>> {
        let samples: Vec<i16> = pcm
            .iter()
            .map(|&x| (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16)
            .collect();
        opus.encode(&samples, frame_size, packet::MAX_PACKET_BYTES)
            .map_err(|e| Error::Unsupported(format!("Opus encoder: {e:?}")))
    }

    fn new_native_celt(config: EncoderConfig) -> Result<Self> {
        let size = frame_size_48k(config)?;
        let mut config = EncoderConfig {
            bitrate: requested_bitrate(config)?,
            ..config
        };
        let bytes = packet::cbr_bytes(config.bitrate, size);
        // libopus emits TOC-only packets before its stereo decision, so
        // those keep the input layout.
        if libopus_codes_mono(config, packet::cbr_bitrate(bytes, size), size)
            && !packet::libopus_plc(bytes, size)
        {
            config.channels = Channels::Mono;
            let mut encoder = Self::new_celt_layout(config, size)?;
            encoder.downmix = true;
            return Ok(encoder);
        }
        Self::new_celt_layout(config, size)
    }

    /// CELT encoder for the stream layout `config` describes.
    fn new_celt_layout(config: EncoderConfig, size: usize) -> Result<Self> {
        if size <= 960 {
            return Self::new_celt_frame(config);
        }
        let bytes = packet::cbr_bytes(config.bitrate, size);
        let celt_end = celt_end_band(libopus_bandwidth(
            EncoderConfig {
                bitrate: packet::cbr_bitrate(bytes, size),
                ..config
            },
            size,
        ));
        let mut encoder = Self::new_multiframe(config, bytes, 960, Self::new_celt_frame)?;
        encoder.celt_end = celt_end;
        if let Some(inner) = &mut encoder.multiframe {
            inner.celt_end = celt_end;
        }
        Ok(encoder)
    }

    /// CELT encoder for one coded frame (at most 20 ms) at a clamped request.
    fn new_celt_frame(mut config: EncoderConfig) -> Result<Self> {
        let factor = rate_factor(config.sample_rate);
        let size = frame_size_48k(config)?;
        if size > 960 {
            return Err(Error::Unsupported("a CELT frame is at most 20 ms".into()));
        }
        let bytes = packet::cbr_bytes(config.bitrate, size);
        let effective_bitrate = packet::cbr_bitrate(bytes.max(1), size);
        // Follow libopus's input- and rate-dependent CELT bandwidth so bits
        // are not spent on bands the input cannot contain (above its Nyquist
        // rate) or that a low budget cannot carry. At 48 kHz and the formerly
        // supported rates this is fullband, so those packets are unchanged.
        let celt_end = celt_end_band(libopus_bandwidth(
            EncoderConfig {
                bitrate: effective_bitrate,
                ..config
            },
            size,
        ));
        config.bitrate = packet::frame_bitrate(bytes.min(packet::MAX_FRAME_BYTES), size);
        let mut encoder = Self {
            config,
            adaptive: None,
            #[cfg(feature = "hybrid")]
            adaptive_low: Vec::new(),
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
            #[cfg(feature = "hybrid")]
            hybrid: None,
            #[cfg(feature = "hybrid")]
            hybrid_input: None,
            #[cfg(feature = "hybrid")]
            practical: None,
            #[cfg(feature = "hybrid")]
            hybrid_energy_db: 0,
            #[cfg(feature = "hybrid")]
            hybrid_tilt_db: 0,
            #[cfg(feature = "hybrid")]
            proposal_amp: 1.,
            #[cfg(feature = "hybrid")]
            quick_prefix: false,
            #[cfg(feature = "hybrid")]
            practical_prefix_bitrate: None,
            #[cfg(feature = "hybrid")]
            native_prefix_score: None,
            analysis: analysis::Analysis::new(channel_count(config.channels)),
            interpolator: resample::Interpolator::new_zero_stuffed(
                channel_count(config.channels),
                factor,
            ),
            celt_end,
            auto_fixed: false,
            finished: false,
            started: false,
            packet_bytes: bytes.max(1),
            effective_bitrate,
            multiframe: None,
            plc: false,
            downmix: false,
            celt_history: None,
            celt_synthesis: None,
            #[cfg(feature = "silk")]
            opus: None,
            #[cfg(feature = "hybrid")]
            opus_control: None,
        };
        let payload = (config.bitrate as usize * size / 384_000).saturating_sub(1);
        let channels = channel_count(config.channels);
        // Below libopus's low-bitrate boundary (a 64 kbit/s CELT equivalent
        // rate, where `alloc_trim_analysis` also changes regime) intra-only
        // band energies take a large share of the frame: code them as
        // libopus does, inter-predicted from the previous frame. Higher
        // rates keep their established intra coding.
        let lm = i64::from((size / 120).ilog2());
        let equiv_rate =
            ((payload as i64 * 400) << (3 - lm)) - (40 * channels as i64 + 20) * ((400 >> lm) - 50);
        if equiv_rate < 64_000 {
            encoder.celt_history = Some(quantize::EnergyHistory::new());
        }
        if (2..10 * channels).contains(&payload) {
            encoder.celt_synthesis = Some(Box::new(CeltSynthesis {
                decoder: crate::Decoder::new(config.sample_rate, config.channels)?,
                delayed: vec![0.0; encoder.lookahead() * channels],
            }));
        }
        Ok(encoder)
    }

    /// Packet of several coded frames, as libopus's `encode_multiframe_packet`
    /// forms it for durations longer than one frame: each constituent frame
    /// gets libopus's CBR frame budget and the joined packet is padded to
    /// exactly `bytes`.
    fn new_multiframe(
        config: EncoderConfig,
        bytes: usize,
        frame_size_48k: usize,
        build: impl FnOnce(EncoderConfig) -> Result<Self>,
    ) -> Result<Self> {
        let size = self::frame_size_48k(config)?;
        let frames = size / frame_size_48k;
        let frame_bytes = packet::multiframe_frame_bytes(bytes, frames, frame_size_48k).max(3);
        let mut inner = build(EncoderConfig {
            frame_size: config.frame_size / frames,
            bitrate: packet::frame_bitrate(frame_bytes, frame_size_48k),
            ..config
        })?;
        inner.packet_bytes = 0;
        let mut encoder = Self::new_celt_frame(EncoderConfig {
            frame_size: config.frame_size / frames,
            ..config
        })?;
        encoder.config = EncoderConfig {
            bitrate: packet::cbr_bitrate(bytes, size),
            ..config
        };
        encoder.celt_end = inner.celt_end;
        encoder.effective_bitrate = encoder.config.bitrate;
        encoder.packet_bytes = bytes.max(1);
        encoder.plc = packet::libopus_plc(bytes, size);
        encoder.multiframe = Some(Box::new(inner));
        Ok(encoder)
    }

    /// Construct an explicit mono/stereo SILK encoder.
    ///
    /// Like libopus, the bitrate is a request rather than a validated range:
    /// it is clamped to the native SILK range (see [`Self::bitrate`] for the
    /// effective value), rounded to libopus's CBR packet size. The upper
    /// bound is 128,000 bits/s; the lower bound is libopus's 5,000 bits/s per
    /// channel from 20 ms, and for 10 ms the lowest rate at which native SILK
    /// fits every frame (7,200 bits/s mono, 10,400 stereo). As in libopus,
    /// CBR packets are padded to exactly their size. Packets above 20 ms
    /// carry 20 ms SILK frames (libopus uses one 40/60 ms SILK frame, or two
    /// for 80/120 ms).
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
        let mut encoder = Self::new_celt_frame(EncoderConfig::default())?;
        // Input that libopus codes as SILK is coded by the libopus SILK core
        // (see `SilkEncoder::enable_core`), whose whole path (resampler,
        // encoder and decoder) has libopus's delay.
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
            // libopus codes this request as hybrid; the search path keeps its
            // native conversion.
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
        let mut encoder = Self::new_native_celt(config)?;
        encoder.config = config;
        encoder.downmix = false;
        encoder.multiframe = None;
        encoder.plc = false;
        encoder.effective_bitrate = config.bitrate;
        encoder.packet_bytes = packet::cbr_bytes(config.bitrate, size);
        encoder.attach_opus(config, fix::APPLICATION_AUDIO, fix::OPUS_AUTO)?;
        let opus = encoder
            .opus
            .as_mut()
            .ok_or_else(|| adaptive::unavailable("missing Opus encoder"))?;
        opus.set_strict_mode(true);
        opus.set_silence_coding(
            silk::fix::SilenceCoding::Native,
            silk::fix::SilenceCoding::GainOnly,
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

    /// Hybrid encoder for one 10/20 ms frame coded at exactly `config.bitrate`.
    #[cfg(feature = "hybrid")]
    #[allow(dead_code)] // Removed with the old Hybrid/Auto paths next.
    fn new_hybrid_frame(config: EncoderConfig) -> Result<Self> {
        let factor = rate_factor(config.sample_rate);
        // Practical rates share the transactional native-scored cold-entry path.
        // Higher rates retain their established packet construction.
        if config.bitrate <= 128_000 {
            let mut encoder = Self::new_auto_layout(config, false)?;
            let state = encoder
                .adaptive
                .as_mut()
                .ok_or_else(|| adaptive::unavailable("missing adaptive Hybrid state"))?;
            state.control = EncoderControl {
                mode: EncoderMode::Hybrid,
                bitrate: config.bitrate,
                bandwidth: crate::Bandwidth::Fullband,
            };
            state.fixed_controls = true;
            return Ok(encoder);
        }
        let mut encoder = Self::new_celt_frame(config)?;
        // The established high-rate hybrid layout is fullband at 24 kHz too.
        encoder.celt_end = 21;
        encoder.silk = Some(silk::SilkEncoder::new(EncoderConfig {
            sample_rate: SampleRate::Hz16000,
            frame_size: config.frame_size * factor / 3,
            bitrate: hybrid::packet_lowband_bitrate(
                config.bitrate,
                config.channels,
                config.frame_size * factor,
            ),
            ..config
        })?);
        encoder.hybrid = Some(hybrid::LowBand::new(channel_count(config.channels))?);
        if factor > 1 {
            encoder.hybrid_input = Some(resample::Interpolator::new(
                channel_count(config.channels),
                factor,
            ));
            encoder.interpolator = resample::Interpolator::new(channel_count(config.channels), 1);
        }
        Ok(encoder)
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
        config.bitrate =
            packet::cbr_bitrate(packet::cbr_bytes(requested_bitrate(config)?, size), size);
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

    // Qualifying is retained for historical test callers; every admitted layout
    // uses the same production synthesis history.
    #[cfg(feature = "hybrid")]
    #[allow(dead_code)] // Removed with the old Hybrid/Auto paths next.
    fn new_auto_layout(config: EncoderConfig, _qualifying: bool) -> Result<Self> {
        let factor = rate_factor(config.sample_rate);
        if !matches!(
            config.sample_rate,
            SampleRate::Hz24000 | SampleRate::Hz48000
        ) || !matches!(config.frame_size * factor, 480 | 960)
        {
            return Err(adaptive::unavailable(
                "practical layout requires 24/48 kHz, 10/20 ms",
            ));
        }
        let mut encoder = Self::new_celt_frame(config)?;
        encoder.adaptive = Some(adaptive::Adaptive::new(
            config.bitrate,
            channel_count(config.channels) as u32,
            config.sample_rate as u32 / config.frame_size as u32,
        ));
        {
            // Start synthesis with the first packet, including CELT warm-up,
            // so later practical controls never enter with a cold shadow.
            encoder.practical = Some(Box::new(hybrid::PracticalSynthesis::with_layout(
                config.sample_rate,
                config.channels,
                hybrid::DELAY / factor + if factor > 1 { 12 } else { 0 },
            )?));
        }
        #[cfg(feature = "hybrid")]
        {
            encoder.hybrid = Some(hybrid::LowBand::new(channel_count(config.channels))?);
            encoder.silk = Some(silk::SilkEncoder::new(EncoderConfig {
                sample_rate: SampleRate::Hz16000,
                frame_size: config.frame_size * factor / 3,
                bitrate: hybrid::packet_lowband_bitrate(
                    config.bitrate,
                    config.channels,
                    config.frame_size * factor,
                ),
                ..config
            })?);
            if factor > 1 {
                encoder.hybrid_input = Some(resample::Interpolator::new(
                    channel_count(config.channels),
                    factor,
                ));
                encoder.interpolator =
                    resample::Interpolator::new(channel_count(config.channels), 1);
            }
        }
        Ok(encoder)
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
        #[cfg(feature = "silk")]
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
                ),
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

    /// The mode a practical (adaptive) encoder codes for its current request:
    /// Auto above libopus's CELT threshold (from 128 kbit/s) is CELT.
    #[cfg(feature = "hybrid")]
    fn practical_mode(&self) -> EncoderMode {
        self.adaptive.as_ref().map_or(EncoderMode::Celt, |state| {
            let control = state.control;
            if control.mode == EncoderMode::Auto && state.auto_celt() {
                EncoderMode::Celt
            } else {
                control.mode
            }
        })
    }

    /// Requested runtime controls. Explicit constructors report their fixed mode.
    #[must_use]
    pub fn control(&self) -> EncoderControl {
        #[cfg(feature = "hybrid")]
        if let Some((control, _)) = self.opus_control {
            return control;
        }
        let control = self.multiframe.as_ref().map_or_else(
            || self.single_frame_control(),
            |inner| EncoderControl {
                bitrate: self.effective_bitrate,
                ..inner.control()
            },
        );
        if self.auto_fixed {
            EncoderControl {
                mode: EncoderMode::Auto,
                ..control
            }
        } else {
            control
        }
    }

    fn single_frame_control(&self) -> EncoderControl {
        self.adaptive.as_ref().map_or_else(
            || EncoderControl {
                bitrate: self.effective_bitrate,
                bandwidth: match (self.active_mode(), self.config.sample_rate) {
                    (EncoderMode::Silk, SampleRate::Hz8000) => crate::Bandwidth::Narrowband,
                    (EncoderMode::Silk, SampleRate::Hz12000) => crate::Bandwidth::Mediumband,
                    (EncoderMode::Silk, _) => crate::Bandwidth::Wideband,
                    _ => crate::Bandwidth::Fullband,
                },
                mode: self.active_mode(),
            },
            |state| state.control,
        )
    }

    /// Actual coding mode of the most recently encoded frame (or initial mode).
    #[must_use]
    pub const fn active_mode(&self) -> EncoderMode {
        #[cfg(feature = "silk")]
        if let Some(opus) = &self.opus {
            return match opus.last_mode() {
                fix::MODE_SILK_ONLY => EncoderMode::Silk,
                fix::MODE_HYBRID => EncoderMode::Hybrid,
                _ => EncoderMode::Celt,
            };
        }
        if let Some(inner) = &self.multiframe {
            return inner.active_mode();
        }
        if let Some(state) = &self.adaptive {
            return state.active;
        }
        #[cfg(feature = "hybrid")]
        if self.hybrid.is_some() {
            return EncoderMode::Hybrid;
        }
        #[cfg(feature = "silk")]
        if self.silk.is_some() {
            return EncoderMode::Silk;
        }
        EncoderMode::Celt
    }

    /// Encoder configuration, with the effective bitrate.
    #[must_use]
    pub const fn config(&self) -> EncoderConfig {
        EncoderConfig {
            bitrate: self.effective_bitrate,
            channels: if self.downmix {
                Channels::Stereo
            } else {
                self.config.channels
            },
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

    /// Algorithmic delay in input samples per channel.
    ///
    /// CELT has 120 internal samples of overlap plus input interpolation delay.
    /// SILK includes its same-rate decoder output delay; hybrid aligns both
    /// branches to 384 samples at 48 kHz. Auto retains this delay across modes.
    #[must_use]
    pub const fn lookahead(&self) -> usize {
        #[cfg(feature = "silk")]
        if let Some(opus) = &self.opus {
            return opus.lookahead() as usize;
        }
        if let Some(inner) = &self.multiframe {
            return inner.lookahead();
        }
        if self.adaptive.is_some() {
            let factor = rate_factor(self.config.sample_rate);
            return 384 / factor + if factor > 1 { 12 } else { 0 };
        }
        #[cfg(feature = "hybrid")]
        if self.hybrid.is_some() {
            let factor = rate_factor(self.config.sample_rate);
            return hybrid::DELAY / factor + if factor > 1 { 12 } else { 0 };
        }
        #[cfg(feature = "silk")]
        if self.silk.is_some() {
            if self.silk_core_delay > 0 {
                return self.silk_core_delay;
            }
            return self.silk_input_delay
                + self.silk_delay_line.len() / channel_count(self.config.channels);
        }
        let factor = rate_factor(self.config.sample_rate);
        120 / factor + if factor > 1 { 12 } else { 0 }
    }

    /// Encode one complete frame of normalized, interleaved PCM.
    ///
    /// # Errors
    /// * Returns `Unsupported` for a finished encoder, wrong input length,
    ///   non-finite PCM, or PCM outside -1..=1.
    /// * Returns an error if entropy coding exceeds the configured packet budget.
    ///   State is unchanged on error.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        #[cfg(feature = "silk")]
        let channels = channel_count(self.config().channels);
        #[cfg(feature = "silk")]
        if let Some(opus) = self.opus.as_mut() {
            if self.finished
                || pcm.len() != self.config.frame_size * channels
                || pcm.iter().any(|x| !x.is_finite() || x.abs() > 1.0)
            {
                return Err(Error::Unsupported(
                    "invalid encoder PCM frame or encoder already finished".into(),
                ));
            }
            let mut next = opus.clone();
            let packet = Self::encode_opus(&mut next, pcm, self.config.frame_size)?;
            *opus = next;
            self.started = true;
            return Ok(packet);
        }
        if self.finished
            || pcm.len() != self.config.frame_size * channel_count(self.config().channels)
            || pcm.iter().any(|x| !x.is_finite() || x.abs() > 1.0)
        {
            return Err(Error::Unsupported(
                "invalid encoder PCM frame or encoder already finished".into(),
            ));
        }
        let mixed;
        let pcm = if self.downmix {
            // Exact in f32 for PCM on the 16-bit grid; SILK and CELT see the
            // same (L+R)/2 downmix libopus forms for a mono stream.
            mixed = pcm
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[left, right]| (left + right) * 0.5)
                .collect::<Vec<_>>();
            &mixed[..]
        } else {
            pcm
        };
        let mut next = self.clone();
        let packet = next.encode_prepared(pcm)?;
        *self = next;
        Ok(packet)
    }

    /// Encode one validated frame (or packet of frames), without rollback.
    fn encode_prepared(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        #[cfg(feature = "hybrid")]
        // At the native CELT clock, analyse the same signed PCM grid as practical
        // synthesis. Lower-rate inputs retain their precision through
        // interpolation, except near-silent frames (peak below four LSB): there
        // sub-LSB detail would be coded as noise, so they take the 16-bit grid
        // libopus receives and reproduce their rounded samples.
        let cleaned;
        #[cfg(feature = "hybrid")]
        let pcm = if self.practical.is_some()
            && self.practical_mode() == EncoderMode::Celt
            && (self.config.sample_rate == SampleRate::Hz48000
                || pcm.iter().all(|v| v.abs() < 4.0 / 32768.0))
        {
            cleaned = pcm
                .iter()
                .map(|&v| (v * 32768.0).round().clamp(-32768.0, 32767.0) / 32768.0)
                .collect::<Vec<_>>();
            &cleaned[..]
        } else {
            pcm
        };
        let packet = self.encode_frame(pcm, false)?;
        self.started = true;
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
        #[cfg(feature = "silk")]
        let channels = channel_count(self.config().channels);
        #[cfg(feature = "silk")]
        if let Some(opus) = self.opus.as_mut() {
            let mut next = opus.clone();
            let mut packets = Vec::new();
            if self.started {
                let frame = self.config.frame_size;
                let silence = vec![0.0; frame * channels];
                for _ in 0..(next.lookahead() as usize).div_ceil(frame) {
                    packets.push(Self::encode_opus(&mut next, &silence, frame)?);
                }
            }
            *opus = next;
            self.finished = true;
            return Ok(packets);
        }
        let mut next = self.clone();
        let mut packets = Vec::new();
        if self.started {
            for _ in 0..self.lookahead().div_ceil(self.config.frame_size) {
                packets.push(next.encode_frame(
                    &vec![0.0; self.config.frame_size * channel_count(self.config.channels)],
                    true,
                )?);
            }
        }
        next.finished = true;
        *self = next;
        Ok(packets)
    }

    fn encode_frame(&mut self, pcm: &[f32], flush: bool) -> Result<Vec<u8>> {
        if self.multiframe.is_some() {
            return self.encode_multiframe(pcm, flush);
        }
        let packet = self.encode_single_frame(pcm, flush)?;
        // CBR: like libopus (`opus_packet_pad`), pad short packets of every
        // mode to exactly their size.
        if packet.len() < self.packet_bytes {
            return packet::pad(&packet, self.packet_bytes);
        }
        Ok(packet)
    }

    /// Split a multi-frame packet into its coded frames and join them with
    /// libopus's CBR framing.
    fn encode_multiframe(&mut self, pcm: &[f32], flush: bool) -> Result<Vec<u8>> {
        let inner = self
            .multiframe
            .as_deref_mut()
            .ok_or_else(|| adaptive::unavailable("missing constituent-frame encoder"))?;
        let frame = inner.config.frame_size * channel_count(inner.config.channels);
        let count = pcm.len() / frame;
        if self.plc {
            // libopus's TOC-only packet: two 20 ms frames for 40 ms (code
            // 1), otherwise code 3 with 50/frame_rate frames, then CBR padding.
            let size = self.config.frame_size * rate_factor(self.config.sample_rate);
            let frames = if size == 1920 {
                2
            } else {
                50 / (48_000 / size)
            };
            let toc = libopus_plc_toc(960, inner.config.channels);
            let minimum = if frames == 2 { 1 } else { 2 };
            return packet::repacketize(
                &vec![vec![toc]; frames],
                self.packet_bytes.max(minimum),
                true,
            );
        }
        let mut frames = Vec::with_capacity(count);
        for part in pcm.chunks_exact(frame) {
            frames.push(if flush {
                inner.encode_frame(part, true)?
            } else {
                inner.encode_prepared(part)?
            });
            inner.started = true;
        }
        packet::repacketize(&frames, self.packet_bytes, true)
    }

    #[allow(clippy::too_many_lines)] // Ordered CELT packet entropy stages.
    fn encode_single_frame(
        &mut self,
        pcm: &[f32],
        #[cfg_attr(not(feature = "hybrid"), allow(unused_variables))] flush: bool,
    ) -> Result<Vec<u8>> {
        #[cfg(feature = "hybrid")]
        if self.practical.is_some() {
            return self.encode_practical_frame(pcm, flush);
        }
        self.encode_frame_inner(pcm)
    }

    #[cfg(feature = "hybrid")]
    #[allow(clippy::too_many_lines)] // Bounded transactional RD loop commits packet, predictive state and synthesis together.
    fn encode_practical_frame(&mut self, pcm: &[f32], flush: bool) -> Result<Vec<u8>> {
        #[cfg(test)]
        if hybrid::POOL48.get() {
            hybrid::POOL48_EVALUATIONS.set(0);
        }
        // Remove the boxed synthesis snapshot before cloning encoder candidates.
        // The public encode/finish transaction owns rollback if all trials fail.
        let mut shadow = self
            .practical
            .take()
            .ok_or_else(|| adaptive::unavailable("missing practical synthesis"))?;
        let target = shadow.target(pcm);
        let requested = self
            .adaptive
            .as_ref()
            .ok_or_else(|| adaptive::unavailable("practical synthesis requires adaptive state"))?
            .control;
        // Code what the request resolves to (Auto above libopus's threshold
        // is CELT); the stored control stays the caller's request.
        let control = EncoderControl {
            mode: self.practical_mode(),
            ..requested
        };
        // Per-subframe gains in the ranked stereo prefixes lift the 48 kHz
        // low-rate decay tails. At 24 kHz and from 64 kbit/s the established
        // split searches are tuned around frame-constant gains, and plans
        // there cost quality.
        if let Some(silk) = self.silk.as_mut() {
            silk.prefix_gains =
                if self.config.sample_rate == SampleRate::Hz48000 && control.bitrate < 64_000 {
                    silk::PrefixGains::Planned
                } else {
                    silk::PrefixGains::Constant
                };
        }
        let internal_size = self.config.frame_size * rate_factor(self.config.sample_rate);
        let eligible = matches!(
            self.config.sample_rate,
            SampleRate::Hz24000 | SampleRate::Hz48000
        ) && matches!(internal_size, 480 | 960)
            && matches!(
                control.bandwidth,
                crate::Bandwidth::SuperWideband | crate::Bandwidth::Fullband
            )
            && (PRACTICAL_MIN_BITRATE..=128_000).contains(&control.bitrate)
            && matches!(control.mode, EncoderMode::Auto | EncoderMode::Hybrid);
        let departing = self.active_mode() == EncoderMode::Hybrid
            && control.mode == EncoderMode::Celt
            && control.bitrate <= 64_000;
        let nominal =
            hybrid::packet_lowband_bitrate(control.bitrate, self.config.channels, internal_size);
        // Share the delayed target boundary across all suffixes. Only the zero-input
        // SILK proposal needs an extra prefix; it uses the nominal packet split.
        let split = if eligible
            && internal_size == 480
            && (64_000..128_000).contains(&control.bitrate)
            && matches!(
                (self.config.sample_rate, self.config.channels),
                (SampleRate::Hz48000, Channels::Mono) | (SampleRate::Hz24000, Channels::Stereo)
            ) {
            hybrid::release_start(&target)
        } else {
            target.len()
        };
        let release = split < target.len();
        // When the buffered input falls to digital silence, compare both higher and
        // lower CELT energy before the delayed tail reaches the packet boundary.
        let ending = eligible
            && internal_size == 480
            && pcm[pcm.len() / 2..].iter().all(|&v| v == 0.)
            && pcm[..pcm.len() / 2]
                .iter()
                .any(|v| v.abs() > 32.0 / 32768.0);
        let budgets = [
            nominal,
            nominal * 3 / 4,
            nominal / 2,
            nominal * 9 / 8,
            nominal * 5 / 4,
        ];
        // At low stereo rates the nominal split reserves bytes for CELT. Also
        // try spending more on SILK when that improves the decoded full frame.
        // Keep nominal first for ties and enforce the same total packet budget.
        let budget_count = if !eligible {
            1
        } else if self.config.channels == Channels::Stereo
            && internal_size == 480
            && control.bitrate < 64_000
        {
            budgets.len()
        } else {
            3
        };
        let mut last_error = None;
        #[cfg(test)]
        let mut phases = [0_u128; 4];
        let mut best: Option<PracticalCandidate> = None;
        // Least plain (or release-weighted) error of any candidate so far.
        // The early exits compare it with the signal power whatever ranks
        // the candidates, so the search expands exactly as with plain SSE.
        let mut least: Option<i128> = None;
        // One immutable synthesis origin/target for this input frame. Budget
        // changes affect parameter selection, never prefix decoding semantics.
        let mut prefix_origin = shadow.decoder.clone();
        if self.active_mode() == EncoderMode::Celt {
            prefix_origin.silk.reset_decoder_state();
            prefix_origin.silk_resamplers.clear();
            prefix_origin.silk_resampler_input_rate = 0;
        }
        let mut prefix_cache = hybrid::NativeScoreCache::default();
        #[cfg(not(test))]
        let share_scores = true;
        #[cfg(test)]
        let share_scores = !hybrid::REFERENCE_CACHE_LIFECYCLE.get();
        let near = eligible
            && internal_size == 480
            && control.bitrate < 64000
            && self.config.sample_rate == SampleRate::Hz48000
            && self.config.channels == Channels::Stereo
            && target.iter().any(|v| v.unsigned_abs() > 2)
            && target.iter().all(|v| v.unsigned_abs() < 128);
        let quiet_fast = eligible
            && internal_size == 480
            && control.bitrate < 64000
            && self.config.sample_rate == SampleRate::Hz48000
            && self.config.channels == Channels::Stereo
            && target.iter().all(|x| x.unsigned_abs() < 128);
        // Try the nominal allocation first. Stop expanding the search when the actual
        // decoded packet has zero error or consumes less than a third of signal power in error.
        let energy: i128 = target.iter().map(|&v| i128::from(v).pow(2)).sum();
        // At low 48 kHz stereo rates rank the candidates of a frame that
        // decays inside itself by block-energy-weighted error, so noise in
        // the quiet tail counts as the next region hears it instead of
        // vanishing under the attack's energy.
        let segmental = eligible
            && internal_size == 480
            && control.bitrate < 64_000
            && self.config.sample_rate == SampleRate::Hz48000
            && self.config.channels == Channels::Stereo
            && split == target.len()
            && hybrid::decays_within(&target);
        // (ranking error, error for the early-exit thresholds)
        let measure = |decoded: &[i16]| {
            let error = hybrid::release_error(decoded, &target, split);
            if segmental {
                (hybrid::segmental_error(decoded, &target), error)
            } else {
                (error, error)
            }
        };
        let shortlist = eligible
            && internal_size == 480
            && control.bitrate == 32_000
            && self.config.channels == Channels::Stereo
            && target.iter().any(|v| v.unsigned_abs() >= 128)
            // At 24 kHz the resampling delay can put an attack or its release
            // on opposite sides of the source and reconstruction windows. Use
            // the quick split only for sustained activity across both windows.
            && (self.config.sample_rate == SampleRate::Hz48000
                || (target.chunks_exact(target.len() / 4).all(|group| {
                    group.iter().any(|v| v.unsigned_abs() >= 128)
                }) && pcm.chunks_exact(pcm.len() / 4).all(|group| {
                    group.iter().any(|v| v.abs() >= 128.0 / 32768.0)
                })));
        // On a padded final packet there is no following predictor state to
        // preserve. Compare the rate-controlled splits against the delayed tail.
        let edge = eligible
            && internal_size == 480
            && control.bitrate == 32_000
            && self.config.channels == Channels::Stereo
            && self.config.sample_rate == SampleRate::Hz24000
            && (flush
                || (target.iter().all(|v| v.unsigned_abs() < 128)
                    && pcm.iter().any(|v| v.abs() >= 1.0 / 32.0)));
        for &quick in if edge {
            &[true][..]
        } else if quiet_fast || shortlist {
            &[true, false][..]
        } else {
            &[false][..]
        } {
            for (amp, budget) in (if release {
                &[1., 0.][..]
            } else if near && !quick {
                &[1., 0.66, 1.33][..]
            } else {
                &[1.][..]
            })
            .iter()
            .flat_map(|&a| budgets[..budget_count].iter().map(move |&b| (a, b)))
            {
                if release && amp == 0.0 && budget != nominal {
                    continue;
                }
                if least.is_some_and(|least| {
                    (quiet_fast && (least == 0 || least * 3 < energy))
                        || ((shortlist || edge) && least * 2 < energy)
                }) {
                    break;
                }
                if quick && budget != nominal && !edge {
                    continue;
                }
                let mut prepared_state = None;
                let mut prepared_frame = None;
                if eligible {
                    let mut state = self.clone();
                    state.hybrid_energy_db = 0;
                    state.quick_prefix = quick;
                    state.proposal_amp = amp;
                    state.practical_prefix_bitrate = Some(budget);
                    {
                        state.native_prefix_score = Some(Box::new(hybrid::NativePrefixScore {
                            incoming: prefix_origin.clone(),
                            target: target.clone(),
                            cache: std::mem::take(&mut prefix_cache),
                            best: None,
                        }));
                    }
                    // A smaller allocation can be unrepresentable (e.g. SILK's
                    // minimum excitation exceeds its budget). Discard only this
                    // cloned candidate, as for failed suffix candidates below.
                    #[cfg(test)]
                    let phase = std::time::Instant::now();
                    #[cfg(test)]
                    if RD_UNFACTORED_REFERENCE.get() {
                        state.native_prefix_score.as_mut().unwrap().cache.disabled = true;
                    }
                    let prefix_result = state.encode_practical_boundary_prepared(
                        pcm,
                        EncoderControl {
                            mode: EncoderMode::Hybrid,
                            ..control
                        },
                        Some(&mut prepared_frame),
                    );
                    #[cfg(test)]
                    {
                        phases[0] += phase.elapsed().as_nanos();
                    }
                    // Move completed scores out before the five suffix clones.
                    // No scorer callback occurs in a captured CELT suffix. Keep
                    // incoming/target/best for independent prefix verification.
                    if share_scores && let Some(scorer) = &mut state.native_prefix_score {
                        prefix_cache = std::mem::take(&mut scorer.cache);
                    }
                    if let Err(error) = prefix_result {
                        last_error = Some(error);
                        continue;
                    }
                    if budget == nominal
                        && eligible
                        && internal_size == 480
                        // Restrict the additional packet search to the resampled stereo
                        // path; native-rate attacks do not recover complete selectors.
                        && self.config.sample_rate == SampleRate::Hz24000
                        && self.config.channels == Channels::Stereo
                        && self.active_mode() == EncoderMode::Hybrid
                        && (ending
                            || (pcm.iter().all(|&x| x == 0.)
                                && hybrid::release_start(&target) < target.len()))
                        && let Some(f) = prepared_frame.as_ref()
                        && let Some(incoming) = self.silk.as_ref()
                    {
                        for shift in [-16, 8] {
                            let mut silk = incoming.clone();
                            let Ok(range) = silk.decay_prefix(&state.adaptive_low, f.bytes, shift)
                            else {
                                continue;
                            };
                            for db in [-12, 0] {
                                let mut suffix = f.clone();
                                suffix.range = range.clone();
                                for x in &mut suffix.target_energy {
                                    *x += db * 10885;
                                }
                                let Ok(packet) = Self::encode_celt_suffix(suffix, None, None)
                                else {
                                    continue;
                                };
                                let mut dec = shadow.decoder.clone();
                                let mut out = vec![0; target.len()];
                                if packet.len() != 1 + f.bytes
                                    || dec.decode(Some(&packet), &mut out, false).ok()
                                        != Some(self.config.frame_size)
                                {
                                    continue;
                                }
                                let (error, sse) = measure(&out);
                                least = Some(least.map_or(sse, |least| least.min(sse)));
                                if best.as_ref().is_none_or(|old| error < old.error) {
                                    let mut trial = state.clone();
                                    trial.silk = Some(silk.clone());
                                    trial.native_prefix_score = None;
                                    best = Some(PracticalCandidate {
                                        #[cfg(test)]
                                        bias: db,
                                        error,
                                        encoder: trial,
                                        synthesis: dec,
                                        packet,
                                    });
                                }
                            }
                        }
                    }
                    if budget == nominal
                    && eligible
                    // The low-band gain proposals exclude this near-floor regime.
                    && internal_size == 480
                    && self.config.sample_rate == SampleRate::Hz48000
                    && control.bitrate < 64000
                    && target.len() == 960
                    && target.iter().all(|v| v.unsigned_abs() <= 2)
                    && target.iter().any(|&v| v != 0)
                    && let Some(f) = prepared_frame.as_ref()
                    && f.end >= 20
                    {
                        let ch = f.channels;
                        let n = target.len() / ch;
                        let mut analysis = analysis::Analysis::new(ch);
                        let mut prev = vec![0; target.len()];
                        for i in 0..120 * ch {
                            prev[(n - 120) * ch + i] = i32::from(target[i]) * 4096;
                        }
                        analysis.transform(&prev);
                        let mut next = vec![0; target.len()];
                        for i in 0..(n - 120) * ch {
                            next[i] = i32::from(target[120 * ch + i]) * 4096;
                        }
                        let spec = analysis.transform(&next);
                        let (energy, _) = quantize::energies(&spec, f.lm);
                        let left: i64 =
                            target.iter().step_by(2).map(|&v| i64::from(v).pow(2)).sum();
                        let right: i64 = target
                            .iter()
                            .skip(1)
                            .step_by(2)
                            .map(|&v| i64::from(v).pow(2))
                            .sum();
                        let total = left + right;
                        let peak = target
                            .iter()
                            .map(|x| i64::from(x.unsigned_abs()))
                            .max()
                            .unwrap();
                        let crest =
                            (target.len() as i64 * peak * peak / total).max(1).ilog2() as i32;
                        for db in [crest, crest + 3, crest + 6] {
                            for tilt in [-3, 0, 3] {
                                for balance in [0, if right <= left { -6 } else { 6 }] {
                                    let mut alt = f.clone();
                                    alt.spectrum.clone_from(&spec);
                                    alt.target_energy.clone_from(&energy);
                                    for c in 0..ch {
                                        for b in f.start..f.end {
                                            let ix = c * 21 + b;
                                            if b < f.start + 3 {
                                                alt.target_energy[ix] += (db
                                                    + tilt * (b as i32 - f.start as i32 - 1)
                                                    + balance * c as i32)
                                                    * 10885;
                                            } else {
                                                alt.target_energy[ix] = -28 * 65536;
                                            }
                                        }
                                    }
                                    let Ok(packet) = Self::encode_celt_suffix(alt, None, None)
                                    else {
                                        continue;
                                    };
                                    let mut dec = shadow.decoder.clone();
                                    let mut y = vec![0; target.len()];
                                    if dec.decode(Some(&packet), &mut y, false).ok()
                                        != Some(self.config.frame_size)
                                    {
                                        continue;
                                    }
                                    let sse = y
                                        .iter()
                                        .zip(&target)
                                        .map(|(&a, &b)| (i128::from(a) - i128::from(b)).pow(2))
                                        .sum();
                                    least = Some(least.map_or(sse, |least| least.min(sse)));
                                    let e = if segmental {
                                        hybrid::segmental_error(&y, &target)
                                    } else {
                                        sse
                                    };
                                    if best.as_ref().is_none_or(|old| e < old.error) {
                                        best = Some(PracticalCandidate {
                                            #[cfg(test)]
                                            bias: db,
                                            error: e,
                                            encoder: state.clone(),
                                            synthesis: dec,
                                            packet,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    // The unfactored control still needs the alternate near-floor
                    // envelopes above, but must rebuild the prefix for ordinary trials.
                    #[cfg(test)]
                    if RD_UNFACTORED_REFERENCE.get() {
                        prepared_frame = None;
                    }
                    if prepared_frame.is_some() {
                        prepared_state = Some(state);
                    }
                }
                let quiet = self.config.sample_rate == SampleRate::Hz48000
                    && control.bitrate >= 64_000
                    && internal_size == 480
                    && self.config.channels == Channels::Stereo
                    && target.iter().all(|&x| x.unsigned_abs() <= 2);
                let slopes = if quiet && eligible && control.bitrate <= 64_000 {
                    &[0, -3, 3][..]
                } else {
                    &[0][..]
                };
                let biases = if ending {
                    &[0, -1, -2, -3, -6, -12, -24, 3, 6, 12][..]
                } else if quiet {
                    &[0, -1, 1, -2, 2][..]
                } else {
                    &[0, -1, -2, -3, -6][..]
                };
                // Compare spectrally tilted energy targets near the PCM quantization floor.
                // Keep the flat target first and score each finalized packet at equal rate.
                for (slope, db) in slopes
                    .iter()
                    .flat_map(|&s| biases.iter().map(move |&d| (s, d)))
                {
                    if db != 0 && !eligible {
                        continue;
                    }
                    #[cfg(test)]
                    let phase = std::time::Instant::now();
                    let mut trial = prepared_state.as_ref().unwrap_or(self).clone();
                    #[cfg(test)]
                    {
                        phases[1] += phase.elapsed().as_nanos();
                    }
                    #[cfg(test)]
                    if eligible && RD_UNFACTORED_REFERENCE.get() {
                        trial.native_prefix_score =
                            Some(hybrid::NativePrefixScore::uncached(&prefix_origin, &target));
                    }
                    trial.hybrid_energy_db = db;
                    trial.hybrid_tilt_db = slope;
                    trial.quick_prefix = quick;
                    trial.proposal_amp = amp;
                    trial.practical_prefix_bitrate = Some(budget);
                    #[cfg(test)]
                    let phase = std::time::Instant::now();
                    let packet = prepared_frame.as_ref().map_or_else(
                        || {
                            if eligible || departing {
                                trial.encode_practical_boundary(
                                    pcm,
                                    EncoderControl {
                                        mode: if departing {
                                            EncoderMode::Celt
                                        } else {
                                            EncoderMode::Hybrid
                                        },
                                        ..control
                                    },
                                )
                            } else {
                                trial.encode_frame_inner(pcm)
                            }
                        },
                        |prepared| {
                            let mut suffix = prepared.clone();
                            for channel in 0..suffix.channels {
                                for band in suffix.start..suffix.end {
                                    suffix.target_energy[channel * 21 + band] +=
                                        (db + slope * (band as i32 - 18)) * 10_885;
                                }
                            }
                            Self::encode_celt_suffix(suffix, None, None)
                        },
                    );
                    #[cfg(test)]
                    {
                        phases[2] += phase.elapsed().as_nanos();
                    }
                    let packet = match packet {
                        Ok(packet) => packet,
                        Err(error) => {
                            last_error = Some(error);
                            continue;
                        }
                    };
                    #[cfg(test)]
                    if let Some(scorer) = &trial.native_prefix_score {
                        scorer.verify(&packet[1..])?;
                    }
                    #[cfg(test)]
                    if prepared_frame.is_some() && RD_VERIFY_CANDIDATES.get() {
                        let mut reference = self.clone();
                        // Rebuild from the same pre-frame synthesis state and target;
                        // omitting the scorer selects a different SILK encoder.
                        reference.native_prefix_score =
                            Some(hybrid::NativePrefixScore::uncached(&prefix_origin, &target));
                        reference.hybrid_energy_db = db;
                        reference.hybrid_tilt_db = slope;
                        reference.quick_prefix = quick;
                        reference.proposal_amp = amp;
                        reference.practical_prefix_bitrate = Some(budget);
                        let expected = reference.encode_practical_boundary(
                            pcm,
                            EncoderControl {
                                mode: EncoderMode::Hybrid,
                                ..control
                            },
                        )?;
                        assert_eq!(
                            packet, expected,
                            "prepared suffix differs for energy bias {db}"
                        );
                        let mut actual_synthesis = shadow.decoder.clone();
                        let mut expected_synthesis = shadow.decoder.clone();
                        let mut actual_pcm = vec![0; target.len()];
                        let mut expected_pcm = actual_pcm.clone();
                        actual_synthesis.decode(Some(&packet), &mut actual_pcm, false)?;
                        expected_synthesis.decode(Some(&expected), &mut expected_pcm, false)?;
                        assert_eq!(actual_pcm, expected_pcm, "candidate synthesis bias {db}");
                    }
                    if packet.len() > control.bitrate as usize * internal_size / 384_000 {
                        continue;
                    }
                    #[cfg(test)]
                    let phase = std::time::Instant::now();
                    let mut decoder = shadow.decoder.clone();
                    let mut output = vec![0_i16; target.len()];
                    let Ok(samples) = decoder.decode(Some(&packet), &mut output, false) else {
                        continue;
                    };
                    if samples * channel_count(self.config.channels) != target.len() {
                        continue;
                    }
                    let (error, sse) = measure(&output);
                    least = Some(least.map_or(sse, |least| least.min(sse)));
                    #[cfg(test)]
                    {
                        phases[3] += phase.elapsed().as_nanos();
                    }
                    #[cfg(test)]
                    if std::env::var_os("MOOSICBOX_OPUS_RD_TRACE").is_some() {
                        eprintln!(
                            "practical RD mode={:?} bitrate={} bias={db} distortion={error} target_energy={} bytes={}",
                            control.mode,
                            control.bitrate,
                            target.iter().map(|&x| i128::from(x).pow(2)).sum::<i128>(),
                            packet.len()
                        );
                    }
                    #[cfg(test)]
                    if hybrid::POOL_DIAGNOSE.get() > 0 {
                        eprintln!(
                            "POOL_FINAL_PACKET budget={budget} bias={db} error={error} bytes={}",
                            packet.len()
                        );
                    }
                    if best.as_ref().is_none_or(|old| error < old.error) {
                        best = Some(PracticalCandidate {
                            #[cfg(test)]
                            bias: db,
                            error,
                            encoder: trial,
                            synthesis: decoder,
                            packet,
                        });
                    }
                }
            }
        }
        #[cfg(test)]
        if std::env::var_os("MOOSICBOX_OPUS_RD_TRACE").is_some()
            && let Some(candidate) = &best
        {
            eprintln!(
                "practical RD winner bias={} distortion={} bitrate={}",
                candidate.bias, candidate.error, control.bitrate
            );
        }
        #[cfg(test)]
        if std::env::var_os("MOOSICBOX_OPUS_RD_PHASE_PROFILE").is_some() {
            prefix_cache.report_costs();
            eprintln!(
                "RD_PHASE bitrate={} rate={:?} channels={:?} size={} prefix_ns={} clone_ns={} suffix_ns={} decode_sse_ns={} cache={:?}",
                control.bitrate,
                self.config.sample_rate,
                self.config.channels,
                self.config.frame_size,
                phases[0],
                phases[1],
                phases[2],
                phases[3],
                prefix_cache.sizes()
            );
        }
        let Some(PracticalCandidate {
            encoder: mut winner,
            synthesis: decoder,
            packet,
            ..
        }) = best
        else {
            return Err(last_error.unwrap_or_else(|| {
                adaptive::unavailable("no finalized practical hybrid RD candidate")
            }));
        };
        shadow.decoder = decoder;
        #[cfg(test)]
        if let Some(scorer) = &winner.native_prefix_score {
            if let Some(previous) = shadow.pending_prefix.take() {
                let (mut context, mut actual, mut replay) = *previous;
                context.target.resize(target.len(), 0);
                let config = scorer.best.as_ref().unwrap().2;
                assert_eq!(
                    context.decode(&mut actual, config, &packet[1..])?,
                    context.decode(&mut replay, config, &packet[1..])?,
                    "actual following Hybrid packet prefix synthesis"
                );
                eprintln!(
                    "actual following Hybrid prefix identity PASS channels={:?}",
                    config.channels
                );
            }
            let (actual, replay) = scorer.branches(&packet[1..])?;
            shadow.pending_prefix = Some(Box::new((scorer.as_ref().clone(), actual, replay)));
        } else {
            shadow.pending_prefix = None;
        }
        winner.hybrid_energy_db = 0;
        winner.quick_prefix = false;
        winner.proposal_amp = 1.;
        winner.hybrid_tilt_db = 0;
        winner.practical_prefix_bitrate = None;
        winner.native_prefix_score = None;
        let state = winner
            .adaptive
            .as_mut()
            .ok_or_else(|| adaptive::unavailable("RD winner missing adaptive state"))?;
        state.control = requested;
        winner.practical = Some(shadow);
        *self = winner;
        Ok(packet)
    }

    /// libopus's fixed-point `dc_reject` (3 Hz), applied by the audio
    /// application ahead of SILK, on the 16-bit input grid.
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

    #[allow(clippy::too_many_lines)] // Ordered CELT packet entropy stages.
    fn encode_frame_inner(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        #[cfg(feature = "hybrid")]
        if self.adaptive.is_some() {
            return self.encode_adaptive_frame(pcm);
        }
        #[cfg(feature = "silk")]
        let filtered;
        #[cfg(feature = "silk")]
        let pcm = if self.silk_core_delay > 0 {
            filtered = self.silk_dc_reject(pcm);
            filtered.as_slice()
        } else {
            pcm
        };
        #[cfg(feature = "silk")]
        let delayed;
        #[cfg(feature = "silk")]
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
        #[cfg(feature = "silk")]
        if let Some(input) = &mut self.silk_input {
            let converted = input.process(pcm)?;
            return self
                .silk
                .as_mut()
                .ok_or_else(|| adaptive::unavailable("missing resampled SILK state"))?
                .encode(&converted);
        }
        #[cfg(feature = "hybrid")]
        if let Some(input) = &mut self.hybrid_input {
            // Convert once before splitting the low/high bands. Keep the public
            // input clock unchanged; internal framing exists only during coding.
            let converted: Vec<f32> = input
                .process(pcm)
                .into_iter()
                .map(|sample| (f64::from(sample) / 134_217_728.0) as f32)
                .collect();
            let config = self.config;
            self.config.sample_rate = SampleRate::Hz48000;
            self.config.frame_size *= rate_factor(config.sample_rate);
            let packet = self.encode_coding_frame(&converted, None);
            self.config = config;
            return packet;
        }
        let internal_size = self.config.frame_size * rate_factor(self.config.sample_rate);
        if self.config.bitrate as usize * internal_size / 384_000 < 3 {
            // libopus emits a TOC-only packet ("PLC frame") when a packet
            // cannot hold three bytes, leaving encoder state untouched.
            return Ok(vec![libopus_plc_toc(internal_size, self.config.channels)]);
        }
        if self.celt_synthesis.is_some() && self.adaptive.is_none() {
            return self.encode_spread_ranked(pcm);
        }
        self.encode_coding_frame(pcm, None)
    }

    /// Below ten bytes per channel libopus spreads every coded band
    /// (`SPREAD_NORMAL`); whether rotated or unrotated pulses reconstruct a
    /// frame better depends on its spectrum. Code it both ways and keep the
    /// packet whose decoded output is closer to the input.
    fn encode_spread_ranked(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        let mut best: Option<(f64, Self, Vec<u8>)> = None;
        for spread in [2, 0] {
            let mut candidate = self.clone();
            if let Some(history) = &mut candidate.celt_history {
                history.spread = spread;
            }
            let packet = candidate.encode_coding_frame(pcm, None)?;
            let synthesis = candidate
                .celt_synthesis
                .as_deref_mut()
                .ok_or_else(|| adaptive::unavailable("missing CELT synthesis"))?;
            let mut output = vec![0_i16; pcm.len()];
            synthesis
                .decoder
                .decode(Some(&packet), &mut output, false)?;
            let mut target = std::mem::take(&mut synthesis.delayed);
            target.extend_from_slice(pcm);
            let error = output
                .iter()
                .zip(&target)
                .map(|(&y, &x)| f64::from(x).mul_add(-32768.0, f64::from(y)).powi(2))
                .sum::<f64>();
            synthesis.delayed = target.split_off(pcm.len());
            if best
                .as_ref()
                .is_none_or(|(previous, _, _)| error < *previous)
            {
                best = Some((error, candidate, packet));
            }
        }
        let (_, encoder, packet) = best.ok_or_else(|| adaptive::unavailable("no spreading"))?;
        *self = encoder;
        Ok(packet)
    }

    /// Experimental standard non-redundant boundary, inaccessible to public controls.
    /// The decoder conceals/fades the old mode for its first 5 ms, resets the new
    /// CELT state and (on CELT entry to hybrid) resets SILK/resampler state.
    #[cfg(all(test, feature = "hybrid"))]
    fn encode_unredundant_candidate(
        &mut self,
        pcm: &[f32],
        control: EncoderControl,
    ) -> Result<Vec<u8>> {
        self.encode_practical_boundary(pcm, control)
    }

    #[cfg(feature = "hybrid")]
    fn encode_practical_boundary(
        &mut self,
        pcm: &[f32],
        control: EncoderControl,
    ) -> Result<Vec<u8>> {
        self.encode_practical_boundary_prepared(pcm, control, None)
    }

    #[cfg(feature = "hybrid")]
    fn upsample_hybrid_input(
        input: &mut Option<resample::Interpolator>,
        pcm: &[f32],
    ) -> Option<Vec<f32>> {
        input.as_mut().map(|input| {
            input
                .process(pcm)
                .into_iter()
                .map(|sample| (f64::from(sample) / 134_217_728.0) as f32)
                .collect()
        })
    }

    #[cfg(feature = "hybrid")]
    fn encode_practical_boundary_prepared(
        &mut self,
        pcm: &[f32],
        control: EncoderControl,
        capture: Option<&mut Option<PreparedCeltFrame>>,
    ) -> Result<Vec<u8>> {
        assert!(!self.finished, "candidate cannot encode after finish");
        assert_eq!(
            pcm.len(),
            self.config.frame_size * channel_count(self.config.channels)
        );
        // This test-only entry bypasses encode() but must preserve its lifecycle
        // bookkeeping so finish() emits the unchanged lookahead flush.
        self.started = true;
        let previous = self.active_mode();
        let target = control.mode;
        assert!(matches!(target, EncoderMode::Celt | EncoderMode::Hybrid));
        self.config.bitrate = control.bitrate;
        let state = self.adaptive.as_mut().expect("adaptive test encoder");
        state.control = control;
        state.next_celt = false;
        state.end = hybrid::coding_layout(
            if target == EncoderMode::Celt {
                input_bandwidth(control.bandwidth, self.config.sample_rate)
            } else {
                control.bandwidth
            },
            self.config.channels,
            self.config.frame_size * rate_factor(self.config.sample_rate),
        )?
        .end_band;
        let internal_size = self.config.frame_size * rate_factor(self.config.sample_rate);
        let upsampled = Self::upsample_hybrid_input(&mut self.hybrid_input, pcm);
        let pcm = upsampled.as_deref().unwrap_or(pcm);
        let low = self.hybrid.as_mut().expect("hybrid test filters");
        self.adaptive_low = low.process(pcm);
        for x in &mut self.adaptive_low {
            *x *= self.proposal_amp;
        }
        let delayed = low.delay_celt(pcm);
        if previous != target {
            if target == EncoderMode::Hybrid {
                self.silk.as_mut().expect("test SILK state").reset();
            }
            // Non-redundant boundaries reset decoder CELT overlap to zero.
            // Do not seed a full-band MDCT overlap which the decoder cannot
            // reconstruct: its separately concealed old-mode head supplies
            // the transition fade. Keep the real-tail prefill in the existing
            // redundant production path, whose decoder does receive that tail.
            let channels = channel_count(self.config.channels);
            self.analysis = analysis::Analysis::new(channels);
            self.interpolator = resample::Interpolator::new(channels, 1);
        }
        self.adaptive.as_mut().unwrap().active = target;
        // At minimum rate the unscored short prefix needs excitation bits;
        // reserve two suffix bytes. At 64k mode entry reserve half for CELT.
        // An explicit allocation is final, not an input to this default policy.
        let default_rate = match (
            self.config.sample_rate,
            self.config.channels,
            internal_size,
            target,
            control.bitrate,
        ) {
            (SampleRate::Hz48000, Channels::Stereo, 480, EncoderMode::Hybrid, 32_000) => 30_400,
            (SampleRate::Hz48000, Channels::Stereo, 480, EncoderMode::Hybrid, 64_000)
                if previous != target =>
            {
                32_000
            }
            _ => {
                hybrid::packet_lowband_bitrate(control.bitrate, self.config.channels, internal_size)
            }
        };
        self.silk
            .as_mut()
            .unwrap()
            .set_bitrate(self.practical_prefix_bitrate.unwrap_or(default_rate))?;
        let packet = self.encode_coding_frame_prepared(&delayed, None, capture)?;
        let channels = channel_count(self.config.channels);
        self.adaptive.as_mut().unwrap().tail = delayed[delayed.len() - 120 * channels..].to_vec();
        Ok(packet)
    }

    #[cfg(feature = "hybrid")]
    fn encode_adaptive_frame(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        let (mut active, target, leaving) = {
            let state = self
                .adaptive
                .as_ref()
                .ok_or_else(|| adaptive::unavailable("missing adaptive state"))?;
            (state.active, state.target(), state.next_celt)
        };
        if leaving {
            active = EncoderMode::Celt;
            let state = self.adaptive.as_mut().unwrap();
            state.next_celt = false;
            state.active = active;
        }
        let entering = active == EncoderMode::Celt && target != EncoderMode::Celt;
        let departing = active != EncoderMode::Celt && target == EncoderMode::Celt;
        let packet_mode = if departing { active } else { target };
        let end = if packet_mode == EncoderMode::Silk {
            17
        } else {
            let bandwidth = self.adaptive.as_ref().unwrap().control.bandwidth;
            hybrid::coding_layout(
                if packet_mode == EncoderMode::Celt {
                    input_bandwidth(bandwidth, self.config.sample_rate)
                } else {
                    bandwidth
                },
                self.config.channels,
                self.config.frame_size * rate_factor(self.config.sample_rate),
            )?
            .end_band
        };
        self.adaptive.as_mut().unwrap().end = end;
        // Both analysis branches advance once, regardless of the selected packet mode.
        // Their fixed delays are identical to explicit hybrid (384 samples).
        let upsampled = Self::upsample_hybrid_input(&mut self.hybrid_input, pcm);
        let pcm = upsampled.as_deref().unwrap_or(pcm);
        let low = self
            .hybrid
            .as_mut()
            .ok_or_else(|| adaptive::unavailable("missing adaptive filters"))?;
        self.adaptive_low = low.process(pcm);
        for x in &mut self.adaptive_low {
            *x *= self.proposal_amp;
        }
        let delayed = low.delay_celt(pcm);
        // Conversion already produced 48 kHz PCM: use its actual clock for
        // all CELT calls, including redundancy, then restore the public clock.
        let input_config = self.config;
        self.config.frame_size *= rate_factor(input_config.sample_rate);
        self.config.sample_rate = SampleRate::Hz48000;
        let result = self.encode_adaptive_internal(
            &delayed,
            active,
            target,
            packet_mode,
            entering,
            departing,
        );
        self.config = input_config;
        result
    }

    #[cfg(feature = "hybrid")]
    #[allow(clippy::too_many_arguments)] // Boundary decisions are computed before input-clock conversion.
    fn encode_adaptive_internal(
        &mut self,
        delayed: &[f32],
        active: EncoderMode,
        target: EncoderMode,
        packet_mode: EncoderMode,
        entering: bool,
        departing: bool,
    ) -> Result<Vec<u8>> {
        self.silk
            .as_mut()
            .ok_or_else(|| adaptive::unavailable("missing adaptive SILK"))?
            .set_bitrate(if packet_mode == EncoderMode::Silk {
                self.config.bitrate.min(128_000)
            } else {
                hybrid::packet_lowband_bitrate(
                    self.config.bitrate,
                    self.config.channels,
                    self.config.frame_size * rate_factor(self.config.sample_rate),
                )
            })?;
        let saved_analysis = self.analysis.clone();
        let saved_interpolator = self.interpolator.clone();
        let redundancy =
            if entering {
                // The old CELT overlap must reach the redundant head before high-band
                // reset. It is not a new encoder and does not consume another frame.
                Some(self.encode_redundancy(
                    &delayed[..240 * channel_count(self.config.channels)],
                    false,
                )?)
            } else if departing {
                Some(self.encode_redundancy(delayed, true)?)
            } else {
                None
            };
        if departing {
            self.analysis = saved_analysis;
            self.interpolator = saved_interpolator;
        }
        if entering {
            self.silk.as_mut().unwrap().reset();
            // Decoder CELT state is reset at this boundary as prescribed by Opus.
            // Prefill from real delayed PCM, not silence or a reconstructed encoder.
            self.prefill_celt();
            self.adaptive.as_mut().unwrap().active = packet_mode;
        } else if !departing && active != target {
            if target == EncoderMode::Hybrid {
                self.prefill_celt();
            }
            self.adaptive.as_mut().unwrap().active = target;
        }
        let packet = if packet_mode == EncoderMode::Silk {
            self.encode_adaptive_silk(redundancy.as_deref().map(|data| (entering, data)))?
        } else {
            self.encode_coding_frame(delayed, redundancy.as_deref().map(|data| (entering, data)))?
        };
        if departing {
            // The redundant tail primes the following CELT packet. Publish the
            // change only on the next frame: this packet still carries hybrid TOC.
            self.adaptive.as_mut().unwrap().next_celt = true;
            self.prime_redundant_tail(delayed)?;
        }
        let channels = channel_count(self.config.channels);
        self.adaptive.as_mut().unwrap().tail = delayed[delayed.len() - 120 * channels..].to_vec();
        Ok(packet)
    }

    #[cfg(feature = "hybrid")]
    fn encode_adaptive_silk(&mut self, redundant: Option<(bool, &[u8])>) -> Result<Vec<u8>> {
        let silk = self
            .silk
            .as_mut()
            .ok_or_else(|| adaptive::unavailable("missing adaptive SILK"))?;
        if redundant.is_none() {
            return silk.encode(&self.adaptive_low);
        }
        let (to_silk, data) = redundant.unwrap();
        let maximum = self.config.bitrate as usize * self.config.frame_size / 384_000 - 1;
        let reserved_bitrate = (data.len() * 384_000).div_ceil(self.config.frame_size) as u32;
        silk.set_bitrate(
            self.config
                .bitrate
                .saturating_sub(reserved_bitrate)
                .min(128_000),
        )?;
        let mut probe = RangeEncoder::new(maximum.saturating_sub(data.len())).map_err(entropy)?;
        let mut trial = silk.clone();
        trial.encode_prefix(&self.adaptive_low, &mut probe)?;
        probe.ec_enc_bit_logp(to_silk, 1).map_err(entropy)?;
        let bytes = (probe.tell() as usize).div_ceil(8);
        if bytes + data.len() > maximum {
            return Err(adaptive::unavailable(
                "SILK redundancy exceeds packet budget",
            ));
        }
        // SILK infers redundancy length from the shared coder's tell, so the
        // entropy prefix must have exactly that many bytes (never truncate it).
        let mut enc = RangeEncoder::new(bytes).map_err(entropy)?;
        silk.encode_prefix(&self.adaptive_low, &mut enc)?;
        enc.ec_enc_bit_logp(to_silk, 1).map_err(entropy)?;
        let mut packet = vec![
            (8 + u8::from(self.config.frame_size == 960)) << 3
                | if self.config.channels == Channels::Stereo {
                    4
                } else {
                    0
                },
        ];
        packet.extend(enc.finish().map_err(entropy)?);
        packet.extend_from_slice(data);
        Ok(packet)
    }

    #[cfg(feature = "hybrid")]
    fn prefill_celt(&mut self) {
        let channels = channel_count(self.config.channels);
        self.analysis = analysis::Analysis::new(channels);
        self.interpolator = resample::Interpolator::new(channels, 1);
        if let Some(state) = &self.adaptive
            && !state.tail.is_empty()
        {
            let input = self.interpolator.process(&state.tail);
            self.analysis.transform(&input);
        }
    }

    #[cfg(feature = "hybrid")]
    fn prime_redundant_tail(&mut self, pcm: &[f32]) -> Result<()> {
        let _ = self.encode_redundancy(pcm, true)?;
        Ok(())
    }

    #[cfg(feature = "hybrid")]
    fn encode_redundancy(&mut self, pcm: &[f32], tail: bool) -> Result<Vec<u8>> {
        let saved_config = self.config;
        let saved_active = self.adaptive.as_ref().unwrap().active;
        let channels = channel_count(self.config.channels);
        if tail {
            self.analysis = analysis::Analysis::new(channels);
            self.interpolator = resample::Interpolator::new(channels, 1);
            let prefill = &pcm[pcm.len() - 360 * channels..pcm.len() - 240 * channels];
            let input = self.interpolator.process(prefill);
            self.analysis.transform(&input);
        }
        self.config.frame_size = 240;
        self.config.bitrate = 128_000;
        self.adaptive.as_mut().unwrap().active = EncoderMode::Celt;
        let input = if tail {
            &pcm[pcm.len() - 240 * channels..]
        } else {
            pcm
        };
        let result = self.encode_coding_frame(input, None);
        self.config = saved_config;
        self.adaptive.as_mut().unwrap().active = saved_active;
        result.map(|packet| packet[1..].to_vec())
    }

    #[allow(clippy::too_many_lines)]
    fn encode_coding_frame(
        &mut self,
        pcm: &[f32],
        redundant: Option<(bool, &[u8])>,
    ) -> Result<Vec<u8>> {
        self.encode_coding_frame_prepared(pcm, redundant, None)
    }

    #[allow(clippy::too_many_lines)] // Ordered packet preparation includes unchanged SILK retry/signaling.
    fn encode_coding_frame_prepared(
        &mut self,
        pcm: &[f32],
        redundant: Option<(bool, &[u8])>,
        capture: Option<&mut Option<PreparedCeltFrame>>,
    ) -> Result<Vec<u8>> {
        #[cfg(feature = "hybrid")]
        let hybrid = self.hybrid.is_some()
            && self
                .adaptive
                .as_ref()
                .is_none_or(|s| s.active == EncoderMode::Hybrid);
        #[cfg(not(feature = "hybrid"))]
        let hybrid = false;
        #[cfg(feature = "silk")]
        if self.adaptive.is_none()
            && !hybrid
            && let Some(silk) = &mut self.silk
        {
            return silk.encode(pcm);
        }
        // Zero-stuffed low-rate CELT input has no content above its Nyquist
        // rate except images: as libopus does, clear those MDCT bins. Adaptive
        // (Auto/Hybrid) streams keep their interpolated input and bandwidth:
        // capping their CELT packets alone breaks fullband hybrid<->CELT
        // transitions, and capping hybrid too regressed 24 kHz attack tails.
        let upsample = if hybrid || self.adaptive.is_some() {
            1
        } else {
            self.interpolator.factor()
        };
        let end = self
            .adaptive
            .as_ref()
            .map_or(self.celt_end, |state| state.end);
        let start = if hybrid { 17 } else { 0 };
        let channels = channel_count(self.config.channels);
        #[cfg(feature = "hybrid")]
        let delayed = self
            .hybrid
            .as_mut()
            .filter(|_| self.adaptive.is_none())
            .map(|low| low.delay_celt(pcm));
        #[cfg(feature = "hybrid")]
        let analysis_pcm = delayed.as_deref().unwrap_or(pcm);
        #[cfg(not(feature = "hybrid"))]
        let analysis_pcm = pcm;
        let quantized;
        let analysis_pcm = if hybrid
            && self.config.channels == Channels::Stereo
            && self.config.sample_rate == SampleRate::Hz48000
            && self.config.bitrate >= 64_000
            && self.config.frame_size == 480
        {
            quantized = analysis_pcm
                .iter()
                .map(|&v| (v * 32768.0).round() / 32768.0)
                .collect::<Vec<_>>();
            &quantized[..]
        } else {
            analysis_pcm
        };
        let resampled = self.interpolator.process(analysis_pcm);
        let silence = !hybrid && self.analysis.silent(&resampled);
        let internal_size = self.config.frame_size * rate_factor(self.config.sample_rate);
        let bytes = (self.config.bitrate as usize * internal_size / 384_000)
            .saturating_sub(1 + redundant.map_or(0, |(_, data)| data.len()));
        let block = 120 * channels;
        let shaped = hybrid
            && internal_size == 480
            && channels == 2
            && self.config.sample_rate == SampleRate::Hz48000
            && self.config.bitrate == 64000
            && {
                let mut e = [0_i64; 4];
                for (i, y) in resampled.chunks_exact(block).enumerate() {
                    e[i] = y.iter().map(|x| i64::from(x >> 12).pow(2)).sum();
                }
                let hi = *e.iter().max().unwrap();
                hi > block as i64 * 128 * 128 && hi > 8 * e.iter().min().unwrap()
            };
        let (spectrum, transient) = if shaped {
            self.analysis.short_transform(&resampled)
        } else {
            self.analysis
                .transform_celt(&resampled, !hybrid && bytes >= 24 * channels)
        };
        let mut spectrum = spectrum;
        if upsample > 1 {
            for channel in &mut spectrum {
                let bound = channel.len() / upsample;
                channel[bound..].fill(0);
            }
        }
        let lm = (internal_size / 120).ilog2() as usize;
        #[cfg_attr(not(feature = "hybrid"), allow(unused_mut))]
        let (mut target_energy, energy) = quantize::energies(&spectrum, lm);
        #[cfg(feature = "hybrid")]
        if hybrid && (self.hybrid_energy_db != 0 || self.hybrid_tilt_db != 0) {
            let bias = self.hybrid_energy_db;
            for channel in 0..channels {
                for band in start..end {
                    target_energy[channel * 21 + band] +=
                        (bias + self.hybrid_tilt_db * (band as i32 - 18)) * 10_885;
                }
            }
        }
        #[cfg(test)]
        let (target_energy, energy) = {
            let mut target_energy = target_energy;
            if hybrid && self.config.bitrate < 128_000 {
                // Legal log2-amplitude energy targets: 1 dB = log2(10)/20.
                // Both coarse coding and fine/final coding use this same target.
                let offset = HYBRID_TEST_ENERGY_DB.get() * 10_885;
                for channel in 0..channels {
                    for band in start..end {
                        target_energy[channel * 21 + band] += offset;
                    }
                }
            }
            (target_energy, energy)
        };
        #[cfg_attr(not(feature = "hybrid"), allow(unused_mut))]
        let mut enc = RangeEncoder::new(bytes).map_err(entropy)?;
        #[cfg(feature = "hybrid")]
        if hybrid && let Some(lowband) = &mut self.hybrid {
            let low = if self.adaptive.is_some() {
                self.adaptive_low.clone()
            } else {
                lowband.process(pcm)
            };
            let silk = self
                .silk
                .as_mut()
                .ok_or_else(|| Error::Unsupported("missing hybrid SILK state".into()))?;
            if redundant.is_some() {
                // The redundancy payload has already been removed from `bytes`.
                // Give SILK only the main-coder capacity left after signaling,
                // before searching or mutating its predictive state.
                let prefix_bytes = (bytes * 8).saturating_sub(enc.tell() as usize + 37) / 8;
                let rate = ((prefix_bytes + 1) * 384_000 / internal_size) as u32;
                let nominal = hybrid::packet_lowband_bitrate(
                    self.config.bitrate,
                    self.config.channels,
                    internal_size,
                );
                silk.set_bitrate(rate.clamp(8_000, 128_000).min(nominal))?;
            }
            let original = silk.clone();
            let incoming = enc.clone();
            if let Some(scorer) = &mut self.native_prefix_score {
                // Preserve full-rate SILK prediction history across subsequent rate changes.
                let refine = self.config.sample_rate == SampleRate::Hz48000
                    && self.config.channels == Channels::Stereo
                    && self.config.bitrate < 64_000
                    && internal_size == 480
                    && scorer.target.iter().all(|v| v.unsigned_abs() < 128);
                let rate_control = internal_size == 480
                    && (self.quick_prefix
                        || (self.config.sample_rate == SampleRate::Hz48000
                            && (64_000..128_000).contains(&self.config.bitrate)));
                silk.prefix_search = if rate_control || self.proposal_amp == 0.0 {
                    silk::PrefixSearch::Rate
                } else if refine {
                    silk::PrefixSearch::QuietRefine
                } else {
                    silk::PrefixSearch::Full
                };
                // At short packet budgets the refined NLSF can consume the bits
                // needed for excitation. Offer its coarse alternative only at
                // low levels or for strongly alternating low-band samples.
                let compact = internal_size == 480
                    && self.config.channels == Channels::Stereo
                    && self.config.sample_rate == SampleRate::Hz48000
                    && self.config.bitrate == 64_000
                    && scorer.target.iter().any(|v| v.unsigned_abs() > 2)
                    && {
                        let power = low.iter().map(|x| x * x).sum::<f32>();
                        let adjacent = low
                            .iter()
                            .zip(low.iter().skip(2))
                            .map(|(x, y)| x * y)
                            .sum::<f32>();
                        power > 0.0
                            && (scorer.target.iter().all(|v| v.unsigned_abs() <= 256)
                                || adjacent < -0.7 * power)
                    };
                silk.set_compact_prefix(compact);
                if self.config.channels == Channels::Stereo
                    && internal_size == 480
                    && self.config.bitrate == 32_000
                    && self.proposal_amp.to_bits() == 1f32.to_bits()
                {
                    // Bounded stereo uses the rate only for analysis (24/32k
                    // per channel) and pulse cost/shaping (24k). The actual
                    // budget, feasibility checks and ranking remain per trial.
                    let rate = silk.bitrate() / 2;
                    let class = u32::from(rate >= 24000) + u32::from(rate >= 32000);
                    let mut workspace = scorer.cache.quantizers.remove(&class).unwrap_or_default();
                    // The fallback search has its own rate-dependent trial costs.
                    workspace.clear_fallback();
                    silk.encode_prefix_cached(&low, &mut enc, scorer.as_mut(), &mut workspace)?;
                    scorer.cache.quantizers.insert(class, workspace);
                } else {
                    silk.encode_prefix_scored(&low, &mut enc, scorer.as_mut())?;
                }
                #[cfg(test)]
                scorer.verify(&enc.clone().finish().map_err(entropy)?)?;
            } else if redundant.is_some() {
                silk.encode_prefix_ranked(&low, &mut enc)?;
            } else {
                hybrid::encode_lowband_prefix(silk, &low, &mut enc, self.config.bitrate)?;
            }

            if redundant.is_some() && enc.tell() as usize + 37 > bytes * 8 {
                // Redundancy reduces storage without reducing the nominal SILK
                // budget. Retry from the incoming predictive/entropy state, not
                // from the failed trial, reserving the signaling bits explicitly.
                let prefix_bytes = (bytes * 8).saturating_sub(incoming.tell() as usize + 37) / 8;
                let retry_bitrate = ((prefix_bytes + 1) * 384_000 / internal_size) as u32;
                let mut trial = original;
                trial.set_bitrate(retry_bitrate.clamp(8_000, 128_000))?;
                enc = incoming;
                trial.encode_prefix_ranked(&low, &mut enc)?;
                if enc.tell() as usize + 37 > bytes * 8 {
                    return Err(adaptive::unavailable(
                        "hybrid transition cannot fit redundancy signaling",
                    ));
                }
                trial.set_bitrate(hybrid::packet_lowband_bitrate(
                    self.config.bitrate,
                    self.config.channels,
                    internal_size,
                ))?;
                *silk = trial;
            }
            if enc.tell() as usize + 37 <= bytes * 8 {
                enc.ec_enc_bit_logp(redundant.is_some(), 12)
                    .map_err(entropy)?;
                if let Some((to_silk, data)) = redundant {
                    enc.ec_enc_bit_logp(to_silk, 1).map_err(entropy)?;
                    enc.ec_enc_uint((data.len() - 2) as u32, 256)
                        .map_err(entropy)?;
                }
            } else if redundant.is_some() {
                return Err(adaptive::unavailable(
                    "hybrid transition cannot fit redundancy signaling",
                ));
            }
        }
        let prepared = PreparedCeltFrame {
            #[cfg(feature = "hybrid")]
            joint_hybrid: self
                .silk
                .as_ref()
                .is_some_and(silk::SilkEncoder::compact_prefix),
            #[cfg(not(feature = "hybrid"))]
            joint_hybrid: false,
            range: enc,
            spectrum,
            target_energy,
            energy,
            transient,
            silence,
            hybrid,
            channels,
            lm,
            bytes,
            bitrate: self.config.bitrate,
            start,
            end,
        };
        if let Some(capture) = capture {
            *capture = Some(prepared);
            return Ok(Vec::new());
        }
        let history = self
            .celt_history
            .as_mut()
            .filter(|_| !hybrid && self.adaptive.is_none());
        Self::encode_celt_suffix(prepared, redundant, history)
    }

    #[allow(clippy::too_many_lines)] // Ordered CELT suffix entropy stages, shared by legacy and RD paths.
    fn encode_celt_suffix(
        prepared: PreparedCeltFrame,
        redundant: Option<(bool, &[u8])>,
        history: Option<&mut quantize::EnergyHistory>,
    ) -> Result<Vec<u8>> {
        let PreparedCeltFrame {
            joint_hybrid,
            range: mut enc,
            spectrum,
            mut target_energy,
            mut energy,
            transient,
            silence,
            hybrid,
            channels,
            lm,
            bytes,
            bitrate,
            start,
            end,
        } = prepared;
        if silence {
            // As libopus: only the silence flag; the decoder outputs zeros
            // (with the previous overlap) and floors every band energy.
            enc.ec_enc_bit_logp(true, 15).map_err(entropy)?;
            if let Some(history) = history {
                history.silence(channels, start, end);
            }
            return Self::celt_packet(enc, hybrid, end, lm, channels, redundant);
        }
        if !hybrid {
            enc.ec_enc_bit_logp(false, 15).map_err(entropy)?; // Not the silence shortcut.
            enc.ec_enc_bit_logp(false, 1).map_err(entropy)?; // No pitch postfilter.
        }
        if lm > 0 {
            enc.ec_enc_bit_logp(transient, 3).map_err(entropy)?;
        } // MDCT block layout.
        let coarse = if let Some(history) = history.as_deref() {
            history.bias_targets(&mut target_energy, channels, start, end);
            Some(quantize::coarse_energy(
                &mut enc,
                &target_energy,
                &mut energy,
                history,
                channels,
                lm,
                start,
                end,
                bytes * 8,
            )?)
        } else {
            Self::coarse_energy_intra(
                &mut enc,
                &target_energy,
                &mut energy,
                channels,
                lm,
                start,
                end,
                bytes,
            )?;
            None
        };
        if end == 21 {
            quantize::tf_neutral(&mut enc, start, lm, transient, bytes * 8)?;
        } else {
            quantize::tf_neutral_end(&mut enc, start, end, lm, transient, bytes * 8)?;
        }
        // Spreading: libopus uses SPREAD_NORMAL below ten bytes per channel
        // (and whenever the decision cannot be coded); its tonality-driven
        // decision above that is not ported, so those frames keep none.
        // Without an energy history the established no-spreading coding holds.
        let mut spread = match history.as_deref() {
            Some(history) if bytes < 10 * channels => history.spread,
            _ => 0,
        };
        if enc.tell() as usize + 4 <= bytes * 8 {
            enc.ec_enc_icdf(usize::from(spread), &[25, 23, 2, 0], 5)
                .map_err(entropy)?;
        } else if coarse.is_some() {
            spread = 2;
        }
        for _ in start..end {
            if enc.tell_frac() as usize + 48 < bytes * 64 {
                enc.ec_enc_bit_logp(false, 6).map_err(entropy)?;
            }
        }
        if enc.tell_frac() as usize + 48 <= bytes * 64 {
            enc.ec_enc_icdf_u16(5, &[126, 124, 119, 109, 87, 41, 19, 9, 4, 2, 0], 7)
                .map_err(entropy)?;
        }
        let remaining = bytes as i32 * 64 - enc.tell_frac() as i32 - 1;
        let anti_collapse = transient && lm >= 2 && remaining >= ((lm as i32 + 2) << 3);
        let remaining = remaining - 8 * i32::from(anti_collapse);
        let intensity = if channels == 2 && bitrate <= 40_000 {
            13
        } else if channels == 2 && bitrate <= 64_000 {
            17
        } else {
            21
        };
        let intensity = allocation::stereo_intensity(&spectrum, lm, intensity);
        let allocation = if (transient || joint_hybrid)
            && hybrid
            && channels == 2
            && bitrate <= 64_000
            && lm == 2
        {
            allocation::allocate_joint(
                &mut enc,
                remaining,
                channels,
                lm as i32,
                start,
                end,
                if transient { start } else { intensity.min(end) },
            )?
        } else if hybrid && end == 21 {
            allocation::allocate(&mut enc, remaining, channels, lm as i32, start)?
        } else if hybrid {
            allocation::allocate_celt_end(
                &mut enc, remaining, channels, lm as i32, start, end, end,
            )?
        } else if channels == 2 {
            allocation::allocate_joint(
                &mut enc,
                remaining,
                channels,
                lm as i32,
                start,
                end,
                intensity.min(end),
            )?
        } else {
            allocation::allocate_celt_end(
                &mut enc,
                remaining,
                channels,
                lm as i32,
                start,
                end,
                intensity.min(end),
            )?
        };
        quantize::fine_energy(
            &mut enc,
            &target_energy,
            &mut energy,
            &allocation.fine,
            channels,
        )?;
        let mut balance = allocation.balance;
        let mut offset = 0;
        for (band, width) in CELT_BINS_2_5MS.iter().enumerate() {
            let n = usize::from(*width) << lm;
            if band >= end {
                break;
            }
            if band < start {
                offset += n;
                continue;
            }
            let tell = enc.tell_frac() as i32;
            if band != start {
                balance -= tell;
            }
            let mut remaining = bytes as i32 * 64 - tell - 1 - 8 * i32::from(anti_collapse);
            let bits = if band < allocation.coded {
                (allocation.bits[band] + balance / (3.min(allocation.coded - band) as i32))
                    .min(remaining + 1)
                    .clamp(0, 16383)
            } else {
                0
            };
            let blocks = if transient { 1 << lm } else { 1 };
            if channels == 2 && band >= allocation.intensity {
                quantize::intensity_band(
                    &mut enc,
                    &spectrum[0][offset..offset + n],
                    &spectrum[1][offset..offset + n],
                    bits,
                    band,
                    lm as i32,
                    &mut remaining,
                    blocks,
                    spread,
                )?;
            } else if channels == 2 && !allocation.dual {
                quantize::stereo_band(
                    &mut enc,
                    &spectrum[0][offset..offset + n],
                    &spectrum[1][offset..offset + n],
                    bits,
                    band,
                    lm as i32,
                    &mut remaining,
                    blocks,
                    spread,
                )?;
            } else {
                for values in &spectrum {
                    quantize::band(
                        &mut enc,
                        &values[offset..offset + n],
                        bits / channels as i32,
                        band,
                        lm as i32,
                        &mut remaining,
                        blocks,
                        spread,
                    )?;
                }
            }
            balance += allocation.bits[band] + tell;
            offset += n;
        }
        if anti_collapse {
            enc.ec_enc_bits(0, 1).map_err(entropy)?;
        }
        if end == 21 {
            quantize::final_energy(
                &mut enc,
                &target_energy,
                &mut energy,
                &allocation.fine,
                &allocation.priority,
                channels,
                bytes * 8,
                start,
            )?;
        } else {
            quantize::final_energy_end(
                &mut enc,
                &target_energy,
                &mut energy,
                &allocation.fine,
                &allocation.priority,
                channels,
                bytes * 8,
                start,
                end,
            )?;
        }
        if let (Some(history), Some(coarse)) = (history, coarse) {
            history.commit(&coarse, &target_energy, &energy, channels, start, end);
        }
        Self::celt_packet(enc, hybrid, end, lm, channels, redundant)
    }

    fn celt_packet(
        enc: RangeEncoder,
        hybrid: bool,
        end: usize,
        lm: usize,
        channels: usize,
        redundant: Option<(bool, &[u8])>,
    ) -> Result<Vec<u8>> {
        let payload = enc.finish().map_err(entropy)?;
        let mut packet = Vec::with_capacity(payload.len() + 1);
        let bandwidth_base = match end {
            13 => 0x80,
            17 => 0xa0,
            19 => 0xc0,
            _ => 0xe0,
        };
        packet.push(
            (if hybrid {
                (if end == 19 { 0x60 } else { 0x70 }) | ((u8::from(lm == 3)) << 3)
            } else {
                bandwidth_base | ((lm as u8) << 3)
            }) | if channels == 2 { 4 } else { 0 },
        );
        packet.extend(payload);
        if let Some((_, data)) = redundant {
            packet.extend_from_slice(data);
        }
        Ok(packet)
    }

    /// Intra-only coarse energy, as coded without an energy history.
    #[allow(clippy::too_many_arguments)]
    fn coarse_energy_intra(
        enc: &mut RangeEncoder,
        target_energy: &[i32],
        energy: &mut [i32],
        channels: usize,
        lm: usize,
        start: usize,
        end: usize,
        bytes: usize,
    ) -> Result<()> {
        enc.ec_enc_bit_logp(true, 3).map_err(entropy)?; // Intra energy prediction.
        let model = &ENERGY_PROB_MODEL[lm][1];
        let mut prediction = vec![0_i32; channels];
        for band in start..end {
            for (channel, prediction) in prediction.iter_mut().enumerate() {
                let index = channel * 21 + band;
                let mut qi = (target_energy[index] - *prediction + 32768) >> 16;
                let remaining = (bytes * 8).saturating_sub(enc.tell() as usize);
                qi = quantize::coarse_energy_budget(qi, remaining, channels, band, start, end);
                if remaining >= 15 {
                    quantize::laplace(
                        enc,
                        &mut qi,
                        u32::from(model[2 * band]) << 7,
                        u32::from(model[2 * band + 1]) << 6,
                    )?;
                } else if remaining >= 2 {
                    qi = qi.clamp(-1, 1);
                    enc.ec_enc_icdf(((2 * qi) ^ -i32::from(qi < 0)) as usize, &[2, 1, 0], 2)
                        .map_err(entropy)?;
                } else if remaining >= 1 {
                    qi = qi.clamp(-1, 0);
                    enc.ec_enc_bit_logp(qi != 0, 1).map_err(entropy)?;
                } else {
                    qi = -1;
                }
                energy[index] = (*prediction + qi * 65536).clamp(-28 * 65536, 28 * 65536);
                *prediction += qi * (65536 - 9830);
            }
        }
        Ok(())
    }
}

/// TOC of libopus's TOC-only "PLC" packets for a stream that has coded
/// nothing else (`opus_encode_native`): its initial mode, hybrid, and
/// fullband, except that frames shorter than 10 ms are CELT. Multi-frame
/// packets use 20 ms frames.
const fn libopus_plc_toc(frame_size_48k: usize, channels: Channels) -> u8 {
    let stereo = match channels {
        Channels::Mono => 0,
        Channels::Stereo => 4,
    };
    match frame_size_48k {
        120 => 0xe0 | stereo,
        240 => 0xe8 | stereo,
        480 => (14 << 3) | stereo,
        _ => (15 << 3) | stereo,
    }
}

const fn channel_count(channels: Channels) -> usize {
    match channels {
        Channels::Mono => 1,
        Channels::Stereo => 2,
    }
}

/// Lowest bitrate of the native practical hybrid path. libopus also stops
/// coding hybrid near here: below 15 kbit/s it limits SILK/hybrid streams to
/// wideband, which is SILK-only.
#[cfg(feature = "hybrid")]
const PRACTICAL_MIN_BITRATE: u32 = 14_000;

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

/// libopus's equivalent 20 ms CBR rate (complexity 10, no loss, mode not
/// yet known), used for its mode and bandwidth decisions.
fn libopus_equivalent_rate(config: EncoderConfig, frame_size_48k: usize) -> i64 {
    let channels = channel_count(config.channels) as i64;
    let frame_rate = (48_000 / frame_size_48k) as i64;
    let mut equiv = i64::from(config.bitrate);
    if frame_rate > 50 {
        equiv -= (40 * channels + 20) * (frame_rate - 50);
    }
    equiv - equiv / 12
}

/// libopus's first-frame SILK/CELT decision for a CBR audio-application
/// stream without signal analysis (the pinned fixed-point build), from
/// `opus_encode_native`: CELT for frames shorter than 10 ms, for packets
/// under 6 kbit/s (9 kbit/s at 10 ms), and at equivalent rates at or above
/// the SILK/CELT threshold.
///
/// The threshold interpolates libopus's mono voice/music thresholds (64,000
/// and 10,000) for its default voice estimate of 48/127, giving 17,593. The
/// stereo threshold additionally depends on measured stereo width; zero
/// width (the mono threshold) is used before any audio is seen.
#[cfg(feature = "hybrid")]
#[allow(dead_code)] // Removed with the old Hybrid/Auto paths next.
fn libopus_selects_celt(config: EncoderConfig, frame_size_48k: usize) -> bool {
    let floor = if frame_size_48k < 960 { 9_000 } else { 6_000 };
    frame_size_48k < 480
        || packet::cbr_bytes(config.bitrate, frame_size_48k) < floor * frame_size_48k / 384_000
        || libopus_equivalent_rate(config, frame_size_48k) >= 17_593
}

/// Whether libopus codes stereo input at this effective CBR rate as a mono
/// stream (`opus_encode_native`'s rate-dependent stereo decision). Its stereo
/// threshold interpolates the music/voice thresholds (17,000 and 19,000) for
/// the default voice estimate of 48/127, giving 17,281; a stream that starts
/// stereo keeps stereo down to 1,000 below it. The rate is constant, so the
/// first frame's decision holds for the whole stream.
fn libopus_codes_mono(config: EncoderConfig, bitrate: u32, frame_size_48k: usize) -> bool {
    config.channels == Channels::Stereo
        && libopus_equivalent_rate(EncoderConfig { bitrate, ..config }, frame_size_48k)
            <= 17_281 - 1_000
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

/// libopus's automatic bandwidth for a CBR, complexity-10, audio-application
/// stream without signal analysis (the pinned fixed-point build), capped by
/// the input's Nyquist rate. CELT has no mediumband, so it becomes wideband.
fn libopus_bandwidth(config: EncoderConfig, frame_size_48k: usize) -> crate::Bandwidth {
    use crate::Bandwidth;
    let equiv = libopus_equivalent_rate(config, frame_size_48k);
    // Thresholds interpolated for libopus's default voice estimate (48/127):
    // music + (48^2 * (voice - music) >> 14).
    let bandwidth = if equiv >= 12_281 {
        Bandwidth::Fullband
    } else if equiv >= 11_351 {
        Bandwidth::SuperWideband
    } else if equiv >= 9_000 {
        Bandwidth::Wideband
    } else {
        Bandwidth::Narrowband
    };
    let input = match config.sample_rate {
        SampleRate::Hz8000 => Bandwidth::Narrowband,
        SampleRate::Hz12000 | SampleRate::Hz16000 => Bandwidth::Wideband,
        SampleRate::Hz24000 => Bandwidth::SuperWideband,
        SampleRate::Hz48000 => Bandwidth::Fullband,
    };
    if (input as u32) < (bandwidth as u32) {
        input
    } else {
        bandwidth
    }
}

/// Adaptive streams code at most the bandwidth their input rate can carry,
/// as libopus caps it: 24 kHz input is coded as super-wideband at most.
#[cfg(feature = "hybrid")]
const fn input_bandwidth(bandwidth: crate::Bandwidth, rate: SampleRate) -> crate::Bandwidth {
    match (bandwidth, rate) {
        (crate::Bandwidth::Fullband, SampleRate::Hz24000) => crate::Bandwidth::SuperWideband,
        _ => bandwidth,
    }
}

/// CELT end band for an encoded bandwidth.
const fn celt_end_band(bandwidth: crate::Bandwidth) -> usize {
    match bandwidth {
        crate::Bandwidth::Narrowband => 13,
        crate::Bandwidth::Mediumband | crate::Bandwidth::Wideband => 17,
        crate::Bandwidth::SuperWideband => 19,
        crate::Bandwidth::Fullband => 21,
    }
}

/// The Opus layer port's `BANDWIDTH_*` for `bandwidth`.
#[cfg(feature = "silk")]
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
