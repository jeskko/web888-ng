// SPDX-License-Identifier: GPL-3.0-or-later
//! The levels' tables. A bandwidth's levels are drawn one after the other
//! from the same generator, so those not received here (PSK, OFDM) must be
//! drawn too, up to the last one wanted.

use crate::rnd::{Rnd, TABLES};

/// The row of the 500 Hz table that carries the call after a CQ.
pub const CALL: usize = 15;
/// Pilot tones a frame.
pub const PILOTS: usize = 24;

/// The turbo code's rate: this many information bits of so many sent, and
/// of each parity stream one bit in `period`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rate {
    info: usize,
    sent: usize,
    pub period: usize,
}

const fn rate(info: usize, sent: usize, period: usize) -> Rate {
    Rate { info, sent, period }
}
const R13: Rate = rate(1, 3, 1);
const R12: Rate = rate(1, 2, 2);
const R23: Rate = rate(2, 3, 4);
const R45: Rate = rate(4, 5, 8);
const R56: Rate = rate(5, 6, 10);

enum Row {
    /// One tone at a time.
    Tones {
        symbols: usize,
        /// Samples a symbol at 3 kS/s: tones are 3000/`sps` Hz apart.
        sps: usize,
        first: usize,
        last: usize,
        step: usize,
        bits: usize,
        rate: Rate,
    },
    /// Several carriers: only drawn.
    Carriers {
        symbols: usize,
        carriers: usize,
        markers: usize,
        coded: usize,
        rate: Rate,
        /// QAM: the first carrier's number, which the markers depend on.
        qam: Option<usize>,
    },
}

const fn tones(
    symbols: usize,
    sps: usize,
    at: (usize, usize),
    step: usize,
    bits: usize,
    rate: Rate,
) -> Row {
    Row::Tones {
        symbols,
        sps,
        first: at.0,
        last: at.1,
        step,
        bits,
        rate,
    }
}
const fn psk(symbols: usize, carriers: usize, markers: usize, bits: usize) -> Row {
    Row::Carriers {
        symbols,
        carriers,
        markers,
        coded: carriers * (symbols - 2 - markers) * bits,
        rate: R12,
        qam: None,
    }
}
const fn ofdm(symbols: usize, coded: usize, rate: Rate, qam: Option<usize>) -> Row {
    Row::Carriers {
        symbols,
        carriers: 11,
        markers: 4,
        coded,
        rate,
        qam,
    }
}

const W500: &[Row] = &[
    tones(125, 128, (54, 74), 2, 3, R13),
    tones(229, 64, (27, 37), 1, 3, R13),
    tones(227, 64, (27, 37), 1, 3, R12),
    psk(394, 2, 18, 1),
    psk(395, 2, 18, 2),
    psk(376, 3, 12, 2),
    ofdm(150, 3168, R12, None),
    ofdm(150, 3168, R23, None),
    ofdm(150, 3168, R45, None),
    ofdm(150, 4752, R23, None),
    ofdm(150, 4752, R45, None),
    ofdm(155, 5720, R56, Some(27)),
    ofdm(155, 7150, R45, Some(27)),
    psk(451, 2, 18, 2),
    tones(93, 128, (54, 74), 2, 3, R13),
];
const W2300: &[Row] = &[
    tones(125, 128, (33, 96), 2, 3, R13),
    tones(229, 64, (17, 48), 2, 3, R13),
    tones(229, 64, (17, 48), 2, 4, R12),
    tones(396, 32, (9, 24), 1, 4, R12),
];
const W2750: &[Row] = &[
    tones(125, 128, (24, 103), 2, 3, R13),
    tones(229, 64, (12, 51), 2, 3, R13),
    tones(229, 64, (12, 51), 2, 4, R12),
    tones(396, 32, (6, 25), 1, 4, R12),
];

/// A tone-shift level.
#[derive(Clone, Debug)]
pub struct Level {
    pub bandwidth: u16,
    pub number: usize,
    /// Tones a frame.
    pub symbols: usize,
    pub sps: usize,
    pub first: usize,
    pub last: usize,
    pub bits: usize,
    pub rate: Rate,
    /// The tone of each symbol for each value it can have.
    pub tones: Vec<Vec<u16>>,
    /// The symbols known beforehand, and their values.
    pub pilots: Vec<(usize, usize)>,
    /// The coded bit each sent bit is, and the turbo code's interleaver.
    pub channel: Vec<u16>,
    pub turbo: Vec<u16>,
}

impl Level {
    /// Between two tones (Hz).
    pub fn spacing(&self) -> f64 {
        3000.0 / self.sps as f64
    }
    /// How long a frame lasts (s).
    pub fn seconds(&self) -> f64 {
        self.symbols as f64 / self.spacing()
    }
    /// Its bytes, with the checksum.
    pub fn bytes(&self) -> usize {
        self.turbo.len() / 8
    }
    /// The symbols that carry data, in order.
    pub fn data(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.symbols).filter(|i| !self.pilots.iter().any(|p| p.0 == *i))
    }
}

/// The tone-shift levels of a bandwidth (500, 2300 or 2750 Hz); of 500 Hz
/// also the frame with the call after a CQ.
pub fn levels(bandwidth: u16) -> Vec<Level> {
    let rows = match bandwidth {
        500 => W500,
        2300 => W2300,
        _ => W2750,
    };
    let mut r = Rnd(TABLES);
    let mut out = vec![];
    for (i, row) in rows.iter().enumerate() {
        match *row {
            Row::Carriers {
                symbols,
                carriers,
                markers,
                coded,
                rate,
                qam,
            } => {
                r.permutation(coded);
                r.permutation((coded - 12) / rate.sent * rate.info);
                for _ in 0..carriers {
                    let mut seen = vec![];
                    while seen.len() < markers {
                        let v = match qam {
                            Some(_) => r.draw((symbols as u32 - 3) / 8),
                            None => r.draw(symbols as u32 - 8),
                        };
                        if !seen.contains(&v) {
                            seen.push(v);
                        }
                    }
                }
            }
            Row::Tones {
                symbols,
                sps,
                first,
                last,
                step,
                bits,
                rate,
            } => {
                let sent = symbols - 1;
                let coded = (sent - PILOTS) * bits;
                let channel = r.permutation(coded);
                let turbo = r.permutation((coded - 12) / rate.sent * rate.info);
                let bins = last - first + 1;
                let places = if step > 1 { bins / step + 1 } else { bins };
                let tones = (0..sent)
                    .map(|i| {
                        let odd = usize::from(step > 1 && i % 2 == 0);
                        let hop = odd + step * r.draw(places as u32) as usize;
                        (0..1 << bits)
                            .map(|v| (first + (hop + step * v) % bins) as u16)
                            .collect()
                    })
                    .collect();
                let inc = (symbols - 2) as f32 / PILOTS as f32;
                let mut at = 1.0f32;
                let pilots = (0..PILOTS)
                    .map(|_| {
                        at += inc;
                        (at as usize - 2, (1 << bits) / 8 * r.draw(8) as usize)
                    })
                    .collect();
                out.push(Level {
                    bandwidth,
                    number: i + 1,
                    symbols: sent,
                    sps,
                    first,
                    last,
                    bits,
                    rate,
                    tones,
                    pilots,
                    channel,
                    turbo,
                });
            }
        }
    }
    out
}
