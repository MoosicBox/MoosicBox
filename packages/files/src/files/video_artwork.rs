//! Video artwork the server serves, resized to the size a client asks for.
//!
//! Video artwork is video thumbnails, channel avatars and banners, and video
//! playlist thumbnails.
//!
//! A source keeps each piece of artwork in several sizes at its own URLs
//! (`YouTube`'s `i.ytimg.com` and `yt3.ggpht.com`). Clients never fetch them:
//! they ask the server for
//! `/files/{videos|channels|channel-banners|video-playlists}/{id}/{w}x{h}`,
//! and [`get_video_artwork`] answers from its disk cache, or picks the
//! smallest of the source's sizes that covers the box (see
//! [`thumbnails_for_size`]), fetches it, scales it down to cover the box
//! (see [`moosicbox_image::covering_size`]), encodes it, and caches it. The
//! source's sizes come from [`VideoApi::artwork`], which a cached source
//! answers from what it has already listed or found.

use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use bytes::{Bytes, BytesMut};
use futures::StreamExt as _;
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_video_api::VideoApi;
use moosicbox_video_models::{Thumbnail, VideoArtworkKind, thumbnails_for_size};
use thiserror::Error;

/// The largest image the server fetches for a piece of artwork.
pub const MAX_SOURCE_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// How long fetching one source image may take.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// The largest width or height a client may ask for.
pub const MAX_DIMENSION: u32 = 4096;

/// The quality resized artwork is encoded at.
#[cfg(feature = "image")]
const QUALITY: u8 = 80;

/// What a client asks for.
///
/// It is the artwork of `kind` `id` from `source`, to cover a `width` x
/// `height` box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoArtworkRequest {
    /// What the artwork belongs to.
    pub kind: VideoArtworkKind,
    /// Its id in `source`.
    pub id: Id,
    /// The source the id belongs to.
    pub source: ApiSource,
    /// The width of the box to cover, in pixels.
    pub width: u32,
    /// The height of the box to cover, in pixels.
    pub height: u32,
}

/// Resized artwork, ready to serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoArtwork {
    /// The encoded image.
    pub bytes: Bytes,
    /// Its media type, like `image/webp`.
    pub content_type: &'static str,
    /// Whether it came from the disk cache.
    pub cached: bool,
}

