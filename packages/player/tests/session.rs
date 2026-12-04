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
use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality, Track, TrackApiSource};
use moosicbox_player::{Playback, PlaybackHandler, PlaybackType, PlayerSource, local::LocalPlayer};

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_pipeline/test_fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn track(id: u64, name: &str, duration: f64) -> Track {
    Track {
        id: id.into(),
        title: name.to_string(),
        duration,
        file: Some(fixture(name)),
        format: Some(AudioFormat::Flac),
        track_source: TrackApiSource::Local,
        api_source: ApiSource::library(),
        ..Track::default()
    }
}

/// The file's audio, decoded on its own (left channel).
fn decoded(name: &str) -> Vec<f32> {
    let mut chain = Chain::new(SymphoniaDemuxer::open(fixture(name)).unwrap());
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    captured.take_interleaved().into_iter().step_by(2).collect()
}

struct Rig {
    handler: PlaybackHandler,
    player: LocalPlayer,
    capture: Arc<std::sync::Mutex<Option<(DeviceCapture, SinkClock)>>>,
}

async fn rig(tracks: Vec<Track>) -> Rig {
    rig_labelled(tracks, None).await
}

/// A rig whose pipelines are listed as `label`, if given.
async fn rig_labelled(tracks: Vec<Track>, label: Option<&str>) -> Rig {
    let capture = Arc::new(std::sync::Mutex::new(None));
    let device = {
        let capture = Arc::clone(&capture);
        Arc::new(move || {
            let sink = ClockedSink::new(
                StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::F32),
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
        tracks,
        Some(0),
        AtomicF64::new(1.0),
        PlaybackQuality {
            format: AudioFormat::Source,
        },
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
    }
}

impl Rig {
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
    let mut rig = rig(vec![track(1, "chirp_s24_96000_stereo.flac", 1.0)]).await;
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
    if let Some(session) = rig.player.current_session() {
        session.close().await;
    }
}

/// The best normalized correlation of `a` against `b` shifted by up to `max_lag` samples.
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
        .quality = PlaybackQuality {
        format: AudioFormat::Mp3,
    };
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
