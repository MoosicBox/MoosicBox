//! Where an encoder's packets are in the stream.

use std::num::NonZeroU32;

use bytes::Bytes;
use moosicbox_audio_pipeline::{
    AudioBlock, EncodedPacket,
    models::{Epoch, MediaPos, TrackTag},
};

/// Stamps consecutive packets with their positions and what to trim from them.
///
/// Packets are counted, not timed: the first block sets the origin, and every packet after
/// follows from the frames encoded before it, so positions never drift.
///
/// The encoder's delay comes before the origin. A packet's `pts` is where its first frame
/// belongs, never before zero: at the start of a stream, packets that reach back into the
/// delay have a `pts` of zero and the delay's part of them in `trim_start`. Decode times,
/// where a container needs them, are the running sum of the durations.
pub struct PacketTimeline {
    rate: NonZeroU32,
    delay: u64,
    origin: Option<u64>,
    track: TrackTag,
    encoded: u64,
}

impl PacketTimeline {
    /// A timeline in frames at `rate` for an encoder that puts `delay` frames before the
    /// audio.
    pub const fn new(rate: NonZeroU32, delay: u64) -> Self {
        Self {
            rate,
            delay,
            origin: None,
            track: TrackTag(0),
            encoded: 0,
        }
    }

    /// Notes the block about to be encoded: the first one sets the origin.
    pub fn enter(&mut self, block: &AudioBlock) {
        if self.origin.is_none() {
            self.origin = Some(block.pts().rescale(self.rate).frames());
        }
        self.track = block.track();
    }

    /// The next packet, which decodes to `duration` frames.
    pub fn stamp(&mut self, data: Vec<u8>, duration: u32) -> EncodedPacket {
        let start = self.encoded;
        self.encoded += u64::from(duration);
        let delay = self.delay.saturating_sub(start);
        let pts = (self.origin.unwrap_or(0) + start).saturating_sub(self.delay);
        EncodedPacket {
            data: Bytes::from(data),
            pts: MediaPos::new(pts, self.rate),
            duration,
            trim_start: u32::try_from(delay).unwrap_or(u32::MAX).min(duration),
            trim_end: 0,
            keyframe: true,
            epoch: Epoch::INITIAL,
            track: self.track,
        }
    }

    /// Marks what the last of `packets` holds past the end of the audio, `frames` frames
    /// after the origin, as padding.
    pub fn end(&self, packets: &mut [EncodedPacket], frames: u64) {
        let mut padding = self.encoded.saturating_sub(self.delay + frames);
        for packet in packets.iter_mut().rev() {
            let trim = padding.min(u64::from(packet.duration));
            packet.trim_end = u32::try_from(trim).unwrap_or(u32::MAX);
            padding -= trim;
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline::models::{ChannelLayout, SampleFormat, StreamSpec};

    use super::*;

    fn block(pts: u64, rate: u32) -> AudioBlock {
        AudioBlock::from_planes(
            StreamSpec::new(48_000, ChannelLayout::Mono, SampleFormat::F32),
            &[vec![0.0; 4]],
            MediaPos::new(pts, NonZeroU32::new(rate).unwrap()),
        )
    }

    fn stamps(origin: AudioBlock) -> Vec<(u64, u32, u32)> {
        let mut timeline = PacketTimeline::new(NonZeroU32::new(48_000).unwrap(), 1_500);
        timeline.enter(&origin);
        drop(origin);
        let mut packets: Vec<_> = (0..4).map(|_| timeline.stamp(vec![], 1_000)).collect();
        timeline.end(&mut packets, 2_100);
        packets
            .iter()
            .map(|p| (p.pts.frames(), p.trim_start, p.trim_end))
            .collect()
    }

    #[test]
    fn delay_is_trimmed_before_zero_and_padding_after_the_end() {
        assert_eq!(
            stamps(block(0, 44_100)),
            [(0, 1_000, 0), (0, 500, 0), (500, 0, 0), (1_500, 0, 400)]
        );
    }

    #[test]
    fn a_later_start_keeps_the_source_position_in_the_packets_clock() {
        // 44 100 frames at 44.1 kHz are 48 000 of the packets'.
        assert_eq!(
            stamps(block(44_100, 44_100)),
            [
                (46_500, 1_000, 0),
                (47_500, 500, 0),
                (48_500, 0, 0),
                (49_500, 0, 400)
            ]
        );
    }
}
