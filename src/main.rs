//! Keep the Thermaltake Level 20 RGB backlight matching the Windows accent
//! colour (or the wallpaper's Material 3 colour), optionally pulsing the outer
//! light frame on every keypress.
//!
//!     tt-keyboard-sync                        follow the Windows accent colour
//!     tt-keyboard-sync --source wallpaper     follow the wallpaper (same colour as m3-terminal-theme)
//!     tt-keyboard-sync --reactive             + brightness pulse on keypress
//!     tt-keyboard-sync --once                 apply current colour and exit
//!     tt-keyboard-sync --reactive --boost 0.9 --decay 0.18
//!     tt-keyboard-sync --fade 2.5             slower colour transitions (0 = snap)
//!     tt-keyboard-sync --interval 30          safety re-check period in seconds
//!     tt-keyboard-sync --log FILE             also append output to FILE
#![windows_subsystem = "windows"]

mod color;
mod leds;
mod level20;
#[cfg(test)]
mod parity;
mod render;
mod source;
mod win;

use std::fs::File;
use std::io::Write;
use std::net::TcpListener;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use color::{Fade, Rgb, hexcolor, normalize_for_leds};
use level20::{Hid, Level20};
use render::{Layout, PULSE_BOOST, describe};
use source::Source;

/// Binding a fixed loopback port is a cheap cross-process lock: only one
/// process can hold it, so a manual run and the autostart entry cannot fight
/// over the keyboard. m3-terminal-theme holds 49732.
const SINGLE_INSTANCE_PORT: u16 = 49731;

const FRAME_TICK: f64 = 1.0 / 60.0; // target cadence while fading or pulsing
const RECHECK_WITH_WATCHER: f64 = 60.0; // safety re-check when change notifications work
const RECHECK_WITHOUT: f64 = 2.0; // poll interval if notifications are unavailable
const LEVEL_EPSILON: f64 = 0.02; // smallest brightness change worth a USB write
const RECONNECT_EVERY: Duration = Duration::from_secs(2);

const USAGE: &str = "usage: tt-keyboard-sync [--source accent|wallpaper] [--reactive] [--boost F] [--decay S] \
                     [--fade S] [--interval S] [--once] [--log FILE]";

struct Args {
    source: Source,
    interval: Option<f64>,
    once: bool,
    reactive: bool,
    boost: f64,
    decay: f64,
    fade: f64,
    log: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        source: Source::Accent,
        interval: None,
        once: false,
        reactive: false,
        boost: PULSE_BOOST,
        decay: 0.12,
        fade: 1.0,
        log: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} needs a value"));
        let mut number = || value().and_then(|v| v.parse::<f64>().map_err(|_| format!("{arg}: not a number: {v}")));
        match arg.as_str() {
            "--source" => {
                let v = value()?;
                a.source = Source::parse(&v).ok_or(format!("--source must be accent or wallpaper, not {v}"))?;
            }
            "--interval" => a.interval = Some(number()?),
            "--boost" => a.boost = number()?,
            "--decay" => a.decay = number()?,
            "--fade" => a.fade = number()?,
            "--log" => a.log = Some(value()?),
            "--once" => a.once = true,
            "--reactive" => a.reactive = true,
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    Ok(a)
}

struct Log(Option<File>);

