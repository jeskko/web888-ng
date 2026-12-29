// SPDX-License-Identifier: GPL-3.0-or-later
//! The 2G ALE decoder (web888-ale) for the web UI: built for
//! wasm32-unknown-unknown (`scripts/build-wasm.sh`) and run in a Web
//! Worker (`ui/src/ale/worker.ts`). A plain C ABI, one channel per
//! instance:
//!
//! * `ale_buffer(n)`: room for n samples (12 kHz mono f32, USB)
//! * `ale_push(n)`: runs them through; returns the length of the JSON at
//!   `ale_output()` when a transmission began, went on or ended, else 0:
//!   `{"tx":[...],"now"}`, each `{"id","t","end","hz","snr","words",
//!   "lost","done","kind","to":[...],"from","open","msg":[...],"cmd":[...],
//!   "crc","gaps"}`: the transmission so far (the same `id` replaces it);
//!   `hz` the lowest tone's audio frequency (750 when tuned right); `kind`
//!   "call", "sound" or "part"; `open` true for TIS, false for TWAS, else
//!   null; `lost` words of `words` not readable. Times in s since the reset
//! * `ale_reset()`: a new stream (after retuning)

use std::cell::RefCell;
use std::fmt::Write;
use web888_ale::{Decoder, Kind, Transmission, frame};

struct State {
    dec: Decoder,
    input: Vec<f32>,
    output: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        dec: Decoder::new(),
        input: Vec::new(),
        output: String::new(),
    });
}

fn esc(s: &mut String, t: &str) {
    s.push('"');
    for c in t.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(s, "\\u{:04x}", c as u32);
            }
            c => s.push(c),
        }
    }
    s.push('"');
}

fn list(s: &mut String, name: &str, v: &[String]) {
    let _ = write!(s, ",\"{name}\":[");
    for (i, x) in v.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        esc(s, x);
    }
    s.push(']');
}

/// The JSON of what's new.
pub fn to_json(tx: &[Transmission], now: f64) -> String {
    let mut s = String::from("{\"tx\":[");
    for (i, x) in tx.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let f = frame::read(&x.words);
        let _ = write!(
            s,
            "{{\"id\":{},\"t\":{:.2},\"end\":{:.2},\"hz\":{:.1},\"snr\":{:.1},\"words\":{},\"lost\":{},\"done\":{},\"kind\":\"{}\"",
            x.id,
            x.start,
            x.end,
            x.hz,
            x.snr,
            x.words.len(),
            x.words.iter().filter(|w| w.is_none()).count(),
            x.done,
            match f.kind {
                Kind::Call => "call",
                Kind::Sound => "sound",
                Kind::Part => "part",
            }
        );
        list(&mut s, "to", &f.to);
        s.push_str(",\"from\":");
        match &f.from {
            Some(a) => esc(&mut s, a),
            None => s.push_str("null"),
        }
        let _ = write!(
            s,
            ",\"open\":{}",
            f.open.map_or("null".to_string(), |o| o.to_string())
        );
        list(&mut s, "msg", &f.messages);
        list(&mut s, "cmd", &f.commands);
        let _ = write!(s, ",\"crc\":{},\"gaps\":{}}}", f.checked, f.gaps);
    }
    let _ = write!(s, "],\"now\":{now:.2}}}");
    s
}

#[unsafe(no_mangle)]
pub extern "C" fn ale_buffer(n: usize) -> *mut f32 {
    STATE.with_borrow_mut(|s| {
        s.input.resize(n, 0.0);
        s.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn ale_push(n: usize) -> usize {
    STATE.with_borrow_mut(|s| {
        let n = n.min(s.input.len());
        let tx = s.dec.push(&s.input[..n]);
        if tx.is_empty() {
            return 0;
        }
        s.output = to_json(&tx, s.dec.now());
        s.output.len()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn ale_output() -> *const u8 {
    STATE.with_borrow(|s| s.output.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn ale_reset() {
    STATE.with_borrow_mut(|s| s.dec = Decoder::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    use web888_ale::synth::{add_noise, address, audio, message, sigma};
    use web888_ale::word::{Preamble, Word};

    #[test]
    fn a_call() {
        let mut w = address(Preamble::To, "ABC");
        w.extend(message("SAY \"HI\""));
        w.push(Word::new(Preamble::Tis, "XYZ"));
        let mut x = vec![0.0; 9000];
        x.extend(audio(&w, 750.0, 0.1));
        x.extend(vec![0.0; 30_000]);
        add_noise(&mut x, sigma(0.1, 10.0), 4);
        let mut last = String::new();
        for c in x.chunks(1200) {
            let p = ale_buffer(c.len());
            // SAFETY: ale_buffer made room for them
            unsafe { std::slice::from_raw_parts_mut(p, c.len()) }.copy_from_slice(c);
            if ale_push(c.len()) > 0 {
                last = STATE.with_borrow(|s| s.output.clone());
            }
        }
        assert!(last.contains("\"done\":true,\"kind\":\"call\",\"to\":[\"ABC\"],\"from\":\"XYZ\",\"open\":true,\"msg\":[\"SAY \\\"HI\\\"\"],\"cmd\":[],\"crc\":false,\"gaps\":false}"), "{last}");
        assert!(last.contains("\"words\":5,\"lost\":0"), "{last}");
    }
}
