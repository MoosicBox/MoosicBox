//! Playback on a renderer over HTTP.

#![allow(clippy::significant_drop_tightening)]

use std::{
    future::Future,
    sync::{LazyLock, Mutex, atomic::AtomicU64},
};

use moosicbox_music_api::MusicApi;
use moosicbox_music_models::{ApiSource, Track};
use moosicbox_player::{on_playback_error, on_playback_event};
use moosicbox_session::models::PlaybackTarget;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_tcp::{GenericTcpListener as _, TcpListener};

use super::*;
use crate::{
    mock::{Describing, Ending, MockRenderer, Pausing, Presence, Profile, State, Times},
    renderer::lock,
};

struct NoMusicApis;

impl SourceToMusicApi for NoMusicApis {
    fn get(&self, _source: &ApiSource) -> Option<Arc<Box<dyn MusicApi>>> {
        None
    }
}

/// What the listeners were told, by session: every test has its own.
#[derive(Debug, Clone)]
enum Told {
    Update(Box<UpdateSession>),
    Error(String),
}

static SESSIONS: AtomicU64 = AtomicU64::new(1);

static TOLD: LazyLock<Mutex<Vec<(u64, Told)>>> = LazyLock::new(|| {
    on_playback_event(|update, _| {
        lock(&TOLD).push((update.session_id, Told::Update(Box::new(update.clone()))));
    });
    on_playback_error(|playback, error| {
        lock(&TOLD).push((playback.session_id, Told::Error(error.to_string())));
    });
    Mutex::new(vec![])
});

/// Runs a test in real time, as the renderer does, also on the simulated runtime.
fn run<F: Future>(test: F) -> F::Output {
    let io = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    #[cfg(feature = "simulator")]
    let output = {
        let _in_io = io.enter();
        switchy_async::time::simulator::with_real_time(|| {
            switchy_async::runtime::Builder::new()
                .build()
                .unwrap()
                .block_on(test)
        })
    };
    #[cfg(not(feature = "simulator"))]
    let output = io.block_on(test);
    output
}

fn track(id: u64, duration: f64) -> MediaItem {
    MediaItem::Track(Track {
        id: id.into(),
        number: 1,
        title: format!("Track {id}"),
        duration,
        ..Track::default()
    })
}

fn source(host: &str) -> PlayerSource {
    PlayerSource::Remote {
        host: host.to_string(),
        query: None,
        headers: None,
    }
}

