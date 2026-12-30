//! Audio renditions: one source track into packets of one codec and layout, cut with the video.
//!
//! Like a video rung's, every segment is made afresh and so is the same in every run: its
//! source packets are picked by their times, its decoder and encoder start early enough to have
//! settled, and its packets have their places on a grid that starts at the title's beginning.
//! Rendition packets need no edit list: the encoder is fed ahead by its delay, so that packet
//! `k` decodes to the sound of `k·N` to `(k + 1)·N`.

mod backend;
mod place;
mod stages;

use std::{collections::VecDeque, num::NonZeroU32, ops::Range, time::Duration};

use moosicbox_audio_pipeline::{
    Chain, EncodedPacket, ErrorKind, PipelineError,
    models::{Epoch, MediaPos, TrackTag},
    nodes::{ChannelMap, Resample},
};
use moosicbox_matroska::{Demuxer, Packet, Track};
use moosicbox_mp4::{SampleEntry, TimedSample};
use moosicbox_transcode_models::{AudioRendition, AudioRenditionCodec, Progress, SegmentTimeline};
use moosicbox_video_pipeline::models::{Rational, Timestamp};
use switchy_thread::sync::Arc;

pub use backend::{
    AudioBackends, AudioDecoder, AudioDecoderFactory, AudioEncoder, AudioEncoderFactory,
};

use crate::{
    error::{Error, Result},
    input::MediaRead,
    rung::{TRACK_ID, fragment},
    segmenter::Finished,
    sink::{InitSegment, MediaSegment, SegmentSink, StreamInfo},
    title::container_error,
};
use place::{Clock, arrange};
use stages::{Capture, Collect, Cut, Packets, Pcm};

/// The output's sample rate.
const RATE: u32 = AudioRenditionCodec::SAMPLE_RATE;
/// 1/25 s in samples of the output. Every usual sample rate has a whole number of samples in it,
/// so sound that starts at a multiple of it starts with a sample at either rate.
const STEP: i64 = RATE as i64 / 25;
/// Packets encoded and dropped before a segment's first, for the encoder to settle.
const PRIMING: u32 = 8;
/// Sound given to the resampler around what is needed, in samples of the output.
const MARGIN: i64 = 2 * STEP;
/// How long decoders are given to settle, unless the track says that it takes longer.
const PRE_ROLL: Duration = Duration::from_millis(250);

fn internal(message: impl Into<String>) -> Error {
    PipelineError::new(ErrorKind::Internal, message).into()
}

/// The sound a segment is made of, in samples of the output from the title's start.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Window {
    /// What is decoded and resampled: from and until a multiple of [`STEP`].
    sound: Range<i64>,
    /// How much of its start the encoder is not given.
    skip: usize,
    /// How much the encoder is given.
    take: usize,
}

impl Window {
    /// The sound that `packets` packets of `samples` samples from packet `first` need of an
    /// encoder that delays it by `delay` samples.
    fn new(first: u64, packets: u64, samples: u32, delay: u32) -> Option<Self> {
        let samples = i64::from(samples);
        let take = i64::try_from(packets)
            .ok()?
            .checked_add(PRIMING.into())?
            .checked_mul(samples)?;
        let from = i64::try_from(first)
            .ok()?
            .checked_sub(PRIMING.into())?
            .checked_mul(samples)?
            .checked_add(delay.into())?;
        let start = (from - MARGIN).div_euclid(STEP) * STEP;
        let end = from.checked_add(take)?.checked_add(MARGIN + STEP - 1)?;
        Some(Self {
            sound: start..end.div_euclid(STEP) * STEP,
            skip: usize::try_from(from - start).ok()?,
            take: usize::try_from(take).ok()?,
        })
    }
}

/// Reads one track's packets by time, forwards.
struct Reader {
    demuxer: Demuxer<Box<dyn MediaRead>>,
    track: u64,
    /// Read, and maybe needed again: neighbouring segments share packets.
    held: VecDeque<Packet>,
    started: bool,
    ended: bool,
}

impl Reader {
    /// The time of the track's first packet.
    fn first(&mut self) -> Result<Option<Timestamp>> {
        self.demuxer
            .select_tracks([self.track])
            .and_then(|()| self.demuxer.rewind())
            .and_then(|()| self.demuxer.next_packet())
            .map(|packet| packet.map(|x| x.timestamp))
            .map_err(container_error)
    }

