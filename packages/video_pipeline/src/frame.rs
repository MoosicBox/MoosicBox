//! Decoded frames, the pool that recycles their memory, and device frames (V3).

use std::{
    any::Any,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use moosicbox_audio_pipeline_models::Epoch;
use moosicbox_video_pipeline_models::{
    ColorInfo, ColorRange, FieldInfo, FrameSpec, PixelFormat, Rational, Timestamp,
};
use switchy_thread::sync::Mutex;

use crate::error::{ErrorKind, PipelineError, Result};

/// Every plane starts at an address that is a multiple of this many bytes, and every
/// stride is a multiple of it (one cache line, one AVX-512 register).
pub const PLANE_ALIGNMENT: usize = 64;

/// The widest and tallest frame a pool allocates. Sizes come from untrusted stream headers,
/// so allocations need a bound; no codec here goes beyond this.
pub const MAX_DIMENSION: u32 = 16_384;

/// The most planes any pixel format has.
const MAX_PLANES: usize = 3;

/// Recycles frame buffers so that steady-state processing allocates nothing.
///
/// When the last clone of a frame drops, its memory returns here. The pool keeps at most
/// `max_retained` buffers. Taking a buffer reuses the smallest retained one that is large
/// enough, else allocates. Clones share the pool.
#[derive(Clone)]
pub struct FramePool {
    inner: Arc<PoolInner>,
}

struct PoolInner {
    free: Mutex<Vec<Vec<u8>>>,
    max_retained: usize,
    allocations: AtomicU64,
    reuses: AtomicU64,
}

impl std::fmt::Debug for FramePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FramePool")
            .field("max_retained", &self.inner.max_retained)
            .field("allocations", &self.allocations())
            .field("reuses", &self.reuses())
            .finish_non_exhaustive()
    }
}

impl Default for FramePool {
    fn default() -> Self {
        Self::new(32)
    }
}

impl FramePool {
    /// A pool retaining at most `max_retained` free buffers.
    #[must_use]
    pub fn new(max_retained: usize) -> Self {
        Self {
            inner: Arc::new(PoolInner {
                free: Mutex::new(vec![]),
                max_retained,
                allocations: AtomicU64::new(0),
                reuses: AtomicU64::new(0),
            }),
        }
    }

    /// Buffers allocated because no retained buffer was large enough.
    #[must_use]
    pub fn allocations(&self) -> u64 {
        self.inner.allocations.load(Ordering::Relaxed)
    }

    /// Buffers handed out from the free list.
    #[must_use]
    pub fn reuses(&self) -> u64 {
        self.inner.reuses.load(Ordering::Relaxed)
    }