/// Starts a server that requires sign-in, which `token` does. Returns its address.
async fn signing_server(token: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    switchy_async::task::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = String::new();
            let mut buffer = [0; 1024];
            let (head, body) = loop {
                let count = socket.read(&mut buffer).await.unwrap();
                request.push_str(std::str::from_utf8(&buffer[..count]).unwrap());
                let Some((head, body)) = request.split_once("\r\n\r\n") else {
                    continue;
                };
                let head = head.to_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |length| length.parse().unwrap());
                if body.len() == length {
                    break (head, body);
                }
            };

            let is_asked = head.starts_with("post /auth/media-urls ");
            let is_signed_in = head.contains(&format!("authorization: {token}"));
            let (status, body) = if is_asked && is_signed_in {
                ("200 OK", body.replace(r#""]"#, r#"&mediaToken=signed"]"#))
            } else {
                ("401 Unauthorized", String::new())
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    address
}

#[test_log::test]
fn the_renderer_gets_an_address_that_the_server_signed() {
    run(async {
        for (token, signed) in [("mine", true), ("wrong", false)] {
            let mut setup = Setup::new(long(Profile::default())).await;
            let changed = setup.player.change_source(&PlayerSource::Remote {
                host: signing_server("mine").await,
                query: None,
                headers: Some([("Authorization".to_string(), token.to_string())].into()),
            });
            assert!(changed);
            setup.play(1).await;
            setup
                .until_renderer("a track", |state| state.media_uri.is_some())
                .await;

            // It plays either way: a server may not need it
            assert_eq!(setup.loaded(), ["1"]);
            let uri = setup.renderer.state().media_uri.clone().unwrap();
            assert_eq!(uri.contains("mediaToken=signed"), signed, "{uri}");
            assert!(!uri.contains(token), "{uri}");
        }
    });
}

/// A player on a renderer.
struct Setup {
    renderer: MockRenderer,
    player: UpnpPlayer,
    handler: PlaybackHandler,
    session_id: u64,
    length: f64,
    /// What is found where the renderer is looked for.
    found: Arc<Mutex<Option<Device>>>,
}

/// Times that a test can wait for.
const TIMING: Timing = Timing {
    poll: Duration::from_millis(20),
    settle: Duration::from_millis(10),
    answer: Duration::from_secs(1),
    transition: Duration::from_millis(500),
    start: Duration::from_secs(3),
    stuck: Duration::from_secs(2),
    stall: Duration::from_millis(400),
    lost: Duration::from_millis(300),
    rest: Duration::from_secs(60),
    resting_poll: Duration::from_secs(60),
};

/// An update of the playback.
#[derive(Default)]
struct Update {
    play: Option<bool>,
    stop: Option<bool>,
    playing: Option<bool>,
    seek: Option<f64>,
    volume: Option<f64>,
    position: Option<u16>,
    items: Option<Vec<MediaItem>>,
}

impl Setup {
    async fn new(profile: Profile) -> Self {
        Self::with_timing(profile, TIMING).await
    }

    async fn with_timing(profile: Profile, timing: Timing) -> Self {
        LazyLock::force(&TOLD);
        let length = profile.length;
        let renderer = MockRenderer::start(profile);
        let found = Arc::new(Mutex::new(None));
        let (player, handler) = Self::player(renderer.device().await, timing, &found);
        Self {
            renderer,
            player,
            handler,
            session_id: SESSIONS.fetch_add(1, Ordering::SeqCst),
            length,
            found,
        }
    }

    fn player(
        device: Device,
        timing: Timing,
        found: &Arc<Mutex<Option<Device>>>,
    ) -> (UpnpPlayer, PlaybackHandler) {
        let service = switchy_upnp::find_service(&device, "AVTransport")
            .unwrap()
            .clone();
        let mut player = UpnpPlayer::new(
            Arc::new(Box::new(NoMusicApis)),
            device,
            service,
            source("http://127.0.0.1:9"),
        );
        player.renderer.timing = timing;
        player.find = Arc::new({
            let found = found.clone();
            move |_| Box::pin(std::future::ready(lock(&found).clone()))
        });
        let handler = PlaybackHandler::new(player.clone()).with_playback(player.playback.clone());
        *write(&player.playback_handler) = Some(handler.clone());
        (player, handler)
    }

    /// Has another player take the place of this one, as after a restart of the app.
    async fn restart(&mut self) {
        let playback = self.playback();
        let device = self.renderer.device().await;
        (self.player, self.handler) = Self::player(device, TIMING, &self.found);
        self.handler
            .update_playback(
                false,
                None,
                None,
                Some(false),
                Some(playback.position),
                Some(playback.progress),
                Some(1.0),
                Some(playback.items),
                None,
                None,
                Some(self.session_id),
                Some(playback.profile),
                playback.playback_target,
                false,
                None,
            )
            .await
            .unwrap();
    }

    async fn set_volume(&mut self, volume: f64) -> Result<(), PlayerError> {
        self.update(Update {
            volume: Some(volume),
            ..Update::default()
        })
        .await
    }

    /// Waits until the playback is as loud as `volume`.
    async fn until_volume(&self, volume: f64) {
        self.until("the volume", |setup| {
            (setup.volume() - volume).abs() < 0.001
        })
        .await;
    }

    fn volume(&self) -> f64 {
        self.playback().volume.load(Ordering::SeqCst)
    }

    /// How often the renderer was sent `action`.
    fn count(&self, action: &str) -> usize {
        let state = self.renderer.state();
        state.actions.iter().filter(|sent| *sent == action).count()
    }

    async fn update(&mut self, update: Update) -> Result<(), PlayerError> {
        self.handler
            .update_playback(
                true,
                update.play,
                update.stop,
                update.playing,
                update.position,
                update.seek,
                update.volume,
                update.items,
                None,
                None,
                Some(self.session_id),
                Some("test".to_string()),
                Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
                true,
                None,
            )
            .await
    }

    /// Plays tracks 1 to `tracks`.
    async fn play(&mut self, tracks: u64) {
        let items = (1..=tracks).map(|id| track(id, self.length)).collect();
        self.update(Update {
            play: Some(true),
            items: Some(items),
            ..Update::default()
        })
        .await
        .unwrap();
    }

    async fn set_playing(&mut self, playing: bool) -> Result<(), PlayerError> {
        self.update(Update {
            playing: Some(playing),
            ..Update::default()
        })
        .await
    }

    fn playback(&self) -> Playback {
        self.player.playback().unwrap()
    }

    fn told(&self) -> Vec<Told> {
        lock(&TOLD)
            .iter()
            .filter(|(session_id, _)| *session_id == self.session_id)
            .map(|(_, told)| told.clone())
            .collect()
    }

    fn errors(&self) -> Vec<String> {
        self.told()
            .into_iter()
            .filter_map(|told| match told {
                Told::Error(error) => Some(error),
                Told::Update(_) => None,
            })
            .collect()
    }

    /// The updates the listeners were told, by what `read` takes from them.
    fn updates<T>(&self, read: impl Fn(UpdateSession) -> Option<T>) -> Vec<T> {
        self.told()
            .into_iter()
            .filter_map(|told| match told {
                Told::Update(update) => read(*update),
                Told::Error(_) => None,
            })
            .collect()
    }

    /// The ids of the tracks the renderer was given.
    fn loaded(&self) -> Vec<String> {
        let state = self.renderer.state();
        let id = |query: &String| {
            let id = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("id="))
                .unwrap_or(query);
            id.to_string()
        };
        state.loaded.iter().map(id).collect()
    }

    /// Waits until `reached`, for `what`.
    async fn until(&self, what: &str, reached: impl Fn(&Self) -> bool + Send + Sync) {
        let since = Instant::now();
        while !reached(self) {
            assert!(
                since.elapsed() < Duration::from_secs(20),
                "waited for {what}: {:?} {:?} {:?}",
                self.renderer.state(),
                self.playback(),
                self.errors(),
            );
            sleep(Duration::from_millis(5)).await;
        }
    }

    /// Waits until the renderer is `reached`.
    async fn until_renderer(&self, what: &str, reached: impl Fn(&State) -> bool + Send + Sync) {
        self.until(what, |setup| reached(&setup.renderer.state()))
            .await;
    }

    /// Waits until the player knows that the renderer plays, past `position`.
    async fn until_playing_past(&self, position: f64) {
        self.until("playing", |setup| {
            let playback = setup.playback();
            playback.playing && playback.progress > position
        })
        .await;
    }

    async fn until_ended(&self) {
        self.until("the end", |setup| !setup.playback().playing)
            .await;
    }
}

/// Long enough for whatever could still go wrong to do so.
async fn a_while() {
    sleep(Duration::from_millis(200)).await;
}

/// Tracks that don't end by themselves in a test.
const fn long(profile: Profile) -> Profile {
    Profile {
        length: 600.0,
        ..profile
    }
}

/// Plays three tracks through: each plays once, in order, and the listeners are told so.
fn plays_through(profile: Profile) {
    run(async move {
        let transition = profile.transition;
        let mut setup = Setup::new(profile).await;
        setup.play(3).await;
        setup.until_ended().await;
        a_while().await;

        assert_eq!(setup.loaded(), ["1", "2", "3"]);
        assert_eq!(setup.errors(), Vec::<String>::new());
        assert_eq!(setup.updates(|update| update.position), [1, 2]);
        let playback = setup.playback();
        assert_eq!((playback.position, playback.playing), (2, false));
        // It's told that it plays, for each track, and at last that it doesn't
        let playing = setup.updates(|update| update.playing);
        assert_eq!(playing.last(), Some(&false));
        assert_eq!(playing.iter().filter(|playing| !**playing).count(), 1);
        let buffering = setup.updates(|update| update.buffering);
        assert_eq!(buffering.first(), Some(&true));
        assert_eq!(buffering.last(), Some(&false));
        let state = setup.renderer.state();
        let plays = state.actions.iter().filter(|action| *action == "Play");
        assert_eq!(plays.count(), 3);
        // Each was over: nothing cut it off
        if transition.is_zero() {
            assert!(!state.actions.contains(&"Stop".to_string()), "{state:?}");
        }
    });
}

#[test_log::test]
fn plays_a_queue_with_plain_uris() {
    plays_through(Profile::default());
}

#[test_log::test]
fn plays_a_queue_with_escaped_uris() {
    plays_through(Profile {
        escaped_uris: true,
        ..Profile::default()
    });
}

#[test_log::test]
fn plays_a_queue_with_only_relative_times() {
    plays_through(Profile {
        times: Times::OnlyRelative,
        ..Profile::default()
    });
}

#[test_log::test]
fn plays_a_queue_without_any_times() {
    for times in [Times::NotImplemented, Times::Garbage] {
        plays_through(Profile {
            times,
            // The player only has its own clock to go by
            length: 3.0,
            speed: 1.0,
            ..Profile::default()
        });
    }
}

#[test_log::test]
fn plays_a_queue_when_the_uri_is_cleared_after_the_end() {
    plays_through(Profile {
        keeps_uri: false,
        ..Profile::default()
    });
}

#[test_log::test]
fn plays_a_queue_with_slow_transitions() {
    plays_through(Profile {
        transition: Duration::from_millis(300),
        ..Profile::default()
    });
}

#[test_log::test]
fn plays_a_queue_on_the_instances_of_its_connection() {
    plays_through(Profile {
        instances: Some((7, 9)),
        ..Profile::default()
    });
}

#[test_log::test]
fn progress_follows_a_renderer_with_only_relative_times() {
    run(async {
        let mut setup = Setup::new(long(Profile {
            times: Times::OnlyRelative,
            ..Profile::default()
        }))
        .await;
        setup.play(1).await;
        setup.until_playing_past(5.0).await;
        let at = setup.renderer.state().position();
        let progress = setup.playback().progress;
        assert!((at - progress).abs() < 3.0, "{progress} at {at}");
        assert!(setup.updates(|update| update.seek).len() > 3);
    });
}

#[test_log::test]
fn a_stop_from_its_remote_control_is_not_the_end() {
    run(async {
        for transport in ["STOPPED", "NO_MEDIA_PRESENT"] {
            let mut setup = Setup::new(long(Profile::default())).await;
            setup.play(2).await;
            setup.until_playing_past(20.0).await;
            setup.renderer.state().enter(transport);
            setup.until_ended().await;
            a_while().await;

            assert_eq!(setup.loaded(), ["1"]);
            let playback = setup.playback();
            assert_eq!(playback.position, 0);
            assert!(playback.progress > 20.0);
            assert_eq!(setup.errors(), Vec::<String>::new());

            // It plays on from there
            setup.set_playing(true).await.unwrap();
            setup
                .until_renderer("to play on", |state| {
                    state.transport == "PLAYING" && state.position() > 20.0
                })
                .await;
            assert_eq!(setup.loaded(), ["1", "1"]);
        }
    });
}

#[test_log::test]
fn another_apps_stream_is_left_alone() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.play(2).await;
        setup.until_playing_past(2.0).await;
        {
            let mut state = setup.renderer.state();
            let other = Some("http://other-server/stream.mp3".to_string());
            state.media_uri.clone_from(&other);
            state.track_uri = other;
        }
        setup.until_ended().await;
        a_while().await;
        assert_eq!(setup.loaded(), ["1"]);

        // Nor does a stop here end it
        setup
            .update(Update {
                stop: Some(true),
                ..Update::default()
            })
            .await
            .unwrap();
        assert_eq!(setup.renderer.state().transport, "PLAYING");
    });
}

