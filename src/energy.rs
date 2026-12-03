//! Whole-keyboard AI-era "Spectrum Shift" Energy shimmer effect.
//!
//! Mirrors T3 Code's `"Thinking"` `live-tool-shine` wave: a `2.4s` directional
//! beam (`cubic-bezier(0.35, 0.0, 0.25, 1.0)`) sweeping left-to-right across all
//! 156 physical LEDs through an HCT-derived `energy-3 -> energy-1 -> energy-2`
//! spectrum when any agent or workflow is active.

use std::time::{Duration, Instant};

use material_colors::color::Rgb as McRgb;
use material_colors::dynamic_color::{Platform, SpecVersion};
use material_colors::hct::Hct;
use material_colors::scheme::variant::SchemeExpressive;

use crate::color::{Rgb, blend, ease, normalize_for_leds};

pub const CYCLE_SECS: f64 = 2.4;
const RAMP_IN_SECS: f64 = 0.35;
const RAMP_OUT_SECS: f64 = 0.50;

const BEAM_START_X: f64 = -0.30;
const BEAM_SPAN_X: f64 = 1.65;
const FRONT_WIDTH: f64 = 0.14;
const CORE_TAIL_WIDTH: f64 = 0.22;
const TOTAL_TAIL_WIDTH: f64 = 0.62;

/// Shift hue into a luminous neighbor spectrum (matches `t3_code.rs` in m3-terminal-theme).
pub fn hue_shift_luminous(hue: f64) -> f64 {
    let h = hue.rem_euclid(360.0);
    if (40.0..185.0).contains(&h) { (h + 28.0).rem_euclid(360.0) } else { (h - 34.0).rem_euclid(360.0) }
}

fn hct_to_led_rgb(hue: f64, chroma: f64, tone: f64) -> Rgb {
    let mc = McRgb::from(Hct::from(hue, chroma, tone));
    normalize_for_leds([mc.red, mc.green, mc.blue])
}

/// Three-stop Material Expressive Energy palette derived from a source seed colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnergyPalette {
    /// Primary energy body.
    pub e1: Rgb,
    /// Luminous hue-shifted wavefront peak.
    pub e2: Rgb,
    /// Diffused tertiary trailing spectrum.
    pub e3: Rgb,
}

impl EnergyPalette {
    /// Derive Energy stops using `SchemeExpressive` (`SpecVersion::Spec2025`, dark phone spec).
    pub fn from_source(source: Rgb) -> Self {
        let seed = Hct::new(McRgb::new(source[0], source[1], source[2]));
        let scheme = SchemeExpressive::with_spec(seed, true, Some(0.0), SpecVersion::Spec2025, Platform::Phone).scheme;
        let primary = Hct::new(scheme.primary());
        let tertiary = Hct::new(scheme.tertiary());

        let (p_h, p_c) = (primary.get_hue(), primary.get_chroma());
        let (t_h, t_c) = (tertiary.get_hue(), tertiary.get_chroma());
        let shifted_h = hue_shift_luminous(p_h);

        let e1 = hct_to_led_rgb(p_h, p_c.clamp(54.0, 96.0), 68.0);
        let e2_base = hct_to_led_rgb(shifted_h, (p_c * 1.25).clamp(62.0, 108.0), 80.0);
        // Slightly lift the wavefront peak toward white so it glows hotter than the body.
        let e2 = blend(e2_base, [255, 255, 255], 0.18);
        let e3 = hct_to_led_rgb(t_h, t_c.clamp(54.0, 96.0), 64.0);
        Self { e1, e2, e3 }
    }

    /// Perceptually blend two Energy palettes in OKLCh (`t` in `0.0..=1.0`).
    pub fn blend(from: &Self, to: &Self, t: f64) -> Self {
        Self { e1: blend(from.e1, to.e1, t), e2: blend(from.e2, to.e2, t), e3: blend(from.e3, to.e3, t) }
    }
}

