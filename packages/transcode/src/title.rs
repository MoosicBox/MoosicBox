//! What a title holds, learned once and used by every job on it.

use moosicbox_matroska::{Demuxer, Track};
use moosicbox_transcode_models::{LadderPlan, SegmentTimeline};
use moosicbox_video_pipeline::{
    BackendPreference, CodecRegistry, EncodedVideoPacket, ErrorKind, FramePool, PipelineError,
    VideoFrame,
    models::{
        FrameSpec, MatrixCoefficients, PixelFormat, Rational, Rounding, Timestamp, VideoStreamSpec,
    },
};
use switchy_thread::sync::Arc;

use crate::{
    error::{Error, Result},
    input::{MediaInput, MediaRead},
};

/// How many packets are tried for a first picture.
const PROBE_PACKETS: usize = 600;
/// How many packets' times are compared with the frame rate the container says.
const PACED_PACKETS: usize = 30;

/// A title's video, as jobs decode it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleVideo {
    /// The track's number.
    pub track: u64,
    /// The coded stream.
    pub stream: VideoStreamSpec,
    /// The decoded frames: their size and format as the decoder gives them, their shape as the
    /// container says, if it does.
    pub frame: FrameSpec,
    /// Frames per second.
    pub frame_rate: Rational,
}

/// An opened title.
#[derive(Clone)]
pub struct Title {
    input: Arc<dyn MediaInput>,
    tracks: Vec<Track>,
    duration: Option<Timestamp>,
    video: Option<TitleVideo>,
}

impl std::fmt::Debug for Title {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Title")
            .field("tracks", &self.tracks)
            .field("duration", &self.duration)
            .field("video", &self.video)
            .finish_non_exhaustive()
    }
}

#[allow(clippy::needless_pass_by_value)] // for `map_err`
pub fn container_error(error: moosicbox_matroska::Error) -> Error {
    Error::Container(error.to_string())
}

/// Opens `input` for reading packets.
pub fn demux(input: &dyn MediaInput) -> Result<Demuxer<Box<dyn MediaRead>>> {
    let read = input
        .open()
        .map_err(|error| Error::Input(error.to_string()))?;
    Demuxer::open(read).map_err(container_error)
}

impl Title {
    /// Reads what `input` (Matroska or `WebM`) holds, decoding its first picture with one of
    /// `codecs` if it has video.
    ///
    /// # Errors
    ///
    /// * [`Error::Input`] if the input cannot be opened
    /// * [`Error::Container`] if it is no readable Matroska file
    /// * [`Error::NoFrameRate`] if it has video whose frame rate nothing says
    /// * [`Error::Video`] if no backend decodes the video, or no picture comes of it
    pub fn open(
        input: Arc<dyn MediaInput>,
        codecs: &CodecRegistry,
        preference: &BackendPreference,
    ) -> Result<Self> {
        let mut demuxer = demux(&*input)?;
        let duration = demuxer.info().duration.and_then(|duration| {
            Timestamp::from_duration(duration, Rational::NANOSECONDS, Rounding::Nearest)
        });
        let tracks = demuxer.tracks().to_vec();
        let video = tracks
            .iter()
            .find_map(|track| Some((track.number, stream_of(track, demuxer.info().time_base)?)));
        let video = match video {
            Some((track, mut stream)) => {
                let container = tracks
                    .iter()
                    .find(|x| x.number == track)
                    .and_then(|x| x.video.clone());
                let (first, coded_rate) =
                    first_picture(&mut demuxer, track, &stream, codecs, preference)?;
                stream.frame_rate = match (stream.frame_rate, coded_rate) {
                    (Some(said), Some(coded))
                        if said != coded && !paced(&first_times(&mut demuxer)?, said) =>
                    {
                        log::debug!("the container says {said} frames a second, wrongly: {coded}");
                        Some(coded)
                    }
                    (said, coded) => said.or(coded),
                };
                let mut frame = *first.spec();
                if let Some(container) = container {
                    if let Some(aspect) = container.sample_aspect {
                        frame.sample_aspect = aspect;
                    }
                    if frame.color.matrix == MatrixCoefficients::Unspecified {
                        frame.color = container.color.unwrap_or(frame.color);
                    }
                }
                frame.color = frame.color.resolved_for_height(frame.height.get());
                Some(TitleVideo {
                    track,
                    frame_rate: stream.frame_rate.ok_or(Error::NoFrameRate)?,
                    stream,
                    frame,
                })
            }
            None => None,
        };
        Ok(Self {
            input,
            tracks,
            duration,
            video,
        })
    }

    /// The title's bytes.
    #[must_use]
    pub fn input(&self) -> &dyn MediaInput {
        &*self.input
    }

    /// Its tracks, for picking audio.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// The track numbered `number`.
    #[must_use]
    pub fn track(&self, number: u64) -> Option<&Track> {
        self.tracks.iter().find(|track| track.number == number)
    }

    /// Its first video track this pipeline has a name for.
    #[must_use]
    pub const fn video(&self) -> Option<&TitleVideo> {
        self.video.as_ref()
    }

    /// How long it is, when known.
    #[must_use]
    pub const fn duration(&self) -> Option<Timestamp> {
        self.duration
    }

