// SPDX-License-Identifier: GPL-3.0-or-later
//! Who is on packet radio (web888-ax25) for the web UI: built for
//! wasm32-unknown-unknown (`scripts/build-wasm.sh`) and run in a Web
//! Worker (`ui/src/packet/worker.ts`). A plain C ABI, one channel per
//! instance:
//!
//! * `ax25_buffer(n)`: room for n samples (12 kHz mono f32)
//! * `ax25_push(n)`: runs them through; returns the length of the JSON at
//!   `ax25_output()` when a frame was heard, else 0:
//!   `{"frames":[...],"now"}`, each `{"t","end","hz","snr","kind","from",
//!   "to","via","heard","pos","what","bytes","data"}`: `hz` the middle of its tones, `kind`
//!   "beacon", "call" or "link" (within one), `via` the digipeater that
//!   repeated it last, `heard` the station that was on the air (null when it
//!   went by an alias), `pos` the sender's, `what` the frame's type ("UI", "I S3 R5"),
//!   `bytes` of text. Times in s since the reset
//! * `ax25_reset(vhf)`: a new stream (after retuning): 300 Bd anywhere in an
//!   SSB passband, or 1200 Bd on FM
//! * `ax25_contents(on)`: whether frames come with what they say, as hex in
//!   `data` (else null; off at first)

use std::cell::RefCell;
use std::fmt::Write;
use web888_ax25::{Decoder, Heard, Kind, Modem, RATE};

struct State {
    dec: Decoder,
    samples: u64,
    contents: bool,
    input: Vec<f32>,
    output: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        dec: Decoder::hf(),
        samples: 0,
        contents: false,
        input: Vec::new(),
        output: String::new(),
    });
}

/// (Addresses: letters, digits and "-" only.)
fn quoted(s: Option<&str>) -> String {
    s.map_or("null".into(), |s| format!("\"{s}\""))
}

impl State {
    fn set_contents(&mut self) {
        #[cfg(any(target_arch = "wasm32", test))]
        self.dec.keep_contents(self.contents);
    }
}

/// What a frame says, in hex: only in the browser (and tests).
fn data(h: &Heard) -> String {
    #[cfg(any(target_arch = "wasm32", test))]
    if !h.frame.content.is_empty() {
        let hex: String = h.frame.content.iter().map(|b| format!("{b:02x}")).collect();
        return format!("\"{hex}\"");
    }
    let _ = h;
    "null".into()
}

/// The JSON of what was heard.
pub fn to_json(heard: &[Heard], now: f64) -> String {
    let mut s = String::from("{\"frames\":[");
    for (i, h) in heard.iter().enumerate() {
        let f = &h.frame;
        let kind = match f.kind {
            Kind::Beacon => "beacon",
            Kind::Connect => "call",
            Kind::Traffic => "link",
        };
        let via = f.via.iter().rev().find(|v| v.1).map(|v| v.0.as_str());
        let _ = write!(
            s,
            "{}{{\"t\":{:.2},\"end\":{:.2},\"hz\":{:.0},\"snr\":{:.1},\"kind\":\"{kind}\",\"from\":{},\"to\":{},\"via\":{},\"heard\":{},\"pos\":{},\"what\":\"{}\",\"bytes\":{},\"data\":{}}}",
            if i > 0 { "," } else { "" },
            h.start,
            h.end,
            h.freq,
            h.snr,
            quoted(Some(&f.from)),
            quoted(Some(&f.to)),
            quoted(via),
            quoted(f.heard()),
            f.position
                .map_or("null".into(), |(a, b)| format!("[{a:.4},{b:.4}]")),
            f.what(),
            f.bytes,
            data(h),
        );
    }
    let _ = write!(s, "],\"now\":{now:.2}}}");
    s
}

#[unsafe(no_mangle)]
pub extern "C" fn ax25_buffer(n: usize) -> *mut f32 {
    STATE.with_borrow_mut(|s| {
        s.input.resize(n, 0.0);
        s.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn ax25_push(n: usize) -> usize {
    STATE.with_borrow_mut(|s| {
        let n = n.min(s.input.len());
        s.samples += n as u64;
        let heard = s.dec.push(&s.input[..n]);
        if heard.is_empty() {
            return 0;
        }
        s.output = to_json(&heard, s.samples as f64 / RATE);
        s.output.len()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn ax25_output() -> *const u8 {
    STATE.with_borrow(|s| s.output.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn ax25_reset(vhf: u32) {
    STATE.with_borrow_mut(|s| {
        s.dec = match vhf {
            0 => Decoder::hf(),
            _ => Decoder::new(Modem::Bell202, 1700.0, 1700.0),
        };
        s.samples = 0;
        s.set_contents();
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn ax25_contents(on: u32) {
    STATE.with_borrow_mut(|s| {
        s.contents = on != 0;
        s.set_contents();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use web888_ax25::synth;

    #[test]
    fn a_position_by_a_digipeater() {
        for (vhf, m, on) in [(0, Modem::Hf, 0), (1, Modem::Bell202, 1)] {
            ax25_contents(on);
            ax25_reset(vhf);
            let info = b"\xf0!4221.00N/07159.00W-";
            let f = synth::frame("N0CALL-7", "APRS", &[("K1ABC-1", true)], 3, info);
            let mut x = vec![0.0; 9000];
            x.extend(synth::audio(m, &f, 1700.0, 0.1));
            x.extend(vec![0.0; 6000]);
            synth::add_noise(&mut x, 0.1, 20.0, 4);
            let mut last = String::new();
            for c in x.chunks(1200) {
                let p = ax25_buffer(c.len());
                // SAFETY: ax25_buffer made room for them
                unsafe { std::slice::from_raw_parts_mut(p, c.len()) }.copy_from_slice(c);
                if ax25_push(c.len()) > 0 {
                    last = STATE.with_borrow(|s| s.output.clone());
                }
            }
            assert!(
                last.contains("\"kind\":\"beacon\",\"from\":\"N0CALL-7\",\"to\":\"APRS\",\"via\":\"K1ABC-1\",\"heard\":\"K1ABC-1\",\"pos\":[42.3500,-71.9833],\"what\":\"UI\",\"bytes\":20,\"data\":"),
                "{last}"
            );
            // what it says: only when asked for
            let data = match on {
                0 => "\"data\":null}",
                _ => "\"data\":\"21343232312e30304e2f30373135392e3030572d\"}",
            };
            assert!(last.contains(data), "{last}");
        }
    }
}
