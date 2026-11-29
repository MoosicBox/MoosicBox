#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
// The simulator's scheduler bookkeeping allocates; the guarantee is for production builds.
#![cfg(not(feature = "simulator"))]
//! Steady-state processing allocates nothing (spec/audio-pipeline Phase 2, architecture
//! §3.2). Its own test binary: the counting allocator is global.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicU64, Ordering},
};

use moosicbox_audio_pipeline::{
    Chain, Pull,
    models::{ChannelLayout, PortKind, SampleFormat, StreamSpec},
    nodes::{ByteCounter, Gain, Hasher, NullSink, Signal, ToneSource},
};

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn steady_state_blocks_allocate_nothing() {
    let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32);
    let source = ToneSource::new(
        spec,
        Signal::Sine {
            frequency: 440.0,
            amplitude: 0.5,
        },
        48_000 * 60,
    )
    .unwrap();
    let mut chain = Chain::new(source);
    let gain = Gain::new();
    let volume = gain.volume();
    chain.push(gain);
    let (hasher, _) = Hasher::new(PortKind::Pcm);
    chain.push(hasher);
    let (counter, totals) = ByteCounter::new(PortKind::Pcm);
    chain.push(counter);
    let mut segment = chain.into_segment(NullSink::new(PortKind::Pcm)).unwrap();

    volume.set(0.5); // ramp during warm-up, so the ramp buffer reaches its size
    for _ in 0..16 {
        assert_eq!(segment.step().unwrap(), Pull::More);
    }

    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for _ in 0..1000 {
        assert_eq!(segment.step().unwrap(), Pull::More);
    }
    let allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;
    assert_eq!(allocations, 0, "allocations in 1000 steady-state blocks");
    assert_eq!(totals.items(), 1016);
}
