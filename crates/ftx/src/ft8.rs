// SPDX-License-Identifier: GPL-3.0-or-later
//! FT8 decoder for one 15-second slot of 12 kS/s audio.
//!
//! 1. **Candidates.** A spectrogram (symbol-length windows, 1/4-symbol
//!    steps, 1/2-tone bins; taken from the band below 3.2 kHz at
//!    3200 S/s) is searched for the three 7×7 Costas arrays; the sync
//!    score is the power on the Costas tones against the mean of the
//!    other tones, normalised by the band's typical score. A candidate
//!    must also show enough of the Costas tones on top there.
//! 2. **Per candidate.** The slot's spectrum around the candidate is
//!    shifted to 0 Hz and transformed back at 200 S/s (32 samples per
//!    symbol). Time and frequency are refined by correlating with the
//!    Costas tones coherently, then each symbol's 8 tone amplitudes are
//!    taken with a 32-point FFT.
//! 3. **Soft bits.** Bit likelihoods from single symbols and from
//!    coherent sums over 2 and 3 symbols (which gain when the phase holds
//!    over a few symbols), each tried with belief propagation, then
//!    ordered-statistics decoding.
//! 4. **Subtraction.** Decoded signals are rebuilt and subtracted from the
//!    audio, and the search runs again for what they covered.

use crate::coarse::{NEAR, Search, Spectrogram, Sync};
use crate::delay::delay;
use crate::js8;
use crate::ldpc::{self, Bp, Lanes, N};
use crate::lq8;
use crate::msg::{self, CallHashes, Message};
use crate::osd;
use crate::realfft::RealFft;
use crate::tones::{self, FT8_COSTAS, FT8_GRAY, Shape};
use crate::{FftScratch, wrap};
use num_complex::Complex32 as C32;
use rustfft::Fft;
use std::cell::RefCell;
use std::sync::Arc;
use web888_clock::Instant;
use web888_fft::Padded;

pub const RATE: f32 = 12_000.0;
pub const NSPS: usize = 1920;
pub const BAUD: f32 = RATE / NSPS as f32;
/// Samples in a slot.
pub const SLOT: usize = 15 * 12_000;
/// Nominal start of a transmission in the slot.
pub const T0: f32 = 0.5;

const NFFT1: usize = 192_000;
const DF1: f32 = RATE / NFFT1 as f32;
/// Candidates are taken at DS_NSPS samples a symbol, tone CENTRE at 0 Hz
/// (the tones and their margins are -34..28 Hz then).
const DS_NSPS: usize = 32;
const DS_RATE: f32 = BAUD * DS_NSPS as f32;
const NFFT2: usize = NFFT1 * DS_NSPS / NSPS;
const CENTRE: usize = 4;
/// Subtraction works at 200 S/s, tone 0 at 0 Hz.
const SUB_RATE: f32 = 200.0;
const SUB_N: usize = 3200;

/// Frequency offsets tried in the fine sync, Hz.
const FINE_DF: [f32; 11] = [-2.5, -2.0, -1.5, -1.0, -0.5, 0.0, 0.5, 1.0, 1.5, 2.0, 2.5];

/// Raised-cosine edges of the band taken for downsampling, 101 bins.
static TAPER: std::sync::LazyLock<[f32; 101]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|k| 0.5 * (1.0 - (std::f32::consts::PI * k as f32 / 101.0).cos()))
});

/// Band subtracted around tone 0 of a decoded signal, Hz.
const SUB_BELOW: f32 = 50.0;
const SUB_ABOVE: f32 = 94.0;

/// The spectrogram works on the band 0..3200 Hz at 3200 S/s: 512
/// samples per symbol, 1/4-symbol steps, 1/2-tone bins.
const SPEC_NSPS: usize = 512;
const SPEC_N: usize = NFFT1 * SPEC_NSPS / NSPS;
const SPEC_STEP: usize = SPEC_NSPS / 4;
const SPEC_NFFT: usize = 2 * SPEC_NSPS;
const SPEC_DF: f32 = BAUD / 2.0;
const SPEC_EDGE: f32 = 100.0;
/// Seconds per spectrogram step.
const SPEC_DT: f32 = NSPS as f32 / 4.0 / RATE;

/// The coarse search's start times, in its steps of 0.04 s either side of
/// the nominal one: ±2.5 s, and ±1.5 s after the first pass (what starts
/// further off is almost always strong enough for that one; a wider
/// search there costs more decodes, to chance candidates, than it finds).
const MAX_LAG: i32 = 62;
const MAX_LAG_LATER: i32 = 37;

#[derive(Clone, Debug)]
pub struct Config {
    pub f_min: f32,
    pub f_max: f32,
    /// Normalised sync score a candidate needs.
    pub sync_min: f32,
    pub max_candidates: usize,
    /// Costas symbols (of 21) that must have their tone on top at the
    /// coarse time peak, before the fine sync is spent on the candidate,
    /// and after it, before the soft bits and the decoders. No decode of
    /// the corpora has fewer (doc/m4-skimmers.md §3.3).
    pub sync_symbols_coarse: usize,
    pub sync_symbols: usize,
    /// The same count taken from the search's spectrogram (of the 21, or
    /// in proportion for a signal partly outside the slot), before the
    /// candidate is downsampled at all.
    pub sync_symbols_search: usize,
    /// Decoding passes, with subtraction between them.
    pub passes: usize,
    pub bp_iterations: usize,
    /// OSD search depth; `None` disables OSD.
    pub osd: Option<osd::Depth>,
    /// Reject OSD results that contradict more hard decisions than this.
    pub osd_max_hard_errors: usize,
    /// ... or whose soft distance is above this.
    pub osd_max_distance: f32,
    /// Largest distance ratio of an OSD result to the runner-up codeword,
    /// when no callsign in it has been heard and when one has.
    pub osd_max_ratio: f32,
    pub osd_max_ratio_known: f32,
    /// Bit LLRs are the soft metrics at unit standard deviation times this.
    pub llr_scale: f32,
    /// Log what happens to candidates within 5 Hz of this frequency.
    pub trace: Option<f32>,
    /// Keep the audio left after subtracting the decodes (`residual`).
    pub keep_residual: bool,
    /// JS8 frames (its Costas arrays) instead of FT8: the (174,87) code,
    /// CRC-12, tones without Gray code, plain FSK, no OSD
    /// ([`crate::js8`]). Decodes carry the 75 bits; `message.text` is the
    /// 12 characters, `message.i3` the frame type.
    pub js8: Option<[[u8; 7]; 3]>,
    /// LQ8: its Costas array and messages ([`crate::lq8`]).
    pub lq8: bool,
    /// Nominal start of a transmission in the slot, s.
    pub t0: f32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            f_min: 200.0,
            f_max: 3000.0,
            sync_min: 1.5,
            max_candidates: 400,
            sync_symbols_coarse: 5,
            sync_symbols: 8,
            sync_symbols_search: 7,
            passes: 3,
            bp_iterations: 30,
            osd: Some(osd::Depth {
                order1: 91,
                order2: 91,
                order3: 91,
            }),
            osd_max_hard_errors: 52,
            osd_max_distance: 90.0,
            osd_max_ratio: 0.65,
            osd_max_ratio_known: 0.75,
            llr_scale: 5.5,
            trace: None,
            keep_residual: false,
            js8: None,
            lq8: false,
            t0: T0,
        }
    }
}

