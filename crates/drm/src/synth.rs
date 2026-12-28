// SPDX-License-Identifier: GPL-3.0-or-later
//! A transmitter and a fading channel, for the tests.

use crate::code::{Code, Qam, bits, crc8, crc16, permutation};
use crate::phy::{Cell, DUMMY, FAC_CELLS, FS, Grid, Mode};
use num_complex::Complex32 as C32;
use std::collections::VecDeque;
use std::f32::consts::TAU;

/// A tiny deterministic generator (xorshift).
pub struct Rng(pub u64);

impl Rng {
    pub fn bits(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    pub fn uniform(&mut self) -> f32 {
        (self.bits() >> 40) as f32 / (1u32 << 24) as f32
    }
    pub fn gauss(&mut self) -> f32 {
        let (u, v) = (self.uniform().max(1e-7), self.uniform());
        (-2.0 * u.ln()).sqrt() * (TAU * v).cos()
    }
}

#[derive(Clone, Copy)]
pub struct Setup {
    pub mode: Mode,
    pub occupancy: u8,
    pub msc: Qam,
    pub sdc: Qam,
    pub long: bool,
    pub protection: u8,
}

/// Bits put together field by field.
#[derive(Default)]
pub struct Fields(pub Vec<u8>);

impl Fields {
    pub fn put(&mut self, v: u32, n: u32) -> &mut Self {
        self.0.extend((0..n).rev().map(|i| (v >> i & 1) as u8));
        self
    }
}

pub struct Transmitter {
    pub setup: Setup,
    grid: Grid,
    fac: Code,
    sdc: Code,
    msc: Code,
    label: String,
    /// The interleaver's last five multiplex frames, the newest first.
    past: VecDeque<Vec<C32>>,
}

impl Transmitter {
    pub fn new(setup: Setup, label: &str) -> Self {
        let Setup {
            mode, occupancy, ..
        } = setup;
        let cells = mode.mux_cells(occupancy);
        Self {
            setup,
            grid: Grid::new(mode, occupancy).unwrap(),
            fac: Code::fac(),
            sdc: Code::sdc(setup.sdc, mode.sdc_cells(occupancy)),
            msc: Code::msc(setup.msc, cells, 0, [0, setup.protection]).unwrap(),
            label: label.into(),
            past: vec![vec![C32::ZERO; cells]; 5].into(),
        }
    }

    /// Octets of a logical frame of the one stream.
    pub fn stream_len(&self) -> usize {
        self.msc.len() / 8
    }

    fn fac_block(&self, frame: usize) -> Vec<u8> {
        let mut f = Fields::default();
        f.put(0, 1)
            .put([0, 1, 2][frame], 2)
            .put(0, 1)
            .put(self.setup.occupancy as u32, 3)
            .put(!self.setup.long as u32, 1)
            .put(if self.setup.msc == Qam::Q64 { 0 } else { 3 }, 2)
            .put((self.setup.sdc == Qam::Q4) as u32, 1)
            .put(4, 4)
            .put(0, 3 + 1 + 1);
        f.put(0xabcdef, 24)
            .put(0, 2 + 1)
            .put(5, 4)
            .put(0, 1)
            .put(1, 5)
            .put(0, 7);
        let crc = crc8(f.0.iter().copied());
        f.put(crc, 8);
        f.0
    }

    fn sdc_block(&self) -> Vec<u8> {
        let mut f = Fields::default();
        f.put(1, 4);
        // the multiplex: one stream
        f.put(3, 7)
            .put(0, 1 + 4)
            .put(0, 2)
            .put(self.setup.protection as u32, 2)
            .put(0, 12)
            .put(self.stream_len() as u32, 12);
        // audio: xHE-AAC, mono, 24 kHz, text
        f.put(2, 7)
            .put(0, 1)
            .put(9, 4)
            .put(0, 4)
            .put(3, 2)
            .put(0, 3)
            .put(4, 3)
            .put(1, 1)
            .put(0, 7);
        // the label: its body is 4 bits and octets
        f.put(self.label.len() as u32, 7)
            .put(0, 1)
            .put(1, 4)
            .put(0, 4);
        f.0.extend(bits(self.label.as_bytes()));
        let octets = (self.sdc.len() - 20) / 8;
        f.0.resize(4 + 8 * octets, 0);
        let crc = crc16([0; 4].into_iter().chain(f.0.iter().copied()));
        f.put(crc, 16);
        f.0
    }

