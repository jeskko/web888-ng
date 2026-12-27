// SPDX-License-Identifier: GPL-3.0-or-later
//! The WSPR-2 decoder: a port of wsprd's `wsprd.c` (Copyright 2001-2018
//! Joe Taylor K1JT; 2014-2018 Steven Franke K9AN; GPL-3.0-or-later),
//! with its defaults: three passes with subtraction, Fano decoding, no
//! OSD (wsprd's OSD is WSJT-X Fortran, GPLv3 only, and off by default).
//!
//! One change: a decoded signal is rebuilt for subtraction from its
//! decoded bits, where wsprd re-packs the printed message (which for a
//! hashed call it doesn't know, `<...>`, gives other bits).
//!
//! The arithmetic is arranged for the unit's Cortex-A9; the scoring sets
//! decode as with wsprd's own steps (`doc/m4-skimmers.md` §7): the slot is
//! brought to 375 S/s by two short filters instead of a 1.47M-point FFT;
//! tone correlations come from sums over runs of 8 samples, made once per
//! candidate (`tones.rs`); the subtraction's 360-tap half-sine low-pass is
//! a sliding sum. Fano (`fano.rs`) takes most of the time, nearly all of it
//! on candidates that don't decode, so each attempt gets cycles by how
//! likely it is to ([`effort`]).

use crate::fano;
use crate::msg::{self, HashTable, Message, PR3};
use crate::tones::{Runs, Sums};
use num_complex::Complex32 as C32;
use web888_dsp::fir;

pub const RATE: f32 = 12_000.0;
/// Samples of a slot the decoder uses (114 s).
pub const NPOINTS_IN: usize = 114 * 12_000;
/// The signal's centre in the audio, Hz above the dial.
pub const CENTRE: f32 = 1500.0;

const NFFT2: usize = 46_080;
const MAXPTS: usize = 65_536;
/// 375 S/s after downsampling.
pub(crate) const DT: f32 = 1.0 / 375.0;
pub(crate) const DF: f32 = 375.0 / 256.0;

/// The sync vector as signs.
const SIGN: [f32; 162] = {
    let mut s = [-1f32; 162];
    let mut k = 0;
    while k < 162 {
        if PR3[k] == 1 {
            s[k] = 1.0;
        }
        k += 1;
    }
    s
};

