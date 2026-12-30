// SPDX-License-Identifier: GPL-3.0-or-later
//! Reed-Solomon identifiers (RSID, Patrick Lindecker F6CTE): fifteen of
//! sixteen tones, 10.77 Hz apart, 1.4 s in all, which fldigi, MultiPSK and
//! others send before a transmission to say what mode comes and exactly
//! where. The codes differ in twelve or more symbols, so one is not
//! taken for another.
//!
//! The mode numbers and the code's tables are fldigi's (`rsid.cxx`,
//! `rsid_defs.cxx`; GPL-3.0-or-later, © 2008-2012 Dave Freese W1HKJ, Stelios
//! Bounanos M0GLD, John Douyere VK2ETA).

use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::sync::Arc;

/// Audio rate (Hz).
pub const RATE: f64 = 12_000.0;
/// A symbol (samples; 1024 at 11025 Hz), the tones' distance (Hz), and how
/// often each symbol is looked at.
const SYMBOL: f64 = 1024.0 / 11_025.0 * RATE;
const TONE: f64 = 11_025.0 / 1024.0;
const STEPS: usize = 4;
const LEN: usize = 15;
/// Points of the transform (2.9 Hz apart).
const FFT: usize = 4096;
/// Places tried a tone.
const FINE: usize = 3;
/// Symbols of the fifteen that must be right. By chance noise has twelve of
/// some code about once a day, thirteen about once in two months.
const RIGHT: u8 = 13;

/// An identifier heard.
#[derive(Clone, Debug, PartialEq)]
pub struct Id {
    /// Seconds from the first sample to its end.
    pub end: f64,
    /// The middle of the signal that follows (audio Hz).
    pub hz: f64,
    pub code: u16,
    pub mode: &'static str,
    /// Of the fifteen symbols.
    pub right: u8,
}

