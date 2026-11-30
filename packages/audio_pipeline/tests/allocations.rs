#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
// The simulator's scheduler bookkeeping allocates; the guarantee is for production builds.
#![cfg(not(feature = "simulator"))]
//! Steady-state processing allocates nothing (spec/audio-pipeline Phase 2, architecture
//! §3.2). Its own test binary: the counting allocator is global.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use moosicbox_audio_pipeline::{
    Chain, Pull,
    models::{ChannelLayout, PortKind, SampleFormat, StreamSpec},
    nodes::{ByteCounter, Gain, Hasher, NullSink, Signal, ToneSource},
};

struct Counting;

thread_local! {
    /// Allocations made by this thread (tests run in parallel; each counts its own).
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    // `try_with`: allocations during thread teardown happen after the slot is gone.
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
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

    let before = allocations();
    for _ in 0..1000 {
        assert_eq!(segment.step().unwrap(), Pull::More);
    }
    let allocations = allocations() - before;
    assert_eq!(allocations, 0, "allocations in 1000 steady-state blocks");
    assert_eq!(totals.items(), 1016);
}

#[cfg(feature = "resample")]
#[test]
fn steady_state_conversion_allocates_nothing() {
    use moosicbox_audio_pipeline::nodes::{ChannelMap, Resample};

    let spec = StreamSpec::new(44_100, ChannelLayout::Mono, SampleFormat::S16);
    let source = ToneSource::new(
        spec,
        Signal::Sine {
            frequency: 440.0,
            amplitude: 0.5,
        },
        44_100 * 60,
    )
    .unwrap();
    let mut chain = Chain::new(source);
    chain.push(ChannelMap::node(ChannelLayout::Stereo));
    chain.push(Resample::node(48_000).unwrap());
    let mut segment = chain.into_segment(NullSink::new(PortKind::Pcm)).unwrap();

    for _ in 0..32 {
        assert_eq!(segment.step().unwrap(), Pull::More);
    }
    let before = allocations();
    for _ in 0..1000 {
        assert_eq!(segment.step().unwrap(), Pull::More);
    }
    let allocations = allocations() - before;
    assert_eq!(allocations, 0, "allocations in 1000 converted blocks");
}

/// The device callback allocates nothing (K15): playing, running dry, flushing for a seek,
/// pausing, and resuming, with positions published throughout.
#[test]
fn the_device_callback_allocates_nothing() {
    use moosicbox_audio_pipeline::{
        Mark, SinkClock,
        models::{Epoch, MediaPos, TrackTag},
        rt_ring,
    };

    let clock = SinkClock::new();
    let (mut producer, mut consumer) = rt_ring(4_800, 2, 48_000, clock.clone());
    let samples = vec![0.5f32; 960];
    let mut out = vec![0.0f32; 960];
    let mark = |epoch: u64, frames: u64| Mark {
        epoch: Epoch(epoch),
        track: TrackTag(1),
        pts: MediaPos::new(frames, std::num::NonZeroU32::new(44_100).unwrap()),
    };
    producer.push(&samples, mark(0, 0));
    consumer.fill(&mut out);

    let before = allocations();
    for round in 0..1_000u64 {
        producer.push(&samples, mark(round / 100, round * 441));
        match round % 100 {
            10 => clock.flush(Epoch(round / 100 + 1)),
            20 => clock.pause(),
            40 => clock.resume(),
            _ => {}
        }
        consumer.fill(&mut out);
        if round % 7 == 0 {
            // Run dry: an underrun.
            consumer.fill(&mut out);
        }
        let _ = clock.stats();
    }
    assert_eq!(allocations() - before, 0, "the device callback allocated");
    assert!(clock.stats().underruns > 0);
}
