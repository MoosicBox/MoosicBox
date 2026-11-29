//! Automatic format conversion in front of a node.
//!
//! When a node answers a format with [`Negotiated::Requires`](crate::node::Negotiated),
//! the runtime plans the converters that satisfy the constraint (channel mapping, then
//! resampling), runs them in front of the node, and registers them as one auto-inserted
//! node so they appear in snapshots and descriptions. When the format changes so that the
//! node accepts its input directly, the adapter is removed again.

use std::collections::BTreeSet;

use moosicbox_audio_pipeline_models::{
    ChannelLayout, NodeDescriptor, NodeId, NodeKind, PortKind, StreamSpec,
};
use switchy_thread::sync::Arc;

use crate::{
    buffer::{AudioBlock, BlockPool},
    error::{ErrorKind, PipelineError, Result},
    node::FormatConstraint,
    nodes::{channel_map::ChannelMap, transform::BlockTransform},
    stats::NodeStatsCell,
};

/// The layout to convert to when `input` is not allowed: stereo if allowed, else the
/// allowed layout with the most channels not exceeding the input's, else the first.
fn choose_layout(input: ChannelLayout, allowed: &BTreeSet<ChannelLayout>) -> Option<ChannelLayout> {
    if allowed.contains(&input) {
        return Some(input);
    }
    if allowed.contains(&ChannelLayout::Stereo) {
        return Some(ChannelLayout::Stereo);
    }
    allowed
        .iter()
        .filter(|layout| layout.count() <= input.count())
        .max_by_key(|layout| layout.count())
        .or_else(|| allowed.iter().next())
        .copied()
}

/// The rate to convert to when `input` is not allowed: the lowest allowed rate at or
/// above the input's (no information lost), else the highest allowed.
fn choose_rate(input: u32, allowed: &BTreeSet<u32>) -> Option<u32> {
    if allowed.contains(&input) {
        return Some(input);
    }
    allowed
        .range(input..)
        .next()
        .or_else(|| allowed.iter().next_back())
        .copied()
}

/// Converters in front of one node.
pub struct Adapter {
    id: NodeId,
    before: NodeId,
    transforms: Vec<Box<dyn BlockTransform>>,
    stats: Arc<NodeStatsCell>,
    front: Vec<AudioBlock>,
    back: Vec<AudioBlock>,
}

impl Adapter {
    /// Plans converters turning `input` into a spec that satisfies `constraint`.
    ///
    /// # Errors
    ///
    /// * If no allowed layout or rate exists, or resampling is needed but the `resample`
    ///   feature is disabled
    pub fn plan(
        input: &StreamSpec,
        constraint: &FormatConstraint,
    ) -> Result<(Vec<Box<dyn BlockTransform>>, StreamSpec)> {
        let mut transforms: Vec<Box<dyn BlockTransform>> = vec![];
        let mut spec = *input;
        if let Some(allowed) = &constraint.channels {
            let layout = choose_layout(spec.channels, allowed).ok_or_else(|| {
                PipelineError::new(ErrorKind::Negotiation, "no channel layout is allowed")
            })?;
            if layout != spec.channels {
                let mut map = ChannelMap::new(layout);
                spec = map.configure(&spec)?;
                transforms.push(Box::new(map));
            }
        }
        if let Some(allowed) = &constraint.sample_rates {
            let rate = choose_rate(spec.sample_rate, allowed).ok_or_else(|| {
                PipelineError::new(ErrorKind::Negotiation, "no sample rate is allowed")
            })?;
            if rate != spec.sample_rate {
                spec = Self::push_resample(&mut transforms, &spec, rate)?;
            }
        }
        if transforms.is_empty() {
            return Err(PipelineError::new(
                ErrorKind::Negotiation,
                format!("requires {constraint:?}, which {input:?} already satisfies"),
            ));
        }
        Ok((transforms, spec))
    }

