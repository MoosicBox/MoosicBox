//! Sessions move between zones and connections through the server's websocket commands, its
//! players and their events, with simulated devices. The samples heard say which track and
//! frame they are.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex, Once, atomic::AtomicUsize, atomic::Ordering},
    time::{Duration, Instant},
};

use moosicbox_audio_output::{Device, DeviceInfo};
use moosicbox_audio_pipeline::{
    Sink,
    models::{ChannelLayout, SampleFormat, StreamSpec},
    nodes::{ClockedSink, DeviceCapture},
};
use moosicbox_audio_zone::models::{CreateAudioZone, UpdateAudioZone};
use moosicbox_auth_models::DeviceRights;
use moosicbox_media_models::{ApiMediaItem, MediaQualityRequest};
use moosicbox_music_models::api::ApiTrack;
use moosicbox_player::local::OutputDevices;
use moosicbox_session::models::{
    CreateSession, CreateSessionPlaylist, PlaybackTarget, RegisterConnection, RegisterPlayer,
    Session, UpdateSession, UpdateSessionPlaylist,
};
use moosicbox_ws::PlayerAction;
use switchy_async::sync::mpsc;
use switchy_database::{
    config::ConfigDatabase,
    profiles::{LibraryDatabase, PROFILES},
};

use super::{DEVICES, SERVER_PLAYERS, apply, handle_server_playback_update, leave, retire};
use crate::{
    CONFIG_DB,
    events::playback_event::{self, PLAYBACK_EVENT_HANDLE, service::Commander as _},
    ws::server::{WsServer, WsServerHandle},
};

const RATE: u32 = 44_100;
/// The frames numbered with one value on the left channel.
const PAGE: usize = 20_000;
/// The frames of a track: 20 s.
const FRAMES: usize = 882_000;
const SPEC: StreamSpec = StreamSpec::new(RATE, ChannelLayout::Stereo, SampleFormat::F32);

/// A WAV file of the frames of track `id` from frame `from`: the track and the page on the
/// left, the frame's number in the page (from 1) on the right.
fn wav(id: usize, from: usize) -> Vec<u8> {
    let len = u32::try_from((FRAMES - from) * 4).unwrap();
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
    for frame in from..FRAMES {
        let left = id * 1_000 + frame / PAGE;
        wav.extend(u16::try_from(left).unwrap().to_le_bytes());
        wav.extend(u16::try_from(frame % PAGE + 1).unwrap().to_le_bytes());
    }
    wav
}

/// Answers a request for a track of the server.
fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().unwrap_or_else(|| Ok(String::new()))?;
    let mut range = None;
    for line in lines {
        let line = line?.to_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("range: bytes=") {
            let (from, to) = value.split_once('-').unwrap_or((value, ""));
            range = Some((from.parse().unwrap_or(0), to.parse::<usize>().ok()));
        }
    }
    let query = |name| {
        request
            .split(['?', '&', ' '])
            .find_map(|x| x.strip_prefix(name))
    };
    let id = query("id=").and_then(|x| x.parse().ok()).unwrap_or(1);
    let seek: f64 = query("seek=").and_then(|x| x.parse().ok()).unwrap_or(0.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let body = wav(id, (seek * f64::from(RATE)).round() as usize);
    let status = if range.is_some() {
        "206 Partial Content"
    } else {
        "200 OK"
    };
    let (from, to) = range.unwrap_or_default();
    let end = to.map_or(body.len(), |to| body.len().min(to + 1));
    write!(
        stream,
        "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {}\r\n\
         content-range: bytes {from}-{}/{}\r\n\r\n",
        end - from,
        end - 1,
        body.len(),
    )?;
    if request.starts_with("GET") {
        stream.write_all(&body[from..end])?;
    }
    Ok(())
}

/// What is the same for every test: a server of tracks, and the player's listeners.
fn init() {
    static INIT: Once = Once::new();

    INIT.call_once(|| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        moosicbox_player::set_service_port(listener.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                // The client may go away at any time
                std::thread::spawn(move || drop(answer(stream)));
            }
        });
        moosicbox_player::on_playback_event(playback_event::on_event);
        moosicbox_player::on_playback_error(playback_event::on_error);
    });
}

