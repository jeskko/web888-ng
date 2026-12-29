// SPDX-License-Identifier: GPL-3.0-or-later
//! 2G ALE (automatic link establishment, MIL-STD-188-141B appendix A):
//! HF radios calling each other and sounding, 8-FSK at 125 Bd. Written
//! from the standard.
//!
//! * [`word`]: the 24-bit words, their Golay code and interleaving.
//! * [`demod`]: audio to words, wherever in the passband the tones are.
//! * [`frame`]: a transmission's words to who calls whom, and what else
//!   they say.
//! * [`synth`]: transmissions for tests.

pub mod demod;
pub mod frame;
pub mod synth;
pub mod word;

pub use demod::{Decoder, Transmission};
pub use frame::{Frame, Kind};
pub use word::{Preamble, Word};

/// Audio rate the decoder takes (USB, Hz).
pub const RATE: f64 = 12_000.0;
/// Symbols a second.
pub const BAUD: f64 = 125.0;
/// Between the tones (Hz).
pub const SPACING: f64 = 250.0;
/// The lowest tone, at audio, when tuned right (Hz).
pub const TONE0: f64 = 750.0;
/// Symbols of a word as sent (three times): 392 ms.
pub const WORD_SYMBOLS: usize = 49;
