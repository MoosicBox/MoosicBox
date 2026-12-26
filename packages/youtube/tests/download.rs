//! Downloading `YouTube` audio (spec/youtube Phase 10): the provider resolves a
//! video to an audio-only googlevideo stream (a scripted extractor standing in
//! for yt-dlp, a fake googlevideo serving the captured itags and the
//! thumbnail), and the downloader saves it.
//!
//! * Itag 251 (Opus in `WebM`) is remuxed to an Ogg Opus `.opus` file that
//!   decodes to exactly the `WebM`'s samples; itag 140 (AAC in MP4) is kept as
//!   an `.m4a` file.
//! * Either is tagged with the video's title, its channel as the artist, its
//!   upload date, and its thumbnail as the cover, and saved in its channel's
//!   folder.
//! * The video is added to the library, linked to the file: the library video
//!   is local and plays the file.
//! * Through the download queue, a video task ends finished with the path of
//!   the file it was saved as.

mod common;

use std::{
    io::Cursor,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use atomic_float::AtomicF64;
use common::{
    NoSleep,
    googlevideo::{GOOGLEVIDEO, PlayerOnly, ScriptedExtractor, extracted},
};
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};
use moosicbox_audiotags::{MimeType, Tag, TagType};
use moosicbox_downloader::{
    AudioQualityTier, DownloadApiSource, MoosicboxDownloader, create_download_tasks,
    queue::{DownloadQueue, GenericProgressEvent, ProgressListener},
    video::{
        CoverArt, DownloadVideoError, VideoTags, download_video_id,
        get_create_download_tasks_for_video_ids,
    },
};
use moosicbox_library::video::LibraryVideoApi;
use moosicbox_media_api::MediaApis;
use moosicbox_music_api_models::{
    MediaOrigin, MediaQualityRequest, MediaRef, MediaStreamSource, StreamFormat,
};
use moosicbox_music_models::id::Id;
use moosicbox_ogg_opus::OggOpusReader;
use moosicbox_video_api::VideoApi;
use moosicbox_video_models::VideoSource;
use moosicbox_youtube::{
    API_SOURCE, YoutubeVideoApi,
    auth::{AuthOptions, YoutubeAuths, oauth::OAuthClient},
    extract::StreamCache,
};
use pretty_assertions::assert_eq;
use switchy_database::{profiles::LibraryDatabase, query::FilterableQuery as _};
use symphonia::core::formats::probe::Hint;

/// Frames the fixtures decode to (`FFmpeg` agrees): the Opus one with its
/// pre-skip and end padding trimmed, as an Ogg Opus file has them.
const OPUS_FRAMES: usize = 368_919;
const AAC_FRAMES: usize = 340_992;

/// The captured player response's channel and publish date.
const CHANNEL: &str = "Blender";

/// A tiny JPEG image: the thumbnail googlevideo's stand-in serves.
const JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 0xFF, 0xD9,
];

