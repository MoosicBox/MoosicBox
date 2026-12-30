//! Bitmap subtitles drawn into the video.
//!
//! The job's source reads the track along with the video and shelves its packets before the
//! frames they are drawn on leave it. Each rung draws them after scaling, sharp at its size.
//! Like all else, what a segment shows does not depend on the run: each starts a new decoder on
//! the packets from a fixed time before it.

use moosicbox_matroska::{Track, TrackKind};
use moosicbox_subtitle_pgs::PgsDecoder;
use moosicbox_subtitle_vobsub::{VobSubConfig, VobSubDecoder};
use moosicbox_transcode_models::{BurnIn, SegmentTimeline};
use moosicbox_video_filters::{OverlayMode, SubtitleOverlay, SubtitlePicture, nodes::view_mut};
use moosicbox_video_pipeline::{
    Data, Emitter, ErrorKind, Format, Negotiated, NodeDescriptor, PortKind, Processor, Result,
    models::{Rational, Timestamp},
    node::frame_stream,
};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use crate::error::node_error;

/// How long before a segment, in seconds, its subtitles are read from. One that appeared
/// earlier and still shows is missing from the segment.
const LOOK_BACK: i64 = 10;

/// From when on the subtitles of what starts at `start` are read.
pub fn look_back(start: Timestamp) -> Timestamp {
    start
        .checked_sub(Timestamp::new(LOOK_BACK, Rational::ONE))
        .unwrap_or(start)
}

/// A packet of a subtitle track.
#[derive(Debug, Clone)]
pub struct SubtitlePacket {
    pub pts: Timestamp,
    pub duration: Option<Timestamp>,
    pub data: bytes::Bytes,
}

/// The packets read so far, by time. Rungs are at different places and new ones join, so all
/// are kept for as long as the job runs: a whole film's are some tens of megabytes.
#[derive(Debug, Clone, Default)]
pub struct Shelf(Arc<Mutex<Vec<SubtitlePacket>>>);

impl Shelf {
    pub fn put(&self, packet: SubtitlePacket) {
        let mut packets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let at = packets.partition_point(|x| x.pts <= packet.pts);
        packets.insert(at, packet);
    }

    /// The packet after the first `taken`, if it is not after `until`.
    fn take(&self, taken: usize, until: Timestamp) -> Option<SubtitlePacket> {
        let packets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        packets.get(taken).filter(|x| x.pts <= until).cloned()
    }

    /// How many packets are before `from`.
    fn before(&self, from: Timestamp) -> usize {
        let packets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        packets.partition_point(|x| x.pts < from)
    }
}

/// How a track is decoded.
#[derive(Debug, Clone)]
enum Kind {
    Pgs,
    VobSub(Box<VobSubConfig>),
}

enum Decoder {
    Pgs(PgsDecoder),
    VobSub(VobSubDecoder),
}

impl Decoder {
    /// Decodes a packet. Damage costs what it hits.
    fn decode(&mut self, packet: &SubtitlePacket, overlay: &mut SubtitleOverlay) {
        let sent = match self {
            Self::Pgs(decoder) => decoder
                .send(&packet.data, packet.pts)
                .map_err(|error| error.to_string()),
            Self::VobSub(decoder) => decoder
                .send(&packet.data, packet.pts)
                .map_err(|error| error.to_string()),
        };
        if let Err(error) = sent {
            log::debug!("at {:.3} s: {error}", packet.pts.as_secs_f64());
        }
        while let Some(picture) = self.receive(packet) {
            if let Err(error) = overlay.push(picture) {
                log::debug!("at {:.3} s: {error}", packet.pts.as_secs_f64());
            }
        }
    }

    fn receive(&mut self, packet: &SubtitlePacket) -> Option<SubtitlePicture> {
        match self {
            Self::Pgs(decoder) => decoder.receive(),
            Self::VobSub(decoder) => decoder.receive().map(|mut picture| {
                // Units that do not say when they end leave that to the container.
                picture.end = picture
                    .end
                    .or_else(|| packet.pts.checked_add(packet.duration?));
                picture
            }),
        }
    }
}

/// The subtitles of a job.
#[derive(Debug, Clone)]
pub struct Subtitles {
    pub track: u64,
    pub shelf: Shelf,
    mode: OverlayMode,
    kind: Kind,
}

impl Subtitles {
    /// The subtitles `plan` picks, unless `track` is none that can be drawn.
    pub fn new(plan: BurnIn, track: &Track) -> Option<Self> {
        if track.kind != TrackKind::Subtitle {
            return None;
        }
        let kind = match track.codec_id.as_str() {
            "S_HDMV/PGS" => Kind::Pgs,
            "S_VOBSUB" => {
                let idx = track.codec_private.as_deref().unwrap_or_default();
                let config = VobSubConfig::from_idx(&String::from_utf8_lossy(idx));
                Kind::VobSub(Box::new(config))
            }
            _ => return None,
        };
        Some(Self {
            track: track.number,
            shelf: Shelf::default(),
            mode: if plan.forced_only {
                OverlayMode::ForcedOnly
            } else {
                OverlayMode::All
            },
            kind,
        })
    }

    fn decoder(&self) -> Decoder {
        match &self.kind {
            Kind::Pgs => Decoder::Pgs(PgsDecoder::new()),
            Kind::VobSub(config) => Decoder::VobSub(VobSubDecoder::new((**config).clone())),
        }
    }
}

struct Current {
    segment: u64,
    decoder: Decoder,
    overlay: SubtitleOverlay,
    /// How many packets of the shelf are done with. Packets come to it in time for the first
    /// frame they show on, so none is put before these any more.
    taken: usize,
}

/// Draws a job's subtitles onto the frames of a rung.
pub struct DrawSubtitles {
    subtitles: Subtitles,
    timeline: SegmentTimeline,
    current: Option<Current>,
}

impl DrawSubtitles {
    pub const fn new(subtitles: Subtitles, timeline: SegmentTimeline) -> Self {
        Self {
            subtitles,
            timeline,
            current: None,
        }
    }

    fn begin(&self, segment: u64) -> Result<Current> {
        let start = self
            .timeline
            .start(segment)
            .ok_or_else(|| node_error(ErrorKind::Internal, "a segment's times do not fit"))?;
        Ok(Current {
            segment,
            decoder: self.subtitles.decoder(),
            overlay: SubtitleOverlay::new(self.subtitles.mode),
            taken: self.subtitles.shelf.before(look_back(start)),
        })
    }
}

impl Processor for DrawSubtitles {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::processor("burn_in", PortKind::Frames, PortKind::Frames)
            .with_config("track", &self.subtitles.track)
            .with_config("show", &format!("{:?}", self.subtitles.mode))
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        frame_stream(input)?;
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Frame(mut frame) = data else {
            return Err(node_error(
                ErrorKind::Internal,
                "subtitles are drawn on frames",
            ));
        };
        let pts = frame.pts();
        let segment = self.timeline.segment_at(pts);
        let mut current = match self.current.take() {
            Some(current) if current.segment == segment => current,
            _ => self.begin(segment)?,
        };
        while let Some(packet) = self.subtitles.shelf.take(current.taken, pts) {
            current.taken += 1;
            current.decoder.decode(&packet, &mut current.overlay);
        }
        // Looked at first, because writing copies a frame that other rungs share.
        if current.overlay.is_visible_at(pts) {
            frame = frame.to_cpu(out.pool())?;
            current.overlay.draw(&mut view_mut(&mut frame)?, pts);
        }
        self.current = Some(current);
        out.emit(frame)
    }
}