    /// The packets from the last keyframe at or before `from` until `until`: the same ones
    /// whatever was read before. `from` must not go back.
    fn window(&mut self, from: Timestamp, until: Timestamp) -> Result<Vec<Packet>> {
        if !self.started {
            self.started = true;
            self.demuxer
                .seek(from, Some(self.track))
                .map_err(container_error)?;
        }
        while !self.ended && self.held.back().is_none_or(|x| x.timestamp < until) {
            match self.demuxer.next_packet().map_err(container_error)? {
                Some(packet) => self.held.push_back(packet),
                None => self.ended = true,
            }
        }
        let start = self
            .held
            .iter()
            .rfind(|x| x.keyframe && x.timestamp <= from)
            .map(|x| x.timestamp);
        if let Some(start) = start {
            // Of a lace whose packets share a time, all belong.
            while let Some(packet) = self.held.front()
                && !(packet.keyframe && packet.timestamp == start)
            {
                self.held.pop_front();
            }
        }
        Ok(self
            .held
            .iter()
            .take_while(|x| x.timestamp < until)
            .cloned()
            .collect())
    }
}

/// An audio rendition to make.
pub struct Work {
    pub rendition: AudioRendition,
    pub track: Track,
    pub demuxer: Demuxer<Box<dyn MediaRead>>,
    pub timeline: SegmentTimeline,
    pub segments: Range<u64>,
    pub backends: AudioBackends,
    pub sink: Arc<dyn SegmentSink>,
    pub cancelled: Arc<Finished>,
}

impl Work {
    /// Makes every segment.
    pub fn run(self) -> Result<()> {
        let decoder = self.backends.decoder_for(&self.track)?;
        let (encoder, opened) = self.backends.encoder_for(&self.rendition)?;
        let mut reader = Reader {
            demuxer: self.demuxer,
            track: self.track.number,
            held: VecDeque::new(),
            started: false,
            ended: false,
        };
        let maker = Maker {
            entry: header_entry(opened.entry.clone()),
            sound: Sound {
                first: reader.first()?,
                decoder,
                cancelled: self.cancelled,
                track: self.track,
            },
            rendition: self.rendition,
            timeline: self.timeline,
            encoder,
            sink: self.sink,
        };
        maker.begin(self.segments.start)?;
        let mut opened = Some(opened);
        for index in self.segments {
            maker.segment(index, &mut reader, opened.take())?;
        }
        Ok(())
    }
}

/// Makes the segments of a rendition.
struct Maker {
    rendition: AudioRendition,
    timeline: SegmentTimeline,
    encoder: Arc<dyn AudioEncoderFactory>,
    /// The packets' description, as in the header.
    entry: SampleEntry,
    sound: Sound,
    sink: Arc<dyn SegmentSink>,
}

impl Maker {
    /// Sends the header.
    fn begin(&self, segment: u64) -> Result<()> {
        let id = &self.rendition.id;
        let backend = self.encoder.name().to_string();
        let track = moosicbox_mp4::Track::new(TRACK_ID, RATE_NON_ZERO, self.entry.clone());
        let init = moosicbox_mp4::InitSegment::new(vec![track])
            .with_duration(self.timeline.duration())
            .to_vec()
            .map_err(mux_error)?;
        self.sink.progress(Progress::RenditionStarted {
            rendition: id.clone(),
            segment,
            backend: backend.clone(),
        });
        self.sink
            .init(InitSegment {
                rendition: id.clone(),
                backend,
                stream: StreamInfo::Audio {
                    entry: self.entry.clone(),
                    channels: self.rendition.layout.count(),
                    kbps: self.rendition.kbps.get(),
                },
                data: init.into(),
            })
            .map_err(|error| Error::Sink(error.to_string()))
    }

