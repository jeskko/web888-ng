// SPDX-License-Identifier: GPL-3.0-or-later
//! Who is on PACTOR: calls (whom, and by whom once the call is answered) and
//! the signals of stations that are free. All its versions set their links
//! up the same way, in PACTOR-1's 200 Hz frequency shift. **Not what they
//! say**: nothing of a link but its first packet is read, which is the
//! caller's address, and the crate knows only the letters of call signs.
//!
//! * [`demod`]: audio to calls, anywhere in the passband.
//! * [`text`]: the addresses in them.
//! * [`synth`]: calls for tests.
//!
//! PACTOR-1 after the protocol description by the ARRL (S. L. Karty, after
//! Helfert and Strate, QEX 10/1991); robust calls and free signals after the
//! protocol notes of the hfmodem project (CC BY 4.0).

pub mod demod;
pub mod synth;
pub mod text;
mod tones;

pub use demod::{Decoder, Heard, Kind};

/// Audio rate the decoder takes (Hz).
pub const RATE: f64 = 12_000.0;
