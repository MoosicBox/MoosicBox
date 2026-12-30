//! Video rungs: the same segments from every run, cut at the same times.

mod common;

use std::{num::NonZeroU32, ops::ControlFlow};

use common::{
    Door, NTSC_NANOS, Store, backends, check, corrupt, id, level, make, mkv, ntsc, open, pictures,
    plan, rung, scramble, title, title_paced,
};
use moosicbox_mp4::InitSegment;
use moosicbox_transcode::{
    Backends, Error, Job, StreamInfo,
    models::{FieldProcessing, InvalidPlan, Progress},
};
use moosicbox_video_pipeline::models::{MatrixCoefficients, Rational, Timestamp};
use pretty_assertions::assert_eq;
use switchy_thread::sync::{Arc, Mutex};

const FIELDS: [FieldProcessing; 3] = [
    FieldProcessing::Progressive,
    FieldProcessing::Deinterlace,
    FieldProcessing::InverseTelecine,
];

/// Compares runs from later segments with one of the whole title.
fn compare_runs(file: &Arc<Vec<u8>>) {
    let title = open(file).unwrap();
    for fields in FIELDS {
        let mut plan = plan(&[rung("full", 48), rung("half", 24)]);
        plan.fields = fields;
        plan.rungs[1].b_frames = 2;
        let (whole, summary) = make(&title, &plan, 0..5);
        assert!(summary.is_complete(), "{summary:?}");
        for range in [1..5, 2..3, 3..5, 4..5] {
            let (part, summary) = make(&title, &plan, range.clone());
            assert!(summary.is_complete(), "{summary:?}");
            assert_eq!(*part.inits.lock().unwrap(), *whole.inits.lock().unwrap());
            for name in ["full", "half"] {
                assert_eq!(part.indices(name), range.clone().collect::<Vec<_>>());
                for index in range.clone() {
                    assert!(
                        part.segment(name, index) == whole.segment(name, index),
                        "{fields:?}: segment {index} of {name} from {range:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn runs_from_every_segment_make_the_same_bytes() {
    check(|| compare_runs(&ntsc(5)));
}

#[test]
fn runs_agree_on_video_that_filters_judge_by_its_past() {
    check(|| {
        let mut blocks = pictures(151);
        blocks.iter_mut().for_each(scramble);
        compare_runs(&title(5_000, &blocks));
    });
}

#[test]
fn rungs_share_boundaries_and_segments_join() {
    check(|| {
        // What is left after 3 s is too short for a segment.
        let title = open(&title(3_400, &pictures(103))).unwrap();
        let mut plan = plan(&[rung("a", 48), rung("b", 24), rung("c", 16)]);
        plan.rungs[1].b_frames = 2;
        let (store, _) = make(&title, &plan, 0..3);
        let clock = Rational::per_second(30_000);
        let mut end = 0;
        for index in 0..3u32 {
            let boundary = Timestamp::new(index.into(), Rational::ONE);
            for name in ["a", "b", "c"] {
                let segment = store.segment(name, index.into());
                let fragment = store.fragment(name, index.into());
                assert_eq!(fragment.sequence, index + 1);
                let track = &fragment.tracks[0];
                // The first frame at or after the boundary, where the last segment ended.
                assert_eq!(track.base_decode_time, end);
                let start = Timestamp::new(track.base_decode_time.try_into().unwrap(), clock);
                assert_eq!(segment.start, start);
                assert!(start >= boundary);
                assert!(start.checked_sub(boundary).unwrap().as_secs_f64() < 0.034);
                assert!(track.samples[0].keyframe);
                assert_eq!(track.samples[0].composition_offset, 0);
                assert!(track.samples[1..].iter().all(|x| !x.keyframe));
                assert!(track.samples.iter().all(|x| x.duration == 1_001));
                assert_eq!(
                    segment.duration,
                    Timestamp::new((track.samples.len() * 1_001).try_into().unwrap(), clock)
                );
            }
            end = store.fragment("a", index.into()).tracks[0].end_decode_time();
        }
        // 3.4 s are 101.9 frames.
        assert_eq!(end, 102 * 1_001);

        let inits = store.inits.lock().unwrap();
        for (name, width, height) in [("a", 64, 48), ("b", 32, 24), ("c", 22, 16)] {
            let init = InitSegment::from_bytes(&inits[&id(name)].data).unwrap();
            assert_eq!(init.tracks[0].timescale.get(), 30_000);
            let moosicbox_mp4::SampleEntry::Video(video) = &init.tracks[0].entry else {
                panic!("video only");
            };
            assert_eq!((video.width, video.height), (width, height));
        }
        drop(inits);
    });
}

#[test]
fn inverse_telecine_gives_back_the_film() {
    check(|| {
        let title = open(&ntsc(4)).unwrap();
        let mut plan = plan(&[rung("film", 48)]);
        plan.fields = FieldProcessing::InverseTelecine;
        let (store, _) = make(&title, &plan, 0..4);
        let levels: Vec<_> = (0..4).flat_map(|x| store.levels("film", x)).collect();
        assert_eq!(levels.len(), 96);
        let film: Vec<_> = (0..96).map(level).collect();
        assert_eq!(levels, film);
    });
}

#[test]
fn a_title_tells_what_its_fields_need() {
    check(|| {
        let title = open(&ntsc(4)).unwrap();
        let backends = backends();
        let detect = |stop: Option<usize>| {
            let mut seen = 0;
            title.detect_fields(&backends.video, &backends.decoders, move |_| {
                seen += 1;
                if stop == Some(seen) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
        };
        assert_eq!(detect(None).unwrap(), FieldProcessing::InverseTelecine);
        // Ended early, the verdict is that of the frames looked at: a few cycles of the
        // pulldown show it, one frame does not.
        assert_eq!(detect(Some(30)).unwrap(), FieldProcessing::InverseTelecine);
        assert_eq!(detect(Some(1)).unwrap(), FieldProcessing::Progressive);
    });
}

#[test]
fn rungs_have_the_shape_the_container_says() {
    check(|| {
        // 64x48 shown as wide as 96x48.
        let size = [(0xB0, 64), (0xBA, 48), (0x54B0, 96), (0x54BA, 48)];
        let video = mkv::track(1, 1, "V_MPEG2", NTSC_NANOS, &[mkv::numbers(0xE0, &size)]);
        let title = open(&Arc::new(mkv::file(2_000, &[video], &pictures(60)))).unwrap();
        let (store, summary) = make(&title, &plan(&[rung("a", 48), rung("b", 24)]), 0..2);
        assert!(summary.is_complete(), "{summary:?}");
        for (name, width, height) in [("a", 96, 48), ("b", 48, 24)] {
            let inits = store.inits.lock().unwrap();
            let StreamInfo::Video { frame, .. } = inits[&id(name)].stream.clone() else {
                panic!("not video");
            };
            drop(inits);
            assert_eq!((frame.width.get(), frame.height.get()), (width, height));
            assert_eq!(frame.color.matrix, MatrixCoefficients::Smpte170m);
        }
    });
}

#[test]
fn missing_pictures_are_filled_with_the_ones_before() {
    check(|| {
        // Nothing from 1.2 s to 2.7 s, and nothing after 3.2 s of 5 s.
        let mut blocks = pictures(96);
        blocks.retain(|x| !(1_200..2_700).contains(&x.time));
        let title = open(&title(5_000, &blocks)).unwrap();
        let plan = plan(&[rung("a", 48)]);
        let (whole, summary) = make(&title, &plan, 0..5);
        assert!(summary.is_complete(), "{summary:?}");
        for (index, count) in [30, 30, 30, 30, 30].into_iter().enumerate() {
            let segment = whole.fragment("a", index as u64);
            assert_eq!(segment.tracks[0].samples.len(), count);
        }
        let still = whole.levels("a", 4);
        assert!(still.iter().all(|x| *x == still[0]));
        for start in 1..5 {
            let (part, _) = make(&title, &plan, start..5);
            for index in start..5 {
                assert_eq!(part.segment("a", index), whole.segment("a", index));
            }
        }
    });
}

#[test]
fn rungs_come_and_go_at_segment_boundaries() {
    check(|| {
        let title = open(&ntsc(8)).unwrap();
        let ladder = plan(&[rung("a", 48), rung("b", 24)]);
        let (whole, _) = make(
            &title,
            &plan(&[rung("a", 48), rung("b", 24), rung("c", 16)]),
            0..8,
        );

        // Segment 1 of `a` is held back until the changes are made.
        let (reached, changed) = (Door::default(), Door::default());
        let store = Arc::new(Store {
            on_segment: Some(Box::new({
                let (reached, changed) = (reached.clone(), changed.clone());
                move |segment| {
                    if segment.rendition.as_str() == "a" && segment.index == 1 {
                        reached.open();
                        changed.wait();
                    }
                    Ok(())
                }
            })),
            ..Store::default()
        });
        let job = Job::start(&title, &ladder, 0..8, &backends(), Arc::clone(&store) as _).unwrap();
        reached.wait();
        assert!(matches!(
            job.add_rung(rung("a", 16)),
            Err(Error::Plan(InvalidPlan::DuplicateId(_)))
        ));
        job.add_rung(rung("c", 16)).unwrap();
        assert!(job.drop_rung(&id("b")));
        changed.open();
        let summary = job.wait();

        assert!(summary.is_complete(), "{summary:?}");
        assert_eq!(store.indices("a"), (0..8).collect::<Vec<_>>());
        let (left, joined) = (store.indices("b"), store.indices("c"));
        // `b` ends whole, and `c` starts, at the same boundary.
        assert_eq!(
            [left.clone(), joined.clone()].concat(),
            (0..8).collect::<Vec<_>>()
        );
        assert!(left.len() >= 2 && !joined.is_empty());
        assert_eq!(summary.renditions[&id("b")].segments, left.len() as u64);
        for name in ["a", "b", "c"] {
            for index in store.indices(name) {
                assert_eq!(store.segment(name, index), whole.segment(name, index));
            }
        }
        let steps = store.steps.lock().unwrap();
        assert!(steps.contains(&Progress::RenditionStarted {
            rendition: id("c"),
            segment: joined[0],
            backend: "toy".to_string(),
        }));
        assert!(steps.contains(&Progress::RenditionFinished {
            rendition: id("b"),
            segments: left.len() as u64,
        }));
        drop(steps);
    });
}

#[test]
fn a_job_without_rungs_left_ends() {
    check(|| {
        let title = open(&ntsc(60)).unwrap();
        let (reached, changed) = (Door::default(), Door::default());
        let store = Arc::new(Store {
            on_segment: Some(Box::new({
                let (reached, changed) = (reached.clone(), changed.clone());
                move |_| {
                    reached.open();
                    changed.wait();
                    Ok(())
                }
            })),
            ..Store::default()
        });
        let ladder = plan(&[rung("a", 16)]);
        let job = Job::start(&title, &ladder, 0..60, &backends(), Arc::clone(&store) as _).unwrap();
        reached.wait();
        job.drop_rung(&id("a"));
        changed.open();
        let summary = job.wait();
        assert!(summary.is_complete());
        assert!(summary.renditions[&id("a")].segments < 5);
    });
}

#[test]
fn a_failing_rung_leaves_the_others_alone() {
    check(|| {
        let title = open(&ntsc(4)).unwrap();
        let store = Arc::new(Store {
            on_segment: Some(Box::new(|segment| {
                if segment.rendition.as_str() == "b" && segment.index == 1 {
                    return Err("the disk is full".into());
                }
                Ok(())
            })),
            ..Store::default()
        });
        let ladder = plan(&[rung("a", 48), rung("b", 24)]);
        let summary = Job::start(&title, &ladder, 0..4, &backends(), Arc::clone(&store) as _)
            .unwrap()
            .wait();
        assert_eq!(store.indices("a"), [0, 1, 2, 3]);
        assert_eq!(store.indices("b"), [0]);
        assert!(!summary.is_complete());
        assert!(summary.renditions[&id("a")].error.is_none());
        let failed = &summary.renditions[&id("b")];
        assert_eq!(failed.segments, 1);
        let message = failed.error.as_ref().unwrap().to_string();
        assert!(message.contains("the disk is full"), "{message}");
        assert!(store.steps.lock().unwrap().iter().any(
            |x| matches!(x, Progress::RenditionFailed { rendition, .. } if *rendition == id("b"))
        ));
    });
}

#[test]
fn a_cancelled_job_delivers_whole_segments_only() {
    check(|| {
        let title = open(&ntsc(60)).unwrap();
        let ladder = plan(&[rung("a", 48), rung("b", 24)]);
        // Cancelled by the sink itself, in the middle of the job.
        let slot: Arc<Mutex<Option<Arc<Job>>>> = Arc::default();
        let started = Door::default();
        let store = Arc::new(Store {
            on_segment: Some(Box::new({
                let (slot, started) = (Arc::clone(&slot), started.clone());
                move |segment| {
                    if segment.index == 1 {
                        started.wait();
                        slot.lock().unwrap().as_ref().unwrap().cancel();
                    }
                    Ok(())
                }
            })),
            ..Store::default()
        });
        let job = Job::start(&title, &ladder, 0..60, &backends(), Arc::clone(&store) as _).unwrap();
        *slot.lock().unwrap() = Some(Arc::new(job));
        started.open();
        loop {
            // The job is over once both rungs are.
            let ended = store
                .steps
                .lock()
                .unwrap()
                .iter()
                .filter(|x| matches!(x, Progress::RenditionFinished { .. }))
                .count();
            if ended == 2 {
                break;
            }
            switchy_thread::thread::sleep(std::time::Duration::from_millis(1));
        }
        let job = slot.lock().unwrap().take().unwrap();
        let summary = Arc::into_inner(job).unwrap().wait();
        assert!(summary.cancelled && !summary.is_complete());
        assert!(summary.renditions.values().all(|x| x.error.is_none()));
        let (whole, _) = make(&title, &ladder, 0..5);
        for name in ["a", "b"] {
            assert!(store.indices(name).len() < 5);
            for index in store.indices(name) {
                assert_eq!(store.segment(name, index), whole.segment(name, index));
            }
        }
    });
}

#[test]
fn broken_video_fails_every_rung_after_what_was_whole() {
    check(|| {
        let mut blocks = pictures(150);
        for block in blocks.iter_mut().filter(|x| x.time > 2_500) {
            corrupt(block);
        }
        let title = open(&title(5_000, &blocks)).unwrap();
        let ladder = plan(&[rung("a", 48), rung("b", 24)]);
        let (_, summary) = make(&title, &ladder, 0..5);
        for outcome in summary.renditions.values() {
            assert!(outcome.segments <= 2);
            let message = outcome.error.as_ref().unwrap().to_string();
            assert!(message.contains("corrupt picture"), "{message}");
        }
    });
}

#[test]
fn impossible_jobs_are_refused() {
    check(|| {
        let title = open(&ntsc(2)).unwrap();
        let start = |plan: &_, segments, backends: &Backends| {
            Job::start(&title, plan, segments, backends, Arc::new(Store::default()))
        };
        let good = plan(&[rung("a", 48)]);
        assert!(matches!(
            start(&plan(&[]), 0..1, &backends()),
            Err(Error::Plan(InvalidPlan::Empty))
        ));
        for segments in [0..3, 1..1, 7..8] {
            assert!(matches!(
                start(&good, segments, &backends()),
                Err(Error::NoSuchSegments { count: 2, .. })
            ));
        }

        // A codec nobody encodes fails its rung, with the reasons.
        let mut hevc = good.clone();
        hevc.rungs[0].codec = moosicbox_video_pipeline::models::VideoCodec::Hevc;
        let summary = start(&hevc, 0..2, &backends()).unwrap().wait();
        let error = summary.renditions[&id("a")].error.as_ref().unwrap();
        assert!(
            error.to_string().contains("no backend for hevc: toy"),
            "{error}"
        );

        // Once the job is over nobody can join it.
        let mut tall = rung("b", 48);
        tall.rate_control = moosicbox_video_pipeline::models::RateControl::ConstantQuality {
            level: 20,
            max_kbps: None,
        };
        let job = start(&good, 0..2, &backends()).unwrap();
        assert!(matches!(
            job.add_rung(tall),
            Err(Error::Plan(InvalidPlan::NoPeak(_)))
        ));
        drop(job);
    });
}

#[test]
fn a_wrong_frame_rate_of_the_container_is_not_believed() {
    let ntsc = Rational::new(30_000, 1_001).unwrap();
    let rate = |frame_nanos, blocks: &[common::mkv::Block]| {
        let title = open(&title_paced(2_000, frame_nanos, blocks)).unwrap();
        let video = title.video().unwrap();
        assert_eq!(video.stream.frame_rate, Some(video.frame_rate));
        video.frame_rate
    };
    assert_eq!(rate(40_000_000, &pictures(60)), ntsc);
    assert_eq!(rate(0, &pictures(60)), ntsc);
    // The same pictures shown 25 times a second: the container knows better.
    let mut slower = pictures(60);
    for block in &mut slower {
        block.time = (block.time * 30 + 500) / 1_001 * 40;
    }
    assert_eq!(rate(40_000_000, &slower), Rational::new(25, 1).unwrap());
}

#[test]
fn unreadable_titles_are_refused() {
    check(|| {
        assert!(matches!(
            open(&Arc::new(b"not a title".to_vec())),
            Err(Error::Container(_))
        ));
        let mut blocks = pictures(30);
        blocks.iter_mut().for_each(corrupt);
        assert!(matches!(open(&title(1_000, &blocks)), Err(Error::Video(_))));
        let timeless = open(&title(0, &pictures(30))).unwrap();
        assert!(matches!(
            timeless.timeline(&plan(&[rung("a", 48)])),
            Err(Error::Timeline(_))
        ));
        let known = timeless.with_duration(Timestamp::new(1, Rational::ONE));
        assert_eq!(
            known
                .timeline(&plan(&[rung("a", 48)]))
                .unwrap()
                .segment_count(),
            1
        );
        assert_eq!(
            known.video().unwrap().frame_rate,
            Rational::new(30_000, 1_001).unwrap()
        );
        assert_eq!(NonZeroU32::get(known.video().unwrap().frame.width), 64);
    });
}