    /// Makes segment `index`, with the encoder `opened` if there is one yet.
    fn segment(&self, index: u64, reader: &mut Reader, opened: Option<AudioEncoder>) -> Result<()> {
        let encoder = match opened {
            Some(opened) => opened,
            None => self.encoder.open(&self.rendition)?.ok_or_else(|| {
                let name = self.encoder.name();
                internal(format!("{name} does not encode this any more"))
            })?,
        };
        if header_entry(encoder.entry) != self.entry {
            return Err(internal("the encoder's configuration is not the header's"));
        }
        let samples = self.rendition.codec.packet_samples();
        let grid = self.rendition.codec.grid();
        let too_long = || internal("a packet's time does not fit");
        let at = |unit| grid.start(unit).ok_or_else(too_long);
        let units = self.timeline.units(index, grid).ok_or_else(too_long)?;
        let count = units.end - units.start;
        let window =
            Window::new(units.start, count, samples, encoder.delay).ok_or_else(too_long)?;

        let pcm = self.sound.decode(reader, &self.rendition, &window)?;
        let packets = self.sound.encode(pcm, &window, encoder.node)?;
        let timed = packets
            .into_iter()
            .skip(PRIMING as usize)
            .zip(units.clone())
            .map(|(packet, unit)| {
                if packet.duration != samples {
                    let duration = packet.duration;
                    return Err(internal(format!(
                        "a packet of {duration} samples instead of {samples}"
                    )));
                }
                let duration = Timestamp::new(1, grid.unit_seconds());
                Ok(TimedSample::audio(packet.data, at(unit)?, duration))
            })
            .collect::<Result<Vec<_>>>()?;
        if timed.len() as u64 != count {
            let made = timed.len();
            return Err(internal(format!(
                "the encoder made {made} of the {count} packets of segment {index}"
            )));
        }
        let data = fragment(index, RATE_NON_ZERO, timed).map_err(mux_error)?;
        let bytes = data.len() as u64;
        if self.sound.cancelled.is_set() {
            return Err(PipelineError::cancelled().into());
        }
        let rendition = &self.rendition.id;
        self.sink
            .segment(MediaSegment {
                rendition: rendition.clone(),
                index,
                start: at(units.start)?,
                duration: at(count)?,
                data,
            })
            .map_err(|error| Error::Sink(error.to_string()))?;
        self.sink.progress(Progress::SegmentFinished {
            rendition: rendition.clone(),
            segment: index,
            bytes,
        });
        Ok(())
    }
}

#[allow(clippy::needless_pass_by_value)] // for `map_err`
fn mux_error(error: moosicbox_mp4::Error) -> Error {
    PipelineError::from_source(ErrorKind::Internal, error).into()
}

/// The sample entry of a rendition, whose packets are already in their places: there is nothing
/// to skip.
const fn header_entry(mut entry: SampleEntry) -> SampleEntry {
    if let SampleEntry::Opus(opus) = &mut entry {
        opus.pre_skip = 0;
    }
    entry
}

/// How a track's packets become sound.
struct Sound {
    track: Track,
    /// The time of its first packet.
    first: Option<Timestamp>,
    decoder: Arc<dyn AudioDecoderFactory>,
    cancelled: Arc<Finished>,
}

impl Sound {
    /// The sample rate that packets' positions are given in.
    fn declared_rate(&self) -> NonZeroU32 {
        let rate = self.track.audio.as_ref().map_or(0.0, |x| x.sample_rate);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // saturates
        let rate = rate.round() as u32;
        NonZeroU32::new(rate)
            .or_else(|| NonZeroU32::new(RATE))
            .unwrap_or(NonZeroU32::MIN)
    }

