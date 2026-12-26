//! Downloads whose source, connection, or server fails partway, against a local HTTP
//! server that fails as it's told to.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use moosicbox_media_api::{MediaApis, test_utils::FakeMusicApi};
use moosicbox_music_api::models::{
    AudioCodec, AudioQualityTier, ContainerFormat, MediaRef, MediaStreamSource, StreamFormat,
};
use moosicbox_music_models::{Album, ApiSource, Track, id::Id};
use moosicbox_schema::get_sqlite_library_migrations;
use pretty_assertions::assert_eq;
use switchy_database::{profiles::LibraryDatabase, query::FilterableQuery as _};
use switchy_schema_test_utils::MigrationTestBuilder;

use crate::{
    DownloadApiSource, DownloadOutcome, DownloadRequest, MoosicboxDownloader,
    create_download_tasks,
    db::{
        get_download_task,
        models::{CreateDownloadTask, DownloadItem, DownloadTask, DownloadTaskState},
    },
    download, existing_download_queue,
    fetch::{Progress, fetch_stream},
    partial::PartialDownload,
    queue::{DownloadQueue, RetryPolicy},
    resume_downloads, stop_downloads,
};

/// The profiles whose queues the tests use, one test each.
const RESTARTED: &str = "recovery_restart";
const UNREADABLE: &str = "recovery_unreadable";
const FIRST: &str = "recovery_first";
const SECOND: &str = "recovery_second";
const KILLED: &str = "recovery_killed";

/// Where [`the_process_to_kill`] has its library, saves to, and downloads from.
const CHILD_LIBRARY: &str = "MOOSICBOX_TEST_DOWNLOADER_LIBRARY";
const CHILD_FOLDER: &str = "MOOSICBOX_TEST_DOWNLOADER_FOLDER";
const CHILD_SERVER: &str = "MOOSICBOX_TEST_DOWNLOADER_SERVER";

/// How the server answers a request.
#[derive(Debug, Clone, Copy)]
enum Answer {
    /// With the range asked for.
    Range,
    /// With everything, whatever range is asked for.
    Whole,
    /// As [`Self::Range`], but the connection is lost after so many bytes.
    Cut(usize),
    /// As [`Self::Range`], but nothing comes after so many bytes.
    Stall(usize),
    /// With a status and nothing else.
    Status(u16),
    /// With the range that starts so many bytes earlier.
    Early(usize),
    /// As [`Self::Range`], as a server that calls the content's version this.
    Mirror(&'static str),
}

/// A file the server has.
struct Served {
    body: Vec<u8>,
    etag: String,
    /// How the next requests are answered; the last one repeats.
    answers: VecDeque<Answer>,
    /// The first byte each request so far asked for.
    starts: Vec<usize>,
}

/// An HTTP server, stopped with the test's process.
#[derive(Clone)]
struct Server {
    address: String,
    files: Arc<Mutex<BTreeMap<String, Served>>>,
}

impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Self {
            address: format!("http://{}", listener.local_addr().unwrap()),
            files: Arc::new(Mutex::new(BTreeMap::new())),
        };
        let serving = server.clone();
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let server = serving.clone();
                std::thread::spawn(move || server.answer(socket));
            }
        });
        server
    }

    /// Has `body` at `path`, whose requests are answered with `answers`.
    fn serve(&self, path: &str, body: Vec<u8>, etag: &str, answers: &[Answer]) {
        let served = Served {
            body,
            etag: etag.to_string(),
            answers: answers.iter().copied().collect(),
            starts: vec![],
        };
        self.files.lock().unwrap().insert(path.to_string(), served);
    }

    /// The first byte of each range asked of `path` so far.
    fn starts(&self, path: &str) -> Vec<usize> {
        self.files.lock().unwrap()[path].starts.clone()
    }

    #[allow(clippy::significant_drop_tightening)]
    fn answer(&self, mut socket: TcpStream) -> Option<()> {
        let mut request = vec![];
        let mut byte = [0];
        while !request.ends_with(b"\r\n\r\n") {
            socket.read_exact(&mut byte).ok()?;
            request.push(byte[0]);
        }
        let request = String::from_utf8(request).ok()?.to_lowercase();
        let mut line = request.split(' ');
        let (method, path) = (line.next()?, line.next()?.to_string());
        let range = request
            .lines()
            .find_map(|line| line.strip_prefix("range: bytes="))
            .and_then(|range| range.split_once('-'))
            .map(|(start, end)| (start.parse::<usize>().unwrap(), end.parse::<usize>().ok()));

        let (answer, body, etag) = {
            let mut files = self.files.lock().unwrap();
            let served = files.get_mut(&path)?;
            let answer = if method == "head" {
                Answer::Whole
            } else {
                served.starts.push(range.map_or(0, |(start, _)| start));
                match served.answers.len() {
                    1 => served.answers[0],
                    _ => served.answers.pop_front()?,
                }
            };
            (answer, served.body.clone(), served.etag.clone())
        };

        if let Answer::Status(status) = answer {
            let head =
                format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return socket.write_all(head.as_bytes()).ok();
        }
        let len = body.len();
        let (status, content_range, bytes) = match (answer, range) {
            (Answer::Whole, _) | (_, None) => (200, String::new(), &body[..]),
            (_, Some((start, end))) => {
                let early = if let Answer::Early(early) = answer {
                    early
                } else {
                    0
                };
                let start = start.saturating_sub(early);
                let end = end.map_or(len, |end| len.min(end + 1));
                (
                    206,
                    format!("Content-Range: bytes {start}-{}/{len}\r\n", end - 1),
                    &body[start..end],
                )
            }
        };
        let etag = match answer {
            Answer::Mirror(etag) => etag.to_string(),
            _ => etag,
        };
        let head = format!(
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{content_range}ETag: \"{etag}\"\r\nConnection: close\r\n\r\n",
            bytes.len()
        );
        socket.write_all(head.as_bytes()).ok()?;
        if method == "head" {
            return Some(());
        }
        match answer {
            Answer::Cut(sent) => socket.write_all(&bytes[..sent.min(bytes.len())]).ok(),
            Answer::Stall(sent) => {
                socket.write_all(&bytes[..sent.min(bytes.len())]).ok()?;
                // Until the client gives up
                let _ = socket.read(&mut byte);
                Some(())
            }
            _ => socket.write_all(bytes).ok(),
        }
    }
}