    /// A progressive CPU frame of `spec` shown at `pts`.
    ///
    /// The samples are initialized but **unspecified** (a reused buffer keeps old samples):
    /// overwrite every row, or use [`FramePool::black_frame`].
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Unsupported`] if a dimension exceeds [`MAX_DIMENSION`]
    pub fn frame(&self, spec: FrameSpec, pts: Timestamp) -> Result<VideoFrame> {
        Ok(VideoFrame {
            storage: FrameStorage::Cpu(self.planes(&spec)?),
            spec,
            pts,
            duration: None,
            field: FieldInfo::PROGRESSIVE,
            epoch: Epoch::INITIAL,
        })
    }

    /// A progressive black frame of `spec` shown at `pts`.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Unsupported`] if a dimension exceeds [`MAX_DIMENSION`]
    pub fn black_frame(&self, spec: FrameSpec, pts: Timestamp) -> Result<VideoFrame> {
        let mut frame = self.frame(spec, pts)?;
        let shift = spec.format.bit_depth() - 8;
        // P010 keeps its ten bits at the top of each sixteen.
        let align = if spec.format == PixelFormat::P010 {
            6
        } else {
            0
        };
        let luma: u16 = match spec.color.range {
            ColorRange::Limited => 16 << shift << align,
            ColorRange::Full => 0,
        };
        let chroma: u16 = 128 << shift << align;
        for (index, plane) in frame.planes_mut().into_iter().flatten().enumerate() {
            let [low, high] = if index == 0 { luma } else { chroma }.to_le_bytes();
            if spec.format.bytes_per_sample() == 1 {
                plane.data.fill(low);
            } else {
                for sample in plane.data.as_chunks_mut::<2>().0 {
                    *sample = [low, high];
                }
            }
        }
        Ok(frame)
    }

    /// Planes for a frame of `spec`, with unspecified samples (see [`FramePool::frame`]).
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Unsupported`] if a dimension exceeds [`MAX_DIMENSION`]
    pub fn planes(&self, spec: &FrameSpec) -> Result<PooledPlanes> {
        let (width, height) = (spec.width.get(), spec.height.get());
        if width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("{width}x{height} frames exceed {MAX_DIMENSION}x{MAX_DIMENSION}"),
            ));
        }
        let mut layouts = [PlaneLayout::default(); MAX_PLANES];
        let mut size = 0;
        for (index, layout) in layouts.iter_mut().enumerate() {
            let Some((row_bytes, rows)) = spec.plane_size(index) else {
                break;
            };
            // Both are at most 2 * MAX_DIMENSION.
            let (row_bytes, rows) = (row_bytes as usize, rows as usize);
            let stride = row_bytes.next_multiple_of(PLANE_ALIGNMENT);
            *layout = PlaneLayout {
                offset: size,
                stride,
                row_bytes,
                rows,
            };
            size += stride * rows;
        }
        // Room to start at an aligned address wherever the allocation lands.
        let buf = self.take(size + PLANE_ALIGNMENT - 1);
        let start = aligned_start(&buf);
        Ok(PooledPlanes(Arc::new(PlaneBuffer {
            buf,
            start,
            size,
            count: spec.format.plane_count(),
            layouts,
            pool: self.clone(),
        })))
    }

    fn take(&self, len: usize) -> Vec<u8> {
        let reused = {
            let mut free = self
                .inner
                .free
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            free.iter()
                .enumerate()
                .filter(|(_, buf)| buf.len() >= len)
                .min_by_key(|(_, buf)| buf.len())
                .map(|(index, _)| index)
                .map(|index| free.swap_remove(index))
        };
        reused.map_or_else(
            || {
                self.inner.allocations.fetch_add(1, Ordering::Relaxed);
                vec![0; len]
            },
            |buf| {
                self.inner.reuses.fetch_add(1, Ordering::Relaxed);
                buf
            },
        )
    }

    fn give_back(&self, buf: Vec<u8>) {
        let mut free = self
            .inner
            .free
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if free.len() < self.inner.max_retained {
            free.push(buf);
            return;
        }
        // Full: a larger buffer is worth more than the smallest kept (which may be from
        // before the stream grew, and would never be used again).
        if let Some(smallest) = free.iter_mut().min_by_key(|kept| kept.len())
            && smallest.len() < buf.len()
        {
            let evicted = std::mem::replace(smallest, buf);
            drop(free);
            drop(evicted);
        }
    }
}

/// The first aligned position in `buf`, which has room to spare for it.
fn aligned_start(buf: &[u8]) -> usize {
    match buf.as_ptr().align_offset(PLANE_ALIGNMENT) {
        offset if offset < PLANE_ALIGNMENT => offset,
        // Allowed by the API, though it does not happen for bytes at run time.
        _ => 0,
    }
}

/// Where a plane lies in its buffer.
#[derive(Debug, Clone, Copy, Default)]
struct PlaneLayout {
    offset: usize,
    stride: usize,
    row_bytes: usize,
    rows: usize,
}

/// The memory of one frame, returned to its pool on drop.
struct PlaneBuffer {
    buf: Vec<u8>,
    /// Where the first plane starts, aligned.
    start: usize,
    /// Bytes from there to the end of the last plane.
    size: usize,
    count: usize,
    layouts: [PlaneLayout; MAX_PLANES],
    pool: FramePool,
}

impl PlaneBuffer {
    fn bytes(&self) -> &[u8] {
        &self.buf[self.start..self.start + self.size]
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.buf[self.start..self.start + self.size]
    }
}

impl Drop for PlaneBuffer {
    fn drop(&mut self) {
        self.pool.give_back(std::mem::take(&mut self.buf));
    }
}

/// The planes of a CPU frame, in pooled memory with aligned strides.
///
/// Clones share the memory; writing to a shared one copies it first, so a frame handed to
/// several branches costs nothing until one of them changes it.
#[derive(Clone)]
pub struct PooledPlanes(Arc<PlaneBuffer>);

impl std::fmt::Debug for PooledPlanes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PooledPlanes")
            .field("layouts", &&self.0.layouts[..self.0.count])
            .finish_non_exhaustive()
    }
}

impl PooledPlanes {
    /// How many planes there are.
    #[must_use]
    pub fn count(&self) -> usize {
        self.0.count
    }

    /// Whether other clones share the memory (writing would copy it).
    #[must_use]
    pub fn is_shared(&self) -> bool {
        Arc::strong_count(&self.0) > 1
    }

    /// Plane `index`, or `None` when there is no such plane.
    #[must_use]
    pub fn plane(&self, index: usize) -> Option<Plane<'_>> {
        let layout = self.0.layouts[..self.0.count].get(index)?;
        let end = layout.offset + layout.stride * layout.rows;
        Some(Plane {
            data: &self.0.bytes()[layout.offset..end],
            stride: layout.stride,
            row_bytes: layout.row_bytes,
            rows: layout.rows,
        })
    }

    /// Every plane, for writing (`None` past the last one), copying the memory first if it
    /// is shared.
    #[must_use]
    pub fn planes_mut(&mut self) -> [Option<PlaneMut<'_>>; MAX_PLANES] {
        let buffer = self.unique();
        let (layouts, count) = (buffer.layouts, buffer.count);
        // Planes lie one after another, so each is split off the front of the rest.
        let mut rest = buffer.bytes_mut();
        let mut planes = [None, None, None];
        for (slot, layout) in planes.iter_mut().zip(&layouts[..count]) {
            let (data, tail) = std::mem::take(&mut rest).split_at_mut(layout.stride * layout.rows);
            rest = tail;
            *slot = Some(PlaneMut {
                data,
                stride: layout.stride,
                row_bytes: layout.row_bytes,
                rows: layout.rows,
            });
        }
        planes
    }

    /// The buffer with no other owner.
    fn unique(&mut self) -> &mut PlaneBuffer {
        if Arc::get_mut(&mut self.0).is_none() {
            let shared = &self.0;
            let mut buf = shared.pool.take(shared.size + PLANE_ALIGNMENT - 1);
            let start = aligned_start(&buf);
            buf[start..start + shared.size].copy_from_slice(shared.bytes());
            self.0 = Arc::new(PlaneBuffer {
                buf,
                start,
                size: shared.size,
                count: shared.count,
                layouts: shared.layouts,
                pool: shared.pool.clone(),
            });
        }
        Arc::get_mut(&mut self.0).expect("no clone was made since, and there are no weak ones")
    }
}

/// One plane of a frame.
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a> {
    /// Every row, each padded to `stride` bytes.
    pub data: &'a [u8],
    /// Bytes from one row to the next.
    pub stride: usize,
    /// Bytes of samples in a row.
    pub row_bytes: usize,
    /// How many rows there are.
    pub rows: usize,
}

impl<'a> Plane<'a> {
    /// Row `index` without its padding, or `None` past the last one.
    #[must_use]
    pub fn row(&self, index: usize) -> Option<&'a [u8]> {
        (index < self.rows).then(|| &self.data[index * self.stride..][..self.row_bytes])
    }

    /// Every row without its padding, top to bottom.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &'a [u8]> + use<'a> {
        let row_bytes = self.row_bytes;
        self.data
            .chunks_exact(self.stride)
            .map(move |row| &row[..row_bytes])
    }
}

/// One plane of a frame, for writing.
#[derive(Debug)]
pub struct PlaneMut<'a> {
    /// Every row, each padded to `stride` bytes.
    pub data: &'a mut [u8],
    /// Bytes from one row to the next.
    pub stride: usize,
    /// Bytes of samples in a row.
    pub row_bytes: usize,
    /// How many rows there are.
    pub rows: usize,
}

impl PlaneMut<'_> {
    /// Every row without its padding, top to bottom.
    pub fn rows_mut(&mut self) -> impl ExactSizeIterator<Item = &mut [u8]> {
        let row_bytes = self.row_bytes;
        self.data
            .chunks_exact_mut(self.stride)
            .map(move |row| &mut row[..row_bytes])
    }

    /// Fills the plane from `src`, whose rows are `src_stride` bytes apart.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Internal`] if `src_stride` is shorter than a row, or `src` holds too
    ///   few rows
    pub fn copy_from(&mut self, src: &[u8], src_stride: usize) -> Result<()> {
        let needed = src_stride * (self.rows - 1) + self.row_bytes;
        if src_stride < self.row_bytes || src.len() < needed {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                format!(
                    "a plane of {} rows of {} bytes cannot be filled from {} bytes with stride {src_stride}",
                    self.rows,
                    self.row_bytes,
                    src.len()
                ),
            ));
        }
        let row_bytes = self.row_bytes;
        for (row, from) in self.rows_mut().zip(src.chunks(src_stride)) {
            row.copy_from_slice(&from[..row_bytes]);
        }
        Ok(())
    }
}

