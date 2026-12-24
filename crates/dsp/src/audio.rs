// SPDX-License-Identifier: GPL-3.0-or-later
//! One receiver's audio chain, from hardware RX samples to audio:
//!
//! ```text
//! Iq32 @ rx rate ─▶ NB ─▶ decimate to 12 kS/s ─▶ channel filter (CIC droop
//!   folded in; its power is the S-meter and the squelch's input)
//!   ─▶ CW: shift by +pitch ─▶ demod (AM with AGC: carrier-referenced)
//!   ─▶ NR ─▶ SSB/CW: AGC, or fixed gain ─▶ squelch ─▶ f32 audio
//! ```
//!
//! The hardware NCO sits on the dial frequency (the carrier); the passband
//! `lo..hi` is relative to it (USB 300..2700, LSB -2700..-300, CW -250..250
//! around the carrier, AM -5000..5000).
//!
//! Synchronous AM (`demod::Sync`): SAM both sidebands; SAL and SAR one,
//! the channel filter (-5000..50, -50..5000) taking out the other; SAS
//! stereo (lower sideband left, upper right), interleaved, two channels.
//!
//! IQ: the filtered channel itself, I and Q interleaved (two channels),
//! with the AGC on its magnitude; no demodulator, NR or pitch shift.
//!
//! NBFM (`demod::Fm`): ±5 kHz around the carrier, the most 12 kS/s holds
//! (Carson's rule wants ±8 kHz at 5 kHz deviation: the peaks are
//! clipped, as on a KiwiSDR). No AGC by default (an FM signal has a
//! constant level; a session's AGC switch works as for SSB), the squelch
//! for the noise between transmissions.

use crate::agc::{Agc, AgcSpec};
use crate::chan::{ChannelSpec, Droop, design};
use crate::decim::Decimator;
use crate::demod::CarrierAgc;
use crate::demod::{Am, Fm, Sync, SyncOut, ssb};
use crate::nb::NoiseBlanker;
use crate::nco::Shifter;
use crate::notch::AutoNotch;
use crate::nr::NoiseReduction;
use crate::ols::OverlapSave;
use crate::squelch::Squelch;
use crate::{C32, rx_to_c32};
use web888_radio::Iq32;

/// Audio sample rate (the default; Kiwi clients' always).
pub const AUDIO_RATE: f64 = 12_000.0;
/// The audio rates a chain makes: the default, and twice it for wide AM,
/// NBFM and I/Q.
pub const AUDIO_RATES: [f64; 2] = [AUDIO_RATE, 24_000.0];
/// Widest passband edge (Hz from the carrier) the 12 kS/s chain supports.
pub const MAX_EDGE_HZ: f64 = 5_000.0;

/// Widest passband edge at audio rate `rate`: 5 kHz at 12 kS/s, 10 kHz at
/// 24 kS/s.
pub fn max_edge_hz(rate: f64) -> f64 {
    MAX_EDGE_HZ * rate / AUDIO_RATE
}

