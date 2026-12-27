//! Album and artist covers, resized to the size a client asks for and cached.

use std::path::Path;

use actix_web::{
    HttpRequest, HttpResponse, Result,
    error::{ErrorBadRequest, ErrorInternalServerError},
    http::header::{CacheControl, CacheDirective, ETag, EntityTag, IfNoneMatch},
};
use bytes::Bytes;
use moosicbox_music_api::models::ImageCoverSize;
use moosicbox_music_models::{
    ApiSource,
    id::{Id, IdType},
};

use super::{ResizeImageError, parse_size};
use crate::{
    files::{
        image_cache::{self, ImageEncoding, file_name_safe},
        video_artwork::check_size,
    },
    fnv1a,
};

/// How long a client may show a cover before it asks whether it changed: 1 hour.
const COVER_MAX_AGE: u32 = 60 * 60;

/// The size a client asks for a cover in.
#[derive(Debug, Clone, Copy)]
pub(super) struct CoverSize {
    width: u32,
    height: u32,
    /// The size to ask the cover's source for.
    pub(super) source: ImageCoverSize,
}

/// Parses the `{width}x{height}` size of a cover.
///
/// # Errors
///
/// * 400 if it isn't such a size, or a side is 0 or too large
pub(super) fn parse_cover_size(size: &str) -> Result<CoverSize> {
    let (width, height) = parse_size(size)?;
    check_size(width, height)?;
    Ok(CoverSize {
        width,
        height,
        source: u16::try_from(width.max(height))
            .map_err(ErrorBadRequest)?
            .into(),
    })
}

/// Which cover to serve: the image file at `path`, which is that of `id` from `source`.
pub(super) struct Cover<'a> {
    pub(super) id: &'a Id,
    pub(super) id_type: IdType,
    pub(super) source: &'a ApiSource,
    pub(super) path: &'a str,
}

/// Answers `req` with `cover`, scaled down to fit `size`.
///
/// # Errors
///
/// * 500 if the cover can't be read or resized
#[allow(clippy::future_not_send)]
pub(super) async fn cover_response(
    req: &HttpRequest,
    cover: Cover<'_>,
    size: CoverSize,
) -> Result<HttpResponse> {
    let cache_dir = moosicbox_config::get_cache_dir_path()
        .ok_or_else(|| ErrorInternalServerError("No cache directory"))?;
    respond(req, &cache_dir, cover, size)
        .await
        .map_err(|e| ErrorInternalServerError(format!("Failed to resize image: {e:?}")))
}

#[allow(clippy::future_not_send)]
async fn respond(
    req: &HttpRequest,
    cache_dir: &Path,
    cover: Cover<'_>,
    CoverSize { width, height, .. }: CoverSize,
) -> Result<HttpResponse, ResizeImageError> {
    let version = version(cover.path).await?;
    let etag = EntityTag::new_strong(format!("{version:016x}-{width}x{height}"));
    let cache_control = CacheControl(vec![CacheDirective::MaxAge(COVER_MAX_AGE)]);

    if is_known(req, &etag) {
        return Ok(HttpResponse::NotModified()
            .insert_header(cache_control)
            .insert_header(ETag(etag))
            .finish());
    }

    let base = cache_dir
        .join("covers")
        .join(file_name_safe(cover.source.as_ref()))
        .join(cover.id_type.to_string())
        .join(format!(
            "{}_{width}x{height}_{version:016x}",
            file_name_safe(&cover.id.to_string())
        ));
    let (bytes, encoding) = if let Some(cached) = image_cache::read(&base).await {
        cached
    } else {
        let (bytes, encoding) = resize(cover.path, width, height).await?;
        // The cover can be shown all the same
        if let Err(e) = image_cache::write(&base, &bytes, encoding).await {
            log::warn!("Failed to cache cover {}: {e}", base.display());
        }
        (bytes, encoding)
    };

    Ok(HttpResponse::Ok()
        .insert_header(cache_control)
        .insert_header(ETag(etag))
        .content_type(encoding.content_type())
        .body(bytes))
}

