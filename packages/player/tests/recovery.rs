#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "local")]
//! Playback goes on when a track, the server, or the output fails: `LocalPlayer` plays files
//! and a local server's streams to simulated devices through the real `PlaybackHandler`. The
//! samples heard say which track and frame they are, so what was played is known to the
//! frame.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use atomic_float::AtomicF64;
use moosicbox_audio_output::{AudioOutputInfo, Device, DeviceInfo};
use moosicbox_audio_pipeline::{
    ErrorKind, PipelineError, Sink,
    models::{ChannelLayout, SampleFormat, StreamSpec},
    nodes::{ClockedSink, DeviceCapture},
};
use moosicbox_media_models::MediaItem;
use moosicbox_music_models::{AudioFormat, PlaybackQuality, Track, TrackApiSource};
use moosicbox_player::{
    Playback, PlaybackHandler, PlaybackType, PlayerSource,
    local::{LocalPlayer, OutputDevices},
};
use moosicbox_session::models::RepeatMode;

const RATE: u32 = 44_100;
/// The frames numbered with one value on the left channel.
const PAGE: usize = 20_000;

/// A WAV file of the frames of track `id` from frame `from`: the track and the page on the
/// left, the frame's number in the page (from 1) on the right.
fn wav(id: usize, from: usize, frames: usize) -> Vec<u8> {
    let len = u32::try_from((frames - from) * 4).unwrap();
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
    for frame in from..frames {
        let left = id * 1_000 + frame / PAGE;
        wav.extend(u16::try_from(left).unwrap().to_le_bytes());
        wav.extend(u16::try_from(frame % PAGE + 1).unwrap().to_le_bytes());
    }
    wav
}

fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("recovery_{name}"))
}

/// Track `id`, in the file `name` or (`None`) on the server.
fn track(id: usize, name: Option<&str>) -> MediaItem {
    MediaItem::Track(Track {
        id: (id as u64).into(),
        album_id: (id as u64).into(),
        title: format!("Track {id}"),
        file: name.map(|name| path(name).to_str().unwrap().to_string()),
        format: Some(AudioFormat::Flac),
        track_source: TrackApiSource::Local,
        ..Track::default()
    })
}

/// [`track`] with its file there.
fn file(id: usize, name: &str, frames: usize) -> MediaItem {
    std::fs::write(path(name), wav(id, 0, frames)).unwrap();
    track(id, Some(name))
}

/// Consecutive frames of a track: the track, the first, and the one after the last.
type Run = (usize, usize, usize);

fn runs(capture: &DeviceCapture) -> Vec<Run> {
    let mut runs: Vec<Run> = vec![];
    for frame in capture.samples().as_chunks::<2>().0 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let [left, right] = frame.map(|sample| (sample * 32_768.0).round() as usize);
        if right == 0 {
            continue;
        }
        let (track, at) = (left / 1_000, left % 1_000 * PAGE + right - 1);
        match runs.last_mut() {
            Some((id, _, end)) if *id == track && *end == at => *end += 1,
            _ => runs.push((track, at, at + 1)),
        }
    }
    // The samples of a fade look like frames all over
    runs.retain(|(_, from, end)| end - from > 10);
    runs
}

/// A device that was opened.
struct Opened {
    name: String,
    capture: DeviceCapture,
    unplugged: Arc<AtomicBool>,
}

/// The devices of the machine.
#[derive(Default)]
struct Machine {
    /// Those there are now, the system's default first.
    names: Mutex<Vec<&'static str>>,
    /// Another program has them.
    are_busy: Arc<AtomicBool>,
    opened: Arc<Mutex<Vec<Opened>>>,
}

impl std::fmt::Debug for Machine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Machine").field(&self.names).finish()
    }
}

