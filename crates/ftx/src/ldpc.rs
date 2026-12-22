// SPDX-License-Identifier: GPL-3.0-or-later
//! The (174,91) LDPC code of FT8/FT4: systematic encoder and a
//! belief propagation decoder (normalised min-sum), which also takes
//! JS8's (174,87) code ([`Bp::js8`]).
//!
//! Codeword bit 0 is the first bit sent. Bits 0..91 are the message and
//! CRC (bit 90 of the `u128` word is codeword bit 0), bits 91..174 the
//! parity. Log-likelihood ratios are ln(P(1) / P(0)): positive means 1.

use crate::tables::{GENERATOR, MN, NM, NUM_ROWS};

pub const N: usize = 174;
pub const K: usize = 91;
pub const M: usize = N - K;

/// Codeword bits as a bit set (bit i of word i / 64).
pub type Bits = [u64; 3];

pub fn get(b: &Bits, i: usize) -> bool {
    b[i / 64] >> (i % 64) & 1 != 0
}

pub fn set(b: &mut Bits, i: usize, v: bool) {
    if v {
        b[i / 64] |= 1 << (i % 64);
    } else {
        b[i / 64] &= !(1 << (i % 64));
    }
}

/// Generator row `k` (parity bit 91 + k) as a 91-bit word.
fn gen_row(k: usize) -> u128 {
    let mut r = 0u128;
    for j in 0..K {
        if GENERATOR[k][j / 8] >> (7 - j % 8) & 1 != 0 {
            r |= 1 << (K - 1 - j);
        }
    }
    r
}

fn gen_rows() -> &'static [u128; M] {
    static ROWS: std::sync::OnceLock<[u128; M]> = std::sync::OnceLock::new();
    ROWS.get_or_init(|| std::array::from_fn(gen_row))
}

/// Parity bit `k` depends on message bit `j` (both 0-based).
pub fn gen_bit(k: usize, j: usize) -> bool {
    gen_rows()[k] >> (K - 1 - j) & 1 != 0
}

/// Encode 91 bits (message + CRC) into a codeword.
pub fn encode(a91: u128) -> Bits {
    let mut c = [0u64; 3];
    for j in 0..K {
        set(&mut c, j, a91 >> (K - 1 - j) & 1 != 0);
    }
    for (k, row) in gen_rows().iter().enumerate() {
        set(&mut c, K + k, (row & a91).count_ones() & 1 != 0);
    }
    c
}

/// The 91 message bits of a codeword.
pub fn message(c: &Bits) -> u128 {
    // bit 0 is the first sent, the top one of the 91
    (c[0].reverse_bits() as u128) << (K - 64) | (c[1].reverse_bits() >> (128 - K)) as u128
}

/// Number of failed parity checks.
pub fn check(c: &Bits) -> usize {
    (0..M)
        .filter(|&m| {
            let mut x = false;
            for &n in &NM[m][..NUM_ROWS[m] as usize] {
                x ^= get(c, n as usize - 1);
            }
            x
        })
        .count()
}

/// Scale of the min-sum check messages. Min-sum overstates them; 0.8
/// decodes the corpus as sum-product did (doc/m4-skimmers.md §3.3) at
/// half the A9's time (no tanh, atanh or divisions).
const ALPHA: f32 = 0.8;

/// A code for the belief propagation decoder ([`Lanes`]).
pub struct Bp {
    /// Each check's bits (0-based) and, for each, which of the bit's
    /// three checks it is; and how many bits it has.
    nm: Vec<[(u8, u8); 7]>,
    rows: Vec<u8>,
}

impl Default for Bp {
    /// FT8's and FT4's (174,91) code.
    fn default() -> Self {
        let checks: Vec<Vec<u8>> = (0..M)
            .map(|m| {
                NM[m][..NUM_ROWS[m] as usize]
                    .iter()
                    .map(|&n| n - 1)
                    .collect()
            })
            .collect();
        let mn: Vec<[u8; 3]> = MN.iter().map(|r| r.map(|x| x - 1)).collect();
        Bp::new(&checks, &mn)
    }
}

