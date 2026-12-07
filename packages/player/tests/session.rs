#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "local", feature = "format-flac"))]
//! `LocalPlayer` on a playback session (spec/audio-pipeline Phase 9.5), played to a
//! simulated device through the real `PlaybackHandler`: a gapless album, instant seek,
//! pause and resume in place, and volume.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use atomic_float::AtomicF64;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{
    Chain, SinkClock,
    models::{ChannelLayout, PortKind, SampleFormat, StreamSpec},
    nodes::{CaptureSink, ClockedSink, DeviceCapture},
};
use moosicbox_media_models::MediaItem;
use moosicbox_music_api::models::MediaQualityRequest;
use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality, Track, TrackApiSource};
use moosicbox_player::{Playback, PlaybackHandler, PlaybackType, PlayerSource, local::LocalPlayer};

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_pipeline/test_fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// The library format of the fixture `name` (the WAV fixtures play as files either way).
fn format_of(name: &str) -> AudioFormat {
    match name.rsplit_once('.') {
        #[cfg(feature = "format-mp3")]
        Some((_, "mp3")) => AudioFormat::Mp3,
        _ => AudioFormat::Flac,
    }
}

fn track(id: u64, name: &str, duration: f64) -> Track {
    Track {
        id: id.into(),
        title: name.to_string(),
        duration,
        file: Some(fixture(name)),
        format: Some(format_of(name)),
        track_source: TrackApiSource::Local,
        api_source: ApiSource::library(),
        ..Track::default()
    }
}

/// The file's audio, decoded on its own (left channel).
fn decoded(name: &str) -> Vec<f32> {
    decoded_interleaved(name).into_iter().step_by(2).collect()
}

/// The file's stereo audio, decoded on its own, interleaved.
fn decoded_interleaved(name: &str) -> Vec<f32> {
    let mut chain = Chain::new(SymphoniaDemuxer::open(fixture(name)).unwrap());
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    captured.take_interleaved()
}

struct Rig {
    handler: PlaybackHandler,
    player: LocalPlayer,
    capture: Arc<std::sync::Mutex<Option<(DeviceCapture, SinkClock)>>>,
    /// The rate the device was opened at, each time.
    opened: Arc<std::sync::Mutex<Vec<u32>>>,
}

async fn rig(tracks: Vec<Track>) -> Rig {
    rig_labelled(tracks, None).await
}

/// A rig whose pipelines are listed as `label`, if given.
async fn rig_labelled(tracks: Vec<Track>, label: Option<&str>) -> Rig {
    let capture = Arc::new(std::sync::Mutex::new(None));
    let opened = Arc::new(std::sync::Mutex::new(vec![]));
    // A device playing any rate it is asked for, 44.1 kHz by default.
    let device = {
        let capture = Arc::clone(&capture);
        let opened = Arc::clone(&opened);
        Arc::new(move |rate: Option<u32>| {
            let rate = rate.unwrap_or(44_100);
            opened.lock().unwrap().push(rate);
            let sink = ClockedSink::new(
                StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::F32),
                Duration::from_millis(100),
                Duration::from_millis(5),
            );
            capture
                .lock()
                .unwrap()
                .replace((sink.capture(), sink.sink_clock()));
            Ok(Box::new(sink) as Box<dyn moosicbox_audio_pipeline::Sink>)
        })
    };
    let player = LocalPlayer::new(PlayerSource::Local, Some(PlaybackType::File))
        .await
        .unwrap()
        .with_sink_factory(device);
    let player = match label {
        Some(label) => player.with_pipeline_label(label),
        None => player,
    };
    player.playback.write().unwrap().replace(Playback::new(
        tracks.into_iter().map(MediaItem::Track).collect(),
        Some(0),
        AtomicF64::new(1.0),
        PlaybackQuality::new(AudioFormat::Source),
        1,
        "master".to_string(),
        None,
    ));
    let handler = PlaybackHandler::new(player.clone()).with_playback(player.playback.clone());
    player
        .playback_handler
        .write()
        .unwrap()
        .replace(handler.clone());
    Rig {
        handler,
        player,
        capture,
        opened,
    }
}

impl Rig {
    fn opened(&self) -> Vec<u32> {
        self.opened.lock().unwrap().clone()
    }

    fn device(&self) -> (DeviceCapture, SinkClock) {
        self.capture
            .lock()
            .unwrap()
            .clone()
            .expect("the session opened its device")
    }

