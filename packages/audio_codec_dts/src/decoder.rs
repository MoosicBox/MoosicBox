//! Decoding of whole frames: the core with its extensions, and the lossless extension on top.

use moosicbox_audio_pipeline::models::{ChannelLayout, ChannelMask};

use crate::{
    DtsError,
    core::{Core, CoreAudio, SYNC as CORE_SYNC},
    exss,
    speakers::{self, Speakers},
    xll::{Progress, Xll},
};

/// A decoded frame, borrowed from the decoder until the next one.
#[derive(Debug)]
pub struct DecodedFrame<'a> {
    /// Frames per second.
    pub sample_rate: u32,
    /// Samples per channel.
    pub samples: usize,
    /// Significant bits per sample of the source.
    pub resolution: u32,
    /// Whether the samples are exactly those the encoder got. The first lossless frame after a
    /// seek or damage may not be exact, as its core depends on the frame before.
    pub lossless: bool,
    /// The speakers of the channels.
    pub layout: ChannelLayout,
    /// The channels in the layout's order, as 24-bit samples (smaller resolutions are shifted up).
    pub planes: Vec<Plane<'a>>,
}

/// One channel's samples.
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a> {
    samples: &'a [i32],
    shift: u32,
}

impl Plane<'_> {
    /// The samples in 24 bits.
    pub fn samples(&self) -> impl Iterator<Item = i32> {
        self.samples
            .iter()
            .map(|&sample| crate::fixed::clip24(i64::from(sample) << self.shift))
    }
}

/// Where a DTS speaker plays, if there is a name for it.
fn position(speaker: u8, set: Speakers) -> Option<ChannelMask> {
    use speakers::{
        BACK_CENTER, CENTER, LEFT, LEFT_REAR, LEFT_SIDE, LEFT_SURROUND, LEFT_WIDE, LFE, RIGHT,
        RIGHT_REAR, RIGHT_SIDE, RIGHT_SURROUND, RIGHT_WIDE,
    };
    let has = |speaker: u8| set & (1 << speaker) != 0;
    // The surround pair of 5.1 plays from the back, unless something else does.
    let rear = has(LEFT_REAR) || has(BACK_CENTER);
    // Without another pair at the sides, the wide front pair plays from there.
    let sides = has(LEFT_SIDE) || (rear && has(LEFT_SURROUND));
    Some(match speaker {
        LEFT => ChannelMask::FRONT_LEFT,
        RIGHT => ChannelMask::FRONT_RIGHT,
        CENTER => ChannelMask::FRONT_CENTER,
        LFE => ChannelMask::LFE,
        LEFT_REAR => ChannelMask::BACK_LEFT,
        RIGHT_REAR => ChannelMask::BACK_RIGHT,
        BACK_CENTER => ChannelMask::BACK_CENTER,
        LEFT_SURROUND if !rear => ChannelMask::BACK_LEFT,
        RIGHT_SURROUND if !rear => ChannelMask::BACK_RIGHT,
        LEFT_SURROUND if !has(LEFT_SIDE) => ChannelMask::SIDE_LEFT,
        RIGHT_SURROUND if !has(RIGHT_SIDE) => ChannelMask::SIDE_RIGHT,
        LEFT_SIDE => ChannelMask::SIDE_LEFT,
        RIGHT_SIDE => ChannelMask::SIDE_RIGHT,
        LEFT_WIDE if !sides => ChannelMask::SIDE_LEFT,
        RIGHT_WIDE if !sides => ChannelMask::SIDE_RIGHT,
        11 => ChannelMask::FRONT_LEFT_OF_CENTER,
        12 => ChannelMask::FRONT_RIGHT_OF_CENTER,
        13 => ChannelMask::TOP_FRONT_LEFT,
        14 => ChannelMask::TOP_FRONT_CENTER,
        15 => ChannelMask::TOP_FRONT_RIGHT,
        19 => ChannelMask::TOP_CENTER,
        22 => ChannelMask::TOP_BACK_CENTER,
        23 => ChannelMask::TOP_BACK_LEFT,
        24 => ChannelMask::TOP_BACK_RIGHT,
        _ => return None,
    })
}

/// The speakers of a set in output order, and their layout.
fn output_order(set: Speakers) -> (Vec<u8>, ChannelLayout) {
    let mut order = speakers::iter(set).collect::<Vec<_>>();
    let mask = order
        .iter()
        .try_fold(ChannelMask::default(), |mask, &speaker| {
            position(speaker, set)
                .filter(|&position| !mask.contains(position))
                .map(|position| mask | position)
        });
    let Some(mask) = mask else {
        #[allow(clippy::cast_possible_truncation)] // at most 32
        let count = order.len() as u16;
        return (order, ChannelLayout::Discrete(count));
    };
    order.sort_unstable_by_key(|&speaker| position(speaker, set));
    (order, ChannelLayout::from_mask(mask))
}

/// Decodes a DTS or DTS-HD stream, frame by frame.
#[derive(Debug, Default)]
pub struct Decoder {
    core: Core,
    xll: Xll,
    /// Whether the last lossless frame had twice the core's sampling rate; frames that fall
    /// back to the core keep it.
    wide: bool,
    /// Whether the core's filter banks saw the frame before the way the encoder did.
    in_step: bool,
    /// Whether channels feed speakers, from the last substream that said so.
    one_to_one: Option<bool>,
}

