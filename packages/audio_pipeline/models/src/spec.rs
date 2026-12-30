//! PCM stream format: sample rate, channel layout, and sample format.

use core::ops::BitOr;

/// A set of speaker positions, one bit each, with the bit numbers of WAVE's
/// `dwChannelMask` (and of `FFmpeg`'s and symphonia's position sets).
///
/// Channels are always stored in ascending bit order, so a mask alone says which speaker
/// each channel of a stream is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ChannelMask(u32);

impl ChannelMask {
    /// Front left.
    pub const FRONT_LEFT: Self = Self(1 << 0);
    /// Front right.
    pub const FRONT_RIGHT: Self = Self(1 << 1);
    /// Front centre.
    pub const FRONT_CENTER: Self = Self(1 << 2);
    /// Low frequency effects.
    pub const LFE: Self = Self(1 << 3);
    /// Back (rear) left.
    pub const BACK_LEFT: Self = Self(1 << 4);
    /// Back (rear) right.
    pub const BACK_RIGHT: Self = Self(1 << 5);
    /// Front left of centre.
    pub const FRONT_LEFT_OF_CENTER: Self = Self(1 << 6);
    /// Front right of centre.
    pub const FRONT_RIGHT_OF_CENTER: Self = Self(1 << 7);
    /// Back (rear) centre.
    pub const BACK_CENTER: Self = Self(1 << 8);
    /// Side left.
    pub const SIDE_LEFT: Self = Self(1 << 9);
    /// Side right.
    pub const SIDE_RIGHT: Self = Self(1 << 10);

    /// Top centre (overhead).
    pub const TOP_CENTER: Self = Self(1 << 11);
    /// Top front left.
    pub const TOP_FRONT_LEFT: Self = Self(1 << 12);
    /// Top front centre.
    pub const TOP_FRONT_CENTER: Self = Self(1 << 13);
    /// Top front right.
    pub const TOP_FRONT_RIGHT: Self = Self(1 << 14);
    /// Top back left.
    pub const TOP_BACK_LEFT: Self = Self(1 << 15);
    /// Top back centre.
    pub const TOP_BACK_CENTER: Self = Self(1 << 16);
    /// Top back right.
    pub const TOP_BACK_RIGHT: Self = Self(1 << 17);

    /// 2/0: FL FR.
    pub const STEREO: Self = Self::FRONT_LEFT.with(Self::FRONT_RIGHT);
    /// 3/0: FL FR FC.
    pub const SURROUND_3_0: Self = Self::STEREO.with(Self::FRONT_CENTER);
    /// 2/1: FL FR BC.
    pub const SURROUND_2_1: Self = Self::STEREO.with(Self::BACK_CENTER);
    /// 3/1: FL FR FC BC.
    pub const SURROUND_4_0: Self = Self::SURROUND_3_0.with(Self::BACK_CENTER);
    /// 2/2: FL FR BL BR.
    pub const QUAD: Self = Self::STEREO.with(Self::BACK_LEFT).with(Self::BACK_RIGHT);
    /// 3/2: FL FR FC BL BR.
    pub const SURROUND_5_0: Self = Self::QUAD.with(Self::FRONT_CENTER);
    /// 3/2 and LFE: FL FR FC LFE BL BR.
    pub const SURROUND_5_1: Self = Self::SURROUND_5_0.with(Self::LFE);
    /// 3/3 and LFE: FL FR FC LFE BC SL SR.
    pub const SURROUND_6_1: Self = Self::SURROUND_4_0
        .with(Self::LFE)
        .with(Self::SIDE_LEFT)
        .with(Self::SIDE_RIGHT);
    /// 3/4: FL FR FC BL BR SL SR.
    pub const SURROUND_7_0: Self = Self::SURROUND_5_0
        .with(Self::SIDE_LEFT)
        .with(Self::SIDE_RIGHT);
    /// 3/4 and LFE: FL FR FC LFE BL BR SL SR.
    pub const SURROUND_7_1: Self = Self::SURROUND_7_0.with(Self::LFE);

    /// The mask with exactly these bits.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// The bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// The positions of both masks.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// The positions of this mask that are not in `other`.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Whether every position of `other` is in this mask.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether the mask holds no position.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The number of positions.
    #[must_use]
    pub const fn count(self) -> u16 {
        #[allow(clippy::cast_possible_truncation)] // at most 32
        let count = self.0.count_ones() as u16;
        count
    }

    /// Every position in channel order, each as a mask of its own.
    pub fn positions(self) -> impl Iterator<Item = Self> {
        (0..u32::BITS)
            .map(|bit| Self(1 << bit))
            .filter(move |position| self.contains(*position))
    }

