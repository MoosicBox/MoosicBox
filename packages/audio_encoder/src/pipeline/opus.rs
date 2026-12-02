//! Ogg Opus.
//!
//! The encoder is configured from its [`OutputFormat`]: the bitrate (`rate_control`), and
//! the extras [`MODE`] (`default`, `auto`, `celt`, `silk`, `hybrid`) and [`FRAME_MS`]
//! (`2.5`, `5`, `10`, `20`, `40`, `60`, `80`, `100`, `120`); [`OpusSettings`] reads and
//! writes them. Mono and stereo input is one stream; three to eight channels become a
//! mapping family one multistream (reordered from the decoder's speaker order to Vorbis
//! order, so they decode back in place). [`OpusEncoder::multistream`] takes an explicit
//! layout instead. [`OpusControls`] changes the bitrate, bandwidth, and mode while it runs,
//! at the next packet boundary.

use std::{
    io::Write,
    sync::{Arc, Mutex, PoisonError},
};

use shared_buffer::SharedBuffer;

use super::{
    ByteOut, ChannelLayout, Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
    PortKind, Processor, Result, StreamEvent, bitrate, byte_format, encode_error, pcm_spec,
    processor_descriptor, require,
};
#[cfg(feature = "opus-native")]
use crate::opus_stream::{
    EncoderControl, EncoderMode, MultistreamLayout, OpusMultistreamEncodeConfig,
};
use crate::opus_stream::{OpusEncodeBackend, OpusEncodeConfig, OpusEncodeMode, OpusStreamEncoder};

/// The [`OutputFormat`] extra selecting the coding mode.
pub const MODE: &str = "mode";
/// The [`OutputFormat`] extra selecting the packet duration in milliseconds.
pub const FRAME_MS: &str = "frame_ms";

/// A writer the encoder owns while this node drains it.
mod shared_buffer {
    use std::sync::{Arc, Mutex, PoisonError};

    #[derive(Clone, Default)]
    pub struct SharedBuffer(pub Arc<Mutex<Vec<u8>>>);

    impl SharedBuffer {
        pub fn take(&self) -> Vec<u8> {
            std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    impl std::io::Write for SharedBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}

const RATES: &[u32] = &[8_000, 12_000, 16_000, 24_000, 48_000];
/// Packet durations Opus allows, in tenths of a millisecond.
const FRAME_TENTHS: &[u32] = &[25, 50, 100, 200, 400, 600, 800, 1000, 1200];

/// The Opus settings an [`OutputFormat`] carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpusSettings {
    /// The coding mode.
    pub mode: OpusEncodeMode,
    /// Packet duration in tenths of a millisecond (200 = 20 ms).
    pub frame_tenths_ms: u32,
    /// Bits per second (the whole stream; multistream splits it), or the default.
    pub bitrate: Option<u32>,
}

impl Default for OpusSettings {
    fn default() -> Self {
        Self {
            mode: OpusEncodeMode::Default,
            frame_tenths_ms: 200,
            bitrate: None,
        }
    }
}

impl OpusSettings {
    /// The default bitrate for `channels`.
    #[must_use]
    pub const fn default_bitrate(channels: usize) -> u32 {
        // At most eight channels.
        #[allow(clippy::cast_possible_truncation)]
        let channels = channels as u32;
        if channels <= 2 {
            128_000
        } else {
            64_000 * channels
        }
    }

    /// Reads the settings from `format`.
    ///
    /// # Errors
    ///
    /// * If the mode or packet duration is not one Opus supports
    pub fn from_format(format: &OutputFormat) -> Result<Self> {
        let extras = &format.params.extras;
        let mode = match extras.get(MODE).map(String::as_str) {
            None | Some("default") => OpusEncodeMode::Default,
            Some("auto") => OpusEncodeMode::Auto,
            Some("celt") => OpusEncodeMode::Celt,
            Some("silk") => OpusEncodeMode::Silk,
            Some("hybrid") => OpusEncodeMode::Hybrid,
            Some(other) => return Err(encode_error(format!("unknown Opus mode {other:?}"))),
        };
        let frame_tenths_ms = match extras.get(FRAME_MS) {
            None => 200,
            Some(ms) => ms
                .parse::<f64>()
                .ok()
                .and_then(|ms| {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let tenths = (ms * 10.0).round() as u32;
                    FRAME_TENTHS.contains(&tenths).then_some(tenths)
                })
                .ok_or_else(|| encode_error(format!("unsupported Opus packet duration {ms} ms")))?,
        };
        Ok(Self {
            mode,
            frame_tenths_ms,
            bitrate: bitrate(format),
        })
    }

