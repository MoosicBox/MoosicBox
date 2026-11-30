//! libopus SILK encoder input resampler (`resampler.c`) in its same-rate
//! copy mode: a pure delay of `delay_matrix_enc` samples.

/// `silk_resampler_state_struct` for equal input and internal rates.
#[derive(Clone, Debug)]
pub(super) struct Resampler {
    delay_buf: Vec<i16>,
}

impl Resampler {
    /// `silk_resampler_init(fs, fs, forEnc = 1)` for `fs_khz` 8, 12 or 16.
    pub(super) fn new(fs_khz: usize) -> Self {
        let input_delay = match fs_khz {
            8 => 6,
            12 => 7,
            _ => 10,
        };
        Self {
            delay_buf: vec![0; input_delay],
        }
    }

    /// `silk_resampler` copy mode.
    pub(super) fn process(&mut self, out: &mut [i16], input: &[i16]) {
        let delay = self.delay_buf.len();
        let length = input.len();
        out[..delay].copy_from_slice(&self.delay_buf);
        out[delay..length].copy_from_slice(&input[..length - delay]);
        self.delay_buf.copy_from_slice(&input[length - delay..]);
    }
}
