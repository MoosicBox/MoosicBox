//! What a title's fields need, judged over all of it.
//!
//! A filter that judged as it went would depend on where a run started, and a sample of a title
//! can be its logo. So a host has the whole title looked at once, and keeps the answer in its
//! plans.

use std::ops::ControlFlow;

use moosicbox_transcode_models::FieldProcessing;
use moosicbox_video_filters::{
    ContentDetector, ContentKind, DetectorCounts, DetectorOptions, Picture as _,
};
use moosicbox_video_pipeline::{
    BackendPreference, Chain, CodecRegistry, Data, FramePool, Item, Negotiated, NodeDescriptor,
    PipelineError, PortKind, Result, Sink,
    models::{Rational, Timestamp},
    node::frame_stream,
    nodes::DecodeNode,
};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use crate::{
    picture::CpuPicture,
    segmenter::Finished,
    source::VideoPackets,
    title::{Title, demux},
};

/// Decoded frames queued for the detector.
const DECODED: usize = 4;

type OnProgress = Box<dyn FnMut(Timestamp) -> ControlFlow<()> + Send>;

struct Look {
    detector: ContentDetector,
    previous: Option<(CpuPicture, Timestamp)>,
    /// The longest two frames that follow each other are apart, in seconds.
    apart: f64,
    pool: FramePool,
    on_progress: OnProgress,
    found: Arc<Mutex<(DetectorCounts, Option<ContentKind>)>>,
    /// Whether `on_progress` ended the search.
    enough: Arc<Mutex<bool>>,
}

impl Sink for Look {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::sink("content_detector", PortKind::Frames)
    }

    fn negotiate(&mut self, input: &moosicbox_video_pipeline::Format) -> Result<Negotiated> {
        frame_stream(input)?;
        // Frames of different shapes cannot be compared.
        self.previous = None;
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        let Item::Data(Data::Frame(frame)) = item else {
            return Ok(());
        };
        let pts = frame.pts();
        let picture = CpuPicture::new(&frame, &self.pool)?;
        let follows = |before: &Timestamp| {
            let apart = pts.as_secs_f64() - before.as_secs_f64();
            apart > 0.0 && apart < self.apart
        };
        let previous = self.previous.take().filter(|(_, before)| follows(before));
        self.detector.observe(
            previous
                .as_ref()
                .map(|(picture, _)| picture.view())
                .as_ref(),
            &picture.view(),
            frame.field(),
        )?;
        self.previous = Some((picture, pts));
        *self.found.lock().unwrap_or_else(PoisonError::into_inner) =
            (*self.detector.counts(), self.detector.verdict());
        if (self.on_progress)(pts).is_break() {
            *self.enough.lock().unwrap_or_else(PoisonError::into_inner) = true;
            return Err(PipelineError::cancelled());
        }
        Ok(())
    }
}

/// What to do about `kind` in a source of `rate` frames a second.
fn processing(
    kind: Option<ContentKind>,
    counts: &DetectorCounts,
    rate: Rational,
) -> FieldProcessing {
    // Pulldown makes 29.97 (or 30) frames a second. Flagged film that a container already times
    // at its own rate has nothing to undo.
    let pulled_down = (29.0..31.0).contains(&rate.as_f64());
    match kind {
        Some(ContentKind::Telecine(_) | ContentKind::SoftTelecine) if pulled_down => {
            FieldProcessing::InverseTelecine
        }
        Some(ContentKind::Interlaced(_) | ContentKind::Telecine(_)) => FieldProcessing::Deinterlace,
        // Too little moved to tell; what did move must not comb.
        None if counts.top_first + counts.bottom_first > 0 => FieldProcessing::Deinterlace,
        _ => FieldProcessing::Progressive,
    }
}

impl Title {
    /// Decodes the whole title to learn what a plan must do about its fields
    /// ([`LadderPlan::fields`](crate::models::LadderPlan::fields)). It takes a while: ask once
    /// for a title and keep the answer, so that all its jobs make the same segments.
    ///
    /// `on_progress` is told the time of each frame looked at, and can end the search early:
    /// the verdict is then that of the frames looked at so far. A part of a title can mislead
    /// (a logo, a scene without motion), so look at as much as time allows.
    ///
    /// # Errors
    ///
    /// * [`Error::NoVideo`](crate::Error::NoVideo) if the title has no video
    /// * [`Error::Input`](crate::Error::Input) or
    ///   [`Error::Container`](crate::Error::Container) if the input cannot be read any more
    /// * [`Error::Video`](crate::Error::Video) if decoding fails
    pub fn detect_fields(
        &self,
        codecs: &CodecRegistry,
        preference: &BackendPreference,
        on_progress: impl FnMut(Timestamp) -> ControlFlow<()> + Send + 'static,
    ) -> crate::Result<FieldProcessing> {
        let video = self.video().ok_or(crate::Error::NoVideo)?;
        let source = VideoPackets::new(
            demux(self.input())?,
            video.track,
            video.stream.clone(),
            Timestamp::zero(Rational::ONE),
            Arc::new(Finished::default()),
        );
        let found = Arc::default();
        let enough = Arc::default();
        let mut chain = Chain::new(source);
        chain.push(DecodeNode::new(
            Arc::new(codecs.clone()),
            preference.clone(),
        ));
        chain.queue(DECODED);
        let pipeline = chain.start(Look {
            detector: ContentDetector::new(DetectorOptions::default()),
            previous: None,
            // A film frame with a repeated field lasts one and a half.
            apart: 1.75 / video.frame_rate.as_f64(),
            pool: FramePool::new(DECODED),
            on_progress: Box::new(on_progress),
            found: Arc::clone(&found),
            enough: Arc::clone(&enough),
        })?;
        let pipeline = pipeline.blocking();
        pipeline.wait_exited();
        let ended_early = *enough.lock().unwrap_or_else(PoisonError::into_inner);
        match pipeline.finished() {
            Err(error) if !(ended_early && error.is_cancelled()) => return Err(error.into()),
            _ => {}
        }
        let (counts, kind) = *found.lock().unwrap_or_else(PoisonError::into_inner);
        log::debug!("the title's fields: {kind:?} ({counts:?})");
        Ok(processing(kind, &counts, video.frame_rate))
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_video_pipeline::models::FieldOrder;
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn film_is_only_restored_from_the_pulldown_rate() {
        let ntsc = Rational::new(30_000, 1_001).unwrap();
        let film = Rational::new(24_000, 1_001).unwrap();
        let none = DetectorCounts::default();
        let telecine = Some(ContentKind::Telecine(FieldOrder::TopFirst));
        let soft = Some(ContentKind::SoftTelecine);
        for (kind, rate, expected) in [
            (telecine, ntsc, FieldProcessing::InverseTelecine),
            (soft, ntsc, FieldProcessing::InverseTelecine),
            (soft, film, FieldProcessing::Progressive),
            (telecine, film, FieldProcessing::Deinterlace),
            (None, ntsc, FieldProcessing::Progressive),
        ] {
            assert_eq!(processing(kind, &none, rate), expected, "{kind:?} {rate}");
        }
        let combed = DetectorCounts {
            top_first: 1,
            ..none
        };
        assert_eq!(
            processing(None, &combed, ntsc),
            FieldProcessing::Deinterlace
        );
    }
}
