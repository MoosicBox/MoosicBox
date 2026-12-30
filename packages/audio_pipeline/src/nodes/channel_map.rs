//! Channel layout conversion: up-mixing, down-mixing, and reordering by a fixed matrix.
//!
//! Layouts with known speakers are mixed by position: a speaker both layouts have keeps its
//! channel, and one the output lacks is folded into its neighbours with ITU-R BS.775
//! coefficients (centre and surrounds at −3 dB, a back centre at −3 dB into each surround,
//! LFE dropped). When side and back surrounds share one output pair, each goes in at −3 dB,
//! so the pair's power stays that of the four.
//!
//! The result is normalized so that a full-scale signal on every input channel cannot clip
//! the output. That is more conservative than an un-normalized sum (quieter by a few dB)
//! but never distorts.

use moosicbox_audio_pipeline_models::{
    ChannelLayout, ChannelMask, NodeDescriptor, PortKind, StreamSpec,
};

use crate::{
    buffer::{AudioBlock, BlockPool},
    error::Result,
    nodes::transform::{BlockTransform, TransformNode},
    segment::processor_descriptor,
};

const MINUS_3_DB: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Adds `position` at `gain` to the speakers of `outputs`, through its neighbours when
/// `outputs` doesn't have it (LFE and positions with nowhere to go are dropped).
fn route(position: ChannelMask, gain: f32, outputs: ChannelMask, mix: &mut [(ChannelMask, f32)]) {
    use ChannelMask as M;

    if outputs.contains(position) {
        for (output, coefficient) in mix {
            if *output == position {
                *coefficient += gain;
            }
        }
        return;
    }
    let has = |mask| outputs.contains(mask);
    let sides = M::SIDE_LEFT | M::SIDE_RIGHT;
    let backs = M::BACK_LEFT | M::BACK_RIGHT;
    let mut fold = |targets: &[M], coefficient: f32| {
        for target in targets {
            route(*target, gain * coefficient, outputs, mix);
        }
    };
    match position {
        M::FRONT_CENTER if has(M::STEREO) => fold(&[M::FRONT_LEFT, M::FRONT_RIGHT], MINUS_3_DB),
        M::FRONT_LEFT | M::FRONT_RIGHT if has(M::FRONT_CENTER) => {
            fold(&[M::FRONT_CENTER], MINUS_3_DB);
        }
        M::FRONT_LEFT_OF_CENTER if has(M::FRONT_CENTER) => {
            fold(&[M::FRONT_LEFT, M::FRONT_CENTER], MINUS_3_DB);
        }
        M::FRONT_RIGHT_OF_CENTER if has(M::FRONT_CENTER) => {
            fold(&[M::FRONT_RIGHT, M::FRONT_CENTER], MINUS_3_DB);
        }
        M::FRONT_LEFT_OF_CENTER if has(M::FRONT_LEFT) => fold(&[M::FRONT_LEFT], 1.0),
        M::FRONT_RIGHT_OF_CENTER if has(M::FRONT_RIGHT) => fold(&[M::FRONT_RIGHT], 1.0),
        M::BACK_LEFT if has(sides) => fold(&[M::SIDE_LEFT], 1.0),
        M::BACK_RIGHT if has(sides) => fold(&[M::SIDE_RIGHT], 1.0),
        M::SIDE_LEFT if has(backs) => fold(&[M::BACK_LEFT], 1.0),
        M::SIDE_RIGHT if has(backs) => fold(&[M::BACK_RIGHT], 1.0),
        M::BACK_CENTER if has(backs) => fold(&[M::BACK_LEFT, M::BACK_RIGHT], MINUS_3_DB),
        M::BACK_CENTER if has(sides) => fold(&[M::SIDE_LEFT, M::SIDE_RIGHT], MINUS_3_DB),
        M::BACK_LEFT | M::BACK_RIGHT | M::SIDE_LEFT | M::SIDE_RIGHT if has(M::BACK_CENTER) => {
            fold(&[M::BACK_CENTER], MINUS_3_DB);
        }
        M::BACK_LEFT | M::SIDE_LEFT if has(M::FRONT_LEFT) => fold(&[M::FRONT_LEFT], MINUS_3_DB),
        M::BACK_RIGHT | M::SIDE_RIGHT if has(M::FRONT_RIGHT) => {
            fold(&[M::FRONT_RIGHT], MINUS_3_DB);
        }
        // A mono surround reaches each front speaker as each of two surrounds would: at
        // −3 dB for the fold, and −3 dB for being split.
        M::BACK_CENTER if has(M::STEREO) => fold(&[M::FRONT_LEFT, M::FRONT_RIGHT], 0.5),
        // Speakers overhead go to the ones below them.
        M::TOP_CENTER | M::TOP_FRONT_CENTER => fold(&[M::FRONT_CENTER], MINUS_3_DB),
        M::TOP_FRONT_LEFT => fold(&[M::FRONT_LEFT], MINUS_3_DB),
        M::TOP_FRONT_RIGHT => fold(&[M::FRONT_RIGHT], MINUS_3_DB),
        M::TOP_BACK_LEFT => fold(&[M::BACK_LEFT], MINUS_3_DB),
        M::TOP_BACK_CENTER => fold(&[M::BACK_CENTER], MINUS_3_DB),
        M::TOP_BACK_RIGHT => fold(&[M::BACK_RIGHT], MINUS_3_DB),
        _ => {}
    }
}

