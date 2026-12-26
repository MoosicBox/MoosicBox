use std::{
    collections::BTreeMap,
    io::{Cursor, Read as _, Write as _},
    net::TcpListener,
    sync::{Arc, Mutex},
};

use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};
use moosicbox_audiotags::Tag;
use moosicbox_date_utils::chrono::parse_date_time;
use moosicbox_library::video::LibraryVideoApi;
use moosicbox_media_api::test_utils::FakeVideoApi;
use moosicbox_music_api::models::{MediaOrigin, MediaRef, VideoCodec, VideoStreamInfo};
use moosicbox_music_models::ApiSources;
use moosicbox_ogg_opus::OggOpusReader;
use moosicbox_schema::get_sqlite_library_migrations;
use moosicbox_video_models::{ChannelRef, VideoOrId, VideoSource};
use pretty_assertions::assert_eq;
use switchy_schema_test_utils::MigrationTestBuilder;
use symphonia::core::formats::probe::Hint;

use super::*;

/// Frames the fixtures decode to (`FFmpeg` agrees): the Opus one with its pre-skip and
/// end padding trimmed.
const OPUS_FRAMES: usize = 368_919;
const AAC_FRAMES: usize = 340_992;

/// A tiny JPEG image (its markers are all a cover needs to be one).
const JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 0xFF, 0xD9,
];
/// A PNG signature and a little more.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

fn tube() -> ApiSource {
    ApiSource::register("DownloaderVideoTube", "Downloader Video Tube")
}

fn fixture(name: &str) -> String {
    format!("{}/resources/test/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn video(id: &str, thumbnails: Vec<Thumbnail>) -> Video {
    Video {
        id: Id::String(id.to_string()),
        title: "Sine Sweep (20 Hz - 20 kHz)".to_string(),
        duration: 7.7,
        channel: Some(ChannelRef::new(
            Id::String("UCacoustics".to_string()),
            "Musical Acoustics",
        )),
        published_at: Some(parse_date_time("2014-09-25T07:45:03").unwrap()),
        description: None,
        thumbnails,
        view_count: Some(12),
        is_live: false,
        source: VideoSource::Api(tube()),
        api_source: tube(),
        sources: ApiSources::default(),
        ..Video::default()
    }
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

/// Serves `routes` (`path` → status and body) over HTTP. Returns its base URL.
fn serve(routes: BTreeMap<&'static str, (u16, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let mut request = vec![];
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                if socket.read_exact(&mut byte).is_err() {
                    break;
                }
                request.push(byte[0]);
            }
            let request = String::from_utf8_lossy(&request).to_string();
            let path = request.split(' ').nth(1).unwrap_or_default().to_string();
            let (status, body) = routes.get(path.as_str()).cloned().unwrap_or((404, vec![]));
            let _ = socket.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            );
            let _ = socket.write_all(&body);
        }
    });
    address
}

/// What a download told its listener, as `"path <p>"`, `"size <n>"`, and `"read"`.
fn listener() -> (
    Arc<switchy_async::sync::Mutex<ProgressListener>>,
    Arc<Mutex<Vec<String>>>,
) {
    let events = Arc::new(Mutex::new(vec![]));
    let listener: ProgressListener = Box::new({
        let events = events.clone();
        move |event| {
            let event = match event {
                GenericProgressEvent::Path { path } => format!("path {path}"),
                GenericProgressEvent::Size { bytes } => format!("size {bytes:?}"),
                GenericProgressEvent::BytesRead { .. } => "read".to_string(),
                GenericProgressEvent::Speed { .. } => "speed".to_string(),
                GenericProgressEvent::Publishing => "publishing".to_string(),
            };
            {
                let mut events = events.lock().unwrap();
                if events.last().is_none_or(|last| *last != event) {
                    events.push(event);
                }
            }
            Box::pin(async {})
        }
    });
    (Arc::new(switchy_async::sync::Mutex::new(listener)), events)
}

fn decoded_frames(path: &Path, extension: &str) -> usize {
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let bytes = std::fs::read(path).unwrap();
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    captured.take_interleaved().len() / 2
}

fn local_stream(id: &str, path: String, format: StreamFormat) -> MediaStreamSource {
    MediaStreamSource::LocalFilePath {
        path,
        format,
        media: MediaRef::video(id, MediaOrigin::Api(tube())),
    }
}

