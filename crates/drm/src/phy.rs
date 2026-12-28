// SPDX-License-Identifier: GPL-3.0-or-later
//! The signal's structure (ETSI ES 201 980 clause 8): robustness modes A to
//! D, the carriers, and what each cell of a frame carries.

use num_complex::Complex32 as C32;
use std::f32::consts::{FRAC_1_SQRT_2, TAU};

/// Samples a second, complex, 0 Hz at the station's frequency.
pub const FS: f32 = 24_000.0;
/// Samples of a transmission frame (400 ms) in every mode.
pub const FRAME: usize = 9600;
/// FAC cells a frame.
pub const FAC_CELLS: usize = 65;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    A,
    B,
    C,
    D,
}

/// Table 58, 60 and clauses 8.4.4.3.2 to 5: the gain references.
struct Gain {
    x: i32,
    y: i32,
    k0: i32,
    q: i32,
    w: &'static [&'static [i32]],
    z: &'static [&'static [i32]],
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::A, Mode::B, Mode::C, Mode::D];

    pub fn name(self) -> char {
        ['A', 'B', 'C', 'D'][self as usize]
    }
    /// Samples of a symbol's useful part (Tu).
    pub fn useful(self) -> usize {
        [576, 512, 352, 224][self as usize]
    }
    /// Samples of the guard interval (Tg).
    pub fn guard(self) -> usize {
        [64, 128, 128, 176][self as usize]
    }
    pub fn symbol(self) -> usize {
        self.useful() + self.guard()
    }
    /// Symbols a frame.
    pub fn symbols(self) -> usize {
        [15, 15, 20, 24][self as usize]
    }
    /// Symbols of the SDC at a super frame's start.
    pub fn sdc_symbols(self) -> usize {
        [2, 2, 3, 3][self as usize]
    }
    /// Hz between carriers.
    pub fn spacing(self) -> f32 {
        FS / self.useful() as f32
    }
    /// Table 49. None: not defined, or wider than the samples (18 and
    /// 20 kHz).
    pub fn carriers(self, occupancy: u8) -> Option<(i32, i32)> {
        Some(match (self, occupancy) {
            (Mode::A, 0) => (2, 102),
            (Mode::A, 1) => (2, 114),
            (Mode::A, 2) => (-102, 102),
            (Mode::A, 3) => (-114, 114),
            (Mode::B, 0) => (1, 91),
            (Mode::B, 1) => (1, 103),
            (Mode::B, 2) => (-91, 91),
            (Mode::B, 3) => (-103, 103),
            (Mode::C, 3) => (-69, 69),
            (Mode::D, 3) => (-44, 44),
            _ => return None,
        })
    }
    /// The widest that fits the samples.
    pub fn widest(self) -> i32 {
        self.carriers(3).unwrap().1
    }
    fn unused(self, k: i32) -> bool {
        match self {
            Mode::A => k.abs() <= 1,
            _ => k == 0,
        }
    }
    /// The gain references' comb: every x-th carrier from k0, each of them
    /// again after y symbols.
    pub fn comb(self) -> (i32, i32, i32) {
        let g = self.gain();
        (g.x, g.y, g.k0)
    }
    /// QAM cells of an SDC block (table 25).
    pub fn sdc_cells(self, occupancy: u8) -> usize {
        match self {
            Mode::A => [167, 190, 359, 405][occupancy as usize],
            Mode::B => [130, 150, 282, 322][occupancy as usize],
            Mode::C => 288,
            Mode::D => 152,
        }
    }
    /// MSC cells of a multiplex frame (tables 41 to 44).
    pub fn mux_cells(self, occupancy: u8) -> usize {
        match self {
            Mode::A => [1259, 1422, 2632, 2959][occupancy as usize],
            Mode::B => [966, 1110, 2051, 2337][occupancy as usize],
            Mode::C => 1844,
            Mode::D => 1226,
        }
    }

    /// Table 51 and 52: carrier and phase of the frequency references.
    pub fn frequency_refs(self) -> [(i32, i32); 3] {
        match self {
            Mode::A => [(18, 205), (54, 836), (72, 215)],
            Mode::B => [(16, 331), (48, 651), (64, 555)],
            Mode::C => [(11, 214), (33, 392), (44, 242)],
            Mode::D => [(7, 788), (21, 1014), (28, 332)],
        }
    }

    /// Tables 53 to 56: carrier and phase of the time references, in a
    /// frame's first symbol.
    pub fn time_refs(self) -> &'static [(i32, i32)] {
        match self {
            Mode::A => &[
                (17, 973),
                (18, 205),
                (19, 717),
                (21, 264),
                (28, 357),
                (29, 357),
                (32, 952),
                (33, 440),
                (39, 856),
                (40, 88),
                (41, 88),
                (53, 68),
                (54, 836),
                (55, 836),
                (56, 836),
                (60, 1008),
                (61, 1008),
                (63, 752),
                (71, 215),
                (72, 215),
                (73, 727),
            ],
            Mode::B => &[
                (14, 304),
                (16, 331),
                (18, 108),
                (20, 620),
                (24, 192),
                (26, 704),
                (32, 44),
                (36, 432),
                (42, 588),
                (44, 844),
                (48, 651),
                (49, 651),
                (50, 651),
                (54, 460),
                (56, 460),
                (62, 944),
                (64, 555),
                (66, 940),
                (68, 428),
            ],
            Mode::C => &[
                (8, 722),
                (10, 466),
                (11, 214),
                (12, 214),
                (14, 479),
                (16, 516),
                (18, 260),
                (22, 577),
                (24, 662),
                (28, 3),
                (30, 771),
                (32, 392),
                (33, 392),
                (36, 37),
                (38, 37),
                (42, 474),
                (44, 242),
                (45, 242),
                (46, 754),
            ],
            Mode::D => &[
                (5, 636),
                (6, 124),
                (7, 788),
                (8, 788),
                (9, 200),
                (11, 688),
                (12, 152),
                (14, 920),
                (15, 920),
                (17, 644),
                (18, 388),
                (20, 652),
                (21, 1014),
                (23, 176),
                (24, 176),
                (26, 752),
                (27, 496),
                (28, 332),
                (29, 432),
                (30, 964),
                (32, 452),
            ],
        }
    }

    fn gain(self) -> Gain {
        match self {
            Mode::A => Gain {
                x: 4,
                y: 5,
                k0: 2,
                q: 36,
                w: &[
                    &[228, 341, 455],
                    &[455, 569, 683],
                    &[683, 796, 910],
                    &[910, 0, 114],
                    &[114, 228, 341],
                ],
                z: &[
                    &[0, 81, 248],
                    &[18, 106, 106],
                    &[122, 116, 31],
                    &[129, 129, 39],
                    &[33, 32, 111],
                ],
            },
            Mode::B => Gain {
                x: 2,
                y: 3,
                k0: 1,
                q: 12,
                w: &[
                    &[512, 0, 512, 0, 512],
                    &[0, 512, 0, 512, 0],
                    &[512, 0, 512, 0, 512],
                ],
                z: &[
                    &[0, 57, 164, 64, 12],
                    &[168, 255, 161, 106, 118],
                    &[25, 232, 132, 233, 38],
                ],
            },
            Mode::C => Gain {
                x: 2,
                y: 2,
                k0: 1,
                q: 12,
                w: &[
                    &[465, 372, 279, 186, 93, 0, 931, 838, 745, 652],
                    &[931, 838, 745, 652, 559, 465, 372, 279, 186, 93],
                ],
                z: &[
                    &[0, 76, 29, 76, 9, 190, 161, 248, 33, 108],
                    &[179, 178, 83, 253, 127, 105, 101, 198, 250, 145],
                ],
            },
            Mode::D => Gain {
                x: 1,
                y: 3,
                k0: 1,
                q: 14,
                w: &[
                    &[366, 439, 512, 585, 658, 731, 805, 878],
                    &[731, 805, 878, 951, 0, 73, 146, 219],
                    &[73, 146, 219, 293, 366, 439, 512, 585],
                ],
                z: &[
                    &[0, 240, 17, 60, 220, 38, 151, 101],
                    &[110, 7, 78, 82, 175, 150, 106, 25],
                    &[165, 7, 252, 124, 253, 177, 197, 142],
                ],
            },
        }
    }

    /// The gain reference in symbol `s` of a frame on carrier `k`: its
    /// phase in 1024ths of a cycle.
    fn gain_ref(self, s: usize, k: i32) -> Option<i32> {
        let g = self.gain();
        let (n, m) = (s as i32 % g.y, s as i32 / g.y);
        let d = k - g.k0 - n * g.x;
        if d.rem_euclid(g.x * g.y) != 0 {
            return None;
        }
        let p = d.div_euclid(g.x * g.y);
        let (n, m) = (n as usize, m as usize);
        Some((4 * g.z[n][m] + p * g.w[n][m] + p * p * (1 + s as i32) * g.q).rem_euclid(1024))
    }

    /// Tables 62 to 65: the FAC's carriers, symbol by symbol.
    fn fac(self) -> &'static [&'static [i32]] {
        match self {
            Mode::A => &[
                &[],
                &[],
                &[26, 46, 66, 86],
                &[10, 30, 50, 70, 90],
                &[14, 22, 34, 62, 74, 94],
                &[26, 38, 58, 66, 78],
                &[22, 30, 42, 62, 70, 82],
                &[26, 34, 46, 66, 74, 86],
                &[10, 30, 38, 50, 58, 70, 78, 90],
                &[14, 22, 34, 42, 62, 74, 82, 94],
                &[26, 38, 46, 66, 86],
                &[10, 30, 50, 70, 90],
                &[14, 34, 74, 94],
                &[38, 58, 78],
                &[],
            ],
            Mode::B => &[
                &[],
                &[],
                &[13, 25, 43, 55, 67],
                &[15, 27, 45, 57, 69],
                &[17, 29, 47, 59, 71],
                &[19, 31, 49, 61, 73],
                &[9, 21, 33, 51, 63, 75],
                &[11, 23, 35, 53, 65, 77],
                &[13, 25, 37, 55, 67, 79],
                &[15, 27, 39, 57, 69, 81],
                &[17, 29, 41, 59, 71, 83],
                &[19, 31, 43, 61, 73],
                &[21, 33, 45, 63, 75],
                &[23, 35, 47, 65, 77],
                &[],
            ],
            Mode::C => &[
                &[],
                &[],
                &[],
                &[9, 21, 45, 57],
                &[23, 35, 47],
                &[13, 25, 37, 49],
                &[15, 27, 39, 51],
                &[5, 17, 29, 41, 53],
                &[7, 19, 31, 43, 55],
                &[9, 21, 45, 57],
                &[23, 35, 47],
                &[13, 25, 37, 49],
                &[15, 27, 39, 51],
                &[5, 17, 29, 41, 53],
                &[7, 19, 31, 43, 55],
                &[9, 21, 45, 57],
                &[23, 35, 47],
                &[13, 25, 37, 49],
                &[15, 27, 39, 51],
                &[],
            ],
            Mode::D => &[
                &[],
                &[],
                &[],
                &[9, 18, 27],
                &[10, 19],
                &[11, 20, 29],
                &[12, 30],
                &[13, 22, 31],
                &[5, 14, 23, 32],
                &[6, 15, 24, 33],
                &[16, 25, 34],
                &[8, 17, 26, 35],
                &[9, 18, 27, 36],
                &[10, 19, 37],
                &[11, 20, 29],
                &[12, 30],
                &[13, 22, 31],
                &[5, 14, 23, 32],
                &[6, 15, 24, 33],
                &[16, 25, 34],
                &[8, 17, 26, 35],
                &[9, 18, 27, 36],
                &[10, 19, 37],
                &[],
            ],
        }
    }
}

