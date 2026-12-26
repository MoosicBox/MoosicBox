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
    queue::{DownloadQueue, RetryPolicy},
    resume_downloads, stop_downloads,
};

/// The profiles whose queues the tests use, one test each.
const RESTARTED: &str = "recovery_restart";
const UNREADABLE: &str = "recovery_unreadable";
const FIRST: &str = "recovery_first";
const SECOND: &str = "recovery_second";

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
                let end = end.map_or(len, |end| len.min(end + 1));
                (
                    206,
                    format!("Content-Range: bytes {start}-{}/{len}\r\n", end - 1),
                    &body[start..end],
                )
            }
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
        api_source: source(),
        ..Track::default()
    }
}

/// An account at the source whose tracks (named `album`'s) are at `paths` of the server,
/// by id from 1.
fn account(server: &Server, album: &str, paths: &[&str]) -> MediaApis {
    let ids = 1..=u64::try_from(paths.len()).unwrap();
    let mut api =
        FakeMusicApi::new(source()).with_tracks(ids.clone().map(|id| track(id, album)).collect());
    for (id, path) in ids.zip(paths) {
        api = api.with_streams(
            item_id(id),
            vec![MediaStreamSource::RemoteUrl {
                url: format!("{}{path}", server.address),
                format: StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3),
                media: MediaRef::track(item_id(id), source()),
                headers: None,
                expires_at: None,
            }],
        );
    }
    MediaApis::from_apis([api.boxed()], [])
}

async fn library() -> LibraryDatabase {
    let database: Arc<Box<dyn switchy_database::Database>> = Arc::new(
        switchy::database_connection::init_sqlite_sqlx(None)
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

/// Asserts `path` is `audio` whole, once, behind the ID3 tag of a track of `album`.
fn assert_tagged(path: &Path, audio: &[u8], album: &str) {
    let saved = std::fs::read(path).unwrap();
    let tag = id3::Tag::read_from_path(path).unwrap();
    assert_eq!(id3::TagLike::album(&tag), Some(album));
    let untagged = |bytes: &[u8]| {
        let mut bytes = std::io::Cursor::new(bytes.to_vec());
        id3::Tag::skip(&mut bytes).unwrap();
        let start = usize::try_from(bytes.position()).unwrap();
        bytes.into_inner().split_off(start)
    };
    assert!(untagged(&saved) == untagged(audio), "{}", path.display());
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
    assert!(std::fs::read(&path).unwrap() == whole);

    // One that can't be downloaded again leaves the file there is
    server.serve("/1", mp3(), "a", &[Answer::Status(404)]);
    let failed = run(&db, &mut queue, task).await;
    assert_eq!(failed.state, DownloadTaskState::Error);
    assert_eq!(failed.outcome, None);
    assert!(std::fs::read(&path).unwrap() == whole);
    // Not found isn't tried again
    assert_eq!(server.starts("/1"), vec![0]);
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
    let album = Album {
        id: item_id(77_001),
        title: "Recovered Cover".to_string(),
        artist: "Artist".to_string(),
        artwork: Some(format!("{}/cover.jpg", server.address)),
        api_source: source(),
        album_source: source().into(),
        ..Album::default()
    };
    let api = FakeMusicApi::new(source()).with_albums(vec![album.clone()]);
    let mut queue = queue(&db, &MediaApis::from_apis([api.boxed()], []));
    let item = DownloadItem::AlbumCover {
        source: DownloadApiSource::Api(source()),
        artist_id: item_id(1),
        artist: album.artist,
        album_id: album.id,
        title: album.title,
        contains_cover: true,
    };
    let path = dir.path().join("cover.jpg");
    let task = create_task(&db, item, &path).await;

    let first = run(&db, &mut queue, task.clone()).await;
    assert_eq!(
        (first.error, first.outcome),
        (None, Some(DownloadOutcome::Downloaded))
    );
    assert!(std::fs::read(&path).unwrap() == jpeg);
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

/// Asserts a download that was killed after `sent` bytes went on from about there: the
/// last ones may not have been written yet.
fn assert_resumed(starts: &[usize], sent: usize) {
    let [0, resumed] = starts else {
        panic!("not one start and one resumption: {starts:?}");
    };
    assert!((sent / 2..=sent).contains(resumed), "{starts:?}");
}

#[test_log::test(switchy_async::test(no_simulator))]
async fn a_download_goes_on_after_a_crash_and_a_restart() {
    let server = Server::new();
    server.serve("/1", mp3(), "a", &[Answer::Stall(100_000), Answer::Range]);
    let (db, dir) = (library().await, tempfile::tempdir().unwrap());
    let apis = account(&server, "Album", &["/1"]);
    let task = download_track_1(RESTARTED, &db, &apis, dir.path()).await;
    fetching(RESTARTED, task.id, 100_000).await;

    // The process ends: nothing is tidied up, and the task stays as it was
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
