// SPDX-License-Identifier: GPL-3.0-or-later AND BSD-3-Clause
//! The network layers of libopus's `dnn/` (1.6.1) that RADE and FARGAN
//! use: dense, GRU, gated linear unit and causal convolution, with float
//! or int8 weights, dense or in sparse 8x4 blocks. Written for this crate
//! after `dnn/nnet.c` and `dnn/vec.h` (BSD-3-Clause, NOTICE-rade.md), with
//! plain products and sums: libopus fuses them where the processor can,
//! WebAssembly can't, so the last bits differ from build to build there
//! too.
//!
//! Weights come from libopus's blob format: records of a 64-byte header
//! (`DNNw`, version, type, size, block size, a name of 44 bytes) and the
//! array, padded to 64 bytes.

/// The most inputs of a layer (the last convolution of RADE V2's decoder).
const MAX_IN: usize = 1792;
/// The most outputs of a layer that a GRU or a gate needs room for.
const MAX_OUT: usize = 480;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadWeights(pub String);

impl std::fmt::Display for BadWeights {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "network weights: {}", self.0)
    }
}

impl std::error::Error for BadWeights {}

/// The arrays of a blob, by name.
pub struct Blob<'a>(Vec<(&'a str, &'a [u8])>);

impl<'a> Blob<'a> {
    pub fn parse(mut b: &'a [u8]) -> Result<Self, BadWeights> {
        let bad = |s: &str| BadWeights(s.to_string());
        let mut v = Vec::new();
        while !b.is_empty() {
            if b.len() < 64 || &b[..4] != b"DNNw" {
                return Err(bad("not a record"));
            }
            let int = |at: usize| i32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
            let (size, block) = (int(12), int(16));
            if size < 0 || block < size || b.len() - 64 < block as usize {
                return Err(bad("a record's size"));
            }
            let name = &b[20..64];
            let end = name.iter().position(|&c| c == 0).unwrap_or(44);
            let name = std::str::from_utf8(&name[..end]).map_err(|_| bad("a record's name"))?;
            v.push((name, &b[64..64 + size as usize]));
            b = &b[64 + block as usize..];
        }
        Ok(Self(v))
    }

    fn raw(&self, layer: &str, what: &str) -> Option<&'a [u8]> {
        self.0
            .iter()
            .find(|(n, _)| n.strip_prefix(layer).and_then(|r| r.strip_prefix('_')) == Some(what))
            .map(|x| x.1)
    }

    fn floats(&self, layer: &str, what: &str) -> Option<Vec<f32>> {
        let b = self.raw(layer, what)?;
        Some(
            b.as_chunks::<4>()
                .0
                .iter()
                .map(|&c| f32::from_le_bytes(c))
                .collect(),
        )
    }

    /// The layer `name`, `nin` values in, `nout` out. int8 weights are
    /// taken before float ones.
    pub fn layer(&self, name: &str, nin: usize, nout: usize) -> Result<Layer, BadWeights> {
        let bad = |s: &str| BadWeights(format!("{name}: {s}"));
        let bias = self.floats(name, "bias").unwrap_or_default();
        if !(bias.is_empty() || bias.len() == nout) || nin > MAX_IN {
            return Err(bad("size"));
        }
        let idx: Option<Vec<u16>> = self.raw(name, "weights_idx").map(|b| {
            b.as_chunks::<4>()
                .0
                .iter()
                .map(|&c| u16::try_from(i32::from_le_bytes(c)).unwrap_or(u16::MAX))
                .collect()
        });
        // the number of weights: all, or 32 for each block listed
        let n = match &idx {
            None => nin * nout,
            Some(idx) => {
                let (mut p, mut blocks) = (0, 0);
                for _ in 0..nout / 8 {
                    let c = *idx.get(p).ok_or_else(|| bad("index"))? as usize;
                    let row = idx.get(p + 1..p + 1 + c).ok_or_else(|| bad("index"))?;
                    if row.iter().any(|&x| x as usize + 4 > nin) {
                        return Err(bad("index out of range"));
                    }
                    p += 1 + c;
                    blocks += c;
                }
                if p != idx.len() || !nout.is_multiple_of(8) {
                    return Err(bad("index"));
                }
                32 * blocks
            }
        };
        let weights = if let Some(b) = self.raw(name, "weights_int8") {
            let scale = self.floats(name, "scale").ok_or_else(|| bad("no scale"))?;
            if b.len() != n
                || scale.len() != nout
                || !nout.is_multiple_of(8)
                || !nin.is_multiple_of(4)
            {
                return Err(bad("size"));
            }
            Weights::Int8(b.iter().map(|&x| x as i8).collect(), scale)
        } else {
            let w = self
                .floats(name, "weights_float")
                .ok_or_else(|| bad("missing"))?;
            if w.len() != n {
                return Err(bad("size"));
            }
            Weights::Float(w)
        };
        Ok(Layer {
            nin,
            nout,
            bias,
            weights,
            idx,
        })
    }
}