/// The devices of the server, and what was played to each.
#[derive(Default)]
struct Machine {
    names: Mutex<Vec<&'static str>>,
    opened: Arc<Mutex<Vec<(String, DeviceCapture)>>>,
}

impl std::fmt::Debug for Machine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Machine").field(&self.names).finish()
    }
}

impl OutputDevices for Machine {
    fn devices(&self) -> Vec<Device> {
        let device = |name: &&'static str| {
            let name = (*name).to_string();
            let info = DeviceInfo {
                id: format!("test:{name}"),
                name: name.clone(),
                supported: vec![SPEC],
                default_spec: SPEC,
            };
            let opened = Arc::clone(&self.opened);
            let open = move |spec| {
                let sink =
                    ClockedSink::new(spec, Duration::from_millis(100), Duration::from_millis(5));
                opened.lock().unwrap().push((name.clone(), sink.capture()));
                Ok(Box::new(sink) as Box<dyn Sink>)
            };
            Device::new(info, Arc::new(open))
        };
        self.names.lock().unwrap().iter().map(device).collect()
    }

    fn default_device(&self) -> Option<Device> {
        self.devices().into_iter().next()
    }
}

/// A track, and the seconds of it that were heard first and last.
type Heard = (usize, f64, f64);

impl Machine {
    /// What was heard since `name` was last opened, if it was.
    fn heard(&self, name: &str) -> Option<Heard> {
        let opened = self.opened.lock().unwrap();
        let (_, capture) = opened.iter().rfind(|(opened, _)| opened == name)?;
        let samples = capture.samples();
        drop(opened);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let frames = samples.as_chunks::<2>().0.iter().map(|frame| {
            let [left, right] = frame.map(|sample| (sample * 32_768.0).round() as usize);
            (left / 1_000, left % 1_000 * PAGE + right)
        });
        // Those of a fade are of any track and place
        let frames = frames.collect::<Vec<_>>();
        let mut whole = frames
            .windows(2)
            .filter(|x| x[0].0 == x[1].0 && x[0].1 + 1 == x[1].1)
            .map(|x| x[0]);
        let first = whole.next()?;
        let last = whole.next_back().unwrap_or(first);
        #[allow(clippy::cast_precision_loss)]
        let seconds = |(_, frame): (usize, usize)| frame as f64 / f64::from(RATE);
        Some((first.0, seconds(first), seconds(last)))
    }
}

/// A server with its databases, its players, and a client that listens.
struct Rig {
    profile: String,
    db: LibraryDatabase,
    config_db: ConfigDatabase,
    server: WsServerHandle,
    machine: Arc<Machine>,
    messages: mpsc::Receiver<String>,
    /// The client's connection.
    client: u64,
    _dir: tempfile::TempDir,
}

impl Rig {
    /// With "Speakers" and "Radio".
    async fn new() -> Self {
        static RIGS: AtomicUsize = AtomicUsize::new(0);

        init();
        let dir = tempfile::tempdir().unwrap();
        let open = async |name: &str| {
            switchy_database_connection::init_sqlite_sqlx(Some(&dir.path().join(name)))
                .await
                .unwrap()
        };
        let library = open("library.db").await;
        moosicbox_schema::migrate_library_sqlite(&*library)
            .await
            .unwrap();
        let config = open("config.db").await;
        moosicbox_schema::migrate_config_sqlite(&*config)
            .await
            .unwrap();
        let profile = format!("zones-{}", RIGS.fetch_add(1, Ordering::SeqCst));
        let db = PROFILES.add_fetch(&profile, Arc::new(library));
        let config_db = ConfigDatabase::from(Arc::new(config));
        CONFIG_DB.write().unwrap().replace(config_db.clone());

        let machine = Arc::new(Machine::default());
        *machine.names.lock().unwrap() = vec!["Speakers", "Radio"];
        DEVICES
            .write()
            .unwrap()
            .replace(Arc::clone(&machine) as Arc<dyn OutputDevices>);

        let (ws, server) = WsServer::new(config_db.clone());
        switchy_async::task::spawn(ws.run());
        let events =
            playback_event::service::Service::new(playback_event::Context::new(server.clone()));
        PLAYBACK_EVENT_HANDLE
            .write()
            .unwrap()
            .replace(events.handle());
        drop(events.start());
        let (tx, messages) = mpsc::unbounded();
        let client = server
            .connect(profile.clone(), DeviceRights::Full, tx)
            .await;

        Self {
            profile,
            db,
            config_db,
            server,
            machine,
            messages,
            client,
            _dir: dir,
        }
    }