fn webm_opus() -> StreamFormat {
    StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus)
}

fn m4a_aac() -> StreamFormat {
    StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
}

#[test_log::test]
fn audio_only_opus_and_aac_streams_are_saved_and_others_refused() {
    assert_eq!(
        VideoAudioFile::for_stream(&webm_opus()).unwrap(),
        VideoAudioFile::OggOpus
    );
    assert_eq!(
        VideoAudioFile::for_stream(&StreamFormat::audio(
            ContainerFormat::Matroska,
            AudioCodec::Opus
        ))
        .unwrap(),
        VideoAudioFile::OggOpus
    );
    assert_eq!(
        VideoAudioFile::for_stream(&m4a_aac()).unwrap(),
        VideoAudioFile::M4a
    );
    assert_eq!(VideoAudioFile::OggOpus.extension(), "opus");
    assert_eq!(VideoAudioFile::M4a.extension(), "m4a");

    let mut muxed = m4a_aac();
    muxed.video = Some(VideoStreamInfo::new(VideoCodec::H264));
    assert!(matches!(
        VideoAudioFile::for_stream(&muxed),
        Err(DownloadVideoError::NotAudioOnly(_))
    ));
    for format in [
        StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Vorbis),
        StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Opus),
        StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Opus),
        StreamFormat {
            container: ContainerFormat::WebM,
            audio: None,
            video: None,
        },
    ] {
        assert!(
            matches!(
                VideoAudioFile::for_stream(&format),
                Err(DownloadVideoError::UnsupportedFormat(_))
            ),
            "{format:?}"
        );
    }
}

#[test_log::test]
fn videos_are_saved_in_a_folder_per_channel_named_for_their_title_and_id() {
    let directory = Path::new("/downloads");
    let with_channel = video("Kkju7BqYtws", vec![]);
    assert_eq!(
        video_download_path(directory, &with_channel),
        PathBuf::from("/downloads/Musical_Acoustics/Sine_Sweep__20_Hz___20_kHz__Kkju7BqYtws.opus")
    );

    let mut without_channel = video("a-b_c", vec![]);
    without_channel.channel = None;
    assert_eq!(
        video_download_path(directory, &without_channel),
        PathBuf::from("/downloads/Unknown_Channel/Sine_Sweep__20_Hz___20_kHz__a_b_c.opus")
    );
}

#[test_log::test]
fn only_jpeg_and_png_images_are_covers() {
    let jpeg = CoverArt::from_image(JPEG.to_vec(), 480, 360).unwrap();
    assert_eq!(jpeg.mime, MimeType::Jpeg);
    assert_eq!((jpeg.width, jpeg.height), (480, 360));
    assert_eq!(
        CoverArt::from_image(PNG.to_vec(), 0, 0).unwrap().mime,
        MimeType::Png
    );
    assert_eq!(
        CoverArt::from_image(b"RIFF\0\0\0\0WEBPVP8 ".to_vec(), 1, 1),
        None
    );
    assert_eq!(CoverArt::from_image(vec![], 1, 1), None);
}

#[test_log::test]
fn a_cover_is_a_front_cover_picture_block() {
    let cover = CoverArt::from_image(JPEG.to_vec(), 480, 360).unwrap();
    let block = base64::engine::general_purpose::STANDARD
        .decode(cover.metadata_block_picture())
        .unwrap();
    let mut expected = vec![];
    expected.extend(3_u32.to_be_bytes());
    expected.extend(10_u32.to_be_bytes());
    expected.extend(b"image/jpeg");
    expected.extend(0_u32.to_be_bytes());
    expected.extend(480_u32.to_be_bytes());
    expected.extend(360_u32.to_be_bytes());
    expected.extend(24_u32.to_be_bytes());
    expected.extend(0_u32.to_be_bytes());
    expected.extend(u32::try_from(JPEG.len()).unwrap().to_be_bytes());
    expected.extend(JPEG);
    assert_eq!(block, expected);
}

