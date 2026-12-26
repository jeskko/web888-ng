// SPDX-License-Identifier: GPL-3.0-or-later
//! The FreeDV RADE V2 receiver (web888-rade) for the web UI: built for
//! wasm32-unknown-unknown (`scripts/build-wasm.sh`) and run in a Web
//! Worker. A plain C ABI, one receiver per instance:
//!
//! * `rade_buffer(n)`: room for n samples (12 kHz mono f32)
//! * `rade_push(n)`: runs them through; returns how many samples to be
//!   heard (16 kHz mono f32) are at `rade_audio()`: the speech while in
//!   sync, else the radio's own sound or silence
//! * `rade_quiet(on)`: silence (1) or the radio (0) while not in sync
//! * `rade_status()`: 7 floats: in sync (0/1), SNR (dB in 3 kHz), offset
//!   (Hz), mistuned (-1, 0, 1: too high; then the offset is to 94 Hz), overs heard, the data channel's last soft
//!   bit, timing (samples)
//! * `rade_call()`, `rade_call_len()`: what the over's sender calls itself
//!   (ASCII, a call sign in practice); empty until known
//! * `rade_reset()`: a new stream (after retuning)

use std::cell::RefCell;
use web888_rade::{Between, Receiver};

struct State {
    receiver: Receiver,
    input: Vec<f32>,
    audio: Vec<f32>,
    status: [f32; 7],
}

fn receiver(between: Between) -> Receiver {
    Receiver::new(between).expect("the built-in weights")
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        receiver: receiver(Between::Radio),
        input: Vec::new(),
        audio: Vec::new(),
        status: [0.0; 7],
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn rade_buffer(n: usize) -> *mut f32 {
    STATE.with_borrow_mut(|s| {
        s.input.resize(n, 0.0);
        s.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn rade_push(n: usize) -> usize {
    STATE.with_borrow_mut(|s| {
        let n = n.min(s.input.len());
        s.audio.clear();
        s.receiver.push(&s.input[..n], &mut s.audio);
        s.audio.len()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn rade_audio() -> *const f32 {
    STATE.with_borrow(|s| s.audio.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn rade_status() -> *const f32 {
    STATE.with_borrow_mut(|s| {
        let t = s.receiver.status();
        s.status = [
            t.sync as u8 as f32,
            t.snr,
            t.offset,
            t.mistuned as f32,
            s.receiver.overs() as f32,
            t.bit,
            t.timing,
        ];
        s.status.as_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn rade_call() -> *const u8 {
    STATE.with_borrow(|s| s.receiver.call().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn rade_call_len() -> usize {
    STATE.with_borrow(|s| s.receiver.call().len())
}

#[unsafe(no_mangle)]
pub extern "C" fn rade_quiet(on: u32) {
    STATE.with_borrow_mut(|s| {
        s.receiver.between = if on != 0 {
            Between::Silence
        } else {
            Between::Radio
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn rade_reset() {
    STATE.with_borrow_mut(|s| s.receiver = receiver(s.receiver.between));
}
