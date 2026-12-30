#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Pipelines on several threads. With the `simulator` feature each scenario runs under many
//! seeded schedules, each one reproducible interleaving.

mod common;

use common::{
    Door, Each, SinkFn, Toy, at, check, coded, counting, dawdle, failing_at, luma, settings, small,
    stream, times, wait_until,
};
use moosicbox_video_pipeline::{
    BackendPreference, Chain, CodecRegistry, Data, Emitter, ErrorKind, Format, Item,
    NodeDescriptor, PortKind, Pull, Result, Source, StreamEvent, VideoFrame,
    models::{NodeId, PipelineState, PixelFormat, QueueId},
    nodes::{CaptureSink, DecodeNode, EncodeNode, MemorySource, NullSink},
};
use pretty_assertions::assert_eq;
use switchy_thread::{
    sync::{Arc, Mutex},
    thread::yield_now,
};

fn yielding() -> Each<impl FnMut(&mut VideoFrame) -> Result<()> + Send + 'static> {
    Each(|_: &mut VideoFrame| {
        yield_now();
        Ok(())
    })
}

#[test]
fn a_transcode_across_threads_is_complete_and_in_order() {
    let mut registry = CodecRegistry::new();
    registry.register_decoder(Toy::decoder("toy"));
    registry.register_encoder(Toy::encoder("soft", PixelFormat::Yuv420p));
    let registry = std::sync::Arc::new(registry);
    check(|_| {
        let mut chain = Chain::new(MemorySource::new(stream().into(), coded(30, 10)).unwrap());
        chain.queue(4);
        chain.push(DecodeNode::new(registry.clone(), BackendPreference::any()));
        chain.queue(2);
        chain.push(yielding());
        chain.push(EncodeNode::new(
            registry.clone(),
            settings(PixelFormat::Yuv420p, 16, 16),
            BackendPreference::any(),
        ));
        let (sink, captured) = CaptureSink::new(PortKind::Packets);
        let handle = chain.start(sink).unwrap();
        let summary = handle.blocking().finished().unwrap();
        assert_eq!(handle.state(), PipelineState::Finished);
        assert_eq!(times(&captured.data()), (0..30).collect::<Vec<_>>());
        assert_eq!(captured.events().last(), Some(&StreamEvent::EndOfStream));
        assert_eq!(summary.nodes.len(), 5);
        handle.blocking().wait_exited();
    });
}

#[test]
fn full_queues_hold_back_the_source() {
    check(|_| {
        let door = Door::default();
        let mut chain = Chain::new(counting(30));
        let first = chain.queue(3);
        chain.push(yielding());
        let second = chain.queue(2);
        let behind = door.clone();
        let handle = chain
            .start(SinkFn(move |item: &Item| {
                if matches!(item, Item::Data(_)) {
                    behind.wait();
                }
            }))
            .unwrap();
        let produced = || handle.snapshot().nodes[&NodeId(0)].stats.items_out;
        // Besides the queues' five: one frame in the sink, one in the processor, one in the
        // source's hands.
        wait_until(|| produced() == 8);
        dawdle(1, 100);
        assert_eq!(produced(), 8);
        let queues = handle.snapshot().queues;
        assert!(queues.values().all(|queue| queue.producer_waits > 0));
        door.open();
        handle.blocking().finished().unwrap();
        let queues = handle.snapshot().queues;
        let highest = |id: QueueId| queues[&id].high_watermark;
        assert_eq!((highest(first), highest(second)), (3, 2));
        assert_eq!(queues[&first].pops, 30);
        handle.blocking().wait_exited();
    });
}

#[test]
fn seeks_drop_what_is_stale_and_continue_from_the_target() {
    check(|seed| {
        let mut chain = Chain::new(counting(60));
        chain.queue(4);
        chain.push(yielding());
        chain.queue(4);
        chain.push(yielding());
        // Slower than the rest, so that seeks find the queues full.
        chain.push(yielding());
        let (sink, captured) = CaptureSink::new(PortKind::Frames);
        let handle = chain.start(sink).unwrap();
        let mut landings = vec![0];
        for index in 1..=5 {
            dawdle(seed * 7 + index, 80);
            let target = i64::try_from((seed * 13 + index * 17) % 60).unwrap();
            match handle.blocking().seek(at(target)) {
                Ok(landed) => {
                    assert_eq!(landed, at(target));
                    landings.push(target);
                    assert_eq!(handle.epoch().0, landings.len() as u64 - 1);
                }
                // It got to the end first.
                Err(error) => {
                    assert_eq!(error.kind, ErrorKind::Closed);
                    break;
                }
            }
        }
        handle.blocking().finished().unwrap();
        handle.blocking().wait_exited();

        let data = captured.data();
        let mut previous: Option<&Data> = None;
        for next in &data {
            let pts = next.pts().ticks();
            assert_eq!(i64::from(luma(next)), pts);
            match previous {
                Some(last) if last.epoch() == next.epoch() => {
                    assert_eq!(pts, last.pts().ticks() + 1, "a gap or repeat");
                }
                _ => {
                    assert!(previous.is_none_or(|last| last.epoch() < next.epoch()));
                    assert_eq!(pts, landings[usize::try_from(next.epoch().0).unwrap()]);
                }
            }
            previous = Some(next);
        }
        let last = data.last().unwrap();
        assert_eq!(last.epoch(), handle.epoch(), "the last epoch is played");
        assert_eq!(last.pts(), at(59), "to its end");
        let ends = captured
            .events()
            .iter()
            .filter(|event| **event == StreamEvent::EndOfStream)
            .count();
        assert_eq!(ends, 1, "stale ends do not count");
    });
}