const SPEC: StreamSpec = StreamSpec::new(RATE, ChannelLayout::Stereo, SampleFormat::F32);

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
            let (opened, are_busy) = (Arc::clone(&self.opened), Arc::clone(&self.are_busy));
            let open = move |spec| {
                if are_busy.load(Ordering::SeqCst) {
                    return Err(PipelineError::new(ErrorKind::Device, "it is busy"));
                }
                let sink =
                    ClockedSink::new(spec, Duration::from_millis(100), Duration::from_millis(5));
                opened.lock().unwrap().push(Opened {
                    name: name.clone(),
                    capture: sink.capture(),
                    unplugged: sink.unplugged(),
                });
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

static ERRORS: Mutex<Vec<(u64, String)>> = Mutex::new(vec![]);
static SESSIONS: AtomicUsize = AtomicUsize::new(1);

struct Rig {
    handler: PlaybackHandler,
    player: LocalPlayer,
    session_id: u64,
    machine: Arc<Machine>,
}

impl Rig {
    /// Plays `items` from the first on the machine's default output, "Speakers".
    async fn play(items: Vec<MediaItem>, source: PlayerSource) -> Self {
        let mut rig = Self::on(&[], items, source).await;
        rig.start().await;
        rig
    }

    /// To play `items` from the first on the `outputs` chosen (the default one if none is) of
    /// a machine with "Speakers", "Headphones", and "Radio".
    async fn on(outputs: &[&str], items: Vec<MediaItem>, source: PlayerSource) -> Self {
        moosicbox_player::on_playback_error(|playback, error| {
            let error = (playback.session_id, error.to_string());
            let mut errors = ERRORS.lock().unwrap();
            // Every rig adds a listener
            if !errors.contains(&error) {
                errors.push(error);
            }
        });
        let machine = Arc::new(Machine::default());
        *machine.names.lock().unwrap() = vec!["Speakers", "Headphones", "Radio"];
        let outputs = outputs
            .iter()
            .map(|name| AudioOutputInfo {
                id: format!("test:{name}"),
                name: (*name).to_string(),
                spec: SPEC,
            })
            .collect();
        let playback_type = if matches!(source, PlayerSource::Local) {
            PlaybackType::File
        } else {
            PlaybackType::Stream
        };
        let player = LocalPlayer::new(source, Some(playback_type))
            .await
            .unwrap()
            .with_outputs(outputs)
            .with_devices(Arc::clone(&machine) as Arc<dyn OutputDevices>);
        let session_id = SESSIONS.fetch_add(1, Ordering::SeqCst) as u64;
        player.playback.write().unwrap().replace(Playback::new(
            items,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::new(AudioFormat::Source),
            session_id,
            "master".to_string(),
            None,
        ));
        let handler = PlaybackHandler::new(player.clone()).with_playback(player.playback.clone());
        player
            .playback_handler
            .write()
            .unwrap()
            .replace(handler.clone());
        Self {
            handler,
            player,
            session_id,
            machine,
        }
    }

    async fn start(&mut self) {
        self.handler
            .play_playback(None, Some(moosicbox_player::DEFAULT_PLAYBACK_RETRY_OPTIONS))
            .await
            .unwrap();
    }

    fn playback(&self) -> Playback {
        self.player.playback.read().unwrap().clone().unwrap()
    }

    fn runs(&self, device: usize) -> Vec<Run> {
        let devices = self.machine.opened.lock().unwrap();
        devices
            .get(device)
            .map_or_else(Vec::new, |x| runs(&x.capture))
    }

    /// The names of the devices opened so far.
    fn opened(&self) -> Vec<String> {
        let devices = self.machine.opened.lock().unwrap();
        devices.iter().map(|x| x.name.clone()).collect()
    }

    /// The device opened as `device`-th is gone.
    fn unplug(&self, device: usize) {
        let opened = &self.machine.opened.lock().unwrap()[device];
        opened.unplugged.store(true, Ordering::SeqCst);
        let mut names = self.machine.names.lock().unwrap();
        names.retain(|name| *name != opened.name);
    }

    fn errors(&self) -> Vec<String> {
        let errors = ERRORS.lock().unwrap();
        errors
            .iter()
            .filter(|(session_id, _)| *session_id == self.session_id)
            .map(|(_, error)| error.clone())
            .collect()
    }

    async fn wait_until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(
                start.elapsed() < Duration::from_secs(50),
                "timed out waiting until {what}: playing={} position={} errors={:?} {:?}",
                self.playback().playing,
                self.playback().position,
                self.errors(),
                self.runs(0)
            );
            switchy_async::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn wait_for_the_end(&self) {
        self.wait_until("playback ended", |rig| !rig.playback().playing)
            .await;
    }

    async fn close(self) {
        if let Some(session) = self.player.current_session() {
            session.close().await;
        }
    }
}

/// A missing and a corrupt file between others are reported with what is wrong, and left
/// out: the others play whole.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn bad_files_are_reported_and_skipped() {
    std::fs::write(path("corrupt.flac"), vec![0x5a; 100_000]).unwrap();
    let rig = Rig::play(
        vec![
            file(1, "skip_1.wav", 30_000),
            track(2, Some("skip_missing.wav")),
            file(3, "skip_3.wav", 25_000),
            track(4, Some("corrupt.flac")),
            file(5, "skip_5.wav", 30_000),
        ],
        PlayerSource::Local,
    )
    .await;
    rig.wait_for_the_end().await;
    assert_eq!(
        rig.runs(0),
        [(1, 0, 30_000), (3, 0, 25_000), (5, 0, 30_000)]
    );
    assert_eq!(rig.opened().len(), 1);
    let errors = rig.errors();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[0].starts_with("\"Track 2\" can't be played: "));
    assert!(errors[0].contains("No such file"), "{errors:?}");
    assert!(errors[1].starts_with("\"Track 4\" can't be played: "));
    assert_eq!(rig.playback().position, 4);
    rig.close().await;
}

