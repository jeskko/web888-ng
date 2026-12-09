// SPDX-License-Identifier: GPL-3.0-or-later
//! Si5351 ADC clock (CLK0) programming, from the public datasheet / AN619.
//!
//! The stock FSBL programs CLK0 at boot. Re-programming it is opt-in
//! (`web888d serve --si5351-adc HZ`) and touches only PLLA, MultiSynth0 and
//! CLK0: the input source and crystal settings stay as the FSBL left them.
//! Board facts from web888-ng-hw `docs/server-fpga-interface.md`: I2C bus
//! 0, address 0x60, reference 24.576 MHz by default, CLK0 = ADC clock at
//! 8 mA.
//!
//! The EXT CLK connector (same doc, §9): CLK2 drives it (measured), and
//! the driver's `CLK_SET 0` puts the connector's signal (10 MHz) on the
//! chip's reference input in place of the board's 24.576 MHz oscillator.
//! CLK2 here runs from PLLB, which nothing else uses (CLK0 is always on
//! PLLA), so the output and its GPS trim never move the ADC clock.

use std::io;

pub const ADDR: u16 = 0x60;
pub const REF_HZ: f64 = 24_576_000.0;
const VCO_MIN: f64 = 600e6;
const VCO_MAX: f64 = 900e6;
const C_MAX: u32 = 1_048_575;

/// A divider a + b/c.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frac {
    pub a: u32,
    pub b: u32,
    pub c: u32,
}

impl Frac {
    pub fn value(&self) -> f64 {
        self.a as f64 + self.b as f64 / self.c as f64
    }

    /// AN619 parameters (P1, P2, P3).
    pub fn params(&self) -> (u32, u32, u32) {
        let f = (128 * self.b as u64 / self.c as u64) as u32;
        let p1 = 128 * self.a + f - 512;
        let p2 = 128 * self.b - self.c * f;
        (p1, p2, self.c)
    }

    /// Eight register bytes in the PLL / MultiSynth layout.
    /// `r_div_bits` goes into bits 6:4 of the third byte (MultiSynth only).
    pub fn regs(&self, r_div_bits: u8) -> [u8; 8] {
        let (p1, p2, p3) = self.params();
        [
            (p3 >> 8) as u8,
            p3 as u8,
            ((r_div_bits & 7) << 4) | ((p1 >> 16) & 3) as u8,
            (p1 >> 8) as u8,
            p1 as u8,
            (((p3 >> 16) & 0xf) << 4) as u8 | ((p2 >> 16) & 0xf) as u8,
            (p2 >> 8) as u8,
            p2 as u8,
        ]
    }
}

/// Best rational approximation b/c of `x` in [0, 1) with c <= C_MAX.
fn rational(x: f64) -> (u32, u32) {
    if x < 1e-12 {
        return (0, 1);
    }
    // continued fractions
    let (mut h0, mut h1, mut k0, mut k1) = (0u64, 1u64, 1u64, 0u64);
    let mut v = x;
    let mut best = (0u32, 1u32);
    for _ in 0..64 {
        let a = v.floor() as u64;
        let (h2, k2) = (a * h1 + h0, a * k1 + k0);
        if k2 > C_MAX as u64 {
            // the semiconvergent with the largest denominator allowed may
            // be nearer than the last convergent (1/C_MAX for a tiny x)
            let m = (C_MAX as u64 - k0) / k1;
            let (hs, ks) = (h0 + m * h1, k0 + m * k1);
            let err = |h: u64, k: u64| (h as f64 / k as f64 - x).abs();
            if m > 0 && err(hs, ks) < err(best.0 as u64, best.1 as u64) {
                best = (hs as u32, ks as u32);
            }
            break;
        }
        best = (h2 as u32, k2 as u32);
        (h0, h1, k0, k1) = (h1, h2, k1, k2);
        let f = v - a as f64;
        if f < 1e-12 {
            break;
        }
        v = 1.0 / f;
    }
    best
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    pub pll: Frac,
    pub ms: Frac,
    pub out_hz: f64,
}