    /// An Ogg Opus [`OutputFormat`] with these settings.
    #[must_use]
    pub fn output_format(&self) -> OutputFormat {
        let mut format = OutputFormat::new(super::Codec::Opus);
        if let Some(bits_per_second) = self.bitrate {
            format.params.rate_control = Some(
                moosicbox_audio_pipeline::models::RateControl::ConstantBitrate { bits_per_second },
            );
        }
        let mode = match self.mode {
            OpusEncodeMode::Default => None,
            OpusEncodeMode::Auto => Some("auto"),
            OpusEncodeMode::Celt => Some("celt"),
            OpusEncodeMode::Silk => Some("silk"),
            OpusEncodeMode::Hybrid => Some("hybrid"),
        };
        if let Some(mode) = mode {
            format.params.extras.insert(MODE.into(), mode.into());
        }
        if self.frame_tenths_ms != 200 {
            let ms = f64::from(self.frame_tenths_ms) / 10.0;
            format
                .params
                .extras
                .insert(FRAME_MS.into(), format!("{ms}"));
        }
        format
    }

    const fn frame_size(&self, sample_rate: u32) -> usize {
        sample_rate as usize * self.frame_tenths_ms as usize / 10_000
    }
}

#[derive(Default)]
struct ControlState {
    #[cfg(feature = "opus-native")]
    pending: Option<EncoderControl>,
    #[cfg(feature = "opus-native")]
    requested: Option<EncoderControl>,
    #[cfg(feature = "opus-native")]
    active: Option<EncoderMode>,
    rejected: Option<String>,
}

/// Changes a running [`OpusEncoder`]'s bitrate, bandwidth, and mode (applied at the next
/// packet boundary), and reports what it is doing. Clones share the encoder.
#[derive(Clone, Default)]
pub struct OpusControls(Arc<Mutex<ControlState>>);

impl std::fmt::Debug for OpusControls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusControls").finish_non_exhaustive()
    }
}

impl OpusControls {
    fn lock(&self) -> std::sync::MutexGuard<'_, ControlState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Requests `control` from the next packet boundary on (replacing one not yet
    /// applied). A control the encoder rejects is reported by [`Self::take_rejection`]
    /// and the stream continues with the previous one.
    #[cfg(feature = "opus-native")]
    pub fn set(&self, control: EncoderControl) {
        self.lock().pending = Some(control);
    }

    /// The controls in effect, once the encoder has started.
    #[cfg(feature = "opus-native")]
    #[must_use]
    pub fn control(&self) -> Option<EncoderControl> {
        self.lock().requested
    }

    /// The mode of the last packet encoded.
    #[cfg(feature = "opus-native")]
    #[must_use]
    pub fn active_mode(&self) -> Option<EncoderMode> {
        self.lock().active
    }

    /// Why the last rejected control was rejected, clearing it.
    #[must_use]
    pub fn take_rejection(&self) -> Option<String> {
        self.lock().rejected.take()
    }
}

/// How input channels become Opus streams.
enum Streams {
    /// One mono or stereo stream.
    Single,
    /// A multistream layout; `order[i]` is the input channel feeding coded channel `i`.
    #[cfg(feature = "opus-native")]
    Multi { order: Vec<usize> },
}

/// Ogg Opus, ending with a proper end-of-stream page (K25).
pub struct OpusEncoder {
    format: OutputFormat,
    #[cfg(feature = "opus-native")]
    explicit: Option<OpusMultistreamEncodeConfig>,
    streams: Streams,
    encoder: Option<OpusStreamEncoder<SharedBuffer>>,
    buffer: SharedBuffer,
    pcm: Vec<f32>,
    output: ByteOut,
    controls: OpusControls,
}

impl OpusEncoder {
    /// An encoder configured by `format` (see the module documentation).
    #[must_use]
    pub fn new(format: OutputFormat) -> Self {
        Self {
            format,
            #[cfg(feature = "opus-native")]
            explicit: None,
            streams: Streams::Single,
            encoder: None,
            buffer: SharedBuffer::default(),
            pcm: Vec::new(),
            output: ByteOut::starting_at(0, 0),
            controls: OpusControls::default(),
        }
    }

