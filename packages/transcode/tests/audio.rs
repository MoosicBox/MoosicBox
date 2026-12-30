//! Audio renditions: the same segments from every run, in their exact places, cut with the
//! video.

mod common;

use common::{
    Store, audio,
    audio::{delay, first_samples, packets, rendition, sound},
    check, id, make,
    mkv::{self, Block},
    open, pictures, plan, rung,
};
use moosicbox_mp4::{InitSegment, SampleEntry};
use moosicbox_transcode::{
    Error, Job, StreamInfo,
    models::{AudioRenditionCodec, LadderPlan},
};
use moosicbox_video_pipeline::models::{Rational, Timestamp};
use pretty_assertions::assert_eq;
use switchy_thread::sync::{Arc, Mutex};

use AudioRenditionCodec::{Aac, Opus};

/// A title of audio tracks: their rate, channels, and packets.
fn sounds(millis: u32, tracks: &[(u32, u64, Vec<Block>)]) -> Arc<Vec<u8>> {
    let entries: Vec<_> = (1..)
        .zip(tracks)
        .map(|(number, (rate, channels, _))| mkv::audio(number, audio::CODEC, *rate, *channels, 0))
        .collect();
    let mut blocks: Vec<_> = tracks.iter().flat_map(|x| x.2.clone()).collect();
    blocks.sort_by_key(|x| x.time);
    Arc::new(mkv::file(millis, &entries, &blocks))
}

fn audio_plan(renditions: &[(&str, u64, AudioRenditionCodec)]) -> LadderPlan {
    LadderPlan {
        audio: renditions
            .iter()
            .map(|(name, track, codec)| rendition(name, *track, *codec))
            .collect(),
        ..plan(&[])
    }
}

/// The first samples of every packet of a segment, and the number of its first packet.
fn samples(
    store: &Store,
    name: &str,
    index: u64,
    codec: AudioRenditionCodec,
) -> (i64, Vec<[f32; 2]>) {
    let track = &store.fragment(name, index).tracks[0];
    let unit = u64::from(codec.packet_samples());
    assert_eq!(track.base_decode_time % unit, 0);
    let first = i64::try_from(track.base_decode_time / unit).unwrap();
    (
        first,
        track
            .samples
            .iter()
            .map(|x| first_samples(&x.data))
            .collect(),
    )
}

/// Whether every packet holds the tone where it belongs, `lead` samples of 48 kHz late.
fn assert_in_place(store: &Store, name: &str, index: u64, codec: AudioRenditionCodec, lead: i64) {
    let (first, packets) = samples(store, name, index, codec);
    for (unit, made) in (first..).zip(packets) {
        let at = unit * i64::from(codec.packet_samples()) + i64::from(delay(codec)) - lead;
        for (channel, value) in made.into_iter().enumerate() {
            let expected = sound(48_000, channel, at);
            assert!(
                (value - expected).abs() < 2e-3,
                "{name}: segment {index}, packet {unit}, channel {channel}: {value}, not {expected}"
            );
        }
    }
}

#[test]
fn runs_from_every_segment_make_the_same_bytes_in_the_same_places() {
    check(|| {
        // AC-3 like, MP3 like (whose packets have no whole number of milliseconds), and LPCM
        // like, of which many start in one millisecond.
        let title = open(&sounds(
            5_000,
            &[
                (48_000, 2, packets(1, 48_000, 1_536, 160, 0)),
                (44_100, 2, packets(2, 44_100, 1_152, 195, 0)),
                (96_000, 2, packets(3, 96_000, 160, 3_010, 0)),
            ],
        ))
        .unwrap();
        let renditions = [
            ("a-opus", 1, Opus),
            ("a-aac", 1, Aac),
            ("b-opus", 2, Opus),
            ("b-aac", 2, Aac),
            ("c-opus", 3, Opus),
        ];
        let plan = audio_plan(&renditions);
        let (whole, summary) = make(&title, &plan, 0..5);
        assert!(summary.is_complete(), "{summary:?}");
        for (name, _, codec) in renditions {
            assert_eq!(whole.indices(name), [0, 1, 2, 3, 4]);
            for index in 0..5 {
                assert_in_place(&whole, name, index, codec, 0);
            }
        }
        for range in [1..5, 2..3, 4..5] {
            let (part, summary) = make(&title, &plan, range.clone());
            assert!(summary.is_complete(), "{summary:?}");
            assert_eq!(*part.inits.lock().unwrap(), *whole.inits.lock().unwrap());
            for (name, ..) in renditions {
                assert_eq!(part.indices(name), range.clone().collect::<Vec<_>>());
                for index in range.clone() {
                    assert!(
                        part.segment(name, index) == whole.segment(name, index),
                        "segment {index} of {name} from {range:?}"
                    );
                }
            }
        }
    });
}