#[test]
fn a_seek_takes_effect_without_waiting_for_the_old_data() {
    check(|_| {
        let door = Door::default();
        let seen = Arc::new(Mutex::new(vec![]));
        let mut chain = Chain::new(counting(60));
        chain.queue(20);
        let (behind, log) = (door.clone(), Arc::clone(&seen));
        let handle = chain
            .start(SinkFn(move |item: &Item| {
                if let Item::Data(data) = item {
                    log.lock().unwrap().push(data.pts().ticks());
                    behind.wait();
                }
            }))
            .unwrap();
        wait_until(|| {
            let queue = handle.snapshot().queues[&QueueId(0)];
            queue.pops == 1 && queue.len == 20
        });
        handle.blocking().seek(at(58)).unwrap();
        door.open();
        handle.blocking().finished().unwrap();
        assert_eq!(*seen.lock().unwrap(), [0, 58, 59]);
        assert!(handle.snapshot().queues[&QueueId(0)].flushed >= 20);
        handle.blocking().wait_exited();
    });
}

#[test]
fn seeks_that_cannot_happen_change_nothing() {
    check(|_| {
        let handle = Chain::new(counting(3))
            .start(NullSink::new(PortKind::Frames))
            .unwrap();
        handle.blocking().finished().unwrap();
        let error = handle.blocking().seek(at(0)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Closed);
        assert_eq!(handle.state(), PipelineState::Finished);
        handle.blocking().wait_exited();

        let (sink, captured) = CaptureSink::new(PortKind::Frames);
        let handle = Chain::new(Unseekable(0)).start(sink).unwrap();
        let error = handle.blocking().seek(at(0)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        handle.blocking().finished().unwrap();
        assert_eq!(times(&captured.data()), [1, 2, 3]);
        handle.blocking().wait_exited();
    });
}

/// Plays three frames and cannot seek.
struct Unseekable(i64);

impl Source for Unseekable {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::source("unseekable", PortKind::Frames)
    }

    fn start(&mut self) -> Result<Format> {
        Ok(small().into())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        self.0 += 1;
        let frame = out.pool().black_frame(small().frame, at(self.0))?;
        out.emit(frame)?;
        Ok(if self.0 == 3 { Pull::End } else { Pull::More })
    }
}

#[test]
fn stopping_wakes_every_blocked_segment() {
    check(|seed| {
        let mut chain = Chain::new(counting(60));
        chain.queue(1);
        chain.push(yielding());
        chain.queue(1);
        let handle = chain.start(NullSink::new(PortKind::Frames)).unwrap();
        dawdle(seed, 200);
        handle.blocking().stop();
        match handle.blocking().finished() {
            Ok(_) => assert_eq!(handle.state(), PipelineState::Finished),
            Err(error) => {
                assert!(error.is_cancelled());
                assert_eq!(handle.state(), PipelineState::Cancelled);
            }
        }
        assert!(handle.failure().is_none());
    });
}

#[test]
fn dropping_the_handle_stops_the_pipeline() {
    check(|_| {
        let door = Door::default();
        let behind = door.clone();
        let dropped = Arc::new(());
        let alive = Arc::clone(&dropped);
        let mut chain = Chain::new(counting(30));
        chain.queue(1);
        let handle = chain
            .start(SinkFn(move |_: &Item| {
                let _alive = &alive;
                behind.wait();
            }))
            .unwrap();
        drop(handle.clone());
        assert_eq!(handle.state(), PipelineState::Running);
        drop(handle);
        door.open();
        wait_until(|| Arc::strong_count(&dropped) == 1);
        // Simulated time passes only once every thread has exited (or is stuck, a leak).
        switchy_thread::thread::sleep(std::time::Duration::from_millis(1));
    });
}

#[test]
fn a_failure_ends_every_segment_and_names_its_node() {
    check(|seed| {
        let failing = i64::try_from(seed % 20).unwrap();
        let mut chain = Chain::new(counting(30));
        chain.queue(2);
        let broken = chain.push(failing_at(failing, ErrorKind::Filter));
        chain.queue(2);
        chain.push(yielding());
        let handle = chain.start(NullSink::new(PortKind::Frames)).unwrap();
        let error = handle.blocking().finished().unwrap_err();
        assert_eq!((error.kind, error.node), (ErrorKind::Filter, Some(broken)));
        handle.blocking().wait_exited();
        assert_eq!(handle.state(), PipelineState::Failed);
        assert_eq!(handle.failure().unwrap().node, Some(broken));
    });
}

#[test]
fn async_callers_are_woken() {
    use std::{
        future::Future,
        task::{Context, Poll, Wake, Waker},
    };

    struct Knock(Door);

    impl Wake for Knock {
        fn wake(self: Arc<Self>) {
            self.0.open();
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        loop {
            let door = Door::default();
            let waker = Waker::from(Arc::new(Knock(door.clone())));
            if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
                return output;
            }
            door.wait();
        }
    }

    check(|_| {
        let mut chain = Chain::new(counting(30));
        chain.queue(2);
        let (sink, captured) = CaptureSink::new(PortKind::Frames);
        let door = Door::default();
        let behind = door.clone();
        chain.push(Each(move |_: &mut VideoFrame| {
            behind.wait();
            Ok(())
        }));
        let handle = chain.start(sink).unwrap();
        assert_eq!(block_on(handle.seek(at(28))).unwrap(), at(28));
        door.open();
        block_on(handle.finished()).unwrap();
        assert_eq!(captured.data().last().unwrap().pts(), at(29));
        block_on(handle.stop());
        handle.blocking().wait_exited();
    });
}
