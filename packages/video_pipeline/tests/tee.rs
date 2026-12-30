#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! One stream handed to several pipelines. With the `simulator` feature each scenario runs
//! under many seeded schedules.

mod common;

use common::{
    Door, Each, SinkFn, at, check, counting, dawdle, failing_at, small, times, wait_until,
};
use moosicbox_video_pipeline::{
    Chain, Data, ErrorKind, Item, PipelineHandle, PortKind, StreamEvent, Tee, TeeHandle,
    TeeOptions, TeeOutputId, TeePolicy, VideoFrame,
    models::PipelineState,
    nodes::{CaptureSink, Captured, NullSink},
};
use pretty_assertions::assert_eq;
use switchy_thread::thread::yield_now;

/// Starts a pipeline that captures what an output of `outputs` receives.
fn capture(outputs: &TeeHandle, options: TeeOptions) -> (PipelineHandle, Captured, TeeOutputId) {
    let output = outputs.add(options).unwrap();
    let id = output.id();
    let mut chain = Chain::from_tee(output);
    chain.push(Each(|_: &mut VideoFrame| {
        yield_now();
        Ok(())
    }));
    chain.queue(1);
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    (chain.start(sink).unwrap(), captured, id)
}

/// Starts a pipeline whose sink waits behind `door` with the first frame.
fn stuck(outputs: &TeeHandle, options: TeeOptions, door: &Door) -> (PipelineHandle, TeeOutputId) {
    let output = outputs.add(options).unwrap();
    let id = output.id();
    let door = door.clone();
    let sink = SinkFn(move |item: &Item| {
        if matches!(item, Item::Data(_)) {
            door.wait();
        }
    });
    (Chain::from_tee(output).start(sink).unwrap(), id)
}

fn finish(handles: &[&PipelineHandle]) {
    for handle in handles {
        handle.blocking().finished().unwrap();
        handle.blocking().wait_exited();
    }
}

fn all() -> Vec<i64> {
    (0..30).collect()
}

#[test]
fn every_output_gets_every_frame_uncopied() {
    check(|_| {
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (a, a_frames, _) = capture(&outputs, TeeOptions::new(2));
        let (b, b_frames, _) = capture(&outputs, TeeOptions::new(1));
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        finish(&[&trunk, &a, &b]);
        assert_eq!(times(&a_frames.data()), all());
        for (a, b) in a_frames.data().iter().zip(&b_frames.data()) {
            let (Data::Frame(a), Data::Frame(b)) = (a, b) else {
                panic!("frames only");
            };
            assert_eq!(
                a.plane(0).unwrap().data.as_ptr(),
                b.plane(0).unwrap().data.as_ptr()
            );
        }
        assert_eq!(b_frames.data().len(), 30);
        assert_eq!(
            b_frames.events(),
            [
                StreamEvent::Format(small().into()),
                StreamEvent::EndOfStream
            ]
        );
    });
}

#[test]
fn a_blocking_output_holds_back_the_tee() {
    check(|_| {
        let door = Door::default();
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (fast, frames, _) = capture(&outputs, TeeOptions::new(4));
        let (slow, slow_id) = stuck(&outputs, TeeOptions::new(3), &door);
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        wait_until(|| outputs.outputs()[&slow_id].producer_waits > 0);
        // One frame in the slow sink, three queued, one being handed over: the fast output,
        // which is served first, got just those.
        wait_until(|| frames.data().len() == 5);
        for _ in 0..50 {
            yield_now();
        }
        assert_eq!(times(&frames.data()), [0, 1, 2, 3, 4]);
        assert_eq!(outputs.outputs()[&slow_id].high_watermark, 3);
        door.open();
        finish(&[&trunk, &fast, &slow]);
        assert_eq!(times(&frames.data()), all());
    });
}

#[test]
fn a_lossy_output_never_does() {
    check(|_| {
        let door = Door::default();
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (fast, frames, _) = capture(&outputs, TeeOptions::new(4));
        let options = TeeOptions {
            policy: TeePolicy::DropOldest,
            ..TeeOptions::new(3)
        };
        let (slow, _) = stuck(&outputs, options, &door);
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        finish(&[&trunk, &fast]);
        assert_eq!(times(&frames.data()), all());
        door.open();
        let summary = slow.blocking().finished().unwrap();
        slow.blocking().wait_exited();
        let consumed = summary.nodes.values().map(|n| n.stats.items_in).max();
        assert!(consumed.unwrap() <= 4, "{consumed:?}");
    });
}

