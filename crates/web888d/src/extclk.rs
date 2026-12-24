// SPDX-License-Identifier: GPL-3.0-or-later
//! The Si5351 clock chip's GPS trims (zynqsdr), in a thread of its own:
//!
//! * the ADC clock (`[gps] discipline_adc`): CLK0 from PLLA. The board
//!   oscillator's error, from the FPGA's PPS periods over the last
//!   minutes, is taken out of PLLA's feedback (one I2C transfer, no PLL
//!   reset), so the ADC clock itself runs on frequency. The periods are
//!   counted at the trim in force, so the oscillator's error comes out
//!   with the trim taken back out of them. A step of more than a few ppb
//!   restarts the timebases' GPS lines (`HwStatus::adc_steps`).
//! * the EXT CLK connector's clock out (`[ext_clk] mode = "out"`): CLK2
//!   from PLLB, which nothing else uses. Applied as the setting changes;
//!   with `gps_correct` the same oscillator error is taken out of PLLB.
//!   `in` is web888d's start's (`ext_ref_locks`); here it only keeps
//!   CLK2 off, and the ADC clock is the reference's.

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
    /// (when, periods, the oscillator's clocks: the ADC's with the trim
    /// in force taken out).
    seen: VecDeque<(Instant, u64, f64)>,
    last: Option<(u64, u64)>,
    xclocks: f64,
    last_new: Option<Instant>,
}

impl Rate {
    /// A reading of the counters, counted while the ADC clock ran
    /// `trim_ppb` below the oscillator's rate (0: untrimmed); the error
    /// over the window, if long enough.
    pub fn add(
        &mut self,
        now: Instant,
        periods: u64,
        clocks: u64,
        trim_ppb: f64,
        nominal_hz: f64,
    ) -> Option<f64> {
        match self.last {
            Some((p, _)) if p == periods => {}
            Some((p, c)) if periods > p && clocks >= c => {
                // ADC = oscillator x ratio / (1 + trim): each clock counted
                // stands for (1 + trim) of the oscillator's
                self.xclocks += (clocks - c) as f64 * (1.0 + trim_ppb * 1e-9);
                self.last = Some((periods, clocks));
                self.last_new = Some(now);
                self.seen.push_back((now, periods, self.xclocks));
            }
            _ => {
                // the first reading, or the counters went back: start over
                self.seen.clear();
                self.xclocks = 0.0;
                self.last = Some((periods, clocks));
                self.seen.push_back((now, periods, 0.0));
            }
        }
        while self.seen.len() > 2 && now - self.seen[1].0 >= WINDOW {
            self.seen.pop_front();
        }
        let (&(_, p0, c0), &(_, p1, c1)) = (self.seen.front()?, self.seen.back()?);
        let n = p1.checked_sub(p0)?;
        (n >= MIN_PERIODS).then_some(((c1 - c0) / n as f64 / nominal_hz - 1.0) * 1e9)
    }

    /// New periods came lately.
    pub fn fresh(&self, now: Instant) -> bool {
        self.last_new.is_some_and(|t| now - t < FRESH)
    }
}

/// A step of the ADC clock's trim beyond this (ppb) restarts the
/// timebases' GPS lines (0.5 ppb steps bend them by nanoseconds).
const STEP_RESTART_PPB: f64 = 5.0;
/// PLLA further than this from the board's plan (ppm) is someone else's
/// setting: left alone.
const PLAN_PPM: f64 = 50.0;

/// The ADC clock's PLL: its plan and the trim in force.
struct Adc {
    /// PLLA's ratio for the nominal clock from the nominal oscillator.
    nominal_ratio: f64,
    /// The trim in force (ppb the ADC clock runs below the oscillator's
    /// rate), from what PLLA holds; and the one aimed at.
    trim_ppb: f64,
    target_ppb: f64,
    /// Integer mode bit seen clear (the fraction counts).
    frac_ok: bool,
}

