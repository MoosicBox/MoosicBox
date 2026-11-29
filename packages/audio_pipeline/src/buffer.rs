//! Decoded audio blocks and the pool that recycles their memory.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use moosicbox_audio_pipeline_models::{Epoch, MediaPos, StreamSpec, TrackTag};
use switchy_thread::sync::Mutex;

/// Recycles sample buffers so that steady-state processing allocates nothing.
///
/// Dropping an [`AudioBlock`] returns its memory here. The pool keeps at most
/// `max_retained` buffers; beyond that, returned buffers are freed. Taking a buffer reuses
/// any retained one that is large enough, else allocates.
///
/// The free list is behind a mutex: it is uncontended in practice (blocks are mostly
/// created and dropped on one segment's thread), it is a deterministic switch point under
/// the simulator, and the realtime audio thread never touches it (the device callback reads
/// interleaved samples from its ring, not blocks).
#[derive(Clone)]
pub struct BlockPool {
    inner: Arc<PoolInner>,
}

struct PoolInner {
    free: Mutex<Vec<Vec<f32>>>,
    max_retained: usize,
    allocations: AtomicU64,
    reuses: AtomicU64,
}

impl std::fmt::Debug for BlockPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockPool")
            .field("max_retained", &self.inner.max_retained)
            .field("allocations", &self.allocations())
            .field("reuses", &self.reuses())
            .finish_non_exhaustive()
    }
}

impl Default for BlockPool {
    fn default() -> Self {
        Self::new(64)
    }
}

impl BlockPool {
    /// A pool retaining at most `max_retained` free buffers.
    #[must_use]
    pub fn new(max_retained: usize) -> Self {
        Self {
            inner: Arc::new(PoolInner {
                free: Mutex::new(Vec::new()),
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

    /// A block of `frames` frames for `spec`, starting at `pts`.
    ///
    /// The samples are initialized but **unspecified** (a reused buffer keeps old
    /// samples): overwrite every sample, or use [`BlockPool::silent_block`].
    #[must_use]
    pub fn block(&self, spec: StreamSpec, frames: usize, pts: MediaPos) -> AudioBlock {
        let samples = usize::from(spec.channels.count()) * frames;
        let mut buf = self.take(samples);
        if buf.len() < samples {
            buf.resize(samples, 0.0);
        } else {
            buf.truncate(samples);
        }
        AudioBlock {
            spec,
            data: PooledPlanes {
                buf,
                pool: Some(self.clone()),
            },
            frames,
            pts,
            epoch: Epoch::INITIAL,
            track: TrackTag::default(),
        }
    }

    /// A block of `frames` frames of silence.
    #[must_use]
    pub fn silent_block(&self, spec: StreamSpec, frames: usize, pts: MediaPos) -> AudioBlock {
        let mut block = self.block(spec, frames, pts);
        block.data.buf.fill(0.0);
        block
    }

    fn take(&self, samples: usize) -> Vec<f32> {
        let reused = {
            let mut free = self
                .inner
                .free
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            free.iter()
                .position(|buf| buf.capacity() >= samples)
                .map(|index| free.swap_remove(index))
        };
        reused.map_or_else(
            || {
                self.inner.allocations.fetch_add(1, Ordering::Relaxed);
                Vec::with_capacity(samples)
            },
            |buf| {
                self.inner.reuses.fetch_add(1, Ordering::Relaxed);
                buf
            },
        )
    }

    fn give_back(&self, buf: Vec<f32>) {
        if buf.capacity() == 0 {
            return;
        }
        let mut free = self
            .inner
            .free
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if free.len() < self.inner.max_retained {
            free.push(buf);
        }
    }
}

/// Planar sample storage returned to its pool on drop.
struct PooledPlanes {
    buf: Vec<f32>,
    pool: Option<BlockPool>,
}

impl Drop for PooledPlanes {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            pool.give_back(std::mem::take(&mut self.buf));
        }
    }
}

/// A block of decoded audio: planar `f32` samples plus where they belong in the stream.
///
/// The planes are stored contiguously (plane `c` is samples `c * frames .. (c + 1) *
/// frames`). `pts` is the position of the first frame in the track's **source** timeline;
/// resamplers map it rather than recompute it, so positions stay exact at any rate.
pub struct AudioBlock {
    spec: StreamSpec,
    data: PooledPlanes,
    frames: usize,
    pts: MediaPos,
    epoch: Epoch,
    track: TrackTag,
}

impl std::fmt::Debug for AudioBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioBlock")
            .field("spec", &self.spec)
            .field("frames", &self.frames)
            .field("pts", &self.pts)
            .field("epoch", &self.epoch)
            .field("track", &self.track)
            .finish_non_exhaustive()
    }
}

