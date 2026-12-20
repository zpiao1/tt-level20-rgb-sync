//! Thermaltake Level 20 RGB (264A:3017) direct lighting control over USB HID.
//!
//! Protocol derived from the community SignalRGB plugin
//! (github.com/devilnaked/ttlevel20signalrgb, MIT), reverse engineered from
//! USB HID captures. Transport verified against this device: interface 1,
//! usage page 0xFF00, 65-byte output reports, no feature reports.

use std::time::Duration;

use crate::leds::REPORT_INDEXES;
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

pub struct Hid(hidapi::HidDevice);

impl Hid {
    /// `api` is reused across reconnects: refreshing its device list is much
    /// cheaper than building a new HidApi, which rescans everything.
    pub fn open(api: &mut hidapi::HidApi) -> Result<Self, String> {
        api.refresh_devices().map_err(|e| e.to_string())?;
        let info = api
            .device_list()
            .find(|d| {
                d.vendor_id() == VID && d.product_id() == PID && d.interface_number() == 1 && d.usage_page() == 0xFF00
            })
            .ok_or(format!("no vendor interface for {VID:04X}:{PID:04X}"))?;
        Ok(Self(info.open_device(api).map_err(|e| e.to_string())?))
    }
}

/// After each report: wait for the device's ack (30 ms timeout), then pause
/// 2 ms (or back off 20 ms if the ack timed out). The keyboard acks within
/// ~1 ms (3 ms worst seen). Sleeping *before* `read_timeout` let 2-3 ms acks
/// finish after the sleep and fire the next write 0 ms after the ack,
/// reproducing the ack-wait-only pacing that wedged the MCU during sustained
/// Energy shimmer (2026-10-10, 2026-12-11, 2026-12-13, 2026-12-20).
const SETTLE_AFTER_ACK: Duration = Duration::from_millis(2);
const ACK_TIMEOUT_MS: i32 = 30;
const MISSED_ACK_BACKOFF: Duration = Duration::from_millis(20);

impl Transport for Hid {
    fn send(&mut self, report: &[u8; 65]) -> Result<(), String> {
        let mut buf = [0u8; 65];
        // Drop any ack still queued - one that missed its timeout, or one
        // from an earlier session - so the wait below matches *this* report.
        while self.0.read_timeout(&mut buf, 0).map_err(|e| e.to_string())? > 0 {}
        self.0.write(report).map_err(|e| e.to_string())?;
        let acked = self.0.read_timeout(&mut buf, ACK_TIMEOUT_MS).map_err(|e| e.to_string())? > 0;
        std::thread::sleep(if acked { SETTLE_AFTER_ACK } else { MISSED_ACK_BACKOFF });
        Ok(())
    }
}

pub struct Level20<T: Transport> {
    transport: T,
    /// Shadow copy of every LED, so a partial update can rebuild the
    /// untouched LEDs that share a report with the ones being changed.
    state: Frame,
}

impl<T: Transport> Level20<T> {
    pub fn new(transport: T) -> Self {
        Self { transport, state: [[0; 3]; 256] }
    }

    fn send_payload(&mut self, payload: &[u8; 64]) -> Result<(), String> {
        let mut report = [0u8; 65]; // leading report ID 0
        report[1..].copy_from_slice(payload);
        self.transport.send(&report)
    }

    pub fn enter_software_mode(&mut self) -> Result<(), String> {
        // The 30 ms pauses are part of the captured handshake, not pacing, so
        // they stay on top of the per-report ack waits.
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
    pub fn set_leds(&mut self, frame: &Frame) -> Result<(), String> {
        // Decide against the old state first: reports 9 and 10 share LEDs, so
        // updating row by row would hide a shared change from report 10.
        let touched =
            REPORT_INDEXES.map(|row| row.iter().any(|&i| self.state[usize::from(i)] != frame[usize::from(i)]));
        for &i in REPORT_INDEXES.as_flattened() {
            self.state[usize::from(i)] = frame[usize::from(i)];
        }
        for n in (0..touched.len()).filter(|&n| touched[n]) {
            self.send_report(n)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn transport(&self) -> &T {
        &self.transport
    }
}
