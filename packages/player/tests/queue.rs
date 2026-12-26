#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "local")]
//! Changing the queue while `LocalPlayer` plays it to a simulated device, through the real
//! `PlaybackHandler`: the samples heard say which track and frame they are, so what was
//! played is known to the frame.

use std::{path::PathBuf, sync::Arc, time::Duration};

use atomic_float::AtomicF64;
use moosicbox_audio_pipeline::{
    SinkClock,
    models::{ChannelLayout, SampleFormat, StreamSpec},
    nodes::{ClockedSink, DeviceCapture},
};
use moosicbox_media_models::MediaItem;
use moosicbox_music_models::{AudioFormat, PlaybackQuality, Track, TrackApiSource};
use moosicbox_player::{
    Playback, PlaybackHandler, PlaybackType, PlayerSource,
    local::{AppType, LocalPlayer},
};
use moosicbox_session::models::{PlaybackTarget, RepeatMode};

const RATE: u32 = 44_100;

/// The frames of 10 ms: more than the device plays at once, which may be on its way when
/// the queue is changed.
const PERIOD: usize = 441;

/// The frames of a fade look like runs shorter than this.
const FADED: usize = 10;

/// The frames of track `id`: 0.4 to 0.6 s.
const fn frames_of(id: u16) -> usize {
    17_640 + (id as usize % 5) * 2_205
}

/// Track `id`: a WAV file with 500 times the ID on the left and the frame's number, from
/// 1, on the right. Each is an album of its own.
fn track(id: u16) -> MediaItem {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("queue_track_{id}.wav"));
    if !path.exists() {
        // Written elsewhere first: another test may read it
        let part = path.with_extension(format!(
            "{}.{:?}.part",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&part, wav(id)).unwrap();
        std::fs::rename(&part, &path).unwrap();
    }
    MediaItem::Track(Track {
        id: u64::from(id).into(),
        album_id: u64::from(id).into(),
        duration: frames_of(id) as f64 / f64::from(RATE),
        file: Some(path.to_str().unwrap().to_string()),
        format: Some(AudioFormat::Flac),
        track_source: TrackApiSource::Local,
        ..Track::default()
    })
}

fn wav(id: u16) -> Vec<u8> {
    let len = u32::try_from(frames_of(id) * 4).unwrap();
    let mut wav = vec![];
    wav.extend(b"RIFF");
    wav.extend((36 + len).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    // PCM, stereo
    wav.extend(1u16.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 4).to_le_bytes());
    wav.extend(4u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(len.to_le_bytes());
    for frame in 1..=frames_of(id) {
        wav.extend((id * 500).to_le_bytes());
        wav.extend(u16::try_from(frame).unwrap().to_le_bytes());
    }
    wav
}

fn tracks(ids: &[u16]) -> Vec<MediaItem> {
    ids.iter().copied().map(track).collect()
}

/// Consecutive frames of a track, from its frame `from` (0 is the first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    track: u16,
    from: usize,
    frames: usize,
}

const fn whole(id: u16) -> Run {
    Run {
        track: id,
        from: 0,
        frames: frames_of(id),
    }
}

/// The track a stereo frame is of, and its number in it (from 1; 0 for silence).
fn decoded(frame: &[f32; 2]) -> (u16, usize) {
    let [track, number] = frame.map(|sample| (sample * 32_768.0).round() as u16);
    (track / 500, usize::from(number))
}

/// `runs` without the tracks that were cut because an edit took their place right after
/// they started: the player learns within about 0.1 s (0.2 s on a busy machine) that the
/// device went on to the next track, and until then an edit is one of what follows the track
/// before it. None of them was played for `longest` frames.
fn without_cut(runs: Vec<Run>, longest: usize) -> Vec<Run> {
    runs.into_iter()
        .filter(|run| {
            let cut = run.from == 0 && run.frames < frames_of(run.track);
            assert!(!cut || run.frames < longest, "{run:?} was cut");
            !cut
        })
        .collect()
}

type Devices = Arc<std::sync::Mutex<Vec<(DeviceCapture, SinkClock)>>>;