#[test_log::test]
fn plays_from_a_position() {
    for transition in [0, 200].map(Duration::from_millis) {
        run(async move {
            let mut setup = Setup::new(long(Profile {
                transition,
                ..Profile::default()
            }))
            .await;
            setup
                .update(Update {
                    play: Some(true),
                    seek: Some(125.0),
                    items: Some(vec![track(1, 600.0)]),
                    ..Update::default()
                })
                .await
                .unwrap();
            setup.until_playing_past(125.0).await;
            assert_eq!(setup.renderer.state().seeks, ["00:02:05"]);
            // The start of the track was never told
            let told = setup.updates(|update| update.seek);
            assert!(told.iter().all(|seek| *seek >= 125.0), "{told:?}");
            assert_eq!(setup.errors(), Vec::<String>::new());
        });
    }
}

#[test_log::test]
fn seeks_while_it_plays_and_while_it_is_paused() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.play(1).await;
        setup.until_playing_past(1.0).await;
        setup.handler.seek(200.0, None).await.unwrap();
        setup.until_playing_past(200.0).await;
        assert_eq!(setup.renderer.state().seeks, ["00:03:20"]);

        // This one can't while it's paused: it does once it plays on
        setup.set_playing(false).await.unwrap();
        setup.handler.seek(300.0, None).await.unwrap();
        a_while().await;
        assert!((setup.playback().progress - 300.0).abs() < 0.1);
        setup.set_playing(true).await.unwrap();
        setup.until_playing_past(300.0).await;
        assert_eq!(setup.renderer.state().seeks, ["00:03:20", "00:05:00"]);
        assert_eq!(setup.loaded(), ["1"]);

        assert!(matches!(
            setup.handler.seek(f64::NAN, None).await,
            Err(PlayerError::Seek(_))
        ));
    });
}