/// Why artwork couldn't be served.
#[derive(Debug, Error)]
pub enum VideoArtworkError {
    /// The size asked for is zero or too large
    #[error("Invalid artwork size {width}x{height} (each side 1 to {MAX_DIMENSION})")]
    InvalidSize {
        /// The width asked for
        width: u32,
        /// The height asked for
        height: u32,
    },
    /// The source has none: the item doesn't exist or has no artwork
    #[error("No artwork for {kind} '{id}' from {api_source}")]
    NotFound {
        /// What the artwork belongs to
        kind: VideoArtworkKind,
        /// Its id
        id: Id,
        /// Its source
        api_source: ApiSource,
    },
    /// The source couldn't say what artwork the item has
    #[error(transparent)]
    VideoApi(#[from] moosicbox_video_api::Error),
    /// The source isn't signed in, or doesn't know its account's avatar
    #[error("{api_source} has no account avatar")]
    NoAccountArtwork {
        /// The source
        api_source: ApiSource,
    },
    /// The source says none of the images it offers exists (each answered
    /// HTTP 404 or 410), like the thumbnails of a video that doesn't exist
    #[error("No artwork for {what} exists")]
    Missing {
        /// What the artwork belongs to, like `videos 'abc'`
        what: String,
    },
    /// Every image the source offers failed to load
    #[error("No artwork for {what} could be loaded: {errors}")]
    Fetch {
        /// What the artwork belongs to, like `videos 'abc'`
        what: String,
        /// Why each image failed, in the order they were tried
        errors: String,
    },
    /// The server has no image resizing (neither the `image` nor the
    /// `libvips` feature)
    #[error("No image resize features enabled")]
    NoImageResizeFeaturesEnabled,
    /// The disk cache couldn't be read or written
    #[error(transparent)]
    IO(#[from] std::io::Error),
}

/// Serves `request`, from the disk cache under `cache_dir` when it's there.
///
/// Otherwise it comes from the source `api` (see the module docs), and is
/// cached.
///
/// # Errors
///
/// * [`VideoArtworkError::InvalidSize`] if a side is 0 or over [`MAX_DIMENSION`]
/// * [`VideoArtworkError::VideoApi`] if the source can't say what artwork the item has
/// * [`VideoArtworkError::NotFound`] if the item has no artwork, or doesn't exist
/// * [`VideoArtworkError::Missing`] if the source says none of its images exists
/// * [`VideoArtworkError::Fetch`] if every image the source offers fails to
///   load or isn't an image
/// * [`VideoArtworkError::NoImageResizeFeaturesEnabled`] if the server can't resize images
/// * [`VideoArtworkError::IO`] if the disk cache can't be read or written
pub async fn get_video_artwork(
    api: &dyn VideoApi,
    request: &VideoArtworkRequest,
    cache_dir: &Path,
) -> Result<VideoArtwork, VideoArtworkError> {
    let VideoArtworkRequest {
        kind,
        id,
        source,
        width,
        height,
    } = request;
    let (width, height) = (*width, *height);
    check_size(width, height)?;

    let base = cache_base(cache_dir, request);
    if let Some(artwork) = read_cached(&base).await? {
        return Ok(artwork);
    }

    let thumbnails = api.artwork(*kind, id).await?;
    if thumbnails.is_empty() {
        return Err(VideoArtworkError::NotFound {
            kind: *kind,
            id: id.clone(),
            api_source: source.clone(),
        });
    }
    load(
        &base,
        &thumbnails,
        width,
        height,
        &format!("{kind} '{id}' from {source}"),
    )
    .await
}

/// Serves the avatar of the account `api` (the source `source`) is signed in
/// as, covering `width` x `height`, from the disk cache under `cache_dir`
/// when it's there, otherwise fetched, resized, and cached.
///
/// The avatar's cache is keyed by its URLs, so another account's (or a new
/// photo) is never served from an old one.
///
/// # Errors
///
/// * [`VideoArtworkError::InvalidSize`] if a side is 0 or over [`MAX_DIMENSION`]
/// * [`VideoArtworkError::VideoApi`] if the source can't say what the avatar is
/// * [`VideoArtworkError::NoAccountArtwork`] if it isn't signed in, or knows no avatar
/// * [`VideoArtworkError::Missing`] if the source says none of its images exists
/// * [`VideoArtworkError::Fetch`] if every image fails to load or isn't an image
/// * [`VideoArtworkError::NoImageResizeFeaturesEnabled`] if the server can't resize images
/// * [`VideoArtworkError::IO`] if the disk cache can't be read or written
pub async fn get_account_artwork(
    api: &dyn VideoApi,
    source: &ApiSource,
    width: u32,
    height: u32,
    cache_dir: &Path,
) -> Result<VideoArtwork, VideoArtworkError> {
    check_size(width, height)?;
    let thumbnails = api.account_artwork().await?;
    if thumbnails.is_empty() {
        return Err(VideoArtworkError::NoAccountArtwork {
            api_source: source.clone(),
        });
    }
    let urls = thumbnails
        .iter()
        .map(|thumbnail| thumbnail.url.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let base = cache_dir
        .join("covers")
        .join(file_name_safe(source.as_ref()))
        .join("account")
        .join(format!("{:016x}_{width}x{height}", fnv1a(urls.as_bytes())));
    if let Some(artwork) = read_cached(&base).await? {
        return Ok(artwork);
    }
    load(
        &base,
        &thumbnails,
        width,
        height,
        &format!("the account of {source}"),
    )
    .await
}

/// Refuses sizes with a side of 0 or over [`MAX_DIMENSION`].
const fn check_size(width: u32, height: u32) -> Result<(), VideoArtworkError> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(VideoArtworkError::InvalidSize { width, height });
    }
    Ok(())
}

/// The 64-bit FNV-1a hash of `bytes`: a stable name for a cache file.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The image cached at `base` (in any encoding), if there is one.
async fn read_cached(base: &Path) -> Result<Option<VideoArtwork>, VideoArtworkError> {
    for encoding in ENCODINGS {
        let path = encoding.path(base);
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                log::trace!("read_cached: {}", path.display());
                return Ok(Some(VideoArtwork {
                    bytes: bytes.into(),
                    content_type: encoding.content_type(),
                    cached: true,
                }));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(None)
}

/// Fetches the first of `thumbnails` (in [`thumbnails_for_size`]'s order)
/// that loads, resizes it to cover `width` x `height`, and caches it at
/// `base`. `what` names the artwork in the log and errors.
async fn load(
    base: &Path,
    thumbnails: &[Thumbnail],
    width: u32,
    height: u32,
    what: &str,
) -> Result<VideoArtwork, VideoArtworkError> {
    let mut errors = vec![];
    // Whether the source said every image it offers doesn't exist
    let mut all_missing = true;
    for thumbnail in thumbnails_for_size(thumbnails, width, height) {
        let resized = match fetch_image(&thumbnail.url).await {
            Ok(bytes) => resize(bytes, width, height).await,
            Err(error) => Err(error),
        };
        match resized {
            Ok((bytes, encoding)) => {
                cache(&encoding.path(base), &bytes).await?;
                return Ok(VideoArtwork {
                    bytes,
                    content_type: encoding.content_type(),
                    cached: false,
                });
            }
            #[cfg(not(any(
                feature = "image",
                all(feature = "libvips", not(target_os = "windows"))
            )))]
            Err(ArtworkImageError::NoImageResizeFeaturesEnabled) => {
                return Err(VideoArtworkError::NoImageResizeFeaturesEnabled);
            }
            Err(error) => {
                log::warn!("{what}: image {} failed: {error}", describe(thumbnail));
                all_missing &= matches!(error, ArtworkImageError::Missing(_));
                errors.push(format!("{}: {error}", thumbnail.url));
            }
        }
    }
    if all_missing {
        return Err(VideoArtworkError::Missing {
            what: what.to_string(),
        });
    }
    Err(VideoArtworkError::Fetch {
        what: what.to_string(),
        errors: errors.join("; "),
    })
}