struct Rig {
    handler: PlaybackHandler,
    player: LocalPlayer,
    /// The devices opened, the current one last.
    devices: Devices,
}

/// What an update of the session says.
#[derive(Default)]
struct Update {
    play: Option<bool>,
    position: Option<u16>,
    seek: Option<f64>,
    items: Option<Vec<MediaItem>>,
}

impl Rig {
    /// Plays the tracks `ids` from the first.
    async fn play(ids: &[u16]) -> Self {
        Self::play_with(ids, |player| player).await
    }

    async fn play_with(ids: &[u16], with: impl FnOnce(LocalPlayer) -> LocalPlayer) -> Self {
        Self::play_on(Duration::ZERO, ids, with).await
    }

    /// Plays on a device that is `latency` behind.
    async fn play_on(
        latency: Duration,
        ids: &[u16],
        with: impl FnOnce(LocalPlayer) -> LocalPlayer,
    ) -> Self {
        let devices = Devices::default();
        let device = {
            let devices = Arc::clone(&devices);
            Arc::new(move |rate: Option<u32>| {
                let sink = ClockedSink::new(
                    StreamSpec::new(
                        rate.unwrap_or(RATE),
                        ChannelLayout::Stereo,
                        SampleFormat::F32,
                    ),
                    Duration::from_millis(100),
                    Duration::from_millis(5),
                )
                .with_latency(latency);
                devices
                    .lock()
                    .unwrap()
                    .push((sink.capture(), sink.sink_clock()));
                Ok(Box::new(sink) as Box<dyn moosicbox_audio_pipeline::Sink>)
            })
        };
        let player = LocalPlayer::new(PlayerSource::Local, Some(PlaybackType::File))
            .await
            .unwrap()
            .with_sink_factory(device);
        let player = with(player);
        player.playback.write().unwrap().replace(Playback::new(
            tracks(ids),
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
        let mut rig = Self {
            handler,
            player,
            devices,
        };
        rig.handler.play_playback(None, None).await.unwrap();
        rig.wait_until("playback started", |rig| !rig.runs().is_empty())
            .await;
        rig
    }

    async fn update(&mut self, update: Update) {
        self.handler
            .update_playback(
                true,
                update.play,
                None,
                None,
                update.position,
                update.seek,
                None,
                update.items,
                None,
                None,
                None,
                None,
                None,
                false,
                None,
            )
            .await
            .unwrap();
    }

    /// Changes the queue to `ids`, the current track now at `position`.
    async fn edit(&mut self, ids: &[u16], position: u16) {
        self.update(Update {
            position: Some(position),
            items: Some(tracks(ids)),
            ..Update::default()
        })
        .await;
    }

    fn device(&self) -> (DeviceCapture, SinkClock) {
        self.devices.lock().unwrap().last().unwrap().clone()
    }

    fn frames_played(&self) -> usize {
        self.device().0.samples().len() / 2
    }

    fn playing(&self) -> bool {
        let playback = self.player.playback.read().unwrap();
        playback.as_ref().unwrap().playing
    }

    fn position(&self) -> u16 {
        self.player
            .playback
            .read()
            .unwrap()
            .as_ref()
            .unwrap()
            .position
    }

    async fn wait_until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..2_000 {
            if done(self) {
                return;
            }
            switchy_async::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "timed out waiting until {what}: playing={} position={} {:?}",
            self.playing(),
            self.position(),
            self.runs()
        );
    }

    /// Waits until the device is at frame `frame` of track `id`.
    async fn wait_for(&self, id: u16, frame: usize) {
        self.wait_until(&format!("track {id} is at {frame}"), |rig| {
            rig.now()
                .is_some_and(|(track, at)| track == id && at >= frame)
        })
        .await;
    }

    /// The track heard last, and how far it was played.
    fn now(&self) -> Option<(u16, usize)> {
        let samples = self.device().0.samples();
        let last = samples.as_chunks::<2>().0.iter().rfind(|x| x[1] != 0.0)?;
        let (track, frame) = decoded(last);
        Some((track, frame))
    }

    async fn wait_for_the_end(&self) {
        self.wait_until("playback ended", |rig| !rig.playing())
            .await;
    }

    /// What was played.
    fn runs(&self) -> Vec<Run> {
        if self.devices.lock().unwrap().is_empty() {
            return vec![];
        }
        self.runs_from(0).0
    }

    /// What was played from device frame `at` on, and the silent frames in between.
    fn runs_from(&self, at: usize) -> (Vec<Run>, usize) {
        let mut runs: Vec<Run> = vec![];
        let (mut silent, mut gaps) = (0, 0);
        for frame in self.device().0.samples().as_chunks::<2>().0.iter().skip(at) {
            let (track, number) = decoded(frame);
            if number == 0 {
                silent += 1;
                continue;
            }
            if !runs.is_empty() {
                gaps += silent;
            }
            silent = 0;
            let from = number - 1;
            match runs.last_mut() {
                Some(run) if run.track == track && run.from + run.frames == from => run.frames += 1,
                _ => runs.push(Run {
                    track,
                    from,
                    frames: 1,
                }),
            }
        }
        // A track broken off for another may fade out first, within 5 ms: the changed
        // samples look like frames all over
        runs.retain(|run| run.frames >= FADED);
        (runs, gaps)
    }

    /// Asserts that `expected` was played, and without a break (unless the machine was too
    /// busy to keep the device supplied).
    fn assert_played(&self, expected: &[Run], what: &str) {
        let (runs, gaps) = self.runs_from(0);
        assert_eq!(runs, expected, "{what}");
        assert!(
            gaps == 0 || self.device().1.stats().underruns > 0,
            "{what}: {gaps} silent frames"
        );
    }

    async fn close(self) {
        if let Some(session) = self.player.current_session() {
            session.close().await;
        }
    }
}

/// Every way of changing what follows the first track of 1, 2, 3, made in its middle and in
/// its last moments (when the device has the start of the old next track already): the
/// first plays to its end, then what the queue says now, without a break.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn an_edited_queue_plays_on_as_it_is_now() {
    // What it is, the queue then, and the first track's position in it
    let edits: [(&str, &[u16], u16); 8] = [
        ("remove next", &[1, 3], 0),
        ("clear", &[1], 0),
        ("insert next", &[1, 4, 2, 3], 0),
        ("reorder", &[1, 3, 2], 0),
        ("move the current track", &[2, 1, 3], 1),
        ("a longer list", &[1, 5, 6, 4], 0),
        ("a shorter list", &[1, 5], 0),
        ("add last", &[1, 2, 3, 4], 0),
    ];
    // The buffered audio covers the last 0.1 s
    for left in [frames_of(1) / 2, 6_000, 3_000, 1_500] {
        futures::future::join_all(edits.map(|(what, ids, position)| async move {
            let what = format!("{what}, {left} frames before the end");
            let mut rig = Rig::play(&[1, 2, 3]).await;
            rig.wait_until("it is time", |rig| {
                rig.now()
                    .is_some_and(|(track, at)| track != 1 || at >= frames_of(1) - left)
            })
            .await;
            rig.edit(ids, position).await;
            // On a busy machine the first track may be over when the edit is made
            let late = rig.runs().len() > 1;
            let in_time = rig
                .now()
                .is_some_and(|(track, at)| track == 1 && at + 4_410 < frames_of(1));
            rig.wait_for_the_end().await;
            let expected: Vec<Run> = ids[usize::from(position)..]
                .iter()
                .copied()
                .map(whole)
                .collect();
            if late {
                assert_eq!(
                    without_cut(rig.runs(), usize::MAX),
                    expected,
                    "{what}, late"
                );
            } else if in_time {
                rig.assert_played(&expected, &what);
            } else {
                // Silence if the new next track takes longer to open than the first plays
                let (runs, gaps) = rig.runs_from(0);
                assert_eq!(runs, expected, "{what}");
                assert!(gaps < 8_820, "{what}: {gaps} silent frames");
            }
            rig.close().await;
        }))
        .await;
    }
}

