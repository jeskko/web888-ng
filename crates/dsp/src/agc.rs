// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio AGC: a peak follower with fast attack, hang time and a slow,
//! constant-rate (dB/s) decay, which a short impulse (a click) only
//! dips for a moment.

use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgcSpec {
    /// Output peak level the AGC aims for (full scale 1.0).
    pub target: f32,
    pub max_gain_db: f32,
    pub attack_s: f64,
    /// Time the gain is held after the level drops (0 for AM).
    pub hang_s: f64,
    /// Gain recovery after the hang time.
    pub decay_db_s: f64,
}

/// How quickly the gain recovers after a signal drops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgcSpeed {
    /// 100 ms hang, 40 dB/s.
    Fast,
    /// 300 ms hang, 20 dB/s.
    #[default]
    Medium,
    /// 800 ms hang, 10 dB/s.
    Slow,
}

impl AgcSpec {
    /// SSB/CW at `speed`.
    pub fn ssb_at(speed: AgcSpeed) -> Self {
        let (hang_s, decay_db_s) = match speed {
            AgcSpeed::Fast => (0.1, 40.0),
            AgcSpeed::Medium => (0.3, 20.0),
            AgcSpeed::Slow => (0.8, 10.0),
        };
        AgcSpec {
            hang_s,
            decay_db_s,
            ..Self::ssb()
        }
    }

    /// SSB/CW: 300 ms hang.
    pub fn ssb() -> Self {
        AgcSpec {
            target: 0.3,
            max_gain_db: 100.0,
            attack_s: 0.001,
            hang_s: 0.3,
            decay_db_s: 20.0,
        }
    }

    /// AM at `speed`: the gain follows the carrier (`AudioChain`,
    /// `demod::CarrierAgc`); `target` is the output peak at 100 %
    /// modulation. After the carrier drops the gain is held and let up as
    /// SSB's at the same speed; fast follows the carrier both ways (as
    /// before the speeds), which in quick fading raises the noise in each
    /// fade.
    pub fn am_at(speed: AgcSpeed) -> Self {
        match speed {
            AgcSpeed::Fast => AgcSpec {
                hang_s: 0.0,
                decay_db_s: f64::INFINITY,
                ..Self::ssb()
            },
            s => Self::ssb_at(s),
        }
    }

    /// AM at medium speed.
    pub fn am() -> Self {
        Self::am_at(AgcSpeed::Medium)
    }
}

/// A level that lasted less than this (after the channel filter) is an
/// impulse, which only the fast detector follows. A click's response
/// through a sharp channel filter rings for ~10 ms on either side of it.
const IMPULSE_S: f64 = 0.025;
/// Peaks are held this long before the duration is measured, and the fast
/// detector hangs as long: longer than a voice's pitch period (down to
/// 80 Hz), so neither lets go between the pitch pulses.
const HOLD_S: f64 = 0.0125;
/// The fast detector's decay after its hang: a click 50 dB above the
/// noise costs ~0.14 s of audio instead of the slow detector's hang and
/// recovery.
const FAST_DECAY_DB_S: f64 = 400.0;
/// How finely the level that lasted is followed (a queue's work per step
/// rather than per sample: it was a fifth of an A9 core at 57 sessions).
const STEP_S: f64 = 1.0 / 1200.0;

/// A peak AGC with two detectors. The fast one follows every peak at once
/// and lets go within ~0.1 s; the slow one, with the spec's hang and
/// decay, follows only a level that lasted [`IMPULSE_S`]. The gain is set
/// by the higher of them, so a signal's onset is caught at once, and a
/// short wideband click in noise no longer holds the gain down for the
/// hang time and the slow recovery (seconds at 20 dB/s) after it.
pub struct Agc {
    target: f32,
    min_env: f32,
    attack: f32,
    decay: f32,
    hang: u32,
    hang_left: u32,
    /// The slow detector.
    env: f32,
    fast: f32,
    fast_decay: f32,
    fast_hang: u32,
    fast_hang_left: u32,
    /// The level that lasted moves in steps of this many samples
    /// ([`STEP_S`]): this step's peak so far, and its samples to come.
    step: u32,
    left: u32,
    peak: f32,
    lasted: f32,
    /// The input's peak over the last `hold` steps (step index, value;
    /// values falling from the front)...
    maxes: VecDeque<(u64, f32)>,
    hold: u64,
    /// ...and the lowest of those over the last `window` (values rising):
    /// the level that lasted.
    mins: VecDeque<(u64, f32)>,
    window: u64,
    n: u64,
}

