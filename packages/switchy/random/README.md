# Switchy Random

A basic random number generation library providing a unified interface for random number generation with optional seeding and distribution utilities.

## Replay compatibility

The generator is this crate's own xoshiro256++ (`Xoshiro256PlusPlus`), its 64-bit
seeds expanded by PCG32, and its sampling (`gen_range`, `random`, `gen_bool`,
`gen_ratio`, `fill`, `seq::{SliceRandom, IteratorRandom}`) consumes words
exactly as `rand` 0.8 did. Seeds recorded when this crate wrapped `rand` 0.8's
`SmallRng` therefore draw the same values, now on every pointer width.
`tests/replay.rs` freezes mixed-operation baselines captured with Rand `0.8.5`
and checks simulator reset/seed progression in an isolated process; the
generator's own reference vectors are unit tests. No test needs `rand`.

## Operating-system entropy

`os_fill_bytes` calls each system's secure source directly: the `getrandom`
system call on Linux and Android (with a `/dev/urandom` fallback for kernels
without it or sandboxes refusing it), `getentropy` on macOS, iOS, the BSDs,
illumos and Solaris, `ProcessPrng` on Windows (`BCryptGenRandom` on Windows 7
targets), and `/dev/urandom` on other Unix systems. It returns errors and never
falls back to a seeded generator. Simulation builds (`--cfg
getrandom_backend="custom"`) refuse it outright.

The `getrandom` feature (default) defines `getrandom` 0.3/0.4's custom backend
for those simulation builds, drawing from the run; graphs that no longer link
`getrandom` leave it off.

## Features

- **Generic RNG Interface**: Unified trait for different random number generators
- **Thread-Safe Wrapper**: Safe concurrent access to random number generators
- **Basic Random Generation**: Generate u32, i32, u64 values and fill byte arrays
- **Distribution Support**: Uniform ranges, whole-type values, Bernoulli coins, slice and iterator choice
- **Optional Features**: Conditional compilation for rand and simulator modules
- **Custom Distributions**: Non-uniform distribution utilities

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
switchy_random = "0.1.4"
```

## Usage

### Secure Random Bytes with Simulation Support

`secure_fill_bytes` uses OS-backed cryptographic randomness when only the `rand`
backend is enabled. It returns entropy-source errors without falling back to a
weaker generator; discard the buffer on error.

```toml
[dependencies]
switchy_random = { version = "0.4.0", default-features = false, features = ["rand"] }
```

```rust
let mut bytes = [0_u8; 21];
switchy_random::secure_fill_bytes(&mut bytes)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

Enabling `simulator` switches the same API to the existing thread-local seeded
RNG, including `SIMULATOR_SEED` and `simulator::reset_rng()` replay support. The
simulator takes precedence when both backends are enabled. **Simulated output is
not cryptographically secure.** Default features include `simulator`; production
consumers requiring security must disable it across their dependency graph,
since Cargo unifies features. Ordinary `Rng` APIs remain unchanged and are not
cryptographically secure. Through the `switchy` facade, enable `random-rand` for
production and `random-simulator` for simulation, then call
`switchy::random::secure_fill_bytes`.

### Basic Random Generation

```rust
use switchy_random::{Rng, GenericRng};

fn main() {
    // Create a new random number generator
    let rng = Rng::new();

    // Generate basic random numbers
    let random_u32 = rng.next_u32();
    let random_i32 = rng.next_i32();
    let random_u64 = rng.next_u64();

    println!("Random u32: {}", random_u32);
    println!("Random i32: {}", random_i32);
    println!("Random u64: {}", random_u64);

    // Fill a byte array with random data
    let mut bytes = [0u8; 16];
    rng.fill_bytes(&mut bytes);
    println!("Random bytes: {:?}", bytes);
}
```

### Seeded Random Generation

