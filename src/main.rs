//! Keep the Thermaltake Level 20 RGB backlight matching the Windows accent
//! colour (or the wallpaper's Material 3 colour), optionally pulsing the outer
//! light frame on every keypress.
//!
//!     tt-keyboard-sync                        follow the Windows accent colour
//!     tt-keyboard-sync --source wallpaper     follow the wallpaper (same colour as m3-terminal-theme)
//!     tt-keyboard-sync --reactive             + brightness pulse on keypress
//!     tt-keyboard-sync --activity             + whole-keyboard Energy shimmer when AI agents/workflows run
//!     tt-keyboard-sync --busy start ID [--pid PID] / stop ID / hook-start PREFIX / hook-stop PREFIX
//!     tt-keyboard-sync --once                 apply current colour and exit
//!     tt-keyboard-sync --reactive --boost 0.9 --decay 0.18
//!     tt-keyboard-sync --fade 2.5             slower colour transitions (0 = snap)
//!     tt-keyboard-sync --interval 30          safety re-check period in seconds
//!     tt-keyboard-sync --log FILE             also append output to FILE
#![windows_subsystem = "windows"]
// Only win.rs may use unsafe (for Win32 calls), and every block there says why it is sound.
#![deny(unsafe_code)]
#![warn(clippy::undocumented_unsafe_blocks)]

mod activity;
mod color;
mod energy;
mod leds;
mod level20;
#[cfg(test)]
mod parity;
mod pulse;
mod render;
mod source;
mod win;

use std::fs::File;
use std::io::{IsTerminal, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use color::{Fade, Rgb, ease, hexcolor, normalize_for_leds};
use energy::{EnergyPalette, ShimmerState};
use level20::{Hid, Level20};
use pulse::Pulse;
use render::{Frame, Layout, PULSE_BOOST, describe};
use source::Source;

/// Binding a fixed loopback port is a cheap cross-process lock: only one
/// process can hold it, so a manual run and the autostart entry cannot fight
/// over the keyboard. m3-terminal-theme holds 49732.
const SINGLE_INSTANCE_PORT: u16 = 49731;

const FRAME_TICK: Duration = Duration::from_micros(16_667); // 60 fps while fading or pulsing
const SHIMMER_FRAME_MIN: Duration = Duration::from_millis(55); // ~18 fps cap for sustained whole-board shimmer
const SHIMMER_IDLE_GAP: Duration = Duration::from_millis(15); // guaranteed quiet gap between shimmer frames
const RECHECK_WITH_WATCHER: Duration = Duration::from_secs(60); // safety re-check when notifications work
const RECHECK_WITHOUT: Duration = Duration::from_secs(2); // poll interval if notifications are unavailable
const LEVEL_EPSILON: f64 = 0.02; // smallest brightness change worth a USB write
const RECONNECT_EVERY: Duration = Duration::from_secs(2);
const RECONNECT_AFTER_WRITE_ERR: Duration = Duration::from_millis(500);

fn frame_sleep_duration(elapsed: Duration, shimmer_animating: bool) -> Duration {
    if shimmer_animating {
        SHIMMER_FRAME_MIN.saturating_sub(elapsed).max(SHIMMER_IDLE_GAP)
    } else {
        FRAME_TICK.saturating_sub(elapsed)
    }
}

const USAGE: &str = "usage: tt-keyboard-sync [--source accent|wallpaper] [--reactive] [--activity] [--boost F] \
                     [--decay S] [--fade S] [--interval S] [--once] [--log FILE]\n       tt-keyboard-sync --busy \
                     start|stop|hook-start|hook-stop ID [--pid PID]";

#[derive(Clone, Debug, PartialEq, Eq)]
enum BusyAction {
    Start { id: String, pid: u32 },
    Stop { id: String },
    HookStart { prefix: String },
    HookStop { prefix: String },
}

struct Args {
    source: Source,
    interval: Option<Duration>,
    once: bool,
    reactive: bool,
    activity: bool,
    busy: Option<BusyAction>,
    boost: f64,
    decay: f64,
    fade: Duration,
    log: Option<String>,
}

fn parse_args_from<I>(iter: I) -> Result<Args, String>
where
    I: IntoIterator<Item = String>,
{
    let mut a = Args {
        source: Source::Accent,
        interval: None,
        once: false,
        reactive: false,
        activity: false,
        busy: None,
        boost: PULSE_BOOST,
        decay: 0.12,
        fade: Duration::from_secs(1),
        log: None,
    };
    let mut it = iter.into_iter();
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
            "--activity" => a.activity = true,
            "--busy" => {
                let sub = value()?;
                let id = value()?;
                a.busy = Some(match sub.as_str() {
                    "start" => BusyAction::Start { id, pid: 0 },
                    "stop" => BusyAction::Stop { id },
                    "hook-start" => BusyAction::HookStart { prefix: id },
                    "hook-stop" => BusyAction::HookStop { prefix: id },
                    _ => return Err(format!("--busy action must be start|stop|hook-start|hook-stop, not {sub}")),
                });
            }
            "--pid" => {
                let v = value()?;
                let pid = v.parse::<u32>().map_err(|_| format!("--pid: not an integer PID: {v}"))?;
                match &mut a.busy {
                    Some(BusyAction::Start { pid: slot, .. }) => *slot = pid,
                    _ => return Err("--pid requires --busy start <id>".to_string()),
                }
            }
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    Ok(a)
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1))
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
    /// A key went down.
    Key,
    /// The colour source changed; its new colour, or why it couldn't be read.
    Color(Result<Rgb, String>),
    /// Combined loading/running state changed across tracked agents or markers.
    Busy(bool),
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

    fn time_until_retry(&self) -> Duration {
        self.next_attempt.saturating_duration_since(Instant::now()).max(Duration::from_millis(50))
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

    /// Paint the frame returned by `build_frame`, connecting first if needed.
    /// Skips `build_frame` when disconnected and still in retry cooldown.
    fn show_with<F: FnOnce() -> Frame>(&mut self, build_frame: F, log: &mut Log) -> bool {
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
                        if e.contains("0x000003E5") {
                            log.line(&format!(
                                "  cannot open keyboard ({e}); retrying every {}s (firmware may be wedged - replug or \
                                 pnputil /restart-device)",
                                RECONNECT_EVERY.as_secs()
                            ));
                        } else {
                            log.line(&format!(
                                "  cannot open keyboard ({e}); retrying every {}s",
                                RECONNECT_EVERY.as_secs()
                            ));
                        }
                        self.failing = true;
                    }
                    return false;
                }
            }
        }
        // A fresh connection has an all-black shadow state, so this repaints
        // every LED; afterwards only changed reports are resent.
        let frame = build_frame();
        match self.kb.as_mut().map(|kb| kb.set_leds(&frame)) {
            Some(Ok(())) => true,
            Some(Err(e)) => {
                log.line(&format!("  write failed ({e}); reconnecting"));
                (self.kb, self.next_attempt) = (None, Instant::now() + RECONNECT_AFTER_WRITE_ERR);
                false
            }
            None => false,
        }
    }
}

