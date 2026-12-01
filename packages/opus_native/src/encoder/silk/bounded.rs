//! Bounded stereo native-RD search with transactional scoring.
#[cfg(test)]
use super::encode_parameters;
use super::{
    BTreeMap, BTreeSet, Bandwidth, FrameParameters, Model, PacketCandidate, PrefixCandidateScorer,
    QuantizerInput, RangeEncoder, Result, SharedQuantizedFrame, SilkDecoder, SilkEncoder,
    encode_header, encode_parameters_gains, encode_pulses, gains, quantize_levels,
    quantize_scheduled,
};

use std::rc::Rc;

type ProgramVariants = Vec<(SharedQuantizedFrame, Rc<super::SilkProgram>)>;
type Choice = [(i32, u32, bool); 2];

struct Search<'a> {
    encoder: &'a SilkEncoder,
    inputs: &'a [Vec<i32>],
    models: &'a [Model],
    /// Per-subframe gain offsets per channel (libopus `process_gains_FIX.c`),
    /// planned only for a real energy step inside the frame.
    plans: &'a [Option<Vec<i32>>],
    incoming: &'a RangeEncoder,
    scorer: &'a mut dyn PrefixCandidateScorer,
    shared_cache: &'a mut super::QuantizerCache,
    model_ids: [usize; 2],
    quantized: BTreeMap<(usize, i32, u32, bool), SharedQuantizedFrame>,
    pulse_programs: BTreeMap<(usize, i32, u32, bool), Rc<super::SilkProgram>>,
    // At fixed channel and gain, pressure and shaping affect the entropy
    // program only through the quantized pulses. Keep one program per distinct
    // pulse sequence instead of rebuilding it under each equivalent choice.
    unique_programs: BTreeMap<(usize, i32), ProgramVariants>,
    left_prefixes: BTreeMap<(i32, u32, bool), (RangeEncoder, bool)>,
    visited: BTreeSet<Choice>,
    legal: Vec<(i128, Choice)>,
    feasibility: Vec<(u64, i128, Choice)>,
    best: Option<PacketCandidate>,
    callbacks: usize,
    #[cfg(test)]
    phases: [u128; 4],
    winner: Option<Choice>,
}