impl Config {
    /// For LQ8. No OSD: its checks are for FT8's messages.
    pub fn lq8() -> Self {
        Config {
            lq8: true,
            osd: None,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug)]
pub struct Decode {
    pub message: Message,
    /// The 77 message bits.
    pub bits: u128,
    /// Audio frequency of tone 0, Hz.
    pub freq: f32,
    /// Start time relative to the nominal 0.5 s into the slot, seconds.
    pub dt: f32,
    /// SNR in 2500 Hz, dB (WSJT-X's scale).
    pub snr: f32,
    pub sync: f32,
    /// How it was decoded: 1-3 = symbols per soft-bit group; +10 if OSD.
    pub how: u8,
    pub pass: u8,
    /// For OSD decodes: soft distance, contradicted hard decisions, and
    /// the distance of the runner-up codeword.
    pub osd_distance: f32,
    pub hard_errors: usize,
    pub osd_second: f32,
}

/// Where the time went, accumulated over calls (CPU accounting, tuning).
#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub slots: u64,
    /// Slots whose decoding the deadline stopped.
    pub cut_short: u64,
    pub candidates: u64,
    pub search: std::time::Duration,
    pub sync: std::time::Duration,
    pub metrics: std::time::Duration,
    pub bp: std::time::Duration,
    pub osd: std::time::Duration,
    pub subtract: std::time::Duration,
}

struct Demod {
    f0: f32,
    /// Start of the signal in the slot, seconds.
    t: f32,
    sync: f32,
    cs: [[C32; 8]; 79],
    s8: Vec<[f32; 8]>,
    nsync: usize,
}

/// Soft bits of a signal at a known place, for tools that study the
/// decoder (`examples/ft8probe.rs`).
#[doc(hidden)]
pub struct Analysis {
    pub freq: f32,
    pub dt: f32,
    pub nsync: usize,
    pub metrics: [[f32; N]; 3],
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    freq: f32,
    dt: f32,
    sync: f32,
}

pub struct Decoder {
    cfg: Config,
    fft1: RealFft,
    sub_fft: Arc<dyn Fft<f32>>,
    sub_ifft: Arc<dyn Fft<f32>>,
    ifft2: Arc<dyn Fft<f32>>,
    spec_fft: Padded,
    spec_ifft: Arc<dyn Fft<f32>>,
    symbol_fft: Arc<dyn Fft<f32>>,
    bp: RefCell<Lanes>,
    /// Costas reference waveforms per tone at 200 S/s.
    tone_ref: [[C32; DS_NSPS]; 8],
    /// exp(-j 2 pi df n / 200) for each fine frequency offset.
    fine_tw: [[C32; DS_NSPS]; FINE_DF.len()],
    /// The Costas arrays and the tone of each 3-bit word.
    costas: [[u8; 7]; 3],
    map: [u8; 8],
    pub stats: Stats,
    residual: Vec<f32>,
    scratch: FftScratch,
    /// The coarse search's arrays, kept between passes and slots (each
    /// is most of a megabyte: a fresh mapping, zeroed, every pass).
    search: RefCell<SearchBufs>,
    /// The slot's audio, zero-padded.
    slot: Vec<f32>,
    /// Its spectrum.
    spectrum: Vec<C32>,
}

#[derive(Default)]
struct SearchBufs {
    z: Vec<C32>,
    g: Spectrogram,
    search: Search,
}

impl Decoder {
    pub fn new(cfg: Config) -> Self {
        let tone_ref = std::array::from_fn(|t| {
            std::array::from_fn(|n| {
                let t = t as f32 - CENTRE as f32;
                let ph = 2.0 * std::f32::consts::PI * t * n as f32 / DS_NSPS as f32;
                C32::new(ph.cos(), ph.sin())
            })
        });
        let js8 = cfg.js8.is_some();
        let costas = match cfg.js8 {
            Some(c) => c,
            None if cfg.lq8 => [lq8::COSTAS; 3],
            None => [FT8_COSTAS; 3],
        };
        Decoder {
            cfg,
            fft1: RealFft::new(NFFT1),
            sub_fft: web888_fft::plan(SUB_N, false),
            sub_ifft: web888_fft::plan(SUB_N, true),
            ifft2: web888_fft::plan(NFFT2, true),
            spec_fft: Padded::new(SPEC_NFFT),
            spec_ifft: web888_fft::plan(SPEC_N, true),
            symbol_fft: web888_fft::plan(DS_NSPS, false),
            bp: RefCell::new(Lanes::new(&if js8 { Bp::js8() } else { Bp::default() })),
            costas,
            map: if js8 { js8::TONE_MAP } else { FT8_GRAY },
            tone_ref,
            fine_tw: std::array::from_fn(|k| {
                std::array::from_fn(|n| {
                    let ph = -2.0 * std::f32::consts::PI * FINE_DF[k] * n as f32 / DS_RATE;
                    C32::new(ph.cos(), ph.sin())
                })
            }),
            stats: Stats::default(),
            residual: vec![],
            scratch: FftScratch::default(),
            search: RefCell::default(),
            slot: vec![],
            spectrum: vec![],
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// The last slot's audio without its decodes (with `keep_residual`).
    pub fn residual(&self) -> &[f32] {
        &self.residual
    }

    /// Decode a slot: `audio` starts at the slot boundary (up to 15 s;
    /// shorter is zero-padded).
    pub fn decode(&mut self, audio: &[f32], hashes: &mut CallHashes) -> Vec<Decode> {
        self.decode_until(audio, hashes, None)
    }

    /// Decode a slot, stopping at `deadline`: candidates go strongest
    /// first, and later passes only if there is time, so a short budget
    /// loses the weakest decodes.
    pub fn decode_until(
        &mut self,
        audio: &[f32],
        hashes: &mut CallHashes,
        deadline: Option<Instant>,
    ) -> Vec<Decode> {
        let mut x = std::mem::take(&mut self.slot);
        let n = audio.len().min(SLOT);
        x.clear();
        x.extend_from_slice(&audio[..n]);
        x.resize(SLOT, 0.0);
        let mut found: Vec<Decode> = vec![];
        self.stats.slots += 1;
        let mut spectrum = std::mem::take(&mut self.spectrum);
        // (the bins past those the search uses only for the residual)
        let bins = if self.cfg.keep_residual {
            NFFT1 / 2 + 1
        } else {
            SPEC_N
        };
        self.fft1.forward_into(&x, bins, &mut spectrum);
        self.slot = x;
        // Candidates tried so far, (freq, dt).
        let mut tried: Vec<(f32, f32)> = vec![];
        'passes: for pass in 1..=self.cfg.passes {
            let t = Instant::now();
            let cands = self.candidates(&spectrum, pass > 1);
            self.stats.search += t.elapsed();
            self.stats.candidates += cands.len() as u64;
            let mut new: Vec<Decode> = vec![];
            for c in cands {
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    self.stats.cut_short += 1;
                    found.extend(new);
                    break 'passes;
                }
                let traced = self.cfg.trace.is_some_and(|f| (f - c.freq).abs() < 5.0);
                if traced {
                    eprintln!("pass {pass} candidate {c:?}");
                }
                // In later passes only the bands that lost a signal have
                // changed; a candidate tried before elsewhere fails again.
                let near_tried = tried.iter().any(|&(f, t): &(f32, f32)| {
                    (f - c.freq).abs() < 1.6 && (t - c.dt).abs() < 0.05
                });
                let near_new = found.iter().any(|d| {
                    d.pass as usize == pass - 1
                        && c.freq > d.freq - SUB_BELOW
                        && c.freq < d.freq + SUB_ABOVE
                });
                if near_tried && !near_new {
                    continue;
                }
                tried.push((c.freq, c.dt));
                // Skip candidates sitting on a signal decoded in this pass:
                // the same signal (now subtracted) seen again. Those of
                // earlier passes may hide another signal at the same place.
                if new
                    .iter()
                    .any(|d| (d.freq - c.freq).abs() < 4.0 && (d.dt - c.dt).abs() < 0.08)
                {
                    if traced {
                        eprintln!("  on a decoded signal");
                    }
                    continue;
                }
                if let Some(mut d) = self.decode_candidate(&spectrum, c, hashes) {
                    if found.iter().chain(new.iter()).any(|e| e.bits == d.bits) {
                        continue;
                    }
                    d.pass = pass as u8;
                    // Subtract right away, so the candidates after it see
                    // the band without it.
                    let t = Instant::now();
                    self.subtract(&mut spectrum, &d);
                    self.stats.subtract += t.elapsed();
                    new.push(d);
                }
            }
            if new.is_empty() {
                break;
            }
            found.extend(new);
        }
        if self.cfg.keep_residual {
            self.residual = self.audio(&spectrum);
        }
        self.spectrum = spectrum;
        found
    }

