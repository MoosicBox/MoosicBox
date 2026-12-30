//! What a disc says once for all its subtitles.

use moosicbox_video_filters::OverlayColor;
use moosicbox_video_pipeline_models::MatrixCoefficients;

/// The screen and the colours of a subtitle track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VobSubConfig {
    /// The width of the video.
    pub width: u32,
    /// The height of the video.
    pub height: u32,
    /// The colours, of which each subpicture uses four. Their opacity is ignored:
    /// subpictures have their own.
    pub palette: [OverlayColor; 16],
}

impl Default for VobSubConfig {
    /// An NTSC screen, and shades from white to black for want of the disc's colours.
    fn default() -> Self {
        let shade = |index: usize| {
            let level = [255, 0, 170, 85][index % 4];
            rgb([level; 3])
        };
        Self {
            width: 720,
            height: 480,
            palette: std::array::from_fn(shade),
        }
    }
}

/// An RGB colour in the matrix of DVD video.
fn rgb(levels: [u8; 3]) -> OverlayColor {
    OverlayColor::from_rgb(levels, u8::MAX, MatrixCoefficients::Smpte170m)
}

impl VobSubConfig {
    /// Reads the `size` and `palette` lines of an `.idx` file or of Matroska's codec private
    /// data. What is missing or unreadable is as in the [default](Self::default).
    #[must_use]
    pub fn from_idx(text: &str) -> Self {
        let mut config = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            match key.trim() {
                "size" => {
                    let size = value
                        .split_once('x')
                        .and_then(|(width, height)| {
                            let side = |text: &str| text.trim().parse::<u16>().ok();
                            side(width).zip(side(height))
                        })
                        .filter(|&(width, height)| width > 0 && height > 0);
                    if let Some((width, height)) = size {
                        (config.width, config.height) = (width.into(), height.into());
                    }
                }
                "palette" => {
                    for (color, text) in config.palette.iter_mut().zip(value.split(',')) {
                        if let Ok(value) = u32::from_str_radix(text.trim(), 16) {
                            let [_, red, green, blue] = value.to_be_bytes();
                            *color = rgb([red, green, blue]);
                        }
                    }
                }
                _ => {}
            }
        }
        config
    }

    /// The configuration of a title on a disc, whose program chain (in the `.IFO` file)
    /// holds the colours as four bytes each: an unused one, Y, Cr and Cb.
    #[must_use]
    pub fn from_program_chain(width: u32, height: u32, palette: &[[u8; 4]; 16]) -> Self {
        Self {
            width,
            height,
            palette: palette.map(|[_, y, v, u]| OverlayColor {
                y,
                u,
                v,
                alpha: u8::MAX,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn size_and_palette_are_read() {
        let config = VobSubConfig::from_idx(
            "# VobSub index file, v7\r\nsize: 720x576\r\npalette: 000000, ffffff, ff0000\r\n\
             langidx: 0\r\n",
        );
        assert_eq!((config.width, config.height), (720, 576));
        let color = |y, u, v| OverlayColor {
            y,
            u,
            v,
            alpha: 255,
        };
        assert_eq!(config.palette[0], color(16, 128, 128));
        assert_eq!(config.palette[1], color(235, 128, 128));
        assert_eq!(config.palette[2], color(81, 90, 240));
        assert_eq!(config.palette[3], VobSubConfig::default().palette[3]);
    }

    #[test]
    fn nonsense_leaves_the_defaults() {
        for text in [
            "",
            "size: 0x480",
            "size: big",
            "palette: x, y",
            "\0\u{fffd}:",
        ] {
            assert_eq!(VobSubConfig::from_idx(text), VobSubConfig::default());
        }
    }

    #[test]
    fn a_disc_has_its_colours_in_yuv() {
        let mut palette = [[0; 4]; 16];
        palette[1] = [0, 81, 240, 90];
        let config = VobSubConfig::from_program_chain(720, 480, &palette);
        let red = VobSubConfig::from_idx("palette: 0, ff0000").palette[1];
        assert_eq!(config.palette[1], red);
    }
}