#[test_log::test]
fn a_videos_tags_are_its_title_channel_upload_date_and_thumbnail() {
    let cover = CoverArt::from_image(JPEG.to_vec(), 480, 360).unwrap();
    let tags = VideoTags::new(&video("Kkju7BqYtws", vec![]), Some(cover.clone()));
    assert_eq!(
        tags,
        VideoTags {
            title: "Sine Sweep (20 Hz - 20 kHz)".to_string(),
            artist: Some("Musical Acoustics".to_string()),
            date: Some("2014-09-25".to_string()),
            cover: Some(cover.clone()),
        }
    );
    assert_eq!(
        tags.opus_tags(),
        OpusTags {
            vendor: b"MoosicBox".to_vec(),
            comments: vec![
                b"TITLE=Sine Sweep (20 Hz - 20 kHz)".to_vec(),
                b"ARTIST=Musical Acoustics".to_vec(),
                b"DATE=2014-09-25".to_vec(),
                format!("METADATA_BLOCK_PICTURE={}", cover.metadata_block_picture()).into_bytes(),
            ],
        }
    );

    // Without a channel, a date, or a cover, there's only the title.
    let mut bare = video("Kkju7BqYtws", vec![]);
    bare.channel = None;
    bare.published_at = None;
    let tags = VideoTags::new(&bare, None);
    assert_eq!(
        tags.opus_tags().comments,
        vec![b"TITLE=Sine Sweep (20 Hz - 20 kHz)".to_vec()]
    );
}

#[test_log::test]
fn a_youtube_m4a_is_tagged_in_place_and_still_decodes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sweep.m4a");
    std::fs::copy(fixture("sine_sweep_140.m4a"), &path).unwrap();
    let cover = CoverArt::from_image(JPEG.to_vec(), 480, 360).unwrap();
    VideoTags::new(&video("Kkju7BqYtws", vec![]), Some(cover))
        .write_mp4(&path)
        .unwrap();

    let tag = Tag::new()
        .with_tag_type(TagType::Mp4)
        .read_from_path(&path)
        .unwrap();
    assert_eq!(tag.title(), Some("Sine Sweep (20 Hz - 20 kHz)"));
    assert_eq!(tag.artist(), Some("Musical Acoustics"));
    assert_eq!(
        tag.date().map(|date| date.to_string()),
        Some("2014-09-25".to_string())
    );
    let picture = tag.album_cover().unwrap();
    assert_eq!(picture.mime_type, MimeType::Jpeg);
    assert_eq!(picture.data, JPEG);
    assert_eq!(decoded_frames(&path, "m4a"), AAC_FRAMES);

    // What isn't MP4 can't be tagged so.
    let not_mp4 = directory.path().join("not.m4a");
    std::fs::write(&not_mp4, b"not an mp4 file at all").unwrap();
    assert!(
        VideoTags::new(&video("Kkju7BqYtws", vec![]), None)
            .write_mp4(&not_mp4)
            .is_err()
    );
}

#[test_log::test(switchy_async::test)]
async fn the_largest_jpeg_or_png_thumbnail_is_the_cover() {
    let base = serve(BTreeMap::from([
        ("/maxres.webp", (200, b"RIFF\0\0\0\0WEBP".to_vec())),
        ("/hq.jpg", (404, vec![])),
        ("/mq.jpg", (200, PNG.to_vec())),
        ("/sd.jpg", (200, JPEG.to_vec())),
        ("/text.jpg", (200, b"<html>".to_vec())),
    ]));
    let thumbnail =
        |path: &str, width: u32| Thumbnail::new(format!("{base}{path}")).with_size(width, width);

    // The WebP is skipped, the largest JPEG isn't there, so the next one is it.
    let cover = fetch_cover(&[
        thumbnail("/sd.jpg", 120),
        thumbnail("/maxres.webp", 1280),
        thumbnail("/hq.jpg", 480),
        thumbnail("/mq.jpg", 320),
    ])
    .await
    .unwrap();
    assert_eq!(cover.mime, MimeType::Png);
    assert_eq!((cover.width, cover.height), (320, 320));

    // Images that aren't JPEG or PNG are passed over too.
    let cover = fetch_cover(&[thumbnail("/text.jpg", 320), thumbnail("/sd.jpg", 120)])
        .await
        .unwrap();
    assert_eq!(cover.data, JPEG);

    assert_eq!(fetch_cover(&[thumbnail("/hq.jpg", 480)]).await, None);
    assert_eq!(fetch_cover(&[]).await, None);
}

/// A downloaded video, its download's events, and the library.
struct Download {
    result: Result<DownloadedVideo, DownloadVideoError>,
    events: Vec<String>,
    db: LibraryDatabase,
}

