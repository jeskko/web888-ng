// SPDX-License-Identifier: GPL-3.0-or-later
//! The GPS reader alone, its status as JSON every few seconds: a check on
//! a unit beside a running web888d (which must not read the port then:
//! two readers split the bytes; stop web888d's `[gps]` first, or use this
//! where web888d has no `[gps]`).
//!
//!     gpsstat [DEVICE [PPS [SECONDS]]]    (/dev/ttyPS1 /dev/pps0 30)
//!
//! Nothing goes to chrony.

use std::time::Duration;
use web888_config::Gps;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let cfg = Gps {
        device: a.first().cloned().unwrap_or_else(|| "/dev/ttyPS1".into()),
        pps: a.get(1).cloned().unwrap_or_else(|| "/dev/pps0".into()),
        chrony_socket: String::new(),
        ..Gps::default()
    };
    let secs: u64 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(30);
    let st = web888_gps::spawn(move || cfg.clone(), Box::new(|_, _| {})).expect("threads");
    for _ in 0..secs.div_ceil(5) {
        std::thread::sleep(Duration::from_secs(5));
        let s = st.lock().unwrap().clone();
        println!("{}", serde_json::to_string(&s).unwrap());
    }
}