#[test]
fn outputs_join_and_leave_at_boundaries() {
    check(|_| {
        let door = Door::default();
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (first, first_frames, first_id) = capture(&outputs, TeeOptions::new(2));
        // The trunk waits before frame 5 until the others have joined.
        let behind = door.clone();
        let mut chain = Chain::new(counting(30));
        chain.push(Each(move |frame: &mut VideoFrame| {
            if frame.pts() == at(5) {
                behind.wait();
            }
            Ok(())
        }));
        let trunk = chain.start(tee).unwrap();
        wait_until(|| first_frames.data().len() == 5);

        let (now, now_frames, _) = capture(&outputs, TeeOptions::new(2));
        let boundary = TeeOptions {
            from: Some(at(10)),
            ..TeeOptions::new(2)
        };
        let (later, later_frames, _) = capture(&outputs, boundary);
        assert!(outputs.remove_at(first_id, at(20)));
        door.open();
        finish(&[&trunk, &first, &now, &later]);

        assert_eq!(times(&first_frames.data()), (0..20).collect::<Vec<_>>());
        assert_eq!(times(&now_frames.data()), (5..30).collect::<Vec<_>>());
        assert_eq!(times(&later_frames.data()), (10..30).collect::<Vec<_>>());
        for captured in [first_frames, now_frames, later_frames] {
            assert_eq!(
                captured.events(),
                [
                    StreamEvent::Format(small().into()),
                    StreamEvent::EndOfStream
                ]
            );
        }
        assert!(!outputs.remove(first_id), "it is gone");
    });
}

#[test]
fn removing_the_output_waited_for_frees_the_others() {
    check(|_| {
        let door = Door::default();
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (slow, slow_id) = stuck(&outputs, TeeOptions::new(1), &door);
        let (fast, frames, _) = capture(&outputs, TeeOptions::new(1));
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        wait_until(|| outputs.outputs()[&slow_id].producer_waits > 0);
        assert!(outputs.remove(slow_id));
        finish(&[&trunk, &fast]);
        assert_eq!(times(&frames.data()), all());
        door.open();
        finish(&[&slow]);
        assert_eq!(slow.state(), PipelineState::Finished, "removed, not failed");
    });
}

#[test]
fn stopping_or_dropping_an_output_detaches_it() {
    check(|seed| {
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (stopped, _, _) = capture(&outputs, TeeOptions::new(1));
        let unused = outputs.add(TeeOptions::new(1)).unwrap();
        let (kept, frames, _) = capture(&outputs, TeeOptions::new(1));
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        dawdle(seed, 100);
        stopped.blocking().stop();
        drop(unused);
        finish(&[&trunk, &kept]);
        assert_eq!(times(&frames.data()), all());
    });
}

/// Starts a pipeline that fails on frame 7.
fn faulty(outputs: &TeeHandle, options: TeeOptions) -> PipelineHandle {
    let mut chain = Chain::from_tee(outputs.add(options).unwrap());
    chain.push(failing_at(7, ErrorKind::Encode));
    chain.start(NullSink::new(PortKind::Frames)).unwrap()
}

#[test]
fn a_failing_output_is_detached_if_allowed() {
    check(|_| {
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let options = TeeOptions {
            detach_on_failure: true,
            ..TeeOptions::new(2)
        };
        let broken = faulty(&outputs, options);
        let (healthy, frames, _) = capture(&outputs, TeeOptions::new(2));
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        finish(&[&trunk, &healthy]);
        assert_eq!(times(&frames.data()), all());
        let error = broken.blocking().finished().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Encode);
        broken.blocking().wait_exited();
    });
}

#[test]
fn a_failing_output_fails_everything_otherwise() {
    check(|_| {
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let broken = faulty(&outputs, TeeOptions::new(2));
        let (healthy, _, _) = capture(&outputs, TeeOptions::new(2));
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        for handle in [&trunk, &healthy, &broken] {
            let error = handle.blocking().finished().unwrap_err();
            assert_eq!(error.kind, ErrorKind::Encode, "{error}");
            handle.blocking().wait_exited();
        }
        let error = trunk.failure().unwrap();
        assert!(error.message.contains("tee output 0 failed"), "{error}");
    });
}