/// When nothing in the queue can be played, it is gone through once, however it repeats. A
/// track that is there again plays when asked for.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_queue_of_bad_files_is_tried_once() {
    for (repeat, name) in [
        (RepeatMode::Off, "off"),
        (RepeatMode::All, "all"),
        (RepeatMode::One, "one"),
    ] {
        let names = [1, 2, 3].map(|id| format!("bad_{name}_{id}.wav"));
        for name in &names {
            let _ = std::fs::remove_file(path(name));
        }
        let mut rig = Rig::play(
            vec![
                track(1, Some(&names[0])),
                track(2, Some(&names[1])),
                track(3, Some(&names[2])),
            ],
            PlayerSource::Local,
        )
        .await;
        rig.handler.set_repeat(repeat);
        rig.wait_for_the_end().await;
        // Nothing goes on behind its back
        switchy_async::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(rig.errors().len(), 3, "{name}: {:?}", rig.errors());
        assert!(!rig.playback().playing);
        assert_eq!(rig.playback().position, 2);

        rig.handler.set_repeat(RepeatMode::Off);
        file(3, &names[2], 20_000);
        rig.start().await;
        rig.wait_for_the_end().await;
        let last = rig.opened().len() - 1;
        assert_eq!(rig.runs(last), [(3, 0, 20_000)], "{name}");
        rig.close().await;
    }
}

/// How the server fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// Connections stay open, and nothing is sent.
    Stall,
    /// Connections are closed.
    Reset,
    /// Requests are answered with a 500.
    Error,
    /// Track 1 always breaks off there, as if it were damaged.
    Damaged,
    /// Track 1 isn't there, and answered with a 404.
    Missing,
}

/// The frames of the server's tracks: 6 s.
const FRAMES: usize = 264_600;

/// A server of tracks that fails for `outage` once it has sent `after` bytes of track 1.
/// With `ranges`, it serves byte ranges, else (as a transcode) only from a time.
struct Server {
    fault: Fault,
    after: usize,
    outage: Duration,
    ranges: bool,
    failed_at: Mutex<Option<Instant>>,
    /// The outage is over.
    is_back: AtomicBool,
    requests: AtomicUsize,
    /// The tracks it was asked for the audio of.
    sent: Mutex<Vec<usize>>,
}