impl Bp {
    /// A code given as each check's bits and each bit's three checks (all
    /// 0-based; the order of a bit's checks is the order its messages
    /// are summed in).
    pub fn new<C: AsRef<[u8]>>(checks: &[C], mn: &[[u8; 3]]) -> Self {
        let mut nm = vec![[(0u8, 0u8); 7]; checks.len()];
        let mut rows = vec![0u8; checks.len()];
        for (m, c) in checks.iter().enumerate() {
            let c = c.as_ref();
            rows[m] = c.len() as u8;
            for (i, &n) in c.iter().enumerate() {
                let k = mn[n as usize]
                    .iter()
                    .position(|&x| x as usize == m)
                    .unwrap();
                nm[m][i] = (n, k as u8);
            }
        }
        Bp { nm, rows }
    }

    /// JS8's (174,87) code: the 87 parity bits first, then the message.
    pub fn js8() -> Self {
        let checks = &crate::js8code::CHECKS;
        let mut mn = vec![[0u8; 3]; N];
        let mut have = vec![0usize; N];
        for (m, c) in checks.iter().enumerate() {
            for &n in c.iter() {
                mn[n as usize][have[n as usize]] = m as u8;
                have[n as usize] += 1;
            }
        }
        Bp::new(checks, &mn)
    }

    /// Checks `c` fails.
    pub fn errors(&self, c: &Bits) -> usize {
        self.nm
            .iter()
            .zip(&self.rows)
            .filter(|(r, w)| {
                r[..**w as usize]
                    .iter()
                    .fold(false, |x, &(n, _)| x ^ get(c, n as usize))
            })
            .count()
    }
}

/// Result of a decoding attempt.
pub struct Decoded {
    pub codeword: Bits,
    /// Parity checks failed by the best hard decision (0: a codeword).
    pub errors: usize,
    pub iterations: usize,
}

/// The decoder one soft-bit set at a time, in plain steps: for tools, and
/// what [`Lanes`] is tested against.
impl Bp {
    /// Decode `llr` with up to `max_iter` iterations. The result is a
    /// codeword when `errors == 0`. As in WSJT-X, it gives up when the
    /// failed checks haven't decreased for 5 iterations, after 10 and
    /// with more than 15 failing: such a candidate rarely converges.
    pub fn decode(&self, llr: &[f32; N], max_iter: usize) -> Decoded {
        let mut tov = [[0f32; 3]; N];
        let checks = self.rows.len();
        let mut best = Decoded {
            codeword: [0; 3],
            errors: checks,
            iterations: 0,
        };
        let mut zn = *llr;
        let (mut last, mut stalled) = (checks, 0);
        for iter in 0..=max_iter {
            let mut c = [0u64; 3];
            for (n, &z) in zn.iter().enumerate() {
                // z > 0, on the bits (-0 and below are not)
                set(&mut c, n, (z.to_bits() as i32) > 0);
            }
            let errors = self.errors(&c);
            stalled = if errors < last { 0 } else { stalled + 1 };
            last = errors;
            if errors < best.errors {
                best = Decoded {
                    codeword: c,
                    errors,
                    iterations: iter,
                };
                if errors == 0 {
                    break;
                }
            }
            if iter == max_iter || (stalled >= 5 && iter >= 10 && errors > 15) {
                break;
            }
            // Each check tells each of its bits what the others say: the
            // smallest of their magnitudes, and the sign that makes the
            // check hold. LLRs are ln(P1 / P0), so an even number of ones
            // is the product of the others' signs times (-1)^(w - 1).
            for m in 0..checks {
                let w = self.rows[m];
                let w = w as usize;
                // Bits to the check: everything a bit knows except what
                // this check told it.
                // Compares on the bits (the A9's VFP compares are slow):
                // magnitudes are non-negative, so they order as integers;
                // t < 0 is the sign bit set and t not -0.
                let mut neg = [false; 7];
                let mut sign = if w % 2 == 1 { -1.0f32 } else { 1.0 };
                let (mut min1, mut min2, mut imin) = (f32::MAX.to_bits(), f32::MAX.to_bits(), 0);
                for (i, ng) in neg[..w].iter_mut().enumerate() {
                    let (n, k) = self.nm[m][i];
                    let t = (zn[n as usize] - tov[n as usize][k as usize]).to_bits();
                    *ng = (t as i32) < 0 && t << 1 != 0;
                    if *ng {
                        sign = -sign;
                    }
                    let a = t & 0x7fff_ffff;
                    if a < min1 {
                        (min2, min1, imin) = (min1, a, i);
                    } else if a < min2 {
                        min2 = a;
                    }
                }
                let (min1, min2) = (f32::from_bits(min1), f32::from_bits(min2));
                for (i, &ng) in neg[..w].iter().enumerate() {
                    let (n, k) = self.nm[m][i];
                    let mag = if i == imin { min2 } else { min1 };
                    let s = if ng { -sign } else { sign };
                    tov[n as usize][k as usize] = ALPHA * s * mag;
                }
            }
            for n in 0..N {
                zn[n] = llr[n] + tov[n].iter().sum::<f32>();
            }
        }
        best
    }
}

