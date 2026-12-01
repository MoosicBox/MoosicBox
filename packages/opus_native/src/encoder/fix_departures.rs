//! Native departures for stereo input that libopus codes as a mono SILK
//! stream, ranked with a decoder that follows the coded stream:
//!
//! * Stereo ranking ([`OpusEncoder::set_silk_stereo_ranking`]): where
//!   libopus's rate rule codes a SILK packet of stereo input as a mono
//!   stream, a full-width stereo packet is coded too and kept where the
//!   downmix misses 3 dB on a channel and stereo is no worse on either
//!   (input whose channels differ, such as offset speech, otherwise loses
//!   both channels to the downmix).
//! * The narrowed regime ([`OpusEncoder::set_silk_narrowed`]): 10 ms stereo
//!   of 12/16 kHz input below libopus's stereo threshold at a 12/16 kHz
//!   internal rate. Where
//!   the input's channels are alike (libopus's downmix keeps 3 dB on both),
//!   the packet is libopus's own mono stream. Where they differ it is coded
//!   several ways and the one whose decoded channels have the least total
//!   error is sent: at libopus's internal rate its mono stream with and
//!   without noise shaping, and narrowband a full-width stereo stream with
//!   and without noise shaping, with the NLSF quantizer weighing rate twice
//!   as much. The SILK core at the rate not sent still codes every packet,
//!   so its analysis stays current, and is brought back in step with the
//!   decoder when the stream switches to it
//!   ([`CoreEncoder::reset_for_rate_switch`]).
//! * The mid-only layout ([`OpusEncoder::set_silk_mid_only`]): for 24/48 kHz
//!   stereo input where libopus codes a stereo SILK stream, a packet whose
//!   stereo frames code only the mid channel (libopus's mid-only flag; the
//!   decoder rebuilds the side from its prediction) is coded too and kept
//!   where it reconstructs no worse on either channel, or where libopus's
//!   packet busts its budget. At low rates two coded channels' frame
//!   parameters alone can exceed a packet and the side channel's few bits
//!   cost more than they return.
//!
//! A frame that busts its budget is sent as libopus sends it: its
//! concealment frame (the TOC and a zero byte), keeping the coded state.

use super::{CoreEncoder, OpusEncoder, OpusError};

/// The SILK controls of one coded candidate.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Candidate {
    /// Code both stereo channels at full width.
    pub force_stereo: bool,
    /// Quantize without noise shaping.
    pub unshaped: bool,
    /// Weigh rate twice as much in the NLSF quantizer.
    pub cheap_nlsf: bool,
    /// Code every stereo frame mid-only (libopus's mid-only flag; the
    /// decoder rebuilds the side from its prediction).
    pub mid_only: bool,
}

/// Hooks and state of the departures.
#[derive(Clone, Debug, Default)]
pub(super) struct Departures {
    ranking: bool,
    narrowed: bool,
    mid_only: bool,
    /// Controls of the packet being coded.
    pub candidate: Candidate,
    /// libopus's stream channels for the packet being coded.
    pub decided_channels: i32,
    /// Whether that packet is libopus's stereo-to-mono transition.
    pub coded_to_mono: bool,
    /// Whether the last packet left libopus's coding by the stereo ranking
    /// or the narrowed regime (the mid-only layout aside).
    departed: bool,
    /// Whether libopus's stereo decision for the packet just coded was a
    /// mono stream (before its stereo-to-mono transition frame).
    pub rate_mono: bool,
    /// Whether the active SILK core is the narrowed regime's narrowband
    /// core (8 kHz); `other` then holds libopus's.
    pub narrowband_active: bool,
    other: Option<Box<CoreEncoder>>,
    mirror: Option<Box<Mirror>>,
}

impl Departures {
    /// Whether packets of a stream with `channels` input channels are
    /// ranked.
    pub const fn active(&self, channels: i32) -> bool {
        channels == 2 && (self.ranking || self.narrowed || self.mid_only)
    }
}