/// A thumbnail's URL and size, for the log.
fn describe(thumbnail: &Thumbnail) -> String {
    match (thumbnail.width, thumbnail.height) {
        (Some(width), Some(height)) => format!("{} ({width}x{height})", thumbnail.url),
        _ => thumbnail.url.clone(),
    }
}

/// How resized artwork is encoded and cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtworkEncoding {
    Webp,
    Jpeg,
}

/// Every encoding a cached image can have, in the order they are looked for.
const ENCODINGS: [ArtworkEncoding; 2] = [ArtworkEncoding::Webp, ArtworkEncoding::Jpeg];

impl ArtworkEncoding {
    const fn content_type(self) -> &'static str {
        match self {
            Self::Webp => "image/webp",
            Self::Jpeg => "image/jpeg",
        }
    }

    const fn extension(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Jpeg => "jpeg",
        }
    }

    /// The cached image's path: `base` with this encoding's extension.
    fn path(self, base: &Path) -> PathBuf {
        base.with_extension(self.extension())
    }
}

/// Where `request`'s image is cached, without its extension.
///
/// It is `{cache_dir}/covers/{source}/{kind}/{id}_{width}x{height}`.
fn cache_base(cache_dir: &Path, request: &VideoArtworkRequest) -> PathBuf {
    cache_dir
        .join("covers")
        .join(file_name_safe(request.source.as_ref()))
        .join(request.kind.path_segment())
        .join(format!(
            "{}_{}x{}",
            file_name_safe(&request.id.to_string()),
            request.width,
            request.height
        ))
}

/// `value` as part of a file name.
///
/// Letters, digits, `-`, and `_` stay as they are, every other byte becomes
/// `%XX`, so no id reaches outside its directory or takes an extension.
fn file_name_safe(value: &str) -> String {
    use std::fmt::Write as _;

    value
        .bytes()
        .fold(String::with_capacity(value.len()), |mut safe, byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                safe.push(char::from(byte));
            } else {
                let _ = write!(safe, "%{byte:02X}");
            }
            safe
        })
}

/// Writes `bytes` to `path` whole.
///
/// They go to a file beside it first, then renamed into place, so a
/// concurrent request never reads half an image.
async fn cache(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let partial = path.with_extension(format!(
        "{}.{}.partial",
        path.extension()
            .and_then(|x| x.to_str())
            .unwrap_or_default(),
        std::process::id()
    ));
    tokio::fs::write(&partial, bytes).await?;
    if let Err(e) = tokio::fs::rename(&partial, path).await {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(e);
    }
    Ok(())
}