    /// The same title lasting `duration`, for inputs that do not say or say it wrong. Every job
    /// whose segments are to join must be given the same.
    #[must_use]
    pub const fn with_duration(mut self, duration: Timestamp) -> Self {
        self.duration = Some(duration);
        self
    }

    /// The segments `plan` cuts the title into: enough to write its media playlists before
    /// anything is made.
    ///
    /// # Errors
    ///
    /// * [`Error::Timeline`] if the title's duration is unknown or zero, or it is too long
    pub fn timeline(&self, plan: &LadderPlan) -> Result<SegmentTimeline> {
        let duration = self
            .duration
            .unwrap_or_else(|| Timestamp::zero(Rational::ONE));
        Ok(SegmentTimeline::new(plan.segment_length(), duration)?)
    }
}

/// The coded video of `track`, if that is what it is.
fn stream_of(track: &Track, time_base: Rational) -> Option<VideoStreamSpec> {
    let codec = track.video_codec()?;
    let video = track.video.as_ref()?;
    // The decoder tells the real pixel format.
    let mut frame = FrameSpec::new(PixelFormat::Yuv420p, video.pixel_width, video.pixel_height)?;
    frame.sample_aspect = video.sample_aspect.unwrap_or(frame.sample_aspect);
    frame.color = video.color.unwrap_or_default();
    let mut stream = VideoStreamSpec::new(codec, frame, time_base);
    stream.frame_rate = track.frame_rate();
    stream.config = track.codec_config();
    Some(stream)
}

/// The times of the selected track's first packets, in order.
fn first_times(demuxer: &mut Demuxer<Box<dyn MediaRead>>) -> Result<Vec<Timestamp>> {
    demuxer.rewind().map_err(container_error)?;
    let mut times = vec![];
    while times.len() < PACED_PACKETS
        && let Some(packet) = demuxer.next_packet().map_err(container_error)?
    {
        times.push(packet.timestamp);
    }
    times.sort_unstable();
    Ok(times)
}

/// Whether `times` are whole frames of `rate` apart, but for their rounding to milliseconds.
///
/// Files are found that say another rate than their video has. Times that follow the rate tell
/// them from files whose video says another rate than it is shown at, which is as common: film
/// marked for pulldown.
fn paced(times: &[Timestamp], rate: Rational) -> bool {
    let Some(first) = times.first() else {
        return true;
    };
    let frame = rate.inverse().as_f64();
    times.iter().all(|time| {
        let after = time.as_secs_f64() - first.as_secs_f64();
        let off = (after / frame).round().mul_add(-frame, after);
        off.abs() < 0.001_1
    })
}

/// The first frame of a track, and the frame rate its decoder tells.
fn first_picture(
    demuxer: &mut Demuxer<Box<dyn MediaRead>>,
    track: u64,
    stream: &VideoStreamSpec,
    codecs: &CodecRegistry,
    preference: &BackendPreference,
) -> Result<(VideoFrame, Option<Rational>)> {
    demuxer.select_tracks([track]).map_err(container_error)?;
    // Else the decoder might repeat what the container says.
    let mut unpaced = stream.clone();
    unpaced.frame_rate = None;
    let mut decoder = codecs
        .open_decoder(&unpaced, preference)
        .map_err(PipelineError::from)?
        .codec;
    let pool = FramePool::new(4);
    let mut failure = None;
    for _ in 0..PROBE_PACKETS {
        let Some(packet) = demuxer.next_packet().map_err(container_error)? else {
            break;
        };
        let packet =
            EncodedVideoPacket::new(packet.data, packet.timestamp).with_keyframe(packet.keyframe);
        match decoder.send(packet).and_then(|()| decoder.receive(&pool)) {
            Ok(Some(frame)) => return Ok((frame, decoder.spec().frame_rate)),
            Ok(None) => {}
            Err(error) => failure = Some(error),
        }
    }
    if let Some(frame) = decoder.flush().and_then(|()| decoder.receive(&pool))? {
        return Ok((frame, decoder.spec().frame_rate));
    }
    Err(failure
        .unwrap_or_else(|| PipelineError::new(ErrorKind::Decode, "the video has no pictures"))
        .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_tell_which_frame_rate_is_wrong() {
        let film = Rational::new(24_000, 1_001).unwrap();
        let ntsc = Rational::new(30_000, 1_001).unwrap();
        let pal = Rational::new(25, 1).unwrap();
        let times = |fields: &[i64]| -> Vec<_> {
            let mut at = 0;
            let mut out = vec![];
            for length in fields.iter().cycle().take(PACED_PACKETS) {
                // Fields of 1001/60000 s, rounded to milliseconds.
                let millis = (at * 1_001 + 30) / 60;
                out.push(Timestamp::new(millis, Rational::MILLISECONDS));
                at += length;
            }
            out
        };
        let video = times(&[2]);
        assert!(paced(&video, ntsc));
        assert!(!paced(&video, pal));
        assert!(!paced(&video, film));
        // Film shown with 3:2 pulldown.
        assert!(!paced(&times(&[3, 2]), pal));
        // Film with its flags ignored: 24000/1001 frames a second.
        let film_times: Vec<_> = (0..30)
            .map(|x| Timestamp::new((x * 1_001 + 12) / 24, Rational::MILLISECONDS))
            .collect();
        assert!(paced(&film_times, film));
        assert!(paced(&[], film));
    }
}