/// The matrix between two layouts with known speakers, before normalization.
fn positioned_matrix(from: ChannelMask, to: ChannelMask) -> Vec<Vec<f32>> {
    let sides = ChannelMask::SIDE_LEFT | ChannelMask::SIDE_RIGHT;
    let backs = ChannelMask::BACK_LEFT | ChannelMask::BACK_RIGHT;
    // Two surround pairs share one.
    let shared = from.contains(sides | backs)
        && (to.contains(sides) || to.contains(backs))
        && !to.contains(sides | backs);
    let columns: Vec<Vec<(ChannelMask, f32)>> = from
        .positions()
        .map(|input| {
            let gain = if shared && (sides | backs).contains(input) {
                MINUS_3_DB
            } else {
                1.0
            };
            let mut column: Vec<_> = to.positions().map(|output| (output, 0.0)).collect();
            route(input, gain, to, &mut column);
            column
        })
        .collect();
    (0..usize::from(to.count()))
        .map(|output| columns.iter().map(|column| column[output].1).collect())
        .collect()
}

/// `rows` scaled down together until full scale on every input cannot clip any output.
fn normalized(rows: Vec<Vec<f32>>) -> Vec<Vec<f32>> {
    let peak = rows
        .iter()
        .map(|row| row.iter().map(|c| c.abs()).sum::<f32>())
        .fold(0.0f32, f32::max);
    if peak <= 1.0 {
        return rows;
    }
    rows.into_iter()
        .map(|row| row.into_iter().map(|c| c / peak).collect())
        .collect()
}

/// The mixing matrix from `from` to `to`: `matrix[out][in]`.
#[must_use]
pub fn matrix(from: ChannelLayout, to: ChannelLayout) -> Vec<Vec<f32>> {
    use ChannelLayout::{Mono, Stereo};

    let inputs = usize::from(from.count());
    let outputs = usize::from(to.count());
    match (from, to) {
        (Mono, _) if to != Mono => vec![vec![1.0]; outputs],
        (Stereo, Mono) => vec![vec![0.5, 0.5]],
        (_, Mono) if from != Mono && from.mask().is_some() => {
            let stereo = matrix(from, Stereo);
            vec![
                stereo[0]
                    .iter()
                    .zip(&stereo[1])
                    .map(|(l, r)| (l + r) / 2.0)
                    .collect(),
            ]
        }
        _ => match (from.mask(), to.mask()) {
            (Some(from), Some(to)) => normalized(positioned_matrix(from, to)),
            // Unknown positions: keep the channels that exist in both, in order, and leave
            // the rest silent.
            _ => (0..outputs)
                .map(|out| {
                    (0..inputs)
                        .map(|input| f32::from(u8::from(out == input)))
                        .collect()
                })
                .collect(),
        },
    }
}

/// Converts decoded audio to a fixed channel layout.
pub struct ChannelMap {
    to: ChannelLayout,
    matrix: Vec<Vec<f32>>,
    output_spec: Option<StreamSpec>,
    passthrough: bool,
}

