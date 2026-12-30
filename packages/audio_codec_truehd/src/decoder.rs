//! Access units to samples.

use moosicbox_audio_pipeline::models::ChannelLayout;

use crate::{
    MAX_CHANNELS, TrueHdError,
    speakers::Arrangement,
    substream::{Channels, Decoded, Substream},
    sync::{MAX_SUBSTREAMS, MajorSync, Unit},
};

/// The samples of an access unit.
#[derive(Debug, Clone, Copy)]
pub struct DecodedFrame<'a> {
    /// The sampling rate in Hz.
    pub sample_rate: u32,
    /// Bits per sample of the source where the stream tells, otherwise 24.
    pub resolution: u32,
    /// Samples of each channel.
    pub samples: usize,
    /// The speakers of the channels.
    pub layout: ChannelLayout,
    planes: [&'a [i32]; MAX_CHANNELS],
}

impl<'a> DecodedFrame<'a> {
    /// The samples of every channel in 24 bits, in the order of the layout.
    #[must_use]
    pub fn planes(&self) -> &[&'a [i32]] {
        &self.planes[..usize::from(self.layout.count())]
    }
}

/// How often the audio was compared with the encoder's check of it, which the stream has at
/// least every 128 access units.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Checks {
    /// Checks that the audio passed.
    pub passed: u64,
    /// Checks that it did not.
    pub failed: u64,
}

/// Decodes access units to the presentation with the most channels, up to 7.1.
#[derive(Debug, Clone, Default)]
pub struct Decoder {
    sync: Option<MajorSync>,
    /// Where the channels come out, and what that was found for.
    arrangement: Option<(usize, Arrangement)>,
    substreams: [Substream; MAX_SUBSTREAMS],
    channels: Channels,
    checks: Checks,
}

impl Decoder {
    /// Creates a decoder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets everything but the checks, as after a seek.
    pub fn reset(&mut self) {
        self.sync = None;
        self.arrangement = None;
        self.interrupt();
    }

    /// Waits for a unit to start with, after one is lost.
    pub(crate) fn interrupt(&mut self) {
        for substream in &mut self.substreams {
            substream.reset();
        }
    }

    /// The checks of the stream so far.
    #[must_use]
    pub const fn checks(&self) -> Checks {
        self.checks
    }

    /// Decodes the access unit at the start of `data`.
    ///
    /// Only some units can be the first, at least every 128th. Before the first of those, also
    /// after a unit that failed, there is no frame.
    ///
    /// # Errors
    ///
    /// * If the access unit is damaged, or uses something this decoder doesn't implement
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<DecodedFrame<'_>>, TrueHdError> {
        let result = self.decode_unit(data);
        if result.is_err() {
            self.interrupt();
        }
        let Some((sync, decoded, arrangement)) = result? else {
            return Ok(None);
        };
        let samples = decoded.samples - decoded.padding;
        Ok(Some(DecodedFrame {
            sample_rate: sync.sample_rate,
            resolution: sync.resolution,
            samples,
            layout: arrangement.layout,
            planes: arrangement
                .order
                .map(|channel| &self.channels.channel(channel)[..samples]),
        }))
    }

    fn decode_unit(
        &mut self,
        data: &[u8],
    ) -> Result<Option<(MajorSync, Decoded, Arrangement)>, TrueHdError> {
        if self.sync.is_none() && !crate::sync::has_major_sync(data) {
            return Ok(None);
        }
        let unit = Unit::parse(data, self.sync.as_ref())?;
        if let Some(sync) = unit.sync {
            if self.sync != Some(sync) {
                // Another stream.
                self.reset();
            }
            self.sync = Some(sync);
        }
        let Some(sync) = self.sync else {
            return Ok(None);
        };

        let top = sync.top();
        let parts = || (0..=top).filter(|index| sync.mask >> index & 1 != 0);
        let part = |index: usize| {
            let directory = unit.substreams[index];
            (&data[directory.start..directory.end], directory.checked)
        };
        if !parts().all(|index| self.substreams[index].is_ready(part(index).0)) {
            return Ok(None);
        }
        let mut length = None;
        for index in parts() {
            let (data, checked) = part(index);
            let decoded = self.substreams[index].decode(
                data,
                checked,
                sync.samples,
                &mut self.channels,
                index == top,
            )?;
            if length
                .replace(decoded)
                .is_some_and(|other| other.samples != decoded.samples)
            {
                return Err(TrueHdError::Invalid("number of samples"));
            }
        }
        let Some(decoded) = length else {
            return Ok(None);
        };
        match decoded.verified {
            Some(true) => self.checks.passed += 1,
            Some(false) => {
                self.checks.failed += 1;
                log::warn!("the audio before this access unit is not what was encoded");
            }
            None => {}
        }

        let arrangement = self.arrange(&sync, top);
        Ok(Some((sync, decoded, arrangement)))
    }

    /// Finds the channel of the decoded ones behind each channel of the layout.
    fn arrange(&mut self, sync: &MajorSync, top: usize) -> Arrangement {
        let outputs = self.substreams[top].outputs();
        let mut arrangement = match self.arrangement {
            Some((channels, arrangement)) if channels == outputs.len() => arrangement,
            _ => sync.assignment.arrangement(top, outputs.len()),
        };
        self.arrangement = Some((outputs.len(), arrangement));
        // Matrix channels can be in another order than those of the presentation.
        let mut sources = [0; MAX_CHANNELS];
        for (source, &output) in outputs.iter().enumerate() {
            sources[output] = source;
        }
        for channel in &mut arrangement.order {
            *channel = sources[*channel];
        }
        arrangement
    }
}