impl Log {
    fn line(&mut self, msg: &str) {
        let line = format!("[{}] {msg}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"));
        println!("{line}");
        if let Some(f) = &mut self.0 {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Brightness multiplier that jumps on a keypress and decays back to rest.
///
/// Repeated presses re-trigger toward the ceiling rather than summing, so fast
/// typing produces a steady shimmer instead of runaway glare.
struct Pulse {
    decay_tau: f64,
    mark: Mutex<(f64, Instant)>, // level at the last trigger, and when
}

impl Pulse {
    fn decayed(&self, (level, at): (f64, Instant), now: Instant) -> f64 {
        let dt = now.saturating_duration_since(at).as_secs_f64();
        if dt <= 0.0 { level } else { level * (-dt / self.decay_tau).exp() }
    }

    fn trigger(&self) {
        let now = Instant::now();
        let mut mark = self.mark.lock().expect("pulse lock");
        *mark = ((self.decayed(*mark, now) + 1.0).min(1.0), now);
    }

    fn level(&self) -> f64 {
        let mark = *self.mark.lock().expect("pulse lock");
        self.decayed(mark, Instant::now())
    }
}

enum Msg {
    /// The colour source's watcher fired.
    Changed,
    /// A key went down (only to wake the loop; the pulse is already marked).
    Key,
    /// A colour read finished, for the source state identified by `token`.
    Color { token: Vec<u8>, result: Result<Rgb, String> },
}

fn connect() -> Result<Level20<Hid>, String> {
    let mut kb = Level20::new(Hid::open()?);
    kb.enter_software_mode()?;
    Ok(kb)
}

/// Read the colour off the loop thread: the wallpaper source waits for the
/// file to settle and decodes it, which must not freeze pulses or fades.
fn read_color_async(source: Source, token: Vec<u8>, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let _ = tx.send(Msg::Color { token, result: source.color() });
    });
}

fn main() {
    win::attach_parent_console();
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    std::process::exit(run(&args));
}