/// Lanes of [`Lanes`]: soft-bit sets decoded at once.
pub const LANES: usize = 4;

/// The same decoder for up to four soft-bit sets of a candidate at once:
/// most candidates fail with all of them, and four take about the time of
/// one (NEON on 32-bit ARM). Each lane's iterations are [`Bp::decode`]'s.
pub struct Lanes {
    checks: Vec<Check>,
    zn: Box<[[f32; LANES]; N]>,
    tov: Box<[[[f32; LANES]; 3]; N]>,
}

/// A check for the inner loop: how many bits it has, and where each one's
/// `zn` and its message from this check are (in lane sets).
#[repr(C)]
struct Check {
    bits: u32,
    /// The sign when all its messages are positive (as float bits).
    sign: u32,
    at: [[u16; 2]; 7],
}

impl Lanes {
    pub fn new(bp: &Bp) -> Self {
        let checks = bp
            .nm
            .iter()
            .zip(&bp.rows)
            .map(|(r, &w)| Check {
                bits: w as u32,
                sign: if w % 2 == 1 { 1 << 31 } else { 0 },
                at: r.map(|(n, k)| [n as u16, n as u16 * 3 + k as u16]),
            })
            .collect();
        Lanes {
            checks,
            zn: Box::new([[0.0; LANES]; N]),
            tov: Box::new([[[0.0; LANES]; 3]; N]),
        }
    }

    /// Decode each of `llr` with up to `max_iter` iterations. `accept` sees
    /// the codewords found, in the order of `llr`; true ends the decoding.
    /// Whether it did.
    pub fn decode(
        &mut self,
        llr: &[[f32; N]],
        max_iter: usize,
        mut accept: impl FnMut(usize, &Bits) -> bool,
    ) -> bool {
        #[derive(Clone, Copy)]
        enum State {
            Going,
            Failed,
            Found(Bits),
        }
        let sets = llr.len();
        assert!((1..=LANES).contains(&sets));
        // (a lane without a set runs along on the last one's)
        let llr: [&[f32; N]; LANES] = std::array::from_fn(|l| &llr[l.min(sets - 1)]);
        for (n, z) in self.zn.iter_mut().enumerate() {
            *z = llr.map(|l| l[n]);
        }
        let llr = *self.zn;
        self.tov.as_flattened_mut().fill([0.0; LANES]);
        let checks = self.checks.len();
        let mut state = [State::Going; LANES];
        let (mut last, mut stalled) = ([checks; LANES], [0; LANES]);
        let mut next = 0;
        for iter in 0..=max_iter {
            // the checks `zn` fails, and the messages for the next one
            let errors = self.checks_to_bits();
            for l in next..sets {
                if !matches!(state[l], State::Going) {
                    continue;
                }
                let e = errors[l] as usize;
                stalled[l] = if e < last[l] { 0 } else { stalled[l] + 1 };
                last[l] = e;
                if e == 0 {
                    state[l] = State::Found(self.codeword(l));
                } else if iter == max_iter || (stalled[l] >= 5 && iter >= 10 && e > 15) {
                    state[l] = State::Failed;
                }
            }
            while next < sets {
                match state[next] {
                    State::Going => break,
                    State::Failed => {}
                    State::Found(c) => {
                        if accept(next, &c) {
                            return true;
                        }
                    }
                }
                next += 1;
            }
            if next == sets {
                break;
            }
            self.gather(&llr);
        }
        false
    }

