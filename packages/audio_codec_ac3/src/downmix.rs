//! Mixing to fewer channels with the levels the stream asks for (clause 6.8).

use moosicbox_audio_pipeline::models::ChannelLayout;

use crate::{
    header::{Ac3Header, MixLevels},
    speakers::Speaker,
    syncframe::{AUDIBLE, LFE},
};

/// What the decoder mixes a programme down to. The LFE channel is left out, unless an E-AC-3
/// stream gives it a level (clause E.2.9).
///
/// The levels are the ones the programme's maker chose for its centre and surround channels,
/// which is what a decoder's own down-mix has over a later one. They are lowered together as
/// far as needed for full-scale channels, not counting the LFE, to add up to full scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Downmix {
    /// Plain stereo (Lo/Ro).
    Stereo,
    /// Stereo that a surround matrix decoder can expand again (Lt/Rt).
    MatrixStereo,
    /// One channel.
    Mono,
}

impl Downmix {
    /// The layout of the mix.
    #[must_use]
    pub const fn layout(self) -> ChannelLayout {
        match self {
            Self::Stereo | Self::MatrixStereo => ChannelLayout::Stereo,
            Self::Mono => ChannelLayout::Mono,
        }
    }
}

/// How much of every coded channel goes to every channel of the output.
#[derive(Debug, Clone, PartialEq)]
pub struct Matrix {
    pub rows: Vec<[f64; AUDIBLE]>,
}