    #[doc(hidden)]
    pub fn analyze(&mut self, audio: &[f32], freq: f32, dt: f32) -> Analysis {
        let mut x = vec![0f32; SLOT];
        let n = audio.len().min(SLOT);
        x[..n].copy_from_slice(&audio[..n]);
        let spectrum = self.spectrum(&x);
        let d = self
            .demod(
                &spectrum,
                Candidate {
                    freq,
                    dt,
                    sync: 0.0,
                },
                0,
            )
            .expect("no gate");
        Analysis {
            freq: d.f0,
            dt: d.t - self.cfg.t0,
            nsync: d.nsync,
            metrics: [1, 2, 3].map(|nsym| soft_bits(&d.cs, nsym, self.cfg.llr_scale, &self.map)),
        }
    }

    /// Soft bits exactly at `freq` and `dt`, without refinement.
    #[doc(hidden)]
    pub fn analyze_at(&mut self, audio: &[f32], freq: f32, dt: f32) -> Analysis {
        let mut x = vec![0f32; SLOT];
        let n = audio.len().min(SLOT);
        x[..n].copy_from_slice(&audio[..n]);
        let spectrum = self.spectrum(&x);
        let t = (dt + self.cfg.t0) * DS_RATE;
        let i0 = t.floor();
        let cd = self.downsample_shifted(&spectrum, freq, (t - i0) / DS_RATE);
        let (cs, _, nsync) = self.symbols(&cd, i0 as i64);
        Analysis {
            freq,
            dt,
            nsync,
            metrics: [1, 2, 3].map(|nsym| soft_bits(&cs, nsym, self.cfg.llr_scale, &self.map)),
        }
    }

    /// Real audio back from the positive half of a slot spectrum.
    fn audio(&self, spectrum: &[C32]) -> Vec<f32> {
        let mut x = self.fft1.inverse(spectrum);
        x.truncate(SLOT);
        x.iter_mut().for_each(|v| *v /= NFFT1 as f32);
        x
    }

    /// Remove a decoded signal from the slot spectrum: rebuild it at
    /// 200 S/s, take its slowly varying complex amplitude from the
    /// received samples, and subtract its spectrum.
    fn subtract(&self, spectrum: &mut [C32], d: &Decode) {
        let t = (d.dt + self.cfg.t0) * SUB_RATE;
        let i0 = t.floor();
        let frac = (t - i0) / SUB_RATE;
        let i0 = i0 as i64;
        let cd = self.downsample_to(&*self.sub_ifft, spectrum, d.freq, frac, 0);
        let reference = tones::synth_complex(
            &self.tones(d.bits),
            BAUD as f64,
            self.shape(),
            0.0,
            SUB_RATE as f64,
        );
        let at = |n: usize| wrap(i0 + n as i64, SUB_N);
        let camp: Vec<C32> = reference
            .iter()
            .enumerate()
            .map(|(n, r)| cd[at(n)] * r.conj())
            .collect();
        // Two 33-sample moving averages: a triangle 1/3 s wide.
        let amp = boxcar(&boxcar(&camp, 33), 33);
        let mut s = vec![C32::default(); SUB_N];
        for (n, (a, r)) in amp.iter().zip(&reference).enumerate() {
            s[at(n)] = a * r;
        }
        self.scratch.run(&*self.sub_fft, &mut s);
        // Back to the unshifted time base, and to the spectrum's scale
        // (downsampling scaled by 1 / sqrt(NFFT1 SUB_N)).
        let scale = ((NFFT1 * SUB_N) as f32).sqrt() / SUB_N as f32;
        // The model covers -100..100 Hz around tone 0 at 200 S/s; take
        // the GFSK sidelobes too (about 1 % of the power is outside the
        // band the amplitude was measured in).
        let ib0 = (d.freq / DF1).round() as i64;
        let ib = (ib0 - (SUB_BELOW / DF1) as i64).max(1);
        let it = (ib0 + (SUB_ABOVE / DF1) as i64).min(spectrum.len() as i64 - 1);
        for bin in ib..=it {
            let k = bin - ib0;
            let ph = -2.0 * std::f32::consts::PI * k as f32 * DF1 * frac;
            let v = s[wrap(k, SUB_N)] * C32::new(ph.cos(), ph.sin()) * scale;
            spectrum[bin as usize] -= v;
        }
    }