/// A decoder fed every sent packet and the input it reconstructs, which
/// lags by the encoder's lookahead.
#[derive(Clone)]
struct Mirror {
    decoder: crate::Decoder,
    history: Vec<i16>,
    /// `dc_reject` state: errors are measured against the input the encoder
    /// codes.
    hp_mem: [i32; 4],
    /// Whether CELT or hybrid packets went by undecoded (Auto): the decoder
    /// restarts at the next SILK packet.
    stale: bool,
}

impl std::fmt::Debug for Mirror {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mirror")
            .field("history", &self.history.len())
            .finish_non_exhaustive()
    }
}

impl Mirror {
    /// `pcm` through the encoder's `dc_reject`, without advancing it.
    fn filtered(&self, pcm: &[i16], fs: i32) -> Vec<i16> {
        let mut hp_mem = self.hp_mem;
        let mut samples = vec![0_i16; pcm.len()];
        super::dc_reject(pcm, 3, &mut samples, &mut hp_mem, pcm.len() / 2, 2, fs);
        samples
    }

    /// Decode `packet` and return the left/right squared errors and input
    /// energies against the delayed input.
    /// Follow a CELT or hybrid packet without decoding it: ranking needs
    /// the decoder only on SILK packets, and decoding every packet of an
    /// Auto stream would cost more than its encoding.
    fn skip(&mut self, pcm: &[i16], fs: i32) {
        let mut samples = vec![0_i16; pcm.len()];
        super::dc_reject(pcm, 3, &mut samples, &mut self.hp_mem, pcm.len() / 2, 2, fs);
        let mut reference = self.history.clone();
        reference.extend_from_slice(&samples);
        let delay = self.history.len();
        self.history
            .copy_from_slice(&reference[reference.len() - delay..]);
        self.stale = true;
    }

    fn advance(&mut self, pcm: &[i16], packet: &[u8], fs: i32) -> Result<[i128; 4], OpusError> {
        if self.stale {
            self.decoder
                .reset_state()
                .map_err(|_| OpusError::Internal)?;
            self.stale = false;
        }
        let mut samples = vec![0_i16; pcm.len()];
        super::dc_reject(pcm, 3, &mut samples, &mut self.hp_mem, pcm.len() / 2, 2, fs);
        let samples = &samples[..];
        let mut output = vec![0_i16; samples.len()];
        self.decoder
            .decode(Some(packet), &mut output, false)
            .map_err(|_| OpusError::Internal)?;
        let mut reference = self.history.clone();
        reference.extend_from_slice(samples);
        let delay = self.history.len();
        self.history
            .copy_from_slice(&reference[reference.len() - delay..]);
        let mut result = [0, 0, 1, 1];
        for (frame, decoded) in reference
            .as_chunks::<2>()
            .0
            .iter()
            .zip(output.as_chunks::<2>().0)
        {
            for channel in 0..2 {
                let x = i128::from(frame[channel]);
                let error = x - i128::from(decoded[channel]);
                result[channel] += error * error;
                result[channel + 2] += x * x;
            }
        }
        Ok(result)
    }
}

/// Whether libopus's `(L+R)/2` downmix misses 3 dB on a channel of
/// interleaved stereo `samples`.
fn downmix_misses(samples: &[i16]) -> bool {
    let mut energy = [0_i64; 3];
    for frame in samples.as_chunks::<2>().0 {
        let (left, right) = (i64::from(frame[0]), i64::from(frame[1]));
        let side = left - right;
        energy[0] += left * left;
        energy[1] += right * right;
        energy[2] += side * side;
    }
    // side^2 = energy[2] / 4 misses 3 dB when 2 * side^2 >= a channel's energy.
    energy[2] > 0 && (energy[2] >= 2 * energy[0] || energy[2] >= 2 * energy[1])
}

/// A coded candidate: its encoder, mirror, packet and ranking error.
type Coded = (OpusEncoder, Mirror, Vec<u8>, Option<i128>);

/// A coded candidate of the narrowed regime.
struct Entry {
    slot: usize,
    eligible: bool,
    libopus: bool,
    errors: [i128; 4],
    coded: Coded,
}

impl OpusEncoder {
    /// Native departure: rank stereo layouts of SILK packets that libopus
    /// codes as a mono stream (see the module documentation).
    #[cfg_attr(not(feature = "silk"), allow(dead_code))]
    pub fn set_silk_stereo_ranking(&mut self, value: bool) {
        self.departures.ranking = value;
    }

