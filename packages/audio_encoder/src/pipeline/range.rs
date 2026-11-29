//! Range-addressable encodes (spec/audio-pipeline D8, Tier 2).
//!
//! Some encodings have a byte layout that is a pure function of their length: WAV (a
//! fixed header, then fixed-size frames) and MP3 at 48 kHz CBR with the bit reservoir
//! off (fixed-size, self-contained frames). For those, a server knows the exact
//! `Content-Length` before encoding anything, and can answer any byte range from the first
//! request by restarting the encode at the frame holding the range's first byte.
//!
//! # Exactness
//!
//! * **Layout** is always exact: every byte range maps to the same frame, and a range
//!   encode produces exactly the bytes from the requested offset to the promised end (a
//!   source of the wrong length is an error, never a wrong length).
//! * **Content** is byte-identical to the same slice of a full encode when the audio
//!   reaching the encoder is identical, i.e. when no resampling is involved. WAV is
//!   identical by construction. LAME is made identical by turning off its slowly adapting
//!   ATH auto-adjustment (whose state outlives any pre-roll) and restarting
//!   [`MP3_PREROLL_FRAMES`] frames early, a setting `range_encode_matches_a_full_encode`
//!   pins down. When the pipeline resamples (an MP3 profile for a 44.1 kHz source), a
//!   restart reconverges after the resampler's pre-roll, so the bytes near the restart can
//!   differ from a full encode while decoding to the same audio.

use std::num::NonZeroU32;

use moosicbox_audio_pipeline::{
    ErrorKind, PipelineError, Processor, Result,
    models::{ChannelLayout, Codec, Container, MediaPos, OutputFormat, SampleFormat, StreamSpec},
};

/// MP3 frames encoded before a restart point and discarded, so LAME's state matches a full
/// encode by the first emitted frame (4 measured sufficient; doubled for margin).
pub const MP3_PREROLL_FRAMES: u64 = 8;

/// The rate of every MP3 range profile.
///
/// At 48 kHz, CBR frames never need a padding byte, so all frames are the same size. At
/// 44.1 kHz LAME pads frames on a schedule counted from the start of the stream, which a
/// restart cannot reproduce.
pub const MP3_RATE: u32 = 48_000;

const MP3_FRAME_SAMPLES: u64 = 1_152;
const WAV_HEADER_LEN: u64 = 44;

/// The MPEG-1 Layer III bitrates (kbps) LAME accepts at 48 kHz.
const MP3_KBPS: &[u32] = &[32, 40, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Wav {
        block_align: u64,
        sample_format: SampleFormat,
    },
    Mp3 {
        kbps: u32,
    },
}

/// A range-addressable encoding of a known length of audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeProfile {
    format: OutputFormat,
    layout: Layout,
    spec: StreamSpec,
    total_frames: u64,
}

/// Where a range encode starts: feed the encoder from `position` (the restart frame,
/// pre-roll included), and it emits the encoding from the requested byte to the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeStart {
    /// The first frame to feed the encoder, at the encoder's rate ([`RangeProfile::spec`]).
    pub position: MediaPos,
    /// The requested byte, the first one the encoder emits.
    pub byte: u64,
}

/// What a range encoder needs to place its output (crate internal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RangePlan {
    /// Frames in the whole encoding, at the encoder's rate.
    pub total_frames: u64,
    /// The frame the encoder starts at.
    pub start_frame: u64,
    /// The position in the full stream of the encoder's first output byte.
    pub output_start: u64,
    /// The first byte to emit.
    pub emit_from: u64,
    /// The full stream's length.
    pub len: u64,
    /// MP3 only: the CBR bitrate.
    pub kbps: u32,
}

impl RangeProfile {
    /// The range-addressable profile for encoding `total_frames` frames of `input` audio as
    /// `format`, if `format` has one: WAV, or MP3 at a constant bitrate (resampled to
    /// 48 kHz, mono or stereo). `None` for every other format (they use Tier 3).
    #[must_use]
    pub fn new(format: &OutputFormat, input: &StreamSpec, total_frames: u64) -> Option<Self> {
        match (format.codec, format.container) {
            (Codec::Pcm(sample_format), Container::Wav) => {
                let bytes = match sample_format {
                    SampleFormat::S16 => 2,
                    SampleFormat::S24 => 3,
                    SampleFormat::S32 => 4,
                    _ => return None,
                };
                let block_align = bytes * u64::from(input.channels.count());
                // RIFF sizes are 32-bit.
                let data = total_frames.checked_mul(block_align)?;
                if data > u64::from(u32::MAX) - (WAV_HEADER_LEN - 8) {
                    return None;
                }
                Some(Self {
                    format: format.clone(),
                    layout: Layout::Wav {
                        block_align,
                        sample_format,
                    },
                    spec: *input,
                    total_frames,
                })
            }
            (Codec::Mp3, Container::Mp3 | Container::Raw) => {
                let kbps = match format.params.rate_control {
                    None => 320,
                    Some(moosicbox_audio_pipeline::models::RateControl::ConstantBitrate {
                        bits_per_second,
                    }) => nearest_kbps(bits_per_second),
                    Some(_) => return None,
                };
                let channels = if input.channels == ChannelLayout::Mono {
                    ChannelLayout::Mono
                } else {
                    ChannelLayout::Stereo
                };
                // The resampler emits exactly round(frames × out / in).
                let total_frames = (u128::from(total_frames) * u128::from(MP3_RATE)
                    + u128::from(input.sample_rate) / 2)
                    / u128::from(input.sample_rate);
                Some(Self {
                    format: format.clone(),
                    layout: Layout::Mp3 { kbps },
                    spec: StreamSpec::new(MP3_RATE, channels, input.source_format),
                    total_frames: u64::try_from(total_frames).ok()?,
                })
            }
            _ => None,
        }
    }