/// Why one source image couldn't become artwork.
#[derive(Debug, Error)]
enum ArtworkImageError {
    /// The source says the image doesn't exist (HTTP 404 or 410)
    #[error("HTTP {0}")]
    Missing(u16),
    #[error("{0}")]
    Fetch(String),
    #[error("not an image: {0}")]
    #[cfg(any(
        feature = "image",
        all(feature = "libvips", not(target_os = "windows"))
    ))]
    Resize(String),
    #[error("No image resize features enabled")]
    #[cfg(not(any(
        feature = "image",
        all(feature = "libvips", not(target_os = "windows"))
    )))]
    NoImageResizeFeaturesEnabled,
}

/// Fetches the image at `url`.
///
/// `url` is an `http`/`https` URL, or one starting with `//`, which is
/// `https`. Up to [`MAX_SOURCE_IMAGE_BYTES`] are fetched, within
/// [`FETCH_TIMEOUT`].
async fn fetch_image(url: &str) -> Result<Bytes, ArtworkImageError> {
    static CLIENT: LazyLock<switchy_http::Client> = LazyLock::new(switchy_http::Client::new);

    let url = if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url.to_string()
    };
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(ArtworkImageError::Fetch("not an http(s) URL".to_string()));
    }

    let fetch = switchy_async::time::timeout(FETCH_TIMEOUT, async {
        let response = CLIENT.get(&url).send().await.map_err(|e| e.to_string())?;
        let status = u16::from(response.status());
        if matches!(status, 404 | 410) {
            return Ok(Err(ArtworkImageError::Missing(status)));
        }
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }
        let mut stream = response.bytes_stream();
        let mut bytes = BytesMut::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            if bytes.len() + chunk.len() > MAX_SOURCE_IMAGE_BYTES {
                return Err(format!("larger than {MAX_SOURCE_IMAGE_BYTES} bytes"));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Ok(bytes.freeze()))
    })
    .await
    .map_err(|_| format!("timed out after {}s", FETCH_TIMEOUT.as_secs()));
    match fetch {
        Ok(Ok(result)) => result,
        Ok(Err(error)) | Err(error) => Err(ArtworkImageError::Fetch(error)),
    }
}

/// Scales `bytes` down to cover `width` x `height` and encodes it.
///
/// It is WebP with the `image` feature (JPEG for an image WebP can't
/// encode), JPEG with only `libvips`.
#[allow(clippy::unused_async)]
async fn resize(
    bytes: Bytes,
    width: u32,
    height: u32,
) -> Result<(Bytes, ArtworkEncoding), ArtworkImageError> {
    #[cfg(feature = "image")]
    {
        use moosicbox_image::{Encoding, image::try_resize_bytes_covering_async};

        let resize = |encoding| {
            try_resize_bytes_covering_async(width, height, bytes.clone(), encoding, QUALITY)
        };
        let webp = resize(Encoding::Webp)
            .await
            .map_err(|e| ArtworkImageError::Resize(e.to_string()))?;
        if let Some(webp) = webp {
            return Ok((webp, ArtworkEncoding::Webp));
        }
        let jpeg = resize(Encoding::Jpeg)
            .await
            .map_err(|e| ArtworkImageError::Resize(e.to_string()))?
            .ok_or_else(|| ArtworkImageError::Resize("JPEG encoding failed".to_string()))?;
        Ok((jpeg, ArtworkEncoding::Jpeg))
    }
    #[cfg(all(
        not(feature = "image"),
        feature = "libvips",
        not(target_os = "windows")
    ))]
    {
        let jpeg = switchy_async::runtime::Handle::current()
            .spawn_blocking_with_name("files: resize video artwork", move || {
                moosicbox_image::libvips::resize_bytes_covering(width, height, &bytes)
            })
            .await
            .map_err(|e| ArtworkImageError::Resize(e.to_string()))?
            .map_err(|e| ArtworkImageError::Resize(e.to_string()))?;
        Ok((jpeg, ArtworkEncoding::Jpeg))
    }
    #[cfg(not(any(
        feature = "image",
        all(feature = "libvips", not(target_os = "windows"))
    )))]
    {
        let _ = (bytes, width, height);
        Err(ArtworkImageError::NoImageResizeFeaturesEnabled)
    }
}

#[cfg(test)]
mod tests;