#[test]
fn the_trunks_end_is_everyones() {
    check(|seed| {
        // A failure upstream.
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (output, _, _) = capture(&outputs, TeeOptions::new(2));
        let mut chain = Chain::new(counting(30));
        chain.push(failing_at(7, ErrorKind::Decode));
        let trunk = chain.start(tee).unwrap();
        let error = output.blocking().finished().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Decode);
        output.blocking().wait_exited();
        trunk.blocking().wait_exited();
        assert_eq!(
            outputs.add(TeeOptions::new(1)).unwrap_err().kind,
            ErrorKind::Closed
        );

        // A stop.
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (output, _, _) = capture(&outputs, TeeOptions::new(1));
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        dawdle(seed, 30);
        trunk.blocking().stop();
        output.blocking().wait_exited();
        assert_eq!(output.state(), trunk.state());
    });
}

#[test]
fn seeks_reach_every_output_at_once() {
    check(|seed| {
        let door = Door::default();
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (free, frames, _) = capture(&outputs, TeeOptions::new(2));
        let (slow, slow_id) = stuck(&outputs, TeeOptions::new(2), &door);
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        wait_until(|| {
            let queue = outputs.outputs()[&slow_id];
            queue.pops == 1 && queue.len == 2
        });
        dawdle(seed, 50);
        // The tee is blocked on the slow output, whose queue the seek empties.
        trunk.blocking().seek(at(25)).unwrap();
        assert_eq!((free.epoch(), slow.epoch()), (trunk.epoch(), trunk.epoch()));
        let error = free.blocking().seek(at(0)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        door.open();
        let summary = slow.blocking().finished().unwrap();
        // The frame it was stuck with, then the five after the seek.
        let consumed = summary.nodes.values().map(|n| n.stats.items_in).max();
        assert_eq!(consumed, Some(6));
        finish(&[&trunk, &free, &slow]);

        let data = frames.data();
        let after: Vec<_> = data
            .iter()
            .skip_while(|data| data.epoch() != trunk.epoch())
            .cloned()
            .collect();
        assert_eq!(times(&after), [25, 26, 27, 28, 29]);
        assert!(after.iter().all(|data| data.epoch() == trunk.epoch()));
    });
}

#[test]
fn a_seek_reaches_an_output_whose_pipeline_has_not_started() {
    check(|_| {
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let output = outputs.add(TeeOptions::new(2)).unwrap();
        let id = output.id();
        let trunk = Chain::new(counting(30)).start(tee).unwrap();
        wait_until(|| outputs.outputs()[&id].producer_waits > 0);
        // Returns only if the seek frees the tee from the full queue.
        trunk.blocking().seek(at(28)).unwrap();
        let (sink, captured) = CaptureSink::new(PortKind::Frames);
        let late = Chain::from_tee(output).start(sink).unwrap();
        assert_eq!(late.epoch(), trunk.epoch());
        finish(&[&trunk, &late]);
        assert_eq!(times(&captured.data()), [28, 29]);
    });
}

#[test]
fn tees_nest_and_run_inline() {
    check(|_| {
        let (tee, outputs) = Tee::new(PortKind::Frames);
        let (inner, inner_outputs) = Tee::new(PortKind::Frames);
        let (leaf, frames, _) = capture(&inner_outputs, TeeOptions::new(1));
        let middle = Chain::from_tee(outputs.add(TeeOptions::new(1)).unwrap())
            .start(inner)
            .unwrap();
        // The trunk on this thread.
        let mut trunk = Chain::new(counting(30)).into_segment(tee).unwrap();
        for _ in 0..4 {
            trunk.step().unwrap();
        }
        trunk.seek(at(20)).unwrap();
        assert_eq!(leaf.epoch(), trunk.epoch());
        trunk.run_to_end().unwrap();
        finish(&[&middle, &leaf]);
        assert_eq!(times(&frames.data()).last(), Some(&29));
        assert!(frames.data().len() >= 10);
    });
}

#[test]
fn a_tee_with_no_outputs_discards() {
    let (tee, _outputs) = Tee::new(PortKind::Frames);
    let mut trunk = Chain::new(counting(30)).into_segment(tee).unwrap();
    let summary = trunk.run_to_end().unwrap();
    assert!(summary.nodes.values().any(|n| n.stats.items_in == 30));
}