impl Server {
    fn new(fault: Fault, after: usize, outage: Duration) -> Self {
        Self {
            fault,
            after,
            outage,
            ranges: true,
            failed_at: Mutex::default(),
            is_back: AtomicBool::new(false),
            requests: AtomicUsize::new(0),
            sent: Mutex::default(),
        }
    }

    fn start(self) -> (PlayerSource, Arc<Self>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let server = Arc::new(self);
        let answering = Arc::clone(&server);
        std::thread::spawn(move || {
            let server = answering;
            for stream in listener.incoming().map_while(Result::ok) {
                let server = Arc::clone(&server);
                // The client may go away at any time
                std::thread::spawn(move || drop(server.answer(stream)));
            }
        });
        let source = PlayerSource::Remote {
            host,
            query: None,
            headers: None,
        };
        (source, server)
    }

    fn fail(&self, mut stream: TcpStream) -> std::io::Result<()> {
        match self.fault {
            Fault::Stall => std::thread::sleep(Duration::from_secs(120)),
            Fault::Reset | Fault::Damaged => {}
            Fault::Missing => write!(
                stream,
                "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            )?,
            Fault::Error => write!(
                stream,
                "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            )?,
        }
        Ok(())
    }

    fn answer(&self, mut stream: TcpStream) -> std::io::Result<()> {
        let mut lines = BufReader::new(stream.try_clone()?).lines();
        let request = lines.next().unwrap_or_else(|| Ok(String::new()))?;
        let mut start = None;
        let mut is_probe = false;
        for line in lines {
            let line = line?.to_lowercase();
            if line.is_empty() {
                break;
            }
            if let Some(range) = line.strip_prefix("range: bytes=") {
                is_probe = range == "0-0";
                start = range.split('-').next().and_then(|x| x.parse().ok());
            }
        }
        self.requests.fetch_add(1, Ordering::SeqCst);
        let failed_at = *self.failed_at.lock().unwrap();
        let is_out = failed_at.is_some_and(|at| at.elapsed() < self.outage)
            && !self.is_back.load(Ordering::SeqCst);
        if is_out && self.fault != Fault::Damaged {
            return self.fail(stream);
        }
        let query = |name: &str| {
            let (_, query) = request.split(' ').nth(1)?.split_once('?')?;
            let mut pairs = query.split('&').filter_map(|x| x.split_once('='));
            pairs.find(|(key, _)| *key == name).map(|(_, value)| value)
        };
        let id: usize = query("id").and_then(|x| x.parse().ok()).unwrap_or(1);
        if id == 1 && self.fault == Fault::Missing {
            return self.fail(stream);
        }
        let seek: f64 = query("seek").and_then(|x| x.parse().ok()).unwrap_or(0.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let body = wav(id, (seek * f64::from(RATE)).round() as usize, FRAMES);
        let start = start.filter(|_| self.ranges);
        let (status, from) = start.map_or(("200 OK", 0), |start| ("206 Partial Content", start));
        write!(stream, "HTTP/1.1 {status}\r\nconnection: close\r\n")?;
        if self.ranges {
            write!(stream, "content-length: {}\r\n", body.len() - from)?;
        } else {
            write!(stream, "transfer-encoding: chunked\r\n")?;
        }
        write!(stream, "\r\n")?;
        if !request.starts_with("GET") || is_probe {
            return Ok(());
        }
        self.sent.lock().unwrap().push(id);
        let mut at = from;
        for chunk in body[from..].chunks(8_192) {
            let fails = failed_at.is_none() || self.fault == Fault::Damaged;
            if id == 1 && at >= self.after && fails {
                self.failed_at.lock().unwrap().replace(Instant::now());
                if self.fault == Fault::Stall {
                    return self.fail(stream);
                }
                return Ok(());
            }
            if self.ranges {
                stream.write_all(chunk)?;
            } else {
                write!(stream, "{:x}\r\n", chunk.len())?;
                stream.write_all(chunk)?;
                write!(stream, "\r\n")?;
            }
            at += chunk.len();
        }
        if !self.ranges {
            write!(stream, "0\r\n\r\n")?;
        }
        Ok(())
    }
}

/// Plays two tracks of a server that fails for `seconds` once it sent `after` bytes of the
/// first; what is heard.
async fn through_an_outage(fault: Fault, seconds: u64, after: usize, ranges: bool) -> Vec<Run> {
    let mut server = Server::new(fault, after, Duration::from_secs(seconds));
    server.ranges = ranges;
    let items = vec![track(1, None), track(2, None)];
    let rig = Rig::play(items, server.start().0).await;
    rig.wait_until("the second track plays", |rig| {
        rig.runs(0).last().is_some_and(|run| run.0 == 2)
    })
    .await;
    assert_eq!(rig.errors(), [""; 0], "{fault:?} for {seconds} s");
    let runs = rig.runs(0);
    rig.close().await;
    runs
}

/// The server fails while a track plays: the track goes on where it was once the server is
/// back, without a frame missing or heard twice.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_short_outage_is_bridged() {
    futures::future::join_all(
        [Fault::Stall, Fault::Reset, Fault::Error].map(|fault| async move {
            let runs = through_an_outage(fault, 5, 500_000, true).await;
            assert_eq!(runs[0], (1, 0, FRAMES), "{fault:?}: {runs:?}");
            assert_eq!(runs.len(), 2, "{fault:?}: {runs:?}");
        }),
    )
    .await;
}

/// As [`a_short_outage_is_bridged`], for longer.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_longer_outage_is_bridged() {
    futures::future::join_all(
        [Fault::Stall, Fault::Reset, Fault::Error].map(|fault| async move {
            let runs = through_an_outage(fault, 20, 500_000, true).await;
            assert_eq!(runs[0], (1, 0, FRAMES), "{fault:?}: {runs:?}");
            assert_eq!(runs.len(), 2, "{fault:?}: {runs:?}");
        }),
    )
    .await;
}

/// The server fails before it sent anything.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn an_outage_at_the_start_is_bridged() {
    let runs = through_an_outage(Fault::Error, 5, 0, true).await;
    assert_eq!(runs[0], (1, 0, FRAMES), "{runs:?}");
}

