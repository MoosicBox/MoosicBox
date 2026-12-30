//! The pipeline's frames as the pictures of a field filter.

use moosicbox_video_filters::{
    FilterError, FrameMut, FrameRef, Picture, PictureMaker,
    nodes::{view, view_mut},
};
use moosicbox_video_pipeline::{
    FramePool, Result, VideoFrame,
    models::{FrameSpec, Rational, Timestamp},
};

/// A frame in main memory. Clones share the samples.
#[derive(Debug, Clone)]
pub struct CpuPicture(VideoFrame);

impl CpuPicture {
    /// Holds `frame`, downloading it if a device has it.
    pub fn new(frame: &VideoFrame, pool: &FramePool) -> Result<Self> {
        let frame = frame.to_cpu(pool)?;
        view(&frame)?;
        Ok(Self(frame))
    }

    pub fn into_frame(self) -> VideoFrame {
        self.0
    }
}

impl Picture for CpuPicture {
    fn view(&self) -> FrameRef<'_> {
        view(&self.0).expect("checked when the picture was made, and its shape never changes")
    }
}

/// Draws pictures in the frames of a pool.
pub struct PooledMaker<'a>(pub &'a FramePool);

impl PictureMaker<CpuPicture> for PooledMaker<'_> {
    fn make(
        &mut self,
        spec: &FrameSpec,
        draw: &mut dyn FnMut(&mut FrameMut<'_>) -> Result<(), FilterError>,
    ) -> Result<CpuPicture, FilterError> {
        let mut frame = self
            .0
            .frame(*spec, Timestamp::zero(Rational::ONE))
            .map_err(|error| FilterError::Unsupported(error.message))?;
        draw(&mut view_mut(&mut frame)?)?;
        Ok(CpuPicture(frame))
    }
}
