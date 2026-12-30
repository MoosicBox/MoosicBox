//! The shape of decoded frames: pixel format, size, aspect, colour, and fields (V3).

use core::num::NonZeroU32;

use crate::time::Rational;

/// How a frame's samples are laid out in memory.
///
/// Every format is YUV: discs carry nothing else, and every encoder takes YUV. Planar formats
/// hold Y, U and V in three planes; semi-planar ones (`Nv12`, `P010`) hold Y and one plane of
/// interleaved U/V pairs, the form hardware encoders prefer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum PixelFormat {
    /// 8-bit 4:2:0, three planes (DVD, Blu-ray, and most delivery codecs).
    Yuv420p,
    /// 8-bit 4:2:2, three planes.
    Yuv422p,
    /// 8-bit 4:4:4, three planes.
    Yuv444p,
    /// 8-bit 4:2:0, Y plane then interleaved U/V.
    Nv12,
    /// 10-bit 4:2:0 in 16-bit little-endian samples, three planes.
    Yuv420p10,
    /// 10-bit 4:2:2 in 16-bit little-endian samples, three planes.
    Yuv422p10,
    /// 10-bit 4:4:4 in 16-bit little-endian samples, three planes.
    Yuv444p10,
    /// 10-bit 4:2:0, Y then interleaved U/V, each sample in the high bits of 16.
    P010,
}

impl PixelFormat {
    /// Every format, in declaration order.
    pub const ALL: [Self; 8] = [
        Self::Yuv420p,
        Self::Yuv422p,
        Self::Yuv444p,
        Self::Nv12,
        Self::Yuv420p10,
        Self::Yuv422p10,
        Self::Yuv444p10,
        Self::P010,
    ];

    /// Bits of each sample's value.
    #[must_use]
    pub const fn bit_depth(self) -> u8 {
        match self {
            Self::Yuv420p | Self::Yuv422p | Self::Yuv444p | Self::Nv12 => 8,
            Self::Yuv420p10 | Self::Yuv422p10 | Self::Yuv444p10 | Self::P010 => 10,
        }
    }

    /// Bytes each sample takes in memory.
    #[must_use]
    pub const fn bytes_per_sample(self) -> u8 {
        if self.bit_depth() > 8 { 2 } else { 1 }
    }

    /// The chroma subsampling as `log2` of the horizontal and vertical factors: `(1, 1)` for
    /// 4:2:0, `(1, 0)` for 4:2:2, `(0, 0)` for 4:4:4.
    #[must_use]
    pub const fn chroma_shift(self) -> (u8, u8) {
        match self {
            Self::Yuv420p | Self::Nv12 | Self::Yuv420p10 | Self::P010 => (1, 1),
            Self::Yuv422p | Self::Yuv422p10 => (1, 0),
            Self::Yuv444p | Self::Yuv444p10 => (0, 0),
        }
    }

    /// Whether chroma is one plane of interleaved U/V pairs.
    #[must_use]
    pub const fn is_semi_planar(self) -> bool {
        matches!(self, Self::Nv12 | Self::P010)
    }

    /// How many planes a frame has.
    #[must_use]
    pub const fn plane_count(self) -> usize {
        if self.is_semi_planar() { 2 } else { 3 }
    }

    /// The planar format with the same samples (`Nv12` → `Yuv420p`, `P010` → `Yuv420p10`).
    #[must_use]
    pub const fn planar(self) -> Self {
        match self {
            Self::Nv12 => Self::Yuv420p,
            Self::P010 => Self::Yuv420p10,
            other => other,
        }
    }