#[test_log::test]
fn pauses_resumes_and_stops() {
    for transition in [0, 200].map(Duration::from_millis) {
        run(async move {
            let mut setup = Setup::new(long(Profile {
                transition,
                ..Profile::default()
            }))
            .await;
            setup.play(2).await;
            setup.until_playing_past(5.0).await;

            setup.set_playing(false).await.unwrap();
            assert_eq!(setup.renderer.state().transport, "PAUSED_PLAYBACK");
            a_while().await;
            let paused = setup.playback();
            assert!(!paused.playing);

            setup.set_playing(true).await.unwrap();
            setup.until_playing_past(paused.progress + 5.0).await;
            assert_eq!(setup.renderer.state().transport, "PLAYING");

            setup
                .update(Update {
                    stop: Some(true),
                    ..Update::default()
                })
                .await
                .unwrap();
            assert_eq!(setup.renderer.state().transport, "STOPPED");
            a_while().await;
            assert!(!setup.playback().playing);
            assert_eq!(setup.loaded(), ["1"]);
            assert_eq!(setup.errors(), Vec::<String>::new());
        });
    }
}

#[test_log::test]
fn pauses_and_stops_right_after_play() {
    run(async {
        for stop in [false, true] {
            let mut setup = Setup::new(long(Profile {
                transition: Duration::from_millis(100),
                ..Profile::default()
            }))
            .await;
            setup.play(2).await;
            setup
                .update(Update {
                    stop: Some(stop),
                    playing: Some(false),
                    ..Update::default()
                })
                .await
                .unwrap();
            a_while().await;
            assert!(!setup.playback().playing);
            assert_ne!(setup.renderer.state().transport, "PLAYING");

            setup.set_playing(true).await.unwrap();
            setup.until_playing_past(1.0).await;
        }
    });
}

#[test_log::test]
fn a_failed_pause_is_an_error_and_it_still_plays() {
    run(async {
        for (pausing, complaint) in [
            (Pausing::Refused, "Mock Renderer refused to pause"),
            (Pausing::Ignored, "Mock Renderer didn't pause"),
        ] {
            let mut setup = Setup::new(long(Profile {
                pausing,
                ..Profile::default()
            }))
            .await;
            setup.play(1).await;
            setup.until_playing_past(1.0).await;
            let error = setup.set_playing(false).await.unwrap_err();
            assert!(matches!(error, PlayerError::Renderer(_)), "{error:?}");
            assert!(error.to_string().starts_with(complaint), "{error}");
            setup.until_playing_past(1.0).await;
            let playing = setup.updates(|update| update.playing);
            assert_eq!(playing.last(), Some(&true), "{playing:?}");
        }
    });
}

#[test_log::test]
fn follows_its_remote_controls_pause() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.play(2).await;
        setup.until_playing_past(1.0).await;
        setup.renderer.state().enter("PAUSED_PLAYBACK");
        setup.until_ended().await;
        setup.renderer.state().enter("PLAYING");
        setup.until_playing_past(1.0).await;
        setup.renderer.state().enter("PAUSED_PLAYBACK");
        setup.until_ended().await;
        setup.set_playing(true).await.unwrap();
        setup.until_playing_past(1.0).await;
        assert_eq!(setup.loaded(), ["1"]);
    });
}

#[test_log::test]
fn next_goes_on_by_one_track() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.play(3).await;
        setup.until_playing_past(1.0).await;
        setup.handler.next_track(None, None).await.unwrap();
        setup
            .until("the next track", |setup| setup.loaded().len() > 1)
            .await;
        setup.until_playing_past(1.0).await;
        a_while().await;
        assert_eq!(setup.loaded(), ["1", "2"]);
        assert_eq!(setup.playback().position, 1);

        // Several at once end at the last of them
        setup.handler.next_track(None, None).await.unwrap();
        setup.handler.previous_track(None, None).await.unwrap();
        setup.handler.next_track(None, None).await.unwrap();
        a_while().await;
        setup.until_playing_past(1.0).await;
        assert_eq!(setup.loaded().last().map(String::as_str), Some("3"));
        assert_eq!(setup.playback().position, 2);
        assert_eq!(setup.errors(), Vec::<String>::new());
    });
}

