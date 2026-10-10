//! Where the colour comes from.
//!
//! Each source offers token() - a cheap value that changes when the colour
//! does (registry bytes / file mtime) - color(), the possibly-expensive read
//! of the actual colour, and watch(), a Win32 change notification. The
//! notification wakes the loop instantly; the token comparison then decides
//! whether the colour really changed (the watched key/folder holds other
//! things too).

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use material_colors::color::Rgb as McRgb;
use material_colors::quantize::{Quantizer, QuantizerCelebi};
use material_colors::score::Score;

use crate::color::Rgb;
use crate::win;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The Windows accent colour. With "Automatically pick an accent color
    /// from my background" on, Windows recomputes it from the wallpaper.
    Accent,
    /// The wallpaper's Material 3 source colour - the same algorithm and crate
    /// as m3-terminal-theme, so the keyboard matches the terminal exactly.
    Wallpaper,
}

/// The accent lives in Explorer\Accent\AccentPalette: eight RGBA entries,
/// light to dark, where entry 3 is the accent itself - byte-for-byte what
/// WinRT's UISettings.GetColorValue(UIColorType.Accent) returns.
///
/// Do NOT use DWM\AccentColor. It looks like the accent and often matches it,
/// but it is the title-bar colourization value: on this machine it stayed on
/// a stale #69250C, and Windows snapped it back there ~50ms after briefly
/// writing each new accent - so following it made the keyboard flip to the
/// new colour and straight back.
const ACCENT_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Accent";
const ACCENT_VALUE: &str = "AccentPalette";
const ACCENT_INDEX: usize = 3;

// A folder notification can fire several times while Windows is still
// writing the wallpaper; decoding each time wastes work and may read a
// half-written image.
const SETTLE: Duration = Duration::from_millis(300);
const SETTLE_TIMEOUT: Duration = Duration::from_secs(3);

/// What Android (and m3-terminal-theme) downsamples to before quantizing.
const SAMPLE_SIZE: u32 = 256;
const FALLBACK: McRgb = McRgb::from_u32(0x4285F4);

/// (r, g, b) of one entry of the 32-byte AccentPalette blob.
pub fn decode_palette(palette: &[u8], index: usize) -> Option<Rgb> {
    let entry = palette.get(index * 4..index * 4 + 3)?;
    Some([entry[0], entry[1], entry[2]])
}

fn wallpaper_path() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(r"Microsoft\Windows\Themes\TranscodedWallpaper")
}

fn wallpaper_mtime() -> Option<SystemTime> {
    std::fs::metadata(wallpaper_path()).ok()?.modified().ok()
}

impl Source {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "accent" => Some(Self::Accent),
            "wallpaper" => Some(Self::Wallpaper),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Accent => "accent",
            Self::Wallpaper => "wallpaper",
        }
    }

    /// Cheap, and changes whenever the colour does.
    pub fn token(self) -> Option<Vec<u8>> {
        match self {
            Self::Accent => win::read_binary(ACCENT_KEY, ACCENT_VALUE),
            Self::Wallpaper => {
                let since = wallpaper_mtime()?.duration_since(SystemTime::UNIX_EPOCH).ok()?;
                Some(since.as_nanos().to_le_bytes().to_vec())
            }
        }
    }

    pub fn color(self) -> Result<Rgb, String> {
        match self {
            Self::Accent => self
                .token()
                .and_then(|p| decode_palette(&p, ACCENT_INDEX))
                .ok_or(format!(r"HKCU\{ACCENT_KEY}\{ACCENT_VALUE} not readable")),
            Self::Wallpaper => {
                // Wait for the file to stop changing, then pick its colour.
                let deadline = Instant::now() + SETTLE_TIMEOUT;
                let mut last = wallpaper_mtime();
                while Instant::now() < deadline {
                    std::thread::sleep(SETTLE);
                    let current = wallpaper_mtime();
                    if current == last {
                        break;
                    }
                    last = current;
                }
                Ok(m3_source_color())
            }
        }
    }

    /// Calls `notify` the moment the colour may have changed.
    pub fn watch(self, notify: impl Fn() -> bool + Send + 'static) -> Result<(), String> {
        match self {
            Self::Accent => win::watch_registry(ACCENT_KEY, notify),
            Self::Wallpaper => win::watch_directory(wallpaper_path().parent().unwrap_or(&PathBuf::new()), notify),
        }
    }
}

/// Celebi + Score on the downsampled wallpaper, as m3-terminal-theme's
/// palette.rs does it (keep the two in step).
fn m3_source_color() -> Rgb {
    let sample = || -> Option<Vec<McRgb>> {
        let img = image::ImageReader::open(wallpaper_path()).ok()?.with_guessed_format().ok()?.decode().ok()?;
        let small = img.thumbnail(SAMPLE_SIZE, SAMPLE_SIZE).to_rgb8();
        Some(small.pixels().map(|p| McRgb::new(p[0], p[1], p[2])).collect())
    };
    let source = sample()
        .and_then(|pixels| {
            let quantized = QuantizerCelebi::quantize(&pixels, 128);
            Score::score(&quantized.color_to_count, None, Some(FALLBACK), None).first().copied()
        })
        .unwrap_or(FALLBACK);
    [source.red, source.green, source.blue]
}

#[cfg(test)]
mod tests {
    use super::*;

    // AccentPalette captured from this machine, alongside the value Windows'
    // own API reported at the same moment:
    //   UISettings.GetColorValue(UIColorType.Accent) == #3D806F
    // (DWM\AccentColor read #69250C at that time - stale, not the accent.)
    const PALETTE: [u8; 32] = [
        0xAE, 0xE8, 0xDF, 0x00, 0x8D, 0xCA, 0xBE, 0x00, 0x4B, 0x9C, 0x8A, 0x00, 0x3D, 0x80, 0x6F, 0x00, //
        0x30, 0x68, 0x57, 0x00, 0x1F, 0x49, 0x38, 0x00, 0x0B, 0x26, 0x14, 0x00, 0x88, 0x17, 0x98, 0x00,
    ];

    #[test]
    fn accent_is_palette_entry_3_matching_the_official_api() {
        assert_eq!(decode_palette(&PALETTE, ACCENT_INDEX), Some([0x3D, 0x80, 0x6F]));
    }

    #[test]
    fn palette_bytes_are_rgb_order() {
        // Unlike DWM\AccentColor (ABGR), each palette entry is R, G, B, A.
        assert_eq!(decode_palette(&PALETTE, 0), Some([0xAE, 0xE8, 0xDF]));
    }

    #[test]
    fn short_palette_is_rejected() {
        assert_eq!(decode_palette(&PALETTE[..14], ACCENT_INDEX), None);
    }
}