    /// Native departure: the narrowed regime for 10 ms stereo below
    /// libopus's stereo threshold at a 12/16 kHz internal rate (see the
    /// module documentation).
    #[cfg_attr(not(feature = "silk"), allow(dead_code))]
    pub fn set_silk_narrowed(&mut self, value: bool) {
        self.departures.narrowed = value;
    }

    /// Native departure: weigh a mid-only stereo layout for 24/48 kHz SILK
    /// packets that libopus codes as a stereo stream (see the module
    /// documentation).
    #[cfg_attr(not(feature = "silk"), allow(dead_code))]
    pub fn set_silk_mid_only(&mut self, value: bool) {
        self.departures.mid_only = value;
    }

    /// Whether the last packet left libopus's coding by the stereo ranking
    /// or the narrowed regime (the 24/48 kHz mid-only layout aside).
    #[cfg(all(test, feature = "silk"))]
    pub(in crate::encoder) const fn silk_departed(&self) -> bool {
        self.departures.departed
    }

    /// One candidate packet from a copy of `self` with `candidate`.
    fn code_candidate(
        &self,
        pcm: &[i16],
        frame_size: i32,
        max_data_bytes: i32,
        candidate: Candidate,
    ) -> Result<(Self, Vec<u8>), OpusError> {
        let mut encoder = self.clone();
        encoder.departures.candidate = candidate;
        encoder.silk_busted = false;
        let packet = encoder.encode_native(pcm, frame_size, max_data_bytes)?;
        if candidate.force_stereo {
            encoder.stream_channels = encoder.departures.decided_channels;
        }
        encoder.departures.candidate = Candidate::default();
        encoder.departures.departed = candidate.force_stereo
            || candidate.unshaped
            || candidate.cheap_nlsf
            || encoder.departures.narrowband_active;
        Ok((encoder, packet))
    }

    /// Keep the decoder mirror (if any) in step with a packet coded without
    /// ranking.
    pub(super) fn follow_mirror(&mut self, pcm: &[i16], packet: &[u8]) -> Result<(), OpusError> {
        self.departures.departed = false;
        let fs = self.fs;
        if let Some(mirror) = self.departures.mirror.as_mut() {
            if packet[0] >> 3 < 12 {
                mirror.advance(pcm, packet, fs)?;
            } else {
                mirror.skip(pcm, fs);
            }
        }
        Ok(())
    }

    /// `opus_encode` with the departures.
    pub(super) fn encode_ranked(
        &mut self,
        pcm: &[i16],
        frame_size: i32,
        max_data_bytes: i32,
    ) -> Result<Vec<u8>, OpusError> {
        let mirror = match self.departures.mirror.take() {
            Some(mirror) => *mirror,
            None => Mirror {
                decoder: crate::Decoder::new(
                    crate::SampleRate::from_hz(self.fs as u32).map_err(|_| OpusError::BadArg)?,
                    crate::Channels::Stereo,
                )
                .map_err(|_| OpusError::Internal)?,
                history: vec![0; (self.lookahead() * 2) as usize],
                hp_mem: [0; 4],
                stale: false,
            },
        };
        let result = self.encode_departures(pcm, frame_size, max_data_bytes, mirror);
        result.map(|(encoder, mirror, packet)| {
            *self = encoder;
            self.departures.mirror = Some(Box::new(mirror));
            packet
        })
    }

