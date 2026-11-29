//! Mixing several input chains into one stream.

use std::num::NonZeroU32;

use moosicbox_audio_pipeline_models::{
    Epoch, Format, MediaPos, NodeDescriptor, PortKind, StreamSpec,
};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use crate::{
    buffer::AudioBlock,
    error::{ErrorKind, PipelineError, Result},
    item::{Data, FormatInfo, Item},
    node::{FormatConstraint, Negotiated, Pull, SeekTarget, Sink, Source, SourceCaps, pcm_spec},
    nodes::gain::VOLUME,
    param::{ParamHandle, ParamSmoother},
    segment::{Chain, Emitter, Segment, sink_descriptor, source_descriptor},
};

/// The end of an input chain: requires the mix format (so the runtime converts each input)
/// and hands its blocks to the mixer.
struct MixInputSink {
    spec: StreamSpec,
    captured: Arc<Mutex<Vec<AudioBlock>>>,
}

impl Sink for MixInputSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("mix_input", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        Ok(if spec.same_signal_shape(&self.spec) {
            Negotiated::accept(input)
        } else {
            Negotiated::Requires(FormatConstraint {
                sample_rates: Some([self.spec.sample_rate].into()),
                channels: Some([self.spec.channels].into()),
            })
        })
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if let Item::Data(Data::Pcm(block)) = item {
            self.captured
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(block);
        }
        Ok(())
    }
}

struct Input {
    segment: Segment,
    captured: Arc<Mutex<Vec<AudioBlock>>>,
    gain: ParamSmoother,
    /// Converted samples not mixed yet, per channel.
    buffer: Vec<Vec<f32>>,
    ended: bool,
}

impl Input {
    fn buffered(&self) -> usize {
        self.buffer.first().map_or(0, Vec::len)
    }

    fn collect(&mut self) {
        let blocks =
            std::mem::take(&mut *self.captured.lock().unwrap_or_else(PoisonError::into_inner));
        for block in blocks {
            for (channel, plane) in block.planes().enumerate() {
                if let Some(buffer) = self.buffer.get_mut(channel) {
                    buffer.extend_from_slice(plane);
                }
            }
        }
    }

    /// Steps the input until it has `frames` buffered or ends.
    fn fill(&mut self, frames: usize) -> Result<()> {
        while !self.ended && self.buffered() < frames {
            if self.segment.step()? == Pull::End {
                self.ended = true;
            }
            self.collect();
        }
        Ok(())
    }
}

/// Mixes input chains (each any source and processors, converted automatically to the mix
/// format) into one stream, each input with its own gain.
///
/// Inputs are summed frame by frame; an input that ends early contributes silence until
/// every input has ended. Gains ramp like [`crate::nodes::Gain`], so moving them (for a
/// crossfade) never clicks.
pub struct MixSource {
    spec: StreamSpec,
    rate: NonZeroU32,
    block_frames: usize,
    inputs: Vec<Input>,
    gains: Vec<f32>,
    position: u64,
    epoch: Epoch,
}

impl MixSource {
    /// A mixer producing `spec` in blocks of `block_frames`.
    ///
    /// # Errors
    ///
    /// * If the sample rate is 0
    pub fn new(spec: StreamSpec, block_frames: usize) -> Result<Self> {
        Ok(Self {
            rate: NonZeroU32::new(spec.sample_rate)
                .ok_or_else(|| PipelineError::new(ErrorKind::Unsupported, "sample rate 0"))?,
            spec,
            block_frames: block_frames.max(1),
            inputs: vec![],
            gains: vec![],
            position: 0,
            epoch: Epoch::INITIAL,
        })
    }

    /// Adds an input chain, returning the handle of its gain (0–4, starting at 1).
    ///
    /// # Errors
    ///
    /// * If the chain's ports do not lead to decoded audio
    pub fn add_input(&mut self, chain: Chain) -> Result<ParamHandle> {
        let captured = Arc::new(Mutex::new(vec![]));
        let segment = chain.into_segment(MixInputSink {
            spec: self.spec,
            captured: Arc::clone(&captured),
        })?;
        let handle = ParamHandle::new(VOLUME);
        self.inputs.push(Input {
            segment,
            captured,
            gain: ParamSmoother::new(handle.clone(), self.spec.sample_rate / 100),
            buffer: vec![Vec::new(); usize::from(self.spec.channels.count())],
            ended: false,
        });
        Ok(handle)
    }
}

impl Source for MixSource {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("mix", PortKind::Pcm)
            .with_config("inputs", &self.inputs.len())
            .with_config("sample_rate", &self.spec.sample_rate)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        for input in &mut self.inputs {
            input.segment.start()?;
            input.collect();
        }
        Ok(FormatInfo::new(Format::Pcm(self.spec)))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        for input in &mut self.inputs {
            input.fill(self.block_frames)?;
        }
        let all_ended = self.inputs.iter().all(|input| input.ended);
        let frames = if all_ended {
            self.inputs
                .iter()
                .map(Input::buffered)
                .max()
                .unwrap_or(0)
                .min(self.block_frames)
        } else {
            self.inputs
                .iter()
                .filter(|input| !input.ended)
                .map(Input::buffered)
                .min()
                .unwrap_or(0)
                .min(self.block_frames)
        };
        if frames == 0 {
            return Ok(if all_ended { Pull::End } else { Pull::More });
        }