    /// The unpadded size of plane `plane` of a `width`×`height` frame, as `(bytes per row,
    /// rows)`, or `None` when the format has no such plane. Chroma sizes round up, so odd
    /// dimensions keep their last column and row.
    #[must_use]
    pub const fn plane_size(self, plane: usize, width: u32, height: u32) -> Option<(u32, u32)> {
        if plane >= self.plane_count() {
            return None;
        }
        let bytes = self.bytes_per_sample() as u32;
        if plane == 0 {
            return Some((width * bytes, height));
        }
        let (shift_x, shift_y) = self.chroma_shift();
        let chroma_width = width.div_ceil(1 << shift_x);
        let chroma_height = height.div_ceil(1 << shift_y);
        let samples_per_row = if self.is_semi_planar() {
            chroma_width * 2
        } else {
            chroma_width
        };
        Some((samples_per_row * bytes, chroma_height))
    }
}

/// The YUV↔RGB matrix (ITU-T H.273 `MatrixCoefficients`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum MatrixCoefficients {
    /// Identity (RGB stored as GBR), code 0.
    Rgb,
    /// BT.709, code 1 (HD).
    Bt709,
    /// Not signalled, code 2.
    #[default]
    Unspecified,
    /// US FCC 73.682, code 4.
    Fcc,
    /// BT.470 System B/G (same as BT.601 625-line), code 5.
    Bt470Bg,
    /// SMPTE 170M (same as BT.601 525-line), code 6.
    Smpte170m,
    /// SMPTE 240M, code 7.
    Smpte240m,
    /// BT.2020 non-constant luminance, code 9.
    Bt2020Ncl,
    /// BT.2020 constant luminance, code 10.
    Bt2020Cl,
}

impl MatrixCoefficients {
    /// The value for H.273 code `code`; reserved and unknown codes are `Unspecified`.
    #[must_use]
    pub const fn from_h273(code: u8) -> Self {
        match code {
            0 => Self::Rgb,
            1 => Self::Bt709,
            4 => Self::Fcc,
            5 => Self::Bt470Bg,
            6 => Self::Smpte170m,
            7 => Self::Smpte240m,
            9 => Self::Bt2020Ncl,
            10 => Self::Bt2020Cl,
            _ => Self::Unspecified,
        }
    }

    /// The H.273 code.
    #[must_use]
    pub const fn h273(self) -> u8 {
        match self {
            Self::Rgb => 0,
            Self::Bt709 => 1,
            Self::Unspecified => 2,
            Self::Fcc => 4,
            Self::Bt470Bg => 5,
            Self::Smpte170m => 6,
            Self::Smpte240m => 7,
            Self::Bt2020Ncl => 9,
            Self::Bt2020Cl => 10,
        }
    }
}

/// The colour primaries (ITU-T H.273 `ColourPrimaries`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum ColorPrimaries {
    /// BT.709, code 1.
    Bt709,
    /// Not signalled, code 2.
    #[default]
    Unspecified,
    /// BT.470 System M, code 4.
    Bt470M,
    /// BT.470 System B/G (PAL), code 5.
    Bt470Bg,
    /// SMPTE 170M (NTSC), code 6.
    Smpte170m,
    /// SMPTE 240M, code 7.
    Smpte240m,
    /// Generic film, code 8.
    Film,
    /// BT.2020, code 9.
    Bt2020,
}

impl ColorPrimaries {
    /// The value for H.273 code `code`; reserved and unknown codes are `Unspecified`.
    #[must_use]
    pub const fn from_h273(code: u8) -> Self {
        match code {
            1 => Self::Bt709,
            4 => Self::Bt470M,
            5 => Self::Bt470Bg,
            6 => Self::Smpte170m,
            7 => Self::Smpte240m,
            8 => Self::Film,
            9 => Self::Bt2020,
            _ => Self::Unspecified,
        }
    }

    /// The H.273 code.
    #[must_use]
    pub const fn h273(self) -> u8 {
        match self {
            Self::Bt709 => 1,
            Self::Unspecified => 2,
            Self::Bt470M => 4,
            Self::Bt470Bg => 5,
            Self::Smpte170m => 6,
            Self::Smpte240m => 7,
            Self::Film => 8,
            Self::Bt2020 => 9,
        }
    }
}

