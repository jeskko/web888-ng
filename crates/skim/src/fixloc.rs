// SPDX-License-Identifier: GPL-3.0-or-later
//! The station's locator from the board's GPS (`[gps] locator`): the
//! held locator of the fix, its mode and when it came. The GPS reader
//! fills it (web888d's `on_fix`); the uploaders, the propagation forecast
//! and the map take the locator from it.

/// The fix's locator as the station's.
#[derive(Clone, Debug, Default)]
pub struct FixLocator {
    /// The fix's mode: 0/1 none, 2 2D, 3 3D.
    pub mode: u8,
    /// The locator in use (held), and when the last fix came (UTC s).
    pub locator: Option<String>,
    pub last_fix: Option<f64>,
}