enum Weights {
    /// Column by column (dense), or 8x4 blocks, column by column.
    Float(Vec<f32>),
    /// 8x4 blocks, row by row, and a scale for every output.
    Int8(Vec<i8>, Vec<f32>),
}

/// `out = W·in + bias`.
pub struct Layer {
    pub nin: usize,
    pub nout: usize,
    bias: Vec<f32>,
    weights: Weights,
    /// Per 8 rows: the number of 8x4 blocks, then the column of each.
    idx: Option<Vec<u16>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Linear,
    Relu,
    Tanh,
    Sigmoid,
}

/// The activation, with libopus's rational approximations.
pub fn activate(x: &mut [f32], act: Act) {
    match act {
        Act::Linear => {}
        Act::Relu => x.iter_mut().for_each(|v| *v = v.max(0.0)),
        Act::Tanh => {
            for v in x {
                let x2 = *v * *v;
                let num = ((0.608_630_4 * x2 + 96.392_36) * x2 + 952.528) * *v;
                let den = (11.886_009 * x2 + 413.368) * x2 + 952.724;
                *v = (num / den).clamp(-1.0, 1.0);
            }
        }
        Act::Sigmoid => {
            for v in x {
                let x2 = *v * *v;
                let num = ((0.009_509_85 * x2 + 6.024_522_3) * x2 + 238.132) * *v;
                let den = (0.742_875_6 * x2 + 103.342) * x2 + 952.724;
                *v = (num / den + 0.5).clamp(0.0, 1.0);
            }
        }
    }
}

impl Layer {
    /// Row `i` of the weights as columns are stored: a table look-up (the
    /// product with a unit vector), for an embedding.
    pub fn column(&self, i: usize) -> Option<&[f32]> {
        match &self.weights {
            Weights::Float(w) if self.idx.is_none() => w.get(i * self.nout..(i + 1) * self.nout),
            _ => None,
        }
    }

    pub fn linear(&self, out: &mut [f32], input: &[f32]) {
        let out = &mut out[..self.nout];
        let input = &input[..self.nin];
        match (&self.weights, &self.idx) {
            (Weights::Float(w), None) => {
                out.fill(0.0);
                for (col, &x) in w.chunks_exact(self.nout).zip(input) {
                    for (o, &w) in out.iter_mut().zip(col) {
                        *o += w * x;
                    }
                }
            }
            (Weights::Float(w), Some(idx)) => {
                let mut blocks = w.as_chunks::<32>().0.iter();
                let mut p = 0;
                for out in out.as_chunks_mut::<8>().0 {
                    let n = idx[p] as usize;
                    let mut y = [0f32; 8];
                    for (&at, w) in idx[p + 1..p + 1 + n].iter().zip(&mut blocks) {
                        let x = &input[at as usize..at as usize + 4];
                        for (w, &x) in w.as_chunks::<8>().0.iter().zip(x) {
                            for k in 0..8 {
                                y[k] += w[k] * x;
                            }
                        }
                    }
                    *out = y;
                    p += 1 + n;
                }
            }
            (Weights::Int8(w, scale), idx) => {
                let mut q = [0i8; MAX_IN];
                let q = &mut q[..self.nin];
                for (q, &x) in q.iter_mut().zip(input) {
                    *q = (127.0 * x).round_ties_even() as i8;
                }
                let q = q.as_chunks::<4>().0;
                let mut blocks = w.as_chunks::<32>().0;
                let mut idx = idx.as_deref();
                for (out, scale) in out
                    .as_chunks_mut::<8>()
                    .0
                    .iter_mut()
                    .zip(scale.as_chunks::<8>().0)
                {
                    let y = match &mut idx {
                        None => {
                            let (row, rest) = blocks.split_at(q.len());
                            blocks = rest;
                            dot(row.iter().zip(q.iter().copied()))
                        }
                        Some(idx) => {
                            let n = idx[0] as usize;
                            let (row, rest) = blocks.split_at(n);
                            let at = &idx[1..1 + n];
                            blocks = rest;
                            *idx = &idx[1 + n..];
                            // the columns are multiples of 4 in every model
                            dot(row.iter().zip(at.iter().map(|&a| q[a as usize / 4])))
                        }
                    };
                    for k in 0..8 {
                        out[k] = scale[k] * y[k] as f32;
                    }
                }
            }
        }
        for (o, b) in out.iter_mut().zip(&self.bias) {
            *o += b;
        }
    }