/// Frequency plan for `f_out`: an even integer MultiSynth (lowest jitter)
/// with the PLL in range, preferring an integer PLL ratio.
pub fn plan(f_out: f64, f_ref: f64) -> Option<Plan> {
    let mut frac_plan = None;
    for d in (6..=1800).step_by(2) {
        let vco = f_out * d as f64;
        if vco < VCO_MIN {
            continue;
        }
        if vco > VCO_MAX {
            break;
        }
        let ratio = vco / f_ref;
        let a = ratio.floor() as u32;
        if !(15..=90).contains(&a) {
            continue;
        }
        let (b, c) = rational(ratio - a as f64);
        let pll = Frac { a, b, c };
        let ms = Frac { a: d, b: 0, c: 1 };
        let p = Plan {
            pll,
            ms,
            out_hz: f_ref * pll.value() / d as f64,
        };
        if b == 0 {
            return Some(p);
        }
        frac_plan.get_or_insert(p);
    }
    frac_plan
}

/// Register writes (address, value) for CLK0 = `p` from PLLA.
pub fn clk0_writes(p: &Plan) -> Vec<(u8, u8)> {
    let mut w = Vec::new();
    w.push((3, 0xff)); // disable all outputs while changing
    for (k, v) in p.pll.regs(0).iter().enumerate() {
        w.push((26 + k as u8, *v)); // PLLA (MSNA)
    }
    for (k, v) in p.ms.regs(0).iter().enumerate() {
        w.push((42 + k as u8, *v)); // MultiSynth0, R0 = 1
    }
    // CLK0: powered, integer mode, from PLLA, not inverted, MS0, 8 mA
    let int = (p.ms.b == 0 && p.ms.a.is_multiple_of(2)) as u8;
    w.push((16, (int << 6) | (0b11 << 2) | 0b11));
    w.push((177, 0x20)); // reset PLLA
    w.push((3, 0xfe)); // enable CLK0 only
    w
}

/// Write the plan over Linux i2c-dev (`/dev/i2c-0`).
pub fn program(bus: &str, p: &Plan) -> io::Result<()> {
    Bus::open(bus)?.write_all(&clk0_writes(p))
}

/// The external reference the connector takes (`CLK_SET 0`).
pub const EXT_REF_HZ: f64 = 10_000_000.0;
/// What CLK2 can make: PLLB / (6..1800) / (1..128).
pub const OUT_MIN_HZ: f64 = 2_700.0;
pub const OUT_MAX_HZ: f64 = 150_000_000.0;

/// A plan for an output with its R divider (a power of two, 1..=128).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutPlan {
    pub plan: Plan,
    /// log2 of the R divider (register bits 6:4).
    pub r_bits: u8,
    pub out_hz: f64,
}

/// A plan for `f_out` from `f_ref`, below ~333 kHz through the R divider.
pub fn plan_out(f_out: f64, f_ref: f64) -> Option<OutPlan> {
    if !(OUT_MIN_HZ..=OUT_MAX_HZ).contains(&f_out) {
        return None;
    }
    let mut r_bits = 0u8;
    while f_out * f64::from(1u32 << r_bits) * 1800.0 < VCO_MIN && r_bits < 7 {
        r_bits += 1;
    }
    let r = f64::from(1u32 << r_bits);
    let plan = plan(f_out * r, f_ref)?;
    Some(OutPlan {
        plan,
        r_bits,
        out_hz: plan.out_hz / r,
    })
}

/// The PLL for the same VCO from another reference (a corrected one):
/// the MultiSynth stays, only the PLL's feedback moves. Right by an
/// integer ratio (the ADC clock's PLL: 30 x 24.576 MHz) the nearest
/// fractions with c below 2^20 are a/1 and a + 1/c: a crystal within ~30
/// ppb of exact is trimmed to within [`RETRIM_WORST`]; further off, to
/// far below a ppb.
pub fn retrim(vco_hz: f64, f_ref: f64) -> Option<Frac> {
    let ratio = vco_hz / f_ref;
    let a = ratio.floor() as u32;
    if !(15..=90).contains(&a) {
        return None;
    }
    let (b, c) = rational(ratio - a as f64);
    if b == c {
        return (a < 90).then_some(Frac {
            a: a + 1,
            b: 0,
            c: 1,
        });
    }
    Some(Frac { a, b, c })
}

/// What a retrim may be off by (relative), right by an integer ratio of
/// 30: half of 1/c over 30.
pub const RETRIM_WORST: f64 = 0.5 / C_MAX as f64 / 30.0 * 1.001;