/// An edit made by someone who still sees the track before the current one as playing (the
/// news takes a while) is about what follows that track: it isn't played again.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn an_edit_from_behind_is_about_what_follows_the_track_before() {
    // The queue then, and the tracks heard after the first, which is over
    let edits: [(&[u16], &[u16]); 4] = [
        // The current track stays next, so it goes on
        (&[1, 2, 4], &[2, 4]),
        (&[1, 3], &[3]),
        (&[1, 4, 2, 3], &[4, 2, 3]),
        (&[1], &[]),
    ];
    futures::future::join_all(edits.map(|(ids, expected)| async move {
        let mut rig = Rig::play(&[1, 2, 3]).await;
        rig.wait_until("the handler went on", |rig| rig.position() == 1)
            .await;
        rig.edit(ids, 0).await;
        rig.wait_for_the_end().await;
        let runs = rig.runs();
        let what = format!("{ids:?}: {runs:?}");
        assert_eq!(runs[0], whole(1), "{what}");
        let played: Vec<Run> = runs
            .iter()
            .skip(1)
            .filter(|run| run.frames == frames_of(run.track))
            .copied()
            .collect();
        let expected: Vec<Run> = expected.iter().copied().map(whole).collect();
        assert_eq!(played, expected, "{what}");
        assert!(runs.iter().skip(1).all(|run| run.track != 1), "{what}");
        rig.close().await;
    }))
    .await;
}

