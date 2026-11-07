//! The keypress pulse on the outer light frame.

use std::time::Instant;

/// Brightness multiplier that jumps on a keypress and decays back to rest.
///
/// Repeated presses re-trigger to full rather than summing, so fast typing
/// produces a steady shimmer instead of runaway glare.
pub struct Pulse {
    decay_tau: f64,             // seconds
    triggered: Option<Instant>, // when the last keypress landed
}

impl Pulse {
    /// At rest; `decay_tau` (seconds) must be > 0, or the pulse never settles.
    pub fn new(decay_tau: f64) -> Self {
        Self { decay_tau, triggered: None }
    }

    pub fn trigger(&mut self, now: Instant) {
        self.triggered = Some(now);
    }

    pub fn level(&self, now: Instant) -> f64 {
        match self.triggered {
            Some(at) => (-now.saturating_duration_since(at).as_secs_f64() / self.decay_tau).exp(),
            None => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn pulse_retriggers_to_full_and_decays_to_rest() {
        let t0 = Instant::now();
        let after = |s: f64| t0 + Duration::from_secs_f64(s);
        let mut pulse = Pulse::new(0.12);
        assert_eq!(pulse.level(t0), 0.0, "at rest before any key");
        pulse.trigger(t0);
        assert_eq!(pulse.level(t0), 1.0);
        assert!((pulse.level(after(0.12)) - (-1.0f64).exp()).abs() < 1e-12, "one time constant");
        assert!(pulse.level(after(0.5)) < 0.02, "settles within half a second");
        pulse.trigger(after(0.2));
        pulse.trigger(after(0.2)); // a second press doesn't stack
        assert_eq!(pulse.level(after(0.2)), 1.0);
    }
}
