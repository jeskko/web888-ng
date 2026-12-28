// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs recordings (24 kS/s ci16, SigMF data files) through the receiver.
//!
//!   cargo run --release -p web888-drm --example drm -- [-v] [-a DIR] FILE...
//!
//! -v: a line every 4 s; -a DIR: the xHE-AAC frames with a right CRC, as
//! libxaac's test program takes them (NAME.raw, NAME.txt).

use num_complex::Complex32;
use web888_drm::{Event, Receiver, info::Info};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let verbose = args.iter().any(|a| a == "-v");
    args.retain(|a| a != "-v");
    let mut dir = None;
    if let Some(i) = args.iter().position(|a| a == "-a") {
        dir = Some(args.remove(i + 1));
        args.remove(i);
    }
    for path in &args {
        let raw = std::fs::read(path).unwrap();
        let x: Vec<Complex32> = raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| {
                let v = |i: usize| i16::from_le_bytes([b[i], b[i + 1]]) as f32 / 32768.0;
                Complex32::new(v(0), v(2))
            })
            .collect();
        let name = path
            .rsplit('/')
            .next()
            .unwrap()
            .trim_end_matches(".sigmf-data");
        println!("== {name}: {:.0} s", x.len() as f32 / 24000.0);
        let mut r = Receiver::new();
        let mut shown = String::new();
        let mut frames = Vec::new();
        let (mut fac, mut n) = (0usize, 0usize);
        let mut snr = Vec::new();
        let clock = std::time::Instant::now();
        for (i, c) in x.chunks(2400).enumerate() {
            let t = i as f32 / 10.0;
            r.push(c, &mut |info: &Info, e: Event| match e {
                Event::Audio(f, true) => {
                    frames.push(f.to_vec());
                }
                Event::Audio(..) => {}
                Event::Info => {
                    n += 1;
                    let now = format!("{:?} {:?} {:?}", info.services, info.streams, info.time);
                    if now != shown {
                        println!("{t:6.1} {now}");
                        shown = now;
                    }
                }
            });
            let q = r.demodulator.quality;
            if r.demodulator.locked() {
                snr.push(q.snr);
            }
            if i % 4 == 0 && q.fac > 0.5 {
                fac += 1;
            }
            if verbose && i % 40 == 0 {
                println!(
                    "{t:6.1} {:?} {:?} {q:?} audio {:?}",
                    r.demodulator.mode(),
                    r.demodulator.channel(),
                    r.audio
                );
            }
        }
        snr.sort_by(f32::total_cmp);
        let q = r.demodulator.quality;
        println!(
            "   {:?} {:?} {:?} {q:?}; snr median {:?}; {fac} frames with FAC > half, audio {:?}; {:.2} s",
            r.demodulator.mode(),
            r.demodulator.channel(),
            r.demodulator.protection,
            snr.get(snr.len() / 2),
            r.audio,
            clock.elapsed().as_secs_f32()
        );
        if let Some(d) = &dir {
            let audio = r.heard().and_then(|h| r.info.services[&h].audio.clone());
            if let Some((a, c)) = audio.and_then(|a| Some((a.clone(), a.specific_config()?))) {
                let mut t = format!(
                    "-dec_info_init:{}\n-g_track_count:1\n-ia_mp4_stsz_entries:{}\n-movie_time_scale:{}\n-media_time_scale:{}\n-playTimeInSamples:0\n-startOffsetInSamples:0\n-useEditlist:0\n",
                    c.len(),
                    frames.len(),
                    a.rate,
                    a.rate
                );
                for f in &frames {
                    t += &format!("-ia_mp4_stsz_size:{}\n", f.len());
                }
                std::fs::write(format!("{d}/{name}.txt"), t).unwrap();
                let all = [c, frames.concat()].concat();
                std::fs::write(format!("{d}/{name}.raw"), all).unwrap();
            }
        }
    }
}