/// Evaluate CSS `cubic-bezier(0.35, 0.0, 0.25, 1.0)` at normalized progress `x` (`0.0..=1.0`).
pub fn cubic_bezier_035_0_025_1(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }

    const X1: f64 = 0.35;
    const X2: f64 = 0.25;

    let sample_x = |s: f64| -> f64 {
        let inv = 1.0 - s;
        3.0 * inv * inv * s * X1 + 3.0 * inv * s * s * X2 + s * s * s
    };
    let sample_dx = |s: f64| -> f64 {
        let inv = 1.0 - s;
        3.0 * inv * inv * X1 + 6.0 * inv * s * (X2 - X1) + 3.0 * s * s * (1.0 - X2)
    };

    let mut s = x;
    for _ in 0..8 {
        let err = sample_x(s) - x;
        if err.abs() < 1e-7 {
            break;
        }
        let dx = sample_dx(s);
        if dx.abs() < 1e-7 {
            break;
        }
        s = (s - err / dx).clamp(0.0, 1.0);
    }

    // y1 = 0.0, y2 = 1.0 simplifies Y(s) to 3*(1-s)*s^2 + s^3 = s^2 * (3 - 2*s).
    s * s * (3.0 - 2.0 * s)
}

/// Sample the directional shimmer beam at physical horizontal position `x` (`0.0..=1.0`)
/// and elapsed time `phase_secs`. Returns `(beam_rgb, beam_intensity)` with intensity in `0.0..=1.0`.
pub fn sample_beam(palette: &EnergyPalette, x: f64, phase_secs: f64) -> (Rgb, f64) {
    let cycle_pos = (phase_secs / CYCLE_SECS).rem_euclid(1.0);
    let eased = cubic_bezier_035_0_025_1(cycle_pos);
    let peak = BEAM_START_X + BEAM_SPAN_X * eased;
    let d = peak - x;

    if d < -FRONT_WIDTH || d >= TOTAL_TAIL_WIDTH {
        return (palette.e3, 0.0);
    }
    if d < 0.0 {
        // Crisp leading front ahead of peak: smooth rapid rise into luminous e2.
        let u = ease((1.0 + d / FRONT_WIDTH).clamp(0.0, 1.0));
        return (blend(palette.e1, palette.e2, u), u);
    }
    if d < CORE_TAIL_WIDTH {
        // Peak -> primary body directly behind wavefront.
        let u = ease((d / CORE_TAIL_WIDTH).clamp(0.0, 1.0));
        return (blend(palette.e2, palette.e1, u), 1.0 - 0.15 * u);
    }

    // Diffused multi-hue trailing tail fading out through tertiary e3.
    let u = ease(((d - CORE_TAIL_WIDTH) / (TOTAL_TAIL_WIDTH - CORE_TAIL_WIDTH)).clamp(0.0, 1.0));
    (blend(palette.e1, palette.e3, u), 0.85 * (1.0 - u))
}

/// Smoothly ramps shimmer presence in (`0.35s`) when busy starts and out (`0.50s`) when idle resumes.
#[derive(Debug, Default)]
pub struct ShimmerState {
    busy: bool,
    presence: f64,
    origin: Option<Instant>,
    last_tick: Option<Instant>,
}

