//! Whose volume it is: what a renderer was told, and what somebody set on the renderer.

use std::time::Duration;

use switchy_async::time::Instant;

/// How long a renderer may still tell the volume it had before it was told another one.
const LAG: Duration = Duration::from_secs(3);

/// What is known about the volume of a renderer, in its own range.
#[derive(Debug, Default)]
pub struct KnownVolume {
    current: Option<u16>,
    /// When it was last told a volume.
    told_at: Option<Instant>,
    /// The volumes it had until it was told others, and when that was.
    before: Vec<(Instant, u16)>,
}

impl KnownVolume {
    /// The renderer was told `volume`.
    pub fn told(&mut self, volume: u16) {
        let now = Instant::now();
        self.before.retain(|(at, _)| at.elapsed() < LAG);
        if let Some(before) = self.current.replace(volume) {
            self.before.push((now, before));
        }
        self.told_at = Some(now);
    }

    /// Whether the renderer was told `volume` just now, and nothing else since.
    pub fn is_just_told(&self, volume: u16) -> bool {
        self.current == Some(volume) && self.told_at.is_some_and(|at| at.elapsed() < LAG)
    }

    /// The renderer says that it's at `volume`. Returns whether it is, or only lags behind
    /// what it was told.
    pub fn heard(&mut self, volume: u16) -> bool {
        self.before.retain(|(at, _)| at.elapsed() < LAG);
        if self.current != Some(volume) && self.before.iter().any(|(_, before)| *before == volume) {
            return false;
        }
        self.current = Some(volume);
        self.before.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn a_renderer_that_lags_behind_was_not_changed() {
        let mut known = KnownVolume::default();
        assert!(known.heard(30));
        known.told(40);
        known.told(41);
        assert!(known.is_just_told(41));
        assert!(!known.is_just_told(40));
        assert!(!known.heard(30));
        assert!(!known.heard(40));
        assert!(known.heard(41));
        // It got there, so another one is somebody's
        assert!(known.heard(40));
        assert!(!known.is_just_told(41));

        // Somebody was faster than the lag
        known.told(50);
        assert!(known.heard(20));
        assert!(known.heard(50));
    }
}