async fn download(api: FakeVideoApi, id: &str, directory: &Path) -> Download {
    let db = library().await;
    let video = api.video(&Id::from(id)).await.unwrap();
    let apis = MediaApis::from_apis([], [api.boxed()]);
    let path = video.map_or_else(
        || directory.join("missing.opus"),
        |video| video_download_path(directory, &video),
    );
    let (on_progress, events) = listener();
    let result = download_video_id(
        &apis,
        &db,
        path.to_str().unwrap(),
        &tube(),
        &Id::from(id),
        AudioQualityTier::Highest,
        on_progress,
        Arc::new(AtomicF64::new(0.0)),
        Some(Duration::from_secs(30)),
    )
    .await;
    let events = events.lock().unwrap().clone();
    Download { result, events, db }
}

#[test_log::test(switchy_async::test)]
async fn a_youtube_opus_stream_is_saved_as_a_tagged_ogg_opus_linked_to_the_library() {
    let base = serve(BTreeMap::from([("/hq.jpg", (200, JPEG.to_vec()))]));
    let directory = tempfile::tempdir().unwrap();
    let id = "dl_opus_001";
    let api = FakeVideoApi::new(tube())
        .with_videos(vec![video(
            id,
            vec![Thumbnail::new(format!("{base}/hq.jpg")).with_size(480, 360)],
        )])
        .with_streams(
            id,
            vec![local_stream(
                id,
                fixture("sine_sweep_251.webm"),
                webm_opus(),
            )],
        );
    let Download { result, events, db } = download(api, id, directory.path()).await;
    let downloaded = result.unwrap();

    let folder = directory.path().join("Musical_Acoustics");
    let saved = folder.join("Sine_Sweep__20_Hz___20_kHz__dl_opus_001.opus");
    assert_eq!(downloaded.path, saved.to_str().unwrap());
    assert_eq!(events, vec!["size Some(121422)", "read", "publishing"]);
    assert_eq!(downloaded.outcome, DownloadOutcome::Downloaded);
    // The WebM was fetched, remuxed, and removed; nothing partial is left.
    let mut files = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(files, vec!["Sine_Sweep__20_Hz___20_kHz__dl_opus_001.opus"]);

    // A valid Ogg Opus, tagged, that decodes to the WebM's samples.
    let mut reader = OggOpusReader::new(std::fs::File::open(&saved).unwrap()).unwrap();
    let cover = CoverArt::from_image(JPEG.to_vec(), 480, 360).unwrap();
    assert_eq!(
        reader.tags().comments,
        vec![
            b"TITLE=Sine Sweep (20 Hz - 20 kHz)".to_vec(),
            b"ARTIST=Musical Acoustics".to_vec(),
            b"DATE=2014-09-25".to_vec(),
            format!("METADATA_BLOCK_PICTURE={}", cover.metadata_block_picture()).into_bytes(),
        ]
    );
    while reader.next_packet().unwrap().is_some() {}
    assert!(!reader.truncated());
    assert_eq!(decoded_frames(&saved, "opus"), OPUS_FRAMES);

    // The library has the video, local now and playing the file.
    let video = downloaded.video;
    assert_eq!(video.source, VideoSource::Local);
    assert_eq!(video.title, "Sine Sweep (20 Hz - 20 kHz)");
    let library = LibraryVideoApi::new(db);
    let saved_videos = library.videos(None, None, None).await.unwrap();
    assert_eq!(saved_videos.total(), Some(1));
    let Some(MediaStreamSource::LocalFilePath { path, format, .. }) = library
        .video_source(
            VideoOrId::Id(video.id.clone()),
            MediaQualityRequest::audio_only(AudioQualityTier::Highest),
        )
        .await
        .unwrap()
    else {
        panic!("the library video has no file");
    };
    assert_eq!(path, downloaded.path);
    assert_eq!(format, StreamFormat::from_extension("opus").unwrap());
}