    fn encode_departures(
        &self,
        pcm: &[i16],
        frame_size: i32,
        max_data_bytes: i32,
        mirror: Mirror,
    ) -> Result<(Self, Mirror, Vec<u8>), OpusError> {
        let (main, packet) =
            self.code_candidate(pcm, frame_size, max_data_bytes, Candidate::default())?;
        let toc = packet[0];
        let config = toc >> 3;
        let silk_mono = config < 12 && main.departures.rate_mono;
        if config < 12
            && !main.departures.rate_mono
            && !main.departures.coded_to_mono
            && self.fs > 16000
            && self.departures.mid_only
        {
            return self.encode_mid_only(pcm, frame_size, max_data_bytes, mirror, main, packet);
        }
        if !silk_mono {
            let mut mirror = mirror;
            if config < 12 {
                mirror.advance(pcm, &packet, self.fs)?;
            } else {
                mirror.skip(pcm, self.fs);
            }
            return Ok((main, mirror, packet));
        }
        let regime = self.departures.narrowed
            && frame_size * 100 == self.fs
            && (self.departures.narrowband_active || config >= 4);
        if regime {
            return self.encode_narrowed(pcm, frame_size, max_data_bytes, &mirror);
        }
        let mut mono_mirror = mirror.clone();
        let mono_errors = mono_mirror.advance(pcm, &packet, self.fs)?;
        // Identical channels lose nothing to the downmix: libopus's mono
        // stream is their layout.
        let identical = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .all(|[left, right]| left == right);
        if !self.departures.ranking || identical {
            return Ok((main, mono_mirror, packet));
        }
        // Keep libopus's mono stream unless it misses 3 dB on a channel and a
        // stereo candidate is no worse on either channel: the full-width
        // stream. A candidate that does not fit the packet is none.
        let mono_misses =
            (0..2).any(|channel| mono_errors[channel] * 2 >= mono_errors[channel + 2]);
        if !mono_misses {
            return Ok((main, mono_mirror, packet));
        }
        let layouts = [Candidate {
            force_stereo: true,
            ..Candidate::default()
        }];
        let mut best: Option<(i128, Self, Mirror, Vec<u8>)> = None;
        for layout in layouts {
            let Some((encoder, stereo_packet)) = self
                .code_candidate(pcm, frame_size, max_data_bytes, layout)
                .ok()
                .filter(|(encoder, _)| !encoder.silk_busted)
            else {
                continue;
            };
            let mut stereo_mirror = mirror.clone();
            let errors = stereo_mirror.advance(pcm, &stereo_packet, self.fs)?;
            let total = errors[0] + errors[1];
            if (0..2).all(|channel| errors[channel] <= mono_errors[channel])
                && best.as_ref().is_none_or(|(previous, ..)| total < *previous)
            {
                best = Some((total, encoder, stereo_mirror, stereo_packet));
            }
        }
        if let Some((_, encoder, stereo_mirror, stereo_packet)) = best {
            return Ok((encoder, stereo_mirror, stereo_packet));
        }
        Ok((main, mono_mirror, packet))
    }

    /// The 24/48 kHz mid-only layout (see the module documentation): keep
    /// the mid-only packet where it reconstructs no worse on either channel,
    /// or where libopus's packet busts its budget and it does not.
    fn encode_mid_only(
        &self,
        pcm: &[i16],
        frame_size: i32,
        max_data_bytes: i32,
        mirror: Mirror,
        main: Self,
        packet: Vec<u8>,
    ) -> Result<(Self, Mirror, Vec<u8>), OpusError> {
        let mut libopus_mirror = mirror.clone();
        let errors = libopus_mirror.advance(pcm, &packet, self.fs)?;
        let mid = self
            .code_candidate(
                pcm,
                frame_size,
                max_data_bytes,
                Candidate {
                    mid_only: true,
                    ..Candidate::default()
                },
            )
            .ok()
            .filter(|(encoder, _)| !encoder.silk_busted);
        if let Some((encoder, mid_packet)) = mid {
            let mut mid_mirror = mirror;
            let mid_errors = mid_mirror.advance(pcm, &mid_packet, self.fs)?;
            if main.silk_busted || (0..2).all(|channel| mid_errors[channel] <= errors[channel]) {
                return Ok((encoder, mid_mirror, mid_packet));
            }
        }
        Ok((main, libopus_mirror, packet))
    }