/// What a cell carries.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cell {
    /// Outside the signal.
    None,
    /// A known value.
    Pilot(C32),
    Fac,
    /// The MSC's, or the SDC's in a super frame's first symbols.
    Data,
}

/// A frame's cells for a mode and spectrum occupancy.
pub struct Grid {
    pub mode: Mode,
    pub kmin: i32,
    pub kmax: i32,
    /// Symbol by symbol, kmin..=kmax.
    pub cells: Vec<Vec<Cell>>,
}

impl Grid {
    pub fn new(mode: Mode, occupancy: u8) -> Option<Self> {
        let (kmin, kmax) = mode.carriers(occupancy)?;
        Some(Self::build(mode, kmin, kmax, true))
    }

    /// The part common to every occupancy, for when it isn't known yet.
    pub fn probe(mode: Mode) -> Self {
        let kmax = match mode {
            Mode::A => 94,
            Mode::B => 87,
            Mode::C => 65,
            Mode::D => 42,
        };
        Self::build(mode, mode.comb().2, kmax, false)
    }

    fn build(mode: Mode, kmin: i32, kmax: i32, edges: bool) -> Self {
        // the two outermost gain references of each edge are twice as strong
        let x = mode.comb().0;
        let boosted = |k: i32| edges && (k <= kmin + x || k >= kmax - x);
        let cells = (0..mode.symbols())
            .map(|s| {
                (kmin..=kmax)
                    .map(|k| {
                        if mode.unused(k) {
                            return Cell::None;
                        }
                        let tone = mode.frequency_refs().into_iter().find(|r| r.0 == k);
                        let time = mode.time_refs().iter().find(|r| s == 0 && r.0 == k);
                        let gain = mode.gain_ref(s, k);
                        let amp = if gain.is_some() && boosted(k) {
                            2.0
                        } else {
                            2f32.sqrt()
                        };
                        let phase = if let Some(r) = tone {
                            // tones 7 and 21 of mode D have an odd number of
                            // half cycles a symbol
                            let odd = mode == Mode::D && k != 28 && s % 2 == 1;
                            Some(r.1 + if odd { 512 } else { 0 })
                        } else {
                            time.map(|r| r.1).or(gain)
                        };
                        match phase {
                            Some(p) => Cell::Pilot(C32::from_polar(amp, TAU * p as f32 / 1024.0)),
                            None if mode.fac()[s].contains(&k) => Cell::Fac,
                            None => Cell::Data,
                        }
                    })
                    .collect()
            })
            .collect();
        Self {
            mode,
            kmin,
            kmax,
            cells,
        }
    }

