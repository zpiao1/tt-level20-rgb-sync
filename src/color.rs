//! Adapt a screen colour for display on the keyboard's LEDs, and fade between
//! colours.
//!
//! Screen colours and LED colours are not the same thing: LEDs render dark and
//! muted colours as a dim, muddy glow, so every colour source passes through
//! normalize_for_leds() before reaching the keyboard. Hue is never changed -
//! only saturation and brightness are raised to a floor that reads well.
//! Per-zone brightness (keys vs. logo/light strips) is a separate step, in
//! render.rs.
//!
//! The arithmetic mirrors the original Python (colorsys, round-half-even,
//! floored float %), so the same input gives the same LED bytes; src/parity.rs
//! holds it to the fixtures recorded from the Python version.

use std::f64::consts::PI;
use std::time::{Duration, Instant};

pub type Rgb = [u8; 3];

const MIN_SATURATION: f64 = 0.45; // below this LEDs look washed out / whitish
const MIN_VALUE: f64 = 0.55; // below this LEDs look dim and muddy

/// Python's round() to an int: half to even.
pub(crate) fn round_channel(x: f64) -> u8 {
    x.round_ties_even() as u8
}

/// (r, g, b) in 0-255 -> (h, s, v) in 0-1, as colorsys.rgb_to_hsv.
pub(crate) fn to_hsv(rgb: Rgb) -> (f64, f64, f64) {
    let [r, g, b] = rgb.map(|c| f64::from(c) / 255.0);
    let maxc = r.max(g).max(b);
    let minc = r.min(g).min(b);
    let v = maxc;
    if minc == maxc {
        return (0.0, 0.0, v);
    }
    let rangec = maxc - minc;
    let s = rangec / maxc;
    let (rc, gc, bc) = ((maxc - r) / rangec, (maxc - g) / rangec, (maxc - b) / rangec);
    let h = if r == maxc {
        bc - gc
    } else if g == maxc {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    ((h / 6.0).rem_euclid(1.0), s, v)
}

/// colorsys.hsv_to_rgb, channels in 0-1.
pub(crate) fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    if s == 0.0 {
        return (v, v, v);
    }
    let i = (h * 6.0).trunc();
    let f = h * 6.0 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match (i as i64).rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

pub fn normalize_for_leds(rgb: Rgb) -> Rgb {
    let (h, s, v) = to_hsv(rgb);
    if s >= MIN_SATURATION && v >= MIN_VALUE {
        // Already fine; return as-is rather than let an HSV round trip nudge
        // a channel by one step.
        return rgb;
    }
    let (r, g, b) = hsv_to_rgb(h, s.max(MIN_SATURATION), v.max(MIN_VALUE));
    [r, g, b].map(|c| round_channel(c * 255.0))
}

/// Scale brightness by `factor` without changing hue.
///
/// Clamping each channel to 255 independently would let the dimmer channels
/// keep rising after the brightest one saturates, shifting the hue. Capping
/// the factor at 255/max(channel) scales all channels together and stops them
/// together.
pub fn scale(rgb: Rgb, factor: f64) -> Rgb {
    let peak = *rgb.iter().max().expect("3 channels");
    if peak == 0 {
        return rgb;
    }
    let factor = factor.min(255.0 / f64::from(peak));
    rgb.map(|c| round_channel(f64::from(c) * factor)) // `as u8` saturates, so no channel wraps
}

/// Keypress pulse: brighten by up to (1 + level*amount), hue unchanged.
pub fn boost(rgb: Rgb, level: f64, amount: f64) -> Rgb {
    scale(rgb, 1.0 + level * amount)
}

pub fn hexcolor(rgb: Rgb) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

// -- transitions -------------------------------------------------------------
//
// Colour changes fade rather than snap. The path matters: consecutive accents
// are often near-opposite hues (rust -> teal), and a straight crossfade in RGB
// - or even in perceptual OKLab - passes through a dull grey in the middle
// (saturation ~0.2, well under what reads well on LEDs). Blending in OKLCh
// instead interpolates lightness and chroma but *rotates* hue along the short
// arc, so the colour stays vivid and passes briefly through an in-between hue.

fn srgb_to_linear(c: u8) -> f64 {
    let c = f64::from(c) / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(c: f64) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let c = if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    round_channel(c * 255.0)
}

fn to_oklch(rgb: Rgb) -> (f64, f64, f64) {
    let [r, g, b] = rgb.map(srgb_to_linear);
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).powf(1.0 / 3.0);
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).powf(1.0 / 3.0);
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).powf(1.0 / 3.0);
    let lightness = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    let a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    let bb = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    (lightness, a.hypot(bb), bb.atan2(a))
}

