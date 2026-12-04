//! The transforms checked against a naive DFT and the DFT's defining properties.

#![allow(clippy::cast_precision_loss)]

use std::f64::consts::TAU;

use moosicbox_fft::{Complex, Fft, RealFft, Window, spectrum};

/// Powers of two, primes, and composite lengths of every shape.
const SIZES: &[usize] = &[
    1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 15, 16, 17, 31, 32, 64, 100, 127, 128, 243, 256, 360, 1000, 1024,
];

/// Errors relative to the signal's norm: under a hundred ulps (measured at most ~1.4e-15).
const TOLERANCE: f64 = 1e-14;

/// A deterministic xorshift generator of values in `[-1, 1)`.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }

    fn complex(&mut self, len: usize) -> Vec<Complex> {
        (0..len)
            .map(|_| Complex::new(self.next(), self.next()))
            .collect()
    }

    fn real(&mut self, len: usize) -> Vec<f64> {
        (0..len).map(|_| self.next()).collect()
    }
}

/// The DFT by its definition, in `O(n²)`, with each angle reduced exactly modulo `n`.
fn naive_dft(input: &[Complex], inverse: bool) -> Vec<Complex> {
    let n = input.len();
    let sign = if inverse { 1.0 } else { -1.0 };
    (0..n)
        .map(|k| {
            let sum: Complex = input
                .iter()
                .enumerate()
                .map(|(j, x)| *x * Complex::cis(sign * TAU * ((j * k) % n) as f64 / n as f64))
                .sum();
            if inverse { sum / n as f64 } else { sum }
        })
        .collect()
}

fn norm(values: &[Complex]) -> f64 {
    values.iter().map(|x| x.norm_sqr()).sum::<f64>().sqrt()
}

/// `‖actual − expected‖ / ‖expected‖`.
fn relative_error(actual: &[Complex], expected: &[Complex]) -> f64 {
    assert_eq!(actual.len(), expected.len());
    let diff: Vec<Complex> = actual.iter().zip(expected).map(|(a, b)| *a - *b).collect();
    norm(&diff) / norm(expected).max(f64::MIN_POSITIVE)
}

fn assert_close(actual: &[Complex], expected: &[Complex], context: &str) {
    let error = relative_error(actual, expected);
    assert!(error < TOLERANCE, "{context}: relative error {error:e}");
}

#[test]
fn forward_matches_the_naive_dft() {
    let mut noise = Noise(0x9E37_79B9_7F4A_7C15);
    for &n in SIZES {
        let input = noise.complex(n);
        let mut output = input.clone();
        Fft::new(n).forward(&mut output).unwrap();
        assert_close(&output, &naive_dft(&input, false), &format!("n = {n}"));
    }
}

#[test]
fn inverse_matches_the_naive_inverse_dft() {
    let mut noise = Noise(0xD1B5_4A32_D192_ED03);
    for &n in SIZES {
        let input = noise.complex(n);
        let mut output = input.clone();
        Fft::new(n).inverse(&mut output).unwrap();
        assert_close(&output, &naive_dft(&input, true), &format!("n = {n}"));
    }
}

#[test]
fn forward_then_inverse_returns_the_input() {
    let mut noise = Noise(42);
    for &n in SIZES.iter().chain(&[4096, 4097, 10_007, 65_536]) {
        let input = noise.complex(n);
        let fft = Fft::new(n);
        let mut scratch = vec![Complex::ZERO; fft.scratch_len()];
        let mut data = input.clone();
        fft.forward_with_scratch(&mut data, &mut scratch).unwrap();
        fft.inverse_with_scratch(&mut data, &mut scratch).unwrap();
        assert_close(&data, &input, &format!("n = {n}"));
    }
}

#[test]
fn a_plan_is_reusable() {
    let mut noise = Noise(7);
    for n in [16, 21] {
        let fft = Fft::new(n);
        for _ in 0..3 {
            let input = noise.complex(n);
            let mut output = input.clone();
            fft.forward(&mut output).unwrap();
            assert_close(&output, &naive_dft(&input, false), &format!("n = {n}"));
        }
    }
}

#[test]
fn the_transform_is_linear() {
    let mut noise = Noise(99);
    let (a, b) = (Complex::new(0.3, -1.7), Complex::new(-2.5, 0.25));
    for &n in SIZES {
        let fft = Fft::new(n);
        let (x, y) = (noise.complex(n), noise.complex(n));
        let mut combined: Vec<Complex> = x.iter().zip(&y).map(|(x, y)| a * *x + b * *y).collect();
        fft.forward(&mut combined).unwrap();
        let (mut fx, mut fy) = (x, y);
        fft.forward(&mut fx).unwrap();
        fft.forward(&mut fy).unwrap();
        let expected: Vec<Complex> = fx.iter().zip(&fy).map(|(x, y)| a * *x + b * *y).collect();
        assert_close(&combined, &expected, &format!("n = {n}"));
    }
}

#[test]
fn parsevals_theorem_holds() {
    let mut noise = Noise(1234);
    for &n in SIZES {
        let input = noise.complex(n);
        let mut output = input.clone();
        Fft::new(n).forward(&mut output).unwrap();
        let time: f64 = input.iter().map(|x| x.norm_sqr()).sum();
        let frequency: f64 = output.iter().map(|x| x.norm_sqr()).sum::<f64>() / n as f64;
        assert!(
            ((time - frequency) / time).abs() < TOLERANCE,
            "n = {n}: {time} vs {frequency}"
        );
    }
}

#[test]
fn an_impulse_has_a_flat_spectrum() {
    for &n in SIZES {
        let mut data = vec![Complex::ZERO; n];
        data[0] = Complex::ONE;
        Fft::new(n).forward(&mut data).unwrap();
        assert_close(&data, &vec![Complex::ONE; n], &format!("n = {n}"));
    }
}