impl AudioBlock {
    /// A block that owns `planes` (one `Vec` per channel, all the same length) without a
    /// pool. For tests and one-off sources; hot paths use [`BlockPool::block`].
    ///
    /// # Panics
    ///
    /// * If the number of planes does not match `spec.channels`
    /// * If the planes differ in length
    #[must_use]
    pub fn from_planes(spec: StreamSpec, planes: &[Vec<f32>], pts: MediaPos) -> Self {
        assert_eq!(
            planes.len(),
            usize::from(spec.channels.count()),
            "one plane per channel"
        );
        let frames = planes.first().map_or(0, Vec::len);
        assert!(
            planes.iter().all(|plane| plane.len() == frames),
            "planes must have equal lengths"
        );
        Self {
            spec,
            data: PooledPlanes {
                buf: planes.concat(),
                pool: None,
            },
            frames,
            pts,
            epoch: Epoch::INITIAL,
            track: TrackTag::default(),
        }
    }

    /// The block's stream format.
    #[must_use]
    pub const fn spec(&self) -> &StreamSpec {
        &self.spec
    }

    /// Frames per channel.
    #[must_use]
    pub const fn frames(&self) -> usize {
        self.frames
    }

    /// Number of channels.
    #[must_use]
    pub fn channels(&self) -> usize {
        usize::from(self.spec.channels.count())
    }

