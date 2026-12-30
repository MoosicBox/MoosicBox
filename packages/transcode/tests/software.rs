//! DVD-like files through the real software codecs, decoded again and compared with the
//! source. Skipped without the fixtures of `packages/video_pipeline/test_fixtures`.
#![cfg(not(feature = "simulator"))] // the codecs' own threads are the operating system's

mod common;

use std::{
    fs::File,
    num::NonZeroU32,
    ops::{ControlFlow, Range},
    path::PathBuf,
};

use common::{Store, plan, rung};
use moosicbox_matroska::{Demuxer, TrackKind};
use moosicbox_mp4::{InitSegment, SampleEntry};
use moosicbox_transcode::{
    Backends, Job, MediaRead, Title,
    models::{BurnIn, FieldProcessing, LadderPlan},
};
use moosicbox_video_codec_mpeg2::{Mpeg2Decoder, Mpeg2DecoderFactory};
use moosicbox_video_decoder_h264_soft::{DecoderOptions, H264Decoder, H264DecoderFactory, Packet};
use moosicbox_video_encoder_h264_soft::H264EncoderFactory;
use moosicbox_video_pipeline::{
    CodecRegistry,
    models::{RateControl, Timestamp},
};
use pretty_assertions::assert_eq;
use switchy_thread::sync::Arc;

/// Path of a generated fixture, or `None` when the fixtures were not generated.
fn fixture(name: &str) -> Option<PathBuf> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../video_pipeline/test_fixtures/generated");
    if !dir.is_dir() {
        eprintln!("skipped: run packages/video_pipeline/test_fixtures/generate.sh");
        return None;
    }
    Some(dir.join(name))
}

fn backends() -> Backends {
    let mut video = CodecRegistry::new();
    video.register_decoder(Mpeg2DecoderFactory::default());
    video.register_decoder(H264DecoderFactory::default());
    video.register_encoder(H264EncoderFactory::default());
    Backends {
        video,
        ..Backends::default()
    }
}

/// The columns and rows of a picture's outline.
const GRID: (usize, usize) = (32, 24);

/// The mean luma of each cell of a picture: the same for every size of it, about.
fn outline(luma: &[u8], width: usize, height: usize) -> Vec<f64> {
    let (columns, rows) = GRID;
    let mut cells = vec![];
    for row in 0..rows {
        for column in 0..columns {
            let lines = row * height / rows..(row + 1) * height / rows;
            let across = column * width / columns..(column + 1) * width / columns;
            let mut sum = 0u32;
            for line in lines.clone() {
                let samples = &luma[line * width..][across.clone()];
                sum += samples.iter().map(|x| u32::from(*x)).sum::<u32>();
            }
            let count = u32::try_from(lines.len() * across.len()).unwrap();
            cells.push(f64::from(sum) / f64::from(count));
        }
    }
    cells
}

/// The mean difference between two outlines.
#[allow(clippy::cast_precision_loss)]
fn difference(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum::<f64>() / a.len() as f64
}

/// The source's pictures as they were coded.
fn source_outlines(path: &PathBuf) -> Vec<Vec<f64>> {
    let mut demuxer = Demuxer::open(File::open(path).unwrap()).unwrap();
    let track = demuxer.tracks().iter().find(|x| x.video.is_some()).unwrap();
    let (number, config) = (track.number, track.codec_config());
    demuxer.select_tracks([number]).unwrap();
    let mut decoder = Mpeg2Decoder::new();
    if let Some(config) = config {
        decoder.configure(&config).unwrap();
    }
    while let Some(packet) = demuxer.next_packet().unwrap() {
        decoder.send(&packet.data, Some(packet.timestamp)).unwrap();
    }
    decoder.flush();
    std::iter::from_fn(|| decoder.receive())
        .map(|frame| {
            let luma: Vec<u8> = frame.rows(0).flatten().copied().collect();
            let (width, height) = (frame.spec.width.get(), frame.spec.height.get());
            outline(&luma, width as usize, height as usize)
        })
        .collect()
}

