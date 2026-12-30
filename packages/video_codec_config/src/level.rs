//! The lowest level a stream fits, for encoders that are told a level instead of choosing one.

use moosicbox_video_pipeline_models::Rational;

/// What a stream needs of a decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Demand {
    /// The frame width.
    pub width: u32,
    /// The frame height.
    pub height: u32,
    /// Frames per second.
    pub frame_rate: Rational,
    /// The peak bitrate in kbit/s, or 0 when it is not bounded.
    pub peak_kbps: u32,
    /// The decoded picture buffer in frames (H.264 only).
    pub reference_frames: u32,
}

impl Demand {
    /// `units` per frame in units per second, rounded up.
    fn per_second(&self, units: u64) -> u64 {
        (units * u64::from(self.frame_rate.num())).div_ceil(u64::from(self.frame_rate.den()))
    }
}

/// H.264 table A-1: `level_idc`, macroblocks per second, per frame, in the decoded picture
/// buffer, and kbit/s of the Baseline and Main profiles.
const H264: [(u8, u64, u64, u64, u32); 19] = [
    (10, 1_485, 99, 396, 64),
    (11, 3_000, 396, 900, 192),
    (12, 6_000, 396, 2_376, 384),
    (13, 11_880, 396, 2_376, 768),
    (20, 11_880, 396, 2_376, 2_000),
    (21, 19_800, 792, 4_752, 4_000),
    (22, 20_250, 1_620, 8_100, 4_000),
    (30, 40_500, 1_620, 8_100, 10_000),
    (31, 108_000, 3_600, 18_000, 14_000),
    (32, 216_000, 5_120, 20_480, 20_000),
    (40, 245_760, 8_192, 32_768, 20_000),
    (41, 245_760, 8_192, 32_768, 50_000),
    (42, 522_240, 8_704, 34_816, 50_000),
    (50, 589_824, 22_080, 110_400, 135_000),
    (51, 983_040, 36_864, 184_320, 240_000),
    (52, 2_073_600, 36_864, 184_320, 240_000),
    (60, 4_177_920, 139_264, 696_320, 240_000),
    (61, 8_355_840, 139_264, 696_320, 480_000),
    (62, 16_711_680, 139_264, 696_320, 800_000),
];

/// The lowest H.264 `level_idc` for `demand`, or `None` when no level allows it.
///
/// The bitrate is held against the Baseline and Main limits, which are the strictest.
#[must_use]
pub fn h264(demand: &Demand) -> Option<u8> {
    let across = u64::from(demand.width.div_ceil(16));
    let down = u64::from(demand.height.div_ceil(16));
    let frame = across * down;
    H264.iter()
        .find(|(_, per_second, per_frame, buffered, kbps)| {
            let side = 8 * per_frame;
            demand.per_second(frame) <= *per_second
                && frame <= *per_frame
                && across * across <= side
                && down * down <= side
                && frame * u64::from(demand.reference_frames) <= *buffered
                && demand.peak_kbps <= *kbps
        })
        .map(|(level, ..)| *level)
}

/// HEVC tables A.8 and A.9, Main tier: `general_level_idc`, luma samples per frame and per
/// second, and kbit/s.
const HEVC: [(u8, u64, u64, u32); 13] = [
    (30, 36_864, 552_960, 128),
    (60, 122_880, 3_686_400, 1_500),
    (63, 245_760, 7_372_800, 3_000),
    (90, 552_960, 16_588_800, 6_000),
    (93, 983_040, 33_177_600, 10_000),
    (120, 2_228_224, 66_846_720, 12_000),
    (123, 2_228_224, 133_693_440, 20_000),
    (150, 8_912_896, 267_386_880, 25_000),
    (153, 8_912_896, 534_773_760, 40_000),
    (156, 8_912_896, 1_069_547_520, 60_000),
    (180, 35_651_584, 1_069_547_520, 60_000),
    (183, 35_651_584, 2_139_095_040, 120_000),
    (186, 35_651_584, 4_278_190_080, 240_000),
];

/// The lowest HEVC `general_level_idc` (Main tier) for `demand`, or `None` when no level
/// allows it.
#[must_use]
pub fn hevc(demand: &Demand) -> Option<u8> {
    let (width, height) = (u64::from(demand.width), u64::from(demand.height));
    let frame = width * height;
    HEVC.iter()
        .find(|(_, per_frame, per_second, kbps)| {
            let side = 8 * per_frame;
            frame <= *per_frame
                && width * width <= side
                && height * height <= side
                && demand.per_second(frame) <= *per_second
                && demand.peak_kbps <= *kbps
        })
        .map(|(level, ..)| *level)
}