    fn spectrum(&self, x: &[f32]) -> Vec<C32> {
        self.fft1.forward(x)
    }

    /// The slot's band 0..SPEC_RATE Hz as a complex signal at SPEC_RATE,
    /// for the spectrogram: a symbol is then a power of two samples
    /// long, and the frames' FFTs are short and radix-2 (on the A9 a
    /// tenth of the time of FFTs of the audio itself).
    fn baseband(&self, spectrum: &[C32], c: &mut Vec<C32>) {
        c.clear();
        c.extend_from_slice(&spectrum[..SPEC_N]);
        // Raised-cosine edges, SPEC_EDGE Hz wide.
        let ne = (SPEC_EDGE / DF1) as usize;
        for k in 0..ne {
            let w = 0.5 * (1.0 - (std::f32::consts::PI * k as f32 / ne as f32).cos());
            c[k] *= w;
            c[SPEC_N - 1 - k] *= w;
        }
        self.scratch.run(&*self.spec_ifft, c);
    }

    /// Coarse search on a spectrogram of the slot spectrum.
    fn candidates(&self, spectrum: &[C32], later: bool) -> Vec<Candidate> {
        let nsteps = SLOT / (NSPS / 4) - 3;
        let i_min = (self.cfg.f_min / SPEC_DF) as usize;
        // The tones above the highest candidate stay below the band's edge.
        let top = ((RATE * SPEC_NSPS as f32 / NSPS as f32 - SPEC_EDGE) / SPEC_DF) as usize;
        let i_max = ((self.cfg.f_max / SPEC_DF) as usize).min(top - 16);
        let mut bufs = self.search.borrow_mut();
        let SearchBufs { z, g, search } = &mut *bufs;
        self.baseband(spectrum, z);
        // the tones above the last bin, and what the search needs to spare
        let nbins = (i_max + 16 + 7).next_multiple_of(8);
        g.take(z, &self.spec_fft, SPEC_NSPS, SPEC_STEP, nsteps, nbins);
        let j0 = (self.cfg.t0 / SPEC_DT).round() as i32;
        let sync = Sync {
            at: [0, 36, 72],
            tones: self.costas,
            runs: &[(0, 3), (1, 3)],
            start: j0,
        };
        let max_lag = if later { MAX_LAG_LATER } else { MAX_LAG };
        let spans = [(-max_lag, max_lag), (-NEAR, NEAR)];
        let best = search.peaks::<3, 7, 7>(g, &sync, &spans, i_min, i_max);
        // Normalise by the 40th percentile of the best scores.
        let mut sorted: Vec<f32> = best[0].iter().map(|b| b.sync).collect();
        sorted.sort_by(f32::total_cmp);
        let base = sorted
            .get(sorted.len() * 2 / 5)
            .copied()
            .unwrap_or(1.0)
            .max(1e-9);
        let mut cands = vec![];
        for (k, b) in best[0].iter().zip(&best[1]).enumerate() {
            let freq = (i_min + k) as f32 * SPEC_DF;
            for (sv, lag) in [(b.0.sync, b.0.lag), (b.1.sync, b.1.lag)] {
                let sync = sv / base;
                if sync >= self.cfg.sync_min {
                    cands.push(Candidate {
                        freq,
                        dt: lag as f32 * SPEC_DT,
                        sync,
                    });
                }
            }
        }
        cands.sort_by(|a, b| b.sync.total_cmp(&a.sync));
        // Keep the strongest of near duplicates.
        let mut kept: Vec<Candidate> = vec![];
        for c in cands {
            if kept
                .iter()
                .any(|k| (k.freq - c.freq).abs() < 4.0 && (k.dt - c.dt).abs() < 0.04 + 1e-3)
            {
                continue;
            }
            // The hard sync check on the spectrogram (`sync_symbols_search`).
            let i = (c.freq / SPEC_DF).round() as usize;
            let lag = (c.dt / SPEC_DT).round() as i32;
            let (mut hits, mut seen) = (0, 0);
            for a in 0..3 {
                for (k, &tone) in self.costas[a as usize].iter().enumerate() {
                    let j = j0 + lag + 4 * (36 * a + k as i32);
                    if j < 0 || j as usize >= nsteps {
                        continue;
                    }
                    let row = &g.row(j as usize)[i..];
                    let top = (0..8)
                        .max_by(|&x, &y| row[2 * x].total_cmp(&row[2 * y]))
                        .unwrap();
                    seen += 1;
                    hits += (top == tone as usize) as usize;
                }
            }
            if hits * 21 < self.cfg.sync_symbols_search * seen {
                continue;
            }
            kept.push(c);
            if kept.len() >= self.cfg.max_candidates {
                break;
            }
        }
        kept
    }

    /// The slot around `f0` (tone 0) at DS_RATE.
    fn downsample(&self, spectrum: &[C32], f0: f32) -> Vec<C32> {
        self.downsample_shifted(spectrum, f0, 0.0)
    }

    /// Same, advanced by `shift` seconds (sample n is at n / DS_RATE +
    /// shift).
    fn downsample_shifted(&self, spectrum: &[C32], f0: f32, shift: f32) -> Vec<C32> {
        let centre = CENTRE * NFFT1 / NSPS;
        self.downsample_to(&*self.ifft2, spectrum, f0, shift, centre)
    }

    /// Same, at the rate `ifft` gives, with the bin `centre` above `f0`
    /// at 0 Hz.
    fn downsample_to(
        &self,
        ifft: &dyn Fft<f32>,
        spectrum: &[C32],
        f0: f32,
        shift: f32,
        centre: usize,
    ) -> Vec<C32> {
        let n2 = ifft.len();
        let i0 = (f0 / DF1).round() as i64;
        let ib = (i0 - (1.5 * BAUD / DF1) as i64).max(1);
        let it = (i0 + (8.5 * BAUD / DF1) as i64).min(spectrum.len() as i64 - 1);
        let mut c = vec![C32::default(); n2];
        let nb = (it - ib + 1) as usize;
        let scale = 1.0 / ((NFFT1 * n2) as f32).sqrt();
        // The time shift is a phase ramp over the bins: a rotating phasor.
        let ramp = 2.0 * std::f32::consts::PI * DF1 * shift;
        let step = C32::new(ramp.cos(), ramp.sin());
        let ph0 = ramp * (ib - i0) as f32;
        let mut rot = C32::new(ph0.cos(), ph0.sin());
        let first = wrap(ib - i0 - centre as i64, n2);
        let mut taken = spectrum[ib as usize..].iter().take(nb);
        let mut fill = |c: &mut [C32]| {
            for (c, v) in c.iter_mut().zip(&mut taken) {
                *c = v * scale;
                if shift != 0.0 {
                    *c *= rot;
                    rot *= step;
                }
            }
        };
        let (low, high) = c.split_at_mut(first);
        fill(high);
        fill(low);
        // the edges' tapers
        let taper = TAPER.len().min(nb / 2);
        for k in 0..taper {
            let w = TAPER[k * TAPER.len() / taper];
            c[wrap((first + k) as i64, n2)] *= w;
            c[wrap((first + nb - 1 - k) as i64, n2)] *= w;
        }
        self.scratch.run(ifft, &mut c);
        c
    }