/// Once downloaded, a source's video plays from its file wherever it's played from
/// (by its id at the source too), and downloading it again is done at once, without
/// fetching it again.
#[test_log::test(switchy_async::test)]
async fn a_downloaded_video_plays_its_file_and_isnt_fetched_again() {
    let directory = tempfile::tempdir().unwrap();
    let id = "dl_local_001";
    let api = FakeVideoApi::new(tube())
        .with_videos(vec![video(id, vec![])])
        .with_streams(
            id,
            vec![local_stream(
                id,
                fixture("sine_sweep_251.webm"),
                webm_opus(),
            )],
        );
    let db = library().await;
    let apis = MediaApis::from_apis(
        [],
        [
            api.clone().boxed(),
            Arc::new(Box::new(LibraryVideoApi::new(db.clone())) as Box<dyn VideoApi>),
        ],
    );
    let media = MediaRef::video(Id::from(id), tube());
    let quality = MediaQualityRequest::audio_only(AudioQualityTier::Highest);
    let path = video_download_path(
        directory.path(),
        &api.video(&Id::from(id)).await.unwrap().unwrap(),
    );
    let fetch = |path: std::path::PathBuf| {
        let apis = apis.clone();
        let db = db.clone();
        async move {
            let (on_progress, events) = listener();
            let result = download_video_id(
                &apis,
                &db,
                path.to_str().unwrap(),
                &tube(),
                &Id::from(id),
                AudioQualityTier::Highest,
                on_progress,
                Arc::new(AtomicF64::new(0.0)),
                Some(Duration::from_secs(30)),
            )
            .await;
            let events = events.lock().unwrap().clone();
            (result.unwrap(), events)
        }
    };

    // Before it's downloaded, it plays from its source
    assert!(apis.downloaded_copy(&media).await.unwrap().is_none());
    let Some(MediaStreamSource::LocalFilePath { path: from, .. }) =
        apis.resolve_source(&media, quality).await.unwrap()
    else {
        panic!("not the fake source's stream");
    };
    assert!(from.ends_with("sine_sweep_251.webm"), "{from}");

    let (downloaded, events) = fetch(path.clone()).await;
    assert!(events.contains(&"read".to_string()), "{events:?}");

    // Its id at the source plays the file now
    let Some(MediaStreamSource::LocalFilePath { path: playing, .. }) =
        apis.resolve_source(&media, quality).await.unwrap()
    else {
        panic!("not a local file");
    };
    assert_eq!(playing, downloaded.path);

    // Downloading it again is done with the file it has
    let (again, events) = fetch(path).await;
    assert_eq!(again.path, downloaded.path);
    assert_eq!(again.outcome, DownloadOutcome::Skipped);
    assert_eq!(again.video.id, downloaded.video.id);
    assert!(!events.contains(&"read".to_string()), "{events:?}");
}

#[test_log::test(switchy_async::test)]
async fn a_youtube_aac_stream_is_kept_as_a_tagged_m4a_linked_to_the_library() {
    let directory = tempfile::tempdir().unwrap();
    let id = "dl_m4a_0001";
    // No thumbnail: the file is tagged without a cover.
    let api = FakeVideoApi::new(tube())
        .with_videos(vec![video(id, vec![])])
        .with_streams(
            id,
            vec![local_stream(id, fixture("sine_sweep_140.m4a"), m4a_aac())],
        );
    let Download { result, events, db } = download(api, id, directory.path()).await;
    let downloaded = result.unwrap();

    let saved = directory
        .path()
        .join("Musical_Acoustics/Sine_Sweep__20_Hz___20_kHz__dl_m4a_0001.m4a");
    assert_eq!(downloaded.path, saved.to_str().unwrap());
    assert_eq!(
        events,
        vec![
            format!("path {}", saved.display()),
            "size Some(125918)".to_string(),
            "read".to_string(),
            "publishing".to_string(),
        ]
    );
    let tag = Tag::new()
        .with_tag_type(TagType::Mp4)
        .read_from_path(&saved)
        .unwrap();
    assert_eq!(tag.title(), Some("Sine Sweep (20 Hz - 20 kHz)"));
    assert_eq!(tag.artist(), Some("Musical Acoustics"));
    assert_eq!(
        tag.date().map(|date| date.to_string()),
        Some("2014-09-25".to_string())
    );
    assert!(tag.album_cover().is_none());
    assert_eq!(decoded_frames(&saved, "m4a"), AAC_FRAMES);
    assert_eq!(
        moosicbox_library::db::video::get_video_files(&db)
            .await
            .unwrap(),
        vec![downloaded.path.clone()]
    );

    // Downloading it again finds it there: it is linked again, not fetched.
    let api = FakeVideoApi::new(tube())
        .with_videos(vec![video(id, vec![])])
        .with_streams(
            id,
            vec![local_stream(id, fixture("sine_sweep_140.m4a"), m4a_aac())],
        );
    let again = download(api, id, directory.path()).await;
    let result = again.result.unwrap();
    assert_eq!(result.path, downloaded.path);
    assert_eq!(result.outcome, DownloadOutcome::Skipped);
    assert_eq!(
        again.events,
        vec![
            format!("path {}", saved.display()),
            "size Some(125918)".to_string(),
        ]
    );
    assert_eq!(decoded_frames(&saved, "m4a"), AAC_FRAMES);
}

