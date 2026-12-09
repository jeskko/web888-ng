// SPDX-License-Identifier: GPL-3.0-or-later
//! The Si5351 on the board, by hand (`/dev/i2c-0`):
//!
//!   si5351 dump          the output enables, PLLA/PLLB/MultiSynth0, CLK0
//!   si5351 trim PPB      PLLA retrimmed for a crystal PPB fast (0: back
//!                        to the exact ratio), in one transfer, no reset
//!
//! For trying out the ADC clock's GPS discipline; web888d does it itself
//! with `[gps] discipline_adc`.

use web888_zynqsdr::si5351::{self, Bus};

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut bus = Bus::open("/dev/i2c-0")?;
    let msna: [u8; 8] = bus.read_block(si5351::MSNA)?;
    let msnb: [u8; 8] = bus.read_block(si5351::MSNA + 8)?;
    let ms0: [u8; 8] = bus.read_block(si5351::MS0)?;
    let (pa, pb, m0) = (
        si5351::ratio_of(&msna).unwrap_or(0.0),
        si5351::ratio_of(&msnb).unwrap_or(0.0),
        si5351::ratio_of(&ms0).unwrap_or(0.0),
    );
    match args.first().map(String::as_str) {
        Some("dump") | None => {
            for r in [0u8, 3, 15, 16, 17, 18, 22, 23, 24, 183] {
                print!("{r}=0x{:02x} ", bus.read(r)?);
            }
            println!();
            println!("MSNA {msna:02x?} = {pa:.12}");
            println!("MSNB {msnb:02x?} = {pb:.12}");
            println!("MS0  {ms0:02x?} = {m0:.12}");
            if m0 > 0.0 {
                let hz = si5351::REF_HZ * pa / m0;
                println!(
                    "CLK0 {hz:.4} Hz from the crystal's nominal ({:+.3} ppb against 122.88 MHz)",
                    (hz / 122_880_000.0 - 1.0) * 1e9
                );
            }
        }
        Some("trim") => {
            let ppb: f64 = args.get(1).and_then(|s| s.parse().ok()).expect("trim PPB");
            let vco = 122_880_000.0 * m0;
            let pll =
                si5351::retrim(vco, si5351::REF_HZ * (1.0 + ppb * 1e-9)).expect("no PLL for that");
            let ctrl = bus.read(si5351::PLLA_CTRL)?;
            if pll.b != 0 && ctrl & si5351::FB_INT != 0 {
                bus.write(si5351::PLLA_CTRL, ctrl & !si5351::FB_INT)?;
                println!("PLLA out of integer mode (reg 22 0x{ctrl:02x})");
            }
            bus.write_block(si5351::MSNA, &pll.regs(0))?;
            println!(
                "PLLA {} + {}/{} = {:.12} (was {pa:.12}): {:+.3} ppb on the clock",
                pll.a,
                pll.b,
                pll.c,
                pll.value(),
                (pll.value() / pa - 1.0) * 1e9
            );
        }
        Some(o) => eprintln!("{o}: dump or trim PPB"),
    }
    Ok(())
}
