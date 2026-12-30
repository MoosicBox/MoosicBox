//! Which speakers the channels of a presentation are for.

use moosicbox_audio_pipeline::models::{ChannelLayout, ChannelMask};

use crate::MAX_CHANNELS;

/// A speaker as the formats name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    Left,
    Right,
    Center,
    Lfe,
    LeftSurround,
    RightSurround,
    Surround,
    LeftHeight,
    RightHeight,
    LeftOfCenter,
    RightOfCenter,
    LeftBack,
    RightBack,
    BackCenter,
    TopCenter,
    LeftDirect,
    RightDirect,
    LeftWide,
    RightWide,
    CenterHeight,
    Lfe2,
}

use Speaker as S;

/// The groups that the bits of a `TrueHD` channel assignment stand for, from the lowest.
const TRUEHD_GROUPS: [&[Speaker]; 13] = [
    &[S::Left, S::Right],
    &[S::Center],
    &[S::Lfe],
    &[S::LeftSurround, S::RightSurround],
    &[S::LeftHeight, S::RightHeight],
    &[S::LeftOfCenter, S::RightOfCenter],
    &[S::LeftBack, S::RightBack],
    &[S::BackCenter],
    &[S::TopCenter],
    &[S::LeftDirect, S::RightDirect],
    &[S::LeftWide, S::RightWide],
    &[S::CenterHeight],
    &[S::Lfe2],
];

/// The channel assignments of MLP, which are those of DVD-Audio.
const MLP: [&[Speaker]; 21] = [
    &[S::Center],
    &[S::Left, S::Right],
    &[S::Left, S::Right, S::Surround],
    &[S::Left, S::Right, S::LeftSurround, S::RightSurround],
    &[S::Left, S::Right, S::Lfe],
    &[S::Left, S::Right, S::Lfe, S::Surround],
    &[S::Left, S::Right, S::Lfe, S::LeftSurround, S::RightSurround],
    &[S::Left, S::Right, S::Center],
    &[S::Left, S::Right, S::Center, S::Surround],
    &[
        S::Left,
        S::Right,
        S::Center,
        S::LeftSurround,
        S::RightSurround,
    ],
    &[S::Left, S::Right, S::Center, S::Lfe],
    &[S::Left, S::Right, S::Center, S::Lfe, S::Surround],
    &[
        S::Left,
        S::Right,
        S::Center,
        S::Lfe,
        S::LeftSurround,
        S::RightSurround,
    ],
    &[S::Left, S::Right, S::Center, S::Surround],
    &[
        S::Left,
        S::Right,
        S::Center,
        S::LeftSurround,
        S::RightSurround,
    ],
    &[S::Left, S::Right, S::Center, S::Lfe],
    &[S::Left, S::Right, S::Center, S::Lfe, S::Surround],
    &[
        S::Left,
        S::Right,
        S::Center,
        S::Lfe,
        S::LeftSurround,
        S::RightSurround,
    ],
    &[S::Left, S::Right, S::LeftSurround, S::RightSurround, S::Lfe],
    &[
        S::Left,
        S::Right,
        S::LeftSurround,
        S::RightSurround,
        S::Center,
    ],
    &[
        S::Left,
        S::Right,
        S::LeftSurround,
        S::RightSurround,
        S::Center,
        S::Lfe,
    ],
];

/// The speakers of a `TrueHD` channel assignment, in the order of the channels.
pub fn truehd(assignment: u32) -> impl Iterator<Item = Speaker> {
    TRUEHD_GROUPS
        .iter()
        .enumerate()
        .filter(move |(bit, _)| assignment >> bit & 1 != 0)
        .flat_map(|(_, group)| group.iter().copied())
}

/// The speakers of an MLP channel assignment, in the order of the channels.
pub fn mlp(assignment: usize) -> &'static [Speaker] {
    MLP.get(assignment).copied().unwrap_or_default()
}

/// Where the channels of a presentation come out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arrangement {
    pub layout: ChannelLayout,
    /// The coded channel behind each channel of the layout.
    pub order: [usize; MAX_CHANNELS],
}