#[test_log::test]
fn the_renderer_keeps_its_volume() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.renderer.state().volume = 30;
        // The volume of the playback is the default, 1.0
        setup.play(3).await;
        setup.until_playing_past(1.0).await;
        setup.until_volume(0.3).await;

        setup.handler.next_track(None, None).await.unwrap();
        setup
            .until("the next track", |setup| setup.loaded().len() > 1)
            .await;
        setup.until_playing_past(1.0).await;
        setup.set_playing(false).await.unwrap();
        setup.set_playing(true).await.unwrap();
        setup.handler.previous_track(None, None).await.unwrap();
        setup
            .until("the first track", |setup| setup.loaded().len() > 2)
            .await;
        setup.until_playing_past(1.0).await;
        assert_eq!(setup.renderer.state().volume, 30);
        assert_eq!(setup.count("SetVolume"), 0);
        // It's told when it's found out, and again whenever it plays
        let told = setup.updates(|update| update.volume);
        assert!(told.len() >= 4, "{told:?}");
        assert!(
            told.iter().all(|told| (told - 0.3).abs() < 0.001),
            "{told:?}"
        );

        // Turned down on the renderer, it stays so
        setup.renderer.state().volume = 10;
        setup.until_volume(0.1).await;
        setup.handler.next_track(None, None).await.unwrap();
        setup
            .until("the next track", |setup| setup.loaded().len() > 3)
            .await;
        setup.until_playing_past(1.0).await;
        assert_eq!(setup.renderer.state().volume, 10);
        assert_eq!(setup.count("SetVolume"), 0);

        // Nor does playing something else without a volume change it
        setup
            .handler
            .play_items(
                setup.session_id,
                "test".to_string(),
                vec![track(7, 600.0)],
                None,
                None,
                None,
                PlaybackQuality::default(),
                moosicbox_music_api::models::MediaQualityRequest::default(),
                None,
                None,
            )
            .await
            .unwrap();
        setup.until_playing_past(1.0).await;
        assert!((setup.volume() - 0.1).abs() < 0.001);
        assert_eq!(setup.count("SetVolume"), 0);
    });
}

#[test_log::test]
fn sets_a_volume_that_is_asked_for() {
    run(async {
        let mut setup = Setup::new(long(Profile {
            volumes: Some((10, 50, 5)),
            instances: Some((7, 9)),
            ..Profile::default()
        }))
        .await;
        setup
            .update(Update {
                play: Some(true),
                volume: Some(0.5),
                items: Some(vec![track(1, 600.0)]),
                ..Update::default()
            })
            .await
            .unwrap();
        setup.until_playing_past(1.0).await;
        assert_eq!(setup.renderer.state().volumes, [30]);

        for volume in [1.0, 0.0, 0.0, 0.26] {
            setup.set_volume(volume).await.unwrap();
        }
        assert_eq!(setup.renderer.state().volumes, [30, 50, 10, 20]);
        a_while().await;
        // It can't be exactly that loud, which isn't a change of it
        assert!((setup.volume() - 0.26).abs() < 0.001);
        // Before the first sound
        let actions = setup.renderer.state().actions.clone();
        let index = |name| actions.iter().position(|action| action == name);
        assert!(index("SetVolume") < index("Play"), "{actions:?}");

        // Also while nothing plays, for what plays next
        setup
            .update(Update {
                stop: Some(true),
                ..Update::default()
            })
            .await
            .unwrap();
        setup.set_volume(0.75).await.unwrap();
        assert_eq!(setup.renderer.state().volume, 40);
        setup.set_playing(true).await.unwrap();
        setup.until_playing_past(1.0).await;
        assert_eq!(setup.renderer.state().volume, 40);
        assert!((setup.volume() - 0.75).abs() < 0.001);
    });
}

#[test_log::test]
fn the_newest_of_many_volumes_wins() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.play(1).await;
        setup.until_playing_past(1.0).await;
        let updates = (1..=20u8).map(|volume| {
            let (mut handler, session_id) = (setup.handler.clone(), setup.session_id);
            switchy_async::runtime::Handle::current().spawn(async move {
                handler
                    .update_playback(
                        true,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(f64::from(volume) / 20.0),
                        None,
                        None,
                        None,
                        Some(session_id),
                        None,
                        None,
                        false,
                        None,
                    )
                    .await
            })
        });
        for updated in futures::future::join_all(updates).await {
            updated.unwrap().unwrap();
        }
        let volume = setup.volume();
        a_while().await;
        assert!((setup.volume() - volume).abs() < 0.001);
        let state = setup.renderer.state();
        assert!((f64::from(state.volume) / 100.0 - volume).abs() < 0.001);
    });
}

#[test_log::test]
fn a_volume_is_never_guessed() {
    run(async {
        let mut setup = Setup::new(long(Profile {
            volumes: Some((0, 30, 1)),
            describing: Describing::Nothing,
            ..Profile::default()
        }))
        .await;
        setup.play(1).await;
        setup.until_playing_past(1.0).await;
        let error = setup.set_volume(0.3).await.unwrap_err();
        assert!(error.to_string().contains("describe its volume"), "{error}");
        assert_eq!(setup.count("SetVolume"), 0);

        // Nor is it percent if the description says nothing about it. It isn't silenced either,
        // as it couldn't be made as loud as before.
        let mut setup = Setup::new(long(Profile {
            volumes: Some((0, 30, 1)),
            describing: Describing::NoRange,
            ..Profile::default()
        }))
        .await;
        setup.play(1).await;
        for volume in [0.3, 0.0] {
            let error = setup.set_volume(volume).await.unwrap_err();
            assert!(error.to_string().contains("how loud it can get"), "{error}");
        }
        assert_eq!(setup.count("SetVolume"), 0);
        assert_eq!(setup.player.volume().await, None);
    });
}