/// The ratio eight PLL / MultiSynth registers hold (AN619: a + b/c
/// from P1, P2, P3).
pub fn ratio_of(r: &[u8; 8]) -> Option<f64> {
    let p3 = ((r[5] as u32 >> 4) << 16) | ((r[0] as u32) << 8) | r[1] as u32;
    let p1 = ((r[2] as u32 & 3) << 16) | ((r[3] as u32) << 8) | r[4] as u32;
    let p2 = ((r[5] as u32 & 0xf) << 16) | ((r[6] as u32) << 8) | r[7] as u32;
    (p3 != 0).then(|| (p1 + 512) as f64 / 128.0 + p2 as f64 / (128.0 * p3 as f64))
}

/// PLLA's feedback (MSNA) registers.
pub const MSNA: u8 = 26;
/// MultiSynth0's registers.
pub const MS0: u8 = 42;
/// CLK0's control (integer mode, source, drive) and PLLA's: reg 22
/// bit 6 is FBA_INT, the PLL in integer mode (its fraction ignored).
pub const CLK0_CTRL: u8 = 16;
pub const PLLA_CTRL: u8 = 22;
pub const FB_INT: u8 = 0x40;

/// The output drive register bits for a current (mA): 2, 4, 6 or 8.
pub fn drive_bits(ma: u8) -> u8 {
    match ma {
        0..=2 => 0,
        3..=4 => 1,
        5..=6 => 2,
        _ => 3,
    }
}

/// PLLB's feedback registers (34-41) for `pll`.
pub fn pllb_writes(pll: &Frac) -> Vec<(u8, u8)> {
    pll.regs(0)
        .iter()
        .enumerate()
        .map(|(k, v)| (34 + k as u8, *v))
        .collect()
}

/// Register writes for CLK2 = `p` from PLLB at `drive_ma` (reg 3, the
/// output enables, is the caller's: read, then bit 2 cleared).
pub fn clk2_writes(p: &OutPlan, pll: &Frac, drive_ma: u8) -> Vec<(u8, u8)> {
    let mut w = pllb_writes(pll);
    for (k, v) in p.plan.ms.regs(p.r_bits).iter().enumerate() {
        w.push((58 + k as u8, *v)); // MultiSynth2, R2
    }
    // CLK2: powered, integer mode (an even integer MultiSynth), PLLB,
    // not inverted, MultiSynth 2, the drive
    let int = (p.plan.ms.b == 0 && p.plan.ms.a.is_multiple_of(2)) as u8;
    w.push((
        18,
        (int << 6) | (1 << 5) | (0b11 << 2) | drive_bits(drive_ma),
    ));
    w.push((177, 0x80)); // reset PLLB
    w
}

/// Reg 0's lock and start bits: SYS_INIT, LOL_B, LOL_A.
pub const SYS_INIT: u8 = 0x80;
pub const LOL_B: u8 = 0x40;
pub const LOL_A: u8 = 0x20;

/// The chip over Linux i2c-dev.
pub struct Bus(std::fs::File);

