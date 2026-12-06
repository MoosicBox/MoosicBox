# MoosicBox FFT

Fast Fourier transforms of any length, written from scratch in plain Rust: complex and real-input transforms, their inverses, window functions, and
spectrum helpers.

## Features

- **Any length in `O(n log n)`**: an iterative radix-2 transform for powers of two, and
  Bluestein's chirp-z algorithm (a padded power-of-two convolution) for every other
  length, behind one plan type
- **Reusable plans**: twiddle factors, the bit-reversal permutation, and Bluestein's chirp
  and kernel are computed once per length
- **Real-input transforms**: the `n/2 + 1` non-negative-frequency bins of an even-length
  real signal through a complex transform of half the length, and the inverse
- **Window functions**: Hann, Hamming, Blackman, and rectangular, periodic or symmetric,
  with their coherent and power gains and noise bandwidth
- **Spectrum helpers**: magnitudes, powers, calibrated single-sided amplitudes, decibels,
  and bin frequencies
- **In place, allocation-free on request**: every transform has a `*_with_scratch`
  variant taking caller-owned working memory

The forward transform is `X[k] = Σ x[j]·e^(−2πi·jk/n)`, unscaled; inverses are scaled by
`1/n`, so a round trip returns the input. Results agree with a naive DFT to about
`1e-15` relative error.

## `no_std`

The crate is `no_std` (with `alloc`) when its default `std` feature is off. It then takes
its sine, cosine, and logarithm from [`libm`](https://crates.io/crates/libm) instead of the
standard library:

```toml
[dependencies]
moosicbox_fft = { version = "0.1.0", default-features = false }
```

## Installation

```toml
[dependencies]
moosicbox_fft = "0.1.0"
```

## Usage

### Complex transforms

```rust
use moosicbox_fft::{Complex, Fft};

let fft = Fft::new(12); // any length
let mut data: Vec<Complex> = (0..12).map(|i| Complex::new(f64::from(i), 0.0)).collect();
fft.forward(&mut data)?;
fft.inverse(&mut data)?;
assert!((data[5].re - 5.0).abs() < 1e-12);
```

### The spectrum of a real signal

```rust
use moosicbox_fft::{Complex, RealFft, Window, spectrum};

let rate = 48_000.0;
let mut signal: Vec<f64> = (0..1_024)
    .map(|i| (std::f64::consts::TAU * 1_500.0 * f64::from(i) / rate).sin())
    .collect();
Window::Hann.apply(&mut signal);

let fft = RealFft::new(signal.len())?;
let mut bins = vec![Complex::ZERO; fft.spectrum_len()];
fft.forward(&signal, &mut bins)?;

// 1 for a full-scale sine centered on a bin (1500 Hz is bin 32 here).
let amplitudes = spectrum::amplitudes(&bins, signal.len(), Window::Hann);
let frequencies = spectrum::bin_frequencies(signal.len(), rate);
assert!((frequencies[32] - 1_500.0).abs() < 1e-9);
assert!((amplitudes[32] - 1.0).abs() < 1e-9);
```

### Reusing scratch memory

Lengths that are not a power of two need working memory for Bluestein's convolution.
`forward` and `inverse` allocate it per call; the `*_with_scratch` variants take it from
the caller instead:

```rust
use moosicbox_fft::{Complex, Fft};

let fft = Fft::new(1_000);
let mut scratch = vec![Complex::ZERO; fft.scratch_len()];
let mut data = vec![Complex::ONE; 1_000];
for _ in 0..10 {
    fft.forward_with_scratch(&mut data, &mut scratch)?;
    fft.inverse_with_scratch(&mut data, &mut scratch)?;
}
```

## Errors

Transforms return `FftError`:

- `LengthMismatch` - a buffer's length is not the one the plan needs
- `ScratchTooShort` - a scratch buffer is shorter than `scratch_len()`
- `InvalidRealLength` - `RealFft::new` was given an odd or zero length

## Performance

`cargo run --release -p moosicbox_fft --example timing` times transforms of a few
lengths. Powers of two are fastest; other lengths cost a few power-of-two transforms of
at least twice their length.
