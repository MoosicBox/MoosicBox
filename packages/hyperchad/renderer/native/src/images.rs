//! Images an app ships itself (`/public/img/play.svg`), for its toolkit.
//!
//! The toolkit loads web images itself; for any other source it asks the
//! session, which reads the app's asset (see [`AppImages::set_source`]) and
//! hands back encoded image bytes. SVGs are rasterized to PNG here, at the size
//! the toolkit draws them, so every toolkit shows them the same way without an
//! SVG renderer of its own.

use std::sync::{Arc, RwLock};

use resvg::{tiny_skia, usvg};

/// The bytes of the app's asset at a path (`/public/img/play.svg`), if it has one.
pub type AssetSource = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// The largest side, in pixels, an SVG is rasterized at.
const MAX_SIDE: u32 = 2048;

/// The app's own images, shared between the session and the toolkit's image
/// loading (which doesn't wait for frames).
#[derive(Clone, Default)]
pub struct AppImages {
    source: Arc<RwLock<Option<AssetSource>>>,
}

impl std::fmt::Debug for AppImages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppImages").finish_non_exhaustive()
    }
}

impl AppImages {
    /// Reads the app's images from `source`.
    pub fn set_source(&self, source: AssetSource) {
        *self
            .source
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(source);
    }

    /// The encoded image (PNG, JPEG, ...) at `source`, an SVG rasterized to PNG
    /// to fit `width` by `height` pixels (its own size when either is 0).
    #[must_use]
    pub fn load(&self, source: &str, width: u32, height: u32) -> Option<Vec<u8>> {
        let path = source.split(['?', '#']).next().unwrap_or(source);
        let read = self
            .source
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        let bytes = read(path)?;
        if is_svg(path, &bytes) {
            match rasterize(&bytes, width, height) {
                Ok(png) => Some(png),
                Err(error) => {
                    log::warn!("hyperchad: {path}: {error}");
                    None
                }
            }
        } else {
            Some(bytes)
        }
    }
}

fn is_svg(path: &str, bytes: &[u8]) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"))
        || bytes.trim_ascii_start().starts_with(b"<svg")
}

/// `svg` as a PNG that fits `width` by `height` pixels.
fn rasterize(svg: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).map_err(|e| e.to_string())?;
    let intrinsic = tree.size();
    #[allow(clippy::cast_precision_loss)]
    let scale = if width == 0 || height == 0 {
        1.0
    } else {
        (width as f32 / intrinsic.width()).min(height as f32 / intrinsic.height())
    };
    #[allow(clippy::cast_precision_loss)]
    let scale = scale.min(MAX_SIDE as f32 / intrinsic.width().max(intrinsic.height()));
    let size = usvg::Size::from_wh(
        (intrinsic.width() * scale).max(1.0),
        (intrinsic.height() * scale).max(1.0),
    )
    .ok_or("empty SVG")?
    .to_int_size();
    let mut pixmap = tiny_skia::Pixmap::new(size.width(), size.height()).ok_or("empty SVG")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect width="24" height="24" fill="red"/></svg>"#;

    fn images() -> AppImages {
        let images = AppImages::default();
        images.set_source(Arc::new(|path| {
            (path == "/public/img/icon.svg").then(|| ICON.as_bytes().to_vec())
        }));
        images
    }

    #[test]
    fn svgs_are_rasterized_to_the_size_they_are_drawn_at() {
        let png = images().load("/public/img/icon.svg?v=1", 48, 48).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        let decoded = tiny_skia::Pixmap::decode_png(&png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (48, 48));
    }

    #[test]
    fn missing_assets_load_nothing() {
        assert!(images().load("/public/img/missing.svg", 48, 48).is_none());
        assert!(
            AppImages::default()
                .load("/public/img/icon.svg", 48, 48)
                .is_none()
        );
    }
}