    /// A zone of the server's output `name`, for which it has a player if it `has_player`.
    async fn zone(&self, name: &str, has_player: bool) -> PlaybackTarget {
        let action: PlayerAction = handle_server_playback_update;
        self.zone_with(name, &format!("test:{name}"), has_player.then_some(action))
            .await
    }

    /// A zone of the server's `output`, whose player `action` updates.
    #[cfg(feature = "upnp")]
    async fn zone_of(&self, output: &str, action: PlayerAction) -> PlaybackTarget {
        self.zone_with(output, output, Some(action)).await
    }

    async fn zone_with(
        &self,
        name: &str,
        output: &str,
        action: Option<PlayerAction>,
    ) -> PlaybackTarget {
        let connection = moosicbox_session::register_connection(
            &self.config_db,
            &RegisterConnection {
                connection_id: moosicbox_ws::SERVER_CONNECTION_ID.to_string(),
                name: "MoosicBox Server".to_string(),
                players: vec![RegisterPlayer {
                    name: name.to_string(),
                    audio_output_id: output.to_string(),
                }],
            },
        )
        .await
        .unwrap();
        let player = connection
            .players
            .iter()
            .find(|player| player.audio_output_id == output)
            .unwrap();
        if let Some(action) = action {
            self.server.add_player_action(player.id, action).await;
        }
        let zone = moosicbox_audio_zone::create_audio_zone(
            &self.config_db,
            &CreateAudioZone {
                name: format!("Zone of {name}"),
            },
        )
        .await
        .unwrap();
        moosicbox_audio_zone::update_audio_zone(
            &self.config_db,
            UpdateAudioZone {
                id: zone.id,
                name: None,
                players: Some(vec![player.id]),
            },
        )
        .await
        .unwrap();
        PlaybackTarget::AudioZone {
            audio_zone_id: zone.id,
        }
    }

    /// A session of the tracks 1 to 3 that plays the second, `seek` seconds in, on `target`.
    async fn playing(&self, target: &PlaybackTarget, seek: f64) -> u64 {
        let id = self.create().await;
        let mut update = self.to(id, target);
        update.play = Some(true);
        update.playing = Some(true);
        update.position = Some(1);
        update.seek = Some(seek);
        self.server.update_session(update).await.unwrap();
        id
    }

    /// A session of the tracks 1 to 3 that is set to `target`, and doesn't play.
    #[cfg(feature = "upnp")]
    async fn idle(&self, target: &PlaybackTarget) -> u64 {
        let id = self.create().await;
        self.server
            .update_session(self.to(id, target))
            .await
            .unwrap();
        id
    }

    async fn create(&self) -> u64 {
        // So that the IDs of sessions and their playlists aren't the same
        self.db
            .insert("session_playlists")
            .execute(&*self.db)
            .await
            .unwrap();
        moosicbox_session::create_session(
            &self.db,
            &CreateSession {
                name: "Session".to_string(),
                audio_zone_id: None,
                playlist: CreateSessionPlaylist { items: queue(1, 3) },
                media_quality: MediaQualityRequest::default(),
            },
        )
        .await
        .unwrap()
        .id
    }

    /// An update that only says where the session plays.
    fn to(&self, session_id: u64, target: &PlaybackTarget) -> UpdateSession {
        UpdateSession {
            session_id,
            profile: self.profile.clone(),
            playback_target: target.clone(),
            ..UpdateSession::default()
        }
    }

    /// Has the client send `update`.
    async fn send(&self, update: UpdateSession) {
        let message = serde_json::json!({"type": "UPDATE_SESSION", "payload": update});
        self.server
            .send_message(self.client, message.to_string())
            .await;
    }

    async fn session(&self, id: u64) -> Session {
        moosicbox_session::get_session(&self.db, id)
            .await
            .unwrap()
            .unwrap()
    }