    #[cfg(feature = "resample")]
    fn push_resample(
        transforms: &mut Vec<Box<dyn BlockTransform>>,
        spec: &StreamSpec,
        rate: u32,
    ) -> Result<StreamSpec> {
        let mut resample = crate::nodes::resample::Resample::new(rate)?;
        let spec = resample.configure(spec)?;
        transforms.push(Box::new(resample));
        Ok(spec)
    }

    #[cfg(not(feature = "resample"))]
    fn push_resample(
        _transforms: &mut Vec<Box<dyn BlockTransform>>,
        spec: &StreamSpec,
        rate: u32,
    ) -> Result<StreamSpec> {
        Err(PipelineError::new(
            ErrorKind::Unsupported,
            format!(
                "converting {} Hz to {rate} Hz needs the `resample` feature",
                spec.sample_rate
            ),
        ))
    }

    /// An adapter with id `id` running `transforms` in front of `before`.
    #[must_use]
    pub fn new(id: NodeId, before: NodeId, transforms: Vec<Box<dyn BlockTransform>>) -> Self {
        Self {
            id,
            before,
            transforms,
            stats: Arc::default(),
            front: vec![],
            back: vec![],
        }
    }

    /// Its node id.
    #[must_use]
    pub const fn id(&self) -> NodeId {
        self.id
    }

    /// Its counters.
    #[must_use]
    pub const fn stats(&self) -> &Arc<NodeStatsCell> {
        &self.stats
    }

    /// What it is: an auto-inserted node naming the node it serves and its steps.
    #[must_use]
    pub fn descriptor(&self) -> NodeDescriptor {
        let steps = self
            .transforms
            .iter()
            .map(|transform| {
                let descriptor = transform.descriptor();
                let config = descriptor
                    .config
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join(",");
                format!("{}({config})", descriptor.name)
            })
            .collect::<Vec<_>>()
            .join(" -> ");
        NodeDescriptor::new(
            "auto_convert",
            NodeKind::Processor,
            Some(PortKind::Pcm),
            Some(PortKind::Pcm),
        )
        .with_config("before", &self.before.0)
        .with_config("steps", &steps)
        .auto()
    }

    /// Converts `block`; the returned buffer holds the output blocks.
    ///
    /// # Errors
    ///
    /// * If a conversion fails
    pub fn run(&mut self, block: AudioBlock, pool: &BlockPool) -> Result<&mut Vec<AudioBlock>> {
        self.front.clear();
        self.front.push(block);
        for transform in &mut self.transforms {
            self.back.clear();
            for block in self.front.drain(..) {
                transform.transform(block, pool, &mut self.back)?;
            }
            std::mem::swap(&mut self.front, &mut self.back);
        }
        Ok(&mut self.front)
    }

    /// Flushes every converter in order (end of stream); the returned buffer holds the
    /// output blocks.
    ///
    /// # Errors
    ///
    /// * If a conversion fails
    pub fn flush(&mut self, pool: &BlockPool) -> Result<&mut Vec<AudioBlock>> {
        self.front.clear();
        for transform in &mut self.transforms {
            self.back.clear();
            for block in self.front.drain(..) {
                transform.transform(block, pool, &mut self.back)?;
            }
            transform.flush(pool, &mut self.back)?;
            std::mem::swap(&mut self.front, &mut self.back);
        }
        Ok(&mut self.front)
    }

    /// Resets every converter (discontinuity).
    pub fn reset(&mut self) {
        self.front.clear();
        self.back.clear();
        for transform in &mut self.transforms {
            transform.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooses_the_least_lossy_conversion() {
        assert_eq!(
            choose_rate(44_100, &[22_050, 48_000, 96_000].into()),
            Some(48_000)
        );
        assert_eq!(choose_rate(192_000, &[44_100, 48_000].into()), Some(48_000));
        assert_eq!(
            choose_layout(ChannelLayout::Mono, &[ChannelLayout::Stereo].into()),
            Some(ChannelLayout::Stereo)
        );
        assert_eq!(
            choose_layout(
                ChannelLayout::Surround7_1,
                &[ChannelLayout::Mono, ChannelLayout::Surround5_1].into()
            ),
            Some(ChannelLayout::Surround5_1)
        );
    }
}