    /// Coherent Costas correlation (at DS_RATE): the power of each sync
    /// symbol's correlation with its tone, summed, at `n` consecutive
    /// start samples from `first`. Each
    /// Costas symbol's correlation is one DFT bin of a symbol's window,
    /// so a step of the window updates it with a sliding DFT:
    /// X(s + 1) = (X(s) - x(s) + x(s + n)) e^(j 2 pi tone / n).
    fn sync_lags(&self, cd: &[C32], first: i64, n: usize) -> Vec<f32> {
        let at = |i: i64| {
            if i >= 0 && (i as usize) < cd.len() {
                cd[i as usize]
            } else {
                C32::default()
            }
        };
        let mut sum = vec![0f32; n];
        for a in 0..3 {
            for (k, &tone) in self.costas[a].iter().enumerate() {
                let r = &self.tone_ref[tone as usize];
                let step = r[1];
                let start = first + (DS_NSPS * (36 * a + k)) as i64;
                let mut x: C32 = (0..DS_NSPS)
                    .map(|j| at(start + j as i64) * r[j].conj())
                    .sum();
                for (lag, s) in sum.iter_mut().enumerate() {
                    if lag > 0 {
                        let s0 = start + lag as i64 - 1;
                        x = (x - at(s0) + at(s0 + DS_NSPS as i64)) * step;
                    }
                    *s += x.norm_sqr();
                }
            }
        }
        sum
    }

    /// The same at start sample `i0` for each of the frequency offsets in
    /// `FINE_DF`. An offset only rotates the products within a symbol (a
    /// common phase per symbol doesn't change the power), so a table of
    /// a symbol's rotations per offset does it.
    fn sync_fine_df(&self, cd: &[C32], i0: i64) -> [f32; FINE_DF.len()] {
        let mut sum = [0f32; FINE_DF.len()];
        let mut p = [C32::default(); DS_NSPS];
        for a in 0..3 {
            for (k, &tone) in self.costas[a].iter().enumerate() {
                let start = i0 + (DS_NSPS * (36 * a + k)) as i64;
                for (n, (pn, r)) in p.iter_mut().zip(&self.tone_ref[tone as usize]).enumerate() {
                    let idx = start + n as i64;
                    *pn = if idx >= 0 && (idx as usize) < cd.len() {
                        cd[idx as usize] * r.conj()
                    } else {
                        C32::default()
                    };
                }
                for (s, t) in sum.iter_mut().zip(&self.fine_tw) {
                    *s += p.iter().zip(t).map(|(a, b)| a * b).sum::<C32>().norm_sqr();
                }
            }
        }
        sum
    }

    /// How many of the 21 Costas symbols of a signal starting at sample
    /// `i0` have their tone on top: the hard sync check on the sync
    /// symbols alone.
    fn sync_hits(&self, cd: &[C32], i0: i64) -> usize {
        let mut n = 0;
        let mut buf = [C32::default(); DS_NSPS];
        for a in 0..3 {
            for (k, &tone) in self.costas[a].iter().enumerate() {
                let start = i0 + (DS_NSPS * (36 * a + k)) as i64;
                for (j, b) in buf.iter_mut().enumerate() {
                    let idx = start + j as i64;
                    *b = if idx >= 0 && (idx as usize) < cd.len() {
                        cd[idx as usize]
                    } else {
                        C32::default()
                    };
                }
                self.scratch.run(&*self.symbol_fft, &mut buf);
                let top = (0..8)
                    .max_by(|&x, &y| {
                        let p = |t| buf[tone_bin(t)].norm_sqr();
                        p(x).total_cmp(&p(y))
                    })
                    .unwrap();
                n += (top == tone as usize) as usize;
            }
        }
        n
    }

    /// Each symbol's 8 tone amplitudes for a signal starting at sample
    /// `i0`, and how many Costas symbols have their tone on top.
    fn symbols(&self, cd: &[C32], i0: i64) -> ([[C32; 8]; 79], Vec<[f32; 8]>, usize) {
        let mut cs = [[C32::default(); 8]; 79];
        let mut buf = [C32::default(); DS_NSPS];
        for (k, row) in cs.iter_mut().enumerate() {
            let start = i0 + (k * DS_NSPS) as i64;
            for (n, b) in buf.iter_mut().enumerate() {
                let idx = start + n as i64;
                *b = if idx >= 0 && (idx as usize) < cd.len() {
                    cd[idx as usize]
                } else {
                    C32::default()
                };
            }
            self.scratch.run(&*self.symbol_fft, &mut buf);
            *row = std::array::from_fn(|t| buf[tone_bin(t)]);
        }
        let s8: Vec<[f32; 8]> = cs
            .iter()
            .map(|r| std::array::from_fn(|t| r[t].norm()))
            .collect();

        // Hard sync check: how many Costas symbols have their tone on top.
        let mut nsync = 0;
        for a in 0..3 {
            for k in 0..7 {
                let row = &s8[36 * a + k];
                let top = (0..8).max_by(|&x, &y| row[x].total_cmp(&row[y])).unwrap();
                if top == self.costas[a][k] as usize {
                    nsync += 1;
                }
            }
        }
        (cs, s8, nsync)
    }