impl Matrix {
    /// The levels of `downmix` for streams like `header`.
    pub fn new(header: &Ac3Header, downmix: Downmix) -> Self {
        const HALF_POWER: f64 = 0.707;
        let MixLevels { center, surround } = match downmix {
            Downmix::MatrixStereo => header.matrix_levels,
            _ => MixLevels {
                center: header.center_mix_level,
                surround: header.surround_mix_level,
            },
        };
        let mut left = [0.0; AUDIBLE];
        let mut right = [0.0; AUDIBLE];
        let alone = header.full_bandwidth() == 1;
        for (channel, speaker) in header.coded_speakers().into_iter().enumerate() {
            let Some(speaker) = speaker.filter(|_| channel != LFE) else {
                continue;
            };
            (left[channel], right[channel]) = match (speaker, downmix) {
                (Speaker::Left, _) => (1.0, 0.0),
                (Speaker::Right, _) => (0.0, 1.0),
                // A programme in mono is as loud from two speakers as from one.
                (Speaker::Center, _) if alone => (HALF_POWER, HALF_POWER),
                (Speaker::Center, _) => (center, center),
                // The surrounds of a matrix are out of phase.
                (_, Downmix::MatrixStereo) => (-surround, surround),
                (Speaker::LeftSurround, _) => (surround, 0.0),
                (Speaker::RightSurround, _) => (0.0, surround),
                _ => (HALF_POWER * surround, HALF_POWER * surround),
            };
        }
        let mut rows = if downmix == Downmix::Mono {
            let sum = std::array::from_fn(|channel| left[channel] + right[channel]);
            vec![sum]
        } else {
            vec![left, right]
        };
        let total = |row: &[f64; AUDIBLE]| row.iter().map(|level| level.abs()).sum::<f64>();
        let loudest = rows.iter().map(total).fold(1.0, f64::max);
        if let Some(level) = header.lfe_mix_level.filter(|_| header.lfe) {
            for row in &mut rows {
                row[LFE] = if downmix == Downmix::Mono {
                    2.0 * level
                } else {
                    level
                };
            }
        }
        for level in rows.iter_mut().flatten() {
            *level /= loudest;
        }
        Self { rows }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// A header with `coding_mode` and the codes of its mix levels.
    fn header(coding_mode: u8, center: u8, surround: u8) -> Ac3Header {
        let mut bits = String::from("01000000"); // bsid, bsmod
        write!(bits, "{coding_mode:03b}").unwrap();
        if coding_mode & 1 == 1 && coding_mode != 1 {
            write!(bits, "{center:02b}").unwrap();
        }
        if coding_mode & 4 != 0 {
            write!(bits, "{surround:02b}").unwrap();
        }
        if coding_mode == 2 {
            bits += "00";
        }
        let mut data = vec![0x0b, 0x77, 0, 0, 0];
        bits += &"0".repeat(80 - bits.len());
        data.extend(
            bits.as_bytes()
                .chunks(8)
                .map(|byte| byte.iter().fold(0, |byte, bit| byte << 1 | (bit - b'0'))),
        );
        Ac3Header::parse(&data).unwrap()
    }

    #[track_caller]
    fn assert_rows(header: &Ac3Header, downmix: Downmix, expected: &[&[f64]]) {
        let matrix = Matrix::new(header, downmix);
        assert_eq!(matrix.rows.len(), expected.len());
        for (row, expected) in matrix.rows.iter().zip(expected) {
            for (channel, level) in row.iter().enumerate() {
                let expected = expected.get(channel).copied().unwrap_or(0.0);
                assert!((level - expected).abs() < 1e-3, "{row:?}, not {expected:?}");
            }
        }
    }

    #[test]
    fn surround_folds_with_the_streams_levels() {
        // L C R Ls Rs, -3 dB for both: the standard's table 6.31.
        let loud = header(7, 0, 0);
        assert_rows(
            &loud,
            Downmix::Stereo,
            &[
                &[0.414, 0.293, 0.0, 0.293, 0.0],
                &[0.0, 0.293, 0.414, 0.0, 0.293],
            ],
        );
        // Its table 6.32.
        assert_rows(
            &loud,
            Downmix::MatrixStereo,
            &[
                &[0.3204, 0.2265, 0.0, -0.2265, -0.2265],
                &[0.0, 0.2265, 0.3204, 0.2265, 0.2265],
            ],
        );
        // -6 dB and nothing.
        assert_rows(
            &header(7, 2, 2),
            Downmix::Stereo,
            &[&[2.0 / 3.0, 1.0 / 3.0], &[0.0, 1.0 / 3.0, 2.0 / 3.0]],
        );
        // The reserved codes are the middle ones.
        assert_eq!(
            Matrix::new(&header(7, 3, 3), Downmix::Stereo),
            Matrix::new(&header(7, 1, 1), Downmix::Stereo)
        );
        // M = L + 2 clev C + R + slev Ls + slev Rs
        let total = [1.0, 1.19, 1.0, 0.5, 0.5].iter().sum::<f64>();
        assert_rows(
            &header(7, 1, 1),
            Downmix::Mono,
            &[&[1.0, 1.19, 1.0, 0.5, 0.5].map(|level: f64| level / total)],
        );
    }

    #[test]
    fn other_modes_fold_what_they_have() {
        // 2/1: one surround in both, 3 dB lower.
        let total = 1.3535;
        assert_rows(
            &header(4, 0, 1),
            Downmix::Stereo,
            &[
                &[1.0 / total, 0.0, 0.3535 / total],
                &[0.0, 1.0 / total, 0.3535 / total],
            ],
        );
        assert_rows(&header(2, 0, 0), Downmix::Stereo, &[&[1.0], &[0.0, 1.0]]);
        assert_rows(&header(2, 0, 0), Downmix::Mono, &[&[0.5, 0.5]]);
        assert_rows(&header(0, 0, 0), Downmix::Mono, &[&[0.5, 0.5]]);
        assert_rows(&header(1, 0, 0), Downmix::Stereo, &[&[0.707], &[0.707]]);
        assert_rows(&header(1, 0, 0), Downmix::Mono, &[&[1.0]]);
    }

    #[test]
    fn enhanced_streams_have_more_levels() {
        let mut header = header(7, 0, 0);
        header.lfe = true;
        header.matrix_levels = MixLevels {
            center: 0.5,
            surround: 0.0,
        };
        header.lfe_mix_level = Some(0.6);
        let total = 1.5;
        assert_rows(
            &header,
            Downmix::MatrixStereo,
            &[
                &[1.0 / total, 0.5 / total, 0.0, 0.0, 0.0, 0.6 / total],
                &[0.0, 0.5 / total, 1.0 / total, 0.0, 0.0, 0.6 / total],
            ],
        );
        // Both sides have the LFE channel, so one that is their sum has twice as much.
        let mono = Matrix::new(&header, Downmix::Mono);
        assert!((mono.rows[0][LFE] / mono.rows[0][0] - 1.2).abs() < 1e-9);
        header.lfe_mix_level = None;
        let silent = Matrix::new(&header, Downmix::MatrixStereo);
        assert!(silent.rows.iter().all(|row| row[LFE].abs() <= 0.0));
    }
}
