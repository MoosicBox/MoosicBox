//! Speaker positions (table 6-22).

/// A set of speakers, with bit `n` for the speaker numbered `n`.
pub type Speakers = u32;

pub const CENTER: u8 = 0;
pub const LEFT: u8 = 1;
pub const RIGHT: u8 = 2;
pub const LEFT_SURROUND: u8 = 3;
pub const RIGHT_SURROUND: u8 = 4;
pub const LFE: u8 = 5;
pub const BACK_CENTER: u8 = 6;
pub const LEFT_REAR: u8 = 7;
pub const RIGHT_REAR: u8 = 8;
pub const LEFT_SIDE: u8 = 9;
pub const RIGHT_SIDE: u8 = 10;
pub const LEFT_WIDE: u8 = 17;
pub const RIGHT_WIDE: u8 = 18;

/// The speakers in a set, lowest number first.
pub fn iter(speakers: Speakers) -> impl Iterator<Item = u8> {
    (0..32).filter(move |speaker| speakers & (1 << speaker) != 0)
}
