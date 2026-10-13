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
// Only win.rs may use unsafe (for Win32 calls), and every block there says why it is sound.
#![deny(unsafe_code)]
#![warn(clippy::undocumented_unsafe_blocks)]

mod color;
mod leds;
mod level20;
#[cfg(test)]
mod parity;
mod pulse;
mod render;
mod source;
mod win;

use std::fs::File;
use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use color::{Fade, Rgb, hexcolor, normalize_for_leds};
use level20::{Hid, Level20};
use pulse::Pulse;
use render::{Frame, Layout, PULSE_BOOST, describe};
use source::Source;

/// Binding a fixed loopback port is a cheap cross-process lock: only one
/// process can hold it, so a manual run and the autostart entry cannot fight
/// over the keyboard. m3-terminal-theme holds 49732.
const SINGLE_INSTANCE_PORT: u16 = 49731;

const FRAME_TICK: Duration = Duration::from_micros(16_667); // 60 fps while fading or pulsing
const RECHECK_WITH_WATCHER: Duration = Duration::from_secs(60); // safety re-check when notifications work
const RECHECK_WITHOUT: Duration = Duration::from_secs(2); // poll interval if notifications are unavailable
const LEVEL_EPSILON: f64 = 0.02; // smallest brightness change worth a USB write
const RECONNECT_EVERY: Duration = Duration::from_secs(2);

const USAGE: &str = "usage: tt-keyboard-sync [--source accent|wallpaper] [--reactive] [--boost F] [--decay S] \
                     [--fade S] [--interval S] [--once] [--log FILE]";

struct Args {
    source: Source,
    interval: Option<Duration>,
    once: bool,
    reactive: bool,
    boost: f64,
    decay: f64,
    fade: Duration,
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
        fade: Duration::from_secs(1),
        log: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} needs a value"));
        let mut number = || value().and_then(|v| v.parse::<f64>().map_err(|_| format!("{arg}: not a number: {v}")));
        let seconds = |n: f64| Duration::try_from_secs_f64(n).map_err(|_| format!("{arg}: not a duration: {n}"));
        match arg.as_str() {
            "--source" => {
                let v = value()?;
                a.source = Source::parse(&v).ok_or(format!("--source must be accent or wallpaper, not {v}"))?;
            }
            "--interval" => a.interval = Some(seconds(number()?)?),
            "--fade" => a.fade = seconds(number()?)?,
            // A negative boost dims on keypress; a decay <= 0 never settles
            // (the pulse would grow, and the loop never rest).
            "--boost" => a.boost = number().and_then(|n| in_range(&arg, n, n >= 0.0, ">= 0"))?,
            "--decay" => a.decay = number().and_then(|n| in_range(&arg, n, n > 0.0, "> 0"))?,
            "--log" => a.log = Some(value()?),
            "--once" => a.once = true,
            "--reactive" => a.reactive = true,
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    Ok(a)
}