#[test]
fn audio_is_cut_where_the_video_is() {
    check(|| {
        // What is left after 3 s is too short for a segment.
        let tracks = [
            mkv::video(1, "V_MPEG2", common::NTSC_NANOS, 64, 48),
            mkv::audio(2, audio::CODEC, 48_000, 6, 0),
        ];
        let mut blocks = pictures(103);
        blocks.extend(packets(2, 48_000, 1_536, 110, 0));
        blocks.sort_by_key(|x| x.time / 500);
        let title = open(&Arc::new(mkv::file(3_400, &tracks, &blocks))).unwrap();
        let mut plan = plan(&[rung("v", 48)]);
        plan.audio = vec![rendition("opus", 2, Opus), rendition("aac", 2, Aac)];
        let (store, summary) = make(&title, &plan, 0..3);
        assert!(summary.is_complete(), "{summary:?}");
        assert_eq!(summary.renditions.len(), 3);

        for (name, codec) in [("opus", Opus), ("aac", Aac)] {
            let unit = codec.packet_samples();
            let mut end = 0;
            for index in 0..3u32 {
                let segment = store.segment(name, index.into());
                let fragment = store.fragment(name, index.into());
                assert_eq!(fragment.sequence, index + 1);
                let track = &fragment.tracks[0];
                assert_eq!(track.base_decode_time, end, "segments join");
                end = track.end_decode_time();
                assert!(
                    track
                        .samples
                        .iter()
                        .all(|x| x.duration == unit && x.keyframe)
                );

                // The first packet and the first frame at or after the same instant.
                let boundary = Timestamp::new(index.into(), Rational::ONE);
                for (start, unit) in [
                    (
                        segment.start,
                        Timestamp::new(unit.into(), Rational::per_second(48_000)),
                    ),
                    (
                        store.segment("v", index.into()).start,
                        Timestamp::new(1_001, Rational::per_second(30_000)),
                    ),
                ] {
                    assert!(start >= boundary);
                    assert!(start.checked_sub(boundary).unwrap() < unit);
                }
            }
            // All that starts before 3.4 s.
            assert_eq!(end, (3_400 * 48u64).next_multiple_of(unit.into()));
        }

        let inits = store.inits.lock().unwrap();
        let init = &inits[&id("opus")];
        let track = InitSegment::from_bytes(&init.data)
            .unwrap()
            .tracks
            .remove(0);
        assert_eq!(track.timescale.get(), 48_000);
        let SampleEntry::Opus(opus) = &track.entry else {
            panic!("not Opus: {track:?}");
        };
        // The packets are in place already.
        assert_eq!((opus.channels, opus.pre_skip), (2, 0));
        assert_eq!(
            init.stream,
            StreamInfo::Audio {
                entry: track.entry,
                channels: 2,
                kbps: 96
            }
        );
        drop(inits);
    });
}

#[test]
fn late_missing_and_damaged_sound_is_silent_and_the_rest_in_place() {
    check(|| {
        // Starts 0.5 s late; nothing from 1.4 s to 2.2 s; a damaged packet at 3 s or so;
        // nothing after 3.5 s of 5 s.
        let mut track = packets(1, 48_000, 1_536, 94, 500);
        track.retain(|x| !(1_400..2_200).contains(&x.time));
        let damaged = track.iter_mut().find(|x| x.time >= 3_000).unwrap();
        audio::corrupt(damaged);
        let silent = damaged.time..damaged.time + 32;
        let title = open(&sounds(5_000, &[(48_000, 2, track)])).unwrap();
        let plan = audio_plan(&[("a", 1, Opus)]);
        let (whole, summary) = make(&title, &plan, 0..5);
        assert!(summary.is_complete(), "{summary:?}");

        let mut heard = 0;
        for index in 0..5 {
            let (first, packets) = samples(&whole, "a", index, Opus);
            for (unit, [left, _]) in (first..).zip(packets) {
                let at = unit * 960 + 312;
                let millis = u64::try_from(at / 48).unwrap();
                let expected = sound(48_000, 0, at - 24_000);
                if millis < 500
                    || (1_430..2_190).contains(&millis)
                    || silent.contains(&millis)
                    || millis > 3_520
                {
                    assert!(left == 0.0, "sound at {millis} ms");
                } else if !(1_390..2_240).contains(&millis) && millis < 3_490 {
                    assert!((left - expected).abs() < 1e-6, "other sound at {millis} ms");
                    heard += 1;
                }
            }
        }
        assert!(heard > 90, "{heard}");
        for start in 1..5 {
            let (part, _) = make(&title, &plan, start..5);
            for index in start..5 {
                assert_eq!(part.segment("a", index), whole.segment("a", index));
            }
        }
    });
}

#[test]
fn the_codec_delay_of_the_source_is_taken_off() {
    check(|| {
        let track = mkv::audio(1, audio::CODEC, 48_000, 2, 6_500_000);
        let blocks = packets(1, 48_000, 960, 160, 0);
        let title = open(&Arc::new(mkv::file(3_000, &[track], &blocks))).unwrap();
        let (store, _) = make(&title, &audio_plan(&[("a", 1, Opus)]), 1..3);
        for index in 1..3 {
            assert_in_place(&store, "a", index, Opus, -312);
        }
    });
}