impl Decoder {
    /// Creates a decoder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets everything about the frames before, as after a seek.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Decodes one frame: a core frame, an extension substream, or a core frame followed by its
    /// extension substream.
    ///
    /// Damage in an extension costs only what the extension adds. A lossless stream without a
    /// core has nothing to fall back to: `Ok(None)` means that its decoder has to buffer more
    /// before it can start.
    ///
    /// # Errors
    ///
    /// * If the data doesn't start with a frame, or ends before it does
    /// * If the frame is damaged
    /// * If the frame uses a coding the decoder doesn't support
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<DecodedFrame<'_>>, DtsError> {
        let mut substream = data;
        let mut core_result = Err(DtsError::NoSync);
        if data.starts_with(&CORE_SYNC.to_be_bytes()) {
            core_result = self.core.decode(data);
            let size = crate::CoreHeader::parse(data)?.size;
            substream = data.get(size.next_multiple_of(4)..).unwrap_or_default();
        }

        let mut lossless = Ok(Progress::Waiting);
        if substream.starts_with(&exss::SYNC.to_be_bytes()) {
            match exss::parse(substream) {
                Ok((_, asset)) => {
                    self.one_to_one = asset.one_to_one.or(self.one_to_one);
                    if core_result.is_err()
                        && let Some(core) = asset.core.and_then(|core| core.of(substream))
                    {
                        core_result = self.core.decode(core);
                    }
                    if core_result.is_ok() {
                        let part = |component: Option<exss::Component>| component?.of(substream);
                        self.core.decode_extensions(
                            part(asset.extra_channels),
                            part(asset.residual),
                            part(asset.wide),
                        );
                    } else if asset.lossless.is_none() && asset.low_rate.is_some() {
                        return Err(DtsError::Unsupported("DTS Express"));
                    }
                    if let Some(asset) = &asset.lossless {
                        let one_to_one = self.one_to_one.unwrap_or(true);
                        lossless = asset
                            .component
                            .of(substream)
                            .ok_or(DtsError::Truncated)
                            .and_then(|data| self.xll.parse(data, asset, one_to_one));
                    }
                }
                Err(error) => lossless = Err(error),
            }
        }

        let header = core_result.is_ok().then(|| self.core.header()).flatten();
        let core_rate = header.map(|header| header.rate);
        if matches!(lossless, Ok(Progress::Complete)) {
            let wide = core_rate.is_some_and(|rate| self.xll.needs_wide_core(rate));
            self.in_step &= wide == self.wide;
            self.wide = wide;
        }
        let mut exact = true;
        if core_rate.is_some() {
            let base = matches!(lossless, Ok(Progress::Complete));
            core_result = self.core.synthesize(self.wide, base).map(|_| ());
            exact = self.in_step || !self.xll.needs_core();
            self.in_step = base && core_result.is_ok();
        } else {
            self.in_step = false;
        }
        let core = core_result.is_ok().then(|| self.core.audio());
        if matches!(lossless, Ok(Progress::Complete)) {
            lossless = self.xll.reconstruct(core).map(|()| Progress::Complete);
        }
        match lossless {
            Ok(Progress::Complete) => return Ok(Some(lossless_frame(&self.xll, exact))),
            Ok(Progress::Waiting) => {}
            Err(error) if core.is_none() => return Err(error),
            Err(error) => {
                log::warn!("Playing the lossy core in place of a damaged lossless frame: {error}");
            }
        }
        match core_result {
            Ok(()) => Ok(Some(core_frame(
                self.core.audio(),
                self.core.header().map_or(24, |header| header.resolution),
            ))),
            Err(DtsError::NoSync) if substream.starts_with(&exss::SYNC.to_be_bytes()) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn core_frame(audio: &CoreAudio, resolution: u32) -> DecodedFrame<'_> {
    let (order, layout) = output_order(audio.speakers);
    let planes = order
        .into_iter()
        .map(|speaker| Plane {
            samples: &audio.planes[usize::from(speaker)],
            shift: 0,
        })
        .collect();
    DecodedFrame {
        sample_rate: audio.rate,
        samples: audio.samples,
        resolution,
        lossless: false,
        layout,
        planes,
    }
}

fn lossless_frame(xll: &Xll, exact: bool) -> DecodedFrame<'_> {
    let audio = xll.audio();
    let set = audio
        .channels
        .iter()
        .fold(0, |set, channel| set | 1 << channel.speaker);
    let (order, layout) = output_order(set);
    let planes = order
        .into_iter()
        .filter_map(|speaker| {
            let channel = audio
                .channels
                .iter()
                .find(|channel| channel.speaker == speaker)?;
            Some(Plane {
                samples: &channel.samples,
                shift: 24 - channel.resolution,
            })
        })
        .collect();
    DecodedFrame {
        sample_rate: audio.rate,
        samples: audio.samples,
        resolution: audio
            .channels
            .iter()
            .map(|channel| channel.resolution)
            .max()
            .unwrap_or(24),
        lossless: exact,
        layout,
        planes,
    }
}