    /// Refine a candidate and take its symbols' tone amplitudes. `None`
    /// for one with fewer than `coarse_min` Costas symbols right at the
    /// coarse time peak: most candidates are sidelobes of other signals
    /// or noise, and stop here, before the fine sync and the 79 symbols.
    fn demod(&mut self, spectrum: &[C32], c: Candidate, coarse_min: usize) -> Option<Demod> {
        let t = Instant::now();
        let mut f0 = c.freq;
        let mut cd = self.downsample(spectrum, f0);
        let nominal = ((c.dt + self.cfg.t0) * DS_RATE).round() as i64;
        // The peak of sync over start samples first..first + len (the
        // first of equal ones), and the values around it.
        let peak = |v: &[f32], first: i64| {
            let mut best = (first, 0f32);
            for (k, &s) in v.iter().enumerate() {
                if s > best.1 {
                    best = (first + k as i64, s);
                }
            }
            best
        };
        // The coarse step is 1/4 symbol: 5/16 of one either way, and a
        // neighbour on each side for the sub-sample peak.
        const W: i64 = (DS_NSPS as i64 * 5 + 8) / 16;
        let first = nominal - W;
        let mut lags = (
            first - 1,
            self.sync_lags(&cd, first - 1, 2 * W as usize + 3),
        );
        let (mut i0, mut best) = peak(&lags.1[1..2 * W as usize + 2], first);
        if coarse_min > 0 && self.sync_hits(&cd, i0) < coarse_min {
            self.stats.sync += t.elapsed();
            if self.cfg.trace.is_some_and(|f| (f - c.freq).abs() < 5.0) {
                eprintln!("  too few sync symbols at the coarse peak");
            }
            return None;
        }
        // Frequency in 0.5 Hz steps, then a parabola through the peak.
        let fs = self.sync_fine_df(&cd, i0);
        let kb = (0..fs.len())
            .max_by(|&a, &b| fs[a].total_cmp(&fs[b]))
            .unwrap();
        let mut df = (kb as f32 - 5.0) * 0.5;
        if kb > 0 && kb < fs.len() - 1 {
            df += 0.5 * parabola_peak(fs[kb - 1], fs[kb], fs[kb + 1]);
        }
        if df.abs() > 0.05 {
            f0 += df;
            // A shift this small (under 3 Hz of a 62 Hz band) is a phase
            // rotation of the samples: on the A9 an inverse FFT less.
            rotate(&mut cd, -df / DS_RATE);
            const W: i64 = (DS_NSPS as i64 + 4) / 8;
            let first = i0 - W;
            lags = (
                first - 1,
                self.sync_lags(&cd, first - 1, 2 * W as usize + 3),
            );
            (i0, best) = peak(&lags.1[1..2 * W as usize + 2], first);
        }
        // Time to a fraction of a sample (the neighbours are in `lags`).
        let near = |i: i64| lags.1[(i - lags.0) as usize];
        let p = parabola_peak(near(i0 - 1), best, near(i0 + 1));
        let frac = p.clamp(-0.5, 0.5);
        if frac.abs() > 0.05 {
            cd = delay(&cd, frac);
        }

        self.stats.sync += t.elapsed();
        let t = Instant::now();
        let (cs, s8, nsync) = self.symbols(&cd, i0);
        let traced = self.cfg.trace.is_some_and(|f| (f - c.freq).abs() < 5.0);
        if traced {
            let hard: String = s8
                .iter()
                .map(|r| {
                    (b'0' + (0..8).max_by(|&x, &y| r[x].total_cmp(&r[y])).unwrap() as u8) as char
                })
                .collect();
            eprintln!("  fine: f0 {f0:.2} i0 {i0} sync {best:.3e} nsync {nsync}\n  hard {hard}");
        }
        self.stats.metrics += t.elapsed();
        Some(Demod {
            f0,
            // A symbol's samples stand for the time from half a sample
            // before the first to half after the last, so the correlation
            // peaks half a sample late. The symbols are the better for it;
            // the subtraction needs the true start.
            t: (i0 as f32 + frac - 0.5) / DS_RATE,
            sync: best,
            cs,
            s8,
            nsync,
        })
    }