fn source() -> ApiSource {
    ApiSource::register("DownloaderRecovery", "Downloader Recovery")
}

/// An id as sources other than the library have them.
fn item_id(id: u64) -> Id {
    Id::String(id.to_string())
}

/// The MP3 every track is, unless a test says otherwise.
fn mp3() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/test/test.mp3")).unwrap()
}

fn track(id: u64, album: &str) -> Track {
    Track {
        id: item_id(id),
        number: u32::try_from(id).unwrap(),
        title: format!("Track {id}"),
        album: album.to_string(),
        artist: "Artist".to_string(),
        date_released: Some("2020-01-02T00:00:00Z".to_string()),
        api_source: source(),
        ..Track::default()
    }
}

/// Track `id`'s stream, at `path` of the server.
fn stream(server: &Server, path: &str, id: u64) -> MediaStreamSource {
    MediaStreamSource::RemoteUrl {
        url: format!("{}{path}", server.address),
        format: StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3),
        media: MediaRef::track(item_id(id), source()),
        headers: None,
        expires_at: None,
    }
}

/// An account at the source whose tracks (named `album`'s) are at `paths` of the server,
/// by id from 1.
fn account(server: &Server, album: &str, paths: &[&str]) -> MediaApis {
    let ids = 1..=u64::try_from(paths.len()).unwrap();
    let mut api =
        FakeMusicApi::new(source()).with_tracks(ids.clone().map(|id| track(id, album)).collect());
    for (id, path) in ids.zip(paths) {
        api = api.with_streams(item_id(id), vec![stream(server, path, id)]);
    }
    MediaApis::from_apis([api.boxed()], [])
}

async fn library() -> LibraryDatabase {
    library_at(None).await
}

async fn library_at(path: Option<&Path>) -> LibraryDatabase {
    let database: Arc<Box<dyn switchy_database::Database>> = Arc::new(
        switchy::database_connection::init_sqlite_sqlx(path)
            .await
            .unwrap(),
    );
    MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
        .with_table_name("__moosicbox_schema_migrations")
        .run(&**database)
        .await
        .unwrap();
    LibraryDatabase { database }
}

/// A queue that tries a task three times, without much of a wait.
fn queue(db: &LibraryDatabase, apis: &MediaApis) -> DownloadQueue {
    DownloadQueue::new()
        .with_scan(false)
        .with_database(db.clone())
        .with_downloader(Box::new(MoosicboxDownloader::new(db.clone(), apis.clone())))
        .with_retry_policy(RetryPolicy {
            attempts: 3,
            first_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(20),
        })
}

/// Creates the task of downloading track `id` into `directory`.
async fn track_task(db: &LibraryDatabase, directory: &Path, id: u64) -> DownloadTask {
    let item = DownloadItem::Track {
        source: DownloadApiSource::Api(source()),
        track_id: item_id(id),
        quality: AudioQualityTier::Highest,
        artist_id: item_id(1),
        artist: "Artist".to_string(),
        album_id: item_id(1),
        album: "Album".to_string(),
        title: format!("Track {id}"),
        contains_cover: false,
    };
    create_task(db, item, &track_path(directory, id)).await
}