/// `n` if it is finite and `ok`, else why not.
fn in_range(arg: &str, n: f64, ok: bool, rule: &str) -> Result<f64, String> {
    if n.is_finite() && ok { Ok(n) } else { Err(format!("{arg} must be a number {rule}, not {n}")) }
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

enum Msg {
    /// A key went down (only to wake the loop; the pulse is already marked).
    Key,
    /// The colour source changed; its new colour, or why it couldn't be read.
    Color(Result<Rgb, String>),
}

/// Follows `source` on its own thread: waits for a change notification (or
/// the re-check interval), compares the cheap change token, and only when it
/// differs reads the colour - which for the wallpaper means waiting for the
/// file to settle and decoding it, kept off the render loop. A single reader
/// also means colours arrive in the order they were read. Returns how it
/// watches, for the log.
fn follow_source(source: Source, mut last: Option<Vec<u8>>, interval: Option<Duration>, tx: Sender<Msg>) -> String {
    let (notify_tx, notify_rx) = mpsc::channel();
    let (every, mode) = match source.watch(move || notify_tx.send(()).is_ok()) {
        Ok(()) => {
            let i = interval.unwrap_or(RECHECK_WITH_WATCHER);
            (i, format!("event-driven, safety re-check every {}s", i.as_secs_f64()))
        }
        Err(e) => {
            let i = interval.unwrap_or(RECHECK_WITHOUT);
            (i, format!("notifications unavailable ({e}); polling every {}s", i.as_secs_f64()))
        }
    };
    std::thread::spawn(move || {
        loop {
            // A notification or a timeout both mean "check"; without a
            // watcher the channel is closed, so pace the polling here.
            if notify_rx.recv_timeout(every) == Err(RecvTimeoutError::Disconnected) {
                std::thread::sleep(every);
            }
            while notify_rx.try_recv().is_ok() {} // one check covers a burst
            let token = source.token();
            if token.is_some() && token != last {
                let color = source.color();
                if color.is_ok() {
                    last = token; // a failed read (say, a half-written file) is retried next check
                }
                if tx.send(Msg::Color(color)).is_err() {
                    return;
                }
            }
        }
    });
    mode
}

/// The keyboard connection: connects on first use, and after a failed write
/// reconnects (re-entering software mode) at most every RECONNECT_EVERY -
/// at login the USB device may not be ready yet, and it can be unplugged.
struct Keyboard {
    api: Option<hidapi::HidApi>,
    kb: Option<Level20<Hid>>,
    next_attempt: Instant,
    ever_connected: bool,
    failing: bool,
}

impl Keyboard {
    fn new() -> Self {
        Self { api: None, kb: None, next_attempt: Instant::now(), ever_connected: false, failing: false }
    }

    fn connected(&self) -> bool {
        self.kb.is_some()
    }

    fn connect(&mut self) -> Result<(), String> {
        let api = match &mut self.api {
            Some(api) => api,
            None => self.api.insert(hidapi::HidApi::new().map_err(|e| e.to_string())?),
        };
        let mut kb = Level20::new(Hid::open(api)?);
        kb.enter_software_mode()?;
        self.kb = Some(kb);
        Ok(())
    }

    /// Paint `frame`, connecting first if needed. False if nothing was shown.
    fn show(&mut self, frame: &Frame, log: &mut Log) -> bool {
        if self.kb.is_none() {
            if Instant::now() < self.next_attempt {
                return false;
            }
            self.next_attempt = Instant::now() + RECONNECT_EVERY;
            match self.connect() {
                Ok(()) => {
                    log.line(if self.ever_connected {
                        "keyboard reconnected"
                    } else {
                        "keyboard opened, software mode active"
                    });
                    (self.ever_connected, self.failing) = (true, false);
                }
                Err(e) => {
                    if !self.failing {
                        log.line(&format!(
                            "  cannot open keyboard ({e}); retrying every {}s",
                            RECONNECT_EVERY.as_secs()
                        ));
                        self.failing = true;
                    }
                    return false;
                }
            }
        }
        // A fresh connection has an all-black shadow state, so this repaints
        // every LED; afterwards only changed reports are resent.
        match self.kb.as_mut().map(|kb| kb.set_leds(frame)) {
            Some(Ok(())) => true,
            Some(Err(e)) => {
                log.line(&format!("  write failed ({e}); reconnecting"));
                (self.kb, self.next_attempt) = (None, Instant::now());
                false
            }
            None => false,
        }
    }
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

    let source = args.source;
    let mut token = source.token();
    let raw = match source.color() {
        Ok(c) => c,
        // Show the fallback until the follower below manages a read.
        Err(e) if source == Source::Wallpaper => {
            log.line(&format!("  wallpaper unreadable ({e}); using the fallback colour"));
            token = None;
            source::FALLBACK_RGB
        }
        Err(e) => {
            log.line(&format!("ERROR: {e}"));
            return 1;
        }
    };
    let layout = Layout::new();
    let mut shown = normalize_for_leds(raw);
    let mut keyboard = Keyboard::new();
    let painted = keyboard.show(&layout.frame_for(shown, 0.0, 0.0), &mut log);
    log.line(&format!("{} {} -> {}", source.name(), hexcolor(raw), describe(shown)));
    if args.once {
        return if painted { 0 } else { 1 };
    }

    // Everything that should make the loop act - a keypress, a new colour -
    // arrives on this one channel. At rest the loop blocks on it, so there
    // are no idle wakeups and reactions start immediately.
    let (tx, rx) = mpsc::channel();
    let mode = follow_source(source, token, args.interval, tx.clone());

    let pulse = Arc::new(Pulse::new(args.decay));
    if args.reactive {
        let p = Arc::clone(&pulse);
        match win::start_key_hook(move || {
            p.trigger();
            let _ = tx.send(Msg::Key);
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
    log.line(&format!("watching {} ({mode})", source.name()));

    let mut last_level = 0.0;
    let mut fade: Option<Fade> = None; // active colour transition, if any
    let mut pending: Option<Msg> = None; // what woke the loop
    loop {
        let frame_start = Instant::now();
        for msg in pending.take().into_iter().chain(rx.try_iter()) {
            if let Msg::Color(result) = msg {
                match result {
                    Ok(raw) => {
                        let target = normalize_for_leds(raw);
                        // Start from what is on the LEDs right now, so a change
                        // that lands mid-fade redirects smoothly, never jumps.
                        fade = Some(Fade { from: shown, to: target, start: frame_start, duration: args.fade });
                        log.line(&format!("{} changed -> {} -> {}", source.name(), hexcolor(raw), describe(target)));
                    }
                    Err(e) => log.line(&format!("  {} update failed: {e}", source.name())),
                }
            }
        }

        let mut base_moved = false;
        if let Some(f) = &fade {
            let new = f.color_at(frame_start);
            base_moved = new != shown;
            shown = new;
            if f.done(frame_start) {
                fade = None;
            }
        }

        let mut level = if args.reactive { pulse.level() } else { 0.0 };
        if level < LEVEL_EPSILON {
            level = 0.0; // a faint tail counts as at rest
        }
        let pulse_moved = (level - last_level).abs() >= LEVEL_EPSILON;
        // Always the whole frame; set_leds only resends the reports whose LEDs
        // changed (3 for a pulse, 11 for a fade). While disconnected, this is
        // also what retries the connection.
        if (base_moved || pulse_moved || !keyboard.connected())
            && keyboard.show(&layout.frame_for(shown, level, args.boost), &mut log)
        {
            last_level = level;
        }

        if fade.is_some() || level > 0.0 {
            // Fading or pulsing: keep animating. Sleep only what is left of
            // the frame budget - a full repaint already takes ~37ms of USB
            // time, so a fixed sleep on top would cut the frame rate by a third.
            std::thread::sleep(FRAME_TICK.saturating_sub(frame_start.elapsed()));
        } else if keyboard.connected() {
            pending = rx.recv().ok(); // at rest: block until woken
        } else {
            pending = rx.recv_timeout(RECONNECT_EVERY).ok(); // wake to retry the connection
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boost_and_decay_ranges() {
        assert_eq!(in_range("--decay", 0.12, true, "> 0"), Ok(0.12));
        assert!(in_range("--decay", f64::INFINITY, true, "> 0").is_err());
        assert!(in_range("--boost", f64::NAN, true, ">= 0").is_err());
        assert_eq!(in_range("--boost", -1.0, false, ">= 0"), Err("--boost must be a number >= 0, not -1".into()));
    }
}