impl Adc {
    /// PLLA and MultiSynth0 as found (a restarted web888d finds the last
    /// run's trim): None if they aren't the board's plan for `nominal_hz`.
    fn read(bus: &mut Bus, nominal_hz: f64) -> Result<Adc, String> {
        let e = |e: std::io::Error| e.to_string();
        let msna: [u8; 8] = bus.read_block(si5351::MSNA).map_err(e)?;
        let ms0: [u8; 8] = bus.read_block(si5351::MS0).map_err(e)?;
        let (Some(r), Some(m)) = (si5351::ratio_of(&msna), si5351::ratio_of(&ms0)) else {
            return Err("PLLA or MultiSynth0 unset".into());
        };
        if m.fract() != 0.0 {
            return Err(format!("MultiSynth0 {m} is fractional: left alone"));
        }
        let nominal_ratio = nominal_hz * m / si5351::REF_HZ;
        let trim_ppb = (nominal_ratio / r - 1.0) * 1e9;
        if trim_ppb.abs() > PLAN_PPM * 1e3 {
            return Err(format!(
                "PLLA {r:.9} is not the plan for {nominal_hz} Hz ({nominal_ratio:.9}): left alone"
            ));
        }
        let frac_ok = bus.read(si5351::PLLA_CTRL).map_err(e)? & si5351::FB_INT == 0;
        Ok(Adc {
            nominal_ratio,
            trim_ppb,
            target_ppb: trim_ppb,
            frac_ok,
        })
    }

