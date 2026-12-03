//! Whole-keyboard AI-era "Spectrum Shift" Energy shimmer effect.
//!
//! Mirrors T3 Code's `"Thinking"` `live-tool-shine` wave: a `2.4s` directional
//! ribbon (`cubic-bezier(0.35, 0.0, 0.25, 1.0)`) sweeping left-to-right across
//! all 156 physical LEDs through a deeply saturated tri-color
//! `energy-3 -> energy-1 -> energy-2` Material Expressive spectrum when any
//! agent or workflow is active.

use std::time::{Duration, Instant};

use material_colors::color::Rgb as McRgb;
use material_colors::dynamic_color::{Platform, SpecVersion};
use material_colors::hct::Hct;
use material_colors::scheme::variant::SchemeExpressive;

use crate::color::{Rgb, blend, ease, hsv_to_rgb, round_channel, to_hsv};

pub const CYCLE_SECS: f64 = 2.4;
const RAMP_IN_SECS: f64 = 0.35;
const RAMP_OUT_SECS: f64 = 0.50;

const BEAM_START_X: f64 = -0.18;
const BEAM_SPAN_X: f64 = 2.04;
const FRONT_WIDTH: f64 = 0.14;
const E2_TO_E1_END: f64 = 0.28;
const E1_TO_E3_END: f64 = 0.60;
const TAIL_END: f64 = 0.86;

/// Rotate `primary_deg` `60°` away from `tertiary_deg` along the opposite HSV circle arc
/// so `e3`, `e1`, and `e2` always span three vivid, distinct hues on physical LEDs.
pub fn hue_shift_opposite(primary_deg: f64, tertiary_deg: f64) -> f64 {
    let delta = (tertiary_deg - primary_deg + 180.0).rem_euclid(360.0) - 180.0;
    let shifted = if delta < 0.0 { primary_deg + 60.0 } else { primary_deg - 60.0 };
    shifted.rem_euclid(360.0)
}

/// Convert a perceptual HCT hue into a vivid, zero-white-floor LED RGB colour.
fn vivid_led_from_hct(hue: f64, min_sat: f64, value: f64) -> Rgb {
    let mc = McRgb::from(Hct::from(hue, 120.0, 65.0));
    let (h, s, _) = to_hsv([mc.red, mc.green, mc.blue]);
    vivid_led_from_hsv(h * 360.0, s.max(min_sat), value)
}

fn vivid_led_from_hsv(hue_deg: f64, sat: f64, value: f64) -> Rgb {
    let (r, g, b) = hsv_to_rgb(hue_deg.rem_euclid(360.0) / 360.0, sat, value);
    [r, g, b].map(|c| round_channel(c * 255.0))
}

/// Three-stop Material Expressive Energy palette derived from a source seed colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnergyPalette {
    /// Primary energy body.
    pub e1: Rgb,
    /// Leading hue-shifted wavefront crest.
    pub e2: Rgb,
    /// Trailing tertiary spectrum stop.
    pub e3: Rgb,
}

