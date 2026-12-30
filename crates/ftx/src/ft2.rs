// SPDX-License-Identifier: GPL-3.0-or-later
//! FT2 decoder.
//!
//! FT2 (Decodium, 2026-02; WSJT-X Improved, 2026-03) is FT4 at twice the
//! speed: symbols of 24 ms (288 samples at 12 kS/s) instead of 48, tones
//! 41.7 Hz apart instead of 20.8, periods of 3.75 s instead of 7.5. The
//! symbols, the Costas arrays, the code, the scrambling and the messages
//! are FT4's (both programs' sources agree, whatever was written about
//! 8-GFSK or a two-tone FT2), and stations on the air decode so.
//!
//! So this is the FT4 decoder: the spectrum of 3.75 s of audio is, bin for
//! bin, that of a 7.5 s FT4 slot with all frequencies halved. Only its
//! times (halved), frequencies (doubled) and SNR (a tone is twice as wide:
//! 3 dB) are turned back here.
//!
//! A transmission lasts 2.52 s. The programs start it at different places
//! in the period (0 to 0.6 s in, as heard), and Decodium can also send
//! without regard to the periods. So the audio is decoded in windows of
//! 3.75 s that start 1.248 s apart: any transmission falls whole into one.

use crate::ft4;
use crate::msg::CallHashes;
use web888_clock::Instant;

pub use crate::ft8::{Decode, Stats};

pub const RATE: f32 = ft4::RATE;
pub const NSPS: usize = ft4::NSPS / 2;
pub const BAUD: f32 = 2.0 * ft4::BAUD;
/// A period (s).
pub const PERIOD: f32 = 3.75;
/// What [`Decoder::decode_slot`] covers: two periods (s).
pub const SLOT: f32 = 2.0 * PERIOD;
/// The samples it takes: 10 s, to the end of the last window.
pub const SLOT_AUDIO: usize = 120_000;
/// Samples in a window, a period's.
const WINDOW: usize = ft4::SLOT / 2;
/// Between two windows' starts: steps of the spectrogram (6 ms) all windows
/// share, and samples: a third of a period, less 2 ms.
const STEPS: usize = 208;
const STEP: usize = STEPS * NSPS / 4;
/// A transmission with its ramps (s).
const LENGTH: f32 = 105.0 / BAUD;
/// The latest start of a whole transmission in a window (s).
const ROOM: f32 = PERIOD - LENGTH;
/// Starts are searched this much before the window and after `ROOM` (s):
/// more than the windows need to meet.
const MARGIN: f32 = 0.05;
/// The same message this close (s) in two windows is one transmission.
const SAME: f32 = 0.1;

/// A transmission's period, by its start `t` (s): the number of the period
/// it is counted to, and its start within it, -1 to 2.75 s (a station with
/// a slow clock is early for the next period, not late for its own).
fn period_of(t: f32) -> (i32, f32) {
    let k = ((t + 1.0) / PERIOD).floor();
    (k as i32, t - k * PERIOD)
}

pub struct Decoder {
    ft4: ft4::Decoder,
    /// Calls the deadline stopped.
    pub cut_short: u64,
}

impl Decoder {
    /// `cfg` as FT4's, its frequencies in FT2's own Hz.
    pub fn new(cfg: ft4::Config) -> Self {
        Decoder {
            ft4: ft4::Decoder::framed(
                ft4::Config {
                    f_min: cfg.f_min / 2.0,
                    f_max: cfg.f_max / 2.0,
                    trace: cfg.trace.map(|f| f / 2.0),
                    // OSD only for a call heard before: with six times
                    // FT4's windows, an hour of a noisy band gave three
                    // false decodes, all of calls never heard; of the real
                    // ones none was (a station calls every few seconds)
                    osd_max_ratio: -1.0,
                    // more than FT4's 6: of 709 decodes of the
                    // recordings it costs one, and two thirds of the
                    // candidates
                    sync_symbols_search: cfg.sync_symbols_search.max(8),
                    // costs none
                    sync_symbols_osd: cfg.sync_symbols_osd.max(10),
                    ..cfg
                },
                ft4::Frame {
                    samples: WINDOW,
                    start: ROOM,
                    max_lag: ROOM + 2.0 * MARGIN,
                    // 0..5333 Hz of FT2's
                    spec_nsps: 128,
                    near: true,
                },
            ),
            cut_short: 0,
        }
    }