```rust
use switchy_random::Rng;

fn main() {
    // Create generator with specific seed for reproducible results
    let rng = Rng::from_seed(Some(12345));

    let value1 = rng.next_u32();
    let value2 = rng.next_u32();

    // Create another generator with same seed
    let rng2 = Rng::from_seed(Some(12345));

    // Should produce same sequence
    assert_eq!(value1, rng2.next_u32());
    assert_eq!(value2, rng2.next_u32());
}
```

### Distribution Sampling

```rust
use switchy_random::Rng;

fn main() {
    let rng = Rng::new();

    // Generate random values from different distributions
    let uniform_float: f64 = rng.random();
    let uniform_int: i32 = rng.random();

    // Generate values in specific ranges
    let dice_roll = rng.gen_range(1..=6);
    let percentage = rng.gen_range(0.0..100.0);

    println!("Uniform float: {}", uniform_float);
    println!("Uniform int: {}", uniform_int);
    println!("Dice roll: {}", dice_roll);
    println!("Percentage: {}", percentage);

    // Boolean generation
    let coin_flip = rng.gen_bool(0.5); // 50% chance
    let biased = rng.gen_ratio(3, 4);  // 75% chance

    println!("Coin flip: {}", coin_flip);
    println!("Biased (75%): {}", biased);
}
```

### Non-Uniform Distributions

```rust
use switchy_random::{Rng, non_uniform_distribute_f64, non_uniform_distribute_i32};

fn main() {
    let rng = Rng::new();

    // Apply non-uniform distribution to a value
    let base_value = 0.5;
    let power = 2.0;
    let distributed = non_uniform_distribute_f64(base_value, power, &rng);

    println!("Base value: {}", base_value);
    println!("Distributed value: {}", distributed);

    // Integer power distribution
    let int_distributed = non_uniform_distribute_i32(base_value, 3, &rng);
    println!("Integer distributed: {}", int_distributed);
}
```

### Custom Range Generation with Distribution

```rust
use switchy_random::Rng;

fn main() {
    let rng = Rng::new();

    // Generate with custom distribution applied
    // F64Convertible is already implemented for f32, f64, and integer types
    let value: f32 = rng.gen_range_dist(0.0..1.0, 2.0);
    let int_value: i32 = rng.gen_range_disti(1..100, 2);

    println!("Distributed float: {}", value);
    println!("Distributed int: {}", int_value);
}
```

### Simulator Seed Control

When the `simulator` feature is enabled, you can inspect and control thread-local deterministic seeding:

```rust
use switchy_random::simulator;

fn main() {
    let initial = simulator::initial_seed();
    let has_fixed_seed = simulator::contains_fixed_seed();

    simulator::reset_seed();
    let current = simulator::seed();

    simulator::reset_rng();
    let rng = simulator::rng();
    let value = rng.next_u32();

    println!("initial={initial} fixed={has_fixed_seed} current={current} value={value}");
}
```

## Architecture

### Core Traits

- `GenericRng`: Main trait defining random number generation interface
- `F64Convertible`: Trait for types that can convert to/from f64 for distributions

### Thread Safety

The `RngWrapper` provides thread-safe access to random number generators using `Arc<Mutex<R>>`, allowing safe concurrent usage across multiple threads.

### Optional Features

Both features are enabled by default:

- `rand`: Provides `RandRng`, the generator seeded from operating-system entropy
- `simulator`: Provides `SimulatorRng` with deterministic seeding via `SIMULATOR_SEED` environment variable

## Error Handling

The library provides basic error handling for random number generation failures:

- `fill`: Will panic if the underlying RNG fails to fill
- `try_fill`: Returns `Result<(), switchy_random::Error>` (never an error for the seeded backends)
- `fill_bytes`: Part of the `GenericRng` trait, delegates to underlying RNG
- `try_fill_bytes`: Returns `Result<(), switchy_random::Error>` from the underlying RNG

## Performance

The wrapper adds minimal overhead while providing thread safety. For high-performance scenarios where thread safety isn't required, consider using the underlying RNG directly.