impl Agc {
    pub fn new(spec: AgcSpec, fs: f64) -> Self {
        let min_env = spec.target / 10f32.powf(spec.max_gain_db / 20.0);
        let step = (STEP_S * fs).round().max(1.0);
        let steps = |s: f64| ((s * fs / step).round() as u64).max(1);
        let hold = steps(HOLD_S);
        Agc {
            target: spec.target,
            min_env,
            attack: (1.0 - (-1.0 / (spec.attack_s * fs)).exp()) as f32,
            decay: 10f64.powf(-spec.decay_db_s / 20.0 / fs) as f32,
            hang: (spec.hang_s * fs) as u32,
            hang_left: 0,
            env: min_env,
            fast: min_env,
            fast_decay: 10f64.powf(-FAST_DECAY_DB_S / 20.0 / fs) as f32,
            fast_hang: ((HOLD_S * fs) as u32).max(1),
            fast_hang_left: 0,
            step: step as u32,
            left: step as u32,
            peak: 0.0,
            lasted: 0.0,
            maxes: VecDeque::new(),
            hold,
            mins: VecDeque::new(),
            window: hold + steps(IMPULSE_S),
            n: 0,
        }
    }

    /// Current gain in dB.
    pub fn gain_db(&self) -> f32 {
        20.0 * (self.target / self.env.max(self.fast)).log10()
    }

    /// A step's peak in: the running max over `hold`, its running min over
    /// `window`, the level that lasted.
    fn step_done(&mut self) {
        let a = std::mem::take(&mut self.peak);
        let n = self.n;
        self.n += 1;
        while self.maxes.back().is_some_and(|&(_, v)| v <= a) {
            self.maxes.pop_back();
        }
        self.maxes.push_back((n, a));
        while self.maxes.front().is_some_and(|&(k, _)| k + self.hold <= n) {
            self.maxes.pop_front();
        }
        let m = self.maxes.front().map_or(0.0, |&(_, v)| v);
        while self.mins.back().is_some_and(|&(_, v)| v >= m) {
            self.mins.pop_back();
        }
        self.mins.push_back((n, m));
        while self
            .mins
            .front()
            .is_some_and(|&(k, _)| k + self.window <= n)
        {
            self.mins.pop_front();
        }
        if self.n >= self.window {
            self.lasted = self.mins.front().map_or(0.0, |&(_, v)| v);
        }
    }

    /// The gain on frames of `C` samples (the envelope follows `mag` of
    /// each), a step's worth at a time: the state in registers, and the
    /// level that lasted the same throughout.
    #[inline(always)]
    fn run<const C: usize>(&mut self, buf: &mut [f32], mag: impl Fn(&[f32; C]) -> f32) {
        let mut rest = buf.as_chunks_mut::<C>().0;
        while !rest.is_empty() {
            let k = (self.left as usize).min(rest.len());
            let (now, later) = rest.split_at_mut(k);
            rest = later;
            let (mut fast, mut env, mut peak) = (self.fast, self.env, self.peak);
            let (mut fast_hang, mut hang) = (self.fast_hang_left, self.hang_left);
            let lasted = self.lasted;
            for p in now {
                let a = mag(p);
                peak = peak.max(a);
                // fast detector: attack, hang, quick decay
                if a > fast {
                    fast += self.attack * (a - fast);
                    fast_hang = self.fast_hang;
                } else if fast_hang > 0 {
                    fast_hang -= 1;
                } else {
                    fast = (fast * self.fast_decay).max(self.min_env);
                }
                // slow detector on the level that lasted: the spec's
                // attack, hang and decay
                if lasted > env {
                    env += self.attack * (lasted - env);
                    hang = self.hang;
                } else if hang > 0 {
                    hang -= 1;
                } else {
                    env = (env * self.decay).max(self.min_env);
                }
                let g = self.target / env.max(fast);
                for x in p {
                    *x = (*x * g).clamp(-1.0, 1.0);
                }
            }
            (self.fast, self.env, self.peak) = (fast, env, peak);
            (self.fast_hang_left, self.hang_left) = (fast_hang, hang);
            self.left -= k as u32;
            if self.left == 0 {
                self.left = self.step;
                self.step_done();
            }
        }
    }

