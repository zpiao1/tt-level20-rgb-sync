//! Byte-identical output with the original Python implementation, which
//! generated tests/fixtures.json (make_fixtures.py, removed with the Python - see git history).

use serde_json::Value;

use crate::color::{Rgb, blend, ease, normalize_for_leds, scale};
use crate::leds;
use crate::level20::{Level20, Transport};
use crate::render::Layout;

fn fixtures() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("tests/fixtures.json")).expect("fixture JSON")
}

fn rgb(v: &Value) -> Rgb {
    let a = v.as_array().expect("rgb array");
    [0, 1, 2].map(|i| a[i].as_u64().expect("channel") as u8)
}

fn bytes(v: &Value) -> Vec<u8> {
    v.as_array().expect("index list").iter().map(|i| i.as_u64().expect("index") as u8).collect()
}

#[test]
fn led_groups() {
    let f = fixtures();
    let g = &f["groups"];
    assert_eq!(leds::all_indexes(), bytes(&g["all"]));
    let (keys, decorative) = leds::zones();
    assert_eq!(keys, bytes(&g["keys"]));
    assert_eq!(decorative, bytes(&g["decorative"]));
    assert_eq!(leds::outer_frame(), bytes(&g["outer_frame"]));
}

#[test]
fn colour_maths() {
    let f = fixtures();
    let mut checked = 0;
    for case in f["normalize"].as_array().unwrap() {
        assert_eq!(normalize_for_leds(rgb(&case[0])), rgb(&case[1]), "normalize {case}");
        checked += 1;
    }
    for case in f["scale"].as_array().unwrap() {
        assert_eq!(scale(rgb(&case[0]), case[1].as_f64().unwrap()), rgb(&case[2]), "scale {case}");
        checked += 1;
    }
    for case in f["blend"].as_array().unwrap() {
        assert_eq!(blend(rgb(&case[0]), rgb(&case[1]), case[2].as_f64().unwrap()), rgb(&case[3]), "blend {case}");
        checked += 1;
    }
    for case in f["ease"].as_array().unwrap() {
        assert_eq!(ease(case[0].as_f64().unwrap()), case[1].as_f64().unwrap(), "ease {case}");
        checked += 1;
    }
    assert!(checked > 30_000);
}

#[test]
fn frames() {
    let f = fixtures();
    let (layout, all) = (Layout::new(), leds::all_indexes());
    for case in f["frames"].as_array().unwrap() {
        let frame = layout.frame_for(rgb(&case[0]), case[1].as_f64().unwrap(), case[2].as_f64().unwrap());
        let want: Vec<Rgb> = case[3].as_array().unwrap().iter().map(rgb).collect();
        let got: Vec<Rgb> = all.iter().map(|&i| frame[usize::from(i)]).collect();
        assert_eq!(got, want, "frame for {}", case[0]);
    }
}

#[derive(Default)]
struct Capture(Vec<String>);

impl Transport for Capture {
    fn send(&mut self, report: &[u8; 65]) -> Result<(), String> {
        self.0.push(report.iter().map(|b| format!("{b:02x}")).collect());
        Ok(())
    }
}

#[test]
fn usb_reports() {
    let f = fixtures();
    let layout = Layout::new();
    let mut kb = Level20::new(Capture::default());
    kb.enter_software_mode().unwrap();
    for step in f["reports"]["sequence"].as_array().unwrap() {
        kb.set_leds(&layout.frame_for(rgb(&step[0]), step[1].as_f64().unwrap(), step[2].as_f64().unwrap())).unwrap();
    }
    let want: Vec<&str> = f["reports"]["bytes"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let got = &kb.transport().0;
    assert_eq!(got.len(), want.len(), "number of reports sent");
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        assert_eq!(g, w, "report {i}");
    }
}