    /// The mask with a lone pair of side speakers called back speakers: with one pair of
    /// surrounds, "5.1" and "5.1 (side)" are the same layout under two names, with the
    /// same channel order.
    const fn normalized(self) -> Self {
        const SIDES: ChannelMask = ChannelMask::SIDE_LEFT.with(ChannelMask::SIDE_RIGHT);
        const BACKS: ChannelMask = ChannelMask::BACK_LEFT.with(ChannelMask::BACK_RIGHT);
        const ANY_BACK: ChannelMask = BACKS.with(ChannelMask::BACK_CENTER);

        if self.contains(SIDES) && self.0 & ANY_BACK.0 == 0 {
            self.without(SIDES).with(BACKS)
        } else {
            self
        }
    }
}

impl BitOr for ChannelMask {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        self.with(other)
    }
}

/// How samples are laid out across channels.
///
/// [`ChannelLayout::from_count`] and [`ChannelLayout::from_mask`] map the common layouts to
/// their named variants, so a layout built by them is always canonical;
/// [`ChannelLayout::Discrete`] is for counts with no known speaker positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum ChannelLayout {
    /// One channel.
    Mono,
    /// Front left, front right.
    Stereo,
    /// FL, FR, FC, LFE, BL, BR (ITU order, as decoded by symphonia).
    Surround5_1,
    /// FL, FR, FC, LFE, BL, BR, SL, SR.
    Surround7_1,
    /// `n` channels with no assigned speaker positions.
    Discrete(u16),
    /// Any other set of speakers, in the mask's order. Build it with
    /// [`ChannelLayout::from_mask`], which returns the named variant for a layout that
    /// has one.
    Positioned(ChannelMask),
}

impl ChannelLayout {
    /// The number of channels.
    #[must_use]
    pub const fn count(self) -> u16 {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
            Self::Surround5_1 => 6,
            Self::Surround7_1 => 8,
            Self::Discrete(count) => count,
            Self::Positioned(mask) => mask.count(),
        }
    }

    /// The canonical layout with the speakers of `mask`: mono (front centre, or front left
    /// alone), stereo, 5.1 (with back or side surrounds), and 7.1 map to the named layouts,
    /// anything else to [`ChannelLayout::Positioned`]. A lone pair of side speakers counts
    /// as the back pair.
    #[must_use]
    pub const fn from_mask(mask: ChannelMask) -> Self {
        let mask = mask.normalized();
        match mask.0 {
            0b1 | 0b100 => Self::Mono,
            0b11 => Self::Stereo,
            0x3f => Self::Surround5_1,
            0x63f => Self::Surround7_1,
            _ => Self::Positioned(mask),
        }
    }

    /// The speaker of each channel, when known ([`ChannelLayout::Discrete`] has none).
    #[must_use]
    pub const fn mask(self) -> Option<ChannelMask> {
        match self {
            Self::Mono => Some(ChannelMask::FRONT_CENTER),
            Self::Stereo => Some(ChannelMask::STEREO),
            Self::Surround5_1 => Some(ChannelMask::SURROUND_5_1),
            Self::Surround7_1 => Some(ChannelMask::SURROUND_7_1),
            Self::Discrete(_) => None,
            Self::Positioned(mask) => Some(mask),
        }
    }

    /// The canonical layout for `count` channels: 1, 2, 6, and 8 map to the named layouts,
    /// anything else to [`ChannelLayout::Discrete`].
    #[must_use]
    pub const fn from_count(count: u16) -> Self {
        match count {
            1 => Self::Mono,
            2 => Self::Stereo,
            6 => Self::Surround5_1,
            8 => Self::Surround7_1,
            other => Self::Discrete(other),
        }
    }
}

/// A sample encoding. Pipeline processing is always `f32`; this records what the source
/// (or a sink) natively uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum SampleFormat {
    /// Unsigned 8-bit integer.
    U8,
    /// Signed 16-bit integer.
    S16,
    /// Signed 24-bit integer.
    S24,
    /// Signed 32-bit integer.
    S32,
    /// 32-bit float.
    F32,
    /// 64-bit float.
    F64,
}

impl SampleFormat {
    /// Bits per sample.
    #[must_use]
    pub const fn bits(self) -> u8 {
        match self {
            Self::U8 => 8,
            Self::S16 => 16,
            Self::S24 => 24,
            Self::S32 | Self::F32 => 32,
            Self::F64 => 64,
        }
    }

    /// Whether the format is floating point.
    #[must_use]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    /// Whether every value of this format survives a round trip through `f32` exactly
    /// (integers of at most 24 bits, and `f32` itself).
    #[must_use]
    pub const fn is_exact_in_f32(self) -> bool {
        matches!(self, Self::U8 | Self::S16 | Self::S24 | Self::F32)
    }
}

