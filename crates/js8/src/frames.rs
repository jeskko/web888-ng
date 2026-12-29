// SPDX-License-Identifier: GPL-3.0-or-later
//! Frames from a period of audio. Every submode is Normal's frame at
//! another symbol length, so its period is resampled in the frequency
//! domain to Normal's timing (Fast ×1.6, Turbo ×3.2 in time; Slow ×0.5,
//! its band in two halves since that doubles the frequencies) and
//! decoded by the FT8 decoder set up for JS8 (`web888_ftx::js8`).

use crate::submode::Submode;
use num_complex::Complex32;
use rustfft::FftPlanner;
use web888_clock::Instant;
use web888_ftx::ft8::{self, Config};
use web888_ftx::msg::CallHashes;

pub const RATE: f32 = 12_000.0;
/// What the FT8 decoder takes: 15 s.
const SLOT: usize = 15 * 12_000;
/// The audio band searched (Hz).
pub const F_MIN: f32 = 100.0;
pub const F_MAX: f32 = 3000.0;

/// How a submode's band lies in the FT8 decoder's: the input
/// frequencies that land on 0 Hz (one for each part it's decoded in),
/// and the lowest and highest frequency searched there. The decoder's
/// search fades out below 100 Hz, so the lowest stays above that.
fn band(sm: Submode) -> (&'static [f32], f32, f32) {
    match sm {
        Submode::Normal => (&[0.0], F_MIN, F_MAX),
        Submode::Fast => (&[-220.0], 200.0, 2012.5),
        Submode::Turbo => (&[-540.0], 200.0, 1106.25),
        Submode::Slow => (&[37.5, 1487.5], 125.0, 3025.0),
    }
}

/// A decoded frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub submode: Submode,
    /// Audio frequency of tone 0 (Hz).
    pub freq: f32,
    /// Start against the nominal (s).
    pub dt: f32,
    /// SNR in 2500 Hz (dB).
    pub snr: f32,
    /// The 12 characters and the frame type (3 bits).
    pub text: String,
    pub kind: u8,
    /// The 75 bits.
    pub bits: u128,
}

pub struct Frames {
    dec: Vec<(Submode, ft8::Decoder)>,
    planner: FftPlanner<f32>,
    /// Periods the deadline stopped.
    pub cut_short: u64,
}

impl Default for Frames {
    fn default() -> Self {
        Self::new()
    }
}

impl Frames {
    pub fn new() -> Self {
        Frames {
            dec: Vec::new(),
            planner: FftPlanner::new(),
            cut_short: 0,
        }
    }

    fn decoder(&mut self, sm: Submode) -> &mut ft8::Decoder {
        let i = match self.dec.iter().position(|(s, _)| *s == sm) {
            Some(i) => i,
            None => {
                let (_, f_min, f_max) = band(sm);
                let cfg = Config {
                    f_min,
                    f_max,
                    js8: Some(sm.costas()),
                    t0: sm.start() * sm.stretch() as f32,
                    osd: None,
                    ..Config::default()
                };
                self.dec.push((sm, ft8::Decoder::new(cfg)));
                self.dec.len() - 1
            }
        };
        &mut self.dec[i].1
    }

    /// Decodes a period of `sm` (its audio from the period's start).
    pub fn decode(&mut self, sm: Submode, audio: &[f32]) -> Vec<Frame> {
        self.decode_until(sm, audio, None)
    }

