//! Thermaltake Level 20 RGB (264A:3017) direct lighting control over USB HID.
//!
//! Protocol derived from the community SignalRGB plugin
//! (github.com/devilnaked/ttlevel20signalrgb, MIT), reverse engineered from
//! USB HID captures. Transport verified against this device: interface 1,
//! usage page 0xFF00, 65-byte output reports, no feature reports.

use std::time::Duration;

use crate::leds::{REPORT_INDEXES, all_indexes, reports_touching};
use crate::render::Frame;

const VID: u16 = 0x264A;
const PID: u16 = 0x3017;

/// Handshake that hands control from the keyboard's onboard effects to the
/// host. Without it, colour writes are accepted and silently ignored.
const SOFTWARE_MODE_SEQUENCE: [(&[u8], u64); 8] = [
    (&[0x41, 0x03], 0),
    (&[0x43, 0x00, 0x00, 0x00, 0x01], 0),
    (&[0x51, 0x00], 0),
    (&[0x50, 0x00], 0),
    (&[0x12, 0x22], 30),
    (&[0x52, 0x92], 30),
    (&[0x52, 0x10], 0),
    (&[0x40, 0x61], 0),
];

/// Where 65-byte reports go: the keyboard, or a capture in tests.
pub trait Transport {
    fn send(&mut self, report: &[u8; 65]) -> Result<(), String>;
}

pub struct Hid {
    dev: hidapi::HidDevice,
    _api: hidapi::HidApi, // kept alive for the device's lifetime
}

impl Hid {
    pub fn open() -> Result<Self, String> {
        let api = hidapi::HidApi::new().map_err(|e| e.to_string())?;
        let info = api
            .device_list()
            .find(|d| d.vendor_id() == VID && d.product_id() == PID && d.interface_number() == 1 && d.usage_page() == 0xFF00)
            .ok_or(format!("no vendor interface for {VID:04X}:{PID:04X}"))?;
        let dev = info.open_device(&api).map_err(|e| e.to_string())?;
        // Drop any acks still queued from an earlier session: each send
        // waits for *its* ack, and a stale one would satisfy it early.
        let mut stale = [0u8; 65];
        while dev.read_timeout(&mut stale, 0).map_err(|e| e.to_string())? > 0 {}
        Ok(Self { dev, _api: api })
    }
}

/// The keyboard acks every report, typically within 1 ms (3 ms worst seen).
/// Waiting for it paces writes to what the device has actually processed; a
/// missing ack only costs this timeout, as in the SignalRGB plugin.
const ACK_TIMEOUT_MS: i32 = 30;

impl Transport for Hid {
    fn send(&mut self, report: &[u8; 65]) -> Result<(), String> {
        self.dev.write(report).map_err(|e| e.to_string())?;
        let mut ack = [0u8; 65];
        self.dev.read_timeout(&mut ack, ACK_TIMEOUT_MS).map_err(|e| e.to_string())?;
        Ok(())
    }
}

pub struct Level20<T: Transport> {
    transport: T,
    /// Shadow copy of every LED, so a partial update can rebuild the
    /// untouched LEDs that share a report with the ones being changed.
    state: Frame,
    all: Vec<u8>,
}

impl<T: Transport> Level20<T> {
    pub fn new(transport: T) -> Self {
        Self { transport, state: [[0; 3]; 256], all: all_indexes() }
    }

    fn send_payload(&mut self, payload: &[u8; 64]) -> Result<(), String> {
        let mut report = [0u8; 65]; // leading report ID 0
        report[1..].copy_from_slice(payload);
        self.transport.send(&report)
    }

    pub fn enter_software_mode(&mut self) -> Result<(), String> {
        for (cmd, pause_ms) in SOFTWARE_MODE_SEQUENCE {
            let mut payload = [0u8; 64];
            payload[..cmd.len()].copy_from_slice(cmd);
            self.send_payload(&payload)?;
            if pause_ms > 0 {
                std::thread::sleep(Duration::from_millis(pause_ms));
            }
        }
        Ok(())
    }

    fn send_report(&mut self, report_no: usize) -> Result<(), String> {
        let mut payload = [0u8; 64];
        payload[..4].copy_from_slice(&[0xC0, 0x01, if report_no == 10 { 0x06 } else { 0x0F }, 0xF7]);
        for (entry, &index) in REPORT_INDEXES[report_no].iter().enumerate() {
            let [r, g, b] = self.state[usize::from(index)];
            payload[4 + entry * 4..8 + entry * 4].copy_from_slice(&[index, r, g, b]);
        }
        self.send_payload(&payload)
    }

    /// Update LEDs. Only reports containing an LED whose colour actually
    /// changed are resent, so callers can always pass a whole frame.
    pub fn set_leds(&mut self, frame: &Frame) -> Result<usize, String> {
        let changed: Vec<u8> = self.all.iter().copied().filter(|&i| self.state[usize::from(i)] != frame[usize::from(i)]).collect();
        for &i in &self.all {
            self.state[usize::from(i)] = frame[usize::from(i)];
        }
        let reports = reports_touching(&changed);
        for &n in &reports {
            self.send_report(n)?;
        }
        Ok(reports.len())
    }

    #[cfg(test)]
    pub fn transport(&self) -> &T {
        &self.transport
    }
}