fn run(args: &Args) -> i32 {
    let mut log = Log(args.log.as_ref().and_then(|p| File::options().append(true).create(true).open(p).ok()));
    let Ok(_lock) = TcpListener::bind(("127.0.0.1", SINGLE_INSTANCE_PORT)) else {
        log.line("another instance is already running; exiting");
        return 0;
    };

    let mut kb = match connect() {
        Ok(kb) => Some(kb),
        Err(e) => {
            log.line(&format!("ERROR: cannot open keyboard: {e}"));
            return 1;
        }
    };
    log.line("keyboard opened, software mode active");

    let layout = Layout::new();
    let source = args.source;
    let raw = match source.color() {
        Ok(c) => c,
        Err(e) => {
            log.line(&format!("ERROR: {e}"));
            return 1;
        }
    };
    let mut shown = normalize_for_leds(raw);
    if let Some(k) = &mut kb {
        let _ = k.set_leds(&layout.frame_for(shown, 0.0, 0.0));
    }
    log.line(&format!("{} {} -> {}", source.name(), hexcolor(raw), describe(shown)));
    if args.once {
        return 0;
    }

    // Everything that should make the loop act - a colour-change
    // notification, a keypress, a finished colour read - arrives on this one
    // channel. At rest the loop blocks on it, so there are no idle wakeups and
    // reactions start immediately.
    let (tx, rx) = mpsc::channel();
    let watcher_tx = tx.clone();
    let (interval, mode) = match source.watch(move || watcher_tx.send(Msg::Changed).is_ok()) {
        Ok(()) => {
            let i = args.interval.unwrap_or(RECHECK_WITH_WATCHER);
            (i, format!("event-driven, safety re-check every {i}s"))
        }
        Err(e) => {
            let i = args.interval.unwrap_or(RECHECK_WITHOUT);
            (i, format!("notifications unavailable ({e}); polling every {i}s"))
        }
    };

    let pulse = Arc::new(Pulse { decay_tau: args.decay, mark: Mutex::new((0.0, Instant::now())) });
    if args.reactive {
        let (p, key_tx) = (Arc::clone(&pulse), tx.clone());
        match win::start_key_hook(move || {
            p.trigger();
            let _ = key_tx.send(Msg::Key);
        }) {
            Ok(()) => log.line(&format!(
                "reactive pulse on ({} outer LEDs, boost {}, decay {}s)",
                layout.outer_frame.len(),
                args.boost,
                args.decay
            )),
            Err(e) => log.line(&format!("keypress hook unavailable ({e}); no pulse")),
        }
    }

    let epoch = Instant::now();
    let mut last_token = source.token();
    let mut last_level = 0.0;
    let mut recheck = false;
    let mut fade: Option<Fade> = None; // active colour transition, if any
    let mut inbox: Vec<Msg> = Vec::new();
    let mut last_reconnect: Option<Instant> = None;
    log.line(&format!("watching {} ({mode})", source.name()));

    loop {
        inbox.extend(rx.try_iter());
        let mut colour_dirty = false;
        let mut finished = None;
        for msg in inbox.drain(..) {
            match msg {
                Msg::Changed => colour_dirty = true,
                Msg::Key => {}
                Msg::Color { token, result } => finished = Some((token, result)),
            }
        }

        // Only a notification or a re-check re-reads the colour source -
        // keypresses and pulse frames don't.
        let current = if recheck || colour_dirty {
            recheck = false;
            source.token()
        } else {
            last_token.clone()
        };
        let now = epoch.elapsed().as_secs_f64(); // also marks the start of this frame
        if let Some(token) = current.filter(|t| Some(t) != last_token.as_ref()) {
            last_token = Some(token.clone());
            read_color_async(source, token, tx.clone());
        }
        // Ignore a read that finished after the source changed again.
        if let Some((_, result)) = finished.filter(|(t, _)| Some(t) == last_token.as_ref()) {
            match result {
                Ok(raw) => {
                    let target = normalize_for_leds(raw);
                    // Start from what is on the LEDs right now, so a change that
                    // lands mid-fade redirects smoothly, never jumps.
                    fade = Some(Fade { from: shown, to: target, start: now, duration: args.fade });
                    log.line(&format!("{} changed -> {} -> {}", source.name(), hexcolor(raw), describe(target)));
                }
                Err(e) => log.line(&format!("  {} update failed: {e}", source.name())),
            }
        }

        let mut base_moved = false;
        if let Some(f) = &fade {
            let new = f.color_at(now);
            base_moved = new != shown;
            shown = new;
            if f.done(now) {
                fade = None;
            }
        }

        let mut level = if args.reactive { pulse.level() } else { 0.0 };
        if level < LEVEL_EPSILON {
            level = 0.0; // a faint tail counts as at rest
        }
        let pulse_moved = (level - last_level).abs() >= LEVEL_EPSILON || (level == 0.0 && last_level > 0.0);
        if base_moved || pulse_moved {
            if let Some(k) = &mut kb {
                // Always the whole frame; set_leds only resends the reports
                // whose LEDs changed (3 for a pulse, 11 for a fade).
                match k.set_leds(&layout.frame_for(shown, level, args.boost)) {
                    Ok(_) => last_level = level,
                    Err(e) => {
                        log.line(&format!("  write failed ({e}); reconnecting"));
                        kb = None;
                    }
                }
            }
        }
        if kb.is_none() && last_reconnect.is_none_or(|t| t.elapsed() >= RECONNECT_EVERY) {
            let first_attempt = last_reconnect.is_none();
            last_reconnect = Some(Instant::now());
            match connect() {
                Ok(mut k) => {
                    let _ = k.set_leds(&layout.frame_for(shown, 0.0, 0.0));
                    last_level = 0.0;
                    kb = Some(k);
                    last_reconnect = None;
                    log.line("keyboard reconnected");
                }
                Err(e) if first_attempt => {
                    log.line(&format!("  reconnect failed ({e}); retrying every {}s", RECONNECT_EVERY.as_secs()))
                }
                Err(_) => {}
            }
        }

        if fade.is_some() || level > 0.0 {
            // Fading or pulsing: keep animating. Sleep only what is left of
            // the frame budget - a full repaint already takes ~37ms of USB
            // time, so a fixed sleep on top would cut the frame rate by a third.
            let left = FRAME_TICK - (epoch.elapsed().as_secs_f64() - now);
            if left > 0.0 {
                std::thread::sleep(Duration::from_secs_f64(left));
            }
        } else {
            // At rest: block until woken. A timeout means nothing fired for a
            // whole interval, so re-check the colour just in case. While the
            // keyboard is gone, wake often enough to retry the connection.
            let wait = if kb.is_none() { RECONNECT_EVERY.as_secs_f64().min(interval) } else { interval };
            match rx.recv_timeout(Duration::from_secs_f64(wait.max(0.001))) {
                Ok(msg) => inbox.push(msg),
                Err(RecvTimeoutError::Timeout) => recheck = true,
                Err(RecvTimeoutError::Disconnected) => unreachable!("main holds a sender"),
            }
        }
    }
}