/// AV1 table A.3, Main tier: `seq_level_idx`, samples per frame, width, height, samples shown
/// per second, and kbit/s.
const AV1: [(u8, u64, u32, u32, u64, u32); 12] = [
    (0, 147_456, 2_048, 1_152, 4_423_680, 1_500),
    (1, 278_784, 2_816, 1_584, 8_363_520, 3_000),
    (4, 665_856, 4_352, 2_448, 19_975_680, 6_000),
    (5, 1_065_024, 5_504, 3_096, 31_950_720, 10_000),
    (8, 2_359_296, 6_144, 3_456, 70_778_880, 12_000),
    (9, 2_359_296, 6_144, 3_456, 141_557_760, 20_000),
    (12, 8_912_896, 8_192, 4_352, 267_386_880, 30_000),
    (13, 8_912_896, 8_192, 4_352, 534_773_760, 40_000),
    (14, 8_912_896, 8_192, 4_352, 1_069_547_520, 60_000),
    (16, 35_651_584, 16_384, 8_704, 1_069_547_520, 60_000),
    (17, 35_651_584, 16_384, 8_704, 2_139_095_040, 100_000),
    (18, 35_651_584, 16_384, 8_704, 4_278_190_080, 160_000),
];

/// The lowest AV1 `seq_level_idx` (Main tier) for `demand`, or `None` when no level allows it.
#[must_use]
pub fn av1(demand: &Demand) -> Option<u8> {
    let frame = u64::from(demand.width) * u64::from(demand.height);
    AV1.iter()
        .find(|(_, per_frame, width, height, per_second, kbps)| {
            frame <= *per_frame
                && demand.width <= *width
                && demand.height <= *height
                && demand.per_second(frame) <= *per_second
                && demand.peak_kbps <= *kbps
        })
        .map(|(level, ..)| *level)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn demand(width: u32, height: u32, fps: u32, peak_kbps: u32) -> Demand {
        Demand {
            width,
            height,
            frame_rate: Rational::new(fps, 1).unwrap(),
            peak_kbps,
            reference_frames: 2,
        }
    }

    #[test]
    fn common_sizes_have_their_usual_levels() {
        for (stream, expected) in [
            (demand(854, 480, 24, 1_500), (30, 90, 4)),
            (demand(1_280, 720, 24, 3_000), (31, 93, 5)),
            (demand(1_920, 1_080, 30, 8_000), (40, 120, 8)),
            (demand(1_920, 1_080, 60, 12_000), (42, 123, 9)),
            (demand(3_840, 2_160, 30, 20_000), (51, 150, 12)),
            (demand(3_840, 2_160, 60, 35_000), (52, 153, 13)),
        ] {
            assert_eq!(
                (h264(&stream), hevc(&stream), av1(&stream)),
                (Some(expected.0), Some(expected.1), Some(expected.2)),
                "{stream:?}"
            );
        }
    }

    #[test]
    fn each_limit_raises_the_level() {
        let base = demand(1_920, 1_080, 24, 8_000);
        assert_eq!(h264(&base), Some(40));
        let fast = Demand {
            peak_kbps: 30_000,
            ..base
        };
        assert_eq!(
            (h264(&fast), hevc(&fast), av1(&fast)),
            (Some(41), Some(153), Some(12))
        );
        let buffered = Demand {
            reference_frames: 5,
            ..base
        };
        assert_eq!(h264(&buffered), Some(50));
        // Few samples, but too wide for the levels that allow as many.
        let wide = demand(4_096, 64, 24, 100);
        assert_eq!(h264(&demand(4_112, 64, 24, 100)), Some(42));
        assert_eq!(
            (h264(&wide), hevc(&wide), av1(&wide)),
            (Some(40), Some(120), Some(4))
        );
    }

    #[test]
    fn what_no_level_allows_has_none() {
        let huge = demand(20_000, 20_000, 24, 0);
        assert_eq!((h264(&huge), hevc(&huge), av1(&huge)), (None, None, None));
        let dense = demand(640, 480, 24, 1_000_000);
        assert_eq!(
            (h264(&dense), hevc(&dense), av1(&dense)),
            (None, None, None)
        );
    }
}