const MODES: &[(u16, &str)] = &[
    (1, "BPSK31"),
    (2, "BPSK63"),
    (3, "QPSK63"),
    (4, "BPSK125"),
    (5, "QPSK125"),
    (7, "PSKFEC31"),
    (8, "PSK10"),
    (9, "MT63-500 long"),
    (10, "MT63-500 short"),
    (11, "MT63-500 very short"),
    (12, "MT63-1000 long"),
    (13, "MT63-1000 short"),
    (14, "MT63-1000 very short"),
    (15, "MT63-2000 long"),
    (17, "MT63-2000 short"),
    (18, "MT63-2000 very short"),
    (19, "PSKAM10"),
    (20, "PSKAM31"),
    (21, "PSKAM50"),
    (22, "PSK63F"),
    (23, "PSK220F"),
    (24, "CHIP64"),
    (25, "CHIP128"),
    (26, "CW"),
    (27, "CCW OOK 12"),
    (28, "CCW OOK 24"),
    (29, "CCW OOK 48"),
    (30, "CCW FSK 12"),
    (31, "CCW FSK 24"),
    (33, "CCW FSK 48"),
    (34, "PACTOR-1 FEC"),
    (35, "Packet 300"),
    (36, "Packet 1200"),
    (37, "RTTY ASCII-7"),
    (38, "RTTY ASCII-8"),
    (39, "RTTY 45"),
    (40, "RTTY 50"),
    (41, "RTTY 75"),
    (42, "AMTOR FEC"),
    (43, "Throb 1"),
    (44, "Throb 2"),
    (45, "Throb 4"),
    (46, "ThrobX 1"),
    (47, "ThrobX 2"),
    (49, "Contestia 8/250"),
    (50, "Contestia 16/500"),
    (51, "Contestia 32/1000"),
    (52, "Contestia 8/500"),
    (53, "Contestia 16/1000"),
    (54, "Contestia 4/500"),
    (55, "Contestia 4/250"),
    (56, "Voice"),
    (57, "MFSK16"),
    (60, "MFSK8"),
    (61, "RTTYM 8/250"),
    (62, "RTTYM 16/500"),
    (63, "RTTYM 32/1000"),
    (65, "RTTYM 8/500"),
    (66, "RTTYM 16/1000"),
    (67, "RTTYM 4/500"),
    (68, "RTTYM 4/250"),
    (69, "Olivia 8/250"),
    (70, "Olivia 16/500"),
    (71, "Olivia 32/1000"),
    (72, "Olivia 8/500"),
    (73, "Olivia 16/1000"),
    (74, "Olivia 4/500"),
    (75, "Olivia 4/250"),
    (76, "PAX"),
    (77, "PAX2"),
    (78, "DominoF"),
    (79, "FAX"),
    (81, "SSTV"),
    (84, "DominoEX 4"),
    (85, "DominoEX 5"),
    (86, "DominoEX 8"),
    (87, "DominoEX 11"),
    (88, "DominoEX 16"),
    (90, "DominoEX 22"),
    (92, "DominoEX 4 FEC"),
    (93, "DominoEX 5 FEC"),
    (97, "DominoEX 8 FEC"),
    (98, "DominoEX 11 FEC"),
    (99, "DominoEX 16 FEC"),
    (101, "DominoEX 22 FEC"),
    (104, "Feld Hell"),
    (105, "PSK Hell"),
    (106, "Hell 80"),
    (107, "FSK Hell 105"),
    (108, "FSK Hell 245"),
    (110, "QPSK31"),
    (113, "Packet 110"),
    (114, "ALE (141A)"),
    (116, "Olivia 8/1000"),
    (117, "Contestia 8/1000"),
    (119, "RTTYM 8/1000"),
    (123, "DTMF"),
    (125, "ALE400"),
    (126, "BPSK250"),
    (127, "QPSK250"),
    (131, "FDMDV"),
    (132, "JT65A"),
    (134, "JT65B"),
    (135, "JT65C"),
    (136, "THOR 4"),
    (137, "THOR 8"),
    (138, "THOR 16"),
    (139, "THOR 5"),
    (143, "THOR 11"),
    (145, "THOR 22"),
    (146, "ThrobX 4"),
    (147, "MFSK32"),
    (148, "MFSK11"),
    (152, "MFSK22"),
    (153, "Call ID"),
    (155, "Packet PSK1200"),
    (156, "Packet PSK250"),
    (159, "Packet PSK63"),
    (163, "Olivia 8/125"),
    (169, "Contestia 8/125"),
    (170, "RTTYM 8/125"),
    (172, "MIL-110A"),
    (173, "BPSK500"),
    (183, "PSK125R"),
    (186, "PSK250R"),
    (187, "PSK500R"),
    (191, "Contestia 64/2000"),
    (193, "Contestia 64/1000"),
    (194, "Contestia 64/500"),
    (201, "Contestia 32/2000"),
    (203, "Olivia 4/125"),
    (204, "Contestia 4/125"),
    (211, "Olivia 64/2000"),
    (214, "Olivia 8/2000"),
    (221, "Olivia 32/2000"),
    (229, "Olivia 4/1000"),
    (234, "Olivia 16/2000"),
    (238, "Olivia 4/2000"),
    (247, "Contestia 8/2000"),
    (254, "Contestia 4/2000"),
    (255, "Contestia 4/1000"),
    (259, "Contestia 16/2000"),
    (263, "end of transmission"),
    (275, "Contestia 16/250"),
    (450, "PSK63RX4"),
    (457, "PSK63RX5"),
    (458, "PSK63RX10"),
    (460, "PSK63RX20"),
    (462, "PSK63RX32"),
    (467, "PSK125RX4"),
    (497, "PSK125RX5"),
    (513, "PSK125RX10"),
    (519, "PSK125X12"),
    (522, "PSK125RX12"),
    (527, "PSK125RX16"),
    (529, "PSK250RX2"),
    (533, "PSK250RX3"),
    (539, "PSK250RX5"),
    (541, "PSK250X6"),
    (545, "PSK250RX6"),
    (551, "PSK250RX7"),
    (553, "PSK500RX2"),
    (558, "PSK500RX3"),
    (564, "PSK500RX4"),
    (566, "PSK500X2"),
    (569, "PSK500X4"),
    (570, "PSK1000"),
    (580, "PSK1000R"),
    (587, "PSK1000X2"),
    (595, "PSK1000RX2"),
    (604, "PSK800RX2"),
    (610, "PSK800X2"),
    (620, "MFSK64"),
    (625, "MFSK128"),
    (639, "THOR 25x4"),
    (649, "THOR 50x1"),
    (653, "THOR 50x2"),
    (658, "THOR 100"),
    (662, "DominoEX 44"),
    (681, "DominoEX 88"),
    (687, "MFSK31"),
    (691, "DominoEX Micro"),
    (693, "THOR Micro"),
    (1026, "MFSK64L"),
    (1029, "MFSK128L"),
    (1037, "8PSK125F"),
    (1038, "8PSK250F"),
    (1043, "8PSK500F"),
    (1047, "8PSK1000"),
    (1058, "8PSK1200F"),
    (1066, "8PSK125"),
    (1071, "8PSK250"),
    (1076, "8PSK500"),
    (1078, "8PSK1000F"),
    (1171, "IFKP"),
    (1239, "8PSK125FL"),
    (2052, "8PSK250FL"),
    (2053, "OFDM500F"),
    (2094, "OFDM750F"),
    (2110, "OFDM2000F"),
    (2118, "OFDM2000"),
];