fn from_oklch(lightness: f64, chroma: f64, h: f64) -> Rgb {
    let (a, b) = (chroma * h.cos(), chroma * h.sin());
    let l = (lightness + 0.3963377774 * a + 0.2158037573 * b).powf(3.0);
    let m = (lightness - 0.1055613458 * a - 0.0638541728 * b).powf(3.0);
    let s = (lightness - 0.0894841775 * a - 1.2914855480 * b).powf(3.0);
    [
        linear_to_srgb(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
        linear_to_srgb(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
        linear_to_srgb(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s),
    ]
}

const ACHROMATIC: f64 = 0.02; // below this chroma, hue is meaningless noise

/// Colour a fraction t (0-1) of the way from a to b, hue on the short arc.
pub fn blend(a: Rgb, b: Rgb, t: f64) -> Rgb {
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let (l1, c1, mut h1) = to_oklch(a);
    let (l2, c2, mut h2) = to_oklch(b);
    // A grey has no real hue; borrow the other end's so it doesn't swing.
    if c1 < ACHROMATIC {
        h1 = h2;
    }
    if c2 < ACHROMATIC {
        h2 = h1;
    }
    let dh = (h2 - h1 + PI).rem_euclid(2.0 * PI) - PI; // shortest arc
    from_oklch(l1 + (l2 - l1) * t, c1 + (c2 - c1) * t, h1 + dh * t)
}

/// Smoothstep: starts and ends gently instead of moving at constant speed.
pub fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A timed transition between two colours.
pub struct Fade {
    pub from: Rgb,
    pub to: Rgb,
    pub start: Instant,
    pub duration: Duration,
}

impl Fade {
    pub fn done(&self, now: Instant) -> bool {
        now >= self.start + self.duration
    }

    pub fn color_at(&self, now: Instant) -> Rgb {
        if self.done(now) {
            return self.to;
        }
        blend(self.from, self.to, ease((now - self.start).as_secs_f64() / self.duration.as_secs_f64()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hue(c: Rgb) -> f64 {
        to_hsv(c).0
    }

    #[test]
    fn accent_dark_colour_is_lifted_to_floor_keeping_hue() {
        let raw = [105, 37, 12];
        let out = normalize_for_leds(raw);
        assert!((to_hsv(out).2 - MIN_VALUE).abs() <= 0.01);
        assert!((hue(raw) - hue(out)).abs() <= 0.01);
    }

    #[test]
    fn bright_and_in_range_colours_are_unchanged() {
        assert_eq!(normalize_for_leds([255, 120, 40]), [255, 120, 40]);
        assert_eq!(normalize_for_leds([180, 60, 30]), [180, 60, 30]);
    }

    #[test]
    fn muted_colour_gets_saturation_floor() {
        assert!(to_hsv(normalize_for_leds([150, 140, 130])).1 >= MIN_SATURATION - 0.01);
    }

    #[test]
    fn scale_keeps_hue_and_handles_black() {
        assert_eq!(scale([100, 50, 20], 0.5), [50, 25, 10]);
        let out = scale([174, 95, 66], 1.5);
        assert_eq!(out.iter().max(), Some(&255));
        assert!((hue(out) - hue([174, 95, 66])).abs() <= 0.01);
        assert_eq!(scale([0, 0, 0], 1.5), [0, 0, 0]);
    }

    #[test]
    fn boost() {
        assert_eq!(super::boost([140, 49, 16], 0.0, 0.6), [140, 49, 16]);
        assert_eq!(super::boost([100, 50, 20], 1.0, 0.5), [150, 75, 30]);
    }

    const RUST: Rgb = [0xAE, 0x5F, 0x42];
    const TEAL: Rgb = [0x43, 0x8C, 0x7A];

    #[test]
    fn blend_endpoints_are_exact_and_midpoint_stays_vivid() {
        assert_eq!(blend(RUST, TEAL, 0.0), RUST);
        assert_eq!(blend(RUST, TEAL, 1.0), TEAL);
        assert!(to_hsv(blend(RUST, TEAL, 0.5)).1 >= 0.45);
    }

    #[test]
    fn blend_hue_takes_the_short_way_round() {
        let h = hue(blend([255, 0, 0], [255, 0, 255], 0.5));
        assert!(h > 0.8 || h < 0.05, "hue {h:.2} went the long way");
    }

    #[test]
    fn blend_with_grey_endpoint() {
        let _ = blend([128, 128, 128], [200, 50, 50], 0.5);
    }

    #[test]
    fn ease_shape_and_clamping() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-12);
        let samples: Vec<f64> = (0..=20).map(|i| ease(f64::from(i) / 20.0)).collect();
        assert!(samples.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(ease(-1.0), 0.0);
        assert_eq!(ease(2.0), 1.0);
    }

    #[test]
    fn fade_runs_over_its_duration_and_zero_snaps() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let f = Fade { from: [10, 20, 30], to: [200, 100, 50], start: t0, duration: Duration::from_secs(1) };
        assert_eq!(f.color_at(t0), [10, 20, 30]);
        assert!(!f.done(at(0.5)));
        assert_eq!(f.color_at(at(1.0)), [200, 100, 50]);
        assert!(f.done(at(1.0)));
        let snap = Fade { from: [10, 20, 30], to: [200, 100, 50], start: t0, duration: Duration::ZERO };
        assert_eq!(snap.color_at(t0), [200, 100, 50]);
        assert!(snap.done(t0));
    }
}