/// A stream the server can't continue at a byte offset (a transcode) is asked for again
/// from the time it was at.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_transcode_goes_on_after_an_outage() {
    let runs = through_an_outage(Fault::Reset, 5, 500_000, false).await;
    // The server is told the time to the millisecond
    let [(1, 0, end), (1, from, FRAMES), (2, 0, _)] = runs[..] else {
        panic!("{runs:?}");
    };
    assert!(end > 100_000 && end.abs_diff(from) <= 44, "{runs:?}");
}

/// Longer than the player asks a server again.
const FOR_LONG: Duration = Duration::from_secs(600);

/// An outage too long to be bridged stops playback where it is, with the reason and the queue
/// as it was; it plays on from there when asked to.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_long_outage_stops_playback_where_it_is() {
    let (source, server) = Server::new(Fault::Reset, 500_000, FOR_LONG).start();
    let mut rig = Rig::play(vec![track(1, None), track(2, None)], source).await;
    rig.wait_for_the_end().await;
    let errors = rig.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].starts_with("\"Track 1\" can't be played now, the server can't be reached: "),
        "{errors:?}"
    );
    assert!(!errors[0].contains('?'), "{errors:?}");
    let playback = rig.playback();
    assert_eq!((playback.position, playback.items.len()), (0, 2));
    let [(1, 0, heard)] = rig.runs(0)[..] else {
        panic!("{:?}", rig.runs(0));
    };
    assert!(heard > 100_000, "{heard}");

    server.is_back.store(true, Ordering::SeqCst);
    // Playing on, whether the output was let go yet or not
    rig.handler.resume(None).await.unwrap();
    rig.wait_for_the_end().await;
    let device = rig.opened().len() - 1;
    let runs = rig.runs(device);
    let [.., (1, from, FRAMES), (2, 0, FRAMES)] = runs[..] else {
        panic!("{runs:?}");
    };
    // The position is known to about 0.1 s (0.2 s on a busy machine)
    assert!(from <= heard && heard - from < 13_230, "{heard} {from}");
    assert_eq!(rig.errors().len(), 1);
    rig.close().await;
}