    /// The narrowed regime (see the module documentation).
    fn encode_narrowed(
        &self,
        pcm: &[i16],
        frame_size: i32,
        max_data_bytes: i32,
        mirror: &Mirror,
    ) -> Result<(Self, Mirror, Vec<u8>), OpusError> {
        // On the input the encoder codes (after `dc_reject`).
        let departures = downmix_misses(&mirror.filtered(pcm, self.fs));
        // Every coded candidate: its slot (stay, switch), whether it may be
        // sent, whether it is libopus's own stream, and the coded packet.
        let mut coded: Vec<Entry> = Vec::new();
        for (slot, switch) in [false, true].into_iter().enumerate() {
            let mut base = self.clone();
            if switch {
                let mut other = base
                    .departures
                    .other
                    .take()
                    .map_or_else(|| Self::new_silk(self.fs), |core| *core);
                std::mem::swap(&mut base.silk, &mut other);
                base.silk.reset_for_rate_switch(&self.silk);
                base.departures.other = Some(Box::new(other));
                base.departures.narrowband_active = !base.departures.narrowband_active;
            }
            let narrowband = base.departures.narrowband_active;
            // (full width, unshaped) per candidate. Narrowband's mono stream
            // is coded only to keep that core current when it codes nothing
            // else; it is never sent.
            let candidates: &[(bool, bool)] = match (narrowband, departures) {
                (false, false) => &[(false, false)],
                (false, true) => &[(false, false), (false, true)],
                (true, false) => &[],
                (true, true) => &[(true, false), (true, true)],
            };
            let keep_current = [(false, false)];
            for (index, &(full_width, unshaped)) in
                candidates.iter().chain(&keep_current).enumerate()
            {
                let eligible = index < candidates.len();
                if !eligible && coded.iter().any(|entry| entry.slot == slot) {
                    break;
                }
                let candidate = Candidate {
                    force_stereo: full_width,
                    unshaped,
                    cheap_nlsf: narrowband,
                    mid_only: false,
                };
                let Ok((encoder, packet)) =
                    base.code_candidate(pcm, frame_size, max_data_bytes, candidate)
                else {
                    continue;
                };
                if full_width && encoder.silk_busted {
                    continue;
                }
                let mut candidate_mirror = mirror.clone();
                let errors = candidate_mirror.advance(pcm, &packet, self.fs)?;
                coded.push(Entry {
                    slot,
                    eligible,
                    libopus: eligible && !narrowband && !full_width && !unshaped,
                    errors,
                    coded: (encoder, candidate_mirror, packet, None),
                });
            }
        }
        // At 24/48 kHz (resampled input) a departure is sent only for
        // channels within 10 dB of each other and only where it gains at
        // least 0.2 dB on both over libopus's own stream: elsewhere (unequal
        // levels, noise-like stereo) its per-packet gains there turn into
        // losses over the stream.
        let reference = (self.fs > 16000)
            .then(|| {
                coded
                    .iter()
                    .find(|entry| entry.libopus)
                    .map(|entry| entry.errors)
            })
            .flatten();
        let levels_apart = coded.first().is_some_and(|entry| {
            let [_, _, left, right] = entry.errors;
            left > right * 10 || right > left * 10
        });
        // Best candidate per rate; ineligible candidates (`None` errors)
        // only keep that rate's core current.
        let mut best: Vec<Option<Coded>> = vec![None, None];
        for entry in coded {
            let allowed = entry.libopus
                || reference.is_none_or(|reference| {
                    !levels_apart
                        && (0..2)
                            .all(|channel| entry.errors[channel] * 20 <= reference[channel] * 19)
                });
            let error = (entry.eligible && allowed).then_some(entry.errors[0] + entry.errors[1]);
            let better = match (&best[entry.slot], error) {
                (Some((_, _, _, Some(previous))), Some(error)) => error < *previous,
                (Some(_), None) => false,
                _ => true,
            };
            if better {
                let (encoder, candidate_mirror, packet, _) = entry.coded;
                best[entry.slot] = Some((encoder, candidate_mirror, packet, error));
            }
        }
        let switch = best.pop().flatten().ok_or(OpusError::Internal)?;
        let stay = best.pop().flatten().ok_or(OpusError::Internal)?;
        let (mut winner, loser) = match (stay.3, switch.3) {
            (Some(a), Some(b)) if b < a => (switch, stay),
            (None, Some(_)) => (switch, stay),
            _ => (stay, switch),
        };
        // The other rate's core keeps its analysis of this packet.
        winner.0.departures.other = Some(Box::new(loser.0.silk));
        Ok((winner.0, winner.1, winner.2))
    }
}
