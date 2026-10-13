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

use crate::color::{Rgb, boost, hexcolor, scale};
use crate::leds;

const KEY_GAIN: f64 = 1.5; // keys: compensate for opaque keycaps (capped at 255)
const DECOR_GAIN: f64 = 0.5; // logo + light strips: bare LEDs, tone them down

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

/// Pre-computed LED groups, so a 60 fps loop doesn't rebuild them per frame.
pub struct Layout {
    keys: Vec<u8>,
    decorative: Vec<u8>,
    pub outer_frame: Vec<u8>,
}

impl Layout {
    pub fn new() -> Self {
        let (keys, decorative) = leds::zones();
        Self { keys, decorative, outer_frame: leds::outer_frame() }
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