/// Product in GF(16), modulo x^4 + x^3 + 1 (as fldigi's table).
fn times(a: u8, b: u8) -> u8 {
    let mut v = (0..4).fold(0, |v, i| if b >> i & 1 != 0 { v ^ a << i } else { v });
    for i in (4..7).rev() {
        if v >> i & 1 != 0 {
            v ^= 0b11001 << (i - 4);
        }
    }
    v
}

/// The tones of a mode's number.
pub fn tones(code: u16) -> [u8; LEN] {
    let mut s = [0; LEN];
    s[..3].copy_from_slice(&[(code >> 8) as u8, (code >> 4) as u8 & 15, code as u8 & 15]);
    for root in [2, 4, 8, 9, 11, 15, 7, 14, 5, 10, 13, 3] {
        for j in (1..LEN).rev() {
            s[j] = s[j - 1] ^ times(s[j], root);
        }
        s[0] = times(s[0], root);
    }
    s
}

pub struct Finder {
    fft: Arc<dyn Fft<f32>>,
    /// The signal's middle in tones from the lowest.
    middle: f64,
    /// Lowest places a frame's first tone may be at, in thirds of a tone.
    places: usize,
    /// For each symbol's place and tone, the modes that have it.
    having: Vec<Vec<u16>>,
    /// The strongest tone at each place, of the last rows.
    rows: Vec<Vec<u8>>,
    count: u64,
    x: Vec<f32>,
    x0: u64,
    best: Option<(u8, Id)>,
}

/// The lowest tone looked at (Hz).
const LOW: f64 = 150.0;

impl Finder {
    /// Audio up to `top` Hz. `lsb`: its spectrum is upside down.
    pub fn new(top: f64, lsb: bool) -> Finder {
        let mut having = vec![vec![]; LEN * 16];
        for (m, (code, _)) in MODES.iter().enumerate() {
            for (i, &t) in tones(*code).iter().enumerate() {
                let t = if lsb { 15 - t } else { t };
                having[i * 16 + t as usize].push(m as u16);
            }
        }
        Finder {
            fft: FftPlanner::new().plan_fft_forward(FFT),
            middle: if lsb { 8.0 } else { 7.0 },
            places: ((top - LOW) / TONE * FINE as f64) as usize - 15 * FINE,
            having,
            rows: vec![vec![]; LEN * STEPS],
            count: 0,
            x: vec![],
            x0: 0,
            best: None,
        }
    }

    /// A new stream.
    pub fn reset(&mut self) {
        self.count = 0;
        self.x.clear();
        self.x0 = 0;
        self.best = None;
    }

    pub fn push(&mut self, x: &[f32]) -> Vec<Id> {
        self.x.extend_from_slice(x);
        let mut out = vec![];
        loop {
            let at = (self.count as f64 * SYMBOL / STEPS as f64).round() as u64;
            let i = (at - self.x0) as usize;
            let n = SYMBOL as usize;
            if i + n > self.x.len() {
                self.x.drain(..i.min(self.x.len()));
                self.x0 = self.x0.max(at.min(self.x0 + i as u64));
                return out;
            }
            let row = self.row(i, n);
            let k = self.count as usize % self.rows.len();
            self.rows[k] = row;
            self.count += 1;
            out.extend(self.look());
        }
    }

    /// At each place the strongest of the sixteen tones from it up.
    fn row(&self, i: usize, n: usize) -> Vec<u8> {
        let mut b = vec![Complex32::ZERO; FFT];
        for (k, (b, x)) in b.iter_mut().zip(&self.x[i..i + n]).enumerate() {
            // (a half sine: the edges of a neighbour's symbols weigh less)
            let w = (std::f32::consts::PI * (k as f32 + 0.5) / n as f32).sin();
            b.re = x * (0.3 + 0.7 * w);
        }
        self.fft.process(&mut b);
        let hz = RATE / FFT as f64;
        let e: Vec<f32> = (0..self.places + 15 * FINE)
            .map(|p| b[((LOW + p as f64 * TONE / FINE as f64) / hz).round() as usize].norm_sqr())
            .collect();
        (0..self.places)
            .map(|p| {
                (0..16u8)
                    .max_by(|&a, &b| e[p + a as usize * FINE].total_cmp(&e[p + b as usize * FINE]))
                    .unwrap()
            })
            .collect()
    }