    /// A multistream encoder with an explicit layout, per stream bitrates, and mapping
    /// family. With family 1, 5.1 and 7.1 input is reordered to Vorbis order; otherwise
    /// input channel `i` is coded channel `i`.
    #[cfg(feature = "opus-native")]
    #[must_use]
    pub fn multistream(config: OpusMultistreamEncodeConfig) -> Self {
        let mut encoder = Self::new(OutputFormat::new(super::Codec::Opus));
        encoder.explicit = Some(config);
        encoder
    }

    /// The handle changing this encoder's controls while it runs.
    #[must_use]
    pub fn controls(&self) -> OpusControls {
        self.controls.clone()
    }

    fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        let bytes = self.buffer.take();
        self.output.emit(out, bytes)
    }

    /// Writes `frames` frames of the current block (from `from`), reordered for the
    /// streams.
    fn write(
        &mut self,
        block: &moosicbox_audio_pipeline::AudioBlock,
        from: usize,
        frames: usize,
    ) -> Result<()> {
        if frames == 0 {
            return Ok(());
        }
        let channels = block.channels();
        self.pcm.clear();
        self.pcm.reserve(frames * channels);
        for frame in from..from + frames {
            match &self.streams {
                Streams::Single => {
                    for plane in block.planes() {
                        self.pcm.push(saturate(plane[frame]));
                    }
                }
                #[cfg(feature = "opus-native")]
                Streams::Multi { order, .. } => {
                    for &channel in order {
                        self.pcm.push(saturate(block.plane(channel)[frame]));
                    }
                }
            }
        }
        self.encoder
            .as_mut()
            .ok_or_else(|| encode_error("the Opus encoder was not configured"))?
            .write(&self.pcm)
            .map_err(|e| encode_error(format!("Opus: {e}")))
    }

    #[cfg(feature = "opus-native")]
    fn apply_control(&mut self) {
        let Some(encoder) = &mut self.encoder else {
            return;
        };
        let mut state = self.controls.lock();
        if encoder.frames_to_boundary() == 0
            && let Some(control) = state.pending.take()
            && let Err(error) = encoder.set_control(control)
        {
            state.rejected = Some(error.to_string());
        }
        state.requested = encoder.control();
        state.active = encoder.active_mode();
    }
}

/// Saturates finite audio to full scale: decoded and resampled audio routinely peaks a
/// little past it, which the codec does not accept. Non-finite samples stay as they are,
/// for the stream to reject.
const fn saturate(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        sample
    }
}

/// The input channel feeding each family one (Vorbis order) coded channel, for input in
/// the decoder's speaker order (WAVE order, as symphonia decodes it: 5.1 is FL FR FC LFE
/// BL BR, 7.1 adds SL SR).
#[cfg(feature = "opus-native")]
fn vorbis_order(channels: usize) -> Option<Vec<usize>> {
    let order: &[usize] = match channels {
        1 => &[0],
        2 => &[0, 1],
        3 => &[0, 2, 1],
        4 => &[0, 1, 2, 3],
        5 => &[0, 2, 1, 3, 4],
        6 => &[0, 2, 1, 4, 5, 3],
        7 => &[0, 2, 1, 5, 6, 4, 3],
        8 => &[0, 2, 1, 6, 7, 4, 5, 3],
        _ => return None,
    };
    Some(order.to_vec())
}

/// Splits `total` bits per second over the streams, a coupled stream counting double.
#[cfg(feature = "opus-native")]
fn split_bitrate(total: u32, streams: u8, coupled: u8) -> Vec<u32> {
    let shares = u32::from(streams) + u32::from(coupled);
    (0..streams)
        .map(|stream| total / shares * if stream < coupled { 2 } else { 1 })
        .collect()
}