    /// The rate and layout the encoder takes (the pipeline converts the source to it).
    #[must_use]
    pub const fn spec(&self) -> StreamSpec {
        self.spec
    }

    /// The format being encoded.
    #[must_use]
    pub const fn format(&self) -> &OutputFormat {
        &self.format
    }

    /// Frames in the encoding, at the encoder's rate.
    #[must_use]
    pub const fn total_frames(&self) -> u64 {
        self.total_frames
    }

    /// The exact length of the whole encoding in bytes.
    #[must_use]
    pub const fn len(&self) -> u64 {
        match self.layout {
            Layout::Wav { block_align, .. } => WAV_HEADER_LEN + self.total_frames * block_align,
            Layout::Mp3 { kbps } => mp3_frames(self.total_frames) * mp3_frame_len(kbps),
        }
    }

    /// Whether the encoding is empty (never: every format has a header or a frame).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Where to start encoding to produce the bytes from `byte` on; `None` when `byte` is
    /// at or past the end.
    #[must_use]
    pub fn start(&self, byte: u64) -> Option<RangeStart> {
        self.plan(byte).map(|plan| RangeStart {
            position: MediaPos::new(plan.start_frame, self.rate()),
            byte,
        })
    }

    /// The encoder for a range encode from `start` (from [`Self::start`]). Fed the audio
    /// from `start.position` to the end, it emits exactly the bytes from `start.byte` to
    /// [`Self::len`], each chunk at its offset in the full encoding.
    ///
    /// # Errors
    ///
    /// * If `start.byte` is past the end, or the codec is not in this build
    pub fn encoder(&self, start: &RangeStart) -> Result<Box<dyn Processor>> {
        let plan = self.plan(start.byte).ok_or_else(|| {
            PipelineError::new(
                ErrorKind::Seek,
                format!("byte {} is past the end ({} bytes)", start.byte, self.len()),
            )
        })?;
        match self.layout {
            Layout::Wav { sample_format, .. } => Ok(Box::new(
                super::wav::WavEncoder::new(self.format.clone(), sample_format)?
                    .for_range(plan, self.spec),
            )),
            #[cfg(feature = "mp3")]
            Layout::Mp3 { .. } => Ok(Box::new(
                super::mp3::Mp3Encoder::new(self.format.clone()).for_range(plan, self.spec),
            )),
            #[cfg(not(feature = "mp3"))]
            Layout::Mp3 { .. } => Err(PipelineError::new(
                ErrorKind::Unsupported,
                "MP3 encoding is not in this build",
            )),
        }
    }

    fn rate(&self) -> NonZeroU32 {
        NonZeroU32::new(self.spec.sample_rate).unwrap_or(NonZeroU32::MIN)
    }

    const fn plan(&self, byte: u64) -> Option<RangePlan> {
        let len = self.len();
        if byte >= len {
            return None;
        }
        let (start_frame, output_start, kbps) = match self.layout {
            Layout::Wav { block_align, .. } => {
                if byte < WAV_HEADER_LEN {
                    (0, 0, 0)
                } else {
                    let frame = (byte - WAV_HEADER_LEN) / block_align;
                    (frame, WAV_HEADER_LEN + frame * block_align, 0)
                }
            }
            Layout::Mp3 { kbps } => {
                let frame = (byte / mp3_frame_len(kbps)).saturating_sub(MP3_PREROLL_FRAMES);
                (frame * MP3_FRAME_SAMPLES, frame * mp3_frame_len(kbps), kbps)
            }
        };
        Some(RangePlan {
            total_frames: self.total_frames,
            start_frame,
            output_start,
            emit_from: byte,
            len,
            kbps,
        })
    }
}

