// SPDX-License-Identifier: GPL-3.0-or-later
//! The EXT CLK connector's clock out (`[ext_clk] mode = "out"`): the
//! Si5351's CLK2 from PLLB, which nothing else uses, so the ADC clock
//! (CLK0, PLLA) never moves. Applies the setting as it changes, and with
//! `gps_correct` keeps the output on frequency: the board oscillator's
//! error, from the FPGA's PPS periods over the last minutes, is taken out
//! of PLLB's feedback (no PLL reset). `in` is web888d's start's
//! (`ext_ref_locks`); here it only keeps CLK2 off.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use web888_config::{Config, ExtClk, ExtClkMode};
use web888_hw::HwStatus;
use web888_web::extclk;
use web888_zynqsdr::si5351::{self, Bus, OutPlan};

const BUS: &str = "/dev/i2c-0";
const POLL: Duration = Duration::from_secs(2);
/// The oscillator's error from the periods of up to this long ago...
const WINDOW: Duration = Duration::from_secs(300);
/// ...once they span at least this many.
const MIN_PERIODS: u64 = 60;
/// PPS periods newer than this make a correction `gps`, else `held`.
const FRESH: Duration = Duration::from_secs(10);
/// PLLB is rewritten when the correction moves this much (ppb).
const STEP_PPB: f64 = 0.5;

/// The oscillator's error (ppb, + fast) from (periods, clocks) readings.
#[derive(Default)]
pub struct Rate {
    seen: VecDeque<(Instant, u64, u64)>,
    last_new: Option<Instant>,
}

impl Rate {
    /// A reading; the error over the window, if long enough.
    pub fn add(&mut self, now: Instant, periods: u64, clocks: u64, nominal_hz: f64) -> Option<f64> {
        if self.seen.back().is_none_or(|&(_, p, _)| p != periods) {
            if self.seen.back().is_some() {
                self.last_new = Some(now);
            }
            self.seen.push_back((now, periods, clocks));
        }
        while self.seen.len() > 2 && now - self.seen[1].0 >= WINDOW {
            self.seen.pop_front();
        }
        let (&(_, p0, c0), &(_, p1, c1)) = (self.seen.front()?, self.seen.back()?);
        let n = p1.checked_sub(p0)?;
        (n >= MIN_PERIODS).then(|| ((c1 - c0) as f64 / n as f64 / nominal_hz - 1.0) * 1e9)
    }

    /// New periods came lately.
    pub fn fresh(&self, now: Instant) -> bool {
        self.last_new.is_some_and(|t| now - t < FRESH)
    }
}

/// What CLK2 was set to.
struct On {
    hz: f64,
    drive: u8,
    plan: OutPlan,
    ppb: f64,
}

impl On {
    fn vco(&self) -> f64 {
        self.plan.plan.out_hz * self.plan.plan.ms.value()
    }
}

/// The board oscillator's real frequency, `ppb` fast.
fn reference(ppb: f64) -> f64 {
    si5351::REF_HZ * (1.0 + ppb * 1e-9)
}

fn program(bus: &mut Bus, c: &ExtClk, ppb: f64) -> Result<On, String> {
    let plan = si5351::plan_out(c.hz, si5351::REF_HZ).ok_or_else(|| {
        format!(
            "{} Hz: out of the clock out's range ({}..{} Hz)",
            c.hz,
            si5351::OUT_MIN_HZ,
            si5351::OUT_MAX_HZ
        )
    })?;
    let vco = plan.plan.out_hz * plan.plan.ms.value();
    let pll = si5351::retrim(vco, reference(ppb)).ok_or("no PLL for that correction")?;
    bus.write_all(&si5351::clk2_writes(&plan, &pll, c.drive_ma))
        .and_then(|()| bus.clk2_enable(true))
        .map_err(|e| e.to_string())?;
    Ok(On {
        hz: c.hz,
        drive: c.drive_ma,
        plan,
        ppb,
    })
}