    /// Whether the block holds no frames.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.frames == 0
    }

    /// Position of the first frame in the track's source timeline.
    #[must_use]
    pub const fn pts(&self) -> MediaPos {
        self.pts
    }

    /// The epoch the block belongs to.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// The track the block belongs to.
    #[must_use]
    pub const fn track(&self) -> TrackTag {
        self.track
    }

    /// Sets the position of the first frame.
    pub const fn set_pts(&mut self, pts: MediaPos) {
        self.pts = pts;
    }

    /// Sets the epoch.
    pub const fn set_epoch(&mut self, epoch: Epoch) {
        self.epoch = epoch;
    }

    /// Sets the track.
    pub const fn set_track(&mut self, track: TrackTag) {
        self.track = track;
    }

    /// The samples of channel `channel`.
    ///
    /// # Panics
    ///
    /// * If `channel` is out of range
    #[must_use]
    pub fn plane(&self, channel: usize) -> &[f32] {
        assert!(channel < self.channels(), "channel {channel} out of range");
        &self.data.buf[channel * self.frames..(channel + 1) * self.frames]
    }

    /// The samples of channel `channel`, mutably.
    ///
    /// # Panics
    ///
    /// * If `channel` is out of range
    #[must_use]
    pub fn plane_mut(&mut self, channel: usize) -> &mut [f32] {
        assert!(channel < self.channels(), "channel {channel} out of range");
        let frames = self.frames;
        &mut self.data.buf[channel * frames..(channel + 1) * frames]
    }

    /// Every channel's samples, in channel order. An empty block yields no planes.
    pub fn planes(&self) -> impl ExactSizeIterator<Item = &[f32]> {
        self.data.buf.chunks_exact(self.frames.max(1))
    }

    /// Every channel's samples, mutably and at once (disjoint borrows). An empty block
    /// yields no planes.
    pub fn planes_mut(&mut self) -> impl ExactSizeIterator<Item = &mut [f32]> {
        self.data.buf.chunks_exact_mut(self.frames.max(1))
    }

    /// All samples, planar (channel 0's frames, then channel 1's, ...).
    #[must_use]
    pub fn samples(&self) -> &[f32] {
        &self.data.buf
    }

    /// All samples, planar, mutably.
    #[must_use]
    pub fn samples_mut(&mut self) -> &mut [f32] {
        &mut self.data.buf
    }

    /// Drops the first `frames` frames (for example the part of a decoded packet before a
    /// seek target), advancing `pts` to match.
    pub fn trim_start(&mut self, frames: usize) {
        let frames = frames.min(self.frames);
        if frames == 0 {
            return;
        }
        let keep = self.frames - frames;
        for channel in 0..self.channels() {
            let from = channel * self.frames + frames;
            self.data.buf.copy_within(from..from + keep, channel * keep);
        }
        self.data.buf.truncate(keep * self.channels());
        self.frames = keep;
        self.pts = self.pts.advance(frames as u64);
    }

    /// Keeps only the first `frames` frames (for example dropping encoder padding at the
    /// end of a track).
    pub fn truncate(&mut self, frames: usize) {
        if frames >= self.frames {
            return;
        }
        for channel in 1..self.channels() {
            let from = channel * self.frames;
            self.data
                .buf
                .copy_within(from..from + frames, channel * frames);
        }
        self.data.buf.truncate(frames * self.channels());
        self.frames = frames;
    }

    /// Writes the samples interleaved (frame 0 of every channel, then frame 1, ...) into
    /// `out`, converting and clipping to `S`.
    ///
    /// # Panics
    ///
    /// * If `out` is shorter than `frames * channels`
    pub fn write_interleaved<S: OutputSample>(&self, out: &mut [S]) {
        let channels = self.channels();
        assert!(
            out.len() >= self.frames * channels,
            "output holds {} samples, need {}",
            out.len(),
            self.frames * channels
        );
        for (channel, plane) in self.planes().enumerate() {
            for (frame, sample) in plane.iter().enumerate() {
                out[frame * channels + channel] = S::from_f32(*sample);
            }
        }
    }

    /// Freezes the block for sharing (async taps, tees). Its memory still returns to the
    /// pool when the last clone drops.
    #[must_use]
    pub fn into_shared(self) -> SharedBlock {
        SharedBlock(Arc::new(self))
    }
}

/// An immutable, cheaply clonable [`AudioBlock`].
#[derive(Debug, Clone)]
pub struct SharedBlock(Arc<AudioBlock>);

impl std::ops::Deref for SharedBlock {
    type Target = AudioBlock;

    fn deref(&self) -> &AudioBlock {
        &self.0
    }
}

/// A sample type blocks can be written out as.
pub trait OutputSample: Copy {
    /// Converts a nominal `[-1.0, 1.0]` sample, clipping out-of-range values.
    fn from_f32(sample: f32) -> Self;
}

impl OutputSample for f32 {
    fn from_f32(sample: f32) -> Self {
        sample
    }
}

impl OutputSample for i16 {
    #[allow(clippy::cast_possible_truncation)] // clamped first
    fn from_f32(sample: f32) -> Self {
        (sample.clamp(-1.0, 1.0) * 32_767.0).round() as Self
    }
}