/// Frames a range encoder may trim from or pad onto its input to meet the promised length.
///
/// A resampled source can land a frame or two away from the exact count after a restart.
/// A larger difference means the promised length was wrong, and is an error.
pub const LENGTH_TOLERANCE_FRAMES: u64 = 4_096;

/// How many input frames a range encoder still owes, so its output has exactly the
/// promised length.
#[derive(Debug, Clone, Copy)]
pub(super) struct FrameBudget {
    remaining: u64,
    excess: u64,
}

impl FrameBudget {
    pub(super) const fn new(plan: &RangePlan) -> Self {
        Self {
            remaining: plan.total_frames.saturating_sub(plan.start_frame),
            excess: 0,
        }
    }

    /// How many of a block's `frames` to encode (the rest are past the promised end).
    pub(super) fn take(&mut self, frames: usize) -> Result<usize> {
        let frames = frames as u64;
        let taken = frames.min(self.remaining);
        self.remaining -= taken;
        self.excess += frames - taken;
        if self.excess > LENGTH_TOLERANCE_FRAMES {
            return Err(super::encode_error(format!(
                "the source is more than {LENGTH_TOLERANCE_FRAMES} frames longer than promised"
            )));
        }
        usize::try_from(taken).map_err(super::encode_error)
    }

    /// At the end of the source: the frames of silence still owed.
    pub(super) fn shortfall(&self) -> Result<usize> {
        if self.remaining > LENGTH_TOLERANCE_FRAMES {
            return Err(super::encode_error(format!(
                "the source ended {} frames short of the promised length",
                self.remaining
            )));
        }
        usize::try_from(self.remaining).map_err(super::encode_error)
    }
}

/// The supported MPEG-1 bitrate nearest to `bits_per_second`, in kbps.
fn nearest_kbps(bits_per_second: u32) -> u32 {
    let kbps = bits_per_second / 1_000;
    MP3_KBPS
        .iter()
        .copied()
        .min_by_key(|rate| rate.abs_diff(kbps))
        .unwrap_or(320)
}

/// Bytes per MP3 frame at 48 kHz (144 × bitrate / rate; never padded at 48 kHz).
const fn mp3_frame_len(kbps: u32) -> u64 {
    3 * kbps as u64
}

/// MP3 frames LAME writes for `samples` samples per channel, flushed at the end of the
/// stream: one per started 1152-sample frame, plus one for the encoder delay.
const fn mp3_frames(samples: u64) -> u64 {
    samples.div_ceil(MP3_FRAME_SAMPLES) + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(rate: u32) -> StreamSpec {
        StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::S16)
    }

    #[test]
    fn wav_layout() {
        let profile = RangeProfile::new(
            &OutputFormat::new(Codec::Pcm(SampleFormat::S24)),
            &stereo(44_100),
            1_000,
        )
        .unwrap();
        assert_eq!(profile.len(), 44 + 6_000);
        assert_eq!(profile.start(0).unwrap().position.frames(), 0);
        assert_eq!(profile.start(43).unwrap().position.frames(), 0);
        assert_eq!(profile.start(44 + 6 * 7 + 5).unwrap().position.frames(), 7);
        assert_eq!(profile.start(6_043).unwrap().position.frames(), 999);
        assert!(profile.start(6_044).is_none());
    }

    #[test]
    fn mp3_layout() {
        let profile =
            RangeProfile::new(&OutputFormat::new(Codec::Mp3), &stereo(44_100), 44_100).unwrap();
        assert_eq!(profile.spec().sample_rate, 48_000);
        assert_eq!(profile.total_frames(), 48_000);
        // 42 frames for 48000 samples, plus the delay frame; 960 bytes each at 320 kbps.
        assert_eq!(profile.len(), 43 * 960);
        assert_eq!(profile.start(960 * 5).unwrap().position.frames(), 0);
        assert_eq!(
            profile.start(960 * 20 + 1).unwrap().position.frames(),
            12 * 1_152
        );
        assert!(profile.start(43 * 960).is_none());
    }

    #[test]
    fn only_fixed_layouts_are_range_addressable() {
        let spec = stereo(48_000);
        for codec in [Codec::Flac, Codec::Aac, Codec::Opus] {
            assert!(RangeProfile::new(&OutputFormat::new(codec), &spec, 1).is_none());
        }
        let mut vbr = OutputFormat::new(Codec::Mp3);
        vbr.params.rate_control =
            Some(moosicbox_audio_pipeline::models::RateControl::VariableQuality { quality: 90 });
        assert!(RangeProfile::new(&vbr, &spec, 1).is_none());
        // Past what a RIFF header can describe.
        let huge = u64::from(u32::MAX) / 4 + 1;
        assert!(
            RangeProfile::new(
                &OutputFormat::new(Codec::Pcm(SampleFormat::S16)),
                &spec,
                huge
            )
            .is_none()
        );
    }
}
