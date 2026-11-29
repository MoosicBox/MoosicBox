//! Channel layout conversion: up-mixing, down-mixing, and reordering by a fixed matrix.
//!
//! Down-mixes use ITU-R BS.775 coefficients (centre and surrounds at −3 dB, LFE dropped),
//! normalized so that a full-scale signal on every input channel cannot clip the output.
//! That is more conservative than an un-normalized sum (quieter by a few dB) but never
//! distorts.

use moosicbox_audio_pipeline_models::{ChannelLayout, NodeDescriptor, PortKind, StreamSpec};

use crate::{
    buffer::{AudioBlock, BlockPool},
    error::Result,
    nodes::transform::{BlockTransform, TransformNode},
    segment::processor_descriptor,
};

const MINUS_3_DB: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// The mixing matrix from `from` to `to`: `matrix[out][in]`.
#[must_use]
pub fn matrix(from: ChannelLayout, to: ChannelLayout) -> Vec<Vec<f32>> {
    use ChannelLayout::{Mono, Stereo, Surround5_1, Surround7_1};

    let inputs = usize::from(from.count());
    let outputs = usize::from(to.count());
    let identity = || {
        (0..outputs)
            .map(|out| {
                (0..inputs)
                    .map(|input| f32::from(u8::from(out == input)))
                    .collect()
            })
            .collect()
    };
    let normalized = |rows: Vec<Vec<f32>>| -> Vec<Vec<f32>> {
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
    };

    match (from, to) {
        _ if from == to => identity(),
        (Mono, _) => vec![vec![1.0]; outputs],
        (Stereo, Mono) => vec![vec![0.5, 0.5]],
        // FL FR FC LFE BL BR
        (Surround5_1, Stereo) => normalized(vec![
            vec![1.0, 0.0, MINUS_3_DB, 0.0, MINUS_3_DB, 0.0],
            vec![0.0, 1.0, MINUS_3_DB, 0.0, 0.0, MINUS_3_DB],
        ]),
        // FL FR FC LFE BL BR SL SR
        (Surround7_1, Stereo) => normalized(vec![
            vec![1.0, 0.0, MINUS_3_DB, 0.0, MINUS_3_DB, 0.0, MINUS_3_DB, 0.0],
            vec![0.0, 1.0, MINUS_3_DB, 0.0, 0.0, MINUS_3_DB, 0.0, MINUS_3_DB],
        ]),
        (Surround5_1 | Surround7_1, Mono) => {
            let stereo = matrix(from, Stereo);
            vec![
                stereo[0]
                    .iter()
                    .zip(&stereo[1])
                    .map(|(l, r)| (l + r) / 2.0)
                    .collect(),
            ]
        }
        // Up-mixes beyond mono and anything with unknown positions: keep the channels that
        // exist in both, in order, and leave the rest silent.
        _ => identity(),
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
}