    /// Waits until `name` has played up to `seconds` of a track.
    async fn hear(&self, name: &str, seconds: f64) -> Heard {
        let start = Instant::now();
        loop {
            let heard = self.machine.heard(name);
            if let Some(heard) = heard
                && heard.2 >= seconds
            {
                return heard;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "{name} played {heard:?}, not up to {seconds}"
            );
            switchy_async::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Checks that nothing more is played to `name`.
    async fn is_silent(&self, name: &str) {
        let heard = self.machine.heard(name);
        switchy_async::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(self.machine.heard(name), heard, "{name} plays on");
    }

    /// The message of the next error that the client is told of.
    async fn error(&mut self) -> String {
        let next = async {
            loop {
                let message = self.messages.recv_async().await.unwrap();
                let message: serde_json::Value = serde_json::from_str(&message).unwrap();
                if message["type"] == "PLAYBACK_ERROR" {
                    return message["payload"]["message"].as_str().unwrap().to_string();
                }
            }
        };
        switchy_async::time::timeout(Duration::from_secs(10), next)
            .await
            .expect("The client wasn't told of an error")
    }

    async fn close(self) {
        let players = std::mem::take(&mut *SERVER_PLAYERS.write().await);
        for player in players.into_values() {
            retire(player).await.unwrap();
        }
        let events = PLAYBACK_EVENT_HANDLE.write().unwrap().take();
        events.unwrap().shutdown().unwrap();
        self.server.shutdown();
        DEVICES.write().unwrap().take();
        CONFIG_DB.write().unwrap().take();
        PROFILES.remove(&self.profile);
    }
}

/// The tracks `from`, `from + 1`, ...
fn queue(from: u64, len: u64) -> Vec<ApiMediaItem> {
    (from..from + len)
        .map(|id| {
            ApiTrack {
                track_id: id.into(),
                title: format!("Track {id}"),
                ..ApiTrack::default()
            }
            .into()
        })
        .collect()
}

fn phone() -> PlaybackTarget {
    PlaybackTarget::ConnectionOutput {
        connection_id: "phone".to_string(),
        output_id: "speaker".to_string(),
    }
}

fn assert_near(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1.5,
        "{actual} isn't about {expected}"
    );
}

/// A session that began on a phone goes on in a zone, on the phone, and in the zone again.
#[test_log::test(switchy_async::test(real_fs, real_time))]
#[serial_test::serial]
async fn a_session_moves_from_a_connection_to_a_zone_and_back() {
    let rig = Rig::new().await;
    let zone = rig.zone("Speakers", true).await;
    let id = rig.playing(&phone(), 5.0).await;
    assert_eq!(rig.machine.heard("Speakers"), None);

    rig.server.update_session(rig.to(id, &zone)).await.unwrap();
    let (track, from, _) = rig.hear("Speakers", 7.0).await;
    assert_eq!(track, 2);
    assert_near(from, 5.0);

    rig.server
        .update_session(rig.to(id, &phone()))
        .await
        .unwrap();
    rig.is_silent("Speakers").await;
    let session = rig.session(id).await;
    assert_eq!(session.playback_target, Some(phone()));
    assert!(session.playing);
    assert_eq!(session.position, Some(1));
    assert_near(session.seek.unwrap(), 7.0);
    assert!(SERVER_PLAYERS.read().await.is_empty());

    // As the app does it
    let mut update = rig.to(id, &zone);
    update.play = Some(true);
    update.playing = Some(true);
    update.position = Some(2);
    update.seek = Some(10.0);
    rig.server.update_session(update).await.unwrap();
    let (track, from, _) = rig.hear("Speakers", 11.0).await;
    assert_eq!(track, 3);
    assert_near(from, 10.0);
    rig.close().await;
}

/// The old zone stops where the new one goes on, and what the players tell of themselves
/// neither moves the session back nor costs it its queue.
#[test_log::test(switchy_async::test(real_fs, real_time))]
#[serial_test::serial]
async fn a_session_moves_from_zone_to_zone() {
    let rig = Rig::new().await;
    let speakers = rig.zone("Speakers", true).await;
    let radio = rig.zone("Radio", true).await;
    let id = rig.playing(&speakers, 3.0).await;
    rig.hear("Speakers", 6.0).await;

    rig.server.update_session(rig.to(id, &radio)).await.unwrap();
    rig.is_silent("Speakers").await;
    let (track, _, until) = rig.machine.heard("Speakers").unwrap();
    assert_eq!(track, 2);
    let (track, from, _) = rig.hear("Radio", until + 1.5).await;
    assert_eq!(track, 2);
    assert_near(from, until);

    let session = rig.session(id).await;
    assert_eq!(session.playback_target, Some(radio));
    assert!(session.playing);
    assert_eq!(session.position, Some(1));
    assert_eq!(session.playlist.items, queue(1, 3));
    rig.close().await;
}

/// What a phone tells of its player comes late, after the session was moved to a zone.
#[test_log::test(switchy_async::test(real_fs, real_time))]
#[serial_test::serial]
async fn a_late_report_of_a_phone_leaves_the_session_in_its_zone() {
    let rig = Rig::new().await;
    let zone = rig.zone("Speakers", true).await;
    let id = rig.playing(&phone(), 5.0).await;
    rig.send(rig.to(id, &zone)).await;
    rig.hear("Speakers", 6.0).await;

    let report = |change: fn(&mut UpdateSession)| {
        let mut update = rig.to(id, &phone());
        change(&mut update);
        update
    };
    for report in [
        report(|update| update.seek = Some(1.0)),
        report(|update| update.buffering = Some(true)),
        report(|update| {
            update.playing = Some(true);
            update.seek = Some(0.0);
        }),
        report(|update| {
            update.position = Some(2);
            update.seek = Some(0.0);
        }),
        report(|update| update.playing = Some(false)),
        report(|update| update.stop = Some(true)),
    ] {
        rig.send(report).await;
    }

    let (track, _, until) = rig.machine.heard("Speakers").unwrap();
    assert_eq!(track, 2);
    let (track, _, _) = rig.hear("Speakers", until + 1.5).await;
    assert_eq!(track, 2);
    let session = rig.session(id).await;
    assert_eq!(session.playback_target, Some(zone.clone()));
    assert!(session.playing);
    assert_eq!(session.position, Some(1));

    // What the app sends to move it
    let mut update = rig.to(id, &phone());
    update.play = Some(true);
    update.playing = Some(true);
    update.position = Some(1);
    update.seek = Some(7.0);
    rig.send(update).await;
    rig.is_silent("Speakers").await;
    assert_eq!(rig.session(id).await.playback_target, Some(phone()));

    // A client controls the session where it is
    rig.send(rig.to(id, &zone)).await;
    rig.hear("Speakers", 8.0).await;
    let mut update = rig.to(id, &zone);
    update.position = Some(2);
    update.seek = Some(0.0);
    rig.send(update).await;
    let start = Instant::now();
    loop {
        let playback = {
            let players = SERVER_PLAYERS.read().await;
            let playback = players.get(&id).unwrap().1.playback.read().unwrap();
            playback.as_ref().map(|x| (x.position, x.playing))
        };
        if playback == Some((2, true)) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{playback:?}");
        switchy_async::time::sleep(Duration::from_millis(50)).await;
    }
    rig.close().await;
}

/// Somebody presses play while somebody else moves the session: the player is asked to play
/// only after the session has left it.
#[test_log::test(switchy_async::test(real_fs, real_time))]
#[serial_test::serial]
async fn a_player_that_was_left_is_not_started_again() {
    let rig = Rig::new().await;
    let zone = rig.zone("Speakers", true).await;
    let id = rig.playing(&zone, 1.0).await;
    rig.hear("Speakers", 2.0).await;
    let handler = {
        let players = SERVER_PLAYERS.read().await;
        players.get(&id).unwrap().1.clone()
    };
    leave(id, &zone).await.unwrap();
    rig.machine.opened.lock().unwrap().clear();

    let mut update = rig.to(id, &zone);
    update.play = Some(true);
    update.playing = Some(true);
    apply(handler.clone(), update).await.unwrap();

    // A player that starts takes a while until it's heard
    switchy_async::time::sleep(Duration::from_secs(2)).await;
    let is_playing = handler.playback.read().unwrap().as_ref().unwrap().playing;
    assert!(!is_playing);
    rig.is_silent("Speakers").await;
    rig.close().await;
}

/// The player's event has the playlist's ID as 0.
#[test_log::test(switchy_async::test(real_fs, real_time))]
#[serial_test::serial]
async fn a_queue_told_of_by_the_player_is_kept() {
    let rig = Rig::new().await;
    let zone = rig.zone("Speakers", true).await;
    let id = rig.playing(&zone, 0.0).await;
    rig.hear("Speakers", 0.5).await;

    let items = queue(4, 5);
    let handler = {
        let players = SERVER_PLAYERS.read().await;
        players.get(&id).unwrap().1.clone()
    };
    let playlist = items.iter().cloned().map(Into::into).collect();
    handler
        .clone()
        .update_playback(
            true,
            None,
            None,
            None,
            Some(2),
            None,
            None,
            Some(playlist),
            None,
            None,
            Some(id),
            Some(rig.profile.clone()),
            Some(zone),
            true,
            None,
        )
        .await
        .unwrap();

    let start = Instant::now();
    while rig.session(id).await.position != Some(2) {
        assert!(start.elapsed() < Duration::from_secs(10));
        switchy_async::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(rig.session(id).await.playlist.items, items);
    rig.close().await;
}

/// Two clients change the queue at once while the player tells of its progress.
#[test_log::test(switchy_async::test(real_fs, real_time))]
#[serial_test::serial]
async fn updates_at_the_same_time_leave_one_whole_queue() {
    let rig = Rig::new().await;
    let zone = rig.zone("Speakers", true).await;
    let id = rig.playing(&zone, 0.0).await;
    let update = |items| {
        let mut update = rig.to(id, &zone);
        update.playlist = Some(UpdateSessionPlaylist {
            session_playlist_id: 0,
            items,
        });
        rig.server.update_session(update)
    };

    for _ in 0..10 {
        let (one, other) = (queue(4, 20), queue(10, 15));
        let (first, second) = futures_util::join!(update(one.clone()), update(other.clone()));
        first.unwrap();
        second.unwrap();
        let items = rig.session(id).await.playlist.items;
        assert!(items == one || items == other, "{items:?}");
    }
    rig.close().await;
}

/// The client is told why, and the server goes on.
#[test_log::test(switchy_async::test(real_fs, real_time))]
#[serial_test::serial]
async fn a_zone_without_a_usable_output_is_an_error() {
    let mut rig = Rig::new().await;
    let speakers = rig.zone("Speakers", true).await;
    let unplugged = rig.zone("Headphones", true).await;
    let never_there = rig.zone("Amplifier", false).await;
    let id = rig.playing(&speakers, 1.0).await;
    rig.hear("Speakers", 2.0).await;

    rig.server
        .update_session(rig.to(id, &unplugged))
        .await
        .unwrap();
    let error = rig.error().await;
    assert!(
        error.contains("No output of the audio zone \"Zone of Headphones\" is connected"),
        "{error}"
    );
    rig.is_silent("Speakers").await;

    rig.server
        .update_session(rig.to(id, &never_there))
        .await
        .unwrap();
    assert_eq!(
        rig.error().await,
        "Not connected to the server: \"Amplifier\""
    );

    rig.server
        .update_session(rig.to(id, &speakers))
        .await
        .unwrap();
    let (track, from, _) = rig.hear("Speakers", 3.0).await;
    assert_eq!(track, 2);
    assert_near(from, 2.0);
    rig.close().await;
}

/// Sessions on renderers, whose players are shared between them.
#[cfg(feature = "upnp")]
mod upnp {
    use moosicbox_audio_output::AudioOutputInfo;
    use moosicbox_music_api::{MusicApi, SourceToMusicApi};
    use moosicbox_music_models::ApiSource;
    use moosicbox_player::{PlaybackHandler, PlayerSource};
    use moosicbox_upnp::player::UpnpPlayer;

    use super::*;
    use crate::players::upnp::{UPNP_PLAYERS, handle_upnp_playback_update};

    const DESCRIPTION: &str = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <device>
    <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
    <friendlyName>TV</friendlyName>
    <manufacturer>MoosicBox</manufacturer>
    <modelName>Mock</modelName>
    <UDN>uuid:tv</UDN>
    <serviceList><service>
      <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
      <serviceId>urn:upnp-org:serviceId:AVTransport</serviceId>
      <SCPDURL>/scpd.xml</SCPDURL>
      <controlURL>/control</controlURL>
      <eventSubURL>/event</eventSubURL>
    </service></serviceList>
  </device>
</root>"#;

    struct NoMusicApis;

    impl SourceToMusicApi for NoMusicApis {
        fn get(&self, _source: &ApiSource) -> Option<Arc<Box<dyn MusicApi>>> {
            None
        }
    }

    /// The player of a renderer that only describes itself, which the server has found.
    async fn tv() -> UpnpPlayer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let lines = BufReader::new(stream.try_clone().unwrap()).lines();
            for line in lines.map_while(Result::ok) {
                if line.is_empty() {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{DESCRIPTION}",
                DESCRIPTION.len()
            )
            .unwrap();
        });
        let device = switchy_upnp::Device::from_url(url.parse().unwrap())
            .await
            .unwrap();
        let service = switchy_upnp::find_service(&device, "AVTransport")
            .unwrap()
            .clone();
        let player = UpnpPlayer::new(
            Arc::new(Box::new(NoMusicApis)),
            device,
            service,
            PlayerSource::Local,
        );
        let output = AudioOutputInfo::from(player.clone());
        let handler = PlaybackHandler::new(player.clone()).with_playback(player.playback.clone());
        *UPNP_PLAYERS.write().await = vec![(output, player.clone(), handler)];
        player
    }