impl ShimmerState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Update busy state; starts phase from `0.0` if rising from complete rest.
    pub fn set_busy(&mut self, busy: bool, now: Instant) {
        if !self.busy && busy && self.presence == 0.0 {
            self.origin = Some(now);
        }
        if self.last_tick.is_none() {
            self.last_tick = Some(now);
        }
        self.busy = busy;
    }

    /// Advance envelope to `now` and return `(eased_presence, phase_secs)`.
    pub fn advance(&mut self, now: Instant) -> (f64, f64) {
        let dt = self.last_tick.map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f64());
        self.last_tick = Some(now);

        if self.busy {
            self.presence = (self.presence + dt / RAMP_IN_SECS).min(1.0);
        } else {
            self.presence = (self.presence - dt / RAMP_OUT_SECS).max(0.0);
            if self.presence == 0.0 {
                self.origin = None;
            }
        }

        let phase_secs = self.origin.map_or(0.0, |o| now.saturating_duration_since(o).as_secs_f64());
        (ease(self.presence), phase_secs)
    }

    /// True while active or winding down its fade-out envelope.
    pub fn is_animating(&self) -> bool {
        self.busy || self.presence > 0.0
    }

    /// Minimum sleep cadence helper when only fade/shimmer is running; unused during idle.
    #[allow(dead_code)]
    pub const fn cycle_duration() -> Duration {
        Duration::from_millis(2400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hue_shift_matches_t3_code_rule() {
        assert!((hue_shift_luminous(100.0) - 128.0).abs() < 1e-9);
        assert!((hue_shift_luminous(40.0) - 68.0).abs() < 1e-9);
        assert!((hue_shift_luminous(185.0) - 151.0).abs() < 1e-9);
        assert!((hue_shift_luminous(10.0) - 336.0).abs() < 1e-9);
    }

    #[test]
    fn energy_palette_produces_distinct_non_black_stops() {
        let pal = EnergyPalette::from_source([103, 80, 164]);
        assert_ne!(pal.e1, [0, 0, 0]);
        assert_ne!(pal.e2, [0, 0, 0]);
        assert_ne!(pal.e3, [0, 0, 0]);
        assert_ne!(pal.e1, pal.e2);
        assert_ne!(pal.e1, pal.e3);
    }

    #[test]
    fn bezier_endpoints_and_monotonicity() {
        assert_eq!(cubic_bezier_035_0_025_1(0.0), 0.0);
        assert_eq!(cubic_bezier_035_0_025_1(1.0), 1.0);
        let mid = cubic_bezier_035_0_025_1(0.5);
        assert!(mid > 0.5, "fast mid-sweep should be ahead of linear: {mid}");
        assert!(cubic_bezier_035_0_025_1(0.25) < mid);
        assert!(mid < cubic_bezier_035_0_025_1(0.75));
    }

    #[test]
    fn sample_beam_sweeps_left_to_right() {
        let pal = EnergyPalette::from_source([0, 140, 220]);
        // Near start of cycle, left LED is lit while far-right LED is ahead of the beam.
        let (_, left_early) = sample_beam(&pal, 0.05, 0.55);
        let (_, right_early) = sample_beam(&pal, 0.95, 0.55);
        assert!(left_early > 0.1 && right_early == 0.0, "left={left_early} right={right_early}");

        // Later in cycle, right LED receives the peak while left has trailed off.
        let (_, left_late) = sample_beam(&pal, 0.05, 1.55);
        let (_, right_late) = sample_beam(&pal, 0.95, 1.55);
        assert!(right_late > left_late, "left={left_late} right={right_late}");
    }

    #[test]
    fn shimmer_state_ramps_in_and_out_smoothly() {
        let mut s = ShimmerState::new();
        let t0 = Instant::now();
        assert!(!s.is_animating());

        s.set_busy(true, t0);
        assert!(s.is_animating());
        let (p0, _) = s.advance(t0);
        assert_eq!(p0, 0.0);

        let (p_mid, ph_mid) = s.advance(t0 + Duration::from_millis(175));
        assert!(p_mid > 0.3 && p_mid < 0.7, "p_mid={p_mid}");
        assert!((ph_mid - 0.175).abs() < 1e-4);

        let (p_full, _) = s.advance(t0 + Duration::from_millis(500));
        assert_eq!(p_full, 1.0);

        s.set_busy(false, t0 + Duration::from_millis(500));
        let (p_fade, _) = s.advance(t0 + Duration::from_millis(750));
        assert!(p_fade > 0.3 && p_fade < 0.7, "p_fade={p_fade}");

        let (p_done, _) = s.advance(t0 + Duration::from_millis(1200));
        assert_eq!(p_done, 0.0);
        assert!(!s.is_animating());
    }
}
