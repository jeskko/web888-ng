// SPDX-License-Identifier: GPL-3.0-or-later
//! Who calls whom on PACTOR (web888-pactor) for the web UI: built for
//! wasm32-unknown-unknown (`scripts/build-wasm.sh`) and run in a Web
//! Worker (`ui/src/pactor/worker.ts`). A plain C ABI, one channel per
//! instance:
//!
//! * `pactor_buffer(n)`: room for n samples (12 kHz mono f32)
//! * `pactor_push(n)`: runs them through; returns the length of the JSON at
//!   `pactor_output()` when a call was heard, else 0:
//!   `{"calls":[...],"now"}`, each `{"t","end","hz","snr","kind","to",
//!   "from"}`: `hz` the middle of its tones, `kind` "call", "robust" or
//!   "free", `to` the station called, `from` the one on the air (null until
//!   it is known; then the call comes again, with the same `t` and `hz`).
//!   Times in s since the reset
//! * `pactor_reset()`: a new stream (after retuning)

use std::cell::RefCell;
use std::fmt::Write;
use web888_pactor::{Decoder, Heard, Kind, RATE};

struct State {
    dec: Decoder,
    samples: u64,
    input: Vec<f32>,
    output: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        dec: Decoder::hf(),
        samples: 0,
        input: Vec::new(),
        output: String::new(),
    });
}

/// (Call signs: letters, digits, "-" and "/" only.)
fn quoted(s: Option<&str>) -> String {
    s.map_or("null".into(), |s| format!("\"{s}\""))
}

/// The JSON of what was heard.
pub fn to_json(heard: &[Heard], now: f64) -> String {
    let mut s = String::from("{\"calls\":[");
    for (i, h) in heard.iter().enumerate() {
        let kind = match h.kind {
            Kind::Call => "call",
            Kind::Robust => "robust",
            Kind::Free => "free",
        };
        let _ = write!(
            s,
            "{}{{\"t\":{:.2},\"end\":{:.2},\"hz\":{:.0},\"snr\":{:.1},\"kind\":\"{kind}\",\"to\":{},\"from\":{}}}",
            if i > 0 { "," } else { "" },
            h.start,
            h.end,
            h.freq,
            h.snr,
            quoted(h.to.as_deref()),
            quoted(h.from.as_deref()),
        );
    }
    let _ = write!(s, "],\"now\":{now:.2}}}");
    s
}

#[unsafe(no_mangle)]
pub extern "C" fn pactor_buffer(n: usize) -> *mut f32 {
    STATE.with_borrow_mut(|s| {
        s.input.resize(n, 0.0);
        s.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pactor_push(n: usize) -> usize {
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
pub extern "C" fn pactor_output() -> *const u8 {
    STATE.with_borrow(|s| s.output.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn pactor_reset() {
    STATE.with_borrow_mut(|s| {
        s.dec = Decoder::hf();
        s.samples = 0;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use web888_pactor::synth;

    #[test]
    fn a_call_and_then_its_caller() {
        pactor_reset();
        let mut x = vec![0.0; 9 * 12_000];
        for i in 0..3 {
            let at = 2.0 + 1.25 * i as f64;
            synth::add(
                &mut x,
                at,
                &synth::call("N0CALL", false),
                1500.0,
                i == 1,
                0.1,
            );
        }
        let p = synth::packet("1k1abc\r", 1, false);
        synth::add(&mut x, 5.75, &p, 1500.0, true, 0.1);
        synth::add_noise(&mut x, 0.1, 10.0, 4);
        let mut got = vec![];
        for c in x.chunks(1200) {
            let p = pactor_buffer(c.len());
            // SAFETY: pactor_buffer made room for them
            unsafe { std::slice::from_raw_parts_mut(p, c.len()) }.copy_from_slice(c);
            if pactor_push(c.len()) > 0 {
                got.push(STATE.with_borrow(|s| s.output.clone()));
            }
        }
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].starts_with("{\"calls\":[{\"t\":2.0"), "{}", got[0]);
        assert!(got[0].contains("\"kind\":\"call\",\"to\":\"N0CALL\",\"from\":null}]"));
        assert!(
            got[1].contains("\"to\":\"N0CALL\",\"from\":\"K1ABC\"}]"),
            "{}",
            got[1]
        );
    }
}