    /// A super frame of three logical frames of the stream.
    pub fn super_frame(&mut self, stream: [&[u8]; 3]) -> Vec<C32> {
        let mode = self.setup.mode;
        let mut data: VecDeque<C32> = self.sdc.encode(&self.sdc_block()).into();
        let cells = self.msc.cells();
        let order = permutation(cells, 5);
        for s in stream {
            let block: Vec<u8> = bits(s).collect();
            self.past.pop_back();
            self.past.push_front(self.msc.encode(&block));
            let depth = if self.setup.long { 5 } else { 1 };
            data.extend((0..cells).map(|i| self.past[i % depth][order[i] as usize]));
        }
        data.extend([DUMMY; 2]);
        let n = mode.useful();
        let ifft = web888_fft::plan(n, true);
        let mut out = Vec::new();
        for frame in 0..3 {
            let mut fac: VecDeque<C32> = self.fac.encode(&self.fac_block(frame)).into();
            assert_eq!(fac.len(), FAC_CELLS);
            for row in &self.grid.cells {
                let mut x = vec![C32::ZERO; n];
                for (c, k) in row.iter().zip(self.grid.kmin..) {
                    x[k.rem_euclid(n as i32) as usize] = match c {
                        Cell::None => C32::ZERO,
                        Cell::Pilot(p) => *p,
                        Cell::Fac => fac.pop_front().unwrap(),
                        Cell::Data => data.pop_front().unwrap(),
                    } / (n as f32).sqrt();
                }
                ifft.process(&mut x);
                out.extend_from_slice(&x[n - mode.guard()..]);
                out.extend_from_slice(&x);
            }
        }
        out
    }
}

/// A path: delay (ms), amplitude, Doppler spread (Hz, two sigma) and shift.
#[derive(Clone, Copy)]
pub struct Path(pub f32, pub f32, pub f32, pub f32);

/// The signal over `paths`, `offset` Hz off, with noise for `snr` dB in the
/// signal's bandwidth.
pub fn channel(
    x: &[C32],
    paths: &[Path],
    offset: f32,
    snr: f32,
    width: f32,
    rng: &mut Rng,
) -> Vec<C32> {
    let mut out = vec![C32::ZERO; x.len()];
    for p in paths {
        let delay = (p.0 * FS / 1000.0).round() as usize;
        // a Gaussian spectrum as a sum of many tones
        let tones: Vec<(f32, f32)> = (0..32)
            .map(|_| (p.3 + rng.gauss() * p.2 / 2.0, rng.uniform() * TAU))
            .collect();
        let mut g = C32::ZERO;
        for (i, out) in out.iter_mut().enumerate().skip(delay) {
            if i % 24 == 0 || i == delay {
                let t = i as f32 / FS;
                g = if p.2 == 0.0 {
                    C32::from_polar(p.1, TAU * p.3 * t)
                } else {
                    let s: C32 = tones.iter().map(|(f, a)| C32::cis(TAU * f * t + a)).sum();
                    s * p.1 / 32f32.sqrt()
                };
            }
            *out += x[i - delay] * g;
        }
    }
    let power: f32 = x.iter().map(|v| v.norm_sqr()).sum::<f32>() / x.len() as f32;
    let total: f32 = paths.iter().map(|p| p.1 * p.1).sum();
    let s = (power * total / 10f32.powf(snr / 10.0) * FS / width / 2.0).sqrt();
    for (i, v) in out.iter_mut().enumerate() {
        let a = (offset as f64 * i as f64 / FS as f64).fract() as f32;
        *v = *v * C32::cis(TAU * a) + C32::new(rng.gauss() * s, rng.gauss() * s);
    }
    out
}
