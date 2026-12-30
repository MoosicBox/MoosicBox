//! Where channels play, and in which order they come.

use moosicbox_audio_pipeline::models::{ChannelLayout, ChannelMask};

/// The places a channel can have (tables 4.3 and E.1.4), in the order of a custom channel map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Speaker {
    Left,
    Center,
    Right,
    LeftSurround,
    RightSurround,
    LeftOfCenter,
    RightOfCenter,
    LeftRear,
    RightRear,
    BackCenter,
    Top,
    LeftDirect,
    RightDirect,
    LeftWide,
    RightWide,
    LeftHigh,
    RightHigh,
    CenterHigh,
    LeftTop,
    RightTop,
    SecondLfe,
    Lfe,
}

use Speaker as S;

/// The speakers of every bit of a custom channel map, the most significant bit first.
const MAP: [&[Speaker]; 16] = [
    &[S::Left],
    &[S::Center],
    &[S::Right],
    &[S::LeftSurround],
    &[S::RightSurround],
    &[S::LeftOfCenter, S::RightOfCenter],
    &[S::LeftRear, S::RightRear],
    &[S::BackCenter],
    &[S::Top],
    &[S::LeftDirect, S::RightDirect],
    &[S::LeftWide, S::RightWide],
    &[S::LeftHigh, S::RightHigh],
    &[S::CenterHigh],
    &[S::LeftTop, S::RightTop],
    &[S::SecondLfe],
    &[S::Lfe],
];

/// The speakers of a custom channel map, in the order they are coded.
pub fn mapped(map: u16) -> impl Iterator<Item = Speaker> {
    MAP.iter()
        .enumerate()
        .filter(move |(bit, _)| map << bit & 0x8000 != 0)
        .flat_map(|(_, speakers)| *speakers)
        .copied()
}

/// The full-bandwidth channels of a coding mode, in the order they are coded (table 4.3).
pub const fn coded(coding_mode: u8) -> &'static [Speaker] {
    match coding_mode {
        1 => &[S::Center],
        0 | 2 => &[S::Left, S::Right],
        3 => &[S::Left, S::Center, S::Right],
        4 => &[S::Left, S::Right, S::BackCenter],
        5 => &[S::Left, S::Center, S::Right, S::BackCenter],
        6 => &[S::Left, S::Right, S::LeftSurround, S::RightSurround],
        _ => &[
            S::Left,
            S::Center,
            S::Right,
            S::LeftSurround,
            S::RightSurround,
        ],
    }
}

/// Where `speaker` plays among `all` of them, if there is a name for it.
fn position(speaker: Speaker, all: &[Speaker]) -> Option<ChannelMask> {
    let has = |speaker| all.contains(&speaker);
    // The surrounds of 5.1 play from the back, unless something else does.
    let rear = has(S::LeftRear) || (has(S::BackCenter) && has(S::LeftSurround));
    // Without another pair at the sides, one from nearby plays there.
    let sides = rear && has(S::LeftSurround);
    let direct = has(S::LeftDirect);
    Some(match speaker {
        S::Left => ChannelMask::FRONT_LEFT,
        S::Right => ChannelMask::FRONT_RIGHT,
        S::Center => ChannelMask::FRONT_CENTER,
        S::Lfe => ChannelMask::LFE,
        S::LeftOfCenter => ChannelMask::FRONT_LEFT_OF_CENTER,
        S::RightOfCenter => ChannelMask::FRONT_RIGHT_OF_CENTER,
        S::LeftRear => ChannelMask::BACK_LEFT,
        S::RightRear => ChannelMask::BACK_RIGHT,
        S::BackCenter => ChannelMask::BACK_CENTER,
        S::LeftSurround if !rear => ChannelMask::BACK_LEFT,
        S::RightSurround if !rear => ChannelMask::BACK_RIGHT,
        S::LeftSurround => ChannelMask::SIDE_LEFT,
        S::RightSurround => ChannelMask::SIDE_RIGHT,
        S::LeftDirect if !sides => ChannelMask::SIDE_LEFT,
        S::RightDirect if !sides => ChannelMask::SIDE_RIGHT,
        S::LeftWide if !sides && !direct => ChannelMask::SIDE_LEFT,
        S::RightWide if !sides && !direct => ChannelMask::SIDE_RIGHT,
        S::Top => ChannelMask::TOP_CENTER,
        S::LeftHigh => ChannelMask::TOP_FRONT_LEFT,
        S::CenterHigh => ChannelMask::TOP_FRONT_CENTER,
        S::RightHigh => ChannelMask::TOP_FRONT_RIGHT,
        S::LeftTop => ChannelMask::TOP_BACK_LEFT,
        S::RightTop => ChannelMask::TOP_BACK_RIGHT,
        _ => return None,
    })
}