/// A frame in a hardware backend's memory: an opaque handle only that backend looks into.
///
/// A backend that can take its own frames without a copy finds them with
/// [`DeviceFrame::as_any`]; everything else calls [`VideoFrame::to_cpu`].
pub trait DeviceFrame: std::fmt::Debug + Send + Sync + 'static {
    /// The backend that owns the memory (as its factory names itself).
    fn backend(&self) -> &str;

    /// Copies the samples to `planes`, which were allocated for a frame of `spec`.
    ///
    /// # Errors
    ///
    /// * If the device cannot be read, or cannot produce `spec`'s pixel format
    fn download(&self, spec: &FrameSpec, planes: &mut PooledPlanes) -> Result<()>;

    /// The handle's concrete type, for the backend that owns it.
    fn as_any(&self) -> &dyn Any;
}

/// Where a frame's samples are.
#[derive(Debug, Clone)]
pub enum FrameStorage {
    /// In main memory: the form every filter works on.
    Cpu(PooledPlanes),
    /// In a hardware backend's memory.
    Device(Arc<dyn DeviceFrame>),
}

/// A decoded frame. Cloning shares the samples.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    spec: FrameSpec,
    storage: FrameStorage,
    pts: Timestamp,
    duration: Option<Timestamp>,
    field: FieldInfo,
    epoch: Epoch,
}