/// Connecting to the server again, as with other credentials, doesn't break what plays, and
/// the player still takes commands. What it plays next comes from the new source.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_player_goes_on_from_another_source() {
    let (source, _server) = Server::new(Fault::Reset, usize::MAX, Duration::ZERO).start();
    let (next, next_server) = Server::new(Fault::Reset, usize::MAX, Duration::ZERO).start();
    let mut rig = Rig::play(vec![track(1, None), track(2, None)], source).await;
    rig.wait_until("it plays", |rig| rig.playback().progress > 0.5)
        .await;

    assert!(rig.handler.change_source(&next));
    let progress = rig.playback().progress;
    rig.wait_until("it plays on", |rig| {
        rig.playback().progress > progress + 0.5
    })
    .await;
    assert_eq!(rig.opened().len(), 1);

    rig.handler.pause(None).await.unwrap();
    switchy_async::time::sleep(Duration::from_millis(500)).await;
    let heard = rig.runs(0);
    switchy_async::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(rig.runs(0), heard);

    // It goes on in place, so only what was queued anew comes from the new source
    rig.handler.resume(None).await.unwrap();
    rig.wait_until("the second track plays", |rig| {
        rig.runs(0).last().is_some_and(|run| run.0 == 2)
    })
    .await;
    // To its end, though the pause faded it out
    let heard = rig.runs(0);
    let first = heard.iter().rfind(|run| run.0 == 1).unwrap();
    assert_eq!(first.2, FRAMES, "{heard:?}");
    // Even if the one before had sent it ahead
    assert_eq!(*next_server.sent.lock().unwrap(), [2]);
    assert_eq!(rig.errors(), [""; 0]);
    rig.close().await;
}

/// Paused while the server is gone for long: the track goes on once both are over, and isn't
/// left out.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_track_paused_through_an_outage_goes_on() {
    let (source, server) = Server::new(Fault::Reset, 500_000, FOR_LONG).start();
    let mut rig = Rig::play(vec![track(1, None), track(2, None)], source).await;
    rig.wait_until("it plays", |rig| rig.playback().progress > 1.0)
        .await;
    rig.wait_until("the server fails", |_| {
        server.failed_at.lock().unwrap().is_some()
    })
    .await;
    rig.handler.pause(None).await.unwrap();
    // Reading ahead is given up meanwhile, without a word
    switchy_async::time::sleep(Duration::from_secs(36)).await;
    assert_eq!(rig.errors(), [""; 0]);
    let requests = server.requests.load(Ordering::SeqCst);
    assert!(requests >= 9, "{requests}");

    server.is_back.store(true, Ordering::SeqCst);
    rig.handler.resume(None).await.unwrap();
    rig.wait_until("the second track plays", |rig| {
        rig.runs(0).last().is_some_and(|run| run.0 == 2)
    })
    .await;
    assert_eq!(rig.errors(), [""; 0]);
    // All of it, but for what faded out and in at the pause
    let runs = rig.runs(0);
    let [first @ .., (2, 0, _)] = &runs[..] else {
        panic!("{runs:?}");
    };
    let mut heard = 0_usize;
    for (track, from, to) in first {
        assert_eq!(*track, 1, "{runs:?}");
        assert!(heard.abs_diff(*from) < 13_230, "{runs:?}");
        heard = *to;
    }
    assert_eq!(heard, FRAMES, "{runs:?}");
    rig.close().await;
}

/// A track the server doesn't have is left out.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_track_missing_on_the_server_is_skipped() {
    let (source, _server) = Server::new(Fault::Missing, 0, FOR_LONG).start();
    let rig = Rig::play(vec![track(1, None), track(2, None)], source).await;
    rig.wait_for_the_end().await;
    let errors = rig.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("NOT_FOUND"), "{errors:?}");
    assert_eq!(rig.runs(0), [(2, 0, FRAMES)]);
    rig.close().await;
}