/// The pictures of a rung's segments, played one after the other.
fn played(store: &Store, name: &str, segments: Range<u64>) -> Vec<(i64, Vec<f64>)> {
    let init = store.inits.lock().unwrap()[&common::id(name)].data.clone();
    let track = InitSegment::from_bytes(&init).unwrap().tracks.remove(0);
    let SampleEntry::Video(entry) = track.entry else {
        panic!("not video");
    };
    let mut decoder = H264Decoder::new(Some(&entry.config), DecoderOptions::default()).unwrap();
    let mut pictures = vec![];
    let mut drain = |decoder: &mut H264Decoder| {
        while let Some(picture) = decoder.receive().unwrap() {
            let (width, height) = (picture.spec().width.get(), picture.spec().height.get());
            assert_eq!((width, height), (entry.width.into(), entry.height.into()));
            let (width, height) = (width as usize, height as usize);
            let mut luma = vec![0; width * height];
            picture.copy_plane(0, &mut luma, width).unwrap();
            let at = picture.pts().unwrap().ticks();
            pictures.push((at, outline(&luma, width, height)));
        }
    };
    for index in segments {
        let fragment = &store.fragment(name, index).tracks[0];
        let mut at = i64::try_from(fragment.base_decode_time).unwrap();
        for sample in &fragment.samples {
            let shown = at + i64::from(sample.composition_offset);
            let clock =
                moosicbox_video_pipeline::models::Rational::per_second(track.timescale.get());
            let packet = Packet::new(&sample.data).with_pts(Timestamp::new(shown, clock));
            decoder.send(&packet).unwrap();
            drain(&mut decoder);
            at += i64::from(sample.duration);
        }
    }
    decoder.flush().unwrap();
    drain(&mut decoder);
    pictures
}

fn make(title: &Title, plan: &LadderPlan, segments: Range<u64>) -> Arc<Store> {
    let store = Arc::new(Store::default());
    let job = Job::start(title, plan, segments, &backends(), Arc::clone(&store) as _).unwrap();
    let summary = job.wait();
    assert!(summary.is_complete(), "{summary:?}");
    store
}

/// Makes a ladder of `file` and checks that it shows the source's `count` pictures, one after
/// the other (the last again: the sound is a little longer), `ticks` ticks of the track's clock each, and that a run from the second segment
/// makes the same one.
fn check_ladder(file: &str, fields: FieldProcessing, count: usize, ticks: i64) {
    let Some(path) = fixture(file) else {
        return;
    };
    let source = source_outlines(&path);
    assert_eq!(source.len(), count);
    let input = {
        let path = path.clone();
        move || Ok(Box::new(File::open(&path)?) as Box<dyn MediaRead>)
    };
    let backends = backends();
    let title = Title::open(Arc::new(input), &backends.video, &backends.decoders).unwrap();
    let mut plan = plan(&[rung("a", 240), rung("b", 144)]);
    let go_on = |_| ControlFlow::Continue(());
    plan.fields = title
        .detect_fields(&backends.video, &backends.decoders, go_on)
        .unwrap();
    assert_eq!(plan.fields, fields);
    for rung in &mut plan.rungs {
        rung.rate_control = RateControl::Vbr {
            target_kbps: NonZeroU32::new(1_500).unwrap(),
            max_kbps: NonZeroU32::new(3_000).unwrap(),
        };
    }
    let count_segments = title.timeline(&plan).unwrap().segment_count();
    assert_eq!(count_segments, 2);
    let whole = make(&title, &plan, 0..2);
    let resumed = make(&title, &plan, 1..2);
    for name in ["a", "b"] {
        assert!(resumed.segment(name, 1) == whole.segment(name, 1));

        let pictures = played(&whole, name, 0..2);
        assert_eq!(pictures.len(), count + 1);
        for (index, (at, picture)) in pictures.iter().enumerate() {
            assert_eq!(*at, i64::try_from(index).unwrap() * ticks);
            let index = index.min(count - 1);
            let from_source: Vec<_> = source.iter().map(|x| difference(x, picture)).collect();
            assert!(
                from_source[index] < 3.0,
                "{name}: picture {index} is {} off",
                from_source[index]
            );
            // It is this picture and not a neighbour.
            let best = (0..count).min_by(|a, b| from_source[*a].total_cmp(&from_source[*b]));
            assert_eq!(best, Some(index), "{name}");
        }
    }
}