    /// The same, stopping at `deadline` with what was found by then.
    pub fn decode_until(
        &mut self,
        sm: Submode,
        audio: &[f32],
        deadline: Option<Instant>,
    ) -> Vec<Frame> {
        let mut cut = false;
        let factor = sm.stretch();
        let mut out: Vec<Frame> = Vec::new();
        for &lo in band(sm).0 {
            let x = if sm == Submode::Normal {
                audio.to_vec()
            } else {
                self.stretch(audio, factor, lo)
            };
            let mut hashes = CallHashes::default();
            let dec = self.decoder(sm);
            let before = dec.stats.cut_short;
            let found = dec.decode_until(&x, &mut hashes, deadline);
            cut |= dec.stats.cut_short != before;
            for d in found {
                let freq = lo + d.freq * factor as f32;
                if !(F_MIN..=F_MAX).contains(&freq) || out.iter().any(|f| f.bits == d.bits) {
                    continue;
                }
                out.push(Frame {
                    submode: sm,
                    freq,
                    dt: d.dt / factor as f32,
                    snr: d.snr + 10.0 * (sm.baud() / Submode::Normal.baud()).log10(),
                    text: d.message.text.clone(),
                    kind: d.message.i3,
                    bits: d.bits,
                });
            }
        }
        self.cut_short += cut as u64;
        out.sort_by(|a, b| a.freq.total_cmp(&b.freq));
        out
    }

    /// `audio` stretched in time by `factor` (frequencies divided by it),
    /// the input band from `lo` Hz up mapped to 0 Hz (below 0 Hz there is
    /// nothing in it); 15 s of it.
    pub fn stretch(&mut self, audio: &[f32], factor: f64, lo: f32) -> Vec<f32> {
        let l = audio.len();
        let lo_out = (l as f64 * factor).round() as usize;
        let fft = self.planner.plan_fft_forward(l);
        let mut x: Vec<Complex32> = audio.iter().map(|&v| Complex32::new(v, 0.0)).collect();
        fft.process(&mut x);
        // output bin k is input bin k + j0 (both 12000 / l... Hz apart in
        // their own time bases); the positive half only, then twice the
        // real part
        let j0 = (lo as f64 * l as f64 / RATE as f64).round() as isize;
        let mut y = vec![Complex32::new(0.0, 0.0); lo_out];
        for (k, y) in y[..lo_out / 2].iter_mut().enumerate().skip(1) {
            let j = k as isize + j0;
            if (1..l as isize / 2).contains(&j) {
                *y = x[j as usize];
            }
        }
        let ifft = self.planner.plan_fft_inverse(lo_out);
        ifft.process(&mut y);
        let scale = 2.0 / l as f32;
        let mut out: Vec<f32> = y.iter().take(SLOT).map(|v| v.re * scale).collect();
        out.resize(SLOT, 0.0);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use web888_ftx::js8;
    use web888_ftx::tones::{self, Shape};

    #[test]
    fn whole_band_in_every_submode() {
        let mut frames = Frames::new();
        for sm in Submode::ALL {
            let n = sm.period() as usize * RATE as usize;
            // near both ends of the band, and each side of Slow's seam
            for f0 in [
                110.0f32, 180.0, 300.0, 600.0, 1545.0, 1555.0, 2950.0, 2990.0,
            ] {
                let m = (0x5a5_1234_5678_9abc_u128 << 11 | f0 as u128) & ((1 << 75) - 1);
                let x = tones::synth(
                    &js8::tones(js8::with_crc(m), &sm.costas()),
                    sm.baud() as f64,
                    Shape::Fsk,
                    f0 as f64,
                    RATE as f64,
                    (sm.start() * RATE) as usize,
                    n,
                    0.1,
                );
                // a little noise: the search compares with it
                let mut r = 1u32;
                let x: Vec<f32> = x
                    .iter()
                    .map(|v| {
                        r ^= r << 13;
                        r ^= r >> 17;
                        r ^= r << 5;
                        v + 0.1 * (r as f32 / u32::MAX as f32 - 0.5)
                    })
                    .collect();
                let got = frames.decode(sm, &x);
                assert_eq!(got.len(), 1, "{sm:?} at {f0} Hz: {got:?}");
                assert_eq!(got[0].bits, m, "{sm:?} at {f0} Hz");
                assert!((got[0].freq - f0).abs() < 1.0, "{sm:?} at {f0} Hz: {got:?}");
            }
        }
    }
}
