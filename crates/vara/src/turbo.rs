// SPDX-License-Identifier: GPL-3.0-or-later
//! The turbo code: two 8-state recursive codes (13, 15), three tail bits
//! each, parity thinned to the level's rate. Decoded with the max-log
//! BCJR algorithm.

use crate::level::Level;

/// (next state, parity) for a state and an input bit.
const fn step(s: usize, u: usize) -> (usize, usize) {
    let (r0, r1, r2) = (s & 1, s >> 1 & 1, s >> 2 & 1);
    let fb = u ^ r0 ^ r1;
    (r1 | r2 << 1 | fb << 2, fb ^ r2 ^ r0)
}

const ITERATIONS: usize = 8;
/// Max-log is too sure of itself: what one half tells the other is taken
/// down by this.
const SCALE: f32 = 0.75;
const NEVER: f32 = -1e30;

/// One half: what each step's input bit is, positive for 1.
fn half(sys: &[f32], par: &[f32], prior: &[f32], alpha: &mut Vec<[f32; 8]>, out: &mut [f32]) {
    let n = sys.len();
    alpha.clear();
    let mut a = [NEVER; 8];
    a[0] = 0.0;
    for t in 0..n {
        alpha.push(a);
        let one = sys[t] + prior.get(t).unwrap_or(&0.0);
        let mut b = [NEVER; 8];
        for (s, &a) in a.iter().enumerate() {
            for u in 0..2 {
                let (to, p) = step(s, u);
                b[to] = b[to].max(a + u as f32 * one + p as f32 * par[t]);
            }
        }
        // (kept near zero: the sums would lose their small ends)
        let top = b.iter().copied().fold(NEVER, f32::max);
        a = b.map(|v| (v - top).max(NEVER));
    }
    let mut beta = [NEVER; 8];
    beta[0] = 0.0;
    for t in (0..n).rev() {
        let one = sys[t] + prior.get(t).unwrap_or(&0.0);
        let mut new = [NEVER; 8];
        let mut best = [NEVER; 2];
        for s in 0..8 {
            for (u, best) in best.iter_mut().enumerate() {
                let (to, p) = step(s, u);
                let v = u as f32 * one + p as f32 * par[t] + beta[to];
                new[s] = new[s].max(v);
                *best = best.max(alpha[t][s] + v);
            }
        }
        let top = new.iter().copied().fold(NEVER, f32::max);
        beta = new.map(|v| (v - top).max(NEVER));
        if let Some(o) = out.get_mut(t) {
            *o = best[1] - best[0];
        }
    }
}

/// `llr`: a value per coded bit in the encoder's order, positive for 1.
pub fn decode(llr: &[f32], level: &Level) -> Vec<bool> {
    let k = level.turbo.len();
    let p = level.rate.period;
    let mut sys = vec![0.0; k + 3];
    let mut par1 = vec![0.0; k + 3];
    let mut par2 = vec![0.0; k + 3];
    let mut it = llr.iter().copied();
    let mut next = || it.next().unwrap_or(0.0);
    for t in 0..k {
        sys[t] = next();
        if t % p == 0 {
            par1[t] = next();
        }
        if t % p == p / 2 {
            par2[t] = next();
        }
    }
    let mut sys2: Vec<f32> = level.turbo.iter().map(|&i| sys[i as usize]).collect();
    for j in k..k + 3 {
        sys[j] = next();
        par1[j] = next();
        sys2.push(next());
        par2[j] = next();
    }
    let mut alpha = Vec::with_capacity(k + 3);
    let mut from2 = vec![0.0f32; k];
    let mut from1 = vec![0.0f32; k];
    let mut full = vec![0.0f32; k];
    for _ in 0..ITERATIONS {
        half(&sys, &par1, &from2, &mut alpha, &mut full);
        for (o, &i) in from1.iter_mut().zip(&level.turbo) {
            let i = i as usize;
            *o = SCALE * (full[i] - sys[i] - from2[i]);
        }
        half(&sys2, &par2, &from1, &mut alpha, &mut full);
        for (t, &i) in level.turbo.iter().enumerate() {
            from2[i as usize] = SCALE * (full[t] - sys2[t] - from1[t]);
        }
    }
    let mut out = vec![false; k];
    for (t, &i) in level.turbo.iter().enumerate() {
        out[i as usize] = full[t] > 0.0;
    }
    out
}

/// The coded bits of `info`, in the encoder's order, zeros to the end.
pub fn encode(info: &[bool], level: &Level) -> Vec<bool> {
    let k = level.turbo.len();
    let p = level.rate.period;
    let run = |bit: &dyn Fn(usize) -> bool| {
        let mut s = 0;
        (0..k + 3)
            .map(|t| {
                let u = if t < k {
                    bit(t) as usize
                } else {
                    (s ^ s >> 1) & 1
                };
                let (to, par) = step(s, u);
                s = to;
                (u == 1, par == 1)
            })
            .collect::<Vec<_>>()
    };
    let one = run(&|t| info[t]);
    let two = run(&|t| info[level.turbo[t] as usize]);
    let mut out = Vec::with_capacity(level.channel.len());
    for t in 0..k {
        out.push(one[t].0);
        if t % p == 0 {
            out.push(one[t].1);
        }
        if t % p == p / 2 {
            out.push(two[t].1);
        }
    }
    for j in k..k + 3 {
        out.extend([one[j].0, one[j].1, two[j].0, two[j].1]);
    }
    out.resize(level.channel.len(), false);
    out
}
