//! A Matroska video track as a pipeline source.

use std::collections::VecDeque;

use moosicbox_matroska::{Demuxer, Packet};
use moosicbox_video_pipeline::{
    Emitter, EncodedVideoPacket, ErrorKind, Format, NodeDescriptor, PipelineError, PortKind, Pull,
    Result, Source,
    models::{Rational, Timestamp, VideoStreamSpec},
};
use switchy_thread::sync::Arc;

use crate::{
    input::MediaRead,
    segmenter::Finished,
    subtitles::{SubtitlePacket, Subtitles, look_back},
};

/// How far the video is read ahead of what is given out when there are subtitles to draw, in
/// seconds: files may store a subtitle after the picture it appears on.
const AHEAD: i64 = 1;

#[allow(clippy::needless_pass_by_value)] // for `map_err`
fn demux_error(error: moosicbox_matroska::Error) -> PipelineError {
    PipelineError::from_source(ErrorKind::Demux, error)
}

/// Reads one video track from the keyframe at or before an instant, until the segmenter has
/// all it needs.
pub struct VideoPackets {
    demuxer: Demuxer<Box<dyn MediaRead>>,
    track: u64,
    stream: VideoStreamSpec,
    from: Timestamp,
    finished: Arc<Finished>,
    subtitles: Option<WithSubtitles>,
}

/// Reading subtitles along with the video.
struct WithSubtitles {
    subtitles: Subtitles,
    /// The start of the first segment to draw them in.
    start: Timestamp,
    /// The keyframe the video starts at. What is read before it is read for the subtitles.
    keyframe: Option<Timestamp>,
    /// Video read and not given out.
    held: VecDeque<Packet>,
    /// The latest picture read.
    read: Option<Timestamp>,
    /// The latest picture given out. A subtitle that comes after its picture is left out, or it
    /// would show only when the rungs are slow.
    given: Option<Timestamp>,
    ended: bool,
}

impl WithSubtitles {
    /// The next packet of the video, once the subtitles around it have been read.
    fn next(&mut self, demuxer: &mut Demuxer<Box<dyn MediaRead>>) -> Result<Option<Packet>> {
        loop {
            let ahead = |packet: &Packet| {
                let far = packet
                    .timestamp
                    .checked_add(Timestamp::new(AHEAD, Rational::ONE));
                self.read >= far
            };
            if let Some(packet) = self.held.pop_front_if(|x| self.ended || ahead(x)) {
                self.given = self.given.max(Some(packet.timestamp));
                match self.keyframe {
                    Some(keyframe) if packet.timestamp != keyframe => continue,
                    _ => self.keyframe = None,
                }
                return Ok(Some(packet));
            }
            if self.ended {
                return Ok(None);
            }
            match demuxer.next_packet().map_err(demux_error)? {
                None => self.ended = true,
                Some(packet) if packet.track == self.subtitles.track => {
                    if self.given.is_none_or(|given| given < packet.timestamp) {
                        self.subtitles.shelf.put(SubtitlePacket {
                            pts: packet.timestamp,
                            duration: packet.duration,
                            data: packet.data,
                        });
                    }
                }
                Some(packet) => {
                    self.read = self.read.max(Some(packet.timestamp));
                    self.held.push_back(packet);
                }
            }
        }
    }
}

impl VideoPackets {
    pub const fn new(
        demuxer: Demuxer<Box<dyn MediaRead>>,
        track: u64,
        stream: VideoStreamSpec,
        from: Timestamp,
        finished: Arc<Finished>,
    ) -> Self {
        Self {
            demuxer,
            track,
            stream,
            from,
            finished,
            subtitles: None,
        }
    }

    /// Reads `subtitles` too, for segments from the one that starts at `start`.
    pub fn with_subtitles(mut self, subtitles: Subtitles, start: Timestamp) -> Self {
        self.subtitles = Some(WithSubtitles {
            subtitles,
            start,
            keyframe: None,
            held: VecDeque::new(),
            read: None,
            given: None,
            ended: false,
        });
        self
    }

    /// Goes to the last keyframe of the video at or before `to`, and says when it is.
    fn go_to(&mut self, to: Timestamp) -> Result<Option<Timestamp>> {
        if to.ticks() > 0 {
            self.demuxer.seek(to, Some(self.track)).map_err(demux_error)
        } else {
            self.demuxer.rewind().map_err(demux_error)?;
            Ok(None)
        }
    }
}

impl Source for VideoPackets {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::source("matroska_video", PortKind::Packets)
            .with_config("track", &self.track)
    }

    fn start(&mut self) -> Result<Format> {
        let subtitles = self.subtitles.as_ref();
        let (track, since) = (
            subtitles.map(|x| x.subtitles.track),
            subtitles.map(|x| x.start),
        );
        self.demuxer
            .select_tracks(std::iter::once(self.track).chain(track))
            .map_err(demux_error)?;
        let keyframe = self.go_to(self.from)?;
        if let Some(since) = since
            && keyframe.is_some()
        {
            // As far before the first subtitle needed as later ones are read ahead.
            let since = look_back(since);
            let ahead = Timestamp::new(AHEAD, Rational::ONE);
            self.go_to(since.checked_sub(ahead).unwrap_or(since))?;
        }
        if let Some(subtitles) = &mut self.subtitles {
            subtitles.keyframe = keyframe;
        }
        Ok(self.stream.clone().into())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if self.finished.is_set() {
            return Ok(Pull::End);
        }
        let packet = match &mut self.subtitles {
            Some(subtitles) => subtitles.next(&mut self.demuxer)?,
            None => self.demuxer.next_packet().map_err(demux_error)?,
        };
        let Some(packet) = packet else {
            return Ok(Pull::End);
        };
        let base = packet.timestamp.base();
        let mut coded =
            EncodedVideoPacket::new(packet.data, packet.timestamp).with_keyframe(packet.keyframe);
        coded.duration = packet.duration.and_then(|duration| duration.rescale(base));
        out.emit(coded)?;
        Ok(Pull::More)
    }
}