/// The transfer characteristics (ITU-T H.273 `TransferCharacteristics`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum TransferCharacteristics {
    /// BT.709, code 1.
    Bt709,
    /// Not signalled, code 2.
    #[default]
    Unspecified,
    /// Gamma 2.2 (BT.470 System M), code 4.
    Gamma22,
    /// Gamma 2.8 (BT.470 System B/G), code 5.
    Gamma28,
    /// SMPTE 170M (the BT.709 curve), code 6.
    Smpte170m,
    /// SMPTE 240M, code 7.
    Smpte240m,
    /// Linear, code 8.
    Linear,
    /// BT.2020 10-bit, code 14.
    Bt2020Ten,
    /// BT.2020 12-bit, code 15.
    Bt2020Twelve,
    /// SMPTE ST 2084 (PQ, HDR10), code 16.
    Smpte2084,
    /// ARIB STD-B67 (HLG), code 18.
    AribStdB67,
}

impl TransferCharacteristics {
    /// The value for H.273 code `code`; reserved and unknown codes are `Unspecified`.
    #[must_use]
    pub const fn from_h273(code: u8) -> Self {
        match code {
            1 => Self::Bt709,
            4 => Self::Gamma22,
            5 => Self::Gamma28,
            6 => Self::Smpte170m,
            7 => Self::Smpte240m,
            8 => Self::Linear,
            14 => Self::Bt2020Ten,
            15 => Self::Bt2020Twelve,
            16 => Self::Smpte2084,
            18 => Self::AribStdB67,
            _ => Self::Unspecified,
        }
    }

    /// The H.273 code.
    #[must_use]
    pub const fn h273(self) -> u8 {
        match self {
            Self::Bt709 => 1,
            Self::Unspecified => 2,
            Self::Gamma22 => 4,
            Self::Gamma28 => 5,
            Self::Smpte170m => 6,
            Self::Smpte240m => 7,
            Self::Linear => 8,
            Self::Bt2020Ten => 14,
            Self::Bt2020Twelve => 15,
            Self::Smpte2084 => 16,
            Self::AribStdB67 => 18,
        }
    }
}

/// Which code values are black and white.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum ColorRange {
    /// Studio swing (16-235 luma at 8 bits), what discs and broadcast use.
    #[default]
    Limited,
    /// Full swing (0-255 at 8 bits).
    Full,
}

/// How a frame's code values map to colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct ColorInfo {
    /// The YUV↔RGB matrix.
    pub matrix: MatrixCoefficients,
    /// The primaries.
    pub primaries: ColorPrimaries,
    /// The transfer curve.
    pub transfer: TransferCharacteristics,
    /// The range of code values.
    pub range: ColorRange,
}

impl ColorInfo {
    /// BT.709 limited range, the HD standard.
    pub const BT709: Self = Self {
        matrix: MatrixCoefficients::Bt709,
        primaries: ColorPrimaries::Bt709,
        transfer: TransferCharacteristics::Bt709,
        range: ColorRange::Limited,
    };

    /// SMPTE 170M limited range, NTSC DVDs.
    pub const NTSC: Self = Self {
        matrix: MatrixCoefficients::Smpte170m,
        primaries: ColorPrimaries::Smpte170m,
        transfer: TransferCharacteristics::Smpte170m,
        range: ColorRange::Limited,
    };

    /// BT.470 System B/G limited range, PAL DVDs.
    pub const PAL: Self = Self {
        matrix: MatrixCoefficients::Bt470Bg,
        primaries: ColorPrimaries::Bt470Bg,
        transfer: TransferCharacteristics::Smpte170m,
        range: ColorRange::Limited,
    };