/// Whether the client that sent `req` has the image `etag` already.
fn is_known(req: &HttpRequest, etag: &EntityTag) -> bool {
    use actix_web::http::header::Header as _;

    match IfNoneMatch::parse(req) {
        Ok(IfNoneMatch::Any) => true,
        Ok(IfNoneMatch::Items(known)) => known.iter().any(|x| x.weak_eq(etag)),
        Err(_) => false,
    }
}

/// A number that changes when the image file at `path` does, or when it's another file.
async fn version(path: &str) -> Result<u64, ResizeImageError> {
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|e| ResizeImageError::File(path.to_string(), e.to_string()))?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|x| x.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |x| x.as_nanos());
    Ok(fnv1a(
        format!("{modified} {} {path}", metadata.len()).as_bytes(),
    ))
}

/// Scales the image file at `path` down to fit `width` x `height`, and encodes it.
#[cfg(all(feature = "libvips", not(target_os = "windows")))]
async fn resize(
    path: &str,
    width: u32,
    height: u32,
) -> Result<(Bytes, ImageEncoding), ResizeImageError> {
    use moosicbox_image::libvips::{get_error, resize_local_file};

    let path = path.to_owned();
    let resized = switchy_async::runtime::Handle::current()
        .spawn_blocking_with_name("files: resize cover", move || {
            resize_local_file(width, height, &path).map_err(|e| {
                log::error!("{}", get_error());
                ResizeImageError::File(path, e.to_string())
            })
        })
        .await??;
    Ok((resized, ImageEncoding::Jpeg))
}

/// Scales the image file at `path` down to fit `width` x `height`, and encodes it.
#[cfg(all(
    feature = "image",
    not(all(feature = "libvips", not(target_os = "windows")))
))]
async fn resize(
    path: &str,
    width: u32,
    height: u32,
) -> Result<(Bytes, ImageEncoding), ResizeImageError> {
    use moosicbox_image::{Encoding, image::try_resize_local_file_async};

    let failed = |e: String| ResizeImageError::File(path.to_string(), e);
    let resize = |encoding| try_resize_local_file_async(width, height, path, encoding, 80);

    if let Ok(Some(webp)) = resize(Encoding::Webp).await {
        return Ok((webp, ImageEncoding::Webp));
    }
    let jpeg = resize(Encoding::Jpeg)
        .await
        .map_err(|e| failed(e.to_string()))?
        .ok_or_else(|| failed("JPEG encoding failed".to_string()))?;
    Ok((jpeg, ImageEncoding::Jpeg))
}

#[cfg(not(any(
    feature = "image",
    all(feature = "libvips", not(target_os = "windows"))
)))]
#[allow(clippy::unused_async)]
async fn resize(
    _path: &str,
    _width: u32,
    _height: u32,
) -> Result<(Bytes, ImageEncoding), ResizeImageError> {
    Err(ResizeImageError::NoImageResizeFeaturesEnabled)
}

#[cfg(test)]
// The futures of requests and responses stay on their thread
#[allow(clippy::future_not_send)]
mod tests {
    use actix_web::http::StatusCode;
    use pretty_assertions::assert_eq;

    use super::*;

    #[test_log::test]
    fn sizes_are_checked_and_limited() {
        for size in ["", "100", "x", "100x", "x100", "-1x5", "10x10x10", "axb"] {
            assert!(parse_cover_size(size).is_err(), "{size}");
        }
        for size in ["0x10", "10x0", "4097x1", "1x65536", "4294967295x1"] {
            let error = parse_cover_size(size).unwrap_err();
            assert_eq!(
                error.as_response_error().status_code(),
                StatusCode::BAD_REQUEST,
                "{size}"
            );
        }
        let size = parse_cover_size("4096x300").unwrap();
        assert_eq!((size.width, size.height), (4096, 300));
    }