fn media(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/media/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// A profile's provider over a scripted extractor, the library, and the
/// profile's media APIs (the provider and the library's video API).
struct Profile {
    extractor: Arc<ScriptedExtractor>,
    db: LibraryDatabase,
    apis: MediaApis,
}

/// A fresh profile whose videos have the thumbnail at `thumbnail`.
async fn profile(thumbnail: &str) -> Profile {
    // The provider's clock is simulated: run it at the wall clock, which file
    // serving reads URL expiry against.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    switchy_time::simulator::set_epoch_offset(u64::try_from(now.as_millis()).unwrap());
    switchy_time::simulator::set_step_multiplier(0);
    switchy_time::simulator::reset_step();

    let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library(&*database).await.unwrap();
    let db: LibraryDatabase = Arc::new(database).into();
    let auths = YoutubeAuths::new(AuthOptions::new(OAuthClient::http(Duration::from_secs(1))));
    let auth = auths.get("download", &db).await.unwrap();
    let extractor = Arc::new(ScriptedExtractor::default());
    let api = YoutubeVideoApi::builder(auth, Arc::new(StreamCache::new(extractor.clone())))
        .transport(Arc::new(PlayerOnly::with_thumbnail(GOOGLEVIDEO.serve(
            thumbnail,
            JPEG.to_vec(),
            None,
        ))))
        .sleeper(Arc::new(NoSleep::default()))
        .build()
        .await
        .unwrap();
    let apis = MediaApis::from_apis(
        [],
        [
            Arc::new(Box::new(api.cached()) as Box<dyn VideoApi>),
            Arc::new(Box::new(LibraryVideoApi::new(db.clone())) as Box<dyn VideoApi>),
        ],
    );
    Profile {
        extractor,
        db,
        apis,
    }
}

impl Profile {
    /// Scripts `id`'s one extraction: the captured format `format_id` at a
    /// googlevideo URL serving the fixture `fixture`, sized.
    fn script(&self, id: &str, format_id: &str, fixture: &str) -> String {
        let bytes = media(fixture);
        let size = bytes.len() as u64;
        let path = format!("/videoplayback/{id}?itag={format_id}");
        let url = GOOGLEVIDEO.serve(&path, bytes, None);
        self.extractor
            .script(id, vec![extracted(id, format_id, url, Some(size))]);
        path
    }

    /// Downloads `id`'s audio into `directory`, returning the result and what
    /// the download announced (paths, and its size).
    async fn download(
        &self,
        id: &str,
        directory: &std::path::Path,
    ) -> (
        Result<moosicbox_downloader::video::DownloadedVideo, DownloadVideoError>,
        Vec<String>,
    ) {
        let api = self.apis.video(&API_SOURCE).unwrap();
        let video = api.video(&Id::from(id)).await.unwrap().unwrap();
        let path = moosicbox_downloader::video::video_download_path(directory, &video);
        let events = Arc::new(std::sync::Mutex::new(vec![]));
        let listener: ProgressListener = Box::new({
            let events = events.clone();
            move |event| {
                match event {
                    GenericProgressEvent::Path { path } => {
                        events.lock().unwrap().push(format!("path {path}"));
                    }
                    GenericProgressEvent::Size { bytes } => {
                        events.lock().unwrap().push(format!("size {bytes:?}"));
                    }
                    GenericProgressEvent::BytesRead { .. }
                    | GenericProgressEvent::Speed { .. }
                    | GenericProgressEvent::Publishing => {}
                }
                Box::pin(async {})
            }
        });
        let result = download_video_id(
            &self.apis,
            &self.db,
            path.to_str().unwrap(),
            &API_SOURCE,
            &Id::from(id),
            AudioQualityTier::Highest,
            Arc::new(switchy_async::sync::Mutex::new(listener)),
            Arc::new(AtomicF64::new(0.0)),
            Some(Duration::from_secs(30)),
        )
        .await;
        let events = events.lock().unwrap().clone();
        (result, events)
    }
}

fn decoded_frames(path: &std::path::Path, extension: &str) -> usize {
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let bytes = std::fs::read(path).unwrap();
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    captured.take_interleaved().len() / 2
}

/// Every upstream `GET` of `path` asked for a bounded range.
fn assert_bounded(path: &str) {
    let ranges = GOOGLEVIDEO.ranges(path);
    assert!(!ranges.is_empty());
    for range in ranges.iter().filter(|range| *range != "HEAD") {
        let (_, last) = range
            .strip_prefix("bytes=")
            .and_then(|range| range.split_once('-'))
            .unwrap_or_else(|| panic!("not a range: {range}"));
        assert!(!last.is_empty(), "open-ended: {range}");
    }
}

/// The library video the download linked, local and playing `file`.
async fn assert_linked(profile: &Profile, video: &moosicbox_video_models::Video, file: &str) {
    assert_eq!(video.source, VideoSource::Local);
    let Id::Number(library_id) = video.id else {
        panic!("not a library id: {}", video.id);
    };
    assert_eq!(
        video.sources.get(&API_SOURCE),
        Some(&Id::from(video.title.trim_start_matches("Video ")))
    );
    let resolved = profile
        .apis
        .resolve_source(
            &MediaRef::video(library_id, MediaOrigin::Local),
            MediaQualityRequest::audio_only(AudioQualityTier::Highest),
        )
        .await
        .unwrap()
        .unwrap();
    let MediaStreamSource::LocalFilePath { path, format, .. } = resolved else {
        panic!("the library video doesn't play its file: {resolved:?}");
    };
    assert_eq!(path, file);
    assert_eq!(
        Some(format),
        std::path::Path::new(file)
            .extension()
            .and_then(|x| x.to_str())
            .and_then(StreamFormat::from_extension)
    );
}

#[test_log::test(actix_web::test)]
async fn itag_251_is_downloaded_as_a_tagged_ogg_opus_in_its_channels_folder() {
    const ID: &str = "dlOpus00251";
    let profile = profile(&format!("/vi/{ID}/hqdefault.jpg")).await;
    let path = profile.script(ID, "251", "sine_sweep_251.webm");
    let directory = tempfile::tempdir().unwrap();

    let (result, events) = profile.download(ID, directory.path()).await;
    let downloaded = result.unwrap();

    let saved = directory
        .path()
        .join(CHANNEL)
        .join(format!("Video_{ID}_{ID}.opus"));
    assert_eq!(downloaded.path, saved.to_str().unwrap());
    // It's saved where it was to be, so no other path is announced
    assert_eq!(events, vec!["size Some(121422)".to_string()]);
    let files = std::fs::read_dir(saved.parent().unwrap()).unwrap().count();
    assert_eq!(files, 1, "nothing it was made from is left");
    assert_bounded(&path);

    let mut reader = OggOpusReader::new(std::fs::File::open(&saved).unwrap()).unwrap();
    let video = profile
        .apis
        .video(&API_SOURCE)
        .unwrap()
        .video(&Id::from(ID))
        .await
        .unwrap()
        .unwrap();
    let cover = CoverArt::from_image(JPEG.to_vec(), 480, 360).unwrap();
    assert_eq!(
        reader.tags(),
        &VideoTags::new(&video, Some(cover)).opus_tags()
    );
    let comments = reader
        .tags()
        .comments
        .iter()
        .map(|comment| String::from_utf8_lossy(comment).into_owned())
        .collect::<Vec<_>>();
    assert_eq!(comments[0], format!("TITLE=Video {ID}"));
    assert_eq!(comments[1], format!("ARTIST={CHANNEL}"));
    assert!(comments[2].starts_with("DATE=2016-01-"), "{comments:?}");
    assert!(
        comments[3].starts_with("METADATA_BLOCK_PICTURE="),
        "{comments:?}"
    );
    while reader.next_packet().unwrap().is_some() {}
    assert_eq!(decoded_frames(&saved, "opus"), OPUS_FRAMES);

    assert_linked(&profile, &downloaded.video, &downloaded.path).await;
}

#[test_log::test(actix_web::test)]
async fn itag_140_is_kept_as_a_tagged_m4a_in_its_channels_folder() {
    const ID: &str = "dlM4a000140";
    let profile = profile(&format!("/vi/{ID}/hqdefault.jpg")).await;
    let path = profile.script(ID, "140", "sine_sweep_140.m4a");
    let directory = tempfile::tempdir().unwrap();

    let (result, events) = profile.download(ID, directory.path()).await;
    let downloaded = result.unwrap();

    let saved = directory
        .path()
        .join(CHANNEL)
        .join(format!("Video_{ID}_{ID}.m4a"));
    assert_eq!(downloaded.path, saved.to_str().unwrap());
    assert_eq!(
        events,
        vec![
            format!("path {}", saved.display()),
            "size Some(125918)".to_string(),
        ]
    );
    assert_bounded(&path);

    let tag = Tag::new()
        .with_tag_type(TagType::Mp4)
        .read_from_path(&saved)
        .unwrap();
    assert_eq!(tag.title(), Some(format!("Video {ID}").as_str()));
    assert_eq!(tag.artist(), Some(CHANNEL));
    assert!(
        tag.date()
            .is_some_and(|date| date.to_string().starts_with("2016-01-")),
        "{:?}",
        tag.date()
    );
    let cover = tag.album_cover().unwrap();
    assert_eq!((cover.mime_type, cover.data), (MimeType::Jpeg, JPEG));
    assert_eq!(decoded_frames(&saved, "m4a"), AAC_FRAMES);

    assert_linked(&profile, &downloaded.video, &downloaded.path).await;
}

#[test_log::test(actix_web::test)]
async fn a_video_without_an_audio_stream_is_not_downloaded() {
    const ID: &str = "dlNoStream1";
    let profile = profile(&format!("/vi/{ID}/hqdefault.jpg")).await;
    let directory = tempfile::tempdir().unwrap();

    // yt-dlp finds nothing: the video can't be resolved, so nothing is saved.
    let (result, _) = profile.download(ID, directory.path()).await;
    assert!(
        matches!(result, Err(DownloadVideoError::MediaSource(_))),
        "{result:?}"
    );
    assert!(
        std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .is_none()
    );
    assert_eq!(
        LibraryVideoApi::new(profile.db.clone())
            .videos(None, None, None)
            .await
            .unwrap()
            .total(),
        Some(0)
    );
}

#[test_log::test(actix_web::test)]
async fn a_queued_video_task_finishes_at_the_path_of_its_file() {
    const ID: &str = "dlQueued251";
    let profile = profile(&format!("/vi/{ID}/hqdefault.jpg")).await;
    profile.script(ID, "251", "sine_sweep_251.webm");
    let directory = tempfile::tempdir().unwrap();

    let api = profile.apis.video(&API_SOURCE).unwrap();
    let tasks =
        get_create_download_tasks_for_video_ids(&**api, &[Id::from(ID)], directory.path(), None)
            .await
            .unwrap();
    assert_eq!(
        tasks[0].item.source(),
        &DownloadApiSource::Api(API_SOURCE.clone())
    );
    let tasks = create_download_tasks(&profile.db, tasks).await.unwrap();
    let task_id = tasks[0].id;

    let mut queue = DownloadQueue::new()
        .with_scan(false)
        .with_database(profile.db.clone())
        .with_downloader(Box::new(MoosicboxDownloader::new(
            profile.db.clone(),
            profile.apis.clone(),
        )));
    queue.add_tasks_to_queue(tasks).await;
    queue.process().await.unwrap().unwrap();

    let saved = directory
        .path()
        .join(CHANNEL)
        .join(format!("Video_{ID}_{ID}.opus"));
    let mut state = String::new();
    for _ in 0..600 {
        let row = profile
            .db
            .select("download_tasks")
            .where_eq("id", task_id)
            .execute_first(&*profile.db)
            .await
            .unwrap()
            .unwrap();
        state = row.get("state").unwrap().as_str().unwrap().to_string();
        if state == "FINISHED" || state == "ERROR" {
            assert_eq!(
                row.get("file_path").unwrap().as_str(),
                Some(saved.to_str().unwrap())
            );
            break;
        }
        switchy_async::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state, "FINISHED");
    assert_eq!(decoded_frames(&saved, "opus"), OPUS_FRAMES);
    assert_eq!(
        moosicbox_library::db::video::get_video_files(&profile.db)
            .await
            .unwrap(),
        vec![saved.to_str().unwrap().to_string()]
    );
}