impl VideoFrame {
    /// A progressive frame of `spec` in a backend's memory, shown at `pts`.
    #[must_use]
    pub const fn from_device(
        spec: FrameSpec,
        device: Arc<dyn DeviceFrame>,
        pts: Timestamp,
    ) -> Self {
        Self {
            spec,
            storage: FrameStorage::Device(device),
            pts,
            duration: None,
            field: FieldInfo::PROGRESSIVE,
            epoch: Epoch::INITIAL,
        }
    }

    /// The frame's shape.
    #[must_use]
    pub const fn spec(&self) -> &FrameSpec {
        &self.spec
    }

    /// Where the samples are.
    #[must_use]
    pub const fn storage(&self) -> &FrameStorage {
        &self.storage
    }

    /// When the frame is shown.
    #[must_use]
    pub const fn pts(&self) -> Timestamp {
        self.pts
    }

    /// How long the frame is shown, when known.
    #[must_use]
    pub const fn duration(&self) -> Option<Timestamp> {
        self.duration
    }

    /// The frame's field structure.
    #[must_use]
    pub const fn field(&self) -> FieldInfo {
        self.field
    }

    /// The epoch the frame belongs to.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// Sets when the frame is shown.
    pub const fn set_pts(&mut self, pts: Timestamp) {
        self.pts = pts;
    }

    /// Sets how long the frame is shown.
    pub const fn set_duration(&mut self, duration: Option<Timestamp>) {
        self.duration = duration;
    }

    /// Sets the field structure.
    pub const fn set_field(&mut self, field: FieldInfo) {
        self.field = field;
    }

    /// Sets the epoch (the pipeline does, when the frame is emitted).
    pub const fn set_epoch(&mut self, epoch: Epoch) {
        self.epoch = epoch;
    }

    /// Relabels the shape of a pixel; the samples stay as they are.
    pub const fn set_sample_aspect(&mut self, sample_aspect: Rational) {
        self.spec.sample_aspect = sample_aspect;
    }

    /// Relabels how code values map to colours; the samples stay as they are.
    pub const fn set_color(&mut self, color: ColorInfo) {
        self.spec.color = color;
    }

    /// Takes `other`'s times, field structure, and epoch: a filter's output is shown when
    /// its input was.
    pub const fn copy_timing_from(&mut self, other: &Self) {
        self.pts = other.pts;
        self.duration = other.duration;
        self.field = other.field;
        self.epoch = other.epoch;
    }