impl Arrangement {
    /// Speakers the pipeline has no name for, or too few of them, leave the channels in the
    /// order they are coded in.
    pub fn new(speakers: &[Speaker], channels: usize) -> Self {
        let mut order = std::array::from_fn(|channel| channel);
        #[allow(clippy::cast_possible_truncation)] // at most `MAX_CHANNELS`
        let unknown = Self {
            layout: match channels {
                1 => ChannelLayout::Mono,
                2 => ChannelLayout::Stereo,
                _ => ChannelLayout::Discrete(channels as u16),
            },
            order,
        };
        if speakers.len() != channels || channels > MAX_CHANNELS {
            return unknown;
        }
        let mut positions = [0; MAX_CHANNELS];
        let mut mask = 0;
        for (position, &speaker) in positions.iter_mut().zip(speakers) {
            let Some(place) = place(speaker, speakers) else {
                return unknown;
            };
            *position = place.bits();
            if mask & *position != 0 {
                return unknown;
            }
            mask |= *position;
        }
        order[..channels].sort_unstable_by_key(|&channel| positions[channel]);
        Self {
            layout: ChannelLayout::from_mask(ChannelMask::from_bits(mask)),
            order,
        }
    }
}

/// Where a speaker plays next to the others, if there is a name for it.
fn place(speaker: Speaker, all: &[Speaker]) -> Option<ChannelMask> {
    // The surround pair of 5.1 plays from the back, unless something else does.
    let back = all.contains(&S::LeftBack) || all.contains(&S::BackCenter);
    // Other pairs play from the sides if those are free.
    let sides = !back;
    let direct = sides && !all.contains(&S::LeftWide);
    Some(match speaker {
        S::Left => ChannelMask::FRONT_LEFT,
        S::Right => ChannelMask::FRONT_RIGHT,
        S::Center => ChannelMask::FRONT_CENTER,
        S::Lfe => ChannelMask::LFE,
        S::LeftSurround if back => ChannelMask::SIDE_LEFT,
        S::RightSurround if back => ChannelMask::SIDE_RIGHT,
        S::LeftSurround | S::LeftBack => ChannelMask::BACK_LEFT,
        S::RightSurround | S::RightBack => ChannelMask::BACK_RIGHT,
        S::Surround | S::BackCenter => ChannelMask::BACK_CENTER,
        S::LeftHeight => ChannelMask::TOP_FRONT_LEFT,
        S::RightHeight => ChannelMask::TOP_FRONT_RIGHT,
        S::CenterHeight => ChannelMask::TOP_FRONT_CENTER,
        S::TopCenter => ChannelMask::TOP_CENTER,
        S::LeftOfCenter => ChannelMask::FRONT_LEFT_OF_CENTER,
        S::RightOfCenter => ChannelMask::FRONT_RIGHT_OF_CENTER,
        S::LeftWide if sides => ChannelMask::SIDE_LEFT,
        S::RightWide if sides => ChannelMask::SIDE_RIGHT,
        S::LeftDirect if direct => ChannelMask::SIDE_LEFT,
        S::RightDirect if direct => ChannelMask::SIDE_RIGHT,
        S::LeftWide | S::RightWide | S::LeftDirect | S::RightDirect | S::Lfe2 => return None,
    })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn arrange(speakers: &[Speaker]) -> (ChannelLayout, Vec<usize>) {
        let arrangement = Arrangement::new(speakers, speakers.len());
        (
            arrangement.layout,
            arrangement.order[..speakers.len()].to_vec(),
        )
    }

    #[test]
    fn surrounds_make_room_for_a_back_pair() {
        let five: Vec<_> = truehd(0b1111).collect();
        assert_eq!(
            arrange(&five),
            (ChannelLayout::Surround5_1, vec![0, 1, 2, 3, 4, 5])
        );
        let seven: Vec<_> = truehd(0b100_1111).collect();
        assert_eq!(
            arrange(&seven),
            (ChannelLayout::Surround7_1, vec![0, 1, 2, 3, 6, 7, 4, 5])
        );
        let wide: Vec<_> = truehd(0b100_0000_1111).collect();
        assert_eq!(
            arrange(&wide),
            (ChannelLayout::Surround7_1, vec![0, 1, 2, 3, 4, 5, 6, 7])
        );
    }

    #[test]
    fn mlp_can_have_the_surrounds_first() {
        assert_eq!(
            arrange(mlp(20)),
            (ChannelLayout::Surround5_1, vec![0, 1, 4, 5, 2, 3])
        );
        assert_eq!(arrange(mlp(0)), (ChannelLayout::Mono, vec![0]));
        assert_eq!(mlp(21), []);
    }

    #[test]
    fn channels_without_a_place_stay_in_their_order() {
        let two_lfe: Vec<_> = truehd(0b1_0000_0000_1111).collect();
        assert_eq!(
            arrange(&two_lfe),
            (ChannelLayout::Discrete(7), vec![0, 1, 2, 3, 4, 5, 6])
        );
        assert_eq!(Arrangement::new(&[], 3).layout, ChannelLayout::Discrete(3));
        assert_eq!(Arrangement::new(&[], 2).layout, ChannelLayout::Stereo);
    }
}