        let mut block =
            out.pool()
                .silent_block(self.spec, frames, MediaPos::new(self.position, self.rate));
        let Self { inputs, gains, .. } = self;
        for input in inputs {
            input.gain.update();
            let available = input.buffered().min(frames);
            gains.clear();
            gains.extend((0..frames).map(|_| input.gain.next()));
            for (channel, plane) in block.planes_mut().enumerate() {
                let Some(buffer) = input.buffer.get_mut(channel) else {
                    continue;
                };
                for ((sample, source), gain) in plane.iter_mut().zip(buffer.iter()).zip(&*gains) {
                    *sample += source * gain;
                }
                buffer.drain(..available);
            }
        }
        self.position += frames as u64;
        out.emit(Data::Pcm(block))?;
        Ok(Pull::More)
    }

    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        self.epoch = self.epoch.next();
        let mut landed = None;
        for input in &mut self.inputs {
            let at = input.segment.seek(to, self.epoch)?;
            landed = landed.or(at);
            input.ended = false;
            for buffer in &mut input.buffer {
                buffer.clear();
            }
            // The discontinuity flushed nothing worth keeping: start from the new position.
            input
                .captured
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
        self.position = match to {
            SeekTarget::Time(time) => MediaPos::from_duration(time, self.rate).frames(),
            SeekTarget::Position(pos) => pos.rescale(self.rate).frames(),
            SeekTarget::Byte(_) => {
                return Err(PipelineError::new(
                    ErrorKind::Unsupported,
                    "a mix seeks by time",
                ));
            }
        };
        let _ = landed;
        Ok(MediaPos::new(self.position, self.rate))
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: self
                .inputs
                .iter()
                .all(|input| input.segment.source_capabilities().seekable),
            duration: None,
            byte_len: None,
            live: false,
        }
    }
}

#[cfg(all(test, feature = "resample"))]
mod tests {
    use moosicbox_audio_pipeline_models::{ChannelLayout, SampleFormat};

    use super::*;
    use crate::nodes::{CaptureSink, MemorySource};

    fn constant(rate: u32, layout: ChannelLayout, value: f32, frames: usize) -> Chain {
        let channels = usize::from(layout.count());
        Chain::new(
            MemorySource::new(
                StreamSpec::new(rate, layout, SampleFormat::F32),
                vec![vec![value; frames]; channels],
            )
            .unwrap()
            .with_block_frames(333),
        )
    }

    const fn stereo48() -> StreamSpec {
        StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32)
    }

    #[test]
    fn inputs_of_any_format_are_converted_and_summed() {
        let mut mix = MixSource::new(stereo48(), 512).unwrap();
        mix.add_input(constant(48_000, ChannelLayout::Stereo, 0.25, 4_800))
            .unwrap();
        let mono = mix
            .add_input(constant(48_000, ChannelLayout::Mono, 0.5, 9_600))
            .unwrap();
        mono.set(0.5);
        let (sink, captured) = CaptureSink::new(PortKind::Pcm);
        Chain::new(mix)
            .into_segment(sink)
            .unwrap()
            .run_to_end()
            .unwrap();
        let left: Vec<f32> = captured
            .take_interleaved()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|frame| frame[0])
            .collect();
        assert_eq!(left.len(), 9_600, "the longer input sets the length");
        // After the 10 ms gain ramp: 0.25 + 0.5 × 0.5 while both play, then 0.25 alone.
        assert!(left[480..4_800].iter().all(|s| (*s - 0.5).abs() < 1e-5));
        assert!(left[4_800..].iter().all(|s| (*s - 0.25).abs() < 1e-5));
    }

    #[test]
    fn a_different_rate_input_is_resampled_to_the_mix() {
        let mut mix = MixSource::new(stereo48(), 512).unwrap();
        mix.add_input(constant(44_100, ChannelLayout::Stereo, 0.3, 44_100))
            .unwrap();
        let (sink, captured) = CaptureSink::new(PortKind::Pcm);
        let summary = Chain::new(mix)
            .into_segment(sink)
            .unwrap()
            .run_to_end()
            .unwrap();
        assert_eq!(captured.take_interleaved().len(), 48_000 * 2);
        assert_eq!(summary.description.nodes.len(), 2);
    }

    #[test]
    fn seeking_moves_every_input() {
        let mut mix = MixSource::new(stereo48(), 480).unwrap();
        mix.add_input(constant(48_000, ChannelLayout::Stereo, 0.1, 48_000))
            .unwrap();
        mix.add_input(constant(48_000, ChannelLayout::Stereo, 0.2, 48_000))
            .unwrap();
        let landed = mix
            .seek(SeekTarget::Time(std::time::Duration::from_millis(500)))
            .unwrap();
        assert_eq!(landed.frames(), 24_000);
        let (sink, captured) = CaptureSink::new(PortKind::Pcm);
        Chain::new(mix)
            .into_segment(sink)
            .unwrap()
            .run_to_end()
            .unwrap();
        let samples = captured.take_interleaved();
        assert_eq!(samples.len(), 24_000 * 2);
        assert!(samples[2_000..].iter().all(|s| (*s - 0.3).abs() < 1e-5));
    }
}
