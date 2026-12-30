//! Transient pre-noise processing (clause E.2.7): the noise that a transform spreads ahead of
//! an attack is written over with audio from before it.

use std::f64::consts::PI;

use crate::transform::BLOCK;

/// The fade from the decoded audio to the copy, and the one back (`TC1` and `TC2`).
const FADE_IN: i32 = 256;
const FADE_OUT: i32 = 128;
/// How far back a copy can come from.
const HISTORY: usize = 768;

/// A stretch of audio to write over.
#[derive(Debug, Clone, Copy)]
struct Correction {
    /// Where it starts, and where the transient is, from the start of the syncframe.
    start: i32,
    end: i32,
    /// How far back the copy comes from. This is always more than the noise is long, so a
    /// correction can go on into the next syncframe.
    delay: usize,
}

/// One channel's corrections, from syncframe to syncframe.
#[derive(Debug, Clone)]
pub struct Prenoise {
    /// The last audio, as it was decoded.
    history: [f32; HISTORY],
    pending: Vec<Correction>,
}

impl Prenoise {
    pub const fn new() -> Self {
        Self {
            history: [0.0; HISTORY],
            pending: vec![],
        }
    }

    /// Adds a correction of the noise before the transient `location` samples from the start
    /// of the next audio.
    #[allow(clippy::cast_sign_loss)] // both terms of the delay are more than the length
    pub fn push(&mut self, location: u16, length: u8) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // 256
        const LENGTH: i32 = BLOCK as i32;
        let (location, length) = (i32::from(location), i32::from(length));
        // The noise starts with the block before the one the transient is in.
        let noise = location - (location / LENGTH - 1) * LENGTH;
        self.pending.push(Correction {
            // What was handed out already stays as it is.
            start: (location - noise - length - FADE_IN).max(0),
            end: location,
            delay: (FADE_IN + noise - length) as usize,
        });
    }

    /// Corrects the audio that follows the last.
    #[allow(clippy::cast_possible_truncation)] // to the audio's precision
    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)] // short and positive lengths
    pub fn apply(&mut self, audio: &mut [f32]) {
        let decoded = [&self.history[..], &*audio].concat();
        let length = audio.len() as i32;
        self.pending.retain_mut(|correction| {
            let Correction { start, end, delay } = *correction;
            // Too little time for the fades, where the start was cut off.
            if end - start < FADE_IN + FADE_OUT {
                return false;
            }
            for at in start.max(0)..end.min(length) {
                let share = fade(at - start, FADE_IN).min(fade(end - 1 - at, FADE_OUT));
                let at = at as usize;
                let copy = f64::from(decoded[HISTORY + at - delay]);
                let original = f64::from(decoded[HISTORY + at]);
                audio[at] = (copy - original).mul_add(share, original) as f32;
            }
            correction.start -= length;
            correction.end -= length;
            correction.end > 0
        });
        self.history
            .copy_from_slice(&decoded[decoded.len() - HISTORY..]);
    }
}

/// The rising half of a Hann window of `2 * length` samples, and 1 after it.
fn fade(at: i32, length: i32) -> f64 {
    let phase = (f64::from(at) + 0.5) / f64::from(length);
    0.5f64.mul_add(-(PI * phase.min(1.0)).cos(), 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone, with noise in the half block before `transient`, and an attack there.
    fn audio(length: usize, transient: usize) -> (Vec<f32>, Vec<f32>) {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let clean: Vec<f32> = (0..length)
            .map(|n| {
                // 64 samples fit into every delay below.
                let tone = (n as f64 * PI / 32.0).sin() * 0.25;
                if n >= transient { 0.9 } else { tone as f32 }
            })
            .collect();
        let mut noisy = clean.clone();
        for sample in &mut noisy[transient - 300..transient - 130] {
            *sample += 0.1;
        }
        (clean, noisy)
    }

    #[test]
    fn noise_is_written_over_with_earlier_audio() {
        // The noise is 256 + 88 samples long, and the copy comes from 512 before.
        let transient = 256 * 9 + 88;
        for frame in [256, 512, 768, 1_536] {
            let (clean, noisy) = audio(256 * 12, transient);
            let mut prenoise = Prenoise::new();
            let mut heard = vec![];
            // Far enough ahead, where a syncframe of any length starts.
            let told = 1_536;
            for (index, audio) in noisy.chunks(frame).enumerate() {
                if index * frame == told {
                    prenoise.push(u16::try_from(transient - told).unwrap(), 88);
                }
                let mut audio = audio.to_vec();
                prenoise.apply(&mut audio);
                heard.extend(audio);
            }
            assert!(prenoise.pending.is_empty());
            for (n, (heard, clean)) in heard.iter().zip(&clean).enumerate() {
                assert!((heard - clean).abs() < 1e-6, "{frame}: {n}: {heard}");
            }
        }
    }

    #[test]
    fn corrections_that_come_too_late_are_cut_or_left_out() {
        for location in 0..=1_023 * 4 {
            let mut prenoise = Prenoise::new();
            prenoise.push(location, 255);
            prenoise.push(location, 0);
            for _ in 0..4 {
                let mut audio = [0.5; 1_536];
                prenoise.apply(&mut audio);
                assert!(audio.iter().all(|x| (0.0..=0.5).contains(x)));
            }
            assert!(prenoise.pending.is_empty());
        }
        let mut prenoise = Prenoise::new();
        prenoise.push(300, 0);
        let mut audio = [0.5; 512];
        prenoise.apply(&mut audio);
        assert!(audio.iter().all(|x| (x - 0.5).abs() <= 0.0));
    }
}
