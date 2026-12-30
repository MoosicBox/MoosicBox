//! Sources that produce audio or bytes from memory or from a formula.

use std::{f64::consts::TAU, num::NonZeroU32};

use bytes::Bytes;
use moosicbox_audio_pipeline_models::{
    ByteFormat, Epoch, Format, MediaPos, NodeDescriptor, PortKind, StreamSpec, TrackTag,
};

use crate::{
    error::{ErrorKind, PipelineError, Result},
    item::{ByteChunk, Data, EncodedPacket, FormatInfo, StreamEvent, TrackInfo},
    node::{Pull, SeekTarget, Source, SourceCaps},
    segment::{Emitter, source_descriptor},
};

/// Default frames per block for generated audio.
pub const DEFAULT_BLOCK_FRAMES: usize = 1024;

fn rate_of(spec: &StreamSpec) -> Result<NonZeroU32> {
    NonZeroU32::new(spec.sample_rate)
        .ok_or_else(|| PipelineError::new(ErrorKind::Unsupported, "sample rate 0"))
}

fn target_frame(to: SeekTarget, rate: NonZeroU32, total: u64) -> Result<u64> {
    let frames = match to {
        SeekTarget::Time(time) => MediaPos::from_duration(time, rate).frames(),
        SeekTarget::Position(pos) => pos.rescale(rate).frames(),
        SeekTarget::Byte(_) => {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                "audio sources seek by time, not bytes",
            ));
        }
    };
    Ok(frames.min(total))
}

/// Decoded audio held in memory, emitted in blocks. Seekable.
pub struct MemorySource {
    spec: StreamSpec,
    rate: NonZeroU32,
    planes: Vec<Vec<f32>>,
    block_frames: usize,
    position: usize,
    track: TrackTag,
    announced_track: bool,
}

impl MemorySource {
    /// Audio from `planes` (one per channel, equal lengths) in `spec`.
    ///
    /// # Errors
    ///
    /// * If the plane count does not match the layout, planes differ in length, or the rate is 0
    pub fn new(spec: StreamSpec, planes: Vec<Vec<f32>>) -> Result<Self> {
        if planes.len() != usize::from(spec.channels.count()) {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                "one plane per channel is required",
            ));
        }
        let frames = planes.first().map_or(0, Vec::len);
        if planes.iter().any(|plane| plane.len() != frames) {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                "planes must have equal lengths",
            ));
        }
        Ok(Self {
            rate: rate_of(&spec)?,
            spec,
            planes,
            block_frames: DEFAULT_BLOCK_FRAMES,
            position: 0,
            track: TrackTag::default(),
            announced_track: false,
        })
    }

    /// Emits blocks of `frames` frames (at least 1).
    #[must_use]
    pub fn with_block_frames(mut self, frames: usize) -> Self {
        self.block_frames = frames.max(1);
        self
    }

    /// Tags the audio as track `tag`.
    #[must_use]
    pub const fn with_track(mut self, tag: TrackTag) -> Self {
        self.track = tag;
        self
    }

    fn total_frames(&self) -> usize {
        self.planes.first().map_or(0, Vec::len)
    }
}

impl Source for MemorySource {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("memory_source", PortKind::Pcm)
            .with_config("frames", &self.total_frames())
            .with_config("sample_rate", &self.spec.sample_rate)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Pcm(self.spec)))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if !self.announced_track {
            self.announced_track = true;
            out.emit_event(StreamEvent::Track(TrackInfo {
                tag: self.track,
                duration: Some(MediaPos::new(self.total_frames() as u64, self.rate)),
            }))?;
        }
        let total = self.total_frames();
        if self.position >= total {
            return Ok(Pull::End);
        }
        let frames = self.block_frames.min(total - self.position);
        let mut block = out.pool().block(
            self.spec,
            frames,
            MediaPos::new(self.position as u64, self.rate),
        );
        for (channel, plane) in block.planes_mut().enumerate() {
            plane.copy_from_slice(&self.planes[channel][self.position..self.position + frames]);
        }
        block.set_track(self.track);
        self.position += frames;
        out.emit(Data::Pcm(block))?;
        Ok(if self.position >= total {
            Pull::End
        } else {
            Pull::More
        })
    }

    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        let frame = target_frame(to, self.rate, self.total_frames() as u64)?;
        self.position = usize::try_from(frame).unwrap_or(usize::MAX);
        Ok(MediaPos::new(frame, self.rate))
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: true,
            duration: Some(MediaPos::new(self.total_frames() as u64, self.rate)),
            byte_len: None,
            live: false,
        }
    }
}