#[test_log::test]
fn new_listeners_are_told_the_volume() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.renderer.state().volume = 30;
        setup.play(1).await;
        setup.until_playing_past(1.0).await;
        setup.until_volume(0.3).await;
        a_while().await;
        let told = setup.updates(|update| update.volume).len();
        a_while().await;
        assert_eq!(setup.updates(|update| update.volume).len(), told);

        setup.player.tell_volume();
        setup
            .until("the volume to be told", |setup| {
                setup.updates(|update| update.volume).len() > told
            })
            .await;
        a_while().await;
        let volumes = setup.updates(|update| update.volume);
        assert_eq!(volumes.len(), told + 1, "{volumes:?}");
        assert!((volumes[told] - 0.3).abs() < 0.001, "{volumes:?}");
        assert_eq!(setup.count("SetVolume"), 0);
    });
}

#[test_log::test]
fn a_look_right_before_a_request_does_not_discard_it() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.play(1).await;
        setup.until_playing_past(1.0).await;
        setup.until_volume(0.01).await;
        // The playback was given a volume, and the renderer is looked at before it's told
        setup.playback().volume.store(0.4, Ordering::SeqCst);
        setup.until_volume(0.01).await;
        setup.player.trigger_volume(0.4).await.unwrap();
        assert_eq!(setup.renderer.state().volume, 40);
        assert!((setup.volume() - 0.4).abs() < 0.001);
        let told = setup.updates(|update| update.volume);
        assert_eq!(told.last(), Some(&0.4));
    });
}

#[test_log::test]
fn a_failed_volume_is_an_error_and_nothing_else_fails() {
    run(async {
        for (volumes, complaint) in [
            (Some((0, 100, 1)), "refused to change its volume"),
            (None, "has no volume control"),
        ] {
            let mut setup = Setup::new(long(Profile {
                volumes,
                refuses_volume: true,
                ..Profile::default()
            }))
            .await;
            setup.play(2).await;
            setup.until_playing_past(1.0).await;
            let error = setup.set_volume(0.5).await.unwrap_err();
            assert!(error.to_string().contains(complaint), "{error}");
            assert!(setup.playback().playing);
            if volumes.is_some() {
                // What is shown is how loud it is
                setup.until_volume(0.01).await;
            }

            // Everything else works
            setup.set_playing(false).await.unwrap();
            assert_eq!(setup.renderer.state().transport, "PAUSED_PLAYBACK");
            setup.set_playing(true).await.unwrap();
            setup.handler.next_track(None, None).await.unwrap();
            setup
                .until("the next track", |setup| setup.loaded().len() > 1)
                .await;
            setup.until_playing_past(1.0).await;
            assert_eq!(setup.errors(), Vec::<String>::new());

            // Also together with a volume, which still is an error
            let error = setup
                .update(Update {
                    stop: Some(true),
                    volume: Some(0.6),
                    ..Update::default()
                })
                .await
                .unwrap_err();
            assert!(error.to_string().contains(complaint), "{error}");
            assert_eq!(setup.renderer.state().transport, "STOPPED");
        }
    });
}

#[test_log::test]
fn plays_the_track_that_was_chosen_while_paused() {
    run(async {
        for replaced in [false, true] {
            let mut setup = Setup::new(long(Profile::default())).await;
            setup.play(2).await;
            setup.until_playing_past(5.0).await;
            setup.set_playing(false).await.unwrap();
            setup
                .update(Update {
                    position: Some(u16::from(!replaced)),
                    seek: Some(0.0),
                    items: replaced.then(|| vec![track(2, 600.0)]),
                    ..Update::default()
                })
                .await
                .unwrap();
            a_while().await;
            assert_eq!(setup.loaded(), ["1"]);

            setup.set_playing(true).await.unwrap();
            setup
                .until("the other track", |setup| setup.loaded().len() > 1)
                .await;
            setup.until_playing_past(1.0).await;
            assert_eq!(setup.loaded(), ["1", "2"]);
            assert!(setup.renderer.state().position() < 100.0);
        }
    });
}

#[test_log::test]
fn goes_on_with_another_source() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.play(2).await;
        setup.until_playing_past(1.0).await;
        assert!(setup.player.change_source(&source("http://127.0.0.1:10")));
        setup.until_playing_past(5.0).await;

        setup.set_playing(false).await.unwrap();
        assert_eq!(setup.renderer.state().transport, "PAUSED_PLAYBACK");
        setup.set_playing(true).await.unwrap();
        setup.handler.next_track(None, None).await.unwrap();
        setup
            .until("the next track", |setup| setup.loaded().len() > 1)
            .await;
        let uri = setup.renderer.state().media_uri.clone().unwrap();
        assert!(uri.starts_with("http://127.0.0.1:10/files/media?"), "{uri}");
    });
}