    /// These values with every unsignalled field taken from the usual standard for a frame
    /// `height` lines tall: NTSC up to 480 lines, PAL up to 576, BT.709 above. This is what
    /// players assume, so an encoder writing the result keeps colours where they were.
    #[must_use]
    pub const fn resolved_for_height(self, height: u32) -> Self {
        let assumed = if height <= 480 {
            Self::NTSC
        } else if height <= 576 {
            Self::PAL
        } else {
            Self::BT709
        };
        Self {
            matrix: if matches!(self.matrix, MatrixCoefficients::Unspecified) {
                assumed.matrix
            } else {
                self.matrix
            },
            primaries: if matches!(self.primaries, ColorPrimaries::Unspecified) {
                assumed.primaries
            } else {
                self.primaries
            },
            transfer: if matches!(self.transfer, TransferCharacteristics::Unspecified) {
                assumed.transfer
            } else {
                self.transfer
            },
            range: self.range,
        }
    }
}

/// The order a frame's fields are captured and shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum FieldOrder {
    /// One instant; the frame is not interlaced.
    #[default]
    Progressive,
    /// Two fields, the top (even lines) first.
    TopFirst,
    /// Two fields, the bottom (odd lines) first.
    BottomFirst,
}

/// A frame's field structure, as the decoder found it (MPEG-2 `progressive_frame`,
/// `top_field_first`, `repeat_first_field`). Inverse telecine and deinterlacing read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct FieldInfo {
    /// The field order.
    pub order: FieldOrder,
    /// Whether the first field is shown again after the second (3:2 pulldown), making the
    /// frame last three field periods instead of two.
    pub repeat_first_field: bool,
}

impl FieldInfo {
    /// A progressive frame shown once.
    pub const PROGRESSIVE: Self = Self {
        order: FieldOrder::Progressive,
        repeat_first_field: false,
    };

    /// Whether the frame holds two fields from different instants.
    #[must_use]
    pub const fn is_interlaced(self) -> bool {
        !matches!(self.order, FieldOrder::Progressive)
    }

    /// How many field periods the frame is shown for: 3 with a repeated field, else 2.
    #[must_use]
    pub const fn field_periods(self) -> u8 {
        if self.repeat_first_field { 3 } else { 2 }
    }
}

/// The shape of a decoded frame: format, coded size, sample aspect ratio, and colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct FrameSpec {
    /// The pixel format.
    pub format: PixelFormat,
    /// Width in pixels.
    pub width: NonZeroU32,
    /// Height in pixels.
    pub height: NonZeroU32,
    /// The shape of one pixel, width over height (`10/11` for 4:3 NTSC DVDs, `1/1` square).
    pub sample_aspect: Rational,
    /// How code values map to colours.
    pub color: ColorInfo,
}

impl FrameSpec {
    /// A `width`×`height` frame of `format` with square pixels and unsignalled colour, or
    /// `None` when either dimension is zero.
    #[must_use]
    pub const fn new(format: PixelFormat, width: u32, height: u32) -> Option<Self> {
        match (NonZeroU32::new(width), NonZeroU32::new(height)) {
            (Some(width), Some(height)) => Some(Self {
                format,
                width,
                height,
                sample_aspect: Rational::ONE,
                color: ColorInfo {
                    matrix: MatrixCoefficients::Unspecified,
                    primaries: ColorPrimaries::Unspecified,
                    transfer: TransferCharacteristics::Unspecified,
                    range: ColorRange::Limited,
                },
            }),
            _ => None,
        }
    }

    /// The same frame with sample aspect ratio `sample_aspect`.
    #[must_use]
    pub const fn with_sample_aspect(mut self, sample_aspect: Rational) -> Self {
        self.sample_aspect = sample_aspect;
        self
    }

    /// The same frame with colour `color`.
    #[must_use]
    pub const fn with_color(mut self, color: ColorInfo) -> Self {
        self.color = color;
        self
    }

    /// The same size and aspect in another pixel format.
    #[must_use]
    pub const fn with_format(mut self, format: PixelFormat) -> Self {
        self.format = format;
        self
    }