/// The audio rate a chain makes from `rx_rate` for the asked `rate`: one
/// of `AUDIO_RATES` that divides the RX rate, else the default.
pub fn audio_rate_for(rate: f64, rx_rate: f64) -> f64 {
    let fits = |a: f64| {
        let r = (rx_rate / a).round();
        r >= 1.0 && (r * a - rx_rate).abs() < 1e-6
    };
    if AUDIO_RATES.contains(&rate) && fits(rate) {
        rate
    } else {
        AUDIO_RATE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Usb,
    Lsb,
    Cw,
    Am,
    /// Synchronous AM: both sidebands, lower, upper, stereo.
    Sam,
    Sal,
    Sar,
    Sas,
    /// The channel's I/Q (Kiwi protocol clients).
    Iq,
    /// Narrow-band FM (VHF voice).
    Nbfm,
}

impl Mode {
    /// AM, envelope or synchronous (a carrier, carrier-referenced AGC).
    pub fn is_am(self) -> bool {
        matches!(
            self,
            Mode::Am | Mode::Sam | Mode::Sal | Mode::Sar | Mode::Sas
        )
    }

    /// Audio channels (interleaved).
    pub fn channels(self) -> usize {
        if matches!(self, Mode::Sas | Mode::Iq) {
            2
        } else {
            1
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioSpec {
    pub mode: Mode,
    pub lo_hz: f64,
    pub hi_hz: f64,
    /// CW: audio frequency of a signal on the dial frequency.
    pub pitch_hz: f64,
    /// `None`: fixed gain `gain_db`.
    pub agc: Option<AgcSpec>,
    pub gain_db: f32,
    /// Noise blanker threshold (impulse / mean magnitude); `None`: off.
    pub nb: Option<f32>,
    /// Noise reduction strength 0..1 (0: off).
    pub nr: f32,
    /// Automatic notch: steady carriers out (`notch`).
    pub notch: bool,
    /// Squelch threshold (channel power, dBFS); `None`: off.
    pub squelch_db: Option<f32>,
    /// Audio sample rate (one of `AUDIO_RATES`; the chain falls back to
    /// `AUDIO_RATE` when the RX rate isn't a multiple of it).
    pub rate: f64,
}

impl AudioSpec {
    /// Default passband and AGC for `mode`.
    pub fn new(mode: Mode) -> Self {
        let (lo, hi, agc) = match mode {
            Mode::Usb => (300.0, 2700.0, AgcSpec::ssb()),
            Mode::Lsb => (-2700.0, -300.0, AgcSpec::ssb()),
            Mode::Cw => (-250.0, 250.0, AgcSpec::ssb()),
            Mode::Am | Mode::Sam | Mode::Sas => (-5000.0, 5000.0, AgcSpec::am()),
            Mode::Iq => (-5000.0, 5000.0, AgcSpec::ssb()),
            // the carrier stays inside, 50 Hz from the edge
            Mode::Sal => (-5000.0, 50.0, AgcSpec::am()),
            Mode::Sar => (-50.0, 5000.0, AgcSpec::am()),
            Mode::Nbfm => (-5000.0, 5000.0, AgcSpec::ssb()),
        };
        AudioSpec {
            mode,
            lo_hz: lo,
            hi_hz: hi,
            pitch_hz: 700.0,
            // FM's level is its deviation: no AGC
            agc: (mode != Mode::Nbfm).then_some(agc),
            gain_db: 0.0,
            nb: None,
            nr: 0.0,
            notch: false,
            squelch_db: None,
            rate: AUDIO_RATE,
        }
    }

    /// Keep the passband within what the chain supports (at least 50 Hz
    /// wide, edges within +-`max_edge_hz(rate)`) and the pitch audible.
    pub fn clamped(mut self) -> Self {
        if !AUDIO_RATES.contains(&self.rate) {
            self.rate = AUDIO_RATE;
        }
        let e = max_edge_hz(self.rate);
        self.lo_hz = self.lo_hz.clamp(-e, e - 50.0);
        self.hi_hz = self.hi_hz.clamp(self.lo_hz + 50.0, e);
        self.pitch_hz = self.pitch_hz.clamp(200.0, 2000.0);
        self.gain_db = self.gain_db.clamp(-20.0, 100.0);
        self.nb = self.nb.map(|k| k.clamp(2.0, 50.0));
        self.nr = if self.nr.is_finite() {
            self.nr.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.squelch_db = self.squelch_db.map(|d| d.clamp(-160.0, 0.0));
        self
    }

    fn channel(&self) -> ChannelSpec {
        ChannelSpec {
            lo_hz: self.lo_hz,
            hi_hz: self.hi_hz,
            // AM's wider transitions are shorter filters; one sideband
            // needs a sharp edge by the carrier
            transition_hz: if matches!(
                self.mode,
                Mode::Am | Mode::Sam | Mode::Sas | Mode::Iq | Mode::Nbfm
            ) {
                500.0
            } else {
                200.0
            },
            atten_db: 80.0,
        }
    }
}

/// The decimator's passband edge for `spec`'s passband, with a margin, in
/// 500 Hz steps: what it lets through between there and half the audio
/// rate lands outside the passband, where the channel filter takes it
/// out. A narrow passband (SSB, CW) gets a wide transition band and few
/// taps.
fn decim_pass(spec: &AudioSpec) -> f64 {
    let c = spec.channel();
    let edge = c.lo_hz.abs().max(c.hi_hz.abs()) + 300.0;
    ((edge / 500.0).ceil() * 500.0).min(max_edge_hz(spec.rate) + 300.0)
}

pub struct AudioChain {
    spec: AudioSpec,
    droop: Droop,
    rx_rate: f64,
    decim: Decimator,
    filter: OverlapSave,
    shift: Shifter,
    am: Am,
    sync: Sync,
    fm: Fm,
    agc: Option<Agc>,
    /// AM modes with AGC: the gain on the carrier.
    carrier_agc: Option<CarrierAgc>,
    gain: f32,
    nb: Option<NoiseBlanker>,
    nr: Option<NoiseReduction>,
    /// SAS: the right channel's.
    nr_r: Option<NoiseReduction>,
    notch: Option<AutoNotch>,
    notch_r: Option<AutoNotch>,
    squelch: Option<Squelch>,
    // scratch
    x: Vec<C32>,
    y: Vec<C32>,
    z: Vec<C32>,
    pw: Vec<f32>,
    l: Vec<f32>,
    r: Vec<f32>,
    // channel power since the last `take_power`
    pow_sum: f64,
    pow_n: usize,
}

impl AudioChain {
    /// `rx_rate` must be an integer multiple of `AUDIO_RATE`; `droop` is the
    /// hardware channel response to compensate. The audio rate is
    /// `spec.rate` if it divides `rx_rate`, else `AUDIO_RATE` (`spec()`
    /// tells which).
    pub fn new(spec: AudioSpec, rx_rate: f64, droop: Droop) -> Self {
        let r = (rx_rate / AUDIO_RATE).round() as usize;
        assert!(
            r >= 1 && (r as f64 * AUDIO_RATE - rx_rate).abs() < 1e-6,
            "RX rate {rx_rate} is not a multiple of {AUDIO_RATE}"
        );
        let mut spec = spec;
        spec.rate = audio_rate_for(spec.rate, rx_rate);
        let spec = spec.clamped();
        let fs = spec.rate;
        let r = (rx_rate / fs).round() as usize;
        AudioChain {
            spec,
            droop,
            rx_rate,
            decim: Decimator::new(rx_rate, r, decim_pass(&spec), 80.0),
            filter: Self::filter(&spec, droop),
            shift: Shifter::new(spec.pitch_hz, fs),
            am: Am::new(fs),
            sync: Sync::new(fs),
            fm: Fm::new(fs),
            agc: spec.agc.map(|a| Agc::new(a, fs)),
            carrier_agc: Self::carrier_agc(&spec),
            gain: Self::gain(&spec),
            nb: spec.nb.map(|k| NoiseBlanker::new(k, rx_rate)),
            nr: (spec.nr > 0.0).then(|| NoiseReduction::at(spec.nr, fs)),
            nr_r: (spec.nr > 0.0).then(|| NoiseReduction::at(spec.nr, fs)),
            notch: spec.notch.then(|| AutoNotch::at(fs)),
            notch_r: spec.notch.then(|| AutoNotch::at(fs)),
            squelch: spec.squelch_db.map(|d| Squelch::new(d, fs)),
            x: Vec::new(),
            y: Vec::new(),
            z: Vec::new(),
            pw: Vec::new(),
            l: Vec::new(),
            r: Vec::new(),
            pow_sum: 0.0,
            pow_n: 0,
        }
    }

    fn filter(spec: &AudioSpec, droop: Droop) -> OverlapSave {
        let taps = design(spec.channel(), spec.rate, droop);
        // about 60 ms blocks instead of 150 ms with the default size
        let n = (2 * taps.len()).next_power_of_two().max(512);
        OverlapSave::with_fft_size(&taps, n)
    }

    fn carrier_agc(spec: &AudioSpec) -> Option<CarrierAgc> {
        let a = spec.agc.filter(|_| spec.mode.is_am())?;
        let min_carrier = 10f32.powf(-a.max_gain_db / 20.0);
        Some(CarrierAgc::new(
            a.target,
            min_carrier,
            a.hang_s,
            a.decay_db_s,
            spec.rate,
        ))
    }

    fn gain(spec: &AudioSpec) -> f32 {
        10f32.powf(spec.gain_db / 20.0)
    }

    /// The rate the chain takes samples at.
    pub fn input_rate(&self) -> f64 {
        self.rx_rate
    }

    /// How late the audio comes out against the input (s): the filters'
    /// group delays, the blanker's delay line, the notch's and NR's frames. Output sample `j`
    /// counts as input sample `j * input_rate / rate`, this much earlier.
    pub fn delay_s(&self) -> f64 {
        let fs = self.spec.rate;
        let mut d =
            (self.decim.taps() as f64 - 1.0) / 2.0 / self.rx_rate + self.filter.delay() as f64 / fs;
        if self.nb.is_some() {
            d += NoiseBlanker::DELAY as f64 / self.rx_rate;
        }
        if self.notch.is_some() {
            d += AutoNotch::DELAY as f64 / 12_000.0;
        }
        if self.nr.is_some() {
            d += NoiseReduction::DELAY as f64 / 12_000.0;
        }
        d
    }

    pub fn spec(&self) -> &AudioSpec {
        &self.spec
    }

    /// Change mode, passband or gain. The filter is redesigned only if the
    /// passband changed; the AGC restarts on a mode or AGC change.
    pub fn set_spec(&mut self, spec: AudioSpec) {
        let mut spec = spec;
        spec.rate = audio_rate_for(spec.rate, self.rx_rate);
        let spec = spec.clamped();
        let old = self.spec;
        if spec.rate != old.rate {
            // another rate: every stage anew
            *self = Self::new(spec, self.rx_rate, self.droop);
            return;
        }
        let fs = spec.rate;
        if spec.channel() != old.channel() {
            // same length (the edges moved, the transitions didn't): the
            // history kept and the new response faded in, so a passband
            // knob (twin PBT) turns without clicks
            let taps = design(spec.channel(), spec.rate, self.droop);
            if !self.filter.set_taps(&taps) {
                self.filter = Self::filter(&spec, self.droop);
            }
        }
        if decim_pass(&spec) != decim_pass(&old) {
            let r = (self.rx_rate / fs).round() as usize;
            let taps = Decimator::design(self.rx_rate, r, decim_pass(&spec), 80.0);
            self.decim.set_taps(taps);
        }
        if spec.pitch_hz != old.pitch_hz {
            self.shift = Shifter::new(spec.pitch_hz, fs);
        }
        if spec.mode != old.mode || spec.agc != old.agc {
            self.agc = spec.agc.map(|a| Agc::new(a, fs));
            self.carrier_agc = Self::carrier_agc(&spec);
            self.am = Am::new(fs);
            self.fm = Fm::new(fs);
            if !(spec.mode.is_am() && old.mode.is_am()) {
                // between AM modes the loop stays locked
                self.sync = Sync::new(fs);
            }
        }
        self.gain = Self::gain(&spec);
        match (spec.nb, &mut self.nb) {
            (None, _) => self.nb = None,
            (Some(k), Some(nb)) => nb.set_threshold(k),
            (Some(k), None) => self.nb = Some(NoiseBlanker::new(k, self.rx_rate)),
        }
        for nr in [&mut self.nr, &mut self.nr_r] {
            match (spec.nr > 0.0, nr.as_mut()) {
                (false, _) => *nr = None,
                (true, Some(n)) => n.set_strength(spec.nr),
                (true, None) => *nr = Some(NoiseReduction::at(spec.nr, fs)),
            }
        }
        for n in [&mut self.notch, &mut self.notch_r] {
            match (spec.notch, n.is_some()) {
                (false, _) => *n = None,
                (true, true) => {}
                (true, false) => *n = Some(AutoNotch::at(fs)),
            }
        }
        match (spec.squelch_db, &mut self.squelch) {
            (None, _) => self.squelch = None,
            (Some(d), Some(sq)) => sq.set_threshold(d),
            (Some(d), None) => self.squelch = Some(Squelch::new(d, fs)),
        }
        self.spec = spec;
    }

    /// The squelch is on and closed.
    pub fn squelched(&self) -> bool {
        self.squelch.as_ref().is_some_and(|s| !s.is_open())
    }

    /// Mean channel power (dBFS, before AGC) since the last call, if any
    /// samples came through.
    pub fn take_power_db(&mut self) -> Option<f32> {
        if self.pow_n == 0 {
            return None;
        }
        let p = self.pow_sum / self.pow_n as f64;
        self.pow_sum = 0.0;
        self.pow_n = 0;
        Some((10.0 * p.max(1e-20).log10()) as f32)
    }

    /// AGC gain in dB (the fixed gain without AGC; in the AM modes the
    /// carrier AGC's).
    pub fn gain_db(&self) -> f32 {
        if let Some(c) = &self.carrier_agc {
            return c.gain_db();
        }
        match &self.agc {
            Some(a) => a.gain_db(),
            None => self.spec.gain_db,
        }
    }

    /// Audio channels the chain outputs (interleaved).
    pub fn channels(&self) -> usize {
        self.spec.mode.channels()
    }

    /// SAM modes: the carrier's offset from the dial (Hz) the loop
    /// follows.
    pub fn carrier_offset_hz(&self) -> Option<f64> {
        matches!(
            self.spec.mode,
            Mode::Sam | Mode::Sal | Mode::Sar | Mode::Sas
        )
        .then(|| self.sync.offset_hz(self.spec.rate))
    }

    /// Process RX samples of this channel, appending audio to `out`
    /// (`channels()` interleaved).
    pub fn process(&mut self, rx: impl IntoIterator<Item = Iq32>, out: &mut Vec<f32>) {
        self.process_c32(rx.into_iter().map(rx_to_c32), out);
    }

    /// As `process`, from channel `ch` of frames of `nch` samples.
    pub fn process_frames(&mut self, iq: &[Iq32], nch: usize, ch: usize, out: &mut Vec<f32>) {
        let mut x = std::mem::take(&mut self.x);
        x.clear();
        if ch < nch {
            x.extend(iq.chunks_exact(nch).map(|f| {
                // with 64 channels every frame is new cache lines
                web888_fft::prefetch(f.as_ptr().wrapping_add(ch + 6 * nch));
                rx_to_c32(f[ch])
            }));
        }
        self.x = x;
        self.process_x(out);
    }

    /// As `process`, with samples scaled as `rx_to_c32` does (a full-scale
    /// sine has |z| = 1).
    pub fn process_c32(&mut self, x: impl IntoIterator<Item = C32>, out: &mut Vec<f32>) {
        self.x.clear();
        self.x.extend(x);
        self.process_x(out);
    }

    /// The chain on `self.x`.
    fn process_x(&mut self, out: &mut Vec<f32>) {
        if let Some(nb) = &mut self.nb {
            nb.process(&mut self.x);
        }
        self.y.clear();
        self.decim.process(&self.x, &mut self.y);
        self.z.clear();
        self.filter.process(&self.y, &mut self.z);
        self.pw.clear();
        if self.squelch.is_some() {
            self.pw.extend(self.z.iter().map(|s| s.norm_sqr()));
        }
        // (single precision a stretch at a time: the A9 is slow at double)
        self.pow_sum += self
            .z
            .chunks(64)
            .map(|c| c.iter().map(|s| s.norm_sqr()).sum::<f32>() as f64)
            .sum::<f64>();
        self.pow_n += self.z.len();
        let start = out.len();
        let carrier_agc = self.carrier_agc.is_some();
        match self.spec.mode {
            Mode::Usb | Mode::Lsb => ssb(&self.z, out),
            Mode::Cw => {
                self.shift.process(&mut self.z);
                ssb(&self.z, out);
            }
            Mode::Am => match &mut self.carrier_agc {
                Some(a) => self.am.process_carrier_agc(&self.z, out, a),
                None => self.am.process(&self.z, out),
            },
            Mode::Sam | Mode::Sal | Mode::Sar | Mode::Sas => {
                let kind = match self.spec.mode {
                    Mode::Sam => SyncOut::Both,
                    Mode::Sas => SyncOut::Stereo,
                    _ => SyncOut::Single,
                };
                self.sync
                    .process(&self.z, kind, self.carrier_agc.as_mut(), out);
            }
            Mode::Iq => out.extend(self.z.iter().flat_map(|s| [s.re, s.im])),
            Mode::Nbfm => self.fm.process(&self.z, out),
        }
        let a = &mut out[start..];
        let iq = self.spec.mode == Mode::Iq;
        if iq {
            // no notch or NR on I/Q
        } else if self.channels() == 2 {
            if self.notch.is_some() || self.nr.is_some() {
                self.l.clear();
                self.r.clear();
                for f in a.chunks(2) {
                    self.l.push(f[0]);
                    self.r.push(f[1]);
                }
                if let (Some(nl), Some(nr)) = (&mut self.notch, &mut self.notch_r) {
                    nl.process(&mut self.l);
                    nr.process(&mut self.r);
                }
                if let (Some(nl), Some(nr)) = (&mut self.nr, &mut self.nr_r) {
                    nl.process(&mut self.l);
                    nr.process(&mut self.r);
                }
                for ((f, l), r) in a.chunks_mut(2).zip(&self.l).zip(&self.r) {
                    f[0] = *l;
                    f[1] = *r;
                }
            }
        } else {
            // the notch first: a carrier would hold up NR's noise estimate
            if let Some(n) = &mut self.notch {
                n.process(a);
            }
            if let Some(nr) = &mut self.nr {
                nr.process(a);
            }
        }
        match &mut self.agc {
            Some(_) if carrier_agc => {}
            Some(agc) if iq => agc.process_iq(a),
            Some(agc) => agc.process(a),
            None => a
                .iter_mut()
                .for_each(|x| *x = (*x * self.gain).clamp(-1.0, 1.0)),
        }
        if let Some(sq) = &mut self.squelch {
            sq.process_frames(&self.pw, a, self.spec.mode.channels());
        }
    }
}

#[cfg(test)]
mod rate_tests {
    use super::*;

    #[test]
    fn the_audio_rate_must_divide_the_rx_rate() {
        assert_eq!(audio_rate_for(24_000.0, 48_000.0), 24_000.0);
        assert_eq!(audio_rate_for(24_000.0, 60_000.0), AUDIO_RATE);
        assert_eq!(audio_rate_for(24_000.0, 12_000.0), AUDIO_RATE);
        assert_eq!(audio_rate_for(16_000.0, 48_000.0), AUDIO_RATE);
        let c = AudioChain::new(
            AudioSpec {
                rate: 24_000.0,
                ..AudioSpec::new(Mode::Am)
            },
            36_000.0,
            Droop::None,
        );
        assert_eq!(c.spec().rate, AUDIO_RATE);
    }
}
