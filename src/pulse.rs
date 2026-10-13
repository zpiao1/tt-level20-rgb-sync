//! The keypress pulse on the outer light frame.

use std::sync::Mutex;
use std::time::Instant;

/// Brightness multiplier that jumps on a keypress and decays back to rest.
///
/// Repeated presses re-trigger to full rather than summing, so fast typing
/// produces a steady shimmer instead of runaway glare.
pub struct Pulse {
    decay_tau: f64,              // seconds
    mark: Mutex<(f64, Instant)>, // level at the last trigger, and when
}

impl Pulse {
    /// At rest; `decay_tau` (seconds) must be > 0, or the pulse never settles.
    pub fn new(decay_tau: f64) -> Self {
        Self { decay_tau, mark: Mutex::new((0.0, Instant::now())) }
    }

    fn decayed(&self, (level, at): (f64, Instant), now: Instant) -> f64 {
        let dt = now.saturating_duration_since(at).as_secs_f64();
        level * (-dt / self.decay_tau).exp()
    }

    pub fn trigger(&self) {
        *self.mark.lock().expect("pulse lock") = (1.0, Instant::now());
    }

    pub fn level(&self) -> f64 {
        let mark = *self.mark.lock().expect("pulse lock");
        self.decayed(mark, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn pulse_retriggers_to_full_and_decays_to_rest() {
        let t0 = Instant::now();
        let pulse = Pulse::new(0.12);
        assert_eq!(pulse.level(), 0.0, "at rest before any key");
        let after = |s: f64| pulse.decayed((1.0, t0), t0 + Duration::from_secs_f64(s));
        assert_eq!(after(0.0), 1.0);
        assert!((after(0.12) - (-1.0f64).exp()).abs() < 1e-12, "one time constant");
        assert!(after(0.5) < 0.02, "settles within half a second");
        pulse.trigger();
        pulse.trigger(); // a second press doesn't stack
        assert!(pulse.level() <= 1.0 && pulse.level() > 0.9);
    }
}
