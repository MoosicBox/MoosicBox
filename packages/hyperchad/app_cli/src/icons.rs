//! App icons, drawn from one SVG or PNG at every size the platforms ask for.

use std::path::Path;

use anyhow::{Context as _, Result, anyhow};
use resvg::{tiny_skia, usvg};

/// An icon source, drawn on demand at any size.
pub enum Icon {
    Svg(Box<usvg::Tree>),
    Png(tiny_skia::Pixmap),
}

impl Icon {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        if path.extension().is_some_and(|extension| extension == "svg") {
            let tree = usvg::Tree::from_data(&bytes, &usvg::Options::default())
                .with_context(|| format!("parsing {}", path.display()))?;
            Ok(Self::Svg(Box::new(tree)))
        } else {
            let pixmap = tiny_skia::Pixmap::decode_png(&bytes)
                .with_context(|| format!("decoding {}", path.display()))?;
            Ok(Self::Png(pixmap))
        }
    }

    /// The icon as a `size`-pixel square PNG.
    pub fn png(&self, size: u32) -> Result<Vec<u8>> {
        let mut pixmap =
            tiny_skia::Pixmap::new(size, size).ok_or_else(|| anyhow!("icon size 0"))?;
        #[allow(clippy::cast_precision_loss)]
        let target = size as f32;
        match self {
            Self::Svg(tree) => {
                let source = tree.size();
                let scale = (target / source.width()).min(target / source.height());
                resvg::render(
                    tree,
                    tiny_skia::Transform::from_scale(scale, scale),
                    &mut pixmap.as_mut(),
                );
            }
            Self::Png(source) => {
                #[allow(clippy::cast_precision_loss)]
                let scale = (target / source.width() as f32).min(target / source.height() as f32);
                pixmap.draw_pixmap(
                    0,
                    0,
                    source.as_ref(),
                    &tiny_skia::PixmapPaint {
                        quality: tiny_skia::FilterQuality::Bicubic,
                        ..tiny_skia::PixmapPaint::default()
                    },
                    tiny_skia::Transform::from_scale(scale, scale),
                    None,
                );
            }
        }
        pixmap.encode_png().context("encoding the icon")
    }
}