impl OutputSample for i32 {
    #[allow(clippy::cast_possible_truncation)] // clamped first
    fn from_f32(sample: f32) -> Self {
        (f64::from(sample.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as Self
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use moosicbox_audio_pipeline_models::{ChannelLayout, SampleFormat};
    use pretty_assertions::assert_eq;

    use super::*;

    fn stereo() -> StreamSpec {
        StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::S16)
    }

    fn pos(frames: u64) -> MediaPos {
        MediaPos::new(frames, NonZeroU32::new(44_100).unwrap())
    }

    fn block(left: &[f32], right: &[f32]) -> AudioBlock {
        AudioBlock::from_planes(stereo(), &[left.to_vec(), right.to_vec()], pos(10))
    }

    #[test]
    fn planes_are_contiguous_per_channel() {
        let block = block(&[1.0, 2.0, 3.0], &[-1.0, -2.0, -3.0]);
        assert_eq!(block.frames(), 3);
        assert_eq!(block.plane(0), &[1.0, 2.0, 3.0]);
        assert_eq!(block.plane(1), &[-1.0, -2.0, -3.0]);
        assert_eq!(block.planes().count(), 2);
    }

    #[test]
    fn trim_start_moves_samples_and_pts() {
        let mut block = block(&[1.0, 2.0, 3.0, 4.0], &[5.0, 6.0, 7.0, 8.0]);
        block.trim_start(1);
        assert_eq!(block.plane(0), &[2.0, 3.0, 4.0]);
        assert_eq!(block.plane(1), &[6.0, 7.0, 8.0]);
        assert_eq!(block.pts(), pos(11));
        block.trim_start(10);
        assert!(block.is_empty());
        assert_eq!(block.pts(), pos(14));
    }

    #[test]
    fn truncate_keeps_leading_frames() {
        let mut block = block(&[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]);
        block.truncate(2);
        assert_eq!(block.plane(0), &[1.0, 2.0]);
        assert_eq!(block.plane(1), &[4.0, 5.0]);
        assert_eq!(block.pts(), pos(10));
    }

    #[test]
    fn interleaves_and_clips() {
        let block = block(&[0.5, 2.0], &[-0.5, -2.0]);
        let mut out = [0i16; 4];
        block.write_interleaved(&mut out);
        assert_eq!(out, [16_384, -16_384, 32_767, -32_767]);
        let mut out = [0.0f32; 4];
        block.write_interleaved(&mut out);
        assert_eq!(
            out.map(f32::to_bits),
            [0.5f32, -0.5, 2.0, -2.0].map(f32::to_bits)
        );
    }

    #[test]
    fn pool_reuses_memory_after_warm_up() {
        let pool = BlockPool::new(4);
        for _ in 0..100 {
            let mut block = pool.block(stereo(), 1024, pos(0));
            block.plane_mut(0)[0] = 1.0;
            drop(block);
        }
        assert_eq!(pool.allocations(), 1);
        assert_eq!(pool.reuses(), 99);
    }

    #[test]
    fn pool_bounds_retained_buffers() {
        let pool = BlockPool::new(2);
        let blocks: Vec<_> = (0..5).map(|_| pool.block(stereo(), 16, pos(0))).collect();
        drop(blocks);
        let again: Vec<_> = (0..5).map(|_| pool.block(stereo(), 16, pos(0))).collect();
        assert_eq!(pool.allocations(), 8, "5 first, then 2 reused and 3 new");
        drop(again);
    }

    #[test]
    fn silent_blocks_are_zeroed_even_when_reused() {
        let pool = BlockPool::new(1);
        let mut block = pool.block(stereo(), 8, pos(0));
        block.samples_mut().fill(0.7);
        drop(block);
        let block = pool.silent_block(stereo(), 8, pos(0));
        assert!(block.samples().iter().all(|s| *s == 0.0));
    }

    #[test]
    fn shared_blocks_return_memory_when_the_last_clone_drops() {
        let pool = BlockPool::new(4);
        let shared = pool.block(stereo(), 32, pos(0)).into_shared();
        let other = shared.clone();
        drop(shared);
        drop(other);
        let _block = pool.block(stereo(), 32, pos(0));
        assert_eq!(pool.reuses(), 1);
    }
}