    fn look(&mut self) -> Option<Id> {
        let rows = self.rows.len() as u64;
        if self.count < rows {
            return None;
        }
        let mut votes = vec![0u8; MODES.len()];
        for p in 0..self.places {
            votes.fill(0);
            for i in 0..LEN {
                let r = self.count - rows + STEPS as u64 - 1 + (i * STEPS) as u64;
                let t = self.rows[(r % rows) as usize][p];
                for &m in &self.having[i * 16 + t as usize] {
                    votes[m as usize] += 1;
                }
            }
            let (m, &right) = votes.iter().enumerate().max_by_key(|v| v.1)?;
            // among equals the middle one: places and times nearby are right too
            if right >= RIGHT {
                let id = Id {
                    end: self.count as f64 * SYMBOL / STEPS as f64 / RATE + 0.75 * SYMBOL / RATE,
                    hz: LOW + p as f64 * TONE / FINE as f64 + self.middle * TONE,
                    code: MODES[m].0,
                    mode: MODES[m].1,
                    right,
                };
                if self.best.as_ref().is_none_or(|b| right > b.0) {
                    self.best = Some((right, id));
                }
            }
        }
        let now = self.count as f64 * SYMBOL / STEPS as f64 / RATE;
        let done = self
            .best
            .as_ref()
            .is_some_and(|b| now > b.1.end + 2.0 * SYMBOL / RATE);
        done.then(|| self.best.take().unwrap().1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audio of an identifier whose signal is at `hz`.
    fn audio(code: u16, hz: f64, lsb: bool, sigma: f32, seed: u64) -> Vec<f32> {
        let t = tones(code);
        let mut s = seed | 1;
        let mut uniform = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f32 / (1u64 << 53) as f32
        };
        let mut phase = 0.0;
        (0..48_000)
            .map(|n| {
                let i = (n as f64 - 9000.0) / SYMBOL;
                let mut v = 0.0;
                if i >= 0.0 && i < LEN as f64 {
                    let f = (t[i as usize] as f64 - 7.0) * TONE;
                    phase += std::f64::consts::TAU * (hz + if lsb { -f } else { f }) / RATE;
                    v = phase.sin();
                }
                let r = (-2.0 * (1.0 - uniform()).ln()).sqrt();
                v as f32 + sigma * r * (std::f32::consts::TAU * uniform()).cos()
            })
            .collect()
    }

    #[test]
    fn codes_are_far_apart() {
        for (i, a) in MODES.iter().enumerate() {
            assert_eq!(tones(a.0).len(), LEN);
            for b in &MODES[..i] {
                let (x, y) = (tones(a.0), tones(b.0));
                let same = x.iter().zip(&y).filter(|(x, y)| x == y).count();
                assert!(same <= 3, "{} {}: {same}", a.1, b.1);
            }
        }
    }

    #[test]
    fn heard_with_its_place() {
        for (k, &(code, mode)) in MODES.iter().enumerate().step_by(17) {
            let lsb = k % 2 == 1;
            let hz = 600.0 + 37.7 * k as f64 / 5.0;
            // -8 dB in 2500 Hz
            let x = audio(code, hz, lsb, 3.9, k as u64 + 1);
            let mut f = Finder::new(3000.0, lsb);
            let got: Vec<Id> = x.chunks(1000).flat_map(|c| f.push(c)).collect();
            assert_eq!(got.len(), 1, "{mode}: {got:?}");
            assert_eq!(got[0].mode, mode);
            assert!((got[0].hz - hz).abs() < 12.0, "{} {hz}", got[0].hz);
        }
    }

    /// `cargo test --release -p web888-sigid rsid -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn sensitivity() {
        for snr in (-20..=-6).step_by(2) {
            let sigma = (0.5 / 10f32.powf(snr as f32 / 10.0) * 6000.0 / 2500.0).sqrt();
            let n = (0..40u64)
                .filter(|&k| {
                    let x = audio(69, 1000.0 + 3.1 * k as f64, false, sigma, 77 * k + 5);
                    Finder::new(3000.0, false)
                        .push(&x)
                        .iter()
                        .any(|i| i.code == 69)
                })
                .count();
            print!(" {snr}:{n}/40");
        }
        println!();
        let mut f = Finder::new(3000.0, false);
        let began = std::time::Instant::now();
        let n: usize = (0..900)
            .map(|k| {
                f.push(&audio(1, -1e9, false, 1.0, k * 31 + 7)[..9000])
                    .len()
                    + f.push(&audio(1, 0.0, false, 1.0, k * 17 + 3)[..9000]).len()
            })
            .sum();
        println!(
            "noise, {:.0} s: {n}; {:.1} s",
            900.0 * 1.5,
            began.elapsed().as_secs_f64()
        );
    }
}