    /// The session that the playback of `player` is of, and whether it plays.
    fn playback(player: &UpnpPlayer) -> Option<(u64, bool)> {
        let playback = player.playback.read().unwrap();
        playback.as_ref().map(|x| (x.session_id, x.playing))
    }

    /// Checks that the client was told of no error.
    async fn has_no_error(rig: &mut Rig) {
        switchy_async::time::sleep(Duration::from_millis(300)).await;
        while let Ok(message) = rig.messages.try_recv() {
            assert!(!message.contains("PLAYBACK_ERROR"), "{message}");
        }
    }

    #[test_log::test(switchy_async::test(real_fs, real_time))]
    #[serial_test::serial]
    async fn an_idle_session_leaves_the_renderer_to_the_one_that_plays() {
        let mut rig = Rig::new().await;
        let player = tv().await;
        let output = AudioOutputInfo::from(player.clone()).id;
        let tv = rig.zone_of(&output, handle_upnp_playback_update).await;
        let idle = rig.idle(&tv).await;
        let playing = rig.idle(&tv).await;
        let session = rig.session(playing).await;
        let mut handler = UPNP_PLAYERS.read().await[0].2.clone();
        handler
            .init_from_session(rig.profile.clone(), session, &rig.to(playing, &tv))
            .await
            .unwrap();
        player.playback.write().unwrap().as_mut().unwrap().playing = true;

        rig.server
            .update_session(rig.to(idle, &phone()))
            .await
            .unwrap();

        assert_eq!(rig.session(idle).await.playback_target, Some(phone()));
        assert_eq!(playback(&player), Some((playing, true)));
        has_no_error(&mut rig).await;

        // Nor does a session take it along that the renderer never played for
        player.playback.write().unwrap().take();
        let other = rig.idle(&tv).await;
        rig.server
            .update_session(rig.to(other, &phone()))
            .await
            .unwrap();
        assert_eq!(playback(&player), None);
        has_no_error(&mut rig).await;
        UPNP_PLAYERS.write().await.clear();
        rig.close().await;
    }

    #[test_log::test(switchy_async::test(real_fs, real_time))]
    #[serial_test::serial]
    async fn an_idle_session_leaves_a_renderer_that_is_off_without_an_error() {
        let mut rig = Rig::new().await;
        UPNP_PLAYERS.write().await.clear();
        let tv = rig.zone_of("upnp:off", handle_upnp_playback_update).await;
        let id = rig.idle(&tv).await;

        let start = Instant::now();
        rig.server
            .update_session(rig.to(id, &phone()))
            .await
            .unwrap();

        assert!(start.elapsed() < Duration::from_secs(1), "looked for it");
        assert_eq!(rig.session(id).await.playback_target, Some(phone()));
        has_no_error(&mut rig).await;
        rig.close().await;
    }
}
