//! Turn one base colour into a full per-LED frame for the keyboard.
//!
//! The same drive level looks very different across the board: key LEDs sit
//! under opaque keycaps, so only light escaping through the legends and gaps
//! reaches the eye and they look dim; the logo and light strips are bare
//! diffusers, so they look bright and washed out. Each zone therefore gets its
//! own gain. The values were chosen by eye on the real keyboard.
//!
//! Keeping the decorative zone dim also gives the keypress pulse - which only
//! runs on the outer frame - room to brighten visibly, whatever the base colour.

use crate::color::{Rgb, blend, boost, hexcolor, scale};
use crate::energy::{EnergyPalette, sample_beam};
use crate::leds;

const KEY_GAIN: f64 = 1.5; // keys: compensate for opaque keycaps (capped at 255)
const DECOR_GAIN: f64 = 0.5; // logo + light strips: bare LEDs, tone them down
const SHIMMER_AMBIENT_DIM: f64 = 0.38; // keep resting gap bright enough to read cleanly between waves
const DECOR_SHIMMER_GAIN: f64 = 0.85; // bare-strip beam stays saturated without clipping white

/// Pulse peak = DECOR_GAIN x (1 + PULSE_BOOST) = 1.25x the base colour.
pub const PULSE_BOOST: f64 = 1.5;

/// (keys, decorative) colours actually displayed for a base colour.
pub fn zone_colors(base: Rgb) -> (Rgb, Rgb) {
    (scale(base, KEY_GAIN), scale(base, DECOR_GAIN))
}

pub fn describe(base: Rgb) -> String {
    let (keys, decor) = zone_colors(base);
    format!("keys {} / strips {}", hexcolor(keys), hexcolor(decor))
}

/// A colour for every LED index (256 slots; only real indexes are sent).
pub type Frame = [Rgb; 256];

/// Pre-computed LED groups and physical X coordinates for 30-60 fps rendering.
pub struct Layout {
    keys: Vec<u8>,
    decorative: Vec<u8>,
    pub outer_frame: Vec<u8>,
    x_pos: [f64; 256],
}

struct ZoneBeam<'a> {
    base: Rgb,
    palette: &'a EnergyPalette,
    presence: f64,
    phase_secs: f64,
}

fn shimmer_zone(
    frame: &mut Frame,
    indexes: &[u8],
    x_pos: &[f64; 256],
    base_gain: f64,
    peak_gain: f64,
    beam: &ZoneBeam<'_>,
) {
    let dim = 1.0 - (1.0 - SHIMMER_AMBIENT_DIM) * beam.presence;
    let ambient = scale(beam.base, base_gain * dim);
    for &i in indexes {
        let idx = usize::from(i);
        let (beam_rgb, intensity) = sample_beam(beam.palette, x_pos[idx], beam.phase_secs);
        let lit = scale(beam_rgb, peak_gain);
        frame[idx] = blend(ambient, lit, (intensity * beam.presence).clamp(0.0, 1.0));
    }
}

impl Layout {
    pub fn new() -> Self {
        let (keys, decorative) = leds::zones();
        Self { keys, decorative, outer_frame: leds::outer_frame(), x_pos: leds::x_positions() }
    }

    /// Every LED's colour, pulse layered on the outer frame.
    pub fn frame_for(&self, base: Rgb, level: f64, boost_amount: f64) -> Frame {
        let (keys, decor) = zone_colors(base);
        let mut frame = [[0; 3]; 256];
        for &i in &self.keys {
            frame[usize::from(i)] = keys;
        }
        for &i in &self.decorative {
            frame[usize::from(i)] = decor;
        }
        if level > 0.0 {
            let lit = boost(decor, level, boost_amount);
            for &i in &self.outer_frame {
                frame[usize::from(i)] = lit;
            }
        }
        frame
    }

    /// Whole-keyboard left-to-right Energy shimmer layered beneath optional outer-frame pulse.
    pub fn frame_for_shimmer(
        &self,
        base: Rgb,
        pulse_level: f64,
        boost_amount: f64,
        palette: &EnergyPalette,
        presence: f64,
        phase_secs: f64,
    ) -> Frame {
        if presence <= 0.0 {
            return self.frame_for(base, pulse_level, boost_amount);
        }

        let mut frame = [[0; 3]; 256];
        let beam = ZoneBeam { base, palette, presence, phase_secs };
        shimmer_zone(&mut frame, &self.keys, &self.x_pos, KEY_GAIN, KEY_GAIN, &beam);
        shimmer_zone(&mut frame, &self.decorative, &self.x_pos, DECOR_GAIN, DECOR_SHIMMER_GAIN, &beam);

        if pulse_level > 0.0 {
            for &i in &self.outer_frame {
                let idx = usize::from(i);
                frame[idx] = boost(frame[idx], pulse_level, boost_amount);
            }
        }
        frame
    }
}