#[derive(Clone, Debug)]
pub struct Config {
    /// Search ±this around 1500 Hz (wsprd: 110, -w: 150).
    pub fmax: f32,
    pub passes: usize,
    /// Fano cycles per bit before giving up (wsprd: 10000), for the
    /// attempts most likely to decode; the others get less ([`effort`]).
    pub maxcycles: u32,
    /// Fano metric bias.
    pub bias: f32,
    /// Added to each attempt's log odds of a new message, from which its
    /// share of the cycles comes: more finds more, for more CPU time (infinity:
    /// wsprd's way, `maxcycles` for all).
    pub odds: f32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            fmax: 110.0,
            passes: 3,
            maxcycles: 10_000,
            bias: 0.45,
            odds: 0.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Decode {
    pub message: Message,
    /// Audio frequency, Hz above the dial.
    pub freq: f64,
    /// Start relative to 1 s into the slot (wsprd's DT), seconds.
    pub dt: f32,
    /// In 2500 Hz, dB.
    pub snr: f32,
    /// Hz over the transmission.
    pub drift: f32,
    pub sync: f32,
    pub pass: u8,
    pub cycles: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Cand {
    freq: f32,
    snr: f32,
    shift: i32,
    drift: f32,
    sync: f32,
}

/// Fano cycles per bit for an attempt, by its log odds of giving a new
/// message: `sync` is the candidate's, `bound` the best metric any path
/// could have, `ib` the detector (symbols at a time; 4: bit by bit), `step`
/// how many 8-sample steps the lag is from the best, `pass` 0-2.
///
/// A logistic fit to the 68 000 attempts at 312 recorded slots (2026-10 to
/// 12), 798 of them with a new message: half of these are found in 2 cycles
/// a bit, 80 % in 250, and 99 % of all cycles went to the others
/// (`doc/m4-skimmers.md` §7). The constant is the fit's plus 1, where as
/// many decode as with 3000 cycles for all.
fn effort(cfg: &Config, sync: f32, bound: i32, ib: usize, step: i32, pass: usize) -> u32 {
    let odds = cfg.odds - 18.1
        + 70.0 * sync.min(0.18)
        + 0.0104 * bound as f32
        + if step == 0 { 2.9 } else { -0.32 * step as f32 }
        - [0.0, 0.33, 1.07, 4.9][ib - 1]
        - [0.0, 1.49, 2.43][pass.min(2)];
    if odds < -6.5 {
        0
    } else if odds < -5.5 {
        cfg.maxcycles * 3 / 100
    } else if odds < -4.5 {
        cfg.maxcycles * 3 / 10
    } else {
        cfg.maxcycles
    }
}

pub struct Decoder {
    cfg: Config,
    mettab: [[i32; 256]; 2],
    /// The higher of the two per received value.
    best: [i32; 256],
    /// Callsigns by hash, kept from slot to slot.
    pub hashes: HashTable,
    /// Slots decoded, and those the deadline cut short.
    pub slots: u64,
    pub cut_short: u64,
}

/// Soft symbols (0..255, 128 = nothing) from `symbols` as floats.
fn normalise(fsymb: &[f32; 162], symfac: f32) -> [u8; 162] {
    let mut fsum = 0f32;
    let mut f2sum = 0f32;
    for &v in fsymb {
        fsum += v / 162.0;
        f2sum += v * v / 162.0;
    }
    let fac = (f2sum - fsum * fsum).sqrt();
    std::array::from_fn(|i| {
        let v = (symfac * fsymb[i] / fac).clamp(-128.0, 127.0);
        (v + 128.0) as u8
    })
}

/// wsprd's `noncoherent_sequence_detection`: soft symbols from blocks
/// of `nblock` symbols (1, 2 or 3) taken coherently, from the symbols'
/// tone sums and each tone's phase step over a symbol.
fn sequence_detect(
    sums: &[[(f32, f32); 4]],
    adv: &[[(f32, f32); 4]],
    symfac: f32,
    nblock: usize,
    bitbybit: bool,
) -> [u8; 162] {
    let nseq = 1usize << nblock;
    let mut fsymb = [0f32; 162];
    let mut p = vec![0f32; nseq];
    let mut i = 0;
    while i < 162 {
        for (j, pj) in p.iter_mut().enumerate() {
            let (mut xi, mut xq) = (0f32, 0f32);
            let (mut cm, mut sm) = (1f32, 0f32);
            for ib in 0..nblock {
                let b = (j >> (nblock - 1 - ib)) & 1;
                let t = PR3[i + ib] as usize + 2 * b;
                let (is, qs) = sums[i + ib][t];
                xi = xi + is * cm + qs * sm;
                xq = xq + qs * cm - is * sm;
                let (cf, sf) = adv[i + ib][t];
                let cmp = cf * cm - sf * sm;
                let smp = sf * cm + cf * sm;
                cm = cmp;
                sm = smp;
            }
            *pj = (xi * xi + xq * xq).sqrt();
        }
        for ib in 0..nblock {
            let mask = 1 << (nblock - 1 - ib);
            let (mut xm1, mut xm0) = (0f32, 0f32);
            for (j, &v) in p.iter().enumerate() {
                if j & mask != 0 {
                    xm1 = xm1.max(v);
                } else {
                    xm0 = xm0.max(v);
                }
            }
            fsymb[i + ib] = xm1 - xm0;
            if bitbybit {
                fsymb[i + ib] /= xm1.max(xm0);
            }
        }
        i += nblock;
    }
    normalise(&fsymb, symfac)
}

/// wsprd's `subtract_signal2`: the signal's slowly varying complex
/// amplitude (a 360-sample half-sine low-pass) times its reference.
fn subtract(
    id: &mut [f32],
    qd: &mut [f32],
    np: usize,
    f0: f32,
    shift0: i32,
    drift0: f32,
    channel: &[u8; 162],
) {
    const NSYM: usize = 162;
    const NSPS: usize = 256;
    const NFILT: usize = 360;
    const NC2: usize = 45_000;
    let nsig = NSYM * NSPS;
    let pi = (4.0f64 * 1f64.atan()) as f32;
    let twopidt = (2.0 * pi as f64 * DT as f64) as f32;
    let mut refi = vec![0f32; NC2];
    let mut refq = vec![0f32; NC2];
    let mut phi = 0f32;
    for (i, &cs) in channel.iter().enumerate() {
        let dphi = (twopidt as f64
            * (f0 as f64
                + (drift0 as f64 / 2.0) * (i as f64 - NSYM as f64 / 2.0) / (NSYM as f64 / 2.0)
                + (cs as f64 - 1.5) * DF as f64)) as f32;
        for j in 0..NSPS {
            let ii = NSPS * i + j;
            // f32 sin/cos of the f32 phase (wsprd: double; f64 trig is
            // slow on the A9, and the result is the same to an ulp)
            (refq[ii], refi[ii]) = phi.sin_cos();
            phi += dphi;
        }
    }
    let mut w = [0f32; NFILT];
    let mut norm = 0f32;
    for (i, v) in w.iter_mut().enumerate() {
        *v = (pi as f64 * i as f64 / (NFILT - 1) as f64).sin() as f32;
        norm += *v;
    }
    for v in w.iter_mut() {
        *v /= norm;
    }
    let mut partial = [0f32; NFILT];
    for i in 1..NFILT {
        partial[i] = partial[i - 1] + w[i];
    }
    let mut ci = vec![0f32; NC2];
    let mut cq = vec![0f32; NC2];
    for i in 0..nsig {
        let k = shift0 + i as i32;
        if k > 0 && (k as usize) < np {
            let k = k as usize;
            ci[i + NFILT] = id[k] * refi[i] + qd[k] * refq[i];
            cq[i + NFILT] = qd[k] * refi[i] - id[k] * refq[i];
        }
    }
    // the low-pass, cf[i] = sum over j < NFILT of w[j] c[i - NFILT/2 + j]
    // (wsprd sums the 360 taps at each sample): w[j] is sin(th j) / norm,
    // the imaginary part of e^(i th j), so the sum slides along in O(1):
    // T(i + 1) = e^(-i th) (T(i) - c[i - 180] + e^(i th NFILT) c[i + 180]),
    // in f64 (the rotation's rounding stays far below f32's over 45000
    // steps).
    let th = pi as f64 / (NFILT - 1) as f64;
    let back = (th.cos(), -th.sin());
    let far = ((th * NFILT as f64).cos(), (th * NFILT as f64).sin());
    let lowpass = |c: &[f32], out: &mut [f32]| {
        let (mut tr, mut ti) = (0f64, 0f64);
        for (j, &v) in c[..NFILT].iter().enumerate() {
            tr += (th * j as f64).cos() * v as f64;
            ti += (th * j as f64).sin() * v as f64;
        }
        for i in NFILT / 2..NC2 - NFILT / 2 {
            out[i] = (ti / norm as f64) as f32;
            let (old, new) = (c[i - NFILT / 2] as f64, c[i + NFILT / 2] as f64);
            let (ar, ai) = (tr - old + far.0 * new, ti + far.1 * new);
            (tr, ti) = (ar * back.0 - ai * back.1, ar * back.1 + ai * back.0);
        }
    };
    let mut cfi = vec![0f32; NC2];
    let mut cfq = vec![0f32; NC2];
    lowpass(&ci, &mut cfi);
    lowpass(&cq, &mut cfq);
    for i in 0..nsig {
        let norm = if i < NFILT / 2 {
            partial[NFILT / 2 + i]
        } else if i > nsig - 1 - NFILT / 2 {
            partial[NFILT / 2 + nsig - 1 - i]
        } else {
            1.0
        };
        let k = shift0 + i as i32;
        let j = i + NFILT;
        if k > 0 && (k as usize) < np {
            let k = k as usize;
            id[k] -= (cfi[j] * refi[i] - cfq[j] * refq[i]) / norm;
            qd[k] -= (cfi[j] * refq[i] + cfq[j] * refi[i]) / norm;
        }
    }
}

impl Decoder {
    pub fn new(cfg: Config) -> Self {
        let m =
            |k: usize| (10.0 * (crate::tables::METRIC[k] as f64 - cfg.bias as f64)).round() as i32;
        let mettab = [std::array::from_fn(m), std::array::from_fn(|i| m(255 - i))];
        Decoder {
            cfg,
            best: std::array::from_fn(|i| mettab[0][i].max(mettab[1][i])),
            mettab,
            hashes: HashTable::default(),
            slots: 0,
            cut_short: 0,
        }
    }

    /// 375 S/s complex around 1500 Hz (sample k at the audio's sample 32 k),
    /// as wsprd's `readwavfile` makes from a 1.47M-point FFT. Here by two
    /// filters: flat over the +-160 Hz used and 80 dB down where the
    /// decimation folds onto them (wsprd: a brick wall at +-187.5 Hz).
    fn downsample(audio: &[f32]) -> (Vec<f32>, Vec<f32>) {
        const EDGE: f64 = 160.0;
        /// Lengths odd (the centre on a sample), padded to multiples of 8.
        const N1: usize = 63;
        const N2: usize = 151;
        const PAD1: usize = 32;
        const PAD2: usize = N2 / 2;
        let taps = |n: usize, rate: f64, stop: f64| -> Vec<f32> {
            let mut h: Vec<f32> = fir::lowpass(n, (EDGE + stop) / 2.0 / rate, 80.0)
                .iter()
                .map(|&v| v as f32)
                .collect();
            h.resize(n.next_multiple_of(8), 0.0);
            h
        };
        // 12000 -> 1500 S/s: the shift by 1500 Hz is an eighth of a turn a
        // sample, whole turns from one output to the next, so it goes into
        // the taps
        let h1: Vec<C32> = taps(N1, 12_000.0, 1500.0 - 215.0)
            .iter()
            .enumerate()
            .map(|(n, &h)| {
                let a = -std::f64::consts::FRAC_PI_4 * (n as f64 - (N1 / 2) as f64);
                C32::new(h * a.cos() as f32, h * a.sin() as f32)
            })
            .collect();
        // 1500 -> 375 S/s
        let h2 = taps(N2, 1500.0, 375.0 - EDGE);
        let audio = &audio[..audio.len().min(NPOINTS_IN)];
        let mut x = vec![0f32; PAD1 + NFFT2 * 32 + PAD1 + 8];
        x[PAD1..PAD1 + audio.len()].copy_from_slice(audio);
        let mut y = vec![C32::default(); PAD2 + NFFT2 * 4 + N2 + 1];
        for (m, y) in y[PAD2..PAD2 + NFFT2 * 4].iter_mut().enumerate() {
            let at = PAD1 + m * 8 - N1 / 2;
            *y = fir::dot_real(&h1, &x[at..at + h1.len()]);
        }
        // (wsprd's scale: its FFTs' gain, over 1000)
        let gain = (NFFT2 * 32) as f32 / 1000.0;
        let mut id = vec![0f32; MAXPTS];
        let mut qd = vec![0f32; MAXPTS];
        for k in 0..NFFT2 {
            let v = fir::dot_real(&y[k * 4..k * 4 + h2.len()], &h2);
            id[k] = v.re * gain;
            qd[k] = v.im * gain;
        }
        (id, qd)
    }

    /// Decode a WSPR-2 slot: 12 kS/s USB audio from the even minute (the
    /// first 114 s are used), the band centred 1500 Hz above the dial.
    pub fn decode(&mut self, audio: &[f32]) -> Vec<Decode> {
        self.decode_until(audio, None)
    }

    /// Decode, stopping at `deadline` (candidates go strongest first, so a
    /// short budget loses the weakest).
    pub fn decode_until(
        &mut self,
        audio: &[f32],
        deadline: Option<web888_clock::Instant>,
    ) -> Vec<Decode> {
        self.slots += 1;
        let late = || deadline.is_some_and(|d| web888_clock::Instant::now() >= d);
        let (mut id, mut qd) = Self::downsample(audio);
        let np = NFFT2;
        let df = DF / 2.0;
        let symfac = 50.0f32;
        let minsync1 = 0.10f32;
        let minrms = 52.0 * (symfac / 64.0);
        let iifac = 8;
        let delta = 60;
        let nffts = 4 * (np / 512) - 1;
        let win: Vec<f32> = (0..512)
            .map(|i| (0.006147931f64 * i as f64).sin() as f32)
            .collect();
        let fft512 = web888_fft::plan(512, false);

        let mut out: Vec<Decode> = vec![];
        let mut uniques: Vec<(String, f32)> = vec![];
        let mut ndecodes_pass = 0;
        let mut ipass = 0;
        while ipass < self.cfg.passes {
            if ipass == 1 && ndecodes_pass == 0 && self.cfg.passes > 2 {
                ipass = 2;
            }
            let (nblocksize, maxdrift, minsync2) = if ipass < 2 {
                (1, 4, 0.12f32)
            } else {
                (4, 0, 0.10)
            };
            ndecodes_pass = 0;

            // spectrogram: 2-symbol windows, half-symbol steps
            let mut ps = vec![0f32; 512 * nffts];
            let mut buf = vec![C32::default(); 512];
            for i in 0..nffts {
                for (j, b) in buf.iter_mut().enumerate() {
                    let k = i * 128 + j;
                    *b = C32::new(id[k] * win[j], qd[k] * win[j]);
                }
                fft512.process(&mut buf);
                for j in 0..512 {
                    let v = buf[(j + 256) % 512];
                    ps[j * nffts + i] = v.re * v.re + v.im * v.im;
                }
            }
            let mut psavg = [0f32; 512];
            for i in 0..nffts {
                for (j, p) in psavg.iter_mut().enumerate() {
                    *p += ps[j * nffts + i];
                }
            }
            let mut smspec = [0f32; 411];
            for (i, s) in smspec.iter_mut().enumerate() {
                for j in -3i32..=3 {
                    *s += psavg[(256 - 205 + i as i32 + j) as usize];
                }
            }
            let mut sorted = smspec;
            sorted.sort_by(f32::total_cmp);
            let noise = sorted[122];
            let min_snr = 10f64.powf(-0.8) as f32;
            for s in smspec.iter_mut() {
                *s = (*s as f64 / noise as f64 - 1.0) as f32;
                if *s < min_snr {
                    *s = 0.1 * min_snr;
                }
            }
            let mut cands: Vec<Cand> = vec![];
            for j in 1..410 {
                if smspec[j] > smspec[j - 1] && smspec[j] > smspec[j + 1] && cands.len() < 200 {
                    cands.push(Cand {
                        freq: (j as i32 - 205) as f32 * df,
                        snr: (10.0 * (smspec[j] as f64).log10() - 26.3) as f32,
                        ..Default::default()
                    });
                }
            }
            cands.retain(|c| c.freq >= -self.cfg.fmax && c.freq <= self.cfg.fmax);
            // stable, strongest first (wsprd's bubble sort)
            cands.sort_by(|a, b| {
                b.snr
                    .partial_cmp(&a.snr)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });

            // coarse time, frequency and drift from the spectrogram: per bin
            // and time, the sync tones' amplitude less the others', and all
            // four's (a bin's tones are 3 and 1 bins either side)
            let amp: Vec<f32> = ps.iter().map(|p| p.sqrt()).collect();
            let half = (self.cfg.fmax / df) as usize + 2 + maxdrift as usize + 2;
            let bin0 = 256 - half.min(250);
            let tones: Vec<[f32; 2]> = (bin0..=512 - bin0)
                .flat_map(|b| {
                    let row = |d: usize| &amp[(b + d - 3) * nffts..][..nffts];
                    let rows = (row(0), row(2), row(4), row(6));
                    (0..nffts).map(move |k| {
                        let (p0, p1, p2, p3) = (rows.0[k], rows.1[k], rows.2[k], rows.3[k]);
                        [(p1 + p3) - (p0 + p2), p0 + p1 + p2 + p3]
                    })
                })
                .collect();
            // the best (sync, lag, drift) of a bin: neighbouring candidates
            // share most of theirs
            let mut bins: Vec<Option<(f32, i32, i32)>> = vec![None; 513];
            for c in cands.iter_mut() {
                let mut smax = -1e30f32;
                let if0 = (c.freq / df + 256.0) as i32;
                for ifr in if0 - 2..=if0 + 2 {
                    let (sync1, k0, idrift) = *bins[ifr as usize].get_or_insert_with(|| {
                        let mut best = (-1e30f32, 0, 0);
                        // each drift's bin per symbol (the same for every k0)
                        let rows: Vec<[usize; 162]> = (-maxdrift..=maxdrift)
                            .map(|idrift| {
                                std::array::from_fn(|k| {
                                    let bin = (ifr as f64
                                        + (k as f64 - 81.0) / 81.0 * idrift as f64
                                            / (2.0 * df as f64))
                                        as usize;
                                    (bin - bin0) * nffts
                                })
                            })
                            .collect();
                        for k0 in -10..22i32 {
                            // the symbols inside the spectrogram
                            let k1 = ((1 - k0).max(0) / 2) as usize;
                            let k2 = ((nffts as i32 - k0 + 1) / 2).min(162) as usize;
                            for (idrift, rows) in (-maxdrift..=maxdrift).zip(&rows) {
                                let mut ss = 0f32;
                                let mut pow = 0f32;
                                for (k, (&row, &sign)) in
                                    rows.iter().zip(&SIGN).enumerate().take(k2).skip(k1)
                                {
                                    let [d, p] = tones[row + (k0 + 2 * k as i32) as usize];
                                    ss += sign * d;
                                    pow += p;
                                }
                                let sync1 = ss / pow;
                                if sync1 > best.0 {
                                    best = (sync1, k0, idrift);
                                }
                            }
                        }
                        best
                    });
                    if sync1 > smax {
                        smax = sync1;
                        c.shift = 128 * (k0 + 1);
                        c.drift = idrift as f32;
                        c.freq = (ifr - 256) as f32 * df;
                        c.sync = sync1;
                    }
                }
            }

            // refine lag and frequency on the sync vector
            for c in cands.iter_mut() {
                let (f0, shift0) = (c.freq, c.shift);
                let runs = Runs::new(&id, &qd, np, (f0, c.drift), shift0 - 160, shift0 + 160);
                // the best of some lags or frequencies (the first of equals)
                let best = |tries: [(f32, i32, f32); 5]| {
                    let mut best = (-1e30f32, tries[0]);
                    for (s, t) in runs.syncs(tries).into_iter().zip(tries) {
                        if s > best.0 {
                            best = (s, t);
                        }
                    }
                    best
                };
                let lags = |f: f32, lag: i32, step: i32, drift: f32| {
                    std::array::from_fn(|k| (f, lag + (k as i32 - 2) * step, drift))
                };
                let freqs = |f: f32, step: f32, lag: i32, drift: f32| {
                    std::array::from_fn(|k| (f + (k as f32 - 2.0) * step, lag, drift))
                };
                let mut drift1 = c.drift;
                let (_, (_, mut shift1, _)) = best(lags(f0, shift0, 64, drift1));
                let (mut sync1, (mut f1, ..)) = best(freqs(f0, 0.25, shift1, drift1));
                if ipass < 2 {
                    let [syncp, syncm] =
                        runs.syncs([(f1, shift1, drift1 + 0.5), (f1, shift1, drift1 - 0.5)]);
                    if syncp > sync1 {
                        drift1 += 0.5;
                        sync1 = syncp;
                    } else if syncm > sync1 {
                        drift1 -= 0.5;
                        sync1 = syncm;
                    }
                }
                if sync1 > minsync1 {
                    (_, (_, shift1, _)) = best(lags(f1, shift1, 16, drift1));
                    (sync1, (f1, ..)) = best(freqs(f1, 0.05, shift1, drift1));
                    *c = Cand {
                        freq: f1,
                        shift: shift1,
                        drift: drift1,
                        sync: sync1,
                        snr: c.snr,
                    };
                }
            }

            // drop duplicates (keeping the better) and weak syncs
            let mut kept: Vec<Cand> = vec![];
            for c in &cands {
                match kept
                    .iter()
                    .position(|k| (c.freq - k.freq).abs() < 0.05 && (c.shift - k.shift).abs() < 16)
                {
                    Some(k) => {
                        if c.sync > kept[k].sync {
                            kept[k] = *c;
                        }
                    }
                    None if c.sync > minsync2 => kept.push(*c),
                    None => {}
                }
            }

            for c in &kept {
                if late() {
                    self.cut_short += 1;
                    out.sort_by(|a, b| a.freq.total_cmp(&b.freq));
                    return out;
                }
                let (f1, shift1, drift1) = (c.freq, c.shift, c.drift);
                // the tone sums at each lag tried, shared by the block sizes
                let runs = Runs::new(&id, &qd, np, (f1, drift1), shift1 - 64, shift1 + 64);
                let adv = runs.symbol_steps();
                let mut sums_at: Vec<Option<Sums>> = vec![None; 128 / iifac as usize + 1];
                let mut found: Option<(fano::Fano, [u8; 162])> = None;
                let mut ib = 1;
                while ib <= nblocksize && found.is_none() {
                    let (blocksize, bitmetric) = if ib < 4 { (ib, false) } else { (1, true) };
                    let mut idt = 0;
                    while found.is_none() && idt <= 128 / iifac {
                        let mut ii = (idt + 1) / 2;
                        if idt % 2 == 1 {
                            ii = -ii;
                        }
                        ii *= iifac;
                        let sums =
                            sums_at[idt as usize].get_or_insert_with(|| runs.sums(shift1 + ii));
                        let mut symbols = sequence_detect(sums, &adv, symfac, blocksize, bitmetric);
                        let sq: f32 = symbols
                            .iter()
                            .map(|&s| {
                                let y = s as f32 - 128.0;
                                y * y
                            })
                            .sum();
                        let rms = (sq / 162.0).sqrt();
                        // no path's metric is higher than this: the better
                        // bit at every symbol
                        let bound = symbols.iter().map(|&s| self.best[s as usize]).sum();
                        let cycles = effort(&self.cfg, c.sync, bound, ib, (idt + 1) / 2, ipass);
                        if rms > minrms && cycles > 0 {
                            msg::deinterleave(&mut symbols);
                            let f = fano::fano(&symbols, 81, &self.mettab, delta, cycles);
                            if f.ok {
                                found = Some((f, symbols));
                            }
                        }
                        idt += 1;
                    }
                    ib += 1;
                }
                let Some((f, _)) = found else { continue };
                ndecodes_pass += 1;
                let mut data = [0u8; 11];
                data[..f.data.len()].copy_from_slice(&f.data);
                let Some(message) = msg::unpack(&data, &mut self.hashes) else {
                    continue;
                };
                let mut d7 = [0u8; 11];
                d7[..7].copy_from_slice(&data[..7]);
                d7[6] &= 0xc0;
                if self.cfg.passes > 1 {
                    subtract(
                        &mut id,
                        &mut qd,
                        np,
                        f1,
                        shift1,
                        drift1,
                        &msg::channel_symbols(&d7),
                    );
                }
                let call = message.text.split(' ').next().unwrap_or("").to_string();
                if uniques
                    .iter()
                    .any(|(c, f)| *c == call && (f1 - f).abs() < 4.0)
                {
                    continue;
                }
                uniques.push((call, f1));
                out.push(Decode {
                    message,
                    freq: CENTRE as f64 + f1 as f64,
                    dt: shift1 as f32 * DT - 1.0,
                    snr: c.snr,
                    drift: drift1,
                    sync: c.sync,
                    pass: ipass as u8 + 1,
                    cycles: f.cycles,
                });
            }
            ipass += 1;
        }
        out.sort_by(|a, b| a.freq.total_cmp(&b.freq));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed | 1;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f64 / (1u64 << 53) as f64
        };
        (0..n)
            .map(|_| {
                let (u, v) = (next().max(1e-12), next());
                ((-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()) as f32
            })
            .collect()
    }

    /// A WSPR signal at `f` Hz above the dial, starting `dt` s after
    /// 1 s, at `snr` dB in 2500 Hz against unit-variance noise.
    fn add(x: &mut [f32], text: &str, f: f64, dt: f64, snr: f64) {
        let sym = msg::channel_symbols(&msg::pack(text).unwrap());
        let amp = (2.0 * 10f64.powf(snr / 10.0) * 2500.0 / 6000.0).sqrt();
        let start = ((1.0 + dt) * 12_000.0) as usize;
        let mut ph = 0f64;
        for (k, &s) in sym.iter().enumerate() {
            let fk = f + (s as f64 - 1.5) * 12_000.0 / 8192.0;
            for n in 0..8192 {
                let i = start + k * 8192 + n;
                x[i] += (amp * ph.sin()) as f32;
                ph += 2.0 * std::f64::consts::PI * fk / 12_000.0;
            }
        }
    }

    #[test]
    fn cycles_by_the_odds() {
        let unlikely = |odds| {
            let c = Config {
                odds,
                ..Default::default()
            };
            effort(&c, 0.0, 0, 4, 8, 2)
        };
        assert_eq!(unlikely(0.0), 0);
        assert_eq!(unlikely(f32::INFINITY), 10_000);
    }

    #[test]
    fn decodes_synthetic_signals() {
        let mut x = noise(120 * 12_000, 5);
        add(&mut x, "K1ABC FN42 37", 1480.0, 0.0, -20.0);
        add(&mut x, "G0MBA JO01 23", 1550.3, 0.5, -24.0);
        let mut d = Decoder::new(Config::default());
        let got = d.decode(&x);
        let texts: Vec<&str> = got.iter().map(|d| d.message.text.as_str()).collect();
        assert_eq!(texts, ["K1ABC FN42 37", "G0MBA JO01 23"]);
        let k = &got[0];
        assert!((k.freq - 1480.0).abs() < 0.3, "{k:?}");
        assert!(k.dt.abs() < 0.1, "{k:?}");
        assert!((k.snr + 20.0).abs() < 2.5, "{k:?}");
        assert_eq!(k.message.call.as_deref(), Some("K1ABC"));
        assert_eq!(k.message.grid.as_deref(), Some("FN42"));
        assert_eq!(k.message.dbm, 37);
    }
}