    /// Lane `l`'s hard decisions.
    fn codeword(&self, l: usize) -> Bits {
        let mut c = [0u64; 3];
        for (n, z) in self.zn.iter().enumerate() {
            set(&mut c, n, z[l] > 0.0);
        }
        c
    }

    /// Each check tells its bits what the others say (see `Bp::decode`).
    /// Returns how many checks each lane's `zn` failed.
    fn checks_to_bits(&mut self) -> [u32; LANES] {
        #[cfg(target_arch = "arm")]
        // SAFETY: `at` indexes `zn` (N) and `tov` (3 N) by construction;
        // 2 to 7 bits a check
        unsafe {
            neon::checks_to_bits(
                self.checks.as_ptr(),
                self.checks.len(),
                self.zn.as_ptr(),
                self.tov.as_mut_ptr().cast(),
            )
        }
        #[cfg(not(target_arch = "arm"))]
        {
            const TOP: u32 = 1 << 31;
            let tov = self.tov.as_flattened_mut();
            let mut errors = [0u32; LANES];
            for c in &self.checks {
                let at = &c.at[..c.bits as usize];
                let mut t = [[0u32; LANES]; 7];
                let mut sign = [c.sign; LANES];
                let mut parity = [0u32; LANES];
                let (mut min1, mut min2) = ([f32::MAX; LANES], [f32::MAX; LANES]);
                for (t, &[n, k]) in t.iter_mut().zip(at) {
                    let (z, m) = (&self.zn[n as usize], &tov[k as usize]);
                    for l in 0..LANES {
                        parity[l] ^= (z[l] > 0.0) as u32;
                        let v = z[l] - m[l];
                        let a = v.abs();
                        // (no sign for -0)
                        let s = if v < 0.0 { TOP } else { 0 };
                        sign[l] ^= s;
                        t[l] = a.to_bits() | s;
                        min2[l] = min2[l].min(min1[l].max(a));
                        min1[l] = min1[l].min(a);
                    }
                }
                for (t, &[_, k]) in t.iter().zip(at) {
                    let m = &mut tov[k as usize];
                    for l in 0..LANES {
                        let mag = if t[l] & !TOP == min1[l].to_bits() {
                            min2[l]
                        } else {
                            min1[l]
                        };
                        m[l] = f32::from_bits((mag * ALPHA).to_bits() ^ sign[l] ^ (t[l] & TOP));
                    }
                }
                for l in 0..LANES {
                    errors[l] += parity[l];
                }
            }
            errors
        }
    }

    /// `zn` = the soft bits plus what their checks say.
    fn gather(&mut self, llr: &[[f32; LANES]; N]) {
        #[cfg(target_arch = "arm")]
        // SAFETY: N lane sets in llr and zn, 3 N in tov; N is even
        unsafe {
            neon::sums(
                llr.as_ptr(),
                self.tov.as_ptr().cast(),
                self.zn.as_mut_ptr(),
                N / 2,
            );
        }
        #[cfg(not(target_arch = "arm"))]
        for ((z, l), t) in self.zn.iter_mut().zip(llr).zip(self.tov.iter()) {
            for i in 0..LANES {
                z[i] = l[i] + (t[0][i] + t[1][i] + t[2][i]);
            }
        }
    }
}

/// The inner loops for four lanes, in inline assembly as `web888-fft`'s.
#[cfg(target_arch = "arm")]
mod neon {
    use super::{ALPHA, Check, LANES};
    use std::arch::asm;