/// Run until the process ends (a thread of its own: the I2C is blocking).
pub fn run(
    live: tokio::sync::watch::Receiver<Arc<Config>>,
    status: Arc<HwStatus>,
    nominal_hz: f64,
    started: ExtClkMode,
) {
    let mut rate = Rate::default();
    let mut on: Option<On> = None;
    let mut held = 0.0f64;
    let mut first = true;
    let mut last_err = String::new();
    loop {
        let now = Instant::now();
        let c = live.borrow().ext_clk.clone();
        let est = rate.add(
            now,
            status.pps_good_periods.load(Relaxed),
            status.pps_good_clocks.load(Relaxed),
            nominal_hz,
        );
        let gps_now = est.is_some() && rate.fresh(now);
        if let (Some(e), true) = (est, gps_now) {
            held = e;
        }
        // the reference is fixed at start: to or from `in` waits
        let restart = (c.mode == ExtClkMode::In) != (started == ExtClkMode::In);
        let want_out = c.mode == ExtClkMode::Out && started != ExtClkMode::In;
        let target = if c.gps_correct { held } else { 0.0 };
        let same = on
            .as_ref()
            .is_some_and(|o| o.hz == c.hz && o.drive == c.drive_ma);
        let r = Bus::open(BUS)
            .map_err(|e| e.to_string())
            .and_then(|mut bus| {
                if want_out && same {
                    let o = on.as_mut().expect("same: on");
                    if (target - o.ppb).abs() >= STEP_PPB {
                        let pll = si5351::retrim(o.vco(), reference(target))
                            .ok_or("no PLL for that correction")?;
                        bus.write_all(&si5351::pllb_writes(&pll))
                            .map_err(|e| e.to_string())?;
                        o.ppb = target;
                    }
                } else if want_out {
                    let o = program(&mut bus, &c, target)?;
                    eprintln!(
                        "ext_clk: out {:.3} Hz at {} mA{}",
                        o.plan.out_hz,
                        o.drive,
                        if c.gps_correct {
                            format!(", the oscillator's {target:+.1} ppb taken out")
                        } else {
                            String::new()
                        }
                    );
                    on = Some(o);
                } else if on.is_some() {
                    bus.clk2_off(started == ExtClkMode::In)
                        .map_err(|e| e.to_string())?;
                    eprintln!("ext_clk: out off");
                    on = None;
                } else if first && bus.clk2_enabled().map_err(|e| e.to_string())? {
                    // off at start: touched only if another run left it on
                    bus.clk2_off(started == ExtClkMode::In)
                        .map_err(|e| e.to_string())?;
                    eprintln!("ext_clk: out left on by an earlier run: off");
                }
                Ok(())
            });
        first = first && r.is_err();
        let err = r.err();
        if let Some(e) = &err
            && *e != last_err
        {
            eprintln!("ext_clk: {e}");
        }
        last_err = err.clone().unwrap_or_default();
        extclk::update(|s| {
            s.out_hz = on.as_ref().map(|o| o.plan.out_hz);
            s.drive_ma = on.as_ref().map(|o| o.drive);
            s.correction_ppb = on.as_ref().map_or(0.0, |o| o.ppb);
            s.corrected_by = match (&on, c.gps_correct) {
                (Some(_), true) if gps_now => "gps",
                (Some(o), true) if o.ppb != 0.0 => "held",
                _ => "none",
            };
            s.restart = restart;
            s.error = err;
        });
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOM: f64 = 122_880_000.0;

    #[test]
    fn the_rate_over_the_window() {
        let (mut r, t0) = (Rate::default(), Instant::now());
        // 0.05 ppm fast: 6.144 clocks a second over nominal
        let per = NOM * (1.0 + 50e-9);
        let mut out = None;
        for s in 0..400u64 {
            // readings every 2 s, the counters as the hw thread keeps them
            if s % 2 == 0 {
                let clocks = (per * s as f64).round() as u64;
                out = r.add(t0 + Duration::from_secs(s), s, clocks, NOM);
                if s < MIN_PERIODS {
                    assert!(out.is_none(), "{s}");
                }
            }
        }
        let e = out.unwrap();
        assert!((e - 50.0).abs() < 0.1, "{e}");
        assert!(r.fresh(t0 + Duration::from_secs(400)));
        assert!(!r.fresh(t0 + Duration::from_secs(420)));
        // the window dropped what's older than 300 s
        assert!(r.seen.front().unwrap().0 >= t0 + Duration::from_secs(96));
    }

    #[test]
    fn no_periods_no_rate() {
        let (mut r, t0) = (Rate::default(), Instant::now());
        for s in 0..200u64 {
            assert_eq!(r.add(t0 + Duration::from_secs(s), 0, 0, NOM), None);
        }
        assert!(!r.fresh(t0 + Duration::from_secs(200)));
    }
}
