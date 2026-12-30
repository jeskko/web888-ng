// SPDX-License-Identifier: GPL-3.0-or-later
//! Who is on VARA HF (web888-vara) for the web UI: built for
//! wasm32-unknown-unknown (`scripts/build-wasm.sh`) and run in a Web
//! Worker (`ui/src/vara/worker.ts`). A plain C ABI, one channel per
//! instance:
//!
//! * `vara_buffer(n)`: room for n samples (12 kHz mono f32, USB)
//! * `vara_push(n)`: runs them through; returns the length of the JSON at
//!   `vara_output()` when a frame was heard, else 0:
//!   `{"frames":[...],"now"}`, each `{"t","end","off","snr","bw","level",
//!   "bytes","compressed","kind","from","to","grid","pos","data","expanded"}`: `off`
//!   how far off the usual place (Hz), `bw` 500, 2300 or 2750 Hz, `bytes`
//!   how many it carries, `kind` "beacon", "cq", "to", "open" (a link
//!   opens) or "data" (traffic: only that there was some), the others null
//!   where not said. Times in s since the reset
//! * `vara_reset()`: a new stream (after retuning)
//! * `vara_contents(on)`: whether frames come with what they say, as hex in
//!   `data` (else null; off at first); `expanded` with a compressed one's
//!   text there

use std::cell::RefCell;
use std::fmt::Write;
use web888_vara::{Decoder, Frame, Heard, RATE};

struct State {
    dec: Decoder,
    samples: u64,
    contents: bool,
    input: Vec<f32>,
    output: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        dec: Decoder::default(),
        samples: 0,
        contents: false,
        input: Vec::new(),
        output: String::new(),
    });
}

/// (Calls, group names and locators: letters, digits, "-" and "/" only.)
fn quoted(s: Option<&str>) -> String {
    s.map_or("null".into(), |s| format!("\"{s}\""))
}

impl State {
    fn set_contents(&mut self) {
        #[cfg(any(target_arch = "wasm32", test))]
        self.dec.keep_contents(self.contents);
    }
}

/// What a frame says, in hex, and whether it was expanded: only in the browser (and tests).
fn data(h: &Heard) -> String {
    #[cfg(any(target_arch = "wasm32", test))]
    if !h.content.is_empty() {
        let hex: String = h.content.iter().map(|b| format!("{b:02x}")).collect();
        return format!("\"data\":\"{hex}\",\"expanded\":{}", h.expanded);
    }
    let _ = h;
    "\"data\":null,\"expanded\":false".into()
}

/// The JSON of what was heard.
pub fn to_json(heard: &[Heard], now: f64) -> String {
    let mut s = String::from("{\"frames\":[");
    for (i, h) in heard.iter().enumerate() {
        let (kind, to, at) = match &h.frame {
            Frame::Beacon { .. } => ("beacon", None, None),
            Frame::Cq { .. } => ("cq", None, None),
            Frame::To { to, position, .. } => ("to", Some(to.as_str()), *position),
            Frame::Open { .. } => ("open", None, None),
            Frame::Data => ("data", None, None),
        };
        let _ = write!(
            s,
            "{}{{\"t\":{:.2},\"end\":{:.2},\"off\":{:.1},\"snr\":{:.1},\"bw\":{},\"level\":{},\"bytes\":{},\"compressed\":{},\"kind\":\"{kind}\",\"from\":{},\"to\":{},\"grid\":{},\"pos\":{},{}}}",
            if i > 0 { "," } else { "" },
            h.start,
            h.end,
            h.offset,
            h.snr,
            h.bandwidth,
            h.level,
            h.bytes,
            h.compressed,
            quoted(h.frame.from()),
            quoted(to),
            quoted(h.frame.grid()),
            at.map_or("null".into(), |(a, b)| format!("[{a:.4},{b:.4}]")),
            data(h),
        );
    }
    let _ = write!(s, "],\"now\":{now:.2}}}");
    s
}

#[unsafe(no_mangle)]
pub extern "C" fn vara_buffer(n: usize) -> *mut f32 {
    STATE.with_borrow_mut(|s| {
        s.input.resize(n, 0.0);
        s.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn vara_push(n: usize) -> usize {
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
pub extern "C" fn vara_output() -> *const u8 {
    STATE.with_borrow(|s| s.output.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn vara_reset() {
    STATE.with_borrow_mut(|s| {
        s.dec = Decoder::default();
        s.samples = 0;
        s.set_contents();
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn vara_contents(on: u32) {
    STATE.with_borrow_mut(|s| {
        s.contents = on != 0;
        s.set_contents();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use web888_vara::{level, synth};

    fn hear(body: &[u8]) -> String {
        let l = &level::levels(500)[1];
        let mut x = vec![0.0; 9000];
        x.extend(synth::audio(l, &synth::tones(l, body), 0.0, 0.1));
        x.extend(vec![0.0; 6000]);
        synth::add_noise(&mut x, synth::sigma(0.1, 5.0), 4);
        let mut last = String::new();
        for c in x.chunks(1200) {
            let p = vara_buffer(c.len());
            // SAFETY: vara_buffer made room for them
            unsafe { std::slice::from_raw_parts_mut(p, c.len()) }.copy_from_slice(c);
            if vara_push(c.len()) > 0 {
                last = STATE.with_borrow(|s| s.output.clone());
            }
        }
        last
    }

    #[test]
    fn a_beacon() {
        let last = hear(&synth::chat(2, "N0CALL", "FN42aa", 23));
        assert!(
            last.contains("\"bw\":500,\"level\":2,\"bytes\":19,\"compressed\":false,\"kind\":\"beacon\",\"from\":\"N0CALL\",\"to\":null,\"grid\":\"FN42aa\",\"pos\":null,\"data\":null,\"expanded\":false}"),
            "{last}"
        );
    }

    #[test]
    fn compressed_text() {
        let mut body = vec![
            0x3b, 0x73, 0x18, 0xfd, 0xfa, 0x69, 0xe3, 0x9e, 0x16, 0x43, 0xee, 0x5e, 0x9e, 0xee,
            0xc6, 0xd6, 0x2e, 0x29, 0xa0, 0x14,
        ];
        body.resize(22, 0);
        body.push(0x20);
        vara_contents(1);
        let last = hear(&body);
        let hex: String = b"Hello test, 73 de N0CALL\r"
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let want = format!("\"data\":\"{hex}\",\"expanded\":true}}");
        assert!(
            last.contains("\"compressed\":true") && last.contains(&want),
            "{last}"
        );
        vara_contents(0);
        let last = hear(&body);
        assert!(last.contains("\"data\":null,\"expanded\":false}"), "{last}");
    }

    #[test]
    fn contents_only_when_asked_for() {
        let mut body = b"\x01see you\x14".to_vec();
        body.resize(23, 0);
        let none = "\"bytes\":8,\"compressed\":false,\"kind\":\"data\",\"from\":null,\"to\":null,\"grid\":null,\"pos\":null,\"data\":null,\"expanded\":false}";
        let last = hear(&body);
        assert!(last.contains(none), "{last}");
        // (it stays on over a retuning)
        vara_contents(1);
        vara_reset();
        let last = hear(&body);
        assert!(
            last.contains("\"data\":\"0173656520796f75\",\"expanded\":false}"),
            "{last}"
        );
        vara_contents(0);
        let last = hear(&body);
        assert!(last.contains(none), "{last}");
    }
}
