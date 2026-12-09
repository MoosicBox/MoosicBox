use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader, Write as _},
    net::TcpListener,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use moosicbox_media_api::test_utils::FakeVideoApi;
use moosicbox_music_api::models::{MediaQualityRequest, MediaStreamSource};
use moosicbox_music_models::{ApiSource, PlaybackQuality, id::Id};
use moosicbox_paging::PagingResult;
use moosicbox_video_api::{Error, VideoApi};
use moosicbox_video_models::{
    Channel, Thumbnail, Video, VideoArtworkKind, VideoOrId, VideoPlaylist, VideoSource,
};
use pretty_assertions::assert_eq;

use super::*;

fn tube() -> ApiSource {
    ApiSource::register("VideoArtworkTube", "Video Artwork Tube")
}

#[cfg(any(feature = "image", feature = "libvips"))]
/// A PNG of `width` x `height`.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(width, height, image::Rgb([30, 90, 200]))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

#[cfg(any(feature = "image", feature = "libvips"))]
fn size(bytes: &[u8]) -> (u32, u32) {
    let image = image::load_from_memory(bytes).unwrap();
    (image.width(), image.height())
}

/// A stand-in image host on a local port: answers each path it was given
/// with its status and body (404 for any other), and records every path
/// asked for.
struct ImageHost {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl ImageHost {
    fn new(routes: Vec<(&str, u16, Vec<u8>)>) -> Self {
        let routes = routes
            .into_iter()
            .map(|(path, status, body)| (path.to_string(), (status, body)))
            .collect::<BTreeMap<_, _>>();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(vec![]));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split(' ').nth(1).unwrap_or_default().to_string();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                }
                seen.lock().unwrap().push(path.clone());
                let (status, body) = routes
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| (404, b"not found".to_vec()));
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        Self { url, requests }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.url)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

fn video(id: &str, thumbnails: Vec<Thumbnail>) -> Video {
    Video {
        id: Id::String(id.to_string()),
        title: id.to_string(),
        thumbnails,
        source: VideoSource::Api(tube()),
        api_source: tube(),
        ..Video::default()
    }
}

fn request(kind: VideoArtworkKind, id: &str, width: u32, height: u32) -> VideoArtworkRequest {
    VideoArtworkRequest {
        kind,
        id: Id::String(id.to_string()),
        source: tube(),
        width,
        height,
    }
}

fn cache_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "moosicbox-video-artwork-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Counts the artwork lookups that reach `inner`.
struct Counting {
    inner: FakeVideoApi,
    artwork_calls: Arc<Mutex<Vec<(VideoArtworkKind, Id)>>>,
    failing: bool,
    account: Vec<Thumbnail>,
}

impl Counting {
    fn new(inner: FakeVideoApi) -> Self {
        Self {
            inner,
            artwork_calls: Arc::new(Mutex::new(vec![])),
            failing: false,
            account: vec![],
        }
    }

    fn calls(&self) -> usize {
        self.artwork_calls.lock().unwrap().len()
    }
}

#[async_trait]
impl VideoApi for Counting {
    fn source(&self) -> &ApiSource {
        self.inner.source()
    }

    async fn video(&self, video_id: &Id) -> Result<Option<Video>, Error> {
        self.inner.video(video_id).await
    }

    async fn channel(&self, channel_id: &Id) -> Result<Option<Channel>, Error> {
        self.inner.channel(channel_id).await
    }

    async fn channel_videos(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        self.inner.channel_videos(channel_id, offset, limit).await
    }

    async fn video_playlist(&self, playlist_id: &Id) -> Result<Option<VideoPlaylist>, Error> {
        self.inner.video_playlist(playlist_id).await
    }

    async fn video_playlist_items(
        &self,
        playlist_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        self.inner
            .video_playlist_items(playlist_id, offset, limit)
            .await
    }

    async fn video_source(
        &self,
        video: VideoOrId,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        self.inner.video_source(video, quality).await
    }