#[test_log::test]
fn controls_what_it_played_before_a_restart() {
    run(async {
        for escaped_uris in [false, true] {
            let start = async || {
                let mut setup = Setup::new(long(Profile {
                    escaped_uris,
                    ..Profile::default()
                }))
                .await;
                setup.play(2).await;
                setup.until_playing_past(5.0).await;
                // Nobody follows it any more
                setup.player.renew_abort();
                a_while().await;
                setup.restart().await;
                setup
            };

            let mut setup = start().await;
            setup.player.recognize_stream().await;
            assert!(setup.playback().playing);
            setup.set_playing(false).await.unwrap();
            assert_eq!(setup.renderer.state().transport, "PAUSED_PLAYBACK");
            let progress = setup.playback().progress;
            assert!(progress >= 5.0, "{progress}");
            // It plays on from there
            setup.set_playing(true).await.unwrap();
            setup.until_playing_past(progress).await;
            assert_eq!(setup.loaded(), ["1", "1"]);

            let mut setup = start().await;
            setup
                .update(Update {
                    stop: Some(true),
                    ..Update::default()
                })
                .await
                .unwrap();
            assert_eq!(setup.renderer.state().transport, "STOPPED");

            // Another track isn't its own
            let mut setup = start().await;
            setup
                .update(Update {
                    position: Some(1),
                    ..Update::default()
                })
                .await
                .unwrap();
            setup.player.recognize_stream().await;
            assert!(!setup.playback().playing);
        }
    });
}

#[test_log::test]
fn waits_for_a_slow_answer_to_load_and_play() {
    run(async {
        // Longer than for other answers, and for Play longer than it's waited for
        for (load, play) in [(300, 300), (0, 1500)] {
            let mut setup = Setup::with_timing(
                long(Profile {
                    answers_after: (Duration::from_millis(load), Duration::from_millis(play)),
                    ..Profile::default()
                }),
                Timing {
                    answer: Duration::from_millis(200),
                    start: Duration::from_secs(1),
                    ..TIMING
                },
            )
            .await;
            setup.play(1).await;
            setup.until_playing_past(1.0).await;
            assert_eq!(setup.errors(), Vec::<String>::new());
            assert_eq!(setup.loaded(), ["1"]);
        }
    });
}

#[test_log::test]
fn goes_on_after_a_track_that_never_stops() {
    for ending in [
        Ending::Pauses,
        Ending::Stays,
        Ending::Repeats,
        Ending::AlwaysRepeats,
    ] {
        run(async move {
            let mut setup = Setup::new(Profile {
                ending,
                ..Profile::default()
            })
            .await;
            setup.play(2).await;
            setup.until_ended().await;
            assert_eq!(setup.loaded(), ["1", "2"], "{ending:?}");
            assert_eq!(setup.playback().position, 1);
            assert_eq!(setup.errors(), Vec::<String>::new());
        });
    }
}

#[test_log::test]
fn gives_up_on_a_track_that_loads_forever() {
    run(async {
        let mut setup = Setup::new(Profile {
            transition: Duration::from_secs(3600),
            ..Profile::default()
        })
        .await;
        setup.play(2).await;
        setup.until_ended().await;
        assert_eq!(setup.errors(), ["Mock Renderer couldn't play the track"]);
        assert_eq!(setup.loaded(), ["1"]);
        assert!(setup.count("Stop") > 0);
    });
}

#[test_log::test]
fn asks_less_often_while_it_is_paused_for_long() {
    run(async {
        let mut setup = Setup::with_timing(
            long(Profile::default()),
            Timing {
                rest: Duration::from_millis(100),
                ..TIMING
            },
        )
        .await;
        setup.play(1).await;
        setup.until_playing_past(1.0).await;
        setup.set_playing(false).await.unwrap();
        a_while().await;
        let asked = setup.renderer.state().actions.len();
        a_while().await;
        assert_eq!(setup.renderer.state().actions.len(), asked);

        // It's followed at once when it goes on
        let progress = setup.playback().progress;
        setup.set_playing(true).await.unwrap();
        setup.until_playing_past(progress + 2.0).await;
    });
}

#[test_log::test]
fn asks_a_silent_connection_manager_once_for_each_track() {
    run(async {
        let mut setup = Setup::with_timing(
            long(Profile {
                instances: Some((0, 0)),
                silent_connections: true,
                ..Profile::default()
            }),
            Timing {
                answer: Duration::from_millis(200),
                ..TIMING
            },
        )
        .await;
        setup.play(1).await;
        setup.until_playing_past(10.0).await;
        setup.set_playing(false).await.unwrap();
        assert_eq!(setup.count("GetCurrentConnectionIDs"), 1);
        assert_eq!(setup.errors(), Vec::<String>::new());
    });
}

#[test_log::test]
fn does_not_read_an_endless_answer() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.play(1).await;
        setup.until_playing_past(1.0).await;
        setup.renderer.state().padding = 1024 * 1024;
        let error = setup.set_playing(false).await.unwrap_err();
        assert!(error.to_string().contains("length limit"), "{error}");
    });
}

#[test_log::test]
fn finds_a_renderer_that_moved() {
    run(async {
        for idle in [false, true] {
            let mut setup = Setup::new(long(Profile::default())).await;
            let moved = MockRenderer::start(long(Profile::default()));
            setup.play(1).await;
            setup.until_playing_past(1.0).await;
            setup
                .update(Update {
                    stop: Some(true),
                    ..Update::default()
                })
                .await
                .unwrap();
            setup.renderer.state().presence = Presence::Gone;
            *lock(&setup.found) = Some(moved.device().await);

            if idle {
                setup.set_volume(0.2).await.unwrap();
                assert_eq!(moved.state().volume, 20);
            }
            let progress = setup.playback().progress;
            setup.set_playing(true).await.unwrap();
            setup.until_playing_past(progress + 1.0).await;
            assert_eq!(moved.state().loaded.len(), 1);
            assert_eq!(setup.player.device().url(), moved.device().await.url());
            assert_eq!(setup.errors(), Vec::<String>::new());
        }
    });
}