/// What a [`ToneSource`] generates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Signal {
    /// A sine wave on every channel.
    Sine {
        /// Frequency in Hz.
        frequency: f64,
        /// Peak amplitude (1.0 = full scale).
        amplitude: f64,
    },
    /// Digital silence.
    Silence,
}

/// Generated audio of a fixed length (sine tones for tests, silence for gap filling and the
/// silence endpoint). Seekable.
pub struct ToneSource {
    spec: StreamSpec,
    rate: NonZeroU32,
    signal: Signal,
    total_frames: u64,
    block_frames: usize,
    position: u64,
}

impl ToneSource {
    /// `frames` frames of `signal` in `spec`.
    ///
    /// # Errors
    ///
    /// * If the sample rate is 0
    pub fn new(spec: StreamSpec, signal: Signal, frames: u64) -> Result<Self> {
        Ok(Self {
            rate: rate_of(&spec)?,
            spec,
            signal,
            total_frames: frames,
            block_frames: DEFAULT_BLOCK_FRAMES,
            position: 0,
        })
    }

    /// `frames` frames of silence in `spec`.
    ///
    /// # Errors
    ///
    /// * If the sample rate is 0
    pub fn silence(spec: StreamSpec, frames: u64) -> Result<Self> {
        Self::new(spec, Signal::Silence, frames)
    }

    /// Emits blocks of `frames` frames (at least 1).
    #[must_use]
    pub fn with_block_frames(mut self, frames: usize) -> Self {
        self.block_frames = frames.max(1);
        self
    }
}

impl Source for ToneSource {
    fn descriptor(&self) -> NodeDescriptor {
        let descriptor = source_descriptor("tone_source", PortKind::Pcm)
            .with_config("frames", &self.total_frames)
            .with_config("sample_rate", &self.spec.sample_rate);
        match self.signal {
            Signal::Sine {
                frequency,
                amplitude,
            } => descriptor
                .with_config("frequency", &frequency)
                .with_config("amplitude", &amplitude),
            Signal::Silence => descriptor.with_config("signal", "silence"),
        }
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Pcm(self.spec)))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if self.position >= self.total_frames {
            return Ok(Pull::End);
        }
        let frames = usize::try_from(self.total_frames - self.position)
            .unwrap_or(usize::MAX)
            .min(self.block_frames);
        let pts = MediaPos::new(self.position, self.rate);
        let block = match self.signal {
            Signal::Silence => out.pool().silent_block(self.spec, frames, pts),
            Signal::Sine {
                frequency,
                amplitude,
            } => {
                let mut block = out.pool().block(self.spec, frames, pts);
                let rate = f64::from(self.rate.get());
                let start = self.position;
                for plane in block.planes_mut() {
                    for (i, sample) in plane.iter_mut().enumerate() {
                        #[allow(clippy::cast_precision_loss)]
                        let t = (start + i as u64) as f64 / rate;
                        #[allow(clippy::cast_possible_truncation)]
                        let value = (amplitude * (TAU * frequency * t).sin()) as f32;
                        *sample = value;
                    }
                }
                block
            }
        };
        self.position += frames as u64;
        out.emit(Data::Pcm(block))?;
        Ok(if self.position >= self.total_frames {
            Pull::End
        } else {
            Pull::More
        })
    }

    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        self.position = target_frame(to, self.rate, self.total_frames)?;
        Ok(MediaPos::new(self.position, self.rate))
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: true,
            duration: Some(MediaPos::new(self.total_frames, self.rate)),
            byte_len: None,
            live: false,
        }
    }
}