    /// Apply the AGC in place; the output is clipped to +-1.
    pub fn process(&mut self, buf: &mut [f32]) {
        self.run::<1>(buf, |p| p[0].abs());
    }

    /// The same for interleaved I/Q pairs: the envelope follows |I + jQ|,
    /// so both parts get the same gain (and the timing is per pair).
    pub fn process_iq(&mut self, buf: &mut [f32]) {
        self.run::<2>(buf, |p| p[0].hypot(p[1]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f64 = 12_000.0;

    fn tone(amp: f32, secs: f64, k0: usize) -> Vec<f32> {
        let n = (secs * FS) as usize;
        (k0..k0 + n)
            .map(|k| amp * (2.0 * std::f32::consts::PI * 1000.0 / FS as f32 * k as f32).sin())
            .collect()
    }

    fn peak(x: &[f32]) -> f32 {
        x.iter().fold(0.0, |m, v| m.max(v.abs()))
    }

    #[test]
    fn levels_attack_hang_and_decay() {
        let s = AgcSpec::ssb();
        let mut agc = Agc::new(s, FS);

        // weak signal: settles to the target
        let mut x = tone(1e-3, 2.0, 0);
        agc.process(&mut x);
        let p = peak(&x[x.len() - 1200..]);
        assert!((p - s.target).abs() < 0.02 * s.target, "{p}");

        // 40 dB step up: within 10 ms the output is back near the target
        let mut x = tone(0.1, 0.5, 24_000);
        agc.process(&mut x);
        assert!(peak(&x[120..]) < 1.1 * s.target, "{}", peak(&x[120..]));
        let g_loud = agc.gain_db();
        assert!((g_loud - 20.0 * (s.target / 0.1).log10()).abs() < 0.5);

        // drop back: the gain holds for the hang time, then rises at 20 dB/s
        let mut x = tone(1e-3, 0.25, 30_000);
        agc.process(&mut x);
        assert!((agc.gain_db() - g_loud).abs() < 0.1, "held during hang");
        let mut x = tone(1e-3, 1.05, 33_000);
        agc.process(&mut x);
        let rose = agc.gain_db() - g_loud;
        assert!((rose - 20.0).abs() < 1.0, "rose {rose} dB in 1 s");
    }

    #[test]
    fn max_gain_limits_silence() {
        let mut agc = Agc::new(
            AgcSpec {
                max_gain_db: 40.0,
                ..AgcSpec::am()
            },
            FS,
        );
        let mut x = vec![0.0; 120_000];
        agc.process(&mut x);
        assert!((agc.gain_db() - 40.0).abs() < 1e-3);
    }

    /// Noise of rms `sigma` (uniform; the AGC follows peaks).
    fn noise(sigma: f32, secs: f64, seed: &mut u32) -> Vec<f32> {
        (0..(secs * FS) as usize)
            .map(|_| {
                *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                sigma * 3f32.sqrt() * (2.0 * (*seed >> 8) as f32 / (1 << 24) as f32 - 1.0)
            })
            .collect()
    }

    #[test]
    fn a_click_in_noise_dips_the_gain_only_for_a_moment() {
        let mut agc = Agc::new(AgcSpec::ssb(), FS);
        let mut seed = 1;
        let mut x = noise(1e-4, 2.0, &mut seed);
        agc.process(&mut x);
        let before = agc.gain_db();
        // 2 ms click (filter ringing included) 60 dB above the noise
        let mut x = noise(1e-4, 0.002, &mut seed);
        x.iter_mut().for_each(|v| *v += 0.1);
        agc.process(&mut x);
        assert!(agc.gain_db() < before - 40.0, "the click itself is caught");
        let mut x = noise(1e-4, 0.2, &mut seed);
        agc.process(&mut x);
        let after = agc.gain_db();
        assert!((after - before).abs() < 3.0, "{before} -> {after} dB");
    }

    #[test]
    fn a_lasting_signal_gets_the_hang() {
        let mut agc = Agc::new(AgcSpec::ssb(), FS);
        let mut seed = 1;
        let mut x = noise(1e-4, 2.0, &mut seed);
        agc.process(&mut x);
        // a 60 ms syllable, then noise again
        let mut x = tone(0.1, 0.06, 0);
        agc.process(&mut x);
        let loud = agc.gain_db();
        let mut x = noise(1e-4, 0.2, &mut seed);
        agc.process(&mut x);
        assert!((agc.gain_db() - loud).abs() < 0.5, "held through the gap");
    }
}
