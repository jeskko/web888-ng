// SPDX-License-Identifier: GPL-3.0-or-later AND BSD-2-Clause
//! RADE V2's networks (`rade_dec_v2.c`, `rade_sync.c` of rade_c,
//! BSD-2-Clause, NOTICE-rade.md): the decoder, from one modem frame's
//! latent vector to 4 frames of vocoder features, and the one that says
//! how much a vector looks like a whole frame.

use crate::fargan::FEATURES;
use crate::nn::{Act, BadWeights, Blob, Gru, Layer};

/// Values of a latent vector: 2 symbols of 14 carriers, I and Q.
pub const LATENT: usize = 56;
/// Feature frames (10 ms) of a latent vector.
pub const FRAMES: usize = 4;
const STAGES: usize = 5;
const CELLS: usize = 128;
const CONV: usize = 32;
/// What the decoder gives per frame: the features and the data bit.
const OUT: usize = FEATURES + 1;

struct Stage {
    gru: Gru,
    glu: Layer,
    conv: Layer,
}

pub struct Decoder {
    dense1: Layer,
    stages: [Stage; STAGES],
    output: Layer,
    cells: [[f32; CELLS]; STAGES],
    past: [[f32; 896]; STAGES],
}

impl Decoder {
    pub fn new(b: &Blob) -> Result<Self, BadWeights> {
        let stage = |i: usize| -> Result<Stage, BadWeights> {
            let nin = CELLS + i * (CELLS + CONV);
            let name = |s: &str| format!("dec_v2_{s}{}", i + 1);
            Ok(Stage {
                gru: Gru::load(b, &name("gru"), nin, CELLS)?,
                glu: b.layer(&name("glu"), CELLS, CELLS)?,
                conv: b.layer(&name("conv"), 2 * (nin + CELLS), CONV)?,
            })
        };
        Ok(Self {
            dense1: b.layer("dec_v2_dense1", LATENT, CELLS)?,
            stages: [stage(0)?, stage(1)?, stage(2)?, stage(3)?, stage(4)?],
            output: b.layer(
                "dec_v2_output",
                CELLS + STAGES * (CELLS + CONV),
                FRAMES * OUT,
            )?,
            cells: [[0.0; CELLS]; STAGES],
            past: [[0.0; 896]; STAGES],
        })
    }

    /// The features of 4 frames, and the data channel's soft bit.
    pub fn decode(&mut self, z: &[f32; LATENT]) -> ([[f32; FEATURES]; FRAMES], f32) {
        let mut x = [0f32; CELLS + STAGES * (CELLS + CONV)];
        self.dense1.dense(&mut x, z, Act::Tanh);
        let mut n = CELLS;
        for ((s, cells), past) in self.stages.iter().zip(&mut self.cells).zip(&mut self.past) {
            s.gru.step(cells, &x[..n]);
            x[n..n + CELLS].copy_from_slice(cells);
            s.glu.glu(&mut x[n..]);
            n += CELLS;
            let mut y = [0f32; CONV];
            s.conv.conv(&mut y, past, &x[..n], Act::Tanh);
            x[n..n + CONV].copy_from_slice(&y);
            n += CONV;
        }
        let mut y = [0f32; FRAMES * OUT];
        self.output.linear(&mut y, &x);
        let mut f = [[0f32; FEATURES]; FRAMES];
        for (f, y) in f.iter_mut().zip(y.as_chunks::<OUT>().0) {
            f.copy_from_slice(&y[..FEATURES]);
            f[18] = f[18].max(-1.4); // the reference's limit of the pitch
        }
        (f, y[FEATURES])
    }
}

pub struct FrameSync([Layer; 3]);

impl FrameSync {
    pub fn new(b: &Blob) -> Result<Self, BadWeights> {
        Ok(Self([
            b.layer("sync_dense1", LATENT, 64)?,
            b.layer("sync_dense2", 64, 64)?,
            b.layer("sync_dense3", 64, 1)?,
        ]))
    }

    pub fn metric(&self, z: &[f32; LATENT]) -> f32 {
        let (mut a, mut b, mut y) = ([0f32; 64], [0f32; 64], [0f32]);
        self.0[0].dense(&mut a, z, Act::Relu);
        self.0[1].dense(&mut b, &a, Act::Relu);
        self.0[2].dense(&mut y, &b, Act::Sigmoid);
        y[0]
    }
}