/// Shuffling sends the queue in another order, and in its own again when switched off.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn shuffle_on_and_off_change_what_is_next() {
    let mut rig = Rig::play(&[1, 2, 3, 4]).await;
    rig.wait_for(1, 5_000).await;
    rig.edit(&[1, 3, 4, 2], 0).await;
    rig.wait_for(3, 5_000).await;
    rig.wait_until("the handler is at track 3", |rig| rig.position() == 1)
        .await;
    rig.edit(&[1, 2, 3, 4], 2).await;
    rig.wait_for_the_end().await;
    rig.assert_played(&[whole(1), whole(3), whole(4)], "shuffled");
    rig.close().await;
}

/// Repeating plays on without a break, and stops doing so when switched off.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn repeating_is_gapless() {
    let rig = Rig::play(&[1, 2]).await;
    rig.wait_for(1, 5_000).await;
    rig.handler.set_repeat(RepeatMode::All);
    rig.wait_until("the queue started over", |rig| rig.runs().len() >= 3)
        .await;
    rig.wait_until("the handler followed", |rig| rig.position() == 0)
        .await;
    rig.handler.set_repeat(RepeatMode::One);
    rig.wait_until("the track repeated twice", |rig| rig.runs().len() >= 5)
        .await;
    // Of the third time, which the handler may not have noticed yet
    rig.wait_for(1, 9_000).await;
    rig.handler.set_repeat(RepeatMode::Off);
    rig.wait_for_the_end().await;
    rig.assert_played(
        &[whole(1), whole(2), whole(1), whole(1), whole(1), whole(2)],
        "repeated",
    );
    rig.close().await;
}

/// The queue, the list that replaces it, the position gone to, and what plays then.
type Jump = (&'static [u16], Option<&'static [u16]>, u16, &'static [u16]);

/// Going to another entry plays it at once: nothing of the old track is heard again, and
/// the lists the entry was in may differ in length.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_jump_plays_only_the_new_track() {
    let jumps: [Jump; 4] = [
        (&[1, 2, 3], None, 2, &[3]),
        // Another list, longer and shorter than the one playing
        (&[1, 2], Some(&[5, 6, 7, 8]), 2, &[7, 8]),
        (&[1, 2, 3, 4], Some(&[5, 6]), 1, &[6]),
        // The same track again elsewhere is another entry
        (&[1, 2, 1], None, 2, &[1]),
    ];
    for (before, list, position, expected) in jumps {
        let mut rig = Rig::play(before).await;
        rig.wait_for(1, 7_000).await;
        rig.update(Update {
            play: Some(true),
            position: Some(position),
            seek: Some(0.0),
            items: list.map(tracks),
        })
        .await;
        rig.wait_until("the jump is heard", |rig| rig.runs().len() > 1)
            .await;
        rig.wait_for_the_end().await;
        let runs = rig.runs();
        let what = format!("{before:?} to {position} of {list:?}: {runs:?}");
        assert_eq!((runs[0].track, runs[0].from), (1, 0), "{what}");
        assert!(runs[0].frames < frames_of(1), "{what}");
        let expected: Vec<Run> = expected.iter().copied().map(whole).collect();
        assert_eq!(runs[1..], expected, "{what}");
        rig.close().await;
    }
}

