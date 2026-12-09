// SPDX-License-Identifier: GPL-3.0-or-later
//! The EXT CLK connector's state (`[ext_clk]`), for the Clock tab and
//! `/api/admin/clock`: which reference the ADC clock came from at start,
//! and what the clock out does. web888d's start and its clock-out task
//! (zynqsdr only) fill it in; other backends leave it empty.

use serde::Serialize;
use std::sync::Mutex;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct State {
    /// The ADC clock's reference since start: `board` (the 24.576 MHz
    /// oscillator) or `ext` (10 MHz on the connector).
    pub reference: &'static str,
    /// `in` was configured but the clock chip didn't lock to the
    /// connector: the board's oscillator is used.
    pub ref_fallback: bool,
    /// The clock out, when on: its frequency (Hz, nominal) and drive.
    pub out_hz: Option<f64>,
    pub drive_ma: Option<u8>,
    /// The correction in the clock out (ppb, the board oscillator's
    /// error taken out) and where it came from: `gps` (now), `held` (the
    /// last one, GPS gone) or `none`.
    pub correction_ppb: f64,
    pub corrected_by: &'static str,
    /// The board oscillator's error (ppb, + fast) from the PPS periods,
    /// held without GPS; none before the first estimate.
    pub oscillator_ppb: Option<f64>,
    /// The ADC clock's PLL (`[gps] discipline_adc`): the trim in force
    /// (ppb the ADC clock runs below the oscillator's rate; none: not
    /// trimmed here, `adc_note` says why), what the ADC clock is still
    /// off by (ppb, + fast: the PLL's step), and from what: `gps`,
    /// `held` or `none`.
    pub adc_trim_ppb: Option<f64>,
    pub adc_residual_ppb: Option<f64>,
    pub adc_disciplined_by: &'static str,
    pub adc_note: Option<String>,
    /// The setting differs from what can apply without a restart (to or
    /// from `in`).
    pub restart: bool,
    /// The last error talking to the clock chip, if any.
    pub error: Option<String>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The state, if web888d runs the connector (zynqsdr).
pub fn snapshot() -> Option<State> {
    STATE.lock().unwrap().clone()
}

/// Change the state (it starts as `State::default()` with the board's
/// reference).
pub fn update(f: impl FnOnce(&mut State)) {
    let mut g = STATE.lock().unwrap();
    let s = g.get_or_insert_with(|| State {
        reference: "board",
        corrected_by: "none",
        adc_disciplined_by: "none",
        ..State::default()
    });
    f(s);
}