#[test_log::test(switchy_async::test)]
async fn a_partial_download_is_resumed_where_it_stopped() {
    let directory = tempfile::tempdir().unwrap();
    let id = "dl_resume01";
    let fake = || {
        FakeVideoApi::new(tube())
            .with_videos(vec![video(id, vec![])])
            .with_streams(
                id,
                vec![local_stream(
                    id,
                    fixture("sine_sweep_251.webm"),
                    webm_opus(),
                )],
            )
    };
    let path = video_download_path(directory.path(), &video(id, vec![]));
    // What an attempt that stopped partway leaves
    let source = std::fs::read(fixture("sine_sweep_251.webm")).unwrap();
    let modified = std::fs::metadata(fixture("sine_sweep_251.webm"))
        .and_then(|metadata| metadata.modified())
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let partial = PartialDownload::acquire(&path).await.unwrap();
    partial
        .restart(
            &format!("video {} {id} HIGHEST {}", tube(), webm_opus().label()),
            Some(moosicbox_files::files::remote::ContentIdentity {
                len: Some(source.len() as u64),
                last_modified: Some(modified.as_nanos().to_string()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    std::fs::write(partial.bytes(), &source[..50_000]).unwrap();
    let left = partial.bytes().to_path_buf();
    drop(partial);

    let read = Arc::new(Mutex::new(0));
    let on_progress: ProgressListener = Box::new({
        let read = read.clone();
        move |event| {
            if let GenericProgressEvent::BytesRead { read: bytes, .. } = event {
                *read.lock().unwrap() += bytes;
            }
            Box::pin(async {})
        }
    });
    let result = download_video_id(
        &MediaApis::from_apis([], [fake().boxed()]),
        &library().await,
        path.to_str().unwrap(),
        &tube(),
        &Id::from(id),
        AudioQualityTier::Highest,
        Arc::new(switchy_async::sync::Mutex::new(on_progress)),
        Arc::new(AtomicF64::new(0.0)),
        Some(Duration::from_secs(30)),
    )
    .await;
    assert_eq!(result.unwrap().path, path.to_str().unwrap());
    assert_eq!(*read.lock().unwrap(), source.len() - 50_000);
    assert!(!left.exists());
    assert_eq!(decoded_frames(&path, "opus"), OPUS_FRAMES);
}

#[test_log::test(switchy_async::test)]
async fn what_has_no_audio_only_stream_is_not_downloaded() {
    let directory = tempfile::tempdir().unwrap();

    // Not a video of the source.
    let Download { result, .. } =
        download(FakeVideoApi::new(tube()), "dl_none_001", directory.path()).await;
    assert!(
        matches!(result, Err(DownloadVideoError::NotFound)),
        "{result:?}"
    );

    // A muxed stream: its video isn't downloaded.
    let id = "dl_muxed_01";
    let mut muxed = m4a_aac();
    muxed.video = Some(VideoStreamInfo::new(VideoCodec::H264));
    let api = FakeVideoApi::new(tube())
        .with_videos(vec![video(id, vec![])])
        .with_streams(
            id,
            vec![local_stream(id, fixture("sine_sweep_140.m4a"), muxed)],
        );
    let Download { result, db, .. } = download(api, id, directory.path()).await;
    assert!(
        matches!(result, Err(DownloadVideoError::NotAudioOnly(_))),
        "{result:?}"
    );
    // Nothing was saved or added to the library.
    assert!(
        std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .is_none()
    );
    assert_eq!(
        LibraryVideoApi::new(db)
            .videos(None, None, None)
            .await
            .unwrap()
            .total(),
        Some(0)
    );

    // A stream that isn't what its format says can't be remuxed: nothing is left.
    let id = "dl_broken01";
    let api = FakeVideoApi::new(tube())
        .with_videos(vec![video(id, vec![])])
        .with_streams(
            id,
            vec![local_stream(id, fixture("sine_sweep_140.m4a"), webm_opus())],
        );
    let Download { result, .. } = download(api, id, directory.path()).await;
    assert!(
        matches!(
            result,
            Err(DownloadVideoError::Remux(RemuxError::Invalid(_)))
        ),
        "{result:?}"
    );
    let path = video_download_path(directory.path(), &video(id, vec![]));
    assert!(!path.exists());
    // Nor the fetched bytes: downloading it again fetches them afresh.
    assert!(
        std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .next()
            .is_none()
    );

    // A source without videos.
    let db = library().await;
    let (on_progress, _) = listener();
    let result = download_video_id(
        &MediaApis::new(),
        &db,
        "/nowhere/x.opus",
        &tube(),
        &Id::from("dl_noapi_01"),
        AudioQualityTier::Highest,
        on_progress,
        Arc::new(AtomicF64::new(0.0)),
        None,
    )
    .await;
    assert!(
        matches!(&result, Err(DownloadVideoError::ApiNotFound(source)) if *source == tube()),
        "{result:?}"
    );
}

#[test_log::test(switchy_async::test)]
async fn video_tasks_name_their_files_by_channel_and_carry_the_video() {
    let directory = Path::new("/downloads");
    let mut no_channel = video("task_v2", vec![]);
    no_channel.channel = None;
    let api = FakeVideoApi::new(tube()).with_videos(vec![
        video("task_v1", vec![Thumbnail::new("https://i/task_v1.jpg")]),
        no_channel,
    ]);

    let tasks = get_create_download_tasks_for_video_ids(
        &api,
        &[Id::from("task_v1"), Id::from("task_v2")],
        directory,
        Some(AudioQualityTier::Low),
    )
    .await
    .unwrap();
    assert_eq!(
        tasks,
        vec![
            CreateDownloadTask {
                item: DownloadItem::Video {
                    source: DownloadApiSource::Api(tube()),
                    video_id: Id::from("task_v1"),
                    quality: AudioQualityTier::Low,
                    channel_id: Some(Id::from("UCacoustics")),
                    channel: Some("Musical Acoustics".to_string()),
                    title: "Sine Sweep (20 Hz - 20 kHz)".to_string(),
                    contains_cover: true,
                },
                file_path: "/downloads/Musical_Acoustics/Sine_Sweep__20_Hz___20_kHz__task_v1.opus"
                    .to_string(),
            },
            CreateDownloadTask {
                item: DownloadItem::Video {
                    source: DownloadApiSource::Api(tube()),
                    video_id: Id::from("task_v2"),
                    quality: AudioQualityTier::Low,
                    channel_id: None,
                    channel: None,
                    title: "Sine Sweep (20 Hz - 20 kHz)".to_string(),
                    contains_cover: false,
                },
                file_path: "/downloads/Unknown_Channel/Sine_Sweep__20_Hz___20_kHz__task_v2.opus"
                    .to_string(),
            },
        ]
    );

    // The highest quality by default.
    let tasks =
        get_create_download_tasks_for_video_ids(&api, &[Id::from("task_v1")], directory, None)
            .await
            .unwrap();
    assert_eq!(tasks[0].item.quality(), Some(&AudioQualityTier::Highest));

    let error = get_create_download_tasks_for_video_ids(
        &api,
        &[Id::from("task_v1"), Id::from("missing")],
        directory,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, GetCreateDownloadTasksError::NotFound),
        "{error:?}"
    );
}

#[test_log::test(switchy_async::test)]
async fn videos_are_only_downloaded_from_a_source_with_videos() {
    let db = library().await;
    let request = |source: DownloadApiSource| crate::DownloadRequest {
        directory: PathBuf::from("/downloads"),
        track_id: None,
        track_ids: None,
        album_id: None,
        album_ids: None,
        download_album_cover: None,
        download_artist_cover: None,
        video_id: Some(Id::from("dl_request1")),
        video_ids: None,
        quality: None,
        source,
    };

    let error = crate::download(
        "videos",
        request(DownloadApiSource::MoosicBox("http://elsewhere".into())),
        db.clone(),
        MediaApis::new(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, crate::DownloadError::InvalidVideoSource),
        "{error:?}"
    );

    let error = crate::download(
        "videos",
        request(DownloadApiSource::Api(tube())),
        db,
        MediaApis::new(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, crate::DownloadError::VideoApiNotFound(source) if *source == tube()),
        "{error:?}"
    );
}
