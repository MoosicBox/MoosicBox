//! PCM stream format: sample rate, channel layout, and sample format.

/// How samples are laid out across channels.
///
/// [`ChannelLayout::from_count`] maps the common counts to their named layouts, so a layout
/// built from a count is always canonical; [`ChannelLayout::Discrete`] is for counts with no
/// known speaker positions.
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
