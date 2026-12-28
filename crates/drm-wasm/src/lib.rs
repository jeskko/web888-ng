// SPDX-License-Identifier: GPL-3.0-or-later
//! The DRM receiver (web888-drm) for the web UI: built for
//! wasm32-unknown-unknown (`scripts/build-wasm.sh`) and run in a Web
//! Worker. A plain C ABI, one receiver per instance:
//!
//! * `drm_buffer(n)`: room for n complex samples (24 kHz, I and Q as f32)
//! * `drm_push(n)`: runs them through; returns how many octets of audio
//!   frames are at `drm_frames()`: for each a little-endian u32 with its
//!   length, bit 31 set if its CRC is right, then the coded frame
//! * `drm_config()`, `drm_config_len()`: the AudioSpecificConfig to decode
//!   those with; empty while not known, or if it isn't understood
//! * `drm_status()`, `drm_status_len()`: what is known, as JSON (the UI's
//!   `drm.ts` has its type)
//! * `drm_cells()`, `drm_cells_len()`: the last frame's audio cells (at
//!   most 720, re and im as f32), equalised, for a constellation
//! * `drm_service(i)`: the service to hear by its short id; 4: the first
//! * `drm_reset()`: a new stream (after retuning)

use num_complex::Complex32;
use std::cell::RefCell;
use std::fmt::Write;
use web888_drm::code::Qam;
use web888_drm::info::Coding;
use web888_drm::phy::Mode;
use web888_drm::{Event, Receiver};

const CELLS: usize = 720;

#[derive(Default)]
struct State {
    receiver: Receiver,
    input: Vec<Complex32>,
    frames: Vec<u8>,
    config: Vec<u8>,
    status: String,
    cells: Vec<Complex32>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 32 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn status(r: &Receiver, o: &mut String) {
    o.clear();
    let d = &r.demodulator;
    let q = d.quality;
    // JSON has no NaN
    let n = |v: f32| if v.is_finite() { v } else { 0.0 };
    let mode = match d.mode() {
        Some(Mode::A) => "\"A\"",
        Some(Mode::B) => "\"B\"",
        Some(Mode::C) => "\"C\"",
        Some(Mode::D) => "\"D\"",
        None => "null",
    };
    let _ = write!(
        o,
        "{{\"locked\":{},\"mode\":{mode},\"snr\":{:.1},\"offset\":{:.1},\"delay\":{:.2},\"doppler\":{:.2},\"fac\":{:.3},\"sdc\":{:.3},\"audio\":[{},{}],\"test\":{}",
        d.locked(),
        n(q.snr),
        n(q.offset),
        n(q.delay_spread),
        n(q.doppler),
        n(q.fac),
        n(q.sdc),
        r.audio.0,
        r.audio.1,
        r.info.test,
    );
    if let Some(c) = d.channel() {
        let khz = [4.5, 5.0, 9.0, 10.0, 18.0, 20.0][c.occupancy.min(5) as usize];
        let qam = match c.msc {
            Qam::Q4 => 4,
            Qam::Q16 => 16,
            Qam::Q64 => 64,
        };
        let _ = write!(o, ",\"khz\":{khz},\"qam\":{qam}");
    }
    if let Some((day, minutes, offset)) = r.info.time {
        // the Modified Julian Date of 1970-01-01 is 40587
        let utc = (day as i64 - 40587) * 86400 + minutes as i64 * 60;
        let _ = write!(o, ",\"time\":{utc}");
        if let Some(h) = offset {
            let _ = write!(o, ",\"local\":{}", h * 30);
        }
    }
    if let Some(h) = r.heard() {
        let _ = write!(o, ",\"heard\":{h}");
    }
    o.push_str(",\"services\":[");
    for (i, (short, s)) in r.info.services.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        let _ = write!(o, "{{\"short\":{short},\"id\":{},\"label\":", s.id);
        quoted(o, &s.label);
        let _ = write!(o, ",\"language\":{},\"code\":", s.language);
        quoted(o, &s.language_code);
        o.push_str(",\"country\":");
        quoted(o, &s.country);
        o.push_str(",\"text\":");
        quoted(o, &s.text);
        let _ = write!(o, ",\"closed\":{}", s.closed);
        if let Some(a) = &s.audio {
            let coding = match a.coding {
                Coding::Aac => "AAC",
                Coding::XheAac => "xHE-AAC",
                Coding::Other => "",
            };
            let octets = r.info.streams.get(a.stream as usize);
            let octets = octets.map_or(0, |s| s.0 + s.1);
            let (rate, frame) = a.output();
            let _ = write!(
                o,
                ",\"audio\":{{\"coding\":\"{coding}\",\"kbps\":{:.1},\"rate\":{rate},\"frame\":{frame},\"supported\":{}}}",
                octets as f32 * 8.0 / 400.0,
                a.specific_config().is_some(),
            );
        }
        o.push('}');
    }
    o.push_str("]}");
}

#[unsafe(no_mangle)]
pub extern "C" fn drm_buffer(n: usize) -> *mut Complex32 {
    STATE.with_borrow_mut(|s| {
        s.input.resize(n, Complex32::default());
        s.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn drm_push(n: usize) -> usize {
    STATE.with_borrow_mut(|s| {
        let n = n.min(s.input.len());
        s.frames.clear();
        let frames = &mut s.frames;
        s.receiver.push(&s.input[..n], &mut |_, e| {
            if let Event::Audio(f, good) = e {
                let head = f.len() as u32 | (good as u32) << 31;
                frames.extend(head.to_le_bytes());
                frames.extend(f);
            }
        });
        let r = &s.receiver;
        let audio = r.heard().and_then(|h| r.info.services.get(&h));
        let audio = audio.and_then(|v| v.audio.as_ref());
        s.config = audio.and_then(|a| a.specific_config()).unwrap_or_default();
        status(r, &mut s.status);
        let all = &r.demodulator.shown;
        s.cells.clear();
        s.cells
            .extend(all.iter().step_by(all.len().div_ceil(CELLS).max(1)));
        s.frames.len()
    })
}

macro_rules! out {
    ($ptr:ident, $len:ident, $field:ident, $t:ty) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn $ptr() -> *const $t {
            STATE.with_borrow(|s| s.$field.as_ptr() as *const $t)
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn $len() -> usize {
            STATE.with_borrow(|s| s.$field.len())
        }
    };
}
out!(drm_frames, drm_frames_len, frames, u8);
out!(drm_config, drm_config_len, config, u8);
out!(drm_status, drm_status_len, status, u8);
out!(drm_cells, drm_cells_len, cells, Complex32);

#[unsafe(no_mangle)]
pub extern "C" fn drm_service(i: u32) {
    STATE.with_borrow_mut(|s| s.receiver.service = (i < 4).then_some(i as u8));
}

#[unsafe(no_mangle)]
pub extern "C" fn drm_reset() {
    STATE.with_borrow_mut(|s| {
        *s = State {
            input: std::mem::take(&mut s.input),
            ..State::default()
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_is_json() {
        let mut r = Receiver::new();
        let s = r.info.services.entry(1).or_default();
        s.label = "A \"B\" \\ \u{1}é".into();
        s.id = 5;
        let mut o = String::new();
        status(&r, &mut o);
        assert!(o.contains("\"label\":\"A \\\"B\\\" \\\\ \\u0001é\""), "{o}");
        assert_eq!(o.matches('{').count(), o.matches('}').count());
        assert!(o.starts_with("{\"locked\":false,\"mode\":null"));
    }
}