    fn playing(&self) -> bool {
        self.player
            .playback
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|playback| playback.playing)
    }

    fn state(&self) -> (u16, f64) {
        let binding = self.player.playback.read().unwrap();
        let playback = binding.as_ref().unwrap();
        (playback.position, playback.progress)
    }

    async fn wait_until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..400 {
            if done(self) {
                return;
            }
            switchy_async::time::sleep(Duration::from_millis(25)).await;
        }
        let clock = self
            .capture
            .lock()
            .unwrap()
            .clone()
            .map(|(capture, clock)| {
                (
                    capture.samples().len(),
                    clock.stats(),
                    clock.consumed_frames(),
                )
            });
        panic!(
            "timed out waiting until {what}: playing={} state={:?} device={clock:?}",
            self.playing(),
            self.state()
        );
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn an_album_plays_gaplessly_through_the_playback_handler() {
    let mut rig = rig(vec![
        track(1, "gapless_same_a_44100.flac", 1.5),
        track(2, "gapless_same_b_44100.flac", 1.5),
    ])
    .await;
    rig.handler.play_playback(None, None).await.unwrap();
    rig.wait_until("playback started", Rig::playing).await;
    rig.wait_until("the album finished", |rig| !rig.playing())
        .await;
    assert_eq!(rig.state().0, 1, "the handler moved on to the second track");

    // What the device played is the two files back to back, sample for sample.
    let (capture, clock) = rig.device();
    let left: Vec<f32> = capture.samples().into_iter().step_by(2).collect();
    let first = left.iter().position(|s| *s != 0.0).unwrap();
    let expected: Vec<f32> = decoded("gapless_same_a_44100.flac")
        .into_iter()
        .chain(decoded("gapless_same_b_44100.flac"))
        .collect();
    let first_expected = expected.iter().position(|s| *s != 0.0).unwrap();
    let played = &left[first..first + expected.len() - first_expected];
    assert!(
        played == &expected[first_expected..],
        "the album did not play as one unbroken stream"
    );
    assert_eq!(clock.stats().underruns, 0);
    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_device_opens_at_the_rate_of_the_track_played() {
    let at_rate = |id, name, duration, rate| Track {
        sample_rate: Some(rate),
        ..track(id, name, duration)
    };
    let hi_res = at_rate(1, "chirp_s24_96000_stereo.flac", 1.0, 96_000);
    let mut rig = rig(vec![hi_res]).await;
    rig.handler.play_playback(None, None).await.unwrap();
    rig.wait_until("playback started", Rig::playing).await;
    rig.wait_until("the track finished", |rig| !rig.playing())
        .await;
    assert_eq!(rig.opened(), [96_000]);

    // Played at its own rate, it is the file's audio sample for sample: not resampled.
    let (capture, _) = rig.device();
    let left: Vec<f32> = capture.samples().into_iter().step_by(2).collect();
    let expected = decoded("chirp_s24_96000_stereo.flac");
    let first = left.iter().position(|s| *s != 0.0).unwrap();
    let first_expected = expected.iter().position(|s| *s != 0.0).unwrap();
    assert!(
        left[first..first + expected.len() - first_expected] == expected[first_expected..],
        "the 96 kHz track was resampled"
    );

    // A 44.1 kHz track played next reopens the device at its rate.
    rig.handler
        .play_items(
            1,
            "master".to_string(),
            vec![MediaItem::Track(at_rate(
                2,
                "sine_s16_44100_stereo.flac",
                2.0,
                44_100,
            ))],
            Some(0),
            None,
            None,
            PlaybackQuality::new(AudioFormat::Source),
            MediaQualityRequest::default(),
            None,
            None,
        )
        .await
        .unwrap();
    rig.wait_until("playback started", |rig| rig.state().1 > 0.1)
        .await;
    assert_eq!(rig.opened(), [96_000, 44_100]);
    rig.handler.stop(None).await.unwrap();
    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
}

/// The buffering reports of the session played to zone 42.
static BUFFERING: std::sync::Mutex<Vec<bool>> = std::sync::Mutex::new(vec![]);

fn record_buffering(update: &moosicbox_session::models::UpdateSession, _: &Playback) {
    let zone = moosicbox_session::models::PlaybackTarget::AudioZone { audio_zone_id: 42 };
    if update.playback_target == zone
        && let Some(buffering) = update.buffering
    {
        BUFFERING.lock().unwrap().push(buffering);
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_player_reports_waiting_for_a_track_until_it_is_heard() {
    moosicbox_player::on_playback_event(record_buffering);
    let mut rig = rig(vec![track(1, "chirp_s24_96000_stereo.flac", 1.0)]).await;
    if let Some(playback) = rig.player.playback.write().unwrap().as_mut() {
        playback.playback_target =
            Some(moosicbox_session::models::PlaybackTarget::AudioZone { audio_zone_id: 42 });
    }
    rig.handler.play_playback(None, None).await.unwrap();
    rig.wait_until("playback started", |rig| rig.state().1 > 0.1)
        .await;

    let reports = BUFFERING.lock().unwrap().clone();
    assert_eq!(
        reports.get(..2),
        Some([true, false].as_slice()),
        "loading until the device played the track, then not"
    );
    // The device can run dry under load; every report is a change
    assert!(
        reports.windows(2).all(|pair| pair[0] != pair[1]),
        "{reports:?}"
    );

    rig.wait_until("the track finished", |rig| !rig.playing())
        .await;
    assert_eq!(
        BUFFERING.lock().unwrap().last(),
        Some(&false),
        "a finished track isn't waiting for audio"
    );
    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn seek_pause_resume_and_volume_act_on_the_playing_session() {
    let hi_res = Track {
        sample_rate: Some(96_000),
        ..track(1, "chirp_s24_96000_stereo.flac", 1.0)
    };
    let mut rig = rig(vec![hi_res]).await;
    rig.handler.play_playback(None, None).await.unwrap();
    rig.wait_until("playback started", |rig| rig.state().1 > 0.1)
        .await;

    // Seek: heard at once, and progress follows from there.
    rig.handler.seek(0.6, None).await.unwrap();
    rig.wait_until("progress past the seek", |rig| rig.state().1 >= 0.6)
        .await;

    // Pause: the device stops consuming and holds its place.
    rig.handler.pause(None).await.unwrap();
    switchy_async::time::sleep(Duration::from_millis(100)).await;
    let (_, clock) = rig.device();
    let held = clock.consumed_frames();
    let position = rig.state().1;
    switchy_async::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        clock.consumed_frames(),
        held,
        "a paused session consumed audio"
    );

    // Resume: from the exact frame (no restart, no reopen of the device).
    rig.handler.resume(None).await.unwrap();
    rig.wait_until("playback continued", |rig| rig.state().1 > position)
        .await;
    assert!(clock.consumed_frames() > held);

    // Volume: applied on the device clock.
    rig.player
        .playback
        .read()
        .unwrap()
        .as_ref()
        .unwrap()
        .volume
        .store(0.25, Ordering::SeqCst);
    rig.handler.after_update_playback().await.unwrap();
    assert!((clock.volume() - 0.25).abs() < f32::EPSILON);

    rig.wait_until("the track finished", |rig| !rig.playing())
        .await;
    assert_eq!(
        rig.opened(),
        [96_000],
        "seeking, pausing or resuming reopened the device"
    );
    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
}

/// The best normalized correlation of `a` against `b` shifted by up to `max_lag` samples.
#[cfg(feature = "encoder-mp3")]
fn best_correlation(a: &[f32], b: &[f32], max_lag: usize) -> f64 {
    let mut best = 0.0f64;
    for lag in 0..max_lag {
        let len = a.len().min(b.len().saturating_sub(lag));
        if len < 1_000 {
            break;
        }
        let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
        for i in 0..len {
            let (x, y) = (f64::from(a[i]), f64::from(b[i + lag]));
            dot += x * y;
            na += x * x;
            nb += y * y;
        }
        if na > 0.0 && nb > 0.0 {
            best = best.max(dot / (na.sqrt() * nb.sqrt()));
        }
    }
    best
}

#[cfg(feature = "encoder-mp3")]
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_lossless_file_plays_at_a_compressed_quality_and_seeks() {
    let mut rig = rig(vec![track(1, "sine_s16_44100_stereo.flac", 2.0)]).await;
    rig.player
        .playback
        .write()
        .unwrap()
        .as_mut()
        .unwrap()
        .quality = PlaybackQuality::new(AudioFormat::Mp3);
    rig.handler.play_playback(None, None).await.unwrap();
    rig.wait_until("playback started", |rig| rig.state().1 > 0.2)
        .await;
    // Seekable although the audio is encoded and decoded again on the way.
    rig.handler.seek(1.0, None).await.unwrap();
    rig.wait_until("progress past the seek", |rig| rig.state().1 >= 1.0)
        .await;
    rig.wait_until("the track finished", |rig| !rig.playing())
        .await;

    // It is the source's audio, through MP3: it correlates with the decoded source.
    let (capture, _) = rig.device();
    let played: Vec<f32> = capture
        .samples()
        .into_iter()
        .step_by(2)
        .skip_while(|sample| *sample == 0.0)
        // Before the seek (at 0.2 s or later): one continuous run of the source.
        .take(6_000)
        .collect();
    let source = decoded("sine_s16_44100_stereo.flac");
    let correlation = best_correlation(&played, &source, 4_000);
    assert!(correlation > 0.9, "correlation {correlation}");
    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_playing_pipeline_is_listed_by_session_and_can_be_monitored() {
    use moosicbox_audio_pipeline::{
        Monitor, MonitorOptions, PipelineRegistry, models::MonitorMessage,
    };
    use moosicbox_player::Player as _;

    let label = moosicbox_player::local::session_pipeline_label(7);
    let mut rig = rig_labelled(
        vec![track(1, "chirp_s24_96000_stereo.flac", 1.0)],
        Some(&label),
    )
    .await;
    assert!(rig.player.pipeline().is_none(), "nothing plays yet");

    rig.handler.play_playback(None, None).await.unwrap();
    rig.wait_until("playback started", |rig| rig.state().1 > 0.1)
        .await;

    let handle = rig.player.pipeline().expect("the playing pipeline");
    let id = handle.live_id().expect("listed among the live pipelines");
    assert!(
        PipelineRegistry::global()
            .list()
            .iter()
            .any(|x| x.id == id && x.label == label),
        "listed as {label}"
    );

    let mut monitor = Monitor::new(&handle, MonitorOptions::default());
    drop(handle);
    let spectrum = loop {
        match monitor.next().await {
            Some(MonitorMessage::Monitor(frame)) => break frame.spectrum,
            Some(_) => {}
            None => panic!("the pipeline closed before a frame was measured"),
        }
    };
    assert_eq!(spectrum.len(), MonitorOptions::default().bands);
    assert!(spectrum.iter().any(|band| *band > 0.0), "{spectrum:?}");

    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
}

/// Plays `tracks` to the end (from `start`, if given) and returns what the device played,
/// interleaved.
async fn played_to_the_end(tracks: Vec<Track>, start: Option<f64>) -> Vec<f32> {
    let mut rig = rig(tracks).await;
    rig.handler.play_playback(start, None).await.unwrap();
    rig.wait_until("playback started", Rig::playing).await;
    rig.wait_until("the track finished", |rig| !rig.playing())
        .await;
    let (capture, _) = rig.device();
    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
    capture.samples()
}

/// A track's first 32 stereo frames (interleaved): enough to find where it starts in what
/// a device played.
const OPENING: usize = 64;

/// How many of the interleaved stereo frames of `expected` `played` holds in order from its
/// start. Silent frames the device inserted when it ran dry are skipped: an underrun on a
/// loaded machine delays audio, it loses none.
fn frames_in_order(played: &[f32], expected: &[f32]) -> usize {
    let mut played = played.as_chunks::<2>().0.iter();
    expected
        .as_chunks::<2>()
        .0
        .iter()
        .take_while(|frame| {
            played
                .find(|played| **played != [0.0, 0.0] || **frame == [0.0, 0.0])
                .is_some_and(|played| played == *frame)
        })
        .count()
}

/// Asserts `played` holds the first `frames` stereo frames of `expected` in order, from
/// the very first; returns where they start.
fn assert_plays_from_the_start(
    played: &[f32],
    expected: &[f32],
    frames: usize,
    what: &str,
) -> usize {
    let first = [expected[0], expected[1]];
    let start = (0..played.len() / 2)
        .map(|frame| frame * 2)
        .filter(|at| played[*at..*at + 2] == first)
        .find(|at| frames_in_order(&played[*at..], &expected[..OPENING]) == OPENING / 2)
        .unwrap_or_else(|| panic!("{what}: the device never played the first frames"));
    let matched = frames_in_order(&played[start..], &expected[..frames * 2]);
    assert_eq!(
        matched, frames,
        "{what}: the device played {matched} of the first {frames} frames before diverging"
    );
    start
}

/// Asserts the device played the whole of stereo `name`, from its first decoded frame to
/// its last, in order and with nothing missing.
fn assert_played_whole(played: &[f32], name: &str) {
    let expected = decoded_interleaved(name);
    assert_plays_from_the_start(played, &expected, expected.len() / 2, name);
}

/// Issue #40: playback skipped the first few milliseconds of a track. The device must
/// play the very first decoded frames, with no fade-in, both from a plain start and from
/// an explicit start at zero.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_track_plays_from_its_first_sample() {
    // The chirp's right channel starts at full level (0.4 cos 0), so a lost or faded
    // start cannot hide in near-silence.
    let wav = "chirp_s16_44100_stereo.wav";
    let expected = decoded_interleaved(wav);
    assert!((expected[1] - 0.4).abs() < 0.001, "{}", expected[1]);

    let mut names = vec![wav, "sine_s16_44100_stereo.flac"];
    if cfg!(feature = "decoder-mp3") {
        names.push("sine_44100_stereo_cbr320.mp3");
    }
    for name in names {
        for start in [None, Some(0.0)] {
            let played = played_to_the_end(vec![track(1, name, 2.0)], start).await;
            assert_played_whole(&played, name);
        }
    }
}

/// Issue #40: seeking back to the start plays the first frames again.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn seeking_to_zero_plays_from_the_first_sample() {
    let name = "chirp_s16_44100_stereo.wav";
    let mut rig = rig(vec![track(1, name, 2.0)]).await;
    rig.handler.play_playback(None, None).await.unwrap();
    rig.wait_until("past half a second", |rig| rig.state().1 > 0.5)
        .await;
    rig.handler.seek(0.0, None).await.unwrap();
    rig.wait_until("the track finished", |rig| !rig.playing())
        .await;

    let (capture, _) = rig.device();
    let played = capture.samples();
    let expected = decoded_interleaved(name);
    // The first half second, then the whole track again from its first frame.
    let first = assert_plays_from_the_start(&played, &expected, 22_050, "the first play") + OPENING;
    assert_played_whole(&played[first..], name);
    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
}

/// Issue #40: a paused device fades out and a resumed one fades in, but audio started over
/// from a pause (seeking to zero, or playing again from zero) starts at full level from
/// its first sample. Repeated, since the restart races the device's period.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn starting_over_from_a_pause_plays_the_first_sample() {
    let name = "chirp_s16_44100_stereo.wav";
    let expected = decoded_interleaved(name);
    let mut rig = rig(vec![track(1, name, 2.0)]).await;
    rig.handler.play_playback(None, None).await.unwrap();
    rig.wait_until("past half a second", |rig| rig.state().1 > 0.5)
        .await;
    let (capture, _) = rig.device();

    for attempt in 0..6 {
        rig.handler.pause(None).await.unwrap();
        switchy_async::time::sleep(Duration::from_millis(30 + attempt * 20)).await;
        let before = capture.samples().len();
        if attempt == 0 {
            rig.handler.seek(0.0, None).await.unwrap();
            rig.handler.resume(None).await.unwrap();
        } else {
            rig.handler.play_playback(Some(0.0), None).await.unwrap();
        }
        // The device's own output, not the reported progress: a progress report from
        // before a seek can arrive after it.
        rig.wait_until("played over half a second more", |rig| {
            rig.device().0.samples().len() > before + 2 * 30_000
        })
        .await;
        assert_plays_from_the_start(
            &capture.samples()[before..],
            &expected,
            22_050,
            &format!("starting over from a pause, attempt {attempt}"),
        );
    }
    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
}

/// Issue #136: playback ended early after a fresh scan. The player must play a track to
/// the end of its audio whatever duration the library recorded for it.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_track_plays_to_its_end_whatever_duration_the_library_states() {
    let mut names = vec!["sine_s16_44100_stereo.flac"];
    if cfg!(feature = "decoder-mp3") {
        names.push("sine_44100_stereo_vbr.mp3");
    }
    for name in names {
        // The files are 2 s long; the library says half a second.
        let played = played_to_the_end(vec![track(1, name, 0.5)], None).await;
        assert_played_whole(&played, name);
    }
}