#[test]
fn film_on_a_dvd() {
    let film = FieldProcessing::InverseTelecine;
    check_ladder("mkv_mpeg2_telecine_ac3.mkv", film, 48, 1_001);
}

#[test]
fn interlaced_ntsc() {
    let video = FieldProcessing::Deinterlace;
    check_ladder("mkv_mpeg2_interlaced_ac3.mkv", video, 60, 1_001);
}

#[test]
fn interlaced_pal() {
    let video = FieldProcessing::Deinterlace;
    check_ladder("mkv_mpeg2_pal_ac3.mkv", video, 50, 400);
}

/// Draws the subtitles of `file` and checks when they show. The fixtures have one from 0.25 s
/// to 1 s and a forced one from 1.25 s to 1.75 s, both below the middle.
fn check_subtitles(file: &str, forced_only: bool) {
    let Some(path) = fixture(file) else {
        return;
    };
    let input = move || Ok(Box::new(File::open(&path)?) as Box<dyn MediaRead>);
    let backends = backends();
    let title = Title::open(Arc::new(input), &backends.video, &backends.decoders).unwrap();
    let subtitle = |x: &&moosicbox_matroska::Track| x.kind == TrackKind::Subtitle;
    let track = title.tracks().iter().find(subtitle).unwrap().number;
    let mut plan = plan(&[rung("a", 240)]);
    plan.rungs[0].rate_control = RateControl::Vbr {
        target_kbps: NonZeroU32::new(3_000).unwrap(),
        max_kbps: NonZeroU32::new(5_000).unwrap(),
    };
    let count = title.timeline(&plan).unwrap().segment_count();
    let plain = played(&make(&title, &plan, 0..count), "a", 0..count);
    let clock = 1_000 * i64::try_from(plain.len()).unwrap() / title_millis(&title);
    // How much the cells of `rows` differ the most, across the middle.
    let most = |a: &[f64], b: &[f64], rows: Range<usize>| {
        rows.flat_map(|row| (14..18).map(move |column| row * GRID.0 + column))
            .map(|cell| (a[cell] - b[cell]).abs())
            .fold(0.0, f64::max)
    };
    let shown = if forced_only {
        &[1_250..1_750][..]
    } else {
        &[250..1_000, 1_250..1_750]
    };
    plan.subtitles = Some(BurnIn { track, forced_only });
    let whole = make(&title, &plan, 0..count);
    if !forced_only {
        let resumed = make(&title, &plan, 1..count);
        assert!(resumed.segment("a", 1) == whole.segment("a", 1));
    }
    let burnt = played(&whole, "a", 0..count);
    assert_eq!(burnt.len(), plain.len());
    for (index, ((_, plain), (_, burnt))) in plain.iter().zip(&burnt).enumerate() {
        let millis = i64::try_from(index).unwrap() * 1_000 / clock;
        // Not where the rounding of times decides.
        let near = |x: &Range<i64>| (millis - x.start).abs() < 50 || (millis - x.end).abs() < 50;
        if shown.iter().any(near) {
            continue;
        }
        let visible = shown.iter().any(|x| x.contains(&millis));
        let (inside, above) = (most(plain, burnt, 20..23), most(plain, burnt, 0..19));
        assert_eq!(inside > 5.0, visible, "at {millis} ms: {inside}");
        assert!(above < 2.0, "at {millis} ms: {above}");
    }
}

fn title_millis(title: &Title) -> i64 {
    let duration = title.duration().unwrap();
    duration
        .rescale(moosicbox_video_pipeline::models::Rational::MILLISECONDS)
        .unwrap()
        .ticks()
}

#[test]
fn dvd_subtitles_are_drawn() {
    check_subtitles("mkv_mpeg2_telecine_ac3.mkv", false);
}

#[test]
fn forced_dvd_subtitles_are_drawn() {
    check_subtitles("mkv_mpeg2_telecine_ac3.mkv", true);
}

#[test]
fn bluray_subtitles_are_drawn() {
    check_subtitles("mkv_h264_ac3.mkv", false);
}

#[test]
fn forced_bluray_subtitles_are_drawn() {
    check_subtitles("mkv_h264_ac3.mkv", true);
}