    pub fn stats(&self) -> &Stats {
        &self.ft4.stats
    }

    /// The transmissions that start in the first [`SLOT`] seconds of `audio`
    /// ([`SLOT_AUDIO`] samples from a period's start), each with its
    /// period's start (s from the audio's: 0, 3.75 or 7.5) and
    /// [`Decode::dt`] counted from there. Slots end to end give each
    /// transmission once.
    pub fn decode_slot(
        &mut self,
        audio: &[f32],
        hashes: &mut CallHashes,
        deadline: Option<Instant>,
    ) -> Vec<(f32, Decode)> {
        self.decode_until(audio, hashes, deadline)
            .into_iter()
            .filter(|d| (0.0..SLOT).contains(&d.dt))
            .map(|d| {
                let (k, dt) = period_of(d.dt);
                (k as f32 * PERIOD, Decode { dt, ..d })
            })
            .collect()
    }

    /// Decode audio of any length, as `ft8::Decoder::decode_until`;
    /// [`Decode::dt`] is the transmission's start from the audio's.
    pub fn decode_until(
        &mut self,
        audio: &[f32],
        hashes: &mut CallHashes,
        deadline: Option<Instant>,
    ) -> Vec<Decode> {
        let last = audio.len().saturating_sub((LENGTH * RATE) as usize) / STEP;
        let cut = self.ft4.stats.cut_short;
        let mut out: Vec<Decode> = vec![];
        let mut cands = self.ft4.along(audio, last + 1, STEPS);
        for (k, cands) in cands.drain(..).enumerate() {
            let at = k * STEP;
            // an equal part of the time left for each window
            let deadline = deadline.map(|d| {
                let now = Instant::now();
                now + d.duration_since(now) / (last - k + 1) as u32
            });
            let window = &audio[at..(at + WINDOW).min(audio.len())];
            for mut d in self.ft4.decode_from(window, Some(cands), hashes, deadline) {
                d.freq *= 2.0;
                d.snr += 3.0;
                d.dt = at as f32 / RATE + (d.dt + ROOM) / 2.0;
                let same = |o: &Decode| o.bits == d.bits && (o.dt - d.dt).abs() < SAME;
                if !out.iter().any(same) {
                    out.push(d);
                }
            }
        }
        self.cut_short += (self.ft4.stats.cut_short != cut) as u64;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{msg, tones};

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

    /// A transmission from `start` s on, over noise of power 1.
    fn add(x: &mut [f32], text: &str, f0: f32, start: f32, snr: f32) {
        let t = tones::ft4(msg::pack(text).unwrap());
        let amp = (2.0 * 10f32.powf(snr / 10.0) * 2500.0 / 6000.0).sqrt();
        let s = tones::synth(
            &t,
            BAUD as f64,
            tones::Shape::Ft4,
            f0 as f64,
            RATE as f64,
            (start * RATE) as usize,
            x.len(),
            amp,
        );
        for (a, b) in x.iter_mut().zip(s) {
            *a += b;
        }
    }

    fn decode(x: &[f32]) -> Vec<Decode> {
        Decoder::new(Default::default()).decode_until(x, &mut CallHashes::default(), None)
    }

    #[test]
    fn a_contact_in_two_periods() {
        let mut x = noise(SLOT_AUDIO, 5);
        add(&mut x, "CQ K1ABC FN42", 1000.0, 0.15, -8.0);
        add(&mut x, "CQ W9XYZ EN37", 2700.0, 0.4, -4.0);
        // the answer on the same frequency
        add(&mut x, "K1ABC W9XYZ EN37", 1003.0, 3.9, -10.0);
        let got = decode(&x);
        let of = |text: &str| got.iter().find(|d| d.message.text == text).expect(text);
        assert_eq!(got.len(), 3, "{got:?}");
        for (text, f, t, snr) in [
            ("CQ K1ABC FN42", 1000.0, 0.15, -8.0),
            ("CQ W9XYZ EN37", 2700.0, 0.4, -4.0),
            ("K1ABC W9XYZ EN37", 1003.0, 3.9, -10.0),
        ] {
            let d = of(text);
            // (a quarter of a tone: weak ones scatter)
            assert!((d.freq - f).abs() < 10.0, "{d:?}");
            assert!((d.dt - t).abs() < 0.01, "{d:?}");
            assert!((d.snr - snr).abs() < 3.0, "{d:?}");
        }
    }

    /// Slot after slot, each transmission comes once, with its period.
    #[test]
    fn slots_end_to_end() {
        let mut x = noise(5 * WINDOW, 77);
        // (start, its period, its start there)
        let sent = [
            (0.3f32, 0.0f32, 0.3f32),
            (7.45, 7.5, -0.05),
            (12.0, 11.25, 0.75),
        ];
        for (start, _, _) in sent {
            add(&mut x, "K1ABC W9XYZ -07", 1200.0, start, -5.0);
        }
        let mut d = Decoder::new(Default::default());
        let mut got = vec![];
        for k in 0..2 {
            let at = k * 2 * WINDOW;
            for (p, r) in d.decode_slot(&x[at..][..SLOT_AUDIO], &mut Default::default(), None) {
                got.push((k as f32 * SLOT + p, r.dt));
            }
        }
        assert_eq!(got.len(), sent.len(), "{got:?}");
        for ((_, period, dt), g) in sent.iter().zip(&got) {
            assert_eq!(*period, g.0);
            assert!((dt - g.1).abs() < 0.01, "{got:?}");
        }
    }

    /// Wherever it starts, a transmission is found, once.
    #[test]
    fn starts_anywhere() {
        for k in 0..30 {
            let start = 0.25 * k as f32 + 0.01;
            let mut x = noise(SLOT_AUDIO, 100 + k);
            add(&mut x, "K1ABC W9XYZ -07", 1500.0, start, -9.0);
            let got = decode(&x);
            assert_eq!(got.len(), 1, "start {start}: {got:?}");
            assert!((got[0].dt - start).abs() < 0.01, "start {start}: {got:?}");
        }
    }

    #[test]
    fn noise_gives_nothing() {
        for seed in 1..6 {
            let got = decode(&noise(SLOT_AUDIO, seed));
            assert!(got.is_empty(), "{got:?}");
        }
        assert!(decode(&[]).is_empty());
        assert!(decode(&noise(100, 9)).is_empty());
    }

    #[test]
    fn no_time_is_cut_short_once() {
        let mut d = Decoder::new(Default::default());
        let x = noise(SLOT_AUDIO, 3);
        d.decode_until(&x, &mut CallHashes::default(), Some(Instant::now()));
        assert_eq!(d.cut_short, 1);
        d.decode_until(&x, &mut CallHashes::default(), None);
        assert_eq!(d.cut_short, 1);
    }

    #[test]
    fn periods() {
        assert_eq!(period_of(0.0), (0, 0.0));
        assert_eq!(period_of(2.5), (0, 2.5));
        // early for the second, and in it
        assert_eq!(period_of(3.5), (1, -0.25));
        assert_eq!(period_of(4.0), (1, 0.25));
        assert_eq!(period_of(7.25), (2, -0.25));
        // the last window is whole, and no other fits
        let last = (SLOT_AUDIO - (LENGTH * RATE) as usize) / STEP;
        assert_eq!(last, 5);
        assert!(last * STEP + WINDOW <= SLOT_AUDIO);
    }
}