#[test_log::test]
fn a_renderer_that_disappears_is_an_error() {
    run(async {
        for presence in [Presence::Gone, Presence::Silent] {
            let mut setup = Setup::new(long(Profile::default())).await;
            setup.play(2).await;
            setup.until_playing_past(5.0).await;
            setup.renderer.state().presence = presence;
            let error = setup.set_playing(false).await.unwrap_err();
            assert!(matches!(error, PlayerError::Renderer(_)), "{error:?}");
            setup
                .until("the error", |setup| !setup.errors().is_empty())
                .await;
            setup.until_ended().await;
            assert_eq!(setup.errors(), ["Mock Renderer stopped answering"]);
            assert_eq!(setup.playback().position, 0);
            assert_eq!(setup.loaded(), ["1"]);

            // It can't be played on either, and says so
            let mut handler = setup.handler.clone();
            handler.play_playback(None, None).await.unwrap();
            setup
                .until("another error", |setup| setup.errors().len() > 1)
                .await;
            setup.until_ended().await;

            // Once it's back, it plays
            setup.renderer.state().presence = Presence::There;
            setup.set_playing(true).await.unwrap();
            setup.until_playing_past(1.0).await;
        }
    });
}

#[test_log::test]
fn a_moment_without_answers_is_no_end() {
    run(async {
        let mut setup = Setup::new(long(Profile::default())).await;
        setup.play(2).await;
        setup.until_playing_past(1.0).await;
        setup.renderer.state().presence = Presence::Gone;
        sleep(Duration::from_millis(100)).await;
        setup.renderer.state().presence = Presence::There;
        let progress = setup.playback().progress;
        setup.until_playing_past(progress + 5.0).await;
        assert_eq!(setup.loaded(), ["1"]);
        assert_eq!(setup.errors(), Vec::<String>::new());
    });
}

/// A renderer that plays `media` by `GetMediaInfo` and `track` by `GetPositionInfo`, and a
/// player that handed it `handed`, as after a restart. Returns whether the player stopped
/// it, and what it asked.
fn stops_own(
    media: Option<&str>,
    track: Option<&str>,
    handed: Option<&str>,
) -> (bool, Vec<String>) {
    run(async move {
        let mut setup = Setup::new(long(Profile::default())).await;
        {
            let mut state = setup.renderer.state();
            state.enter("PLAYING");
            state.media_uri = media.map(ToString::to_string);
            state.track_uri = track.map(ToString::to_string);
        }
        *setup.player.transport_uri.write().await = handed.map(ToString::to_string);
        setup
            .handler
            .update_playback(
                false,
                None,
                None,
                Some(true),
                None,
                None,
                None,
                Some(vec![]),
                None,
                None,
                Some(setup.session_id),
                Some("test".to_string()),
                None,
                false,
                None,
            )
            .await
            .unwrap();

        let player = setup.player.clone();
        let stopped = player.stop_if_own_stream(&mut setup.handler).await.unwrap();
        let state = setup.renderer.state();
        assert_eq!(state.transport == "STOPPED", stopped);
        (stopped, state.actions.clone())
    })
}

const OUR_URI: &str = "http://192.168.1.2:8001/files/media?type=TRACK&id=1";
const OTHER_URI: &str = "http://other-server/stream.mp3";

#[test_log::test]
fn stops_a_renderer_still_playing_our_stream() {
    let (stopped, actions) = stops_own(Some(OUR_URI), Some(OUR_URI), Some(OUR_URI));
    assert!(stopped);
    assert_eq!(actions.first().map(String::as_str), Some("GetMediaInfo"));
    assert!(actions.contains(&"Stop".to_string()), "{actions:?}");
}

#[test_log::test]
fn leaves_a_renderer_that_moved_on_alone() {
    let (stopped, actions) = stops_own(Some(OTHER_URI), Some(OTHER_URI), Some(OUR_URI));
    assert!(!stopped);
    assert_eq!(actions, ["GetMediaInfo"]);
}

#[test_log::test]
fn leaves_a_renderer_with_nothing_loaded_alone() {
    let (stopped, actions) = stops_own(None, None, Some(OUR_URI));
    assert!(!stopped);
    assert_eq!(actions, ["GetMediaInfo", "GetPositionInfo"]);
}

#[test_log::test]
fn leaves_a_renderer_it_never_played_on_alone() {
    let (stopped, actions) = stops_own(Some(OTHER_URI), Some(OTHER_URI), None);
    assert!(!stopped);
    assert!(actions.is_empty(), "{actions:?}");
}

#[test_log::test]
fn falls_back_to_the_track_uri_when_the_media_uri_is_empty() {
    let (stopped, actions) = stops_own(None, Some(OUR_URI), Some(OUR_URI));
    assert!(stopped);
    assert_eq!(
        actions.get(..2),
        Some(["GetMediaInfo".to_string(), "GetPositionInfo".to_string()].as_slice())
    );
}

#[test_log::test]
fn is_same_uri_accepts_the_uri_as_given_or_escaped() {
    let escaped = xml::escape::escape_str_attribute(OUR_URI).to_string();
    assert_ne!(escaped, OUR_URI);
    assert!(is_same_uri(OUR_URI, OUR_URI));
    assert!(is_same_uri(OUR_URI, &escaped));
    assert!(is_same_uri(OUR_URI, &format!(" {OUR_URI}\n")));
    assert!(!is_same_uri(OUR_URI, OTHER_URI));
}