#[test]
fn a_rendition_that_fails_leaves_the_others_alone() {
    check(|| {
        let tracks = [
            mkv::audio(1, audio::CODEC, 48_000, 2, 0),
            mkv::audio(2, audio::UNKNOWN, 48_000, 2, 0),
            mkv::audio(3, audio::CODEC, 48_000, 2, 0),
        ];
        let mut blocks = packets(1, 48_000, 1_536, 100, 0);
        blocks.extend(packets(2, 48_000, 1_536, 100, 0));
        let mut damaged = packets(3, 48_000, 1_536, 100, 0);
        damaged.iter_mut().for_each(audio::corrupt);
        blocks.extend(damaged);
        blocks.sort_by_key(|x| x.time);
        let title = open(&Arc::new(mkv::file(3_000, &tracks, &blocks))).unwrap();
        let plan = audio_plan(&[("a", 1, Opus), ("other", 2, Opus), ("damaged", 3, Opus)]);
        let (store, summary) = make(&title, &plan, 0..3);
        assert!(!summary.is_complete());
        assert_eq!(store.indices("a"), [0, 1, 2]);
        assert_eq!(summary.renditions[&id("a")].segments, 3);
        assert!(summary.renditions[&id("a")].error.is_none());
        for (name, message) in [("other", "nothing decodes A_OTHER"), ("damaged", "corrupt")] {
            let outcome = &summary.renditions[&id(name)];
            assert_eq!(outcome.segments, 0);
            let error = outcome.error.as_ref().unwrap();
            assert!(matches!(error, Error::Audio(_)), "{error:?}");
            assert!(error.to_string().contains(message), "{error}");
        }
    });
}

#[test]
fn a_cancelled_job_ends_its_audio() {
    check(|| {
        let title = open(&sounds(
            20_000,
            &[(48_000, 2, packets(1, 48_000, 1_536, 625, 0))],
        ))
        .unwrap();
        let job: Arc<Mutex<Option<Job>>> = Arc::default();
        let store = Arc::new(Store {
            on_segment: Some({
                let job = Arc::clone(&job);
                Box::new(move |segment| {
                    if segment.index == 2 {
                        // `start` may not have returned yet.
                        loop {
                            if let Some(job) = &*job.lock().unwrap() {
                                job.cancel();
                                break;
                            }
                            switchy_thread::thread::yield_now();
                        }
                    }
                    Ok(())
                })
            }),
            ..Store::default()
        });
        let started = Job::start(
            &title,
            &audio_plan(&[("a", 1, Opus)]),
            0..20,
            &common::backends(),
            Arc::clone(&store) as _,
        )
        .unwrap();
        *job.lock().unwrap() = Some(started);
        // The sink holds the job's lock while it cancels, so this waits for that at most.
        while store.indices("a").len() < 3 {
            switchy_thread::thread::yield_now();
        }
        let started = job.lock().unwrap().take().unwrap();
        let summary = started.wait();
        assert!(summary.cancelled);
        assert_eq!(store.indices("a"), [0, 1, 2]);
        assert!(summary.renditions[&id("a")].error.is_none());
    });
}

#[test]
fn a_sink_that_refuses_ends_the_rendition() {
    let title = open(&sounds(
        3_000,
        &[(48_000, 2, packets(1, 48_000, 1_536, 94, 0))],
    ))
    .unwrap();
    let store = Arc::new(Store {
        on_segment: Some(Box::new(|segment| match segment.index {
            1 => Err("the disk is full".into()),
            _ => Ok(()),
        })),
        ..Store::default()
    });
    let plan = audio_plan(&[("a", 1, Aac)]);
    let job = Job::start(
        &title,
        &plan,
        0..3,
        &common::backends(),
        Arc::clone(&store) as _,
    );
    let summary = job.unwrap().wait();
    let outcome = &summary.renditions[&id("a")];
    assert_eq!(outcome.segments, 1);
    assert!(matches!(&outcome.error, Some(Error::Sink(x)) if x == "the disk is full"));
}

#[test]
fn tracks_must_exist_and_be_audio() {
    let tracks = [
        mkv::video(1, "V_MPEG2", common::NTSC_NANOS, 64, 48),
        mkv::audio(2, audio::CODEC, 48_000, 2, 0),
    ];
    let mut blocks = pictures(40);
    blocks.extend(packets(2, 48_000, 1_536, 32, 0));
    blocks.sort_by_key(|x| x.time / 500);
    let title = open(&Arc::new(mkv::file(1_000, &tracks, &blocks))).unwrap();
    for track in [1, 7] {
        let plan = audio_plan(&[("a", track, Opus)]);
        let store = Arc::new(Store::default());
        let error = Job::start(&title, &plan, 0..1, &common::backends(), store).unwrap_err();
        assert!(
            matches!(error, Error::NoAudioTrack(x) if x == track),
            "{error:?}"
        );
    }
    // A rung cannot take the name of an audio rendition.
    let mut plan = plan(&[rung("v", 48)]);
    plan.audio = vec![rendition("a", 2, Opus)];
    let store = Arc::new(Store::default());
    let job = Job::start(&title, &plan, 0..1, &common::backends(), store).unwrap();
    assert!(matches!(job.add_rung(rung("a", 24)), Err(Error::Plan(_))));
    assert!(job.wait().is_complete());
}