    pub fn dense(&self, out: &mut [f32], input: &[f32], act: Act) {
        self.linear(out, input);
        activate(&mut out[..self.nout], act);
    }

    /// `x *= sigmoid(W·x + b)`.
    pub fn glu(&self, x: &mut [f32]) {
        let mut g = [0f32; MAX_OUT];
        self.dense(&mut g, x, Act::Sigmoid);
        for (x, g) in x[..self.nout].iter_mut().zip(&g) {
            *x *= g;
        }
    }

    /// A causal convolution in time: a dense layer over the inputs kept in
    /// `mem` and `input`.
    pub fn conv(&self, out: &mut [f32], mem: &mut [f32], input: &[f32], act: Act) {
        let mut x = [0f32; MAX_IN];
        let x = &mut x[..self.nin];
        let old = self.nin - input.len();
        x[..old].copy_from_slice(&mem[..old]);
        x[old..].copy_from_slice(input);
        self.dense(out, x, act);
        mem[..old].copy_from_slice(&x[input.len()..]);
    }
}

/// The sums of 8 rows of int8 products, over 8x4 blocks and the 4 inputs
/// of each.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline]
fn dot<'a>(blocks: impl Iterator<Item = (&'a [i8; 32], [i8; 4])>) -> [i32; 8] {
    let mut acc = [0i32; 8];
    for (w, x) in blocks {
        for (a, w) in acc.iter_mut().zip(w.as_chunks::<4>().0) {
            *a += w[0] as i32 * x[0] as i32
                + w[1] as i32 * x[1] as i32
                + w[2] as i32 * x[2] as i32
                + w[3] as i32 * x[3] as i32;
        }
    }
    acc
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn dot<'a>(blocks: impl Iterator<Item = (&'a [i8; 32], [i8; 4])>) -> [i32; 8] {
    use core::arch::wasm32::*;
    let mut acc = [i32x4_splat(0); 4];
    for (w, x) in blocks {
        let x = i16x8_extend_low_i8x16(i32x4_splat(i32::from_le_bytes(x.map(|v| v as u8))));
        // SAFETY: two loads of 16 bytes from an array of 32
        let (a, b) = unsafe {
            let p = w.as_ptr() as *const v128;
            (v128_load(p), v128_load(p.add(1)))
        };
        acc[0] = i32x4_add(acc[0], i32x4_dot_i16x8(i16x8_extend_low_i8x16(a), x));
        acc[1] = i32x4_add(acc[1], i32x4_dot_i16x8(i16x8_extend_high_i8x16(a), x));
        acc[2] = i32x4_add(acc[2], i32x4_dot_i16x8(i16x8_extend_low_i8x16(b), x));
        acc[3] = i32x4_add(acc[3], i32x4_dot_i16x8(i16x8_extend_high_i8x16(b), x));
    }
    // each row's sum is in two neighbouring lanes
    let pair = |a, b| {
        i32x4_add(
            i32x4_shuffle::<0, 2, 4, 6>(a, b),
            i32x4_shuffle::<1, 3, 5, 7>(a, b),
        )
    };
    let (lo, hi) = (pair(acc[0], acc[1]), pair(acc[2], acc[3]));
    let mut out = [0i32; 8];
    // SAFETY: two stores of 16 bytes to an array of 32
    unsafe {
        let p = out.as_mut_ptr() as *mut v128;
        v128_store(p, lo);
        v128_store(p.add(1), hi);
    }
    out
}

/// A gated recurrent unit (the reset gate after the recurrent product).
pub struct Gru {
    pub input: Layer,
    pub recurrent: Layer,
}

impl Gru {
    /// `<name>_input` and `<name>_recurrent`, `nin` values in, `n` cells.
    pub fn load(b: &Blob, name: &str, nin: usize, n: usize) -> Result<Self, BadWeights> {
        if 3 * n > MAX_OUT {
            return Err(BadWeights(format!("{name}: size")));
        }
        Ok(Self {
            input: b.layer(&format!("{name}_input"), nin, 3 * n)?,
            recurrent: b.layer(&format!("{name}_recurrent"), n, 3 * n)?,
        })
    }