/// Clicks on a longer list than the one the session was started with, one after another.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn clicks_after_a_longer_list_replaced_a_shorter_one_play() {
    let mut rig = Rig::play(&[1, 2]).await;
    rig.wait_for(1, 3_000).await;
    rig.edit(&[1, 2, 3, 4, 5, 6], 0).await;
    for position in [5, 3, 0, 4] {
        rig.update(Update {
            play: Some(true),
            position: Some(position),
            seek: Some(0.0),
            ..Update::default()
        })
        .await;
        rig.wait_for(position + 1, 2_000).await;
    }
    rig.wait_for_the_end().await;
    assert!(rig.runs().ends_with(&[whole(5), whole(6)]));
    rig.close().await;
}

/// The end of the queue frees the device, and playing again opens it again. A queue
/// cleared while it plays can still be paused.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_end_of_the_queue_frees_the_device() {
    let mut rig = Rig::play(&[1, 2]).await;
    rig.wait_for(1, 5_000).await;
    rig.edit(&[1], 0).await;
    rig.handler.pause(None).await.unwrap();
    switchy_async::time::sleep(Duration::from_millis(50)).await;
    let (_, clock) = rig.device();
    let held = clock.consumed_frames();
    switchy_async::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(clock.consumed_frames(), held, "paused");
    rig.handler.resume(None).await.unwrap();
    rig.wait_for_the_end().await;
    rig.wait_until("the device is free", |rig| rig.device().1.is_closed())
        .await;
    assert!(rig.player.current_session().is_none());
    // (The fades of the pause change its samples)
    let last = rig.runs().pop().unwrap();
    assert_eq!((last.track, last.from + last.frames), (1, frames_of(1)));

    rig.update(Update {
        play: Some(true),
        position: Some(0),
        ..Update::default()
    })
    .await;
    rig.wait_until("another device is open", |rig| {
        rig.devices.lock().unwrap().len() == 2
    })
    .await;
    rig.wait_for_the_end().await;
    rig.assert_played(&[whole(1)], "played again");
    rig.close().await;
}

/// The end of the queue is heard on a device that plays what it takes much later: it isn't
/// closed before.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_end_of_the_queue_is_heard_on_a_slow_device() {
    let rig = Rig::play_on(Duration::from_millis(700), &[1, 2], |player| player).await;
    rig.wait_until("the device is free", |rig| rig.device().1.is_closed())
        .await;
    rig.assert_played(&[whole(1), whole(2)], "0.7 s behind");
}

/// What the clients were told about [`an_emptied_queue_stops`].
static STOPPED: std::sync::Mutex<Vec<Option<bool>>> = std::sync::Mutex::new(vec![]);

/// Emptying the queue stops playback, and the clients learn that it did.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn an_emptied_queue_stops() {
    const SESSION: u64 = 77;
    let mut rig = Rig::play(&[1, 2]).await;
    rig.wait_for(1, 5_000).await;
    if let Some(playback) = rig.player.playback.write().unwrap().as_mut() {
        playback.session_id = SESSION;
        playback.playback_target = Some(PlaybackTarget::AudioZone { audio_zone_id: 1 });
    }
    moosicbox_player::on_playback_event(|update, _| {
        if update.session_id == SESSION && update.playing.is_some() {
            STOPPED.lock().unwrap().push(update.playing);
        }
    });
    rig.edit(&[], 0).await;
    let at = rig.frames_played();
    assert!(!rig.playing());
    assert_eq!(*STOPPED.lock().unwrap(), [Some(false)]);
    switchy_async::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(rig.runs_from(at + PERIOD).0, []);
    rig.close().await;
}

