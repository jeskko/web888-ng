// SPDX-License-Identifier: GPL-3.0-or-later
//! A 24-bit linear congruential generator (Visual Basic's `Rnd`), with the
//! product rounded to single precision as there.

/// Its state where the levels' tables begin, and the whitening sequence.
pub const TABLES: u32 = 0xc0_4586;
pub const WHITENING: u32 = 0x00_7286;

#[derive(Clone, Debug)]
pub struct Rnd(pub u32);

impl Rnd {
    /// A whole number below `m`.
    pub fn draw(&mut self, m: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0xfd_43fd).wrapping_add(0xc3_9ec3) & 0xff_ffff;
        // an f32 has 24 bits, ties to even: what the product needs
        let p = (self.0 as u64 * m as u64) as f32;
        (p as u64 >> 24) as u32
    }

    /// The numbers below `n`, each once, in the order they come up.
    pub fn permutation(&mut self, n: usize) -> Vec<u16> {
        let mut seen = vec![false; n];
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let v = self.draw(n as u32) as usize;
            // (rounding can give n itself)
            if v < n && !seen[v] {
                seen[v] = true;
                out.push(v as u16);
            }
        }
        out
    }
}