/// A damaged track that repeats is played as far as it goes, once: nothing of it is heard
/// again when playback stops.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_damaged_track_on_repeat_is_heard_once() {
    futures::future::join_all([RepeatMode::One, RepeatMode::All].map(|repeat| async move {
        let (source, _server) = Server::new(Fault::Damaged, 500_000, FOR_LONG).start();
        let mut rig = Rig::on(&[], vec![track(1, None)], source).await;
        rig.handler.set_repeat(repeat);
        rig.start().await;
        rig.wait_for_the_end().await;
        switchy_async::time::sleep(Duration::from_secs(1)).await;
        assert!(!rig.playback().playing);
        let errors = rig.errors();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].starts_with("\"Track 1\" can't be played: "));
        let runs = rig.runs(0);
        assert!(matches!(runs[..], [(1, 0, 100_000..)]), "{runs:?}");
        rig.close().await;
    }))
    .await;
}

/// A server that is gone isn't asked any more once playback stopped.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn stopping_ends_the_requests() {
    let server = Server::new(Fault::Reset, 0, FOR_LONG);
    server.failed_at.lock().unwrap().replace(Instant::now());
    let (source, server) = server.start();
    let mut rig = Rig::play(vec![track(1, None), track(2, None)], source).await;
    // It is asked again after half a second, one, two, and four
    rig.wait_until("the server was asked", |_| {
        server.requests.load(Ordering::SeqCst) >= 3
    })
    .await;
    rig.handler.stop(None).await.unwrap();
    // One may be on its way
    switchy_async::time::sleep(Duration::from_millis(200)).await;
    let requests = server.requests.load(Ordering::SeqCst);
    switchy_async::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(server.requests.load(Ordering::SeqCst), requests);
    rig.close().await;
}

/// The system's default output is lost, also after a pause: playback goes on where it was on
/// the new default one, and says so.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_lost_default_output_is_replaced() {
    let mut rig = Rig::play(vec![file(1, "lost.wav", 100_000)], PlayerSource::Local).await;
    rig.wait_until("it plays", |rig| rig.playback().progress > 0.5)
        .await;
    rig.handler.pause(None).await.unwrap();
    switchy_async::time::sleep(Duration::from_millis(300)).await;
    rig.handler.resume(None).await.unwrap();
    rig.wait_until("it plays on", |rig| rig.playback().progress > 1.0)
        .await;
    rig.unplug(0);
    rig.wait_for_the_end().await;
    assert_eq!(rig.opened(), ["Speakers", "Headphones"]);
    assert_eq!(
        rig.errors(),
        [
            "The audio output \"Speakers\" stopped playing. Playback goes on with the audio output \"Headphones\"."
        ]
    );
    let heard = rig.runs(0).last().unwrap().2;
    let runs = rig.runs(1);
    let [(1, from, 100_000)] = runs[..] else {
        panic!("{runs:?}");
    };
    // The position is known to about 0.1 s (0.2 s on a busy machine)
    assert!(from <= heard && heard - from < 13_230, "{heard} {from}");
    rig.close().await;
}

/// An output the user chose is lost: playback stops where it is and never goes on elsewhere,
/// but on that output once it is back.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_lost_chosen_output_is_waited_for() {
    let items = vec![file(1, "chosen.wav", 100_000)];
    let mut rig = Rig::on(&["Headphones"], items, PlayerSource::Local).await;
    rig.start().await;
    rig.wait_until("it plays", |rig| rig.playback().progress > 1.0)
        .await;
    rig.unplug(0);
    rig.wait_for_the_end().await;
    let mut errors =
        vec!["The audio output \"Headphones\" stopped playing. Playback is paused.".to_string()];
    assert_eq!(rig.errors(), errors);
    let progress = rig.playback().progress;
    assert!(progress > 1.0);

    rig.handler.resume(None).await.unwrap();
    rig.wait_for_the_end().await;
    errors.push("The audio output \"Headphones\" is not connected".to_string());
    assert_eq!(rig.errors(), errors);
    assert!((rig.playback().progress - progress).abs() < f64::EPSILON);
    assert_eq!(rig.opened(), ["Headphones"]);

    rig.machine.names.lock().unwrap().push("Headphones");
    rig.handler.resume(None).await.unwrap();
    rig.wait_for_the_end().await;
    assert_eq!(rig.errors(), errors);
    assert_eq!(rig.opened(), ["Headphones", "Headphones"]);
    let runs = rig.runs(1);
    assert!(matches!(runs[..], [(1, 44_100.., 100_000)]), "{runs:?}");
    rig.close().await;
}