/// The crossfade in the profile's config file is applied.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_profiles_crossfade_is_applied() {
    let config = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("queue_config");
    let profile = config.join("server/profiles/master");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(
        profile.join("config.json5"),
        "{ playback: { crossfadeDuration: 0.1 } }",
    )
    .unwrap();
    moosicbox_config::file::set_config_home_dir(config);

    let rig = Rig::play_with(&[1, 2], |player| {
        player.with_profile_config(AppType::Server)
    })
    .await;
    rig.wait_for_the_end().await;
    // The last 0.1 s of the first track, up to a whole decoded block, is mixed into the
    // start of the second
    let runs = rig.runs();
    assert_eq!((runs[0].track, runs[0].from), (1, 0));
    let overlap = runs[runs.len() - 1].from;
    assert!((4_410..4_410 + 1_200).contains(&overlap), "{overlap}");
    // The first frames of the mix are as good as the first track's own
    let alone = frames_of(1) - overlap;
    assert!((alone..alone + 100).contains(&runs[0].frames), "{runs:?}");
    assert_eq!(
        runs[runs.len() - 1],
        Run {
            track: 2,
            from: overlap,
            frames: frames_of(2) - overlap
        }
    );
    let (capture, clock) = rig.device();
    let samples = capture.samples();
    let heard = samples.as_chunks::<2>().0;
    let is_heard = |frame: &[f32; 2]| *frame != [0.0, 0.0];
    let first = heard.iter().position(is_heard).unwrap();
    let last = heard.iter().rposition(is_heard).unwrap();
    if clock.stats().underruns == 0 {
        assert_eq!(last + 1 - first, frames_of(1) + frames_of(2) - overlap);
    }
    rig.close().await;
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % bound
    }
}

/// Any edits at any moment: nothing taken out is heard after its edit, no track that stays
/// is cut or repeated, and in the end the last queue plays in order.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn random_edits_play_the_queue_as_it_is() {
    futures::future::join_all((0..6).map(random_edits)).await;
}

async fn random_edits(seed: u64) {
    let mut rng = Lcg(seed);
    let mut next_id = 4;
    let mut queue = vec![1, 2, 3];
    let mut rig = Rig::play(&queue).await;
    for _ in 0..10 {
        let pause = u64::try_from(rng.next(450)).unwrap();
        switchy_async::time::sleep(Duration::from_millis(pause)).await;
        let position = usize::from(rig.position());
        let before = queue.clone();
        // What was played may go, what follows is mixed up, and some of it goes
        let gone = rng.next(position + 1);
        queue.drain(..gone);
        let current = position - gone;
        for at in current + 1..queue.len() {
            let with = at + rng.next(queue.len() - at);
            queue.swap(at, with);
        }
        let kept = current + 1 + rng.next(queue.len() - current);
        queue.truncate(kept);
        // At least 0.8 s more, so it doesn't end before the next edit
        for _ in 0..2 + rng.next(2) {
            let at = current + 1 + rng.next(queue.len() - current);
            queue.insert(at, next_id);
            next_id += 1;
        }
        rig.edit(&queue, u16::try_from(current).unwrap()).await;
        let at = rig.frames_played();
        switchy_async::time::sleep(Duration::from_millis(20)).await;
        let after = rig.runs_from(at + PERIOD).0;
        assert!(
            after
                .iter()
                .all(|run| queue[current..].contains(&run.track)),
            "seed {seed}: {before:?} at {position} became {queue:?} at {current}: {after:?}"
        );
    }
    let position = usize::from(rig.position());
    rig.wait_for_the_end().await;
    let runs = without_cut(rig.runs(), 8_820);
    let last: Vec<Run> = queue[position..].iter().copied().map(whole).collect();
    assert!(
        runs.ends_with(&last),
        "seed {seed}: {runs:?}, not {last:?} last"
    );
    let mut played: Vec<u16> = runs.iter().map(|run| run.track).collect();
    played.sort_unstable();
    played.dedup();
    assert_eq!(
        played.len(),
        runs.len(),
        "seed {seed}: repeated, or broken off and taken up: {runs:?}"
    );
    rig.close().await;
}