#[cfg(test)]
mod shimmer_tests {
    use super::*;

    #[test]
    fn zero_presence_matches_static_frame_for() {
        let layout = Layout::new();
        let pal = EnergyPalette::from_source([103, 80, 164]);
        let base = [80, 160, 220];
        assert_eq!(
            layout.frame_for(base, 0.0, PULSE_BOOST),
            layout.frame_for_shimmer(base, 0.0, PULSE_BOOST, &pal, 0.0, 0.9)
        );
        assert_eq!(
            layout.frame_for(base, 0.6, PULSE_BOOST),
            layout.frame_for_shimmer(base, 0.6, PULSE_BOOST, &pal, 0.0, 0.9)
        );
    }

    #[test]
    fn full_presence_varies_left_to_right_and_layers_reactive_pulse() {
        let layout = Layout::new();
        let pal = EnergyPalette::from_source([103, 80, 164]);
        let base = [60, 120, 180];

        // At 0.35s (peak = 0.190), left edge (0x00/0x60/0xB2 at x=0.045) is lit while center (0x28 at x=0.500) is in gap.
        let calm = layout.frame_for_shimmer(base, 0.0, PULSE_BOOST, &pal, 1.0, 0.35);
        assert_ne!(calm[0x00], calm[0x28]);
        assert_ne!(calm[0xB2], calm[0x28]);

        // Reactive pulse leaves keys/logos alone while boosting outer_frame LEDs (e.g. 0xA0).
        let pulsed = layout.frame_for_shimmer(base, 0.8, PULSE_BOOST, &pal, 1.0, 0.35);
        assert_eq!(calm[0x00], pulsed[0x00]);
        assert_eq!(calm[0xB2], pulsed[0xB2]);
        assert!(
            pulsed[0xA0].iter().map(|&c| u16::from(c)).sum::<u16>()
                > calm[0xA0].iter().map(|&c| u16::from(c)).sum::<u16>()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Rgb = [0xAE, 0x5F, 0x42];

    fn max(c: Rgb) -> u8 {
        *c.iter().max().unwrap()
    }

    #[test]
    fn keys_brighter_and_decorative_dimmer() {
        let l = Layout::new();
        let f = l.frame_for(BASE, 0.0, 0.0);
        assert_eq!(f[usize::from(leds::zones().0[0])], scale(BASE, KEY_GAIN));
        for i in [leds::LOGOS[0], leds::CENTER_STRIP[0], l.outer_frame[0]] {
            assert_eq!(f[usize::from(i)], scale(BASE, DECOR_GAIN));
        }
    }

    #[test]
    fn group_sizes_match_the_hardware() {
        assert_eq!(leds::all_indexes().len(), 156);
        assert_eq!(Layout::new().outer_frame.len(), 34);
    }

    #[test]
    fn pulse_brightens_only_the_outer_frame() {
        let l = Layout::new();
        let (rest, lit) = (l.frame_for(BASE, 0.0, 0.0), l.frame_for(BASE, 1.0, PULSE_BOOST));
        let (outer, key, logo) =
            (usize::from(l.outer_frame[0]), usize::from(leds::zones().0[0]), usize::from(leds::LOGOS[0]));
        assert!(max(lit[outer]) > max(rest[outer]));
        assert_eq!(lit[key], rest[key]);
        assert_eq!(lit[logo], rest[logo]);
        assert!(max(lit[outer]) > max(BASE)); // default pulse peaks above the base colour
    }

    #[test]
    fn dim_zone_leaves_the_pulse_room_to_show() {
        let l = Layout::new();
        let o = usize::from(l.outer_frame[0]);
        let (lit, rest) = (l.frame_for([255, 120, 40], 1.0, PULSE_BOOST), l.frame_for([255, 120, 40], 0.0, 0.0));
        assert!(f64::from(max(lit[o])) / f64::from(max(rest[o])) >= 1.5);
    }
}