/// The format of a PCM stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct StreamSpec {
    /// Frames per second.
    pub sample_rate: u32,
    /// Channel layout.
    pub channels: ChannelLayout,
    /// The source's native sample format (informational; processing is `f32`).
    pub source_format: SampleFormat,
}

impl StreamSpec {
    /// A spec with the given rate, layout, and native sample format.
    #[must_use]
    pub const fn new(
        sample_rate: u32,
        channels: ChannelLayout,
        source_format: SampleFormat,
    ) -> Self {
        Self {
            sample_rate,
            channels,
            source_format,
        }
    }

    /// Whether `other` carries samples at the same rate and channel layout, ignoring the
    /// informational native sample format.
    #[must_use]
    pub fn same_signal_shape(&self, other: &Self) -> bool {
        self.sample_rate == other.sample_rate && self.channels == other.channels
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn from_count_is_canonical_and_round_trips() {
        for count in 0..=64u16 {
            let layout = ChannelLayout::from_count(count);
            assert_eq!(layout.count(), count);
            match count {
                1 => assert_eq!(layout, ChannelLayout::Mono),
                2 => assert_eq!(layout, ChannelLayout::Stereo),
                6 => assert_eq!(layout, ChannelLayout::Surround5_1),
                8 => assert_eq!(layout, ChannelLayout::Surround7_1),
                _ => assert_eq!(layout, ChannelLayout::Discrete(count)),
            }
        }
    }

    #[test]
    fn from_mask_is_canonical_and_keeps_the_count() {
        for (mask, layout) in [
            (ChannelMask::FRONT_CENTER, ChannelLayout::Mono),
            (ChannelMask::FRONT_LEFT, ChannelLayout::Mono),
            (ChannelMask::STEREO, ChannelLayout::Stereo),
            (ChannelMask::SURROUND_5_1, ChannelLayout::Surround5_1),
            (ChannelMask::from_bits(0x60f), ChannelLayout::Surround5_1),
            (ChannelMask::SURROUND_7_1, ChannelLayout::Surround7_1),
            (
                ChannelMask::from_bits(0x607),
                ChannelLayout::Positioned(ChannelMask::SURROUND_5_0),
            ),
            (
                ChannelMask::SURROUND_6_1,
                ChannelLayout::Positioned(ChannelMask::SURROUND_6_1),
            ),
        ] {
            assert_eq!(ChannelLayout::from_mask(mask), layout, "{mask:?}");
            assert_eq!(layout.count(), mask.count());
        }
        for bits in 0..1 << 11 {
            let mask = ChannelMask::from_bits(bits);
            let layout = ChannelLayout::from_mask(mask);
            assert_eq!(layout.count(), mask.count(), "{bits:#x}");
            // Building it again from its own mask changes nothing.
            assert_eq!(ChannelLayout::from_mask(layout.mask().unwrap()), layout);
        }
        assert_eq!(ChannelLayout::Discrete(3).mask(), None);
    }

    #[test]
    fn mask_positions_are_in_channel_order() {
        let positions: Vec<_> = ChannelMask::SURROUND_6_1.positions().collect();
        assert_eq!(
            positions,
            [
                ChannelMask::FRONT_LEFT,
                ChannelMask::FRONT_RIGHT,
                ChannelMask::FRONT_CENTER,
                ChannelMask::LFE,
                ChannelMask::BACK_CENTER,
                ChannelMask::SIDE_LEFT,
                ChannelMask::SIDE_RIGHT,
            ]
        );
        assert_eq!(ChannelMask::SURROUND_6_1.bits(), 0x70f);
        assert_eq!(
            ChannelMask::STEREO | ChannelMask::FRONT_CENTER,
            ChannelMask::SURROUND_3_0
        );
        assert!(ChannelMask::default().is_empty());
    }

    #[test]
    fn sample_format_properties() {
        assert_eq!(SampleFormat::S24.bits(), 24);
        assert!(SampleFormat::S24.is_exact_in_f32());
        assert!(!SampleFormat::S32.is_exact_in_f32());
        assert!(!SampleFormat::F64.is_exact_in_f32());
        assert!(SampleFormat::F64.is_float());
        assert!(!SampleFormat::S16.is_float());
    }

    #[test]
    fn same_signal_shape_ignores_native_format() {
        let a = StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::S16);
        let b = StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::S24);
        let c = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::S16);
        assert!(a.same_signal_shape(&b));
        assert!(!a.same_signal_shape(&c));
    }
}