/// Sorts `speakers`, no two of them the same, into the order of decoded audio, and returns
/// their layout. Where one has no name the order is that of [`Speaker`], without places.
pub fn arrange(speakers: &mut [Speaker]) -> ChannelLayout {
    speakers.sort_unstable();
    let all = speakers.to_vec();
    let mask = all
        .iter()
        .try_fold(ChannelMask::default(), |mask, speaker| {
            position(*speaker, &all).map(|position| mask | position)
        });
    mask.map_or_else(
        || ChannelLayout::Discrete(all.iter().fold(0, |count, _| count + 1)),
        |mask| {
            speakers.sort_unstable_by_key(|speaker| position(*speaker, &all));
            ChannelLayout::from_mask(mask)
        },
    )
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn arranged(map: u16) -> (Vec<Speaker>, ChannelLayout) {
        let mut speakers: Vec<_> = mapped(map).collect();
        let layout = arrange(&mut speakers);
        (speakers, layout)
    }

    #[test]
    fn rear_speakers_move_the_surrounds_to_the_sides() {
        let front = [S::Left, S::Right, S::Center, S::Lfe];
        let (order, layout) = arranged(0b1111_1000_0000_0001);
        assert_eq!(layout, ChannelLayout::Surround5_1);
        assert_eq!(
            order,
            [&front[..], &[S::LeftSurround, S::RightSurround]].concat()
        );
        let (order, layout) = arranged(0b1111_1010_0000_0001);
        assert_eq!(layout, ChannelLayout::Surround7_1);
        let rear = [S::LeftRear, S::RightRear];
        let sides = [S::LeftSurround, S::RightSurround];
        assert_eq!(order, [&front[..], &rear, &sides].concat());
        let (order, layout) = arranged(0b1111_1001_0000_0001);
        assert_eq!(layout.mask(), Some(ChannelMask::SURROUND_6_1));
        assert_eq!(order, [&front[..], &[S::BackCenter], &sides].concat());
    }

    #[test]
    fn coding_modes_have_their_layouts() {
        for (mode, mask) in [
            (0, ChannelMask::STEREO),
            (1, ChannelMask::FRONT_CENTER),
            (2, ChannelMask::STEREO),
            (3, ChannelMask::SURROUND_3_0),
            (4, ChannelMask::SURROUND_2_1),
            (5, ChannelMask::SURROUND_4_0),
            (6, ChannelMask::QUAD),
            (7, ChannelMask::SURROUND_5_0),
        ] {
            let layout = arrange(&mut coded(mode).to_vec());
            assert_eq!(layout.mask(), Some(mask), "{mode}");
        }
    }

    #[test]
    fn speakers_without_a_name_have_no_places() {
        // Two pairs for the sides, and a second LFE.
        for map in [0b1111_1010_0010_0001, 0b1111_1000_0000_0011] {
            let (order, layout) = arranged(map);
            assert_eq!(usize::from(layout.count()), order.len());
            assert_eq!(layout.mask(), None);
            assert!(order.is_sorted());
        }
        let (_, layout) = arranged(0b1111_1000_1111_1101);
        assert_eq!(layout.mask(), None);
        let (_, layout) = arranged(0b1111_1000_1001_1101);
        assert_eq!(usize::from(layout.count()), 12);
        assert!(layout.mask().is_some());
    }
}