/// Bytes held in memory, emitted chunk by chunk. Seekable by byte offset.
pub struct MemoryByteSource {
    data: Bytes,
    format: ByteFormat,
    chunk_len: usize,
    position: usize,
}

impl MemoryByteSource {
    /// Emits `data` in chunks of 64 KiB, announcing `format` (its `len` is filled in).
    #[must_use]
    pub const fn new(data: Bytes, mut format: ByteFormat) -> Self {
        format.len = Some(data.len() as u64);
        Self {
            data,
            format,
            chunk_len: 64 * 1024,
            position: 0,
        }
    }

    /// Emits chunks of `len` bytes (at least 1).
    #[must_use]
    pub fn with_chunk_len(mut self, len: usize) -> Self {
        self.chunk_len = len.max(1);
        self
    }
}

impl Source for MemoryByteSource {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("memory_byte_source", PortKind::Bytes)
            .with_config("len", &self.data.len())
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Bytes(self.format.clone())))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if self.position >= self.data.len() {
            return Ok(Pull::End);
        }
        let end = (self.position + self.chunk_len).min(self.data.len());
        let chunk = ByteChunk {
            data: self.data.slice(self.position..end),
            offset: self.position as u64,
            epoch: Epoch::INITIAL,
        };
        self.position = end;
        out.emit(Data::Bytes(chunk))?;
        Ok(if self.position >= self.data.len() {
            Pull::End
        } else {
            Pull::More
        })
    }

    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        let SeekTarget::Byte(offset) = to else {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                "byte sources seek by byte offset",
            ));
        };
        self.position = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.data.len());
        // A byte source has no timeline; report the offset as frames at 1 "frame" per byte.
        Ok(MediaPos::new(self.position as u64, NonZeroU32::MIN))
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: true,
            duration: None,
            byte_len: Some(self.data.len() as u64),
            live: false,
        }
    }
}

/// Compressed packets held in memory, emitted one by one. Seekable by time, to the last
/// packet that starts at or before the target.
pub struct MemoryPacketSource {
    format: FormatInfo,
    packets: Vec<EncodedPacket>,
    position: usize,
}

impl MemoryPacketSource {
    /// Emits `packets` (in time order), announcing `format`.
    ///
    /// # Errors
    ///
    /// * If `format` is not a packet format
    pub fn new(format: FormatInfo, packets: Vec<EncodedPacket>) -> Result<Self> {
        if !matches!(format.format, Format::Packets(_)) {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                "a packet source needs a packet format",
            ));
        }
        Ok(Self {
            format,
            packets,
            position: 0,
        })
    }
}

impl Source for MemoryPacketSource {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("memory_packet_source", PortKind::Packets)
            .with_config("packets", &self.packets.len())
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(self.format.clone())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        let Some(packet) = self.packets.get(self.position) else {
            return Ok(Pull::End);
        };
        self.position += 1;
        out.emit(Data::Packet(packet.clone()))?;
        Ok(if self.position >= self.packets.len() {
            Pull::End
        } else {
            Pull::More
        })
    }

    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        let Some(first) = self.packets.first() else {
            return Err(PipelineError::new(ErrorKind::Seek, "there are no packets"));
        };
        let rate = first.pts.rate();
        let target = target_frame(to, rate, u64::MAX)?;
        self.position = self
            .packets
            .partition_point(|packet| packet.pts.rescale(rate).frames() <= target)
            .saturating_sub(1);
        Ok(MediaPos::new(target, rate))
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: true,
            duration: None,
            byte_len: None,
            live: false,
        }
    }
}