    /// Plane `index`, or `None` when there is no such plane or the frame is in device
    /// memory.
    #[must_use]
    pub fn plane(&self, index: usize) -> Option<Plane<'_>> {
        match &self.storage {
            FrameStorage::Cpu(planes) => planes.plane(index),
            FrameStorage::Device(_) => None,
        }
    }

    /// Every plane, for writing, copying the samples first if other clones share them.
    /// `None` past the last plane, and for every plane of a frame in device memory.
    #[must_use]
    pub fn planes_mut(&mut self) -> [Option<PlaneMut<'_>>; MAX_PLANES] {
        match &mut self.storage {
            FrameStorage::Cpu(planes) => planes.planes_mut(),
            FrameStorage::Device(_) => [None, None, None],
        }
    }

    /// The frame in main memory: a clone sharing the samples if it is there already, else
    /// a copy downloaded into a buffer from `pool`.
    ///
    /// # Errors
    ///
    /// * If the frame is larger than a pool allocates, or the download fails
    pub fn to_cpu(&self, pool: &FramePool) -> Result<Self> {
        let mut frame = self.clone();
        if let FrameStorage::Device(device) = &self.storage {
            let mut planes = pool.planes(&self.spec)?;
            device.download(&self.spec, &mut planes)?;
            frame.storage = FrameStorage::Cpu(planes);
        }
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn spec(format: PixelFormat, width: u32, height: u32) -> FrameSpec {
        FrameSpec::new(format, width, height).unwrap()
    }

    const fn ms(ticks: i64) -> Timestamp {
        Timestamp::new(ticks, Rational::MILLISECONDS)
    }

    #[test]
    fn planes_are_aligned_and_sized_for_every_format() {
        let pool = FramePool::default();
        for format in PixelFormat::ALL {
            for (width, height) in [(1, 1), (5, 3), (64, 64), (853, 479)] {
                let spec = spec(format, width, height);
                let frame = pool.frame(spec, ms(0)).unwrap();
                for index in 0..format.plane_count() {
                    let plane = frame.plane(index).unwrap();
                    let (row_bytes, rows) = spec.plane_size(index).unwrap();
                    assert_eq!(
                        (plane.row_bytes, plane.rows),
                        (row_bytes as usize, rows as usize)
                    );
                    assert_eq!(plane.data.as_ptr().align_offset(PLANE_ALIGNMENT), 0);
                    assert_eq!(plane.stride % PLANE_ALIGNMENT, 0);
                    assert!(plane.stride >= plane.row_bytes);
                    assert_eq!(plane.rows().len(), plane.rows);
                    assert_eq!(plane.row(plane.rows - 1).unwrap().len(), plane.row_bytes);
                    assert!(plane.row(plane.rows).is_none());
                }
                assert!(frame.plane(format.plane_count()).is_none());
            }
        }
    }

    #[test]
    fn dropped_frames_are_reused() {
        let pool = FramePool::new(2);
        let spec = spec(PixelFormat::Yuv420p, 64, 48);
        for index in 0..10 {
            drop(pool.frame(spec, ms(index)).unwrap());
        }
        assert_eq!((pool.allocations(), pool.reuses()), (1, 9));

        // A clone keeps the memory out of the pool until the last one drops.
        let frame = pool.frame(spec, ms(0)).unwrap();
        let clone = frame.clone();
        drop(frame);
        let other = pool.frame(spec, ms(1)).unwrap();
        assert_eq!(pool.allocations(), 2);
        drop((clone, other));
        assert_eq!(pool.inner.free.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_full_pool_makes_way_for_larger_buffers() {
        let pool = FramePool::new(1);
        let small = spec(PixelFormat::Yuv420p, 16, 16);
        let large = spec(PixelFormat::Yuv420p, 640, 480);
        drop(pool.frame(small, ms(0)).unwrap());
        drop(pool.frame(large, ms(0)).unwrap());
        drop(pool.frame(large, ms(0)).unwrap());
        assert_eq!((pool.allocations(), pool.reuses()), (2, 1));
    }

    #[test]
    fn writing_to_a_shared_frame_leaves_its_clones_alone() {
        let pool = FramePool::default();
        let mut frame = pool
            .black_frame(spec(PixelFormat::Yuv420p, 8, 8), ms(0))
            .unwrap();
        let before = frame.plane(0).unwrap().data.as_ptr();
        frame.planes_mut()[0].as_mut().unwrap().data.fill(1);
        assert_eq!(
            frame.plane(0).unwrap().data.as_ptr(),
            before,
            "an unshared frame is written in place"
        );
        let clone = frame.clone();
        frame.planes_mut()[0].as_mut().unwrap().data.fill(2);
        assert!(clone.plane(0).unwrap().data.iter().all(|b| *b == 1));
        assert!(frame.plane(0).unwrap().data.iter().all(|b| *b == 2));
        assert!(frame.plane(2).unwrap().data.iter().all(|b| *b == 128));
        assert_eq!(
            frame
                .plane(0)
                .unwrap()
                .data
                .as_ptr()
                .align_offset(PLANE_ALIGNMENT),
            0
        );
    }

    #[test]
    fn black_follows_depth_layout_and_range() {
        let pool = FramePool::default();
        let sample = |spec, plane: usize| {
            let frame = pool.black_frame(spec, ms(0)).unwrap();
            let row = frame.plane(plane).unwrap().row(0).unwrap();
            if spec.format.bytes_per_sample() == 1 {
                u16::from(row[0])
            } else {
                u16::from_le_bytes([row[0], row[1]])
            }
        };
        let ten = spec(PixelFormat::Yuv420p10, 4, 4);
        assert_eq!((sample(ten, 0), sample(ten, 1)), (64, 512));
        let p010 = spec(PixelFormat::P010, 4, 4);
        assert_eq!((sample(p010, 0), sample(p010, 1)), (64 << 6, 512 << 6));
        let full = spec(PixelFormat::Nv12, 4, 4).with_color(ColorInfo {
            range: ColorRange::Full,
            ..ColorInfo::BT709
        });
        assert_eq!((sample(full, 0), sample(full, 1)), (0, 128));
    }

    #[test]
    fn oversized_frames_are_refused_not_allocated() {
        let pool = FramePool::default();
        for (width, height) in [(MAX_DIMENSION + 1, 2), (2, u32::MAX)] {
            let error = pool
                .frame(spec(PixelFormat::Yuv444p10, width, height), ms(0))
                .unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unsupported);
        }
        assert_eq!(pool.allocations(), 0);
    }

    #[test]
    fn planes_fill_from_other_strides() {
        let pool = FramePool::default();
        let mut frame = pool.frame(spec(PixelFormat::Yuv444p, 3, 2), ms(0)).unwrap();
        let mut planes = frame.planes_mut();
        let luma = planes[0].as_mut().unwrap();
        // The last row may lack its padding.
        luma.copy_from(&[1, 2, 3, 0, 4, 5, 6], 4).unwrap();
        assert!(luma.copy_from(&[1, 2, 3, 0, 4, 5], 4).is_err());
        assert!(luma.copy_from(&[0; 100], 2).is_err());
        let rows: Vec<_> = frame.plane(0).unwrap().rows().collect();
        assert_eq!(rows, [[1, 2, 3], [4, 5, 6]]);
    }

    /// A device frame whose every sample is `0`.
    #[derive(Debug)]
    struct FakeDevice(u8);

    impl DeviceFrame for FakeDevice {
        fn backend(&self) -> &'static str {
            "fake"
        }

        fn download(&self, spec: &FrameSpec, planes: &mut PooledPlanes) -> Result<()> {
            if spec.format != PixelFormat::Nv12 {
                return Err(PipelineError::new(ErrorKind::Device, "only NV12"));
            }
            for plane in planes.planes_mut().into_iter().flatten() {
                plane.data.fill(self.0);
            }
            Ok(())
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn device_frames_download_and_keep_their_timing() {
        let pool = FramePool::default();
        let device: Arc<dyn DeviceFrame> = Arc::new(FakeDevice(7));
        let mut frame =
            VideoFrame::from_device(spec(PixelFormat::Nv12, 4, 4), Arc::clone(&device), ms(40));
        frame.set_duration(Some(ms(20)));
        assert!(frame.plane(0).is_none());
        assert!(frame.planes_mut().iter().all(Option::is_none));
        let FrameStorage::Device(handle) = frame.storage() else {
            panic!("a device frame");
        };
        assert_eq!(handle.backend(), "fake");
        assert!(handle.as_any().downcast_ref::<FakeDevice>().is_some());

        let cpu = frame.to_cpu(&pool).unwrap();
        assert_eq!(cpu.plane(1).unwrap().row(1).unwrap(), [7; 4]);
        assert_eq!((cpu.pts(), cpu.duration()), (ms(40), Some(ms(20))));
        // Already there: shared, not copied.
        let again = cpu.to_cpu(&pool).unwrap();
        assert_eq!(
            again.plane(0).unwrap().data.as_ptr(),
            cpu.plane(0).unwrap().data.as_ptr()
        );

        let odd = VideoFrame::from_device(spec(PixelFormat::P010, 4, 4), device, ms(0));
        assert_eq!(odd.to_cpu(&pool).unwrap_err().kind, ErrorKind::Device);
    }
}
