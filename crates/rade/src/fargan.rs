// SPDX-License-Identifier: GPL-3.0-or-later AND BSD-3-Clause
//! FARGAN, the neural vocoder of libopus 1.6.1 (`dnn/fargan.c`,
//! BSD-3-Clause, NOTICE-rade.md): 10 ms of speech at 16 kHz from a vector
//! of 20 features (18 cepstral coefficients, the pitch, its strength).
//! A conditioning network runs once a frame; for each of the frame's four
//! subframes, three GRUs and their gates on that, the last subframe and
//! the output one pitch period back.

use crate::nn::{Act, BadWeights, Blob, Gru, Layer};

/// Features the vocoder reads of a frame.
pub const FEATURES: usize = 20;
/// Samples of a frame (10 ms at 16 kHz).
pub const FRAME: usize = 160;
/// Frames of features that `prime` wants.
pub const PRIME: usize = 5;
const SUB: usize = 40;
const COND: usize = 80;
const PITCH_MAX: usize = 256;
const PRED: usize = SUB + 4;
const DEEMPHASIS: f32 = 0.85;

struct Net {
    pembed: Layer,
    fdense1: Layer,
    fconv1: Layer,
    fdense2: Layer,
    cond_gain: Layer,
    fwc0: Layer,
    fwc0_glu: Layer,
    gru: [Gru; 3],
    gru_glu: [Layer; 3],
    skip_glu: Layer,
    skip: Layer,
    out: Layer,
    pitch_gain: Layer,
}

pub struct Fargan {
    net: Net,
    deemph: f32,
    /// The last output, before the de-emphasis.
    past: [f32; PITCH_MAX],
    conv1: [f32; 128],
    fwc0: [f32; 164],
    gru: [[f32; 160]; 3],
    period: usize,
}

fn period(pitch: f32) -> usize {
    ((0.5 + 256.0 / (pitch as f64 + 1.5).exp2()).floor() as usize).clamp(1, PITCH_MAX - 2)
}

impl Fargan {
    pub fn new(blob: &[u8]) -> Result<Self, BadWeights> {
        let b = Blob::parse(blob)?;
        let gru = |i, nin, n| Gru::load(&b, &format!("sig_net_gru{i}"), nin, n);
        let l = |name: &str, nin, nout| b.layer(name, nin, nout);
        let mut s = Self {
            net: Net {
                pembed: l("cond_net_pembed", 224, 12)?,
                fdense1: l("cond_net_fdense1", 32, 64)?,
                fconv1: l("cond_net_fconv1", 192, 128)?,
                fdense2: l("cond_net_fdense2", 128, 320)?,
                cond_gain: l("sig_net_cond_gain_dense", COND, 1)?,
                fwc0: l("sig_net_fwc0_conv", 328, 192)?,
                fwc0_glu: l("sig_net_fwc0_glu_gate", 192, 192)?,
                gru: [gru(1, 272, 160)?, gru(2, 240, 128)?, gru(3, 208, 128)?],
                gru_glu: [
                    l("sig_net_gru1_glu_gate", 160, 160)?,
                    l("sig_net_gru2_glu_gate", 128, 128)?,
                    l("sig_net_gru3_glu_gate", 128, 128)?,
                ],
                skip_glu: l("sig_net_skip_glu_gate", 128, 128)?,
                skip: l("sig_net_skip_dense", 688, 128)?,
                out: l("sig_net_sig_dense_out", 128, SUB)?,
                pitch_gain: l("sig_net_gain_dense_out", 192, 4)?,
            },
            deemph: 0.0,
            past: [0.0; PITCH_MAX],
            conv1: [0.0; 128],
            fwc0: [0.0; 164],
            gru: [[0.0; 160]; 3],
            period: 0,
        };
        s.reset();
        Ok(s)
    }

    /// Starts over, from silence.
    pub fn reset(&mut self) {
        self.prime(&[[0.0; FEATURES]; PRIME]);
    }

    /// Starts over with the features of the 5 frames before the first one
    /// to be heard (`fargan_cont` after 20 ms of silence).
    pub fn prime(&mut self, features: &[[f32; FEATURES]; PRIME]) {
        self.deemph = 0.0;
        self.past.fill(0.0);
        self.conv1.fill(0.0);
        self.fwc0.fill(0.0);
        self.gru.as_flattened_mut().fill(0.0);
        self.period = 1;
        let mut cond = [0f32; 4 * COND];
        let (mut last, mut p) = (1, 1);
        for f in features {
            last = p;
            p = period(f[18]);
            self.condition(&mut cond, f, p);
        }
        for c in cond.as_chunks::<COND>().0 {
            self.subframe(&mut [0.0; SUB], c, last);
            self.past[PITCH_MAX - SUB..].fill(0.0);
        }
        self.deemph = 0.0;
        self.period = last;
    }