impl Bus {
    pub fn open(bus: &str) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(bus)?;
        const I2C_SLAVE: libc::c_ulong = 0x0703;
        // SAFETY: plain ioctl on an i2c-dev fd with an integer argument.
        if unsafe { libc::ioctl(f.as_raw_fd(), I2C_SLAVE as _, ADDR as libc::c_ulong) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Bus(f))
    }

    pub fn read(&mut self, reg: u8) -> io::Result<u8> {
        use std::io::{Read, Write};
        self.0.write_all(&[reg])?;
        let mut b = [0u8];
        self.0.read_exact(&mut b)?;
        Ok(b[0])
    }

    pub fn write(&mut self, reg: u8, val: u8) -> io::Result<()> {
        use std::io::Write;
        self.0.write_all(&[reg, val])
    }

    pub fn write_all(&mut self, w: &[(u8, u8)]) -> io::Result<()> {
        w.iter().try_for_each(|&(r, v)| self.write(r, v))
    }

    /// `n` registers from `reg` (the chip's address auto-increments).
    pub fn read_block<const N: usize>(&mut self, reg: u8) -> io::Result<[u8; N]> {
        use std::io::{Read, Write};
        self.0.write_all(&[reg])?;
        let mut b = [0u8; N];
        self.0.read_exact(&mut b)?;
        Ok(b)
    }

    /// Registers from `reg` in one transfer: a PLL's eight change
    /// together rather than one write apart.
    pub fn write_block(&mut self, reg: u8, vals: &[u8]) -> io::Result<()> {
        use std::io::Write;
        let mut buf = Vec::with_capacity(vals.len() + 1);
        buf.push(reg);
        buf.extend_from_slice(vals);
        self.0.write_all(&buf)
    }

    /// CLK2 on (reg 3 bit 2 cleared): whether it is.
    pub fn clk2_enabled(&mut self) -> io::Result<bool> {
        Ok(self.read(3)? & 0x04 == 0)
    }

    pub fn clk2_enable(&mut self, on: bool) -> io::Result<()> {
        let r = self.read(3)?;
        self.write(3, if on { r & !0x04 } else { r | 0x04 })
    }

    /// CLK2 off and powered down; `hiz`: and high impedance while off
    /// (reg 24 bits 5:4 = 10), for a reference coming in on its pin.
    pub fn clk2_off(&mut self, hiz: bool) -> io::Result<()> {
        self.clk2_enable(false)?;
        self.write(18, 0x80)?;
        if hiz {
            let r = self.read(24)?;
            self.write(24, (r & !0x30) | 0x20)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_adc_clocks_are_integer_plans() {
        for (f, pll_a, ms) in [
            (122_880_000.0, 30, 6), // HF: VCO 737.28 MHz
            (61_440_000.0, 25, 10), // narrowband: VCO 614.4 MHz
            (98_304_000.0, 32, 8),  // airband profile 0
            (110_592_000.0, 27, 6), // airband profile 1
        ] {
            let p = plan(f, REF_HZ).unwrap();
            assert_eq!(
                p.pll,
                Frac {
                    a: pll_a,
                    b: 0,
                    c: 1
                },
                "{f}"
            );
            assert_eq!(p.ms, Frac { a: ms, b: 0, c: 1 }, "{f}");
            assert_eq!(p.out_hz, f);
        }
    }

    #[test]
    fn fractional_plan_is_accurate() {
        let f = 122_880_000.0 * (1.0 + 3.3e-6); // GPS-trimmed
        let p = plan(f, REF_HZ).unwrap();
        assert!(p.pll.b != 0 && p.pll.c <= C_MAX);
        assert!(((p.out_hz - f) / f).abs() < 1e-11, "{}", p.out_hz - f);
        assert!(plan(1e6, REF_HZ).is_some()); // large even divider
    }

    #[test]
    fn an619_register_encoding() {
        // integer 30: P1 = 128*30 - 512 = 3328, P2 = 0, P3 = 1
        let r = Frac { a: 30, b: 0, c: 1 }.regs(0);
        assert_eq!(r, [0x00, 0x01, 0x00, 0x0d, 0x00, 0x00, 0x00, 0x00]);
        // fractional 32 + 1/3: f = floor(128/3) = 42
        // P1 = 4096 + 42 - 512 = 3626, P2 = 128 - 126 = 2, P3 = 3
        let r = Frac { a: 32, b: 1, c: 3 }.regs(0);
        assert_eq!(r, [0x00, 0x03, 0x00, 0x0e, 0x2a, 0x00, 0x00, 0x02]);
        let w = clk0_writes(&plan(122_880_000.0, REF_HZ).unwrap());
        assert_eq!(w.first(), Some(&(3, 0xff)));
        assert!(w.contains(&(16, 0x4f)));
        assert_eq!(w.last(), Some(&(3, 0xfe)));
    }

    #[test]
    fn ten_megahertz_on_clk2_is_exact_from_the_crystal() {
        // exact from the crystal: PLLB 24 + 53/128 = 600 MHz, MultiSynth
        // 60 (by hand on the second unit, 2026-12-03: 800 MHz / 80)
        let p = plan_out(10e6, REF_HZ).unwrap();
        assert_eq!(p.out_hz, 10e6);
        assert_eq!(p.r_bits, 0);
        assert_eq!(p.plan.ms, Frac { a: 60, b: 0, c: 1 });
        assert_eq!(
            p.plan.pll,
            Frac {
                a: 24,
                b: 53,
                c: 128
            }
        );
        let w = clk2_writes(&p, &p.plan.pll, 4);
        assert_eq!(w[..8], pllb_writes(&p.plan.pll)[..]);
        // MultiSynth 2: P1 = 128 * 60 - 512 = 7168 = 0x1c00
        assert!(w.contains(&(61, 0x1c)));
        assert!(w.contains(&(18, 0x6d)));
        assert_eq!(w.last(), Some(&(177, 0x80)));
    }

    #[test]
    fn low_frequencies_go_through_the_r_divider() {
        let p = plan_out(10_000.0, REF_HZ).unwrap();
        assert!(p.r_bits > 0);
        assert!(((p.out_hz - 10_000.0) / 10_000.0).abs() < 1e-9);
        assert!(plan_out(1_000.0, REF_HZ).is_none());
        assert!(plan_out(200e6, REF_HZ).is_none());
        assert!(plan_out(OUT_MIN_HZ, REF_HZ).is_some());
        assert!(plan_out(OUT_MAX_HZ, REF_HZ).is_some());
    }

    #[test]
    fn a_trim_moves_only_the_pll() {
        let p = plan_out(10e6, REF_HZ).unwrap();
        let vco = p.out_hz * p.plan.ms.value();
        // the crystal 0.05 ppm fast: the PLL ratio a little lower
        let ppm = 0.05;
        let pll = retrim(vco, REF_HZ * (1.0 + ppm * 1e-6)).unwrap();
        let out = REF_HZ * (1.0 + ppm * 1e-6) * pll.value() / p.plan.ms.value();
        assert!((out - 10e6).abs() < 1e-4, "{out}");
        assert!(pll.value() < p.plan.pll.value());
    }

    #[test]
    fn adc_clocks_from_the_ten_megahertz_reference() {
        // §9.3: 73.728, 78.6432, 66.3552 (fractional)
        for (f, ratio) in [
            (122_880_000.0, 73.728),
            (98_304_000.0, 78.6432),
            (110_592_000.0, 66.3552),
        ] {
            let p = plan(f, EXT_REF_HZ).unwrap();
            assert!((p.pll.value() - ratio).abs() < 1e-9, "{f}: {:?}", p.pll);
            assert!(((p.out_hz - f) / f).abs() < 1e-12);
        }
    }

    #[test]
    fn registers_read_back_as_their_ratio() {
        for f in [
            Frac { a: 30, b: 0, c: 1 },
            Frac { a: 32, b: 1, c: 3 },
            Frac {
                a: 29,
                b: 1_048_574,
                c: C_MAX,
            },
        ] {
            let r = ratio_of(&f.regs(0)).unwrap();
            assert!((r - f.value()).abs() < 1e-12, "{f:?}: {r}");
        }
        assert_eq!(ratio_of(&[0; 8]), None);
    }

    #[test]
    fn a_retrim_is_fine_except_right_by_the_integer() {
        // the ADC clock's PLL (VCO 737.28 MHz, 30 x the crystal): the best
        // b/c (c up to 2^20) lands well within a tenth of a ppb, except
        // for a crystal within ~30 ppb of exact, where the nearest
        // fractions are 0 and 1/c: up to 16 ppb then
        let vco = 737_280_000.0;
        for ppb in [-300.0, -100.0, -45.0, 50.0, 260.0] {
            let p = retrim(vco, REF_HZ * (1.0 + ppb * 1e-9)).unwrap();
            let out = REF_HZ * (1.0 + ppb * 1e-9) * p.value();
            assert!(((out - vco) / vco).abs() < 0.1e-9, "{ppb}: {}", out - vco);
        }
        for ppb in [-20.0, -0.5, 0.3, 10.0, 16.0, 31.0] {
            let p = retrim(vco, REF_HZ * (1.0 + ppb * 1e-9)).unwrap();
            let out = REF_HZ * (1.0 + ppb * 1e-9) * p.value();
            assert!(
                ((out - vco) / vco).abs() <= RETRIM_WORST,
                "{ppb}: {}",
                out - vco
            );
        }
    }

    #[test]
    fn drive_steps() {
        assert_eq!([2, 4, 6, 8, 0, 20].map(drive_bits), [0, 1, 2, 3, 0, 3]);
    }
}