impl Processor for OpusEncoder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("opus_encoder", PortKind::Pcm, PortKind::Bytes)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        let channels = usize::from(spec.channels.count());
        #[cfg(feature = "opus-native")]
        if let Some(config) = &self.explicit {
            if let Some(constraint) = require(&spec, Some(RATES), None) {
                return Ok(Negotiated::Requires(constraint));
            }
            if channels != config.layout.channels() {
                return Err(encode_error(format!(
                    "the Opus layout has {} channels; the input has {channels}",
                    config.layout.channels()
                )));
            }
            let order = if config.mapping_family == 1 {
                vorbis_order(channels).unwrap_or_else(|| (0..channels).collect())
            } else {
                (0..channels).collect()
            };
            let config = OpusMultistreamEncodeConfig {
                sample_rate: spec.sample_rate,
                ..config.clone()
            };
            let encoder = OpusStreamEncoder::new_multistream(self.buffer.clone(), config)
                .map_err(|e| encode_error(format!("Opus: {e}")))?;
            self.encoder = Some(encoder);
            self.streams = Streams::Multi { order };
            self.apply_control();
            return Ok(Negotiated::Output(byte_format(&self.format)));
        }
        let settings = OpusSettings::from_format(&self.format)?;
        let supported: &[ChannelLayout] =
            if cfg!(feature = "opus-native") && (3..=8).contains(&channels) {
                &[spec.channels]
            } else {
                &[ChannelLayout::Mono, ChannelLayout::Stereo]
            };
        if let Some(constraint) = require(&spec, Some(RATES), Some(supported)) {
            return Ok(Negotiated::Requires(constraint));
        }
        let bitrate = settings
            .bitrate
            .unwrap_or_else(|| OpusSettings::default_bitrate(channels));
        let frame_size = settings.frame_size(spec.sample_rate);
        #[cfg(feature = "opus-native")]
        if channels > 2 {
            let order = vorbis_order(channels)
                .ok_or_else(|| encode_error("Opus takes at most eight channels"))?;
            let head = moosicbox_ogg_opus::OpusHead::new_family1(
                u8::try_from(channels).map_err(encode_error)?,
                0,
                spec.sample_rate,
            )
            .map_err(encode_error)?;
            let (family, streams, coupled, mapping) = (
                1,
                head.stream_count,
                head.coupled_count,
                head.channel_mapping,
            );
            let config = OpusMultistreamEncodeConfig {
                sample_rate: spec.sample_rate,
                frame_size,
                layout: MultistreamLayout::new(streams, coupled, mapping).map_err(encode_error)?,
                bitrates: split_bitrate(bitrate, streams, coupled),
                mapping_family: family,
            };
            let encoder = OpusStreamEncoder::new_multistream(self.buffer.clone(), config)
                .map_err(|e| encode_error(format!("Opus: {e}")))?;
            self.encoder = Some(encoder);
            self.streams = Streams::Multi { order };
            self.apply_control();
            return Ok(Negotiated::Output(byte_format(&self.format)));
        }
        let backend = if cfg!(feature = "opus-native") {
            OpusEncodeBackend::Native
        } else {
            OpusEncodeBackend::Libopus
        };
        let config = OpusEncodeConfig {
            backend,
            mode: settings.mode,
            sample_rate: spec.sample_rate,
            channels: u8::try_from(channels).unwrap_or(2),
            bitrate,
            frame_size,
        };
        let encoder = OpusStreamEncoder::new(self.buffer.clone(), config)
            .map_err(|e| encode_error(format!("Opus: {e}")))?;
        self.encoder = Some(encoder);
        self.streams = Streams::Single;
        #[cfg(feature = "opus-native")]
        self.apply_control();
        Ok(Negotiated::Output(byte_format(&self.format)))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return Err(encode_error("an encoder takes decoded audio"));
        };
        let frames = block.frames();
        #[cfg(feature = "opus-native")]
        let written = {
            // A pending control applies at the first packet boundary in this block.
            let pending = self.controls.lock().pending.is_some();
            let boundary = self
                .encoder
                .as_ref()
                .map_or(0, OpusStreamEncoder::frames_to_boundary);
            if pending && boundary <= frames {
                self.write(&block, 0, boundary)?;
                self.apply_control();
                boundary
            } else {
                0
            }
        };
        #[cfg(not(feature = "opus-native"))]
        let written = 0;
        self.write(&block, written, frames - written)?;
        #[cfg(feature = "opus-native")]
        self.apply_control();
        self.drain(out)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::EndOfStream)
            && let Some(encoder) = &mut self.encoder
        {
            if let Some(mut writer) = encoder
                .finish()
                .map_err(|e| encode_error(format!("Opus: {e}")))?
            {
                writer
                    .flush()
                    .map_err(|e| encode_error(format!("Opus: {e}")))?;
            }
            self.drain(out)?;
        }
        out.emit_event(event.clone())
    }
}