    #[cfg(any(
        feature = "image",
        all(feature = "libvips", not(target_os = "windows"))
    ))]
    mod served {
        use std::{
            path::PathBuf,
            time::{Duration, SystemTime},
        };

        use actix_web::{body::to_bytes, http::header, test::TestRequest};
        use pretty_assertions::assert_eq;

        use super::*;

        struct Fixture {
            dir: tempfile::TempDir,
            source: PathBuf,
        }

        impl Fixture {
            fn new() -> Self {
                let dir = tempfile::tempdir().unwrap();
                Self {
                    source: dir.path().join("cover.png"),
                    dir,
                }
            }

            /// Writes the source `width` x `height`, changed `age` seconds ago.
            fn paint(&self, width: u32, height: u32, age: u64) {
                image::RgbImage::from_pixel(width, height, image::Rgb([10, 200, 90]))
                    .save(&self.source)
                    .unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(&self.source)
                    .unwrap()
                    .set_modified(SystemTime::now() - Duration::from_secs(age))
                    .unwrap();
            }

            async fn get(&self, size: &str, etag: Option<&str>) -> HttpResponse {
                let mut req = TestRequest::get();
                if let Some(etag) = etag {
                    req = req.insert_header((header::IF_NONE_MATCH, etag));
                }
                respond(
                    &req.to_http_request(),
                    &self.dir.path().join("cache"),
                    Cover {
                        id: &Id::Number(7),
                        id_type: IdType::Album,
                        source: &ApiSource::library(),
                        path: self.source.to_str().unwrap(),
                    },
                    parse_cover_size(size).unwrap(),
                )
                .await
                .unwrap()
            }

            async fn size(&self, size: &str) -> (u32, u32) {
                let image = image::load_from_memory(&body(self.get(size, None).await).await);
                let image = image.unwrap();
                (image.width(), image.height())
            }

            fn cached(&self) -> Vec<PathBuf> {
                let folder = self.dir.path().join("cache/covers/Library/album");
                std::fs::read_dir(folder)
                    .unwrap()
                    .map(|x| x.unwrap().path())
                    .collect()
            }
        }

        async fn body(response: HttpResponse) -> Bytes {
            to_bytes(response.into_body()).await.unwrap()
        }

        fn etag(response: &HttpResponse) -> String {
            let etag = response.headers().get(header::ETAG).unwrap();
            etag.to_str().unwrap().to_string()
        }

        #[test_log::test(switchy_async::test(real_time))]
        async fn covers_fit_the_size_and_are_never_enlarged() {
            let fixture = Fixture::new();
            fixture.paint(400, 200, 10);
            assert_eq!(fixture.size("100x100").await, (100, 50));
            assert_eq!(fixture.size("4096x4096").await, (400, 200));
            assert_eq!(fixture.size("4096x50").await, (100, 50));
        }

        #[test_log::test(switchy_async::test(real_time))]
        async fn a_changed_cover_is_served() {
            let fixture = Fixture::new();
            fixture.paint(400, 200, 20);
            let old = etag(&fixture.get("100x100", None).await);

            // Nothing is sent again to a client that has it
            let same = fixture.get("100x100", Some(&old)).await;
            assert_eq!(same.status(), StatusCode::NOT_MODIFIED);
            assert_eq!(etag(&same), old);

            fixture.paint(200, 400, 10);
            let changed = fixture.get("100x100", Some(&old)).await;
            assert_eq!(changed.status(), StatusCode::OK);
            assert_ne!(etag(&changed), old);
            assert_eq!(fixture.size("100x100").await, (50, 100));
        }

        #[test_log::test(switchy_async::test(real_time))]
        async fn a_broken_cached_cover_is_made_again() {
            let fixture = Fixture::new();
            fixture.paint(400, 200, 10);
            let whole = body(fixture.get("100x100", None).await).await;

            let cached = fixture.cached();
            assert_eq!(cached.len(), 1);
            assert_eq!(std::fs::read(&cached[0]).unwrap(), whole);

            // Served from the cache as long as it's whole
            let mut marked = whole.to_vec();
            let middle = marked.len() / 2;
            marked[middle] ^= 1;
            std::fs::write(&cached[0], &marked).unwrap();
            assert_eq!(body(fixture.get("100x100", None).await).await, marked);

            std::fs::write(&cached[0], &whole[..whole.len() / 2]).unwrap();
            assert_eq!(body(fixture.get("100x100", None).await).await, whole);
            assert_eq!(std::fs::read(&cached[0]).unwrap(), whole);
            assert_eq!(fixture.cached().len(), 1);
        }
    }
}