    /// The window's sound, in the rendition's layout and at the source's rate.
    fn decode(
        &self,
        reader: &mut Reader,
        rendition: &AudioRendition,
        window: &Window,
    ) -> Result<Pcm> {
        let at = |samples| Timestamp::new(samples, Rational::per_second(RATE));
        let samples = |duration: Duration| {
            i64::try_from(MediaPos::from_duration(duration, RATE_NON_ZERO).frames())
                .map_err(|_| internal("a delay does not fit"))
        };
        let delay = samples(self.track.codec_delay)?;
        let pre_roll = samples(PRE_ROLL.max(self.track.seek_pre_roll))?;
        let packets = reader.window(
            at(window.sound.start + delay - pre_roll),
            at(window.sound.end + delay),
        )?;

        let declared = self.declared_rate();
        let packets = packets
            .into_iter()
            .map(|packet| encoded(packet, declared))
            .collect::<Option<VecDeque<_>>>()
            .ok_or_else(|| internal("a packet's time does not fit"))?;
        let decoder = self.decoder.open(&self.track)?.ok_or_else(|| {
            internal(format!(
                "{} does not decode this any more",
                self.decoder.name()
            ))
        })?;
        let collect = Collect::default();
        let collected = collect.blocks();
        let mut chain = Chain::new(Packets::new(
            decoder.input,
            packets,
            Arc::clone(&self.cancelled),
        ));
        chain.push_boxed(decoder.node);
        chain.push(ChannelMap::node(rendition.layout));
        chain.into_segment(collect)?.run_to_end()?;

        let blocks = Collect::take(&collected);
        // Without any sound the rate does not matter.
        let rate = blocks.first().map_or(RATE, |x| x.spec().sample_rate);
        let clock = Clock::new(rate, self.first, self.track.codec_delay)?;
        let steps = window.sound.start / STEP..window.sound.end / STEP;
        Ok(Pcm::new(
            rate,
            rendition.layout,
            arrange(&blocks, &clock, steps, rendition.layout.count().into())?,
        ))
    }

    /// The window's packets, starting with those that only prime the encoder.
    fn encode(
        &self,
        pcm: Pcm,
        window: &Window,
        encoder: Box<dyn moosicbox_audio_pipeline::Processor>,
    ) -> Result<Vec<EncodedPacket>> {
        let capture = Capture::default();
        let captured = capture.packets();
        let mut chain = Chain::new(pcm.with_cancel(Arc::clone(&self.cancelled)));
        chain.push(Resample::node(RATE)?);
        chain.push(Cut::new(window.skip, window.take));
        chain.push_boxed(encoder);
        chain.into_segment(capture)?.run_to_end()?;
        Ok(Capture::take(&captured))
    }
}

/// The output's sample rate.
const RATE_NON_ZERO: NonZeroU32 = match NonZeroU32::new(RATE) {
    Some(rate) => rate,
    None => NonZeroU32::MIN,
};

fn encoded(packet: Packet, rate: NonZeroU32) -> Option<EncodedPacket> {
    let position = packet
        .timestamp
        .rescale(Rational::per_second(rate.get()))?
        .ticks();
    let frames = |nanos: u64| {
        let frames = MediaPos::from_duration(Duration::from_nanos(nanos), rate).frames();
        u32::try_from(frames).ok()
    };
    let padding = packet.discard_padding.unwrap_or(0);
    let trim = frames(padding.unsigned_abs())?;
    let duration = packet
        .duration
        .and_then(|x| x.rescale(Rational::NANOSECONDS))
        .and_then(|x| u64::try_from(x.ticks()).ok());
    Some(EncodedPacket {
        data: packet.data,
        pts: MediaPos::new(u64::try_from(position).unwrap_or(0), rate),
        duration: frames(duration.unwrap_or(0))?,
        trim_start: if padding < 0 { trim } else { 0 },
        trim_end: if padding > 0 { trim } else { 0 },
        keyframe: packet.keyframe,
        epoch: Epoch::INITIAL,
        track: TrackTag::default(),
    })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn windows_start_on_whole_samples_and_reach_back_for_the_encoder() {
        for (first, delay) in [(0, 0), (0, 312), (300, 312), (281, 2_048)] {
            let window = Window::new(first, 50, 960, delay).unwrap();
            assert_eq!(window.sound.start % STEP, 0);
            assert_eq!(window.sound.end % STEP, 0);
            let from = window.sound.start + i64::try_from(window.skip).unwrap();
            let first = i64::try_from(first).unwrap();
            assert_eq!(from, (first - 8) * 960 + i64::from(delay));
            assert_eq!(window.take, 58 * 960);
            let until = from + i64::try_from(window.take).unwrap();
            assert!(window.sound.end - until >= MARGIN);
            assert!(from - window.sound.start >= MARGIN);
        }
        assert_eq!(Window::new(u64::MAX, 1, 960, 0), None);
        assert_eq!(Window::new(1 << 62, 1, 960, 0), None);
    }
}