    fn decode_candidate(
        &mut self,
        spectrum: &[C32],
        c: Candidate,
        hashes: &mut CallHashes,
    ) -> Option<Decode> {
        let traced = self.cfg.trace.is_some_and(|f| (f - c.freq).abs() < 5.0);
        let Demod {
            f0,
            t: t_start,
            sync: best,
            cs,
            s8,
            nsync,
        } = self.demod(spectrum, c, self.cfg.sync_symbols_coarse)?;
        if nsync < self.cfg.sync_symbols {
            return None;
        }
        let t = Instant::now();

        let metrics: [[f32; N]; 3] =
            [1, 2, 3].map(|nsym| soft_bits(&cs, nsym, self.cfg.llr_scale, &self.map));
        self.stats.metrics += t.elapsed();
        let t = Instant::now();
        let mut result = None;
        self.bp
            .borrow_mut()
            .decode(&metrics, self.cfg.bp_iterations, |k, c| {
                let how = [1u8, 2, 3][k];
                result = self.accept(c, None, &s8, f0, t_start, best, how, hashes);
                result.is_some()
            });
        self.stats.bp += t.elapsed();
        if result.is_some() {
            return result;
        }
        let t = Instant::now();
        if let Some(depth) = self.cfg.osd.filter(|_| self.cfg.js8.is_none()) {
            'osd: for (m, how) in metrics.iter().zip([1u8, 2, 3]) {
                if let Some(f) = osd::decode(m, depth) {
                    if traced {
                        let text = crate::crc::check(ldpc::message(&f.codeword))
                            .and_then(|b| msg::unpack(b, &mut CallHashes::default()))
                            .map(|m| m.text);
                        eprintln!(
                            "  osd nsym {how}: hard errors {} distance {:.1} {text:?}",
                            f.hard_errors, f.distance
                        );
                    }
                    {
                        result = self
                            .accept(
                                &f.codeword,
                                Some(&f),
                                &s8,
                                f0,
                                t_start,
                                best,
                                how + 10,
                                hashes,
                            )
                            .map(|mut d| {
                                d.osd_distance = f.distance;
                                d.hard_errors = f.hard_errors;
                                d.osd_second = f.second;
                                d
                            });
                        if result.is_some() {
                            break 'osd;
                        }
                    }
                }
            }
        }
        self.stats.osd += t.elapsed();
        if traced {
            eprintln!(
                "  result {:?}",
                result.as_ref().map(|d: &Decode| &d.message.text)
            );
        }
        result
    }

    /// OSD finds a CRC-valid codeword near almost anything if it searches
    /// enough, so its results must also look like real traffic: a
    /// standard message with plausible callsigns, close to the received
    /// bits. With a callsign heard before, it may be further away.
    fn osd_plausible(&self, m: &Message, f: &osd::Found, hashes: &CallHashes) -> bool {
        let c = &self.cfg;
        osd_plausible(
            m,
            f,
            hashes,
            c.osd_max_hard_errors,
            c.osd_max_distance,
            c.osd_max_ratio,
            c.osd_max_ratio_known,
        )
    }

    /// The tones of a decode's bits.
    fn tones(&self, bits: u128) -> [u8; 79] {
        match self.cfg.js8 {
            Some(c) => js8::tones(js8::with_crc(bits), &c),
            None => tones::ft8_with(bits, &self.costas[0]),
        }
    }

    fn shape(&self) -> Shape {
        if self.cfg.js8.is_some() {
            Shape::Fsk
        } else {
            Shape::Ft8
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn accept(
        &self,
        cw: &ldpc::Bits,
        osd: Option<&osd::Found>,
        s8: &[[f32; 8]],
        f0: f32,
        t_start: f32,
        sync: f32,
        how: u8,
        hashes: &mut CallHashes,
    ) -> Option<Decode> {
        let (bits, message) = if self.cfg.js8.is_some() {
            let bits = js8::check(js8::message(cw))?;
            let (text, i3) = js8::text(bits);
            (
                bits,
                Message {
                    text,
                    sender: None,
                    grid: None,
                    calls: vec![],
                    i3,
                    n3: 0,
                },
            )
        } else {
            let a91 = ldpc::message(cw);
            let bits = crate::crc::check(a91)?;
            let message = if self.cfg.lq8 {
                lq8::message(bits, &hashes.lq8)
            } else {
                msg::peek(bits, hashes)
            };
            (bits, message?)
        };
        if bits == 0 {
            return None;
        }
        if let Some(f) = osd
            && !self.osd_plausible(&message, f, hashes)
        {
            return None;
        }
        for c in &message.calls {
            if self.cfg.lq8 {
                hashes.lq8.save(c);
            } else {
                hashes.save(c);
            }
        }
        let tones = self.tones(bits);
        let mut xsig = 0.0;
        let mut xnoi = 0.0;
        for (k, &t) in tones.iter().enumerate() {
            xsig += s8[k][t as usize].powi(2);
            xnoi += s8[k][(t as usize + 4) % 8].powi(2);
        }
        let ratio = (xsig / xnoi.max(1e-12) - 1.0).max(1e-3);
        let snr = (10.0 * ratio.log10() - 27.0).max(-24.0);
        Some(Decode {
            message,
            bits,
            freq: f0,
            dt: t_start - self.cfg.t0,
            snr,
            sync,
            how,
            pass: 0,
            osd_distance: 0.0,
            hard_errors: 0,
            osd_second: 0.0,
        })
    }
}

/// See `Decoder::osd_plausible`; shared with FT4.
/// A decode that may well be false: found by OSD (the search that finds
/// a codeword near noise), with a call nobody was heard sending in full
/// (`<...>`), or at -20 dB or weaker. Spot reporting waits for the call
/// to be decoded again before believing one.
pub fn uncertain(d: &Decode) -> bool {
    d.how >= 10 || d.message.text.contains("<...>") || d.snr <= -20.0
}

pub(crate) fn osd_plausible(
    m: &Message,
    f: &osd::Found,
    hashes: &CallHashes,
    max_hard_errors: usize,
    max_distance: f32,
    max_ratio: f32,
    max_ratio_known: f32,
) -> bool {
    if f.hard_errors > max_hard_errors || f.distance > max_distance {
        return false;
    }
    if m.i3 != 1
        || !m
            .calls
            .iter()
            .all(|c| msg::plausible_call(c) && !c.ends_with("/R"))
    {
        return false;
    }
    // A real signal's codeword is much closer than the chance ones that
    // pass the CRC; a false decode is just the best of those.
    let ratio = if f.second.is_finite() {
        f.distance / f.second
    } else {
        0.0
    };
    let known = m.calls.iter().any(|c| hashes.knows(c));
    ratio <= if known { max_ratio_known } else { max_ratio }
}

/// Offset (in steps, -0.5..0.5 when `b` is the largest) of the peak of
/// a parabola through three equally spaced values.
pub(crate) fn parabola_peak(a: f32, b: f32, c: f32) -> f32 {
    let d = a - 2.0 * b + c;
    if d >= 0.0 { 0.0 } else { 0.5 * (a - c) / d }
}

/// Bit log-likelihoods from coherent sums over groups of `nsym` symbols.
fn soft_bits(cs: &[[C32; 8]; 79], nsym: usize, scale: f32, map: &[u8; 8]) -> [f32; N] {
    let mut out = [0f32; N];
    // once, not per group (zeroing 6 kB each time): z[0] is the only
    // value read before it is written
    let mut z = [C32::default(); 512];
    let mut s2 = [0u32; 512];
    for half in 0..2 {
        let base = if half == 0 { 7 } else { 43 };
        let mut ks = 0;
        while ks < 29 {
            let ns = nsym.min(29 - ks);
            let nt = 1usize << (3 * ns);
            // Squared magnitudes: the maxima are the same, and only the
            // winners need a square root (512 of them for 3 symbols).
            // The sums over the group's symbols for every tone sequence,
            // the first symbol's tone in the top bits: built a symbol at a
            // time, sharing the partial sums.
            z[0] = C32::default();
            let mut len = 1;
            for j in 0..ns {
                let row = &cs[base + ks + j];
                for i in (0..len).rev() {
                    let p = z[i];
                    for (t, &g) in map.iter().enumerate() {
                        z[i * 8 + t] = p + row[g as usize];
                    }
                }
                len *= 8;
            }
            // as bits: non-negative floats order as their bit patterns,
            // and an integer max is a fraction of a VFP compare's cost
            for (v, z) in s2[..nt].iter_mut().zip(&z) {
                *v = z.norm_sqr().to_bits();
            }
            let nbits = 3 * ns;
            for ib in 0..nbits {
                // the indices with this bit set: runs of `run` after runs
                // of `run` without it
                let run = 1 << (nbits - 1 - ib);
                let (one, zero) = bit_maxima(&s2[..nt], run);
                out[(29 * half + ks) * 3 + ib] =
                    f32::from_bits(one).sqrt() - f32::from_bits(zero).sqrt();
            }
            ks += ns;
        }
    }
    // Unit standard deviation, then the LLR scale.
    let n = N as f32;
    let mean = out.iter().sum::<f32>() / n;
    let var = out.iter().map(|v| v * v).sum::<f32>() / n - mean * mean;
    let sd = var.max(1e-12).sqrt();
    for v in out.iter_mut() {
        *v *= scale / sd;
    }
    out
}

/// The largest of `v` (float bit patterns, non-negative) at indices with
/// the bit of value `run` set, and the largest at those without.
pub(crate) fn bit_maxima(v: &[u32], run: usize) -> (u32, u32) {
    let (mut one, mut zero) = (0u32, 0u32);
    for c in v.chunks_exact(2 * run) {
        let (z, o) = c.split_at(run);
        zero = z.iter().fold(zero, |m, &x| m.max(x));
        one = o.iter().fold(one, |m, &x| m.max(x));
    }
    (one, zero)
}

/// The symbol DFT's bin of tone `t`.
fn tone_bin(t: usize) -> usize {
    (t + DS_NSPS - CENTRE) % DS_NSPS
}

/// Turn `v` by `cycles` per sample (a frequency shift).
fn rotate(v: &mut [C32], cycles: f32) {
    let step = 2.0 * std::f32::consts::PI * cycles;
    let rot = C32::new(step.cos(), step.sin());
    let mut ph = C32::new(1.0, 0.0);
    for x in v.iter_mut() {
        *x *= ph;
        ph *= rot;
    }
}

/// Centred moving average of width `w`, averaging only over the samples
/// that exist near the ends.
pub(crate) fn boxcar(v: &[C32], w: usize) -> Vec<C32> {
    let mut acc = Vec::with_capacity(v.len() + 1);
    let mut sum = C32::default();
    acc.push(sum);
    for &x in v {
        sum += x;
        acc.push(sum);
    }
    let h = w / 2;
    (0..v.len())
        .map(|i| {
            let lo = i.saturating_sub(h);
            let hi = (i + w - h).min(v.len());
            (acc[hi] - acc[lo]) / (hi - lo) as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u64, sd: f32) -> Vec<f32> {
        // xorshift + Box-Muller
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
                ((-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()) as f32 * sd
            })
            .collect()
    }

    /// Signal at `snr` dB in 2500 Hz against unit-variance noise.
    fn add_signal(x: &mut [f32], text: &str, f0: f32, dt: f32, snr: f32) {
        let m = msg::pack(text).unwrap();
        let t = tones::ft8(m);
        // Noise power in 2500 Hz = 2500/6000 of the total (unit variance).
        let amp = (2.0 * 10f32.powf(snr / 10.0) * 2500.0 / 6000.0).sqrt();
        let start = ((T0 + dt) * RATE) as usize;
        let s = tones::synth(
            &t,
            BAUD as f64,
            Shape::Ft8,
            f0 as f64,
            RATE as f64,
            start,
            x.len(),
            amp,
        );
        for (a, b) in x.iter_mut().zip(s) {
            *a += b;
        }
    }

    #[test]
    fn decodes_synthetic_signals() {
        let mut x = noise(SLOT, 7, 1.0);
        add_signal(&mut x, "CQ K1ABC FN42", 1000.0, 0.0, -10.0);
        add_signal(&mut x, "K1ABC W9XYZ -07", 1500.3, 0.3, -15.0);
        add_signal(&mut x, "W9XYZ K1ABC R-12", 2200.0, -0.4, -18.0);
        let mut d = Decoder::new(Config::default());
        let mut h = CallHashes::default();
        let got = d.decode(&x, &mut h);
        let texts: Vec<&str> = got.iter().map(|d| d.message.text.as_str()).collect();
        for want in ["CQ K1ABC FN42", "K1ABC W9XYZ -07", "W9XYZ K1ABC R-12"] {
            assert!(texts.contains(&want), "{want} not in {texts:?}");
        }
        let cq = got
            .iter()
            .find(|d| d.message.text == "CQ K1ABC FN42")
            .unwrap();
        assert!((cq.freq - 1000.0).abs() < 1.0, "{cq:?}");
        assert!(cq.dt.abs() < 0.05, "{cq:?}");
        assert!((cq.snr + 10.0).abs() < 3.0, "{cq:?}");
    }

    /// The start time is exact enough to subtract with: a small part of a
    /// sample, with no bias (it was half a sample late once).
    #[test]
    fn start_time_has_no_bias() {
        let mut sum = 0.0;
        let dts = [0.0f32, 0.137, -0.3004, 0.2511, -0.1023, 0.0777];
        for (i, &dt) in dts.iter().enumerate() {
            let mut x = noise(SLOT, 11 + i as u64, 1.0);
            add_signal(&mut x, "K1ABC W9XYZ -07", 1000.0 + 77.3 * i as f32, dt, 5.0);
            let got = Decoder::new(Config::default()).decode(&x, &mut CallHashes::default());
            let d = got.iter().find(|d| d.message.text == "K1ABC W9XYZ -07");
            let err = (d.unwrap().dt - dt) * DS_RATE;
            assert!(err.abs() < 0.3, "dt {dt}: {err} samples off");
            sum += err;
        }
        let mean = sum / dts.len() as f32;
        assert!(mean.abs() < 0.15, "{mean} samples off on average");
    }

    /// A decoded signal subtracts away: noise-free, odd frequency and a
    /// start between samples.
    #[test]
    fn subtraction_removes_a_signal() {
        for (f0, dt) in [
            (1000.0f32, 0.0f32),
            (1000.3, 0.137),
            (1733.7, -0.4123),
            (612.1, 1.9017),
        ] {
            let mut x = vec![0f32; SLOT];
            add_signal(&mut x, "K1ABC W9XYZ -07", f0, dt, 10.0);
            let before: f32 = x.iter().map(|v| v * v).sum();
            let dec = Decoder::new(Config::default());
            let mut spectrum = dec.spectrum(&x);
            let bits = msg::pack("K1ABC W9XYZ -07").unwrap();
            let d = Decode {
                message: msg::unpack(bits, &mut CallHashes::default()).unwrap(),
                bits,
                freq: f0,
                dt,
                snr: 0.0,
                sync: 0.0,
                how: 1,
                pass: 1,
                osd_distance: 0.0,
                hard_errors: 0,
                osd_second: 0.0,
            };
            dec.subtract(&mut spectrum, &d);
            let after: f32 = dec.audio(&spectrum).iter().map(|v| v * v).sum();
            let db = 10.0 * (before / after).log10();
            assert!(db > 30.0, "f0 {f0} dt {dt}: only {db:.1} dB");
        }
    }

    /// The fractional delay matches a tone's true samples, and the
    /// rotation shifts it.
    #[test]
    fn delay_and_rotate_a_tone() {
        let f = 40.0 / DS_RATE; // the top of the band, cycles per sample
        let tone = |t: f32| C32::from_polar(1.0, 2.0 * std::f32::consts::PI * f * t);
        let v: Vec<C32> = (0..200).map(|n| tone(n as f32)).collect();
        for frac in [-0.5f32, -0.23, 0.31, 0.5] {
            let d = delay(&v, frac);
            for (n, &x) in d.iter().enumerate().take(190).skip(10) {
                let e = (x - tone(n as f32 + frac)).norm();
                assert!(e < 4e-3, "frac {frac} n {n}: error {e}");
            }
        }
        let mut r = v.clone();
        rotate(&mut r, -f);
        assert!(r.iter().all(|x| (x - C32::new(1.0, 0.0)).norm() < 1e-3));
    }

    #[test]
    fn deadline_stops_decoding() {
        let mut x = noise(SLOT, 3, 1.0);
        add_signal(&mut x, "K1ABC W9XYZ -07", 1500.0, 0.0, -5.0);
        let mut d = Decoder::new(Config::default());
        let got = d.decode_until(&x, &mut CallHashes::default(), Some(Instant::now()));
        assert!(got.is_empty());
        assert_eq!(d.stats.cut_short, 1);
        assert_eq!(d.decode(&x, &mut CallHashes::default()).len(), 1);
    }

    #[test]
    fn noise_gives_nothing() {
        let mut d = Decoder::new(Config::default());
        let mut h = CallHashes::default();
        for seed in 1..4 {
            let x = noise(SLOT, seed, 1.0);
            let got = d.decode(&x, &mut h);
            assert!(got.is_empty(), "{got:?}");
        }
    }
}