#[test]
fn a_sine_lands_in_its_bin() {
    let amplitude = 0.7;
    for (n, bin) in [(1024, 37), (1000, 20), (17, 3), (360, 100)] {
        let mut data: Vec<Complex> = (0..n)
            .map(|i| Complex::from(amplitude * (TAU * (bin * i % n) as f64 / n as f64).sin()))
            .collect();
        Fft::new(n).forward(&mut data).unwrap();
        // sin = (e^(iθ) − e^(−iθ)) / 2i: −i·A·n/2 at the bin, its conjugate at the mirror.
        let peak = amplitude * n as f64 / 2.0;
        let mut expected = vec![Complex::ZERO; n];
        expected[bin] = Complex::new(0.0, -peak);
        expected[n - bin] = Complex::new(0.0, peak);
        let error = norm(
            &data
                .iter()
                .zip(&expected)
                .map(|(a, b)| *a - *b)
                .collect::<Vec<_>>(),
        ) / peak;
        assert!(error < TOLERANCE, "n = {n}: relative error {error:e}");
    }
}

const REAL_SIZES: &[usize] = &[
    2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 30, 32, 34, 62, 64, 100, 128, 254, 256, 1000, 1024, 2048,
    4098,
];

#[test]
fn the_real_fft_matches_the_complex_fft() {
    let mut noise = Noise(0xABCD);
    for &n in REAL_SIZES {
        let input = noise.real(n);
        let plan = RealFft::new(n).unwrap();
        let mut bins = vec![Complex::ZERO; plan.spectrum_len()];
        plan.forward(&input, &mut bins).unwrap();

        let mut full: Vec<Complex> = input.iter().copied().map(Complex::from).collect();
        Fft::new(n).forward(&mut full).unwrap();
        assert_close(&bins, &full[..=n / 2], &format!("n = {n}"));
        assert!(bins[0].im == 0.0 && bins[n / 2].im == 0.0);
    }
}

#[test]
fn the_real_fft_matches_the_naive_dft() {
    let mut noise = Noise(0x5EED);
    for n in [2, 6, 10, 12, 34, 100] {
        let input = noise.real(n);
        let plan = RealFft::new(n).unwrap();
        let mut bins = vec![Complex::ZERO; plan.spectrum_len()];
        plan.forward(&input, &mut bins).unwrap();
        let complex: Vec<Complex> = input.iter().copied().map(Complex::from).collect();
        assert_close(
            &bins,
            &naive_dft(&complex, false)[..=n / 2],
            &format!("n = {n}"),
        );
    }
}

#[test]
fn the_real_inverse_returns_the_signal() {
    let mut noise = Noise(0xFEED);
    for &n in REAL_SIZES {
        let input = noise.real(n);
        let plan = RealFft::new(n).unwrap();
        let mut scratch = vec![Complex::ZERO; plan.scratch_len()];
        let mut bins = vec![Complex::ZERO; plan.spectrum_len()];
        plan.forward_with_scratch(&input, &mut bins, &mut scratch)
            .unwrap();
        let mut output = vec![0.0; n];
        plan.inverse_with_scratch(&mut bins, &mut output, &mut scratch)
            .unwrap();
        let error = input
            .iter()
            .zip(&output)
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f64>()
            .sqrt()
            / input.iter().map(|x| x * x).sum::<f64>().sqrt();
        assert!(error < TOLERANCE, "n = {n}: relative error {error:e}");
    }
}

#[test]
fn the_real_inverse_matches_the_complex_inverse() {
    // Any n/2 + 1 bins (DC and Nyquist real) define a real signal through their
    // conjugate-symmetric extension.
    let mut noise = Noise(0xC0FFEE);
    for &n in REAL_SIZES {
        let mut bins = noise.complex(n / 2 + 1);
        bins[0].im = 0.0;
        bins[n / 2].im = 0.0;
        let mut full: Vec<Complex> = (0..n)
            .map(|k| {
                if k <= n / 2 {
                    bins[k]
                } else {
                    bins[n - k].conj()
                }
            })
            .collect();
        Fft::new(n).inverse(&mut full).unwrap();

        let mut output = vec![0.0; n];
        RealFft::new(n)
            .unwrap()
            .inverse(&mut bins, &mut output)
            .unwrap();
        let output: Vec<Complex> = output.into_iter().map(Complex::from).collect();
        assert_close(&output, &full, &format!("n = {n}"));
    }
}

#[test]
fn a_windowed_sine_reads_its_amplitude() {
    let rate = 44_100.0;
    for window in Window::ALL {
        for (n, bin) in [(4096, 93), (1000, 41)] {
            let frequency = spectrum::bin_frequency(bin, n, rate);
            let mut signal: Vec<f64> = (0..n)
                .map(|i| 0.5 * (TAU * frequency * i as f64 / rate).cos())
                .collect();
            window.apply(&mut signal);
            let plan = RealFft::new(n).unwrap();
            let mut bins = vec![Complex::ZERO; plan.spectrum_len()];
            plan.forward(&signal, &mut bins).unwrap();
            let amplitudes = spectrum::amplitudes(&bins, n, window);
            assert!(
                (amplitudes[bin] - 0.5).abs() < 1e-12,
                "{window:?}, n = {n}: {}",
                amplitudes[bin]
            );
            let loudest = (0..amplitudes.len())
                .max_by(|a, b| amplitudes[*a].total_cmp(&amplitudes[*b]))
                .unwrap();
            assert_eq!(loudest, bin, "{window:?}, n = {n}");
            assert!(
                (spectrum::frequency_bin(frequency, n, rate) - bin as f64).abs() < 1e-9,
                "{window:?}"
            );
        }
    }
}
