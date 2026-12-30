// SPDX-License-Identifier: GPL-3.0-or-later
//! Who is on packet radio (AX.25 with HDLC framing): 300 Bd on HF, 200 Hz
//! shift, at any place in the passband; 1200 Bd (Bell 202) on VHF FM.
//! Each frame names its sender, whom it is for and its digipeaters; an APRS
//! frame may say where its sender is. **Not what they say**: the text of a
//! frame is dropped here and never leaves the crate, but for its length. The
//! feature `contents` (the browser's build only) has
//! `Decoder::keep_contents`, off until asked for.
//!
//! * [`demod`]: audio to frames with a good checksum.
//! * [`frame`]: the stations and the position of a frame.
//! * [`synth`]: frames for tests.
//!
//! After the AX.25 2.2 and APRS 1.0.1 specifications (TAPR).

pub mod demod;
pub mod frame;
pub mod synth;

pub use demod::{Decoder, Heard, Modem};
pub use frame::{Frame, Kind};

/// Audio rate the decoder takes (Hz).
pub const RATE: f64 = 12_000.0;

/// HDLC's checksum (CRC-16/X-25) without its last inversion: `0xf0b8` over
/// a frame with a good one.
fn crc(b: &[u8]) -> u16 {
    b.iter().fold(0xffff, |c, &y| {
        (0..8).fold(c ^ y as u16, |c, _| {
            if c & 1 != 0 { c >> 1 ^ 0x8408 } else { c >> 1 }
        })
    })
}