impl Search<'_> {
    fn anchor(&self, feasibility: bool) -> Choice {
        if feasibility && let Some(entry) = self.feasibility.first() {
            return entry.2;
        }
        self.legal.first().map_or_else(
            || {
                self.feasibility
                    .first()
                    .map_or([(32, 6, false); 2], |entry| entry.2)
            },
            |entry| entry.1,
        )
    }

    /// Decoded per-subframe indices and delta symbols of `channel` at base
    /// gain `index`, when its gains are planned.
    fn schedule(&self, channel: usize, index: i32) -> Option<(Vec<i32>, Vec<usize>)> {
        self.plans[channel]
            .as_ref()
            .map(|offsets| gains::code(index, offsets, self.encoder.previous_index[channel]))
    }

    fn frames(&mut self, choice: Choice) -> Vec<SharedQuantizedFrame> {
        let config = self.encoder.config;
        let mut frames = Vec::new();
        for (channel, &(index, pressure, unshaped)) in choice.iter().enumerate() {
            let key = (channel, index, pressure, unshaped);
            let shared_key = (self.model_ids[channel], index, pressure, unshaped);
            let schedule = self.schedule(channel, index);
            let frame = self.quantized.entry(key).or_insert_with(|| {
                let reuse = true;
                #[cfg(test)]
                let reuse = reuse && !super::REFERENCE_PAIRS.get();
                if reuse && let Some(frame) = self.shared_cache.bounded_frames.get(&shared_key) {
                    return frame.clone();
                }
                let context = QuantizerInput {
                    input: &self.inputs[channel],
                    lpc: &self.models[channel].lpc,
                    history: &self.encoder.history[channel],
                    old_gain: self.encoder.gain[channel],
                    gain: SilkDecoder::dequantize_gain(
                        schedule.as_ref().map_or(index, |(decoded, _)| decoded[0]),
                    ),
                    pitch: None,
                    previous_pcm: &self.encoder.pcm_history[channel],
                    rate: 16000,
                    bitrate: config.bitrate / 2,
                    rate_pressure: pressure.min(12),
                    optimize_pulse_cost: true,
                    unshaped,
                    high_offset: false,
                };
                let frame = std::sync::Arc::new(match &schedule {
                    Some((decoded, _)) => {
                        let switches: Vec<(usize, i32)> = decoded
                            .iter()
                            .enumerate()
                            .skip(1)
                            .map(|(k, &index)| (k * 80, SilkDecoder::dequantize_gain(index)))
                            .collect();
                        quantize_scheduled(context, pressure == 13, &switches)
                    }
                    None => quantize_levels(context, pressure == 13),
                });
                self.shared_cache
                    .bounded_frames
                    .insert(shared_key, frame.clone());
                frame
            });
            frames.push(frame.clone());
        }
        frames
    }

    #[allow(clippy::too_many_lines)] // Ordered exact proposal, feasibility, replay and scorer phases.
    fn evaluate(&mut self, mut choice: Choice) -> Result<()> {
        for entry in &mut choice {
            entry.0 = entry.0.clamp(0, 63);
            entry.1 = entry.1.min(13);
        }
        if self.visited.len() >= 960 || !self.visited.insert(choice) {
            return Ok(());
        }
        let config = self.encoder.config;
        #[cfg(test)]
        let phase = std::time::Instant::now();
        let frames = self.frames(choice);
        #[cfg(test)]
        {
            self.phases[0] += phase.elapsed().as_nanos();
        }

        let programs: Vec<_> = choice
            .iter()
            .enumerate()
            .map(|(channel, &key)| {
                let key = (channel, key.0, key.1, key.2);
                if let Some(program) = self.pulse_programs.get(&key) {
                    return Ok(program.clone());
                }
                let schedule = self.schedule(channel, choice[channel].0);
                let bucket = self.unique_programs.entry((channel, key.1)).or_default();
                if let Some((_, program)) = bucket
                    .iter()
                    .find(|(frame, _)| frame.0 == frames[channel].0)
                {
                    self.pulse_programs.insert(key, program.clone());
                    return Ok(program.clone());
                }
                let mut program = super::SilkProgram::default();
                encode_parameters_gains(
                    &mut program,
                    FrameParameters {
                        model: &self.models[channel],
                        gain: schedule
                            .as_ref()
                            .map_or(choice[channel].0, |(decoded, _)| decoded[0]),
                        previous_gain: self.encoder.previous_index[channel],
                        long: config.frame_size == 320,
                        bandwidth: Bandwidth::Wideband,
                        pitch: None,
                        rate: 16000,
                    },
                    schedule
                        .as_ref()
                        .map_or(&[4; 3][..], |(_, symbols)| symbols.as_slice()),
                    false,
                )?;
                encode_pulses(&mut program, &frames[channel].0, false)?;
                let program = Rc::new(program);
                bucket.push((frames[channel].clone(), program.clone()));
                self.pulse_programs.insert(key, program.clone());
                Ok(program)
            })
            .collect::<Result<Vec<_>>>()?;
        let direct = false;
        #[cfg(test)]
        let direct = direct || super::REFERENCE_PAIRS.get();
        let encode = |coder: &mut RangeEncoder| -> Result<()> {
            encode_header(coder, 2)?;
            #[allow(unused_variables)]
            // Channel identity is needed only by direct-path differential tests.
            for (channel, program) in programs.iter().enumerate() {
                #[cfg(test)]
                if direct {
                    encode_parameters(
                        coder,
                        FrameParameters {
                            model: &self.models[channel],
                            gain: choice[channel].0,
                            previous_gain: self.encoder.previous_index[channel],
                            long: config.frame_size == 320,
                            bandwidth: Bandwidth::Wideband,
                            pitch: None,
                            rate: 16000,
                        },
                    )?;
                    encode_pulses(coder, &frames[channel].0, false)?;
                    continue;
                }
                program.replay(coder)?;
            }
            Ok(())
        };
        let budget = (config.bitrate as usize * config.frame_size / 128_000).saturating_sub(1) * 8;
        #[cfg(test)]
        let phase = std::time::Instant::now();
        let (coder, valid) = if direct || self.incoming.storage() > 1275 {
            let mut coder = self.incoming.clone();
            let valid = encode(&mut coder).is_ok();
            (coder, valid)
        } else {
            // The incoming state is fixed for this search. Many proposals change
            // only the right channel; resume from the exact left-channel state.
            let (prefix, left_valid) = self.left_prefixes.entry(choice[0]).or_insert_with(|| {
                let mut coder = self.incoming.clone();
                let valid =
                    encode_header(&mut coder, 2).is_ok() && programs[0].replay(&mut coder).is_ok();
                (coder, valid)
            });
            let mut coder = prefix.clone();
            let valid = *left_valid && programs[1].replay(&mut coder).is_ok();
            (coder, valid)
        };
        #[cfg(test)]
        {
            self.phases[1] += phase.elapsed().as_nanos();
        }
        let bits = coder.tell().saturating_sub(self.incoming.tell());
        // Legal candidates use the decoded score. Only compute the input-domain
        // error for an infeasible candidate (or the diagnostic proposal pool).
        let raw = || -> i128 {
            self.inputs
                .iter()
                .zip(&frames)
                .map(|(input, frame)| {
                    input
                        .iter()
                        .zip(&frame.2)
                        .map(|(&x, &y)| (i128::from(x) - i128::from(y)).pow(2))
                        .sum::<i128>()
                })
                .sum()
        };
        if !valid || bits as usize > budget {
            let excess = if valid {
                bits.saturating_sub(budget as u64)
            } else {
                u64::MAX
            };
            // Error only breaks ties after excess bits. A strictly worse
            // excess cannot survive truncation regardless of reconstruction.
            if self
                .feasibility
                .get(1)
                .is_some_and(|entry| excess > entry.0)
            {
                return Ok(());
            }
            self.feasibility.push((excess, raw(), choice));
            self.feasibility.sort_unstable();
            self.feasibility.truncate(2);
            return Ok(());
        }
        #[cfg(test)]
        let phase = std::time::Instant::now();
        let replay = super::replay::encode(encode)?;
        #[cfg(test)]
        {
            self.phases[2] += phase.elapsed().as_nanos();
        }
        #[cfg(test)]
        let phase = std::time::Instant::now();
        let score = self.scorer.score(config, &replay)?;
        #[cfg(test)]
        {
            self.phases[3] += phase.elapsed().as_nanos();
        }
        self.callbacks += 1;
        self.legal.push((score, choice));
        self.legal.sort_unstable();
        self.legal.truncate(4);
        if self.best.as_ref().is_none_or(|old| score < old.distortion) {
            self.winner = Some(choice);
            self.best = Some(PacketCandidate {
                distortion: score,
                payload: Vec::new(),
                prefix: Some(coder),
                // The decoder continues from each channel's last subframe gain.
                indices: (0..2)
                    .map(|c| {
                        self.schedule(c, choice[c].0)
                            .map_or(choice[c].0, |(decoded, _)| decoded[decoded.len() - 1])
                    })
                    .collect(),
                gains: (0..2)
                    .map(|c| {
                        SilkDecoder::dequantize_gain(
                            self.schedule(c, choice[c].0)
                                .map_or(choice[c].0, |(decoded, _)| decoded[decoded.len() - 1]),
                        )
                    })
                    .collect(),
                quantized: frames,
            });
        }
        Ok(())
    }

    // Drive a common log-gain correction with actual range-coded bit usage.
    // Preserve the channel energy ratio rather than searching a gain-pair grid.
    fn rate_control(&mut self) -> Result<()> {
        let centers: [i32; 2] = std::array::from_fn(|c| {
            let x = &self.inputs[c];
            let energy = x.iter().map(|&v| i64::from(v).pow(2)).sum::<i64>() / x.len() as i64;
            (0..64)
                .min_by_key(|&i| {
                    let g = i64::from(SilkDecoder::dequantize_gain(i));
                    (((g * g) >> 32) - energy).abs()
                })
                .unwrap()
        });
        for &pressure in if self.encoder.config.frame_size == 160 {
            &[2, 4, 8][..]
        } else {
            &[3, 5][..]
        } {
            let (mut lo, mut hi) = (-centers[0].max(centers[1]), 63 - centers[0].min(centers[1]));
            while lo <= hi {
                let offset = lo + (hi - lo) / 2;
                let choice = centers.map(|g| ((g + offset).clamp(0, 63), pressure, true));
                let before = self.callbacks;
                self.evaluate(choice)?;
                if self.callbacks > before {
                    hi = offset - 1;
                } else {
                    lo = offset + 1;
                }
            }
        }
        let mute = [(0, 13, false); 2];
        self.evaluate(mute)?;
        // A mute winner can indicate that the gain-only loop skipped sparse,
        // affordable excitation. Compare high pulse penalties at independently
        // scaled gains before committing to a near-silent reconstruction.
        if self.winner == Some(mute) && centers != [0, 0] {
            for pressure in [10, 11, 12] {
                for offset in [-32, -24, -16, -8, 0] {
                    for unshaped in [false, true] {
                        self.evaluate(std::array::from_fn(|c| {
                            ((centers[c] + offset).clamp(0, 63), pressure, unshaped)
                        }))?;
                    }
                }
            }
        }
        Ok(())
    }

    fn seeds(&mut self) -> Result<()> {
        let rms: Vec<_> = self
            .inputs
            .iter()
            .map(|input| {
                let energy =
                    input.iter().map(|&x| i128::from(x).pow(2)).sum::<i128>() / input.len() as i128;
                (0..64)
                    .min_by_key(|&index| {
                        let gain = i128::from(SilkDecoder::dequantize_gain(index));
                        (gain * gain / (1_i128 << 32) - energy).abs()
                    })
                    .unwrap_or(32)
            })
            .collect();
        // With Q14 excitation and Q16 synthesis gain, unit excitation RMS
        // requires gain = PCM_RMS * 65536. Half-unit excitation requires
        // twice that gain. Project both scales onto the actual gain table,
        // rather than adding a fixture-specific gain-index offset.
        let doubled: Vec<_> = rms
            .iter()
            .map(|&index| {
                let target = i64::from(SilkDecoder::dequantize_gain(index)) * 2;
                (0..64)
                    .min_by_key(|&i| (i64::from(SilkDecoder::dequantize_gain(i)) - target).abs())
                    .unwrap_or(63)
            })
            .collect();
        for left in [rms[0], doubled[0]] {
            for right in [rms[1], doubled[1]] {
                // Cover the pulse penalty's 12-bit exponent range in quarters.
                for pressure in [0, 4, 8, 12] {
                    for left_shape in [false, true] {
                        for right_shape in [false, true] {
                            self.evaluate([
                                (left, pressure, left_shape),
                                (right, pressure, right_shape),
                            ])?;
                        }
                    }
                }
            }
        }
        for pressure in [0, 4, 8, 12] {
            for left_shape in [false, true] {
                for right_shape in [false, true] {
                    self.evaluate([
                        (self.encoder.previous_index[0], pressure, left_shape),
                        (self.encoder.previous_index[1], pressure, right_shape),
                    ])?;
                }
            }
        }
        #[cfg(test)]
        eprintln!(
            "SILK_BOUNDED_SEEDS rms={rms:?} doubled={doubled:?} previous={:?}",
            self.encoder.previous_index
        );
        // Zero symbols minimize pulse syntax, but mandatory offset excitation
        // still needs decoder-matched synthesis at each proposed gain.
        // Probe both ends of the legal gain lattice and both signal-derived
        // scales. Offset-only reconstruction is gain-dependent even at zero.
        for gain in [0, rms[0], doubled[0], 63] {
            for side_gain in [0, rms[1], doubled[1], 63] {
                for unshaped in [false, true] {
                    self.evaluate([(gain, 13, unshaped), (side_gain, 13, unshaped)])?;
                }
            }
        }
        Ok(())
    }

    fn beam(&self) -> Vec<Choice> {
        let mut beam: Vec<_> = self
            .legal
            .iter()
            .take(2)
            .map(|entry| entry.1)
            .chain(self.feasibility.iter().map(|entry| entry.2))
            .chain(self.legal.iter().skip(2).map(|entry| entry.1))
            .take(4)
            .collect();
        beam.dedup();
        if beam.is_empty() {
            beam.push(self.anchor(false));
        }
        beam
    }

    fn refine(&mut self) -> Result<()> {
        // Refresh the four-state beam between channels so right-channel
        // trials include left-channel improvements. Both shaping choices are
        // tested for every gain/penalty neighbor: 2*4*9*5*2 = 720 proposals.
        for channel in 0..2 {
            for anchor in self.beam() {
                for gain in [-8, -4, -2, -1, 0, 1, 2, 4, 8] {
                    for pressure in [-2_i32, -1, 0, 1, 2] {
                        for unshaped in [false, true] {
                            let mut choice = anchor;
                            choice[channel] = (
                                anchor[channel].0 + gain,
                                (anchor[channel].1.min(12) as i32 + pressure).clamp(0, 12) as u32,
                                unshaped,
                            );
                            self.evaluate(choice)?;
                        }
                    }
                }
            }
        }
        // 4 states * 4 * 4 * 2 = 128 joint proposals.
        for anchor in self.beam() {
            for left in [-8, -2, 2, 8] {
                for right in [-8, -2, 2, 8] {
                    for pressure in [-2_i32, 2] {
                        self.evaluate([
                            (
                                anchor[0].0 + left,
                                (anchor[0].1.min(12) as i32 + pressure).clamp(0, 12) as u32,
                                anchor[0].2,
                            ),
                            (
                                anchor[1].0 + right,
                                (anchor[1].1.min(12) as i32 + pressure).clamp(0, 12) as u32,
                                anchor[1].2,
                            ),
                        ])?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl SilkEncoder {
    #[allow(clippy::too_many_lines)] // Same-state reference instrumentation surrounds the fixed production search.
    pub(super) fn bounded_stereo_search(
        &self,
        inputs: &[Vec<i32>],
        models: &[Model],
        plans: &[Option<Vec<i32>>],
        incoming: &RangeEncoder,
        scorer: &mut dyn PrefixCandidateScorer,
        shared_cache: &mut super::QuantizerCache,
    ) -> Result<Option<PacketCandidate>> {
        #[cfg(test)]
        let started = std::time::Instant::now();
        let model_ids = std::array::from_fn(|channel| {
            shared_cache.model_id(channel, &models[channel].lpc, None)
        });
        let mut search = Search {
            encoder: self,
            inputs,
            models,
            plans,
            incoming,
            scorer,
            shared_cache,
            model_ids,
            quantized: BTreeMap::new(),
            pulse_programs: BTreeMap::new(),
            unique_programs: BTreeMap::new(),
            left_prefixes: BTreeMap::new(),
            visited: BTreeSet::new(),
            legal: Vec::new(),
            feasibility: Vec::new(),
            best: None,
            callbacks: 0,
            #[cfg(test)]
            phases: [0; 4],
            winner: None,
        };
        if self.prefix_search == super::PrefixSearch::History {
            // The incoming gain indices follow the committed quantized predictor.
            // Test a few correlated steps, not an independent mid/side grid.
            for (delta, pressure) in [(0, 4), (-4, 8), (4, 4), (8, 2), (-8, 10)] {
                search.evaluate(
                    self.previous_index
                        .map(|g| ((g + delta).clamp(0, 63), pressure, true)),
                )?;
            }
            search.rate_control()?;
        } else if self.prefix_search == super::PrefixSearch::Rate || self.config.frame_size == 320 {
            search.rate_control()?;
            if search.best.is_none() {
                return Err(crate::Error::Unsupported(
                    "no legal rate-controlled stereo prefix".into(),
                ));
            }
        } else if self.prefix_search == super::PrefixSearch::QuietRefine {
            search.rate_control()?;
            for channel in 0..2 {
                let anchor = search.anchor(false);
                for gain in [-4, 0, 4] {
                    for pressure in [0, 2, 4] {
                        for unshaped in [false, true] {
                            let mut trial = anchor;
                            trial[channel] =
                                ((anchor[channel].0 + gain).clamp(0, 63), pressure, unshaped);
                            search.evaluate(trial)?;
                        }
                    }
                }
            }
        } else {
            search.seeds()?;
            search.refine()?;
        }
        #[cfg(test)]
        eprintln!(
            "SILK_BOUNDED trials={} quantizations={} callbacks={} fallback={} elapsed_us={}",
            search.visited.len(),
            search.quantized.len(),
            search.callbacks,
            search.best.is_none(),
            started.elapsed().as_micros()
        );
        #[cfg(test)]
        eprintln!(
            "SILK_BOUNDED_PHASE quantize_ns={} shared_entropy_ns={} replay_ns={} callback_ns={}",
            search.phases[0], search.phases[1], search.phases[2], search.phases[3]
        );
        #[cfg(test)]
        eprintln!(
            "SILK_BOUNDED_WIN score={:?} choice={:?}",
            search.best.as_ref().map(|entry| entry.distortion),
            search.winner
        );
        Ok(search.best)
    }
}