async fn create_task(db: &LibraryDatabase, item: DownloadItem, path: &Path) -> DownloadTask {
    let file_path = path.to_str().unwrap().to_string();
    create_download_tasks(db, vec![CreateDownloadTask { item, file_path }])
        .await
        .unwrap()
        .remove(0)
}

fn track_path(directory: &Path, id: u64) -> PathBuf {
    directory.join(format!("{id}.mp3"))
}

/// Waits until `check` finds what it looks for.
async fn eventually<T, F: Future<Output = Option<T>>>(what: &str, check: impl Fn() -> F) -> T {
    for _ in 0..1000 {
        if let Some(found) = check().await {
            return found;
        }
        switchy_async::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never happened: {what}");
}

/// The task with `id` once it's in `state`.
async fn task_in(db: &LibraryDatabase, id: u64, state: DownloadTaskState) -> DownloadTask {
    eventually(&format!("task {id} is {state:?}"), || async {
        let task = get_download_task(db, id).await.unwrap().unwrap();
        assert!(
            task.state == state || task.state != DownloadTaskState::Error,
            "{:?}",
            task.error
        );
        (task.state == state).then_some(task)
    })
    .await
}

/// Runs `task` in `queue` until it ends.
async fn run(db: &LibraryDatabase, queue: &mut DownloadQueue, task: DownloadTask) -> DownloadTask {
    let id = task.id;
    queue.add_task_to_queue(task).await;
    queue.process();
    eventually("the task ends", || async {
        let task = get_download_task(db, id).await.unwrap().unwrap();
        let ended = matches!(
            task.state,
            DownloadTaskState::Finished | DownloadTaskState::Error | DownloadTaskState::Cancelled
        );
        // It's stored as ended just before it leaves the queue
        (ended && queue.current_task().await.is_none()).then_some(task)
    })
    .await
}

/// The names in `directory`, temporary files too.
fn files(directory: &Path) -> Vec<String> {
    let mut files = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    files.sort();
    files
}

/// `audio` without the ID3 tag it may start with.
fn untagged_bytes(audio: &[u8]) -> Vec<u8> {
    let mut audio = std::io::Cursor::new(audio.to_vec());
    id3::Tag::skip(&mut audio).unwrap();
    let start = usize::try_from(audio.position()).unwrap();
    audio.into_inner().split_off(start)
}

/// Asserts `path` is `audio` whole, once, behind the ID3 tag of a track of `album`.
fn assert_tagged(path: &Path, audio: &[u8], album: &str) {
    let tag = id3::Tag::read_from_path(path).unwrap();
    assert_eq!(id3::TagLike::album(&tag), Some(album));
    assert!(
        untagged(path) == untagged_bytes(audio),
        "{}",
        path.display()
    );
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_cut_download_goes_on_where_it_stopped() {
    let server = Server::new();
    server.serve("/1", mp3(), "a", &[Answer::Cut(5000), Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(&db, &account(&server, "Album", &["/1"]));

    let task = run(&db, &mut queue, track_task(&db, dir.path(), 1).await).await;

    assert_eq!(task.error, None);
    assert_eq!(task.outcome, Some(DownloadOutcome::Downloaded));
    assert_tagged(&track_path(dir.path(), 1), &mp3(), "Album");
    assert_eq!(files(dir.path()), vec!["1.mp3"]);
    let starts = server.starts("/1");
    assert_eq!(starts[0], 0);
    assert!(starts[1..].iter().all(|start| *start > 0), "{starts:?}");
    assert!(starts.len() > 1, "{starts:?}");
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_source_that_ignores_ranges_is_fetched_from_its_start_again() {
    let server = Server::new();
    server.serve("/1", mp3(), "a", &[Answer::Cut(5000), Answer::Whole]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(&db, &account(&server, "Album", &["/1"]));

    let task = run(&db, &mut queue, track_task(&db, dir.path(), 1).await).await;

    assert_eq!(
        (task.state, task.error),
        (DownloadTaskState::Finished, None)
    );
    assert_tagged(&track_path(dir.path(), 1), &mp3(), "Album");
    assert_eq!(files(dir.path()), vec!["1.mp3"]);
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn content_that_changed_is_not_continued_with_the_new_one() {
    let server = Server::new();
    let answers = [Answer::Cut(5000), Answer::Status(404)];
    server.serve("/1", vec![1; 20_000], "old", &answers);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(&db, &account(&server, "Album", &["/1"]));
    let task = track_task(&db, dir.path(), 1).await;
    let failed = run(&db, &mut queue, task.clone()).await;
    assert_eq!(failed.state, DownloadTaskState::Error);
    assert!(files(dir.path()).contains(&".1_mp3.part".to_string()));

    server.serve("/1", mp3(), "new", &[Answer::Range]);
    let task = run(&db, &mut queue, task).await;

    assert_eq!(
        (task.state, task.error),
        (DownloadTaskState::Finished, None)
    );
    assert_tagged(&track_path(dir.path(), 1), &mp3(), "Album");
    let starts = server.starts("/1");
    assert!(starts[0] > 0, "{starts:?}");
    assert_eq!(starts.last(), Some(&0), "{starts:?}");
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_finished_track_downloaded_again_is_replaced_as_a_whole() {
    let server = Server::new();
    server.serve("/1", mp3(), "a", &[Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(&db, &account(&server, "Album", &["/1"]));
    let task = track_task(&db, dir.path(), 1).await;
    let path = track_path(dir.path(), 1);

    let first = run(&db, &mut queue, task.clone()).await;
    assert_eq!(first.outcome, Some(DownloadOutcome::Downloaded));
    let whole = std::fs::read(&path).unwrap();
    let again = run(&db, &mut queue, task.clone()).await;
    assert_eq!(again.outcome, Some(DownloadOutcome::Replaced));
    assert_eq!(std::fs::read(&path).unwrap(), whole);

    // One that can't be downloaded again leaves the file there is
    server.serve("/1", mp3(), "a", &[Answer::Status(404)]);
    let failed = run(&db, &mut queue, task).await;
    assert_eq!(failed.state, DownloadTaskState::Error);
    assert_eq!(failed.outcome, None);
    assert_eq!(std::fs::read(&path).unwrap(), whole);
    // Not found isn't tried again
    assert_eq!(server.starts("/1"), vec![0]);
}

/// An account whose album `id` has the server's `/cover.jpg`, and that cover.
fn covered_album(server: &Server, id: u64) -> (MediaApis, DownloadItem) {
    let album = Album {
        id: item_id(id),
        title: format!("Covered {id}"),
        artist: "Artist".to_string(),
        artwork: Some(format!("{}/cover.jpg", server.address)),
        api_source: source(),
        album_source: source().into(),
        ..Album::default()
    };
    let api = FakeMusicApi::new(source()).with_albums(vec![album.clone()]);
    let item = DownloadItem::AlbumCover {
        source: DownloadApiSource::Api(source()),
        artist_id: item_id(1),
        artist: album.artist,
        album_id: album.id,
        title: album.title,
        contains_cover: true,
    };
    (MediaApis::from_apis([api.boxed()], []), item)
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_cover_left_half_written_is_replaced() {
    let whole = [
        &[0xFF, 0xD8, 0xFF, 0xDA, 0, 2][..],
        &[7; 9000],
        &[0xFF, 0xD9],
    ]
    .concat();
    let server = Server::new();
    server.serve("/cover.jpg", whole.clone(), "a", &[Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let (apis, item) = covered_album(&server, 77_002);
    let path = dir.path().join("cover.jpg");
    std::fs::write(&path, &whole[..5000]).unwrap();
    let task = create_task(&db, item, &path).await;

    let done = run(&db, &mut queue(&db, &apis), task).await;

    assert_eq!(
        (done.error, done.outcome),
        (None, Some(DownloadOutcome::Replaced))
    );
    assert_eq!(std::fs::read(&path).unwrap(), whole);
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_cover_shorter_than_its_size_is_incomplete() {
    let dir = tempfile::tempdir().unwrap();
    let progress = Progress {
        listener: Arc::new(switchy_async::sync::Mutex::new(Box::new(|_| {
            Box::pin(async {})
        }))),
        speed: Arc::default(),
    };
    for (size, whole) in [(Some(6), false), (Some(5), true), (None, true)] {
        let partial = PartialDownload::acquire(&dir.path().join("cover.jpg"))
            .await
            .unwrap();
        let bytes = Box::pin(futures::stream::iter([Ok("hello".into())]));
        let result = fetch_stream(bytes, size, &partial, &progress, None).await;
        drop(partial);
        assert_eq!(result.is_ok(), whole, "{size:?}: {result:?}");
        if let Err(e) = result {
            assert!(e.is_transient(), "{e:?}");
        }
    }
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn bytes_from_another_offset_are_not_added_to_the_ones_kept() {
    let server = Server::new();
    let answers = [
        Answer::Cut(5000),
        // To the request that goes on, and to the next try's
        Answer::Early(10),
        Answer::Early(10),
        Answer::Range,
    ];
    server.serve("/1", mp3(), "a", &answers);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(&db, &account(&server, "Album", &["/1"]));

    let task = run(&db, &mut queue, track_task(&db, dir.path(), 1).await).await;

    assert_eq!(
        (task.state, task.error),
        (DownloadTaskState::Finished, None)
    );
    assert_tagged(&track_path(dir.path(), 1), &mp3(), "Album");
    assert_eq!(server.starts("/1").last(), Some(&0));
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn mirrors_that_disagree_are_asked_for_everything_at_once() {
    let server = Server::new();
    // More than one request fetches
    let mut audio = mp3();
    audio.resize(11 * 1024 * 1024, 0);
    let answers = ["a", "b", "a", "b", "a", "b"].map(Answer::Mirror);
    server.serve("/1", audio.clone(), "a", &answers);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(&db, &account(&server, "Album", &["/1"]));

    let task = run(&db, &mut queue, track_task(&db, dir.path(), 1).await).await;

    assert_eq!(
        (task.state, task.error),
        (DownloadTaskState::Finished, None)
    );
    assert_tagged(&track_path(dir.path(), 1), &audio, "Album");
    // In the first try
    assert_eq!(server.starts("/1"), vec![0, 10 * 1024 * 1024, 0]);
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn an_api_that_is_busy_or_failing_is_asked_again() {
    for (failures, state, reason) in [
        (vec![429, 503], DownloadTaskState::Finished, None),
        (
            vec![429; 3],
            DownloadTaskState::Error,
            Some("tried 3 times"),
        ),
        // Signing in again or another track is what would help
        (
            vec![401],
            DownloadTaskState::Error,
            Some("answered with 401"),
        ),
        (
            vec![404],
            DownloadTaskState::Error,
            Some("answered with 404"),
        ),
    ] {
        let server = Server::new();
        server.serve("/1", mp3(), "a", &[Answer::Range]);
        let (db, dir) = (library().await, tempfile::tempdir().unwrap());
        let api = FakeMusicApi::new(source())
            .with_tracks(vec![track(1, "Album")])
            .with_streams(item_id(1), vec![stream(&server, "/1", 1)])
            .with_track_failures(failures.clone());
        let mut queue = queue(&db, &MediaApis::from_apis([api.boxed()], []));

        let task = run(&db, &mut queue, track_task(&db, dir.path(), 1).await).await;

        assert_eq!(task.state, state, "{failures:?}: {:?}", task.error);
        let error = task.error.unwrap_or_default();
        assert_eq!(error.is_empty(), reason.is_none(), "{failures:?}: {error}");
        assert!(error.contains(reason.unwrap_or_default()), "{error}");
        assert_eq!(
            error.contains("tried"),
            failures.len() == 3,
            "{failures:?}: {error}"
        );
    }
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_track_that_cant_be_put_in_place_fails_once_with_a_reason() {
    let server = Server::new();
    server.serve("/1", mp3(), "a", &[Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(&db, &account(&server, "Album", &["/1"]));
    let task = track_task(&db, dir.path(), 1).await;
    std::fs::create_dir(track_path(dir.path(), 1)).unwrap();

    let task = run(&db, &mut queue, task).await;

    assert_eq!(task.state, DownloadTaskState::Error);
    let reason = task.error.unwrap();
    assert!(!reason.contains("tried"), "{reason}");
    assert!(track_path(dir.path(), 1).is_dir());
}

/// The audio of the track saved at `path`, without its tag.
fn untagged(path: &Path) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(std::fs::read(path).unwrap());
    id3::Tag::skip(&mut bytes).unwrap();
    let start = usize::try_from(bytes.position()).unwrap();
    bytes.into_inner().split_off(start)
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn tracks_with_the_same_name_dont_replace_each_other() {
    let server = Server::new();
    let audio = [mp3(), [mp3(), vec![0; 100]].concat()];
    server.serve("/1", audio[0].clone(), "a", &[Answer::Range]);
    server.serve("/2", audio[1].clone(), "b", &[Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(&db, &account(&server, "Album", &["/1", "/2"]));
    let intro = dir.path().join("1_Intro.flac");
    let kept = [
        dir.path().join("1_Intro.mp3"),
        dir.path().join("1_Intro_2.mp3"),
    ];
    let item = async |id| track_task(&db, dir.path(), id).await.item;
    let (disc_1, disc_2) = (item(1).await, item(2).await);

    // Again, the second time after the history is cleared, they keep their names
    for outcome in [DownloadOutcome::Downloaded, DownloadOutcome::Replaced] {
        for (index, item) in [&disc_1, &disc_2].into_iter().enumerate() {
            let task = create_task(&db, item.clone(), &intro).await;
            let done = run(&db, &mut queue, task).await;
            assert_eq!((done.error, done.outcome), (None, Some(outcome)));
            assert_eq!(Path::new(&done.file_path), kept[index]);
        }
        for (path, audio) in kept.iter().zip(&audio) {
            assert!(
                untagged(path) == untagged_bytes(audio),
                "{}",
                path.display()
            );
        }
        assert_eq!(files(dir.path()), vec!["1_Intro.mp3", "1_Intro_2.mp3"]);
        db.delete("download_tasks").execute(&*db).await.unwrap();
    }

    // A task from before names were kept apart is saved elsewhere too
    let file_path = intro.to_str().unwrap().to_string();
    let old = CreateDownloadTask {
        item: disc_2,
        file_path,
    };
    let old = crate::db::create_download_task(&db, &old).await.unwrap();
    assert_eq!(Path::new(&old.file_path), intro);
    let done = run(&db, &mut queue, old).await;
    assert_eq!(Path::new(&done.file_path), kept[1]);
    assert_eq!(untagged(&kept[0]), untagged_bytes(&audio[0]));
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_download_cancelled_while_its_scanned_finishes() {
    let server = Server::new();
    server.serve("/1", mp3(), "a", &[Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let folder = dir.path().to_str().unwrap();
    moosicbox_scan::add_scan_path(&db, folder).await.unwrap();
    let mut queue = queue(&db, &account(&server, "Album", &["/1"])).with_scan(true);
    let task = track_task(&db, dir.path(), 1).await;
    let path = track_path(dir.path(), 1);

    // Another scan is underway
    let scanning = queue.scanning.clone().lock_owned().await;
    queue.add_task_to_queue(task.clone()).await;
    queue.process();
    eventually("the file is there", || async {
        path.exists().then_some(())
    })
    .await;
    let cancel = queue.cancel(task.id);
    let mut cancel = std::pin::pin!(cancel);
    let wait = Duration::from_millis(50);
    assert!(
        switchy_async::time::timeout(wait, &mut cancel)
            .await
            .is_err()
    );
    drop(scanning);
    assert!(cancel.await.unwrap());

    let task = task_in(&db, task.id, DownloadTaskState::Finished).await;
    assert_eq!(task.outcome, Some(DownloadOutcome::Downloaded));
    let tracks = db.select("tracks").execute(&*db).await.unwrap();
    assert_eq!(tracks.len(), 1);
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn three_downloads_run_at_once() {
    let server = Server::new();
    let paths = ["/1", "/2", "/3", "/4", "/5"];
    for path in paths {
        server.serve(path, mp3(), "a", &[Answer::Stall(5000)]);
    }
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(&db, &account(&server, "Album", &paths));
    let mut tasks = vec![];
    for id in 1..=5 {
        tasks.push(track_task(&db, dir.path(), id).await);
    }
    let ids = tasks.iter().map(|task| task.id).collect::<Vec<_>>();
    queue.add_tasks_to_queue(tasks).await;
    queue.process();
    let running = || {
        ids.iter()
            .copied()
            .filter(|id| queue.progress(*id).is_some_and(|x| x.bytes == 5000))
            .collect::<Vec<_>>()
    };

    eventually("three run", || async {
        (running() == ids[..3]).then_some(())
    })
    .await;
    switchy_async::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(running(), ids[..3]);
    assert_eq!(server.starts("/4"), Vec::<usize>::new());

    // The next one takes the place of one that ends
    assert!(queue.cancel(ids[1]).await.unwrap());
    eventually("the fourth runs", || async {
        (running() == [ids[0], ids[2], ids[3]]).then_some(())
    })
    .await;
    assert_eq!(server.starts("/5"), Vec::<usize>::new());
    queue.stop();
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_cover_is_whole_or_not_there_and_is_not_downloaded_twice() {
    let server = Server::new();
    let jpeg = vec![7; 30_000];
    server.serve(
        "/cover.jpg",
        jpeg.clone(),
        "a",
        &[Answer::Cut(9000), Answer::Range],
    );
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let (apis, item) = covered_album(&server, 77_001);
    let mut queue = queue(&db, &apis);
    let path = dir.path().join("cover.jpg");
    let task = create_task(&db, item, &path).await;

    let first = run(&db, &mut queue, task.clone()).await;
    assert_eq!(
        (first.error, first.outcome),
        (None, Some(DownloadOutcome::Downloaded))
    );
    assert_eq!(std::fs::read(&path).unwrap(), jpeg);
    assert_eq!(files(dir.path()), vec!["cover.jpg"]);
    let asked = server.starts("/cover.jpg").len();

    let again = run(&db, &mut queue, task).await;
    assert_eq!(
        (again.error, again.outcome),
        (None, Some(DownloadOutcome::Skipped))
    );
    assert_eq!(server.starts("/cover.jpg").len(), asked);
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn retries_end_with_a_reason_and_a_stuck_task_holds_up_no_other() {
    let server = Server::new();
    server.serve("/stuck", mp3(), "a", &[Answer::Stall(5000)]);
    server.serve("/down", mp3(), "b", &[Answer::Status(503)]);
    server.serve("/fine", mp3(), "c", &[Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let mut queue = queue(
        &db,
        &account(&server, "Album", &["/stuck", "/down", "/fine"]),
    );
    let stuck = track_task(&db, dir.path(), 1).await;
    let down = track_task(&db, dir.path(), 2).await;
    let fine = track_task(&db, dir.path(), 3).await;
    let ids = [stuck.id, down.id, fine.id];
    queue.add_tasks_to_queue(vec![stuck, down, fine]).await;
    queue.process();

    task_in(&db, ids[2], DownloadTaskState::Finished).await;
    let failed = eventually("the retries end", || async {
        let task = get_download_task(&db, ids[1]).await.unwrap().unwrap();
        (task.state == DownloadTaskState::Error).then_some(task)
    })
    .await;
    let reason = failed.error.unwrap();
    assert!(
        reason.contains("503") && reason.ends_with("(tried 3 times)"),
        "{reason}"
    );

    // The stuck one is still at it, without the library seeing any of it
    let bytes = eventually("the stuck one has bytes", || async {
        queue
            .progress(ids[0])
            .map(|progress| progress.bytes)
            .filter(|bytes| *bytes > 0)
    })
    .await;
    assert_eq!(bytes, 5000);
    assert!(!track_path(dir.path(), 1).exists());

    // Cancelled, nothing of it is left
    assert!(queue.cancel(ids[0]).await.unwrap());
    task_in(&db, ids[0], DownloadTaskState::Cancelled).await;
    assert_eq!(files(dir.path()), vec!["3.mp3"]);
    // Nor of the failed one, which isn't in the queue anymore
    assert!(queue.cancel(ids[1]).await.unwrap());
    task_in(&db, ids[1], DownloadTaskState::Cancelled).await;
    // A finished one stays finished
    assert!(queue.cancel(ids[2]).await.unwrap());
    task_in(&db, ids[2], DownloadTaskState::Finished).await;
}

/// Asks for `profile`'s track 1 to be downloaded.
async fn download_track_1(
    profile: &str,
    db: &LibraryDatabase,
    apis: &MediaApis,
    directory: &Path,
) -> DownloadTask {
    let request = DownloadRequest {
        directory: directory.to_path_buf(),
        track_id: Some(item_id(1)),
        track_ids: None,
        album_id: None,
        album_ids: None,
        download_album_cover: Some(false),
        download_artist_cover: Some(false),
        video_id: None,
        video_ids: None,
        quality: Some(AudioQualityTier::Highest),
        source: DownloadApiSource::Api(source()),
    };
    download(profile, request, db.clone(), apis.clone())
        .await
        .unwrap()
        .remove(0)
}

/// Waits until `profile`'s task `id` has fetched `bytes`.
async fn fetching(profile: &str, id: u64, bytes: u64) {
    eventually("some of it is fetched", || async {
        let queue = existing_download_queue(profile).await?;
        queue
            .progress(id)
            .filter(|progress| progress.bytes == bytes)
    })
    .await;
}

/// Asserts a download that was stopped after `sent` bytes went on from about there: the
/// last ones may not have been written yet.
fn assert_resumed(starts: &[usize], sent: usize) {
    let [0, resumed] = starts else {
        panic!("not one start and one resumption: {starts:?}");
    };
    assert!((sent / 2..=sent).contains(resumed), "{starts:?}");
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_stopped_download_goes_on_after_a_restart() {
    let server = Server::new();
    server.serve("/1", mp3(), "a", &[Answer::Stall(100_000), Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let apis = account(&server, "Album", &["/1"]);
    let task = download_track_1(RESTARTED, &db, &apis, dir.path()).await;
    fetching(RESTARTED, task.id, 100_000).await;

    // Its queue ends: the bytes are kept, and the task stays as it was
    stop_downloads(RESTARTED).await;
    let left = get_download_task(&db, task.id).await.unwrap().unwrap();
    assert_eq!(left.state, DownloadTaskState::Started);
    let path = PathBuf::from(&left.file_path);
    assert!(!path.exists(), "the library sees no partial file");
    assert_eq!(files(path.parent().unwrap()).len(), 2);

    resume_downloads(RESTARTED, &db, &apis).await.unwrap();
    let done = task_in(&db, task.id, DownloadTaskState::Finished).await;

    assert_eq!(done.outcome, Some(DownloadOutcome::Downloaded));
    assert_tagged(&path, &mp3(), "Album");
    assert_eq!(files(path.parent().unwrap()).len(), 1);
    assert_resumed(&server.starts("/1"), 100_000);
    stop_downloads(RESTARTED).await;
}

/// Not a test of its own: the server process
/// [`a_download_goes_on_after_its_process_is_killed`] starts and kills.
#[test_log::test(switchy_async::test(no_simulator))]
async fn the_process_to_kill() {
    let var = |name| std::env::var(name).ok();
    let (Some(library), Some(folder), Some(address)) =
        (var(CHILD_LIBRARY), var(CHILD_FOLDER), var(CHILD_SERVER))
    else {
        return;
    };
    let server = Server {
        address,
        files: Arc::default(),
    };
    let db = library_at(Some(Path::new(&library))).await;
    let mut queue = queue(&db, &account(&server, "Album", &["/1"]));
    let task = track_task(&db, Path::new(&folder), 1).await;
    queue.add_task_to_queue(task).await;
    queue.process();
    // Until it's killed, or its test gave up
    switchy_async::time::sleep(Duration::from_secs(25)).await;
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_download_goes_on_after_its_process_is_killed() {
    let server = Server::new();
    server.serve("/1", mp3(), "a", &[Answer::Stall(100_000), Answer::Range]);
    let (data, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let library = data.path().join("library.db");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recovery_tests::the_process_to_kill"])
        .env(CHILD_LIBRARY, &library)
        .env(CHILD_FOLDER, dir.path())
        .env(CHILD_SERVER, &server.address)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let bytes = dir.path().join(".1_mp3.part");
    let fetched = || std::fs::metadata(&bytes).map_or(0, |metadata| metadata.len());
    eventually("some of it is written", || async {
        (fetched() > 50_000).then_some(())
    })
    .await;
    child.kill().unwrap();
    child.wait().unwrap();
    let kept = usize::try_from(fetched()).unwrap();
    assert!(!track_path(dir.path(), 1).exists());

    let db = library_at(Some(&library)).await;
    let apis = account(&server, "Album", &["/1"]);
    resume_downloads(KILLED, &db, &apis).await.unwrap();
    let task = task_in(&db, 1, DownloadTaskState::Finished).await;

    assert_eq!(task.outcome, Some(DownloadOutcome::Downloaded));
    assert_tagged(&track_path(dir.path(), 1), &mp3(), "Album");
    assert_eq!(files(dir.path()), vec!["1.mp3"]);
    assert_eq!(server.starts("/1"), vec![0, kept]);
    stop_downloads(KILLED).await;
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_task_that_cant_be_read_doesnt_keep_the_others_from_going_on() {
    let server = Server::new();
    server.serve("/1", mp3(), "a", &[Answer::Range]);
    server.serve("/2", mp3(), "b", &[Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let unreadable = track_task(&db, dir.path(), 1).await;
    let readable = track_task(&db, dir.path(), 2).await;
    db.update("download_tasks")
        .where_eq("id", unreadable.id)
        .value("source", "nonsense")
        .execute(&*db)
        .await
        .unwrap();

    let apis = account(&server, "Album", &["/1", "/2"]);
    resume_downloads(UNREADABLE, &db, &apis).await.unwrap();

    task_in(&db, readable.id, DownloadTaskState::Finished).await;
    let row = db
        .select("download_tasks")
        .where_eq("id", unreadable.id)
        .execute_first(&*db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get("state").unwrap().as_str(), Some("ERROR"));
    assert!(row.get("error").unwrap().as_str().is_some());
    stop_downloads(UNREADABLE).await;
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn two_profiles_download_at_once_each_with_its_own_account_and_tasks() {
    let server = Server::new();
    server.serve("/first", mp3(), "a", &[Answer::Stall(5000)]);
    server.serve(
        "/second",
        mp3(),
        "b",
        &[Answer::Stall(120_000), Answer::Range],
    );
    let (first_db, first_dir) = (library().await, tempfile::tempdir().unwrap());
    let (second_db, second_dir) = (library().await, tempfile::tempdir().unwrap());
    let first_apis = account(&server, "First Album", &["/first"]);
    let second_apis = account(&server, "Second Album", &["/second"]);

    let first = download_track_1(FIRST, &first_db, &first_apis, first_dir.path()).await;
    let second = download_track_1(SECOND, &second_db, &second_apis, second_dir.path()).await;
    assert_eq!(first.id, second.id, "each library counts its own tasks");
    fetching(FIRST, first.id, 5000).await;
    fetching(SECOND, second.id, 120_000).await;

    // Cancelling the one's leaves the other's
    let queue = existing_download_queue(FIRST).await.unwrap();
    assert!(queue.cancel(first.id).await.unwrap());
    task_in(&first_db, first.id, DownloadTaskState::Cancelled).await;
    task_in(&second_db, second.id, DownloadTaskState::Started).await;

    stop_downloads(SECOND).await;
    resume_downloads(SECOND, &second_db, &second_apis)
        .await
        .unwrap();
    let done = task_in(&second_db, second.id, DownloadTaskState::Finished).await;
    assert_tagged(Path::new(&done.file_path), &mp3(), "Second Album");
    assert_eq!(server.starts("/first"), vec![0]);
    assert_resumed(&server.starts("/second"), 120_000);
    stop_downloads(FIRST).await;
    stop_downloads(SECOND).await;
}