    async fn video_size(
        &self,
        video: VideoOrId,
        source: &MediaStreamSource,
        quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error> {
        self.inner.video_size(video, source, quality).await
    }

    async fn account_artwork(&self) -> Result<Vec<Thumbnail>, Error> {
        if self.failing {
            return Err(Error::Unauthorized);
        }
        Ok(self.account.clone())
    }

    async fn artwork(&self, kind: VideoArtworkKind, id: &Id) -> Result<Vec<Thumbnail>, Error> {
        self.artwork_calls.lock().unwrap().push((kind, id.clone()));
        if self.failing {
            return Err(Error::Unauthorized);
        }
        self.inner.artwork(kind, id).await
    }
}

#[cfg(any(feature = "image", feature = "libvips"))]
#[test_log::test(switchy_async::test(real_time))]
async fn the_smallest_covering_thumbnail_is_resized_cached_and_served_again() {
    let host = ImageHost::new(vec![
        ("/small.png", 200, png(120, 90)),
        ("/medium.png", 200, png(320, 180)),
        ("/large.png", 200, png(1280, 720)),
    ]);
    let api = Counting::new(FakeVideoApi::new(tube()).with_videos(vec![video(
        "v1",
        vec![
            Thumbnail::new(host.url("/small.png")).with_size(120, 90),
            Thumbnail::new(host.url("/large.png")).with_size(1280, 720),
            Thumbnail::new(host.url("/medium.png")).with_size(320, 180),
        ],
    )]));
    let dir = cache_dir("resize");
    let request = request(VideoArtworkKind::Video, "v1", 160, 160);

    let artwork = get_video_artwork(&api, &request, &dir).await.unwrap();
    assert_eq!(artwork.content_type, "image/webp");
    assert!(!artwork.cached);
    assert_eq!(
        image::guess_format(&artwork.bytes).unwrap(),
        image::ImageFormat::WebP
    );
    // Covers the 160x160 box, keeping its 16:9 shape.
    assert_eq!(size(&artwork.bytes), (285, 160));
    assert_eq!(host.requests(), ["/medium.png"]);
    assert_eq!(api.calls(), 1);

    // Cached on disk under its source, kind, id, and size.
    let cached = dir
        .join("covers")
        .join("VideoArtworkTube")
        .join("videos")
        .join("v1_160x160.webp");
    assert_eq!(std::fs::read(&cached).unwrap(), artwork.bytes);

    // Served again from the cache: no lookup, no fetch.
    let again = get_video_artwork(&api, &request, &dir).await.unwrap();
    assert!(again.cached);
    assert_eq!(again.bytes, artwork.bytes);
    assert_eq!(again.content_type, "image/webp");
    assert_eq!(api.calls(), 1);
    assert_eq!(host.requests(), ["/medium.png"]);

    // Another size is its own image, from the thumbnail that covers it.
    let large = get_video_artwork(
        &api,
        &self::request(VideoArtworkKind::Video, "v1", 640, 360),
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(size(&large.bytes), (640, 360));
    assert_eq!(host.requests(), ["/medium.png", "/large.png"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(any(feature = "image", feature = "libvips"))]
#[test_log::test(switchy_async::test(real_time))]
async fn channels_and_playlists_are_resolved_through_the_source() {
    let host = ImageHost::new(vec![
        ("/avatar.png", 200, png(176, 176)),
        ("/playlist.png", 200, png(336, 188)),
        ("/banner.png", 200, png(1060, 175)),
    ]);
    let api = Counting::new(
        FakeVideoApi::new(tube())
            .with_channels(vec![Channel {
                id: Id::String("UC1".into()),
                thumbnails: vec![Thumbnail::new(host.url("/avatar.png")).with_size(176, 176)],
                banner: Some(Thumbnail::new(host.url("/banner.png")).with_size(1060, 175)),
                api_source: tube(),
                ..Channel::default()
            }])
            .with_playlist(
                VideoPlaylist {
                    id: Id::String("PL1".into()),
                    thumbnails: vec![Thumbnail::new(host.url("/playlist.png")).with_size(336, 188)],
                    api_source: tube(),
                    ..VideoPlaylist::default()
                },
                vec![],
            ),
    );
    let dir = cache_dir("kinds");

    let avatar = get_video_artwork(
        &api,
        &request(VideoArtworkKind::Channel, "UC1", 88, 88),
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(size(&avatar.bytes), (88, 88));
    let playlist = get_video_artwork(
        &api,
        &request(VideoArtworkKind::VideoPlaylist, "PL1", 100, 100),
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(size(&playlist.bytes), (179, 100));
    // A channel's banner keeps its wide shape
    let banner = get_video_artwork(
        &api,
        &request(VideoArtworkKind::ChannelBanner, "UC1", 530, 80),
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(size(&banner.bytes), (530, 88));
    assert_eq!(
        *api.artwork_calls.lock().unwrap(),
        [
            (VideoArtworkKind::Channel, Id::String("UC1".into())),
            (VideoArtworkKind::VideoPlaylist, Id::String("PL1".into())),
            (VideoArtworkKind::ChannelBanner, Id::String("UC1".into())),
        ]
    );
    assert!(
        dir.join("covers/VideoArtworkTube/channel-banners/UC1_530x80.webp")
            .is_file()
    );
    assert!(
        dir.join("covers/VideoArtworkTube/channels/UC1_88x88.webp")
            .is_file()
    );
    assert!(
        dir.join("covers/VideoArtworkTube/video-playlists/PL1_100x100.webp")
            .is_file()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(any(feature = "image", feature = "libvips"))]
#[test_log::test(switchy_async::test(real_time))]
async fn a_thumbnail_that_fails_to_load_falls_back_to_the_next_best() {
    let host = ImageHost::new(vec![
        ("/broken.png", 200, b"<html>not an image</html>".to_vec()),
        ("/small.png", 200, png(120, 90)),
    ]);
    let api = Counting::new(FakeVideoApi::new(tube()).with_videos(vec![video(
        "v1",
        vec![
            Thumbnail::new(host.url("/small.png")).with_size(120, 90),
            Thumbnail::new(host.url("/missing.png")).with_size(1280, 720),
            Thumbnail::new(host.url("/broken.png")).with_size(640, 360),
        ],
    )]));
    let dir = cache_dir("fallback");

    let artwork = get_video_artwork(
        &api,
        &request(VideoArtworkKind::Video, "v1", 300, 300),
        &dir,
    )
    .await
    .unwrap();
    // The smallest covering one isn't an image, the next largest is missing:
    // the small one, never enlarged.
    assert_eq!(size(&artwork.bytes), (120, 90));
    assert_eq!(
        host.requests(),
        ["/broken.png", "/missing.png", "/small.png"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(any(feature = "image", feature = "libvips"))]
#[test_log::test(switchy_async::test(real_time))]
async fn artwork_none_of_whose_images_load_is_an_error_and_not_cached() {
    let host = ImageHost::new(vec![("/broken.png", 200, b"nope".to_vec())]);
    let api = Counting::new(FakeVideoApi::new(tube()).with_videos(vec![video(
        "v1",
        vec![
            Thumbnail::new(host.url("/missing.png")).with_size(320, 180),
            Thumbnail::new(host.url("/broken.png")).with_size(120, 90),
            Thumbnail::new("ftp://elsewhere/x.png"),
        ],
    )]));
    let dir = cache_dir("failing");
    let request = request(VideoArtworkKind::Video, "v1", 100, 100);

    let error = get_video_artwork(&api, &request, &dir).await.unwrap_err();
    let VideoArtworkError::Fetch { what, errors } = &error else {
        panic!("not a fetch error: {error:?}");
    };
    assert_eq!(*what, "videos 'v1' from VideoArtworkTube");
    assert!(errors.contains("/missing.png: HTTP 404"), "{errors}");
    assert!(errors.contains("/broken.png: not an image"), "{errors}");
    assert!(
        errors.contains("ftp://elsewhere/x.png: not an http(s) URL"),
        "{errors}"
    );
    assert!(!dir.exists());

    // Asked again, it tries again.
    get_video_artwork(&api, &request, &dir).await.unwrap_err();
    assert_eq!(api.calls(), 2);
}

#[test_log::test(switchy_async::test(real_time))]
async fn artwork_whose_every_image_does_not_exist_is_missing() {
    // Like the thumbnails of a video id that doesn't exist: the source
    // answers 404 (or 410) for each.
    let host = ImageHost::new(vec![("/gone.png", 410, vec![])]);
    let api = Counting::new(FakeVideoApi::new(tube()).with_videos(vec![video(
        "v1",
        vec![
            Thumbnail::new(host.url("/missing.png")).with_size(320, 180),
            Thumbnail::new(host.url("/gone.png")).with_size(1280, 720),
        ],
    )]));
    let dir = cache_dir("missing");

    let error = get_video_artwork(
        &api,
        &request(VideoArtworkKind::Video, "v1", 100, 100),
        &dir,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, VideoArtworkError::Missing { what } if what == "videos 'v1' from VideoArtworkTube"),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "No artwork for videos 'v1' from VideoArtworkTube exists"
    );
    assert_eq!(host.requests(), ["/missing.png", "/gone.png"]);
    assert!(!dir.exists());
}

#[test_log::test(switchy_async::test(real_time))]
async fn items_without_artwork_or_that_do_not_exist_are_not_found() {
    let api = Counting::new(FakeVideoApi::new(tube()).with_videos(vec![video("bare", vec![])]));
    let dir = cache_dir("not-found");

    for id in ["bare", "missing"] {
        let error = get_video_artwork(&api, &request(VideoArtworkKind::Video, id, 10, 10), &dir)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, VideoArtworkError::NotFound { id: found, .. } if *found == Id::String(id.into())),
            "{error:?}"
        );
        assert!(
            matches!(&error, VideoArtworkError::NotFound { kind: VideoArtworkKind::Video, api_source, .. } if *api_source == tube()),
            "{error:?}"
        );
        assert!(
            error
                .to_string()
                .starts_with(&format!("No artwork for videos '{id}' from ")),
            "{error}"
        );
    }
}

#[test_log::test(switchy_async::test(real_time))]
async fn a_source_that_fails_is_the_artworks_error() {
    let mut api = Counting::new(FakeVideoApi::new(tube()));
    api.failing = true;

    let error = get_video_artwork(
        &api,
        &request(VideoArtworkKind::Channel, "UC1", 10, 10),
        &cache_dir("source-error"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, VideoArtworkError::VideoApi(Error::Unauthorized)),
        "{error:?}"
    );
}

#[test_log::test(switchy_async::test(real_time))]
async fn sizes_out_of_range_are_refused_before_anything_is_asked() {
    let api = Counting::new(FakeVideoApi::new(tube()));
    for (width, height) in [(0, 10), (10, 0), (MAX_DIMENSION + 1, 10), (10, u32::MAX)] {
        let error = get_video_artwork(
            &api,
            &request(VideoArtworkKind::Video, "v1", width, height),
            &cache_dir("sizes"),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error, VideoArtworkError::InvalidSize { width: w, height: h } if (w, h) == (width, height)),
            "{error:?}"
        );
    }
    assert_eq!(api.calls(), 0);
}

#[test_log::test]
fn cache_paths_keep_every_id_inside_its_directory() {
    let dir = Path::new("/cache");
    let mut request = request(VideoArtworkKind::VideoPlaylist, "../../etc/passwd", 1, 2);
    assert_eq!(
        cache_base(dir, &request),
        Path::new(
            "/cache/covers/VideoArtworkTube/video-playlists/%2E%2E%2F%2E%2E%2Fetc%2Fpasswd_1x2"
        )
    );
    request.id = Id::Number(42);
    request.kind = VideoArtworkKind::Video;
    assert_eq!(
        cache_base(dir, &request),
        Path::new("/cache/covers/VideoArtworkTube/videos/42_1x2")
    );
    assert_eq!(file_name_safe("a-Z_9"), "a-Z_9");
    assert_eq!(file_name_safe("a b.c"), "a%20b%2Ec");
    assert_eq!(
        ArtworkEncoding::Jpeg.path(&cache_base(dir, &request)),
        Path::new("/cache/covers/VideoArtworkTube/videos/42_1x2.jpeg")
    );
}

#[cfg(any(feature = "image", feature = "libvips"))]
#[test_log::test(switchy_async::test(real_time))]
async fn the_accounts_avatar_is_served_and_cached_by_its_url() {
    let host = ImageHost::new(vec![
        ("/me.png", 200, png(176, 176)),
        ("/other.png", 200, png(88, 88)),
    ]);
    let mut api = Counting::new(FakeVideoApi::new(tube()));
    api.account = vec![Thumbnail::new(host.url("/me.png"))];
    let dir = cache_dir("account");

    let avatar = get_account_artwork(&api, &tube(), 96, 96, &dir)
        .await
        .unwrap();
    assert_eq!(size(&avatar.bytes), (96, 96));
    assert!(!avatar.cached);
    let again = get_account_artwork(&api, &tube(), 96, 96, &dir)
        .await
        .unwrap();
    assert!(again.cached);
    assert_eq!(host.requests(), ["/me.png"]);

    // Another account's avatar is its own.
    api.account = vec![Thumbnail::new(host.url("/other.png"))];
    let other = get_account_artwork(&api, &tube(), 96, 96, &dir)
        .await
        .unwrap();
    assert!(!other.cached);
    assert_eq!(size(&other.bytes), (88, 88));
    assert_eq!(host.requests(), ["/me.png", "/other.png"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test_log::test(switchy_async::test(real_time))]
async fn without_an_account_avatar_there_is_none_to_serve() {
    let api = Counting::new(FakeVideoApi::new(tube()));
    let dir = cache_dir("no-account");
    let error = get_account_artwork(&api, &tube(), 10, 10, &dir)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, VideoArtworkError::NoAccountArtwork { api_source } if *api_source == tube()),
        "{error:?}"
    );

    let mut failing = Counting::new(FakeVideoApi::new(tube()));
    failing.failing = true;
    assert!(matches!(
        get_account_artwork(&failing, &tube(), 10, 10, &dir).await,
        Err(VideoArtworkError::VideoApi(Error::Unauthorized))
    ));
    assert!(matches!(
        get_account_artwork(&api, &tube(), 0, 10, &dir).await,
        Err(VideoArtworkError::InvalidSize { .. })
    ));
}
