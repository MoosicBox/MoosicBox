//! Helpers shared by the integration tests.

use std::path::Path;

/// Writes a WAV file of `seconds` of stereo 16-bit audio at 44.1 kHz: a sweep
/// from 200 Hz up to 2.2 kHz every 10 seconds on the left, a steady tone on
/// the right.
///
/// # Panics
///
/// * If the file can't be written
pub fn write_sweep_wav(path: &Path, seconds: u32) {
    let rate = 44_100u32;
    let frames = seconds * rate;
    let mut wav = Vec::with_capacity(44 + frames as usize * 4);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + frames * 4).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(frames * 4).to_le_bytes());
    for frame in 0..frames {
        let t = f64::from(frame) / f64::from(rate);
        let sweep = t % 10.0;
        let phase = 2.0 * std::f64::consts::PI * (200.0 * t + 100.0 * sweep * sweep);
        #[allow(clippy::cast_possible_truncation)]
        let left = (0.4 * phase.sin() * 32_767.0) as i16;
        #[allow(clippy::cast_possible_truncation)]
        let right = (0.3 * (2.0 * std::f64::consts::PI * 330.0 * t).sin() * 32_767.0) as i16;
        wav.extend_from_slice(&left.to_le_bytes());
        wav.extend_from_slice(&right.to_le_bytes());
    }
    std::fs::write(path, wav).unwrap();
}