fn handle_busy(action: BusyAction) -> i32 {
    let dir = activity::activity_dir();
    let read_hook_id = |prefix: &str| {
        let mut input = String::new();
        if !std::io::stdin().is_terminal() {
            let _ = std::io::stdin().read_to_string(&mut input);
        }
        activity::extract_hook_session_id(prefix, &input)
    };
    let res = match action {
        BusyAction::Start { id, pid } => activity::set_busy_marker(&dir, &id, pid),
        BusyAction::Stop { id } => activity::clear_busy_marker(&dir, &id),
        BusyAction::HookStart { prefix } => {
            let id = read_hook_id(&prefix);
            activity::set_busy_marker(&dir, &id, 0)
        }
        BusyAction::HookStop { prefix } => {
            let id = read_hook_id(&prefix);
            activity::clear_busy_marker(&dir, &id)
        }
    };
    if let Err(e) = res {
        eprintln!("busy command failed: {e}");
        return 1;
    }
    0
}

fn main() {
    win::attach_parent_console();
    let mut args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    if let Some(action) = args.busy.take() {
        std::process::exit(handle_busy(action));
    }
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
    let mut energy_shown = EnergyPalette::from_source(raw);
    let mut keyboard = Keyboard::new();
    let painted = keyboard.show_with(|| layout.frame_for(shown, 0.0, 0.0), &mut log);
    log.line(&format!("{} {} -> {}", source.name(), hexcolor(raw), describe(shown)));
    if args.once {
        return if painted { 0 } else { 1 };
    }

    // Everything that should make the loop act - a keypress, a new colour -
    // arrives on this one channel. At rest the loop blocks on it, so there
    // are no idle wakeups and reactions start immediately.
    let (tx, rx) = mpsc::channel();
    let mode = follow_source(source, token, args.interval, tx.clone());

    let mut pulse = Pulse::new(args.decay);
    if args.reactive {
        let key_tx = tx.clone();
        match win::start_key_hook(move || {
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
    if args.activity {
        let busy_tx = tx.clone();
        activity::spawn_watcher(Box::new(move |busy| {
            let _ = busy_tx.send(Msg::Busy(busy));
        }));
        log.line("activity shimmer on (T3 Code SQLite + Claude/Antigravity/CLI markers)");
    }
    log.line(&format!("watching {} ({mode})", source.name()));

    let mut last_level = 0.0;
    let mut fade: Option<Fade> = None; // active colour transition, if any
    let mut energy_fade: Option<(EnergyPalette, EnergyPalette)> = None;
    let mut shimmer = ShimmerState::new();
    let mut last_busy = false;
    let mut shimmer_was_active = false;
    let mut pending: Option<Msg> = None; // what woke the loop
    loop {
        let frame_start = Instant::now();
        for msg in pending.take().into_iter().chain(rx.try_iter()) {
            match msg {
                Msg::Key => pulse.trigger(frame_start),
                Msg::Color(Ok(raw)) => {
                    let target = normalize_for_leds(raw);
                    let target_energy = EnergyPalette::from_source(raw);
                    // Start from what is on the LEDs right now, so a change
                    // that lands mid-fade redirects smoothly, never jumps.
                    fade = Some(Fade { from: shown, to: target, start: frame_start, duration: args.fade });
                    energy_fade = Some((energy_shown, target_energy));
                    log.line(&format!("{} changed -> {} -> {}", source.name(), hexcolor(raw), describe(target)));
                }
                Msg::Color(Err(e)) => log.line(&format!("  {} update failed: {e}", source.name())),
                Msg::Busy(busy) => {
                    shimmer.set_busy(busy, frame_start);
                    if busy != last_busy {
                        last_busy = busy;
                        if busy {
                            log.line(&format!(
                                "activity -> Energy shimmer ({} -> {} -> {})",
                                hexcolor(energy_shown.e3),
                                hexcolor(energy_shown.e1),
                                hexcolor(energy_shown.e2),
                            ));
                        } else {
                            log.line("activity -> idle");
                        }
                    }
                }
            }
        }

        let mut base_moved = false;
        if let Some(f) = &fade {
            let new = f.color_at(frame_start);
            base_moved = new != shown;
            shown = new;
            if let Some((from_e, to_e)) = &energy_fade {
                let raw_t = if f.duration.is_zero() {
                    1.0
                } else {
                    (frame_start.saturating_duration_since(f.start).as_secs_f64() / f.duration.as_secs_f64())
                        .clamp(0.0, 1.0)
                };
                energy_shown = EnergyPalette::blend(from_e, to_e, ease(raw_t));
            }
            if f.done(frame_start) {
                fade = None;
                energy_fade = None;
            }
        }

        let mut level = pulse.level(frame_start);
        if level < LEVEL_EPSILON {
            level = 0.0; // a faint tail counts as at rest
        }
        let pulse_moved = (level - last_level).abs() >= LEVEL_EPSILON;
        let (shimmer_presence, shimmer_phase) = shimmer.advance(frame_start);
        let shimmer_active = shimmer_presence > 0.0 || shimmer_was_active;
        shimmer_was_active = shimmer_presence > 0.0;

        // Always the whole frame; set_leds only resends the reports whose LEDs
        // changed. While disconnected, this also retries the connection without
        // computing unused shimmer frames during cooldown.
        if (base_moved || pulse_moved || shimmer_active || !keyboard.connected())
            && keyboard.show_with(
                || layout.frame_for_shimmer(shown, level, args.boost, &energy_shown, shimmer_presence, shimmer_phase),
                &mut log,
            )
        {
            last_level = level;
        }

        if !keyboard.connected() {
            pending = rx.recv_timeout(keyboard.time_until_retry()).ok();
        } else if fade.is_some() || level > 0.0 || shimmer.is_animating() {
            std::thread::sleep(frame_sleep_duration(frame_start.elapsed(), shimmer.is_animating()));
        } else {
            pending = rx.recv().ok(); // at rest: block until woken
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

    #[test]
    fn parses_activity_and_busy_subcommands() {
        let a = parse_args_from(["--reactive".into(), "--activity".into()]).unwrap();
        assert!(a.reactive && a.activity && a.busy.is_none());

        let b =
            parse_args_from(["--busy".into(), "start".into(), "job1".into(), "--pid".into(), "4242".into()]).unwrap();
        assert_eq!(b.busy, Some(BusyAction::Start { id: "job1".into(), pid: 4242 }));

        let c = parse_args_from(["--busy".into(), "hook-start".into(), "claude".into()]).unwrap();
        assert_eq!(c.busy, Some(BusyAction::HookStart { prefix: "claude".into() }));

        assert!(parse_args_from(["--pid".into(), "123".into()]).is_err());
        assert!(parse_args_from(["--busy".into(), "bogus".into(), "x".into()]).is_err());
    }

    #[test]
    fn frame_sleep_enforces_idle_gap_during_shimmer() {
        assert_eq!(frame_sleep_duration(Duration::from_millis(38), true), Duration::from_millis(17));
        assert_eq!(frame_sleep_duration(Duration::from_millis(50), true), SHIMMER_IDLE_GAP);
        assert_eq!(frame_sleep_duration(Duration::from_millis(80), true), SHIMMER_IDLE_GAP);

        assert_eq!(frame_sleep_duration(Duration::from_millis(5), false), FRAME_TICK - Duration::from_millis(5));
        assert_eq!(frame_sleep_duration(FRAME_TICK, false), Duration::ZERO);
        assert_eq!(frame_sleep_duration(Duration::from_millis(40), false), Duration::ZERO);
    }
}
