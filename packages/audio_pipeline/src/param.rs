//! Lock-free, click-free node parameters (volume, mix levels, ...).

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

/// A parameter's declaration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamSpec {
    /// Its name (unique within the node).
    pub name: &'static str,
    /// Its initial value.
    pub default: f32,
    /// Smallest allowed value.
    pub min: f32,
    /// Largest allowed value.
    pub max: f32,
}

/// A handle to set a running node's parameter from anywhere.
///
/// Setting is one atomic store, safe from any thread or async task; the node picks the
/// value up at its next block and ramps to it (see [`ParamSmoother`]).
#[derive(Debug, Clone)]
pub struct ParamHandle {
    spec: ParamSpec,
    bits: Arc<AtomicU32>,
}

impl ParamHandle {
    /// A handle holding `spec.default`.
    #[must_use]
    pub fn new(spec: ParamSpec) -> Self {
        Self {
            spec,
            bits: Arc::new(AtomicU32::new(spec.default.to_bits())),
        }
    }

    /// The parameter's declaration.
    #[must_use]
    pub const fn spec(&self) -> &ParamSpec {
        &self.spec
    }

    /// Sets the target value, clamped to the declared range (`NaN` is ignored).
    pub fn set(&self, value: f32) {
        if value.is_nan() {
            return;
        }
        let value = value.clamp(self.spec.min, self.spec.max);
        self.bits.store(value.to_bits(), Ordering::Relaxed);
    }

    /// The current target value.
    #[must_use]
    pub fn get(&self) -> f32 {
        f32::from_bits(self.bits.load(Ordering::Relaxed))
    }
}

/// Turns a parameter's target into a per-frame value that moves linearly to each new
/// target over a fixed number of frames, so changes never step (no "zipper" clicks).
#[derive(Debug, Clone)]
pub struct ParamSmoother {
    handle: ParamHandle,
    current: f32,
    target: f32,
    step: f32,
    remaining: u32,
    ramp_frames: u32,
}

impl ParamSmoother {
    /// A smoother for `handle` that ramps over `ramp_frames` frames (0 = jump).
    #[must_use]
    pub fn new(handle: ParamHandle, ramp_frames: u32) -> Self {
        let value = handle.get();
        Self {
            handle,
            current: value,
            target: value,
            step: 0.0,
            remaining: 0,
            ramp_frames,
        }
    }

    /// The handle this smoother follows.
    #[must_use]
    pub const fn handle(&self) -> &ParamHandle {
        &self.handle
    }

    /// Changes the ramp length (for example when the sample rate changes).
    pub const fn set_ramp_frames(&mut self, ramp_frames: u32) {
        self.ramp_frames = ramp_frames;
    }

    /// Reads the latest target. Call once per block, before [`ParamSmoother::next`].
    pub fn update(&mut self) {
        let target = self.handle.get();
        #[allow(clippy::float_cmp)] // exact: a changed atomic value, not arithmetic
        if target == self.target {
            return;
        }
        self.target = target;
        if self.ramp_frames == 0 {
            self.current = target;
            self.remaining = 0;
        } else {
            self.remaining = self.ramp_frames;
            #[allow(clippy::cast_precision_loss)]
            let frames = self.ramp_frames as f32;
            self.step = (target - self.current) / frames;
        }
    }

    /// Whether the value is constant (no ramp in progress), so a block can be processed
    /// with [`ParamSmoother::value`] alone.
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        self.remaining == 0
    }

    /// The current value.
    #[must_use]
    pub const fn value(&self) -> f32 {
        self.current
    }

    /// The value for the next frame, advancing the ramp.
    #[allow(clippy::should_implement_trait)] // not an iterator: it never ends
    pub fn next(&mut self) -> f32 {
        if self.remaining > 0 {
            self.remaining -= 1;
            self.current = if self.remaining == 0 {
                self.target
            } else {
                self.current + self.step
            };
        }
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOLUME: ParamSpec = ParamSpec {
        name: "volume",
        default: 1.0,
        min: 0.0,
        max: 2.0,
    };

    #[test]
    fn set_clamps_and_ignores_nan() {
        let handle = ParamHandle::new(VOLUME);
        handle.set(5.0);
        assert!((handle.get() - 2.0).abs() < f32::EPSILON);
        handle.set(f32::NAN);
        assert!((handle.get() - 2.0).abs() < f32::EPSILON);
        handle.set(-1.0);
        assert!(handle.get().abs() < f32::EPSILON);
    }

    #[test]
    fn ramps_linearly_and_lands_exactly() {
        let handle = ParamHandle::new(VOLUME);
        let mut smoother = ParamSmoother::new(handle.clone(), 4);
        handle.set(0.0);
        smoother.update();
        let values: Vec<f32> = (0..6).map(|_| smoother.next()).collect();
        assert_eq!(values, vec![0.75, 0.5, 0.25, 0.0, 0.0, 0.0]);
        assert!(smoother.is_settled());
    }

    #[test]
    fn retargeting_mid_ramp_starts_from_the_current_value() {
        let handle = ParamHandle::new(VOLUME);
        let mut smoother = ParamSmoother::new(handle.clone(), 4);
        handle.set(0.0);
        smoother.update();
        smoother.next();
        smoother.next(); // at 0.5
        handle.set(1.0);
        smoother.update();
        let values: Vec<f32> = (0..4).map(|_| smoother.next()).collect();
        assert_eq!(values, vec![0.625, 0.75, 0.875, 1.0]);
    }
}