    pub fn at(&self, s: usize, k: i32) -> Cell {
        if k < self.kmin || k > self.kmax {
            return Cell::None;
        }
        self.cells[s][(k - self.kmin) as usize]
    }

    /// The carriers that have gain references in some symbols.
    pub fn comb(&self) -> impl Iterator<Item = i32> + '_ {
        let (x, _, k0) = self.mode.comb();
        (self.kmin..=self.kmax)
            .filter(move |k| (k - k0).rem_euclid(x) == 0 && !self.mode.unused(*k))
    }
}

/// The dummy cells' values are of no interest to a receiver; the
/// transmitter of the tests sends this.
pub const DUMMY: C32 = C32::new(FRAC_1_SQRT_2, FRAC_1_SQRT_2);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_add_up() {
        for mode in Mode::ALL {
            for occ in 0..4u8 {
                let Some(g) = Grid::new(mode, occ) else {
                    continue;
                };
                let count = |f: &dyn Fn(usize, Cell) -> bool| -> usize {
                    g.cells
                        .iter()
                        .enumerate()
                        .map(|(s, c)| c.iter().filter(|c| f(s, **c)).count())
                        .sum()
                };
                assert_eq!(count(&|_, c| c == Cell::Fac), FAC_CELLS);
                let n = mode.sdc_symbols();
                let sdc = count(&|s, c| s < n && c == Cell::Data);
                assert_eq!(sdc, mode.sdc_cells(occ), "{mode:?} {occ}");
                let data = 3 * count(&|_, c| c == Cell::Data) - sdc;
                let loss = data - 3 * mode.mux_cells(occ);
                assert!(loss < 3, "{mode:?} {occ}: {loss}");
            }
        }
    }

    #[test]
    fn edges_are_gain_references() {
        for mode in Mode::ALL {
            for occ in 0..4 {
                let Some(g) = Grid::new(mode, occ) else {
                    continue;
                };
                for k in [g.kmin, g.kmax] {
                    assert!(g.comb().any(|c| c == k), "{mode:?} {occ} {k}");
                }
            }
        }
    }
}