impl EnergyPalette {
    /// Derive vivid LED Energy stops using `SchemeExpressive` (`SpecVersion::Spec2025`, dark phone spec).
    pub fn from_source(source: Rgb) -> Self {
        let seed = Hct::new(McRgb::new(source[0], source[1], source[2]));
        let scheme = SchemeExpressive::with_spec(seed, true, Some(0.0), SpecVersion::Spec2025, Platform::Phone).scheme;
        let p_h = Hct::new(scheme.primary()).get_hue();
        let t_h = Hct::new(scheme.tertiary()).get_hue();

        let e1 = vivid_led_from_hct(p_h, 0.92, 0.88);
        let e3 = vivid_led_from_hct(t_h, 0.94, 0.94);
        let e1_deg = to_hsv(e1).0 * 360.0;
        let e3_deg = to_hsv(e3).0 * 360.0;
        let e2_deg = hue_shift_opposite(e1_deg, e3_deg);
        let e2 = vivid_led_from_hsv(e2_deg, 0.96, 1.00);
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

/// Sample the directional shimmer ribbon at physical horizontal position `x` (`0.0..=1.0`)
/// and elapsed time `phase_secs`. Returns `(beam_rgb, beam_intensity)` with intensity in `0.0..=1.0`.
pub fn sample_beam(palette: &EnergyPalette, x: f64, phase_secs: f64) -> (Rgb, f64) {
    let cycle_pos = (phase_secs / CYCLE_SECS).rem_euclid(1.0);
    let eased = cubic_bezier_035_0_025_1(cycle_pos);
    let peak = BEAM_START_X + BEAM_SPAN_X * eased;
    let d = peak - x;

    if d < -FRONT_WIDTH || d >= TAIL_END {
        return (palette.e3, 0.0);
    }
    if d < 0.0 {
        let u = ease((1.0 + d / FRONT_WIDTH).clamp(0.0, 1.0));
        return (palette.e2, u);
    }
    if d < E2_TO_E1_END {
        let u = ease((d / E2_TO_E1_END).clamp(0.0, 1.0));
        return (blend(palette.e2, palette.e1, u), 1.0);
    }
    if d < E1_TO_E3_END {
        let u = ease(((d - E2_TO_E1_END) / (E1_TO_E3_END - E2_TO_E1_END)).clamp(0.0, 1.0));
        return (blend(palette.e1, palette.e3, u), 1.0);
    }

    let u = ease(((d - E1_TO_E3_END) / (TAIL_END - E1_TO_E3_END)).clamp(0.0, 1.0));
    (palette.e3, 1.0 - u)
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

    fn circular_hue_gap_deg(a: Rgb, b: Rgb) -> f64 {
        let ha = to_hsv(a).0 * 360.0;
        let hb = to_hsv(b).0 * 360.0;
        let diff = (ha - hb).abs().rem_euclid(360.0);
        diff.min(360.0 - diff)
    }

    #[test]
    fn hue_shift_opposite_moves_away_from_tertiary() {
        // Tertiary is clockwise (-60 deg) of primary -> shifts +60 deg counter-clockwise.
        assert!((hue_shift_opposite(160.0, 100.0) - 220.0).abs() < 1e-9);
        // Tertiary is counter-clockwise (+70 deg) of primary -> shifts -60 deg clockwise.
        assert!((hue_shift_opposite(100.0, 170.0) - 40.0).abs() < 1e-9);
        // Wrap-around across 0/360: tertiary at 350 is -20 deg from 10 -> shifts +60 to 70.
        assert!((hue_shift_opposite(10.0, 350.0) - 70.0).abs() < 1e-9);
        // Wrap-around: tertiary at 20 is +30 deg from 350 -> shifts -60 to 290.
        assert!((hue_shift_opposite(350.0, 20.0) - 290.0).abs() < 1e-9);
    }

    #[test]
    fn energy_palette_stops_are_saturated_and_distinct_on_accents() {
        for seed in [[0x3D, 0x80, 0x6F], [0x54, 0x79, 0x93], [0xAE, 0x5F, 0x42]] {
            let pal = EnergyPalette::from_source(seed);
            for stop in [pal.e1, pal.e2, pal.e3] {
                let (_, s, _) = to_hsv(stop);
                assert!(s >= 0.88, "stop {stop:?} for seed {seed:?} too washed out (s={s:.3})");
            }
            let d12 = circular_hue_gap_deg(pal.e1, pal.e2);
            let d13 = circular_hue_gap_deg(pal.e1, pal.e3);
            let d23 = circular_hue_gap_deg(pal.e2, pal.e3);
            assert!(d12 >= 50.0, "seed {seed:?}: e1-e2 gap {d12:.1}deg < 50deg ({:?} vs {:?})", pal.e1, pal.e2);
            assert!(d13 >= 50.0, "seed {seed:?}: e1-e3 gap {d13:.1}deg < 50deg ({:?} vs {:?})", pal.e1, pal.e3);
            assert!(d23 >= 50.0, "seed {seed:?}: e2-e3 gap {d23:.1}deg < 50deg ({:?} vs {:?})", pal.e2, pal.e3);
        }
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
    fn sample_beam_hits_all_three_stops_at_full_intensity_simultaneously() {
        let pal = EnergyPalette::from_source([0x3D, 0x80, 0x6F]);
        // Pick a phase near mid-sweep and verify peak ~0.88 holds e3 (left), e1 (mid), e2 (right) all at 1.0.
        let phase_secs = (0..240)
            .map(|i| f64::from(i) * 0.01)
            .find(|&p| {
                let eased = cubic_bezier_035_0_025_1((p / CYCLE_SECS).rem_euclid(1.0));
                (BEAM_START_X + BEAM_SPAN_X * eased - 0.88).abs() < 0.03
            })
            .expect("phase reaching peak ~0.88 exists");

        let eased = cubic_bezier_035_0_025_1((phase_secs / CYCLE_SECS).rem_euclid(1.0));
        let peak = BEAM_START_X + BEAM_SPAN_X * eased;

        let (c_e2, i_e2) = sample_beam(&pal, peak - 0.0, phase_secs);
        let (c_e1, i_e1) = sample_beam(&pal, peak - E2_TO_E1_END, phase_secs);
        let (c_e3, i_e3) = sample_beam(&pal, peak - E1_TO_E3_END, phase_secs);

        assert_eq!(i_e2, 1.0);
        assert_eq!(i_e1, 1.0);
        assert_eq!(i_e3, 1.0);
        assert_eq!(c_e2, pal.e2);
        assert_eq!(c_e1, pal.e1);
        assert_eq!(c_e3, pal.e3);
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