    /// PLLA for an oscillator `ppb` fast. A step of the trim beyond
    /// `STEP_RESTART_PPB` counts in `steps` and returns true.
    fn set(
        &mut self,
        bus: &mut Bus,
        ppb: f64,
        steps: &std::sync::atomic::AtomicU64,
    ) -> Result<bool, String> {
        let e = |e: std::io::Error| e.to_string();
        let vco = si5351::REF_HZ * self.nominal_ratio;
        let pll = si5351::retrim(vco, reference(ppb)).ok_or("no PLL for that correction")?;
        if pll.b != 0 && !self.frac_ok {
            let c = bus.read(si5351::PLLA_CTRL).map_err(e)?;
            bus.write(si5351::PLLA_CTRL, c & !si5351::FB_INT)
                .map_err(e)?;
            self.frac_ok = true;
        }
        bus.write_block(si5351::MSNA, &pll.regs(0)).map_err(e)?;
        let trim = (self.nominal_ratio / pll.value() - 1.0) * 1e9;
        let big = (trim - self.trim_ppb).abs() > STEP_RESTART_PPB;
        if big {
            steps.fetch_add(1, Relaxed);
        }
        self.trim_ppb = trim;
        self.target_ppb = ppb;
        Ok(big)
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
    // the ADC clock's PLL, read once (None: not ours to trim)
    let mut adc: Option<Adc> = None;
    let mut adc_read = started == ExtClkMode::In;
    let mut adc_note = if adc_read {
        Some("the reference on EXT CLK".to_string())
    } else {
        None
    };
    loop {
        let now = Instant::now();
        let cfg = live.borrow().clone();
        let c = &cfg.ext_clk;
        let est = rate.add(
            now,
            status.pps_good_periods.load(Relaxed),
            status.pps_good_clocks.load(Relaxed),
            adc.as_ref().map_or(0.0, |a| a.trim_ppb),
            nominal_hz,
        );
        let gps_now = est.is_some() && rate.fresh(now);
        if let (Some(e), true) = (est, gps_now) {
            held = e;
        }
        let have = est.is_some() || held != 0.0;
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
                if !adc_read {
                    adc_read = true;
                    match Adc::read(&mut bus, nominal_hz) {
                        Ok(a) => {
                            if a.trim_ppb != 0.0 {
                                eprintln!(
                                    "clock: the ADC clock's PLL found trimmed by {:+.1} ppb",
                                    a.trim_ppb
                                );
                            }
                            adc = Some(a);
                        }
                        Err(e) => {
                            eprintln!("clock: the ADC clock isn't disciplined: {e}");
                            adc_note = Some(e);
                        }
                    }
                }
                if let Some(a) = adc.as_mut() {
                    // to the oscillator's error with GPS (held without);
                    // off: back to the plan
                    let want = if !cfg.gps.discipline_adc {
                        Some(0.0)
                    } else if have {
                        Some(held)
                    } else {
                        None
                    };
                    // (a step of the trim is logged; the 0.5 ppb ones aren't)
                    if let Some(w) = want
                        && (w - a.target_ppb).abs() >= STEP_PPB
                        && a.set(&mut bus, w, &status.adc_steps)?
                    {
                        eprintln!(
                            "clock: the ADC clock trimmed {:+.1} ppb against the oscillator ({})",
                            a.trim_ppb,
                            if !cfg.gps.discipline_adc {
                                "back to the board's plan"
                            } else if gps_now {
                                "GPS"
                            } else {
                                "held"
                            }
                        );
                    }
                }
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
                    let o = program(&mut bus, c, target)?;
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
            s.oscillator_ppb = have.then_some(held);
            s.adc_trim_ppb = adc.as_ref().map(|a| a.trim_ppb);
            s.adc_residual_ppb = adc
                .as_ref()
                .filter(|a| a.trim_ppb != 0.0 || a.target_ppb != 0.0)
                .map(|a| a.target_ppb - a.trim_ppb);
            s.adc_disciplined_by = match &adc {
                Some(_) if cfg.gps.discipline_adc && gps_now => "gps",
                Some(a) if cfg.gps.discipline_adc && a.trim_ppb != 0.0 => "held",
                _ => "none",
            };
            s.adc_note = adc_note.clone();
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
                out = r.add(t0 + Duration::from_secs(s), s, clocks, 0.0, NOM);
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
    fn the_trimmed_clock_still_tells_the_oscillator() {
        // the oscillator 260 ppb slow; the ADC clock trimmed to whatever
        // the estimate says, as the thread does: the estimate stays on
        // the oscillator (not on the trimmed clock's ~0), the clock ends
        // on frequency
        let (mut r, t0) = (Rate::default(), Instant::now());
        let x = -260.0;
        let (mut trim, mut target) = (0.0f64, 0.0f64);
        let (mut clocks, mut acc, mut est) = (0u64, 0.0f64, None);
        for s in 1..=900u64 {
            // one period at the trim in force
            acc += NOM * (1.0 + x * 1e-9) / (1.0 + trim * 1e-9);
            let whole = acc.floor();
            clocks += whole as u64;
            acc -= whole;
            if s % 2 == 0 {
                est = r.add(t0 + Duration::from_secs(s), s, clocks, trim, NOM);
                if let Some(e) = est
                    && (e - target).abs() >= STEP_PPB
                {
                    // the PLL's trim: what retrim makes of it
                    let vco = si5351::REF_HZ * 30.0;
                    let pll = si5351::retrim(vco, reference(e)).unwrap();
                    trim = (30.0 / pll.value() - 1.0) * 1e9;
                    target = e;
                }
            }
        }
        let e = est.unwrap();
        assert!((e - x).abs() < 0.2, "estimate {e}");
        assert!((trim - x).abs() < 0.6, "trim {trim}");
        // the ADC clock's own error now
        let adc = ((1.0 + x * 1e-9) / (1.0 + trim * 1e-9) - 1.0) * 1e9;
        assert!(adc.abs() < 0.6, "{adc}");
    }

    #[test]
    fn counters_that_go_back_start_over() {
        let (mut r, t0) = (Rate::default(), Instant::now());
        let per = NOM as u64;
        for s in 0..100u64 {
            r.add(t0 + Duration::from_secs(s), s, s * per, 0.0, NOM);
        }
        // the hw thread restarted: its counters from 0
        assert_eq!(r.add(t0 + Duration::from_secs(100), 1, per, 0.0, NOM), None);
        assert_eq!(r.seen.len(), 1);
    }

    #[test]
    fn no_periods_no_rate() {
        let (mut r, t0) = (Rate::default(), Instant::now());
        for s in 0..200u64 {
            assert_eq!(r.add(t0 + Duration::from_secs(s), 0, 0, 0.0, NOM), None);
        }
        assert!(!r.fresh(t0 + Duration::from_secs(200)));
    }
}