    /// # Safety
    /// `n` checks (> 0) of 2 to 7 bits, their indices within `zn` and
    /// `tov`.
    pub unsafe fn checks_to_bits(
        checks: *const Check,
        n: usize,
        zn: *const [f32; LANES],
        tov: *mut [f32; LANES],
    ) -> [u32; LANES] {
        // each bit's |t| with its sign on top; at the end the errors
        let mut t = [[0u32; LANES]; 7];
        unsafe {
            asm!(
                ".fpu neon",
                "vpush {{d16-d31}}",
                "vmov.i32 q15, #0",          // errors
                "vmov.i32 q14, #0x80000000", // the sign bit
                "vdup.32 q13, {a}",          // ALPHA
                "2:",
                "ldr {i}, [{c}], #4",        // bits
                "ldr {a}, [{c}], #4",
                "vdup.32 q12, {a}",          // sign
                "vmov.i32 q11, #0",          // parity
                "vmvn.i32 q10, #0x80000000", // min1: large (as an integer)
                "vmvn.i32 q9, #0x80000000",  // min2
                "mov {p}, {c}",
                "mov {j}, {i}",
                "3:",
                "ldrh {a}, [{p}], #2",
                "ldrh {b}, [{p}], #2",
                "add {a}, {zn}, {a}, lsl #4",
                "add {b}, {tov}, {b}, lsl #4",
                "vld1.32 {{d0-d1}}, [{a}]",  // z
                "vld1.32 {{d2-d3}}, [{b}]",  // the check's last message
                "vcgt.f32 q2, q0, #0",
                "vsub.f32 q1, q0, q1",
                "veor q11, q11, q2",
                "vabs.f32 q3, q1",
                "vclt.f32 q4, q1, #0",
                "vand q4, q4, q14",
                "vmax.u32 q5, q10, q3",
                "veor q12, q12, q4",
                "vmin.u32 q10, q10, q3",
                "vorr q3, q3, q4",
                "vmin.u32 q9, q9, q5",
                "subs {j}, {j}, #1",
                "vst1.32 {{d6-d7}}, [{t}]!",
                "bne 3b",
                "sub {t}, {t}, {i}, lsl #4",
                "vsub.i32 q15, q15, q11",    // a true mask is -1
                "vmul.f32 q6, q10, q13",
                "vmul.f32 q7, q9, q13",
                "mov {p}, {c}",
                "mov {j}, {i}",
                "4:",
                "vld1.32 {{d0-d1}}, [{t}]!",
                "ldrh {b}, [{p}, #2]",
                "vbic q1, q0, q14",
                "vand q0, q0, q14",
                "vceq.i32 q1, q1, q10",
                "veor q0, q0, q12",
                "vbsl q1, q7, q6",
                "add {b}, {tov}, {b}, lsl #4",
                "veor q0, q0, q1",
                "add {p}, {p}, #4",
                "subs {j}, {j}, #1",
                "vst1.32 {{d0-d1}}, [{b}]",
                "bne 4b",
                "sub {t}, {t}, {i}, lsl #4",
                "add {c}, {c}, #28",
                "subs {n}, {n}, #1",
                "bne 2b",
                "vst1.32 {{d30-d31}}, [{t}]",
                "vpop {{d16-d31}}",
                c = inout(reg) checks => _,
                n = inout(reg) n => _,
                zn = in(reg) zn,
                tov = in(reg) tov,
                t = inout(reg) t.as_mut_ptr() => _,
                a = inout(reg) ALPHA.to_bits() => _,
                b = out(reg) _,
                i = out(reg) _,
                j = out(reg) _,
                p = out(reg) _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d12") _, out("d13") _, out("d14") _, out("d15") _,
            );
        }
        t[0]
    }