/// An output that is busy when playback starts is an error, not a reason to play elsewhere.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_busy_output_is_not_replaced() {
    let items = vec![file(1, "busy.wav", 20_000)];
    let mut rig = Rig::on(&["Headphones"], items, PlayerSource::Local).await;
    rig.machine.are_busy.store(true, Ordering::SeqCst);
    rig.start().await;
    rig.wait_for_the_end().await;
    let errors = rig.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("\"Headphones\" can't be opened: it is busy"));
    assert_eq!(rig.opened(), [""; 0]);
    rig.close().await;
}

/// Without any output left, playback stops with an error where it was, and goes on there
/// when asked to once there is one.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn playback_pauses_without_an_output() {
    let mut rig = Rig::play(vec![file(1, "none.wav", 100_000)], PlayerSource::Local).await;
    rig.wait_until("it plays", |rig| rig.playback().progress > 1.0)
        .await;
    rig.machine.names.lock().unwrap().truncate(1);
    rig.unplug(0);
    rig.wait_for_the_end().await;
    assert_eq!(rig.errors(), ["No audio outputs"]);
    assert!(rig.playback().progress > 1.0);

    rig.machine.names.lock().unwrap().push("Radio");
    rig.handler.resume(None).await.unwrap();
    rig.wait_for_the_end().await;
    let runs = rig.runs(1);
    assert!(matches!(runs[..], [(1, 44_100.., 100_000)]), "{runs:?}");
    // The output lost back then isn't news any more
    assert_eq!(rig.errors(), ["No audio outputs"]);
    rig.close().await;
}

/// The longest silence `capture` has between what is heard, in frames.
fn longest_gap(capture: &DeviceCapture) -> usize {
    let samples = capture.samples();
    let frames = samples.as_chunks::<2>().0;
    let is_silent: Vec<_> = frames.iter().map(|frame| *frame == [0.0; 2]).collect();
    let heard = is_silent.split(|silent| *silent).filter(|x| !x.is_empty());
    let (heard, silent) = (
        heard.count(),
        is_silent.split(|silent| !silent).map(<[bool]>::len),
    );
    // Not before and after everything
    let inner = silent
        .filter(|len| *len > 0)
        .skip(1)
        .take(heard.saturating_sub(1));
    inner.max().unwrap_or(0)
}

/// The first output of a zone is lost: the others play on without a gap, and so does the
/// queue.
#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_zone_plays_on_without_its_first_output() {
    let items = vec![
        file(1, "zone_1.wav", 200_000),
        file(2, "zone_2.wav", 50_000),
    ];
    let mut rig = Rig::on(&["Headphones", "Radio"], items, PlayerSource::Local).await;
    rig.start().await;
    rig.wait_until("it plays", |rig| rig.playback().progress > 0.5)
        .await;
    rig.unplug(0);
    rig.wait_for_the_end().await;
    assert_eq!(rig.runs(1), [(1, 0, 200_000), (2, 0, 50_000)]);
    let gap = longest_gap(&rig.machine.opened.lock().unwrap()[1].capture);
    // Some for a machine that is busy
    assert!(gap < 13_230, "{gap}");
    assert_eq!(
        rig.errors(),
        ["The audio output \"Headphones\" stopped playing. The other outputs play on."]
    );
    assert_eq!(rig.playback().position, 1);
    assert_eq!(rig.opened(), ["Headphones", "Radio"]);
    rig.close().await;
}