    /// The displayed shape, width over height in lowest terms, or `None` when the terms
    /// exceed `u32`.
    #[must_use]
    pub fn display_aspect(&self) -> Option<Rational> {
        Rational::new(self.width.get(), self.height.get())?.checked_mul(self.sample_aspect)
    }

    /// The width that shows this frame with square pixels at its own height, rounded to the
    /// nearest even number (encoders want even sizes for 4:2:0). A 720×480 frame with
    /// sample aspect 32/27 (16:9 NTSC) is 854 pixels wide.
    #[must_use]
    pub fn square_pixel_width(&self) -> u32 {
        let width = u64::from(self.width.get()) * u64::from(self.sample_aspect.num());
        let den = u64::from(self.sample_aspect.den());
        // Round to the nearest multiple of 2: (width / den) / 2, rounded, times 2.
        let pairs = (width + den) / (2 * den);
        u32::try_from(pairs * 2).unwrap_or(u32::MAX).max(2)
    }

    /// The unpadded size of plane `plane` as `(bytes per row, rows)`; see
    /// [`PixelFormat::plane_size`].
    #[must_use]
    pub const fn plane_size(&self, plane: usize) -> Option<(u32, u32)> {
        self.format
            .plane_size(plane, self.width.get(), self.height.get())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn plane_sizes_follow_subsampling_and_depth() {
        assert_eq!(
            PixelFormat::Yuv420p.plane_size(0, 720, 480),
            Some((720, 480))
        );
        assert_eq!(
            PixelFormat::Yuv420p.plane_size(1, 720, 480),
            Some((360, 240))
        );
        assert_eq!(PixelFormat::Yuv420p.plane_size(3, 720, 480), None);
        assert_eq!(PixelFormat::Nv12.plane_size(1, 720, 480), Some((720, 240)));
        assert_eq!(PixelFormat::Nv12.plane_size(2, 720, 480), None);
        assert_eq!(
            PixelFormat::P010.plane_size(1, 1920, 1080),
            Some((3840, 540))
        );
        assert_eq!(PixelFormat::Yuv422p10.plane_size(2, 4, 4), Some((4, 4)));
        assert_eq!(PixelFormat::Yuv444p.plane_size(1, 3, 3), Some((3, 3)));
        // Odd sizes keep their last chroma column and row.
        assert_eq!(PixelFormat::Yuv420p.plane_size(2, 5, 3), Some((3, 2)));
    }

    #[test]
    fn all_lists_each_format_once() {
        assert!(PixelFormat::ALL.is_sorted_by(|a, b| a < b));
        // Fails to compile when a format is added, as a reminder to list it.
        for format in PixelFormat::ALL {
            match format {
                PixelFormat::Yuv420p
                | PixelFormat::Yuv422p
                | PixelFormat::Yuv444p
                | PixelFormat::Nv12
                | PixelFormat::Yuv420p10
                | PixelFormat::Yuv422p10
                | PixelFormat::Yuv444p10
                | PixelFormat::P010 => {}
            }
        }
    }

    #[test]
    fn formats_describe_themselves() {
        assert_eq!(PixelFormat::Nv12.planar(), PixelFormat::Yuv420p);
        assert_eq!(PixelFormat::P010.planar(), PixelFormat::Yuv420p10);
        assert_eq!(PixelFormat::Yuv444p.planar(), PixelFormat::Yuv444p);
        assert_eq!(PixelFormat::Yuv420p10.bit_depth(), 10);
        assert_eq!(PixelFormat::Yuv420p10.bytes_per_sample(), 2);
        assert_eq!(PixelFormat::Yuv422p.chroma_shift(), (1, 0));
        assert_eq!(PixelFormat::P010.plane_count(), 2);
    }

    #[test]
    fn h273_codes_round_trip() {
        for code in 0..=20 {
            let matrix = MatrixCoefficients::from_h273(code);
            if matrix != MatrixCoefficients::Unspecified {
                assert_eq!(matrix.h273(), code);
            }
            let primaries = ColorPrimaries::from_h273(code);
            if primaries != ColorPrimaries::Unspecified {
                assert_eq!(primaries.h273(), code);
            }
            let transfer = TransferCharacteristics::from_h273(code);
            if transfer != TransferCharacteristics::Unspecified {
                assert_eq!(transfer.h273(), code);
            }
        }
        assert_eq!(
            MatrixCoefficients::from_h273(3),
            MatrixCoefficients::Unspecified
        );
        assert_eq!(MatrixCoefficients::Unspecified.h273(), 2);
    }

    #[test]
    fn unsignalled_colour_is_assumed_from_height() {
        let unsignalled = ColorInfo::default();
        assert_eq!(unsignalled.resolved_for_height(480), ColorInfo::NTSC);
        assert_eq!(unsignalled.resolved_for_height(576), ColorInfo::PAL);
        assert_eq!(unsignalled.resolved_for_height(1080), ColorInfo::BT709);
        let signalled = ColorInfo {
            primaries: ColorPrimaries::Bt709,
            range: ColorRange::Full,
            ..ColorInfo::default()
        };
        let resolved = signalled.resolved_for_height(480);
        assert_eq!(resolved.primaries, ColorPrimaries::Bt709);
        assert_eq!(resolved.matrix, MatrixCoefficients::Smpte170m);
        assert_eq!(resolved.range, ColorRange::Full);
    }

    #[test]
    fn fields_describe_pulldown() {
        assert!(!FieldInfo::PROGRESSIVE.is_interlaced());
        assert_eq!(FieldInfo::PROGRESSIVE.field_periods(), 2);
        let pulled = FieldInfo {
            order: FieldOrder::TopFirst,
            repeat_first_field: true,
        };
        assert!(pulled.is_interlaced());
        assert_eq!(pulled.field_periods(), 3);
    }

    #[test]
    fn frame_spec_rejects_empty_frames() {
        assert_eq!(FrameSpec::new(PixelFormat::Yuv420p, 0, 480), None);
        assert_eq!(FrameSpec::new(PixelFormat::Yuv420p, 720, 0), None);
    }

    #[test]
    fn dvd_frames_have_their_display_aspect() {
        let wide = FrameSpec::new(PixelFormat::Yuv420p, 720, 480)
            .unwrap()
            .with_sample_aspect(Rational::new(32, 27).unwrap());
        assert_eq!(wide.display_aspect(), Rational::new(16, 9));
        assert_eq!(wide.square_pixel_width(), 854);
        let standard = wide.with_sample_aspect(Rational::new(8, 9).unwrap());
        assert_eq!(standard.display_aspect(), Rational::new(4, 3));
        assert_eq!(standard.square_pixel_width(), 640);
        let pal = FrameSpec::new(PixelFormat::Yuv420p, 720, 576)
            .unwrap()
            .with_sample_aspect(Rational::new(64, 45).unwrap());
        assert_eq!(pal.square_pixel_width(), 1024);
        assert_eq!(
            pal.with_format(PixelFormat::Nv12).plane_size(1),
            Some((720, 288))
        );
        assert_eq!(pal.with_color(ColorInfo::PAL).color, ColorInfo::PAL);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn frame_spec_serde_round_trips() {
        let spec = FrameSpec::new(PixelFormat::Yuv420p10, 1920, 1080)
            .unwrap()
            .with_color(ColorInfo::BT709);
        let json = serde_json::to_string(&spec).unwrap();
        assert!(json.contains(r#""FORMAT":"YUV420P10""#), "{json}");
        let back: FrameSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(back, spec);
        assert!(serde_json::from_str::<FrameSpec>(&json.replace("1920", "0")).is_err());
    }
}
