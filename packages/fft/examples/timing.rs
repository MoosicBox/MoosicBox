//! Times forward transforms of a few lengths (run with `--release`).

#![allow(clippy::cast_precision_loss)]

use std::time::Instant;

use moosicbox_fft::{Complex, Fft, RealFft};

fn main() -> Result<(), moosicbox_fft::FftError> {
    println!("{:>8}  {:>12}  {:>12}", "length", "complex µs", "real µs");
    for len in [256, 1000, 1024, 4096, 4097, 44_100, 65_536] {
        let iterations = (4_000_000 / len).max(10);

        let fft = Fft::new(len);
        let mut scratch = vec![Complex::ZERO; fft.scratch_len()];
        let mut data: Vec<Complex> = (0..len)
            .map(|i| Complex::new((i as f64).sin(), 0.0))
            .collect();
        let start = Instant::now();
        for _ in 0..iterations {
            fft.forward_with_scratch(&mut data, &mut scratch)?;
            fft.inverse_with_scratch(&mut data, &mut scratch)?;
        }
        let complex = start.elapsed().as_secs_f64() * 1e6 / (2.0 * iterations as f64);

        let real = if len % 2 == 0 {
            let plan = RealFft::new(len)?;
            let mut scratch = vec![Complex::ZERO; plan.scratch_len()];
            let signal: Vec<f64> = (0..len).map(|i| (i as f64).sin()).collect();
            let mut bins = vec![Complex::ZERO; plan.spectrum_len()];
            let start = Instant::now();
            for _ in 0..iterations {
                plan.forward_with_scratch(&signal, &mut bins, &mut scratch)?;
            }
            format!(
                "{:.2}",
                start.elapsed().as_secs_f64() * 1e6 / iterations as f64
            )
        } else {
            "-".to_string()
        };
        println!("{len:>8}  {complex:>12.2}  {real:>12}");
    }
    Ok(())
}