impl ChannelMap {
    /// A converter to `to`.
    #[must_use]
    pub const fn new(to: ChannelLayout) -> Self {
        Self {
            to,
            matrix: Vec::new(),
            output_spec: None,
            passthrough: true,
        }
    }

    /// A processor converting to `to`.
    #[must_use]
    pub const fn node(to: ChannelLayout) -> TransformNode<Self> {
        TransformNode::new(Self::new(to))
    }
}

impl BlockTransform for ChannelMap {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("channel_map", PortKind::Pcm, PortKind::Pcm)
            .with_config("to", &format!("{:?}", self.to))
    }

    fn configure(&mut self, input: &StreamSpec) -> Result<StreamSpec> {
        let output_spec = StreamSpec {
            channels: self.to,
            ..*input
        };
        self.passthrough = input.channels == self.to;
        self.matrix = matrix(input.channels, self.to);
        self.output_spec = Some(output_spec);
        Ok(output_spec)
    }

    fn transform(
        &mut self,
        block: AudioBlock,
        pool: &BlockPool,
        out: &mut Vec<AudioBlock>,
    ) -> Result<()> {
        let Some(spec) = self.output_spec.filter(|_| !self.passthrough) else {
            out.push(block);
            return Ok(());
        };
        let mut mixed = pool.block(spec, block.frames(), block.pts());
        mixed.set_epoch(block.epoch());
        mixed.set_track(block.track());
        for (row, plane) in self.matrix.iter().zip(mixed.planes_mut()) {
            plane.fill(0.0);
            for (input, coefficient) in row.iter().enumerate() {
                if *coefficient == 0.0 || input >= block.channels() {
                    continue;
                }
                for (sample, source) in plane.iter_mut().zip(block.plane(input)) {
                    *sample += coefficient * source;
                }
            }
        }
        out.push(mixed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use moosicbox_audio_pipeline_models::{MediaPos, SampleFormat};

    use super::*;

    fn block(layout: ChannelLayout, values: &[f32]) -> AudioBlock {
        let spec = StreamSpec::new(48_000, layout, SampleFormat::F32);
        let planes: Vec<Vec<f32>> = values.iter().map(|v| vec![*v; 4]).collect();
        AudioBlock::from_planes(
            spec,
            &planes,
            MediaPos::zero(NonZeroU32::new(48_000).unwrap()),
        )
    }

    fn convert(from: ChannelLayout, to: ChannelLayout, values: &[f32]) -> Vec<f32> {
        let pool = BlockPool::default();
        let mut map = ChannelMap::new(to);
        map.configure(&StreamSpec::new(48_000, from, SampleFormat::F32))
            .unwrap();
        let mut out = vec![];
        map.transform(block(from, values), &pool, &mut out).unwrap();
        out[0].planes().map(|plane| plane[0]).collect()
    }

    #[test]
    fn mono_up_mixes_to_every_channel() {
        assert_eq!(
            convert(ChannelLayout::Mono, ChannelLayout::Stereo, &[0.25]),
            [0.25, 0.25]
        );
    }

    #[test]
    fn stereo_down_mixes_to_the_average() {
        assert_eq!(
            convert(ChannelLayout::Stereo, ChannelLayout::Mono, &[1.0, 0.0]),
            [0.5]
        );
    }

    #[test]
    fn surround_down_mix_never_clips_and_keeps_sides_apart() {
        let full = convert(ChannelLayout::Surround5_1, ChannelLayout::Stereo, &[1.0; 6]);
        assert!(full.iter().all(|s| *s <= 1.0 + f32::EPSILON), "{full:?}");
        let left_only = convert(
            ChannelLayout::Surround5_1,
            ChannelLayout::Stereo,
            &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        );
        assert!(left_only[0] > 0.0);
        assert!(left_only[1].abs() < f32::EPSILON);
        let lfe_only = convert(
            ChannelLayout::Surround5_1,
            ChannelLayout::Stereo,
            &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        );
        assert_eq!(lfe_only, [0.0, 0.0]);
    }

    #[test]
    fn same_layout_is_passthrough() {
        assert_eq!(
            convert(ChannelLayout::Stereo, ChannelLayout::Stereo, &[0.1, -0.2]),
            [0.1, -0.2]
        );
    }

    #[test]
    fn unknown_layouts_keep_common_channels() {
        assert_eq!(
            convert(
                ChannelLayout::Discrete(3),
                ChannelLayout::Stereo,
                &[0.1, 0.2, 0.3]
            ),
            [0.1, 0.2]
        );
        assert_eq!(
            convert(
                ChannelLayout::Stereo,
                ChannelLayout::Discrete(3),
                &[0.1, 0.2]
            ),
            [0.1, 0.2, 0.0]
        );
    }

    fn assert_matrix(from: ChannelLayout, to: ChannelLayout, expected: &[&[f32]]) {
        let actual = matrix(from, to);
        assert_eq!(actual.len(), expected.len(), "{from:?} -> {to:?}");
        for (row, wanted) in actual.iter().zip(expected) {
            assert_eq!(row.len(), wanted.len(), "{from:?} -> {to:?}");
            for (coefficient, wanted) in row.iter().zip(*wanted) {
                assert!(
                    (coefficient - wanted).abs() < 1e-6,
                    "{from:?} -> {to:?}: {actual:?}, expected {expected:?}"
                );
            }
        }
    }

    const fn positioned(mask: ChannelMask) -> ChannelLayout {
        ChannelLayout::from_mask(mask)
    }

    const D: f32 = MINUS_3_DB;

    #[test]
    fn five_channels_fold_centre_and_surrounds_not_the_wrong_channels() {
        // FL FR FC BL BR: 1 + 0.707 + 0.707.
        let n = 2.0f32.mul_add(D, 1.0);
        assert_matrix(
            positioned(ChannelMask::SURROUND_5_0),
            ChannelLayout::Stereo,
            &[
                &[1.0 / n, 0.0, D / n, D / n, 0.0],
                &[0.0, 1.0 / n, D / n, 0.0, D / n],
            ],
        );
        // Into 5.1 every channel keeps its speaker and the LFE stays silent.
        assert_matrix(
            positioned(ChannelMask::SURROUND_5_0),
            ChannelLayout::Surround5_1,
            &[
                &[1.0, 0.0, 0.0, 0.0, 0.0],
                &[0.0, 1.0, 0.0, 0.0, 0.0],
                &[0.0, 0.0, 1.0, 0.0, 0.0],
                &[0.0, 0.0, 0.0, 0.0, 0.0],
                &[0.0, 0.0, 0.0, 1.0, 0.0],
                &[0.0, 0.0, 0.0, 0.0, 1.0],
            ],
        );
    }

    #[test]
    fn three_front_channels_with_and_without_lfe_or_surround() {
        let n = 1.0 + D;
        assert_matrix(
            positioned(ChannelMask::SURROUND_3_0),
            ChannelLayout::Stereo,
            &[&[1.0 / n, 0.0, D / n], &[0.0, 1.0 / n, D / n]],
        );
        // 3.1: the LFE is dropped.
        assert_matrix(
            positioned(ChannelMask::SURROUND_3_0 | ChannelMask::LFE),
            ChannelLayout::Stereo,
            &[&[1.0 / n, 0.0, D / n, 0.0], &[0.0, 1.0 / n, D / n, 0.0]],
        );
        // 3/1: the mono surround is split between both sides.
        let n = 1.5 + D;
        assert_matrix(
            positioned(ChannelMask::SURROUND_4_0),
            ChannelLayout::Stereo,
            &[
                &[1.0 / n, 0.0, D / n, 0.5 / n],
                &[0.0, 1.0 / n, D / n, 0.5 / n],
            ],
        );
    }

    #[test]
    fn six_one_splits_its_back_centre() {
        // FL FR FC LFE BC SL SR.
        let n = 1.0 + D;
        assert_matrix(
            positioned(ChannelMask::SURROUND_6_1),
            ChannelLayout::Surround5_1,
            &[
                &[1.0 / n, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                &[0.0, 1.0 / n, 0.0, 0.0, 0.0, 0.0, 0.0],
                &[0.0, 0.0, 1.0 / n, 0.0, 0.0, 0.0, 0.0],
                &[0.0, 0.0, 0.0, 1.0 / n, 0.0, 0.0, 0.0],
                &[0.0, 0.0, 0.0, 0.0, D / n, 1.0 / n, 0.0],
                &[0.0, 0.0, 0.0, 0.0, D / n, 0.0, 1.0 / n],
            ],
        );
        let n = 2.0f32.mul_add(D, 1.5);
        assert_matrix(
            positioned(ChannelMask::SURROUND_6_1),
            ChannelLayout::Stereo,
            &[
                &[1.0 / n, 0.0, D / n, 0.0, 0.5 / n, D / n, 0.0],
                &[0.0, 1.0 / n, D / n, 0.0, 0.5 / n, 0.0, D / n],
            ],
        );
    }

    #[test]
    fn seven_one_shares_the_surrounds_of_five_one() {
        // FL FR FC LFE BL BR SL SR: both pairs at −3 dB, all normalized by their sum.
        let n = 2.0 * D;
        assert_matrix(
            ChannelLayout::Surround7_1,
            ChannelLayout::Surround5_1,
            &[
                &[1.0 / n, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                &[0.0, 1.0 / n, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                &[0.0, 0.0, 1.0 / n, 0.0, 0.0, 0.0, 0.0, 0.0],
                &[0.0, 0.0, 0.0, 1.0 / n, 0.0, 0.0, 0.0, 0.0],
                &[0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.5, 0.0],
                &[0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.5],
            ],
        );
        let n = 3.0f32.mul_add(D, 1.0);
        assert_matrix(
            ChannelLayout::Surround7_1,
            ChannelLayout::Stereo,
            &[
                &[1.0 / n, 0.0, D / n, 0.0, D / n, 0.0, D / n, 0.0],
                &[0.0, 1.0 / n, D / n, 0.0, 0.0, D / n, 0.0, D / n],
            ],
        );
    }

    #[test]
    fn no_layout_clips_loses_a_side_or_mixes_sides() {
        // Every set of floor speakers, and every set of overhead ones over 7.1.
        let layouts: Vec<ChannelLayout> = (0..1u32 << 11)
            .chain((0..1u32 << 7).map(|top| top << 11 | 0x63f))
            .map(ChannelMask::from_bits)
            .filter(|mask| mask.contains(ChannelMask::STEREO))
            .map(ChannelLayout::from_mask)
            .collect();
        let left = ChannelMask::FRONT_LEFT
            | ChannelMask::BACK_LEFT
            | ChannelMask::SIDE_LEFT
            | ChannelMask::FRONT_LEFT_OF_CENTER
            | ChannelMask::TOP_FRONT_LEFT
            | ChannelMask::TOP_BACK_LEFT;
        let right = ChannelMask::FRONT_RIGHT
            | ChannelMask::BACK_RIGHT
            | ChannelMask::SIDE_RIGHT
            | ChannelMask::FRONT_RIGHT_OF_CENTER
            | ChannelMask::TOP_FRONT_RIGHT
            | ChannelMask::TOP_BACK_RIGHT;
        for from in layouts {
            for to in [
                ChannelLayout::Mono,
                ChannelLayout::Stereo,
                ChannelLayout::Surround5_1,
                ChannelLayout::Surround7_1,
            ] {
                let rows = matrix(from, to);
                for row in &rows {
                    let sum: f32 = row.iter().map(|c| c.abs()).sum();
                    assert!(sum <= 1.0 + 1e-5, "{from:?} -> {to:?} clips: {sum}");
                }
                for (input, position) in from.mask().unwrap().positions().enumerate() {
                    let heard: f32 = rows.iter().map(|row| row[input]).sum();
                    assert_eq!(
                        heard > 0.0,
                        position != ChannelMask::LFE || to.count() > 2,
                        "{from:?} -> {to:?}: {position:?}"
                    );
                    if to == ChannelLayout::Stereo {
                        if left.contains(position) {
                            assert!(rows[1][input] == 0.0, "{position:?} crossed over");
                        }
                        if right.contains(position) {
                            assert!(rows[0][input] == 0.0, "{position:?} crossed over");
                        }
                    }
                }
            }
        }
    }
}