    fn condition(&mut self, cond: &mut [f32; 4 * COND], f: &[f32; FEATURES], period: usize) {
        let mut x = [0f32; 32];
        x[..FEATURES].copy_from_slice(f);
        if let Some(e) = self.net.pembed.column(period.saturating_sub(32).min(223)) {
            x[FEATURES..].copy_from_slice(e);
        }
        let (mut a, mut b) = ([0f32; 64], [0f32; 128]);
        self.net.fdense1.dense(&mut a, &x, Act::Tanh);
        self.net.fconv1.conv(&mut b, &mut self.conv1, &a, Act::Tanh);
        self.net.fdense2.dense(cond, &b, Act::Tanh);
    }

    fn subframe(&mut self, pcm: &mut [f32; SUB], cond: &[f32; COND], period: usize) {
        let net = &self.net;
        let mut gain = [0f32];
        net.cond_gain.linear(&mut gain, cond);
        let gain = gain[0].exp();
        let inv = 1.0 / (1e-5 + gain);

        // the output one period back (again from there at its end), and
        // the last subframe
        let mut pred = [0f32; PRED];
        let mut pos = PITCH_MAX - 2 - period;
        for v in &mut pred {
            *v = (inv * self.past[pos]).clamp(-1.0, 1.0);
            pos += 1;
            if pos == PITCH_MAX {
                pos -= period;
            }
        }
        let mut prev = [0f32; SUB];
        for (v, &p) in prev.iter_mut().zip(&self.past[PITCH_MAX - SUB..]) {
            *v = (inv * p).clamp(-1.0, 1.0);
        }

        let mut x = [0f32; 164];
        x[..COND].copy_from_slice(cond);
        x[COND..COND + PRED].copy_from_slice(&pred);
        x[COND + PRED..].copy_from_slice(&prev);
        let append = |buf: &mut [f32], gate: f32| {
            for (b, p) in buf.iter_mut().zip(&pred[2..2 + SUB]) {
                *b = gate * p;
            }
            buf[SUB..2 * SUB].copy_from_slice(&prev);
        };

        // the skip connections: the three GRUs, the first layer, and the
        // pitch prediction with the last subframe
        let mut cat = [0f32; 688];
        let mut a = [0f32; 272];
        net.fwc0.conv(&mut a, &mut self.fwc0, &x, Act::Tanh);
        net.fwc0_glu.glu(&mut a);
        let mut gate = [0f32; 4];
        net.pitch_gain.dense(&mut gate, &a, Act::Sigmoid);
        cat[416..608].copy_from_slice(&a[..192]);
        let mut n = 192;
        let mut at = 0;
        for i in 0..3 {
            append(&mut a[n..], gate[i]);
            net.gru[i].step(&mut self.gru[i], &a[..n + 2 * SUB]);
            n = net.gru[i].recurrent.nin;
            a[..n].copy_from_slice(&self.gru[i][..n]);
            net.gru_glu[i].glu(&mut a);
            cat[at..at + n].copy_from_slice(&a[..n]);
            at += n;
        }
        append(&mut cat[608..], gate[3]);
        let mut y = [0f32; 128];
        net.skip.dense(&mut y, &cat, Act::Tanh);
        net.skip_glu.glu(&mut y);
        net.out.dense(pcm, &y, Act::Tanh);
        pcm.iter_mut().for_each(|v| *v *= gain);

        self.past.copy_within(SUB.., 0);
        self.past[PITCH_MAX - SUB..].copy_from_slice(pcm);
        for v in pcm {
            *v += DEEMPHASIS * self.deemph;
            self.deemph = *v;
        }
    }

    /// 10 ms of speech (full scale ±1).
    pub fn synthesize(&mut self, pcm: &mut [f32; FRAME], features: &[f32; FEATURES]) {
        let p = period(features[18]);
        let mut cond = [0f32; 4 * COND];
        self.condition(&mut cond, features, p);
        let last = self.period;
        for (pcm, c) in pcm
            .as_chunks_mut::<SUB>()
            .0
            .iter_mut()
            .zip(cond.as_chunks::<COND>().0)
        {
            self.subframe(pcm, c, last);
        }
        self.period = p;
    }
}