    /// z = l + (t[0] + t[1] + t[2]) for `c` pairs of bits.
    ///
    /// # Safety
    /// 2 c lane sets in l and z, 6 c in t, c > 0.
    pub unsafe fn sums(
        l: *const [f32; LANES],
        t: *const [f32; LANES],
        z: *mut [f32; LANES],
        c: usize,
    ) {
        unsafe {
            asm!(
                ".fpu neon",
                "2:",
                "vld1.32 {{d4-d7}}, [{t}]!",
                "vld1.32 {{d8-d11}}, [{t}]!",
                "vld1.32 {{d12-d15}}, [{t}]!",
                "vadd.f32 q2, q2, q3",
                "vadd.f32 q5, q5, q6",
                "vld1.32 {{d0-d3}}, [{l}]!",
                "vadd.f32 q2, q2, q4",
                "vadd.f32 q5, q5, q7",
                "vadd.f32 q0, q0, q2",
                "vadd.f32 q1, q1, q5",
                "vst1.32 {{d0-d3}}, [{z}]!",
                "subs {c}, {c}, #1",
                "bne 2b",
                l = inout(reg) l => _,
                t = inout(reg) t => _,
                z = inout(reg) z => _,
                c = inout(reg) c => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d12") _, out("d13") _, out("d14") _, out("d15") _,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc;

    fn llr_of(c: &Bits, a: f32) -> [f32; N] {
        std::array::from_fn(|i| if get(c, i) { a } else { -a })
    }

    #[test]
    fn codewords_pass_every_check() {
        for seed in 0..50u128 {
            let m =
                (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C834)) & ((1 << 77) - 1);
            let c = encode(crc::with_crc(m));
            assert_eq!(check(&c), 0);
            assert_eq!(crc::check(message(&c)), Some(m));
        }
    }

    #[test]
    fn matches_ft8code_parity() {
        // ft8code "CQ K1ABC FN42": 77 message bits, CRC, 83 parity bits
        let m = u128::from_str_radix(
            "00000000000000000000000000100000010011011110111100011010100010100001100110001",
            2,
        )
        .unwrap();
        let c = encode(crc::with_crc(m));
        let parity: String = (K..N).map(|i| if get(&c, i) { '1' } else { '0' }).collect();
        assert_eq!(
            parity,
            "10101000001001000110111100001111000000111010010110111110100110100100001010010100110"
        );
    }

    #[test]
    fn bp_corrects_errors() {
        let m = 0x1234_5678_9abc_def0_1234u128 & ((1 << 77) - 1);
        let c = encode(crc::with_crc(m));
        let mut llr = llr_of(&c, 4.0);
        // 20 weak wrong bits
        for i in (0..N).step_by(9) {
            llr[i] = -llr[i] * 0.3;
        }
        let d = Bp::default().decode(&llr, 30);
        assert_eq!(d.errors, 0);
        assert_eq!(d.codeword, c);
    }

    /// Every lane does what `Bp::decode` does with its soft bits.
    #[test]
    fn lanes_decode_as_one_at_a_time() {
        let mut seed = 99u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f32 / (1u64 << 53) as f32
        };
        for (bp, js8) in [(Bp::default(), false), (Bp::js8(), true)] {
            let mut lanes = Lanes::new(&bp);
            let (mut found, mut failed) = (0, 0);
            for trial in 0..120 {
                let c = if js8 {
                    [0; 3]
                } else {
                    encode(crc::with_crc(
                        (trial * 0x1F35_A7C3_9E21_B44D_0123) & ((1 << 77) - 1),
                    ))
                };
                // from hopeless to easy
                let sets: Vec<[f32; N]> = (0..1 + trial as usize % LANES)
                    .map(|_| {
                        let good = 0.1 + 0.8 * rnd();
                        std::array::from_fn(|i| {
                            let s = if get(&c, i) { 1.0 } else { -1.0 };
                            s * (2.0 * rnd() - 1.0 + good) * 5.0
                        })
                    })
                    .collect();
                let want: Vec<(usize, Bits)> = sets
                    .iter()
                    .map(|l| bp.decode(l, 30))
                    .enumerate()
                    .filter(|(_, d)| d.errors == 0)
                    .map(|(k, d)| (k, d.codeword))
                    .collect();
                let mut got = vec![];
                assert!(!lanes.decode(&sets, 30, |k, c| {
                    got.push((k, *c));
                    false
                }));
                assert_eq!(got, want, "trial {trial}");
                found += want.len();
                failed += sets.len() - want.len();
                // stops at the first taken
                let mut seen = 0;
                let any = lanes.decode(&sets, 30, |_, _| {
                    seen += 1;
                    true
                });
                assert_eq!((any, seen), (!want.is_empty(), want.len().min(1)));
            }
            assert!(found > 50 && failed > 50, "{found} {failed}");
        }
    }
}