    pub fn step(&self, state: &mut [f32], input: &[f32]) {
        let n = self.recurrent.nin;
        let state = &mut state[..n];
        let (mut zrh, mut rec) = ([0f32; MAX_OUT], [0f32; MAX_OUT]);
        self.input.linear(&mut zrh, input);
        self.recurrent.linear(&mut rec, state);
        let (zr, h) = zrh[..3 * n].split_at_mut(2 * n);
        for (a, b) in zr.iter_mut().zip(&rec) {
            *a += b;
        }
        activate(zr, Act::Sigmoid);
        let (z, r) = zr.split_at(n);
        for ((h, r), b) in h.iter_mut().zip(r).zip(&rec[2 * n..]) {
            *h += b * r;
        }
        activate(h, Act::Tanh);
        for ((s, z), h) in state.iter_mut().zip(z).zip(h) {
            *s = z * *s + (1.0 - z) * *h;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, data: &[u8]) -> Vec<u8> {
        let block = data.len().next_multiple_of(64);
        let mut b = b"DNNw".to_vec();
        for v in [0, 0, data.len() as i32, block as i32] {
            b.extend(v.to_le_bytes());
        }
        b.extend(name.as_bytes());
        b.resize(64, 0);
        b.extend(data);
        b.resize(64 + block, 0);
        b
    }

    fn le(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// Row `i`, column `j` of the layers below.
    fn w(i: usize, j: usize) -> i8 {
        ((i * 37 + j * 91) % 255) as u8 as i8
    }

    #[test]
    fn products_agree() {
        // 16 rows, 12 columns: float, int8, and the sparse forms of both
        // with columns 4..8 missing from the first 8 rows
        let x: [f32; 12] = std::array::from_fn(|j| ((j * 5 % 11) as f32 - 5.0) / 127.0);
        let there = |i: usize, j: usize| i >= 8 || !(4..8).contains(&j);
        let bias: Vec<f32> = (0..16).map(|i| i as f32 * 0.01).collect();
        let want = |sparse: bool, i: usize| -> f32 {
            let sum: f32 = (0..12)
                .filter(|&j| !sparse || there(i, j))
                .map(|j| w(i, j) as f32 * x[j])
                .sum();
            sum + bias[i]
        };
        let blocks = [(0, 0), (0, 4), (0, 8), (8, 0), (8, 4), (8, 8)];
        let kept = |s: bool| blocks.into_iter().filter(move |&(i, j)| !s || there(i, j));
        for sparse in [false, true] {
            let int8: Vec<u8> = kept(sparse)
                .flat_map(|(i, j)| (0..32).map(move |k| w(i + k / 4, j + k % 4) as u8))
                .collect();
            let float: Vec<f32> = match sparse {
                false => (0..12 * 16).map(|k| w(k % 16, k / 16) as f32).collect(),
                true => kept(true)
                    .flat_map(|(i, j)| (0..32).map(move |k| w(i + k % 8, j + k / 8) as f32))
                    .collect(),
            };
            let idx: Vec<u8> = [2i32, 0, 8, 3, 0, 4, 8]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect();
            for (name, data) in [("a_weights_int8", int8), ("a_weights_float", le(&float))] {
                let mut b = record(name, &data);
                b.extend(record("a_bias", &le(&bias)));
                b.extend(record("a_scale", &le(&[1.0 / 127.0; 16])));
                if sparse {
                    b.extend(record("a_weights_idx", &idx));
                }
                let l = Blob::parse(&b).unwrap().layer("a", 12, 16).unwrap();
                let mut y = [0f32; 16];
                l.linear(&mut y, &x);
                for (i, y) in y.iter().enumerate() {
                    assert!((y - want(sparse, i)).abs() < 1e-3, "{name} {sparse} {i}");
                }
            }
        }
    }

    #[test]
    fn activations() {
        let mut x = [-9.0, -1.0, 0.0, 0.5, 9.0];
        activate(&mut x, Act::Tanh);
        for (x, y) in x.iter().zip([-1.0, -0.761_594, 0.0, 0.462_117, 1.0]) {
            assert!((x - y).abs() < 1e-3, "{x} {y}");
        }
        let mut x = [-20.0, -1.0, 0.0, 2.0, 20.0];
        activate(&mut x, Act::Sigmoid);
        for (x, y) in x.iter().zip([0.0, 0.268_941, 0.5, 0.880_797, 1.0]) {
            assert!((x - y).abs() < 1e-3, "{x} {y}");
        }
    }

    #[test]
    fn bad_blobs() {
        assert!(Blob::parse(b"nonsense").is_err());
        let b = record("a_weights_float", &le(&[1.0; 8]));
        assert!(Blob::parse(&b[..80]).is_err());
        let b = Blob::parse(&b).unwrap();
        assert!(b.layer("a", 2, 4).is_ok());
        assert!(b.layer("a", 3, 4).is_err());
        assert!(b.layer("b", 2, 4).is_err());
    }
}
