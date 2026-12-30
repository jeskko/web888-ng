// SPDX-License-Identifier: GPL-3.0-or-later
//! Who is on VARA HF: beacons, CQs, calls and the openings of links, with
//! the stations' call signs and, in beacons, their locators. **Not what
//! they say**: the bytes of any other frame are dropped here and never leave
//! the crate, a [`Frame::Data`] and their number is all that is left of them.
//! The feature `contents` (the browser's build only) has
//! `Decoder::keep_contents`, off until asked for.
//!
//! VARA has no published specification. This follows vara-by-ear (MIT,
//! Copyright (c) 2026 whatthebaud; `NOTICE-vara-by-ear.md`), which worked
//! the format out from recordings.
//!
//! * [`rnd`]: the generator everything is drawn from.
//! * [`level`]: the tables of the tone-shift levels (one tone at a time).
//! * [`turbo`]: the turbo code.
//! * [`demod`]: audio to frames with a good checksum.
//! * [`frame`]: the stations a frame names.
//! * `phrases` (with `contents`): the text of compressed frames.
//! * [`synth`]: frames for tests.

pub mod demod;
pub mod frame;
pub mod level;
#[cfg(feature = "contents")]
pub mod phrases;
pub mod rnd;
pub mod synth;
pub mod turbo;

pub use demod::{Decoder, Heard};
pub use frame::Frame;

/// Audio rate the decoder takes (USB, Hz). VARA's middle is at 1500 Hz.
pub const RATE: f64 = 12_000.0;

/// CRC-16/GENIBUS.
pub fn crc16(b: &[u8]) -> u16 {
    !b.iter().fold(0xffff, |c, &y| {
        (0..8).fold(c ^ (y as u16) << 8, |c, _| {
            if c & 0x8000 != 0 {
                c << 1 ^ 0x1021
            } else {
                c << 1
            }
        })
    })
}
