// SPDX-License-Identifier: GPL-3.0-or-later
//! From samples to blocks: finds a signal and its mode by the guard
//! interval, its frame and carriers by the references, follows it, and
//! gives the FAC's, SDC's and MSC's bits.

use crate::chest::{Estimator, Symbol};
use crate::code::{Code, Qam, Soft, crc8, crc16, permutation};
use crate::phy::{Cell, FRAME, FS, Grid, Mode};
use num_complex::{Complex32 as C32, Complex64 as C64};
use rustfft::Fft;
use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::sync::Arc;

/// Samples looked at to find a signal: 1.2 s.
const LOOK: usize = 3 * FRAME;
/// The low-pass before everything: taps, and Hz from the middle.
const TAPS: usize = 63;
const EDGE: f32 = 5900.0;
/// How far off a signal is looked for.
const REACH: f32 = 1000.0;
/// Frames without a good FAC before it is looked for anew.
const PATIENCE: u32 = 25;
/// Times through the MSC's levels.
const ROUNDS: usize = 3;

/// The FAC's channel parameters (6.3.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Channel {
    pub occupancy: u8,
    pub long: bool,
    pub msc: Qam,
    pub sdc: Qam,
}

/// What comes out.
pub enum Block<'a> {
    /// A frame's 72 bits, CRC right; the place in the super frame.
    Fac(&'a [u8], u8),
    /// The AFS index and the data field, CRC right.
    Sdc(&'a [u8]),
    /// A multiplex frame.
    Msc(&'a [u8]),
}

/// How the MSC is protected; from the SDC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Protection {
    /// Octets of the higher protected part.
    pub higher: usize,
    pub levels: [u8; 2],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Quality {
    /// Signal to noise ratio (dB) in the signal's bandwidth.
    pub snr: f32,
    /// Hz: the signal's frequency less the nominal.
    pub offset: f32,
    /// ms, and Hz (two sigma).
    pub delay_spread: f32,
    pub doppler: f32,
    /// Blocks received and of these good, falling off over some seconds.
    pub fac: f32,
    pub sdc: f32,
}

struct Lock {
    mode: Mode,
    channel: Option<Channel>,
    grid: Grid,
    fft: Arc<dyn Fft<f32>>,
    estimator: Option<Estimator>,
    symbols: VecDeque<Symbol>,
    /// Which symbol of a frame the first of `symbols` is.
    phase: usize,
    /// Symbols of `symbols` before the next frame to take.
    ahead: usize,
    snr: f32,
    /// The oscillator: Hz, and its phase (cycles).
    hz: f64,
    turn: f64,
    /// Samples to skip before the next symbol (or, negative, to use again).
    slip: i32,
    /// The next frame's place in the super frame, once known.
    place: Option<u8>,
    bad: u32,
    good: u32,
    /// Channel parameters that a FAC said once, and in which frame: with
    /// an 8-bit CRC, one that says something new needs a second.
    claim: Option<(Channel, u32)>,
    frames: u32,
    sdc: Vec<Soft>,
    data: Vec<Soft>,
    whole: bool,
    /// The time interleaver: multiplex frames being put together.
    mux: VecDeque<Vec<Soft>>,
    order: Vec<u32>,
    msc_code: Option<(Protection, Channel, Code)>,
    sdc_code: Option<(Channel, Code)>,
}

pub struct Demodulator {
    taps: Vec<f32>,
    raw: Vec<C32>,
    buf: Vec<C32>,
    lock: Option<Lock>,
    fac: Code,
    /// The channel parameters that `protection` belongs to.
    last: Option<Channel>,
    pub protection: Option<Protection>,
    pub quality: Quality,
    /// The last frame's MSC cells, for a constellation display.
    pub shown: Vec<C32>,
}

impl Default for Demodulator {
    fn default() -> Self {
        Self::new()
    }
}

/// A signal found in a stretch of samples.
struct Found {
    mode: Mode,
    /// Where a symbol begins; Hz off; how much of the power is signal.
    start: usize,
    hz: f64,
    snr: f32,
    /// Which symbol of the frame that is.
    phase: usize,
}

impl Demodulator {
    pub fn new() -> Self {
        let m = (TAPS / 2) as f32;
        let mut taps: Vec<f32> = (0..TAPS)
            .map(|i| {
                let t = i as f32 - m;
                let a = TAU * EDGE / FS;
                let s = if t == 0.0 { a } else { (a * t).sin() / t };
                s * (0.54 + 0.46 * (TAU * t / 2.0 / (m + 1.0)).cos())
            })
            .collect();
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
        Self {
            taps,
            raw: Vec::new(),
            buf: Vec::new(),
            lock: None,
            fac: Code::fac(),
            last: None,
            protection: None,
            quality: Quality::default(),
            shown: Vec::new(),
        }
    }

    pub fn mode(&self) -> Option<Mode> {
        self.lock.as_ref().filter(|l| l.good > 0).map(|l| l.mode)
    }

    /// Whether a signal is being followed (the FAC may not have come yet).
    pub fn locked(&self) -> bool {
        self.lock.is_some()
    }

    pub fn channel(&self) -> Option<Channel> {
        self.lock.as_ref().and_then(|l| l.channel)
    }

    pub fn push(&mut self, x: &[C32], out: &mut dyn FnMut(&mut Option<Protection>, Block)) {
        self.raw.extend_from_slice(x);
        if self.raw.len() < TAPS {
            return;
        }
        let n = self.raw.len() - TAPS + 1;
        for i in 0..n {
            let w = &self.raw[i..i + TAPS];
            self.buf
                .push(w.iter().zip(&self.taps).map(|(x, t)| x * t).sum());
        }
        self.raw.drain(..n);
        loop {
            if self.lock.is_none() {
                if self.buf.len() < LOOK {
                    return;
                }
                match find(&self.buf[..LOOK]) {
                    Some(f) => {
                        self.buf.drain(..f.start);
                        self.lock = Some(Lock::new(f));
                    }
                    None => {
                        self.buf.drain(..LOOK / 2);
                        continue;
                    }
                }
            }
            let lock = self.lock.as_mut().unwrap();
            if !lock.symbol(&mut self.buf) {
                return;
            }
            if lock.frame_ready() {
                lock.frame(
                    &mut self.fac,
                    &mut self.last,
                    &mut self.protection,
                    &mut self.quality,
                    &mut self.shown,
                    out,
                );
                if lock.bad >= if lock.good == 0 { 5 } else { PATIENCE } {
                    // a fade perhaps: what was known may hold when it is back
                    self.lock = None;
                    self.quality = Quality::default();
                    self.shown.clear();
                }
            }
        }
    }
}

/// The guard interval's correlation, folded by the symbol; then the
/// references, for the frame and the carriers.
fn find(x: &[C32]) -> Option<Found> {
    let mut best: Option<(f32, Found)> = None;
    for mode in Mode::ALL {
        let (n, g, t) = (mode.useful(), mode.guard(), mode.symbol());
        let rounds = (x.len() - n - g) / t;
        let mut fold = vec![C32::ZERO; t];
        let mut power = 0f32;
        for i in 0..rounds * t {
            fold[i % t] += x[i].conj() * x[i + n];
            power += x[i].norm_sqr();
        }
        // a steady carrier correlates everywhere: only what sticks out counts
        let mean: C32 = fold.iter().sum::<C32>() / t as f32;
        let mut run: C32 = (0..g).map(|i| fold[i] - mean).sum();
        let mut top = (0f32, 0, C32::ZERO);
        for i in 0..t {
            if run.norm() > top.0 {
                top = (run.norm(), i, run);
            }
            run += fold[(i + g) % t] - fold[i];
        }
        // of the signal's own part of the power, for the mean taken away
        let share = top.0 / (power * g as f32 / t as f32) / (1.0 - g as f32 / t as f32);
        let hz = top.2.arg() as f64 / std::f64::consts::TAU * mode.spacing() as f64;
        // noise alone: 1/sqrt(samples in it)
        let score = share * ((rounds * g) as f32).sqrt();
        if score > 4.5 && best.as_ref().is_none_or(|b| score > b.0) {
            let snr = share / (1.0 - share.min(0.97));
            best = Some((
                score,
                Found {
                    mode,
                    start: top.1,
                    hz,
                    snr,
                    phase: 0,
                },
            ));
        }
    }
    let (_, mut f) = best?;
    let mode = f.mode;
    let (n, t) = (mode.useful(), mode.symbol());
    let fft = web888_fft::plan(n, false);
    let from = f.start + mode.guard() / 2;
    let count = (x.len() - from - n) / t + 1;
    let spectra: Vec<Vec<C32>> = (0..count)
        .map(|s| {
            let at = from + s * t;
            let mut y: Vec<C32> = x[at..at + n]
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    v * C64::cis(-std::f64::consts::TAU * f.hz / FS as f64 * i as f64).to_c32()
                })
                .collect();
            fft.process(&mut y);
            y
        })
        .collect();
    // pairs of references a fixed step apart in a symbol: the phase between
    // them is the channel's delay, the same for all
    let grid = Grid::probe(mode);
    let (kx, ky, _) = mode.comb();
    let step = kx * ky;
    let ns = mode.symbols();
    let pairs: Vec<Vec<(i32, C32)>> = (0..ns)
        .map(|s| {
            (grid.kmin..=grid.kmax - step)
                .filter_map(|k| match (grid.at(s, k), grid.at(s, k + step)) {
                    (Cell::Pilot(a), Cell::Pilot(b)) => Some((k, (b * a.conj()).conj())),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let reach = (REACH / mode.spacing()) as i32;
    let mut top = (0f32, 0, 0);
    let mut second = 0f32;
    for d in -reach..=reach {
        for phase in 0..ns {
            let mut sum = C32::ZERO;
            let mut power = 0f32;
            for (i, y) in spectra.iter().enumerate() {
                let bin = |k: i32| y[(k + d).rem_euclid(n as i32) as usize];
                for (k, r) in &pairs[(phase + i) % ns] {
                    let v = bin(k + step) * bin(*k).conj();
                    sum += v * r;
                    power += v.norm_sqr() * r.norm_sqr();
                }
            }
            let m = sum.norm() / power.sqrt().max(1e-20);
            if m > top.0 {
                if top.1 != d || top.2 != phase {
                    second = second.max(top.0);
                }
                top = (m, d, phase);
            } else {
                second = second.max(m);
            }
        }
    }
    if top.0 < 5.0 || top.0 < 1.15 * second {
        return None;
    }
    f.hz += top.1 as f64 * mode.spacing() as f64;
    f.phase = top.2;
    Some(f)
}

trait ToC32 {
    fn to_c32(self) -> C32;
}
impl ToC32 for C64 {
    fn to_c32(self) -> C32 {
        C32::new(self.re as f32, self.im as f32)
    }
}

fn number(bits: &[u8]) -> u32 {
    bits.iter().fold(0, |a, b| a << 1 | *b as u32)
}

impl Channel {
    fn read(b: &[u8]) -> Option<Self> {
        Some(Self {
            occupancy: number(&b[4..7]) as u8,
            long: b[7] == 0,
            msc: match number(&b[8..10]) {
                0 => Qam::Q64,
                3 => Qam::Q16,
                _ => return None,
            },
            sdc: if b[10] == 0 { Qam::Q16 } else { Qam::Q4 },
        })
    }
}

impl Lock {
    fn new(f: Found) -> Self {
        Self {
            mode: f.mode,
            channel: None,
            grid: Grid::probe(f.mode),
            fft: web888_fft::plan(f.mode.useful(), false),
            estimator: None,
            symbols: VecDeque::new(),
            phase: f.phase,
            ahead: 0,
            snr: f.snr,
            hz: f.hz,
            turn: 0.0,
            slip: 0,
            place: None,
            bad: 0,
            good: 0,
            claim: None,
            frames: 0,
            sdc: Vec::new(),
            data: Vec::new(),
            whole: false,
            mux: VecDeque::new(),
            order: Vec::new(),
            msc_code: None,
            sdc_code: None,
        }
    }

    /// Takes a symbol from the samples; false: not enough of them.
    fn symbol(&mut self, buf: &mut Vec<C32>) -> bool {
        let (n, g, t) = (self.mode.useful(), self.mode.guard(), self.mode.symbol());
        // the symbol's samples and what a slip back may still need
        if buf.len() < t + g {
            return false;
        }
        // the window's middle leaves the guard interval's half on both sides
        let from = (g / 2) as i32 + self.slip;
        let step = self.hz / FS as f64;
        let a0 = self.turn + step * from as f64;
        let mut y: Vec<C32> = Vec::with_capacity(n);
        let turn = C64::cis(-std::f64::consts::TAU * step);
        let mut r = C64::cis(-std::f64::consts::TAU * a0);
        for v in &buf[from as usize..from as usize + n] {
            y.push(v * r.to_c32());
            r *= turn;
        }
        self.fft.process(&mut y);
        let w = self.mode.widest();
        let scale = (n as f32).sqrt().recip();
        let back = TAU * (g / 2) as f32 / n as f32;
        self.symbols.push_back(Symbol {
            y: (-w..=w)
                .map(|k| {
                    y[k.rem_euclid(n as i32) as usize] * C32::from_polar(scale, k as f32 * back)
                })
                .collect(),
        });
        let used = (t as i32 + self.slip) as usize;
        self.slip = 0;
        self.turn = (self.turn + step * used as f64).fract();
        buf.drain(..used);
        true
    }

    fn frame_ready(&mut self) -> bool {
        let (m, ns) = (Estimator::margin(self.mode), self.mode.symbols());
        if self.estimator.is_none() {
            // the first frame that has the margin before it
            self.ahead = m + (ns - (self.phase + m) % ns) % ns;
        }
        self.symbols.len() >= self.ahead + ns + m
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        &mut self,
        fac: &mut Code,
        last: &mut Option<Channel>,
        protection: &mut Option<Protection>,
        quality: &mut Quality,
        shown: &mut Vec<C32>,
        out: &mut dyn FnMut(&mut Option<Protection>, Block),
    ) {
        let ns = self.mode.symbols();
        let est = self
            .estimator
            .get_or_insert_with(|| Estimator::new(self.mode, &self.symbols, self.snr));
        let mut f = est.frame(&self.symbols, self.ahead, &self.grid, true);
        if self.good == 0 {
            // the first guesses of noise and delays are poor
            for _ in 0..2 {
                f = est.frame(&self.symbols, self.ahead, &self.grid, true);
            }
        }
        let cells = |f: &crate::chest::Frame, grid: &Grid, want: Cell, s0: usize, s1: usize| {
            let mut v = Vec::new();
            for s in s0..s1 {
                for (c, x) in grid.cells[s].iter().zip(&f.cells[s]) {
                    if *c == want {
                        v.push(*x);
                    }
                }
            }
            v
        };
        let block = fac.decode(&cells(&f, &self.grid, Cell::Fac, 0, ns), 1);
        let ok = crc8(block[..64].iter().copied()) == number(&block[64..]);
        // mode E's flag, enhancement layers and unknown widths aren't for us
        let channel = Channel::read(&block)
            .filter(|c| ok && block[3] == 0 && self.mode.carriers(c.occupancy).is_some());
        self.frames += 1;
        let channel = channel.filter(|c| {
            let told = self.channel == Some(*c)
                || self
                    .claim
                    .is_some_and(|l| l.0 == *c && self.frames - l.1 <= 4);
            self.claim = Some((*c, self.frames));
            told
        });
        quality.fac += 0.1 * (channel.is_some() as u8 as f32 - quality.fac);
        if let Some(c) = channel {
            self.bad = 0;
            self.good += 1;
            if self.good == 1 {
                quality.fac = 1.0;
            }
            let place = match number(&block[1..3]) {
                1 => 1,
                2 => 2,
                _ => 0,
            };
            if self.place != Some(place) {
                self.place = Some(place);
                self.whole = false;
            }
            if self.channel != Some(c) {
                if self.channel.map(|c| c.occupancy) != Some(c.occupancy) {
                    self.grid = Grid::new(self.mode, c.occupancy).expect("checked");
                    // the carriers not looked at so far
                    for _ in 0..2 {
                        f = est.frame(&self.symbols, self.ahead, &self.grid, true);
                    }
                }
                self.channel = Some(c);
                self.order = permutation(self.mode.mux_cells(c.occupancy), 5);
                self.mux.clear();
                self.whole = false;
                if *last != Some(c) {
                    *last = Some(c);
                    *protection = None;
                }
            }
            out(protection, Block::Fac(&block, place));
        } else {
            self.bad += 1;
        }
        quality.snr = 10.0 * f.snr.max(1e-3).log10();
        quality.offset = self.hz as f32;
        quality.delay_spread = est.spread() / FS * 1000.0;
        quality.doppler = 2.0 * est.doppler();

        // follow the frequency and the timing
        let hz = f.offset * if self.good < 3 { 0.7 } else { 0.2 };
        self.hz += hz as f64;
        est.retuned(hz);
        // so that the profile's middle is in the guard interval's
        let g = self.mode.guard() as f32;
        if f.delay.abs() > g / 16.0 {
            let by = (f.delay * 0.5).round() as i32;
            self.slip = by;
            est.shift(-by as f32);
            // the symbols at hand as the moved window would have seen them
            let w = self.mode.widest();
            let a = TAU * by as f32 / self.mode.useful() as f32;
            for s in &mut self.symbols {
                for (y, k) in s.y.iter_mut().zip(-w..) {
                    *y *= C32::cis(k as f32 * a);
                }
            }
        }

        if let (Some(place), Some(c)) = (self.place, self.channel) {
            if place == 0 {
                self.data.clear();
                self.whole = true;
                let n = self.mode.sdc_symbols();
                self.sdc = cells(&f, &self.grid, Cell::Data, 0, n);
                self.decode_sdc(c, protection, quality, out);
                self.data = cells(&f, &self.grid, Cell::Data, n, ns);
            } else {
                self.data.extend(cells(&f, &self.grid, Cell::Data, 0, ns));
            }
            shown.clear();
            let from = if place == 0 {
                0
            } else {
                self.mode.sdc_symbols()
            };
            shown.extend(
                cells(&f, &self.grid, Cell::Data, from.max(2), ns)
                    .iter()
                    .map(|s| s.z),
            );
            self.decode_msc(c, protection, out);
            self.place = Some((place + 1) % 3);
        }
        self.symbols.drain(..ns);
    }

    fn decode_sdc(
        &mut self,
        c: Channel,
        protection: &mut Option<Protection>,
        quality: &mut Quality,
        out: &mut dyn FnMut(&mut Option<Protection>, Block),
    ) {
        if self.sdc_code.as_ref().is_none_or(|s| s.0 != c) {
            let code = Code::sdc(c.sdc, self.mode.sdc_cells(c.occupancy));
            self.sdc_code = Some((c, code));
        }
        let code = &mut self.sdc_code.as_mut().unwrap().1;
        let block = code.decode(&self.sdc, ROUNDS);
        let data = 4 + (code.len() - 20) / 8 * 8;
        let ok = crc16([0; 4].into_iter().chain(block[..data].iter().copied()))
            == number(&block[data..data + 16]);
        quality.sdc += 0.2 * (ok as u8 as f32 - quality.sdc);
        if ok {
            out(protection, Block::Sdc(&block[..data]));
        }
    }

    fn decode_msc(
        &mut self,
        c: Channel,
        protection: &mut Option<Protection>,
        out: &mut dyn FnMut(&mut Option<Protection>, Block),
    ) {
        if !self.whole {
            self.data.clear();
            return;
        }
        let n = self.order.len();
        let depth = if c.long { 5 } else { 1 };
        while self.data.len() >= n {
            // frame n's cell i carries what frame n - i mod 5 had at order[i]
            while self.mux.len() < depth {
                self.mux.push_back(vec![Soft::default(); n]);
            }
            for (i, (x, p)) in self.data.drain(..n).zip(&self.order).enumerate() {
                self.mux[depth - 1 - i % depth][*p as usize] = x;
            }
            let done = self.mux.pop_front().unwrap();
            let Some(p) = *protection else {
                continue;
            };
            if self.msc_code.as_ref().is_none_or(|m| m.0 != p || m.1 != c) {
                self.msc_code = Code::msc(c.msc, n, p.higher, p.levels).map(|code| (p, c, code));
            }
            if let Some((_, _, code)) = &mut self.msc_code {
                let block = code.decode(&done, ROUNDS);
                out(protection, Block::Msc(&block));
            }
        }
    }
}
