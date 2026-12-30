//! Drawing subtitles as a node.

use std::collections::VecDeque;

use moosicbox_video_pipeline::{
    Data, Emitter, Format, Negotiated, NodeDescriptor, PortKind, Processor, Result, StreamEvent,
    models::Epoch, node::frame_stream,
};
use switchy_thread::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{frame_of, view_mut};
use crate::overlay::{OverlayMode, SubtitleOverlay, SubtitlePicture};

/// Pictures by the epoch they belong to, in the order they came.
type Queue = VecDeque<(Epoch, SubtitlePicture)>;

/// Feeds the pictures of a subtitle track to a [`SubtitleNode`]. Clones feed the same node.
#[derive(Debug, Clone, Default)]
pub struct SubtitleFeed {
    queue: Arc<Mutex<Queue>>,
}

impl SubtitleFeed {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues the next picture of the track.
    ///
    /// The node does not wait for pictures: queue one before the frames it is drawn on reach
    /// the node. `epoch` is the pipeline's epoch the picture was read in, so that after a
    /// seek the node neither draws old pictures on new frames nor new ones on old frames;
    /// pictures of the track must be read again from where the seek went.
    ///
    /// # Errors
    ///
    /// * [`FilterError::Unsupported`](crate::FilterError::Unsupported) if its sizes make no
    ///   sense (see [`SubtitlePicture::check`])
    pub fn push(&self, epoch: Epoch, picture: SubtitlePicture) -> crate::Result<()> {
        picture.check()?;
        self.lock().push_back((epoch, picture));
        Ok(())
    }
}

/// Draws the subtitles of its [`SubtitleFeed`] onto the frames that pass. Put it after the
/// scaler, so that text is sharp at each size.
#[derive(Debug)]
pub struct SubtitleNode {
    feed: SubtitleFeed,
    overlay: SubtitleOverlay,
}

impl SubtitleNode {
    /// A node drawing the subtitles `mode` picks, and what feeds it.
    #[must_use]
    #[allow(clippy::new_ret_no_self)]
    pub fn new(mode: OverlayMode) -> (Self, SubtitleFeed) {
        let feed = SubtitleFeed::default();
        (
            Self {
                feed: feed.clone(),
                overlay: SubtitleOverlay::new(mode),
            },
            feed,
        )
    }

    /// Takes what was fed for `epoch`, dropping older pictures and leaving newer ones.
    fn take_fed(&mut self, epoch: Epoch) -> Result<()> {
        let mut queue = self.feed.lock();
        while let Some((fed, picture)) = queue.pop_front_if(|(fed, _)| *fed <= epoch) {
            if fed == epoch {
                self.overlay.push(picture)?;
            }
        }
        drop(queue);
        Ok(())
    }
}

impl Processor for SubtitleNode {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::processor("subtitles", PortKind::Frames, PortKind::Frames)
            .with_config("show", &format!("{:?}", self.overlay.mode()))
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        frame_stream(input)?;
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let mut frame = frame_of(data)?;
        self.take_fed(frame.epoch())?;
        // Looked at first, because writing copies a frame that other rungs share.
        if self.overlay.is_visible_at(frame.pts()) {
            frame = frame.to_cpu(out.pool())?;
            let pts = frame.pts();
            self.overlay.draw(&mut view_mut(&mut frame)?, pts);
        }
        out.emit(frame)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::Discontinuity { .. }) {
            self.overlay.clear();
        }
        out.emit_event(event.clone())
    }
}
