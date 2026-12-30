//! A Matroska video track as a pipeline source.

use moosicbox_matroska::Demuxer;
use moosicbox_video_pipeline::{
    Emitter, EncodedVideoPacket, ErrorKind, Format, NodeDescriptor, PipelineError, PortKind, Pull,
    Result, Source,
    models::{Timestamp, VideoStreamSpec},
};
use switchy_thread::sync::Arc;

use crate::{input::MediaRead, segmenter::Finished};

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
        }
    }
}

impl Source for VideoPackets {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::source("matroska_video", PortKind::Packets)
            .with_config("track", &self.track)
    }

    fn start(&mut self) -> Result<Format> {
        self.demuxer
            .select_tracks([self.track])
            .map_err(demux_error)?;
        if self.from.ticks() > 0 {
            self.demuxer
                .seek(self.from, Some(self.track))
                .map_err(demux_error)?;
        } else {
            self.demuxer.rewind().map_err(demux_error)?;
        }
        Ok(self.stream.clone().into())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if self.finished.is_set() {
            return Ok(Pull::End);
        }
        let Some(packet) = self.demuxer.next_packet().map_err(demux_error)? else {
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
