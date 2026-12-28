// SPDX-License-Identifier: GPL-3.0-or-later
//! Wide audio from the channelizer's bins: a session's 24 kS/s audio
//! where its RX channel can't give it (the bins tuner's receivers are
//! 12 kS/s; the bins' 60 kS/s isn't a multiple of 24). The audio job
//! reads the bin its passband falls in from the bin tap (as wide IQ does:
//! about 1 % of an A9 core), turns the dial to 0 Hz, resamples it to
//! 48 kS/s, and the audio chain takes it from there as from an RX
//! channel. Its RX channel's blocks still pace the job.
//!
//! The bin is the one nearest the passband's centre; it is kept while the
//! passband stays within `wideiq::CLEAN_HZ` of its centre.

use crate::wideiq::{CLEAN_HZ, nearest_bin};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use web888_dsp::C32;
use web888_dsp::binrx::{BinTap, TapHandle, TapMsg};
use web888_dsp::resample::Resampler;

/// The rate the source hands the audio chain.
pub const RATE: f64 = 48_000.0;
/// Wide audio sessions at a time (each a bin read and a resampler).
pub const MAX_SOURCES: usize = 8;

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// One session's bin, shifted and resampled.
pub struct BinSource {
    _handle: TapHandle,
    rx: Receiver<TapMsg>,
    bin: usize,
    centre_hz: f64,
    frame_rate: f64,
    rot: C32,
    step: C32,
    rs: Resampler,
    /// Input samples to the resampler per output sample (M/L).
    ratio: f64,
    /// Samples through the resampler since it was made: in, out.
    ins: u64,
    outs: u64,
    next: Option<u64>,
}

/// Where a run of [`BinSource::read`]'s samples came from.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    /// Its first sample's index in what the read appended.
    pub at: usize,
    /// That sample's bin frame (the resampler's delay taken off).
    pub frame: f64,
}

impl Drop for BinSource {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// L/M from `from` to `RATE` (both whole Hz).
fn ratio(from: f64) -> Option<(usize, usize)> {
    fn gcd(a: u64, b: u64) -> u64 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let (a, b) = (RATE.round() as u64, from.round() as u64);
    if b == 0 {
        return None;
    }
    let g = gcd(a, b);
    let (l, m) = ((a / g) as usize, (b / g) as usize);
    (l <= 16 && m <= 16).then_some((l, m))
}

impl BinSource {
    /// The bin for a passband `lo..hi` Hz around `dial_hz`; `None` when
    /// all sources are taken or the bins' rate doesn't resample simply.
    pub fn new(tap: &BinTap, dial_hz: f64, lo: f64, hi: f64) -> Option<Self> {
        let caps = tap.caps();
        let (l, m) = ratio(caps.frame_rate)?;
        if ACTIVE.fetch_add(1, Ordering::SeqCst) >= MAX_SOURCES {
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        let bin = nearest_bin(&caps, dial_hz + 0.5 * (lo + hi));
        let (handle, rx) = tap.subscribe();
        handle.want(vec![bin], 0.0);
        let mut s = BinSource {
            _handle: handle,
            rx,
            bin,
            centre_hz: caps.freq(bin),
            frame_rate: caps.frame_rate,
            rot: C32::new(1.0, 0.0),
            step: C32::new(1.0, 0.0),
            rs: Resampler::new(l, m, 1),
            ratio: m as f64 / l as f64,
            ins: 0,
            outs: 0,
            next: None,
        };
        s.retune(dial_hz);
        Some(s)
    }

    /// Whether this bin still carries the passband `lo..hi` around
    /// `dial_hz` cleanly.
    pub fn covers(&self, dial_hz: f64, lo: f64, hi: f64) -> bool {
        let off = dial_hz - self.centre_hz;
        (off + lo).abs() <= CLEAN_HZ && (off + hi).abs() <= CLEAN_HZ
    }

    /// Move the dial within the bin.
    pub fn retune(&mut self, dial_hz: f64) {
        let w = -2.0 * std::f64::consts::PI * (dial_hz - self.centre_hz) / self.frame_rate;
        self.step = C32::new(w.cos() as f32, w.sin() as f32);
    }

    /// The samples read since the last call, at `RATE`, appended to
    /// `out`, and where they came from to `from`; true if some were lost
    /// before them.
    pub fn read(&mut self, out: &mut Vec<C32>, from: &mut Vec<Run>) -> bool {
        let had = out.len();
        let mut gap = false;
        loop {
            let m = match self.rx.try_recv() {
                Ok(m) => m,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return gap,
            };
            let TapMsg::Frames(runs) = m else {
                continue;
            };
            for f in runs.iter() {
                let Ok(i) = f.bins.binary_search(&self.bin) else {
                    // our bin isn't in this run (the selection changing)
                    gap |= self.next.is_some();
                    self.next = None;
                    continue;
                };
                if self.next.is_some_and(|n| n != f.first) {
                    gap = true;
                }
                // output `outs` shows the resampler's input `x`, and input
                // `ins` is frame `f.first`
                let x = self.outs as f64 * self.ratio - self.rs.delay();
                let at = out.len();
                from.push(Run {
                    at: at - had,
                    frame: f.first as f64 + (x - self.ins as f64),
                });
                for k in 0..f.count {
                    let x = web888_dsp::rx_to_c32(f.frame(k)[i]) * self.rot;
                    self.rot *= self.step;
                    self.rs.push(&[x], out);
                }
                self.ins += f.count as u64;
                self.outs += (out.len() - at) as u64;
                self.next = Some(f.end());
            }
        }
        // keep the rotator on the unit circle
        self.rot /= self.rot.norm();
        gap
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::AUDIO_HEADER;
    use crate::workers::{AudioCmd, AudioJob, Out, WfSink};
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;
    use web888_core::pool::Job;
    use web888_dsp::audio::{AudioSpec, Mode};
    use web888_dsp::chan::Droop;
    use web888_radio::bins::{BinCaps, BinFrames};
    use web888_radio::{Iq32, RX_SINE_FULL_SCALE, RxBlock};

    /// The sources are counted for the whole process: one test at a time.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const CAPS: BinCaps = BinCaps {
        bin_hz: 30e3,
        frame_rate: 60e3,
        bins: 2048,
        first_hz: 0.0,
        wraps: false,
        max_selected: 64,
    };

    /// Frames `f0..f0 + n` of bin `k`: AM on `hz`, carrier 0.1 full scale,
    /// 50 % at `tone` Hz.
    fn am(k: usize, f0: u64, n: usize, hz: f64, tone: f64) -> Arc<Vec<BinFrames>> {
        let bins: Arc<[usize]> = Arc::from(vec![k]);
        let mut out = Vec::new();
        for frame in f0..f0 + n as u64 {
            let t = frame as f64 / CAPS.frame_rate;
            let env = 0.1 * (1.0 + 0.5 * (std::f64::consts::TAU * tone * t).cos());
            let p = std::f64::consts::TAU * (hz - CAPS.freq(k)) * t;
            let s = RX_SINE_FULL_SCALE * env;
            let iq = [Iq32 {
                i: (s * p.cos()) as i32,
                q: (s * p.sin()) as i32,
            }];
            BinFrames::append(&mut out, frame, 1, &bins, iq);
        }
        Arc::new(out)
    }

    /// Amplitude of `f` in `x` at `fs` (Hann).
    fn amp(x: &[f32], f: f64, fs: f64) -> f64 {
        let (mut re, mut im, mut ws) = (0.0, 0.0, 0.0);
        for (k, &v) in x.iter().enumerate() {
            let w = 0.5 - 0.5 * (std::f64::consts::TAU * k as f64 / (x.len() - 1) as f64).cos();
            let a = std::f64::consts::TAU * f * k as f64 / fs;
            re += v as f64 * w * a.cos();
            im -= v as f64 * w * a.sin();
            ws += w;
        }
        2.0 * (re * re + im * im).sqrt() / ws
    }

    #[test]
    fn a_12k_channel_gives_24k_audio_from_its_bin() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let tap = BinTap::new(CAPS);
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (tx, mut rx) = tokio::sync::mpsc::channel(10_000);
        let out = Out {
            tx,
            drops: Arc::new(AtomicU64::new(0)),
            total: None,
        };
        let (wtx, _wrx) = tokio::sync::mpsc::channel(10);
        let sink = WfSink::new(Out {
            tx: wtx,
            drops: Arc::new(AtomicU64::new(0)),
            total: None,
        });
        let spec = AudioSpec {
            rate: 24_000.0,
            lo_hz: -10_000.0,
            hi_hz: 10_000.0,
            ..AudioSpec::new(Mode::Am)
        };
        let mut job = AudioJob::new(Some(0), 12_000.0, Droop::None, spec, cmd_rx, out, sink)
            .with_tap(Some(tap.clone()));
        // 7.207 MHz: bin 240 (7.2 MHz), 7 kHz off its centre
        let dial = 7.207e6;
        cmd_tx.send(AudioCmd::Dial(dial)).unwrap();
        let block = |f0: u64| RxBlock {
            first_frame: f0,
            nch: 1,
            iq: vec![Iq32::default(); 600],
            overload: false,
            arrived: 0.0,
        };
        assert!(job.rx(&block(0))); // subscribes
        tap.send_frames(am(240, 0, 120_000, dial, 8000.0));
        assert!(job.rx(&block(600)));
        let mut pcm = Vec::new();
        while let Ok(f) = rx.try_recv() {
            let rate = u32::from_le_bytes(f[8..12].try_into().unwrap());
            assert_eq!(rate, 24_000);
            pcm.extend(
                f[AUDIO_HEADER..]
                    .chunks(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32767.0),
            );
        }
        // 2 s of bin samples: 2 s of audio (less what the filters hold)
        assert!(pcm.len() > 47_000 && pcm.len() <= 48_000, "{}", pcm.len());
        // 50 % peaks at half the AM target (0.3)
        let a = amp(&pcm[12_000..], 8000.0, 24_000.0);
        assert!((a / 0.15 - 1.0).abs() < 0.05, "{a}");
        // back to 12 kS/s: the RX channel again
        cmd_tx
            .send(AudioCmd::Spec(AudioSpec {
                rate: 12_000.0,
                ..spec
            }))
            .unwrap();
        assert!(job.rx(&block(1200)));
        assert_eq!(ACTIVE.load(Ordering::SeqCst), 0);
    }

    /// The frames' times come from the bins' frame numbers: right to
    /// microseconds however unevenly the bins are read, and after a gap.
    #[test]
    fn wide_audio_frames_carry_the_bins_times() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        const UTC0: f64 = 1.7e9;
        let tap = BinTap::new(CAPS);
        for s in 1..=10u64 {
            let (frame, now) = (s * 60_000, UTC0 + s as f64);
            let mut tb = tap.timebase();
            tb.observe(frame, now, CAPS.frame_rate);
            assert!(tb.anchor(frame as f64, now, now, 1e-6));
        }
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (tx, mut rx) = tokio::sync::mpsc::channel(10_000);
        let out = |tx| Out {
            tx,
            drops: Arc::new(AtomicU64::new(0)),
            total: None,
        };
        let (wtx, _wrx) = tokio::sync::mpsc::channel(10);
        let spec = AudioSpec {
            rate: 24_000.0,
            lo_hz: -6_000.0,
            hi_hz: 6_000.0,
            ..AudioSpec::new(Mode::Iq)
        };
        let mut job = AudioJob::new(
            Some(0),
            12_000.0,
            Droop::None,
            spec,
            cmd_rx,
            out(tx),
            WfSink::new(out(wtx)),
        )
        .with_tap(Some(tap.clone()))
        .with_timestamps();
        let dial = 7.207e6;
        cmd_tx.send(AudioCmd::Dial(dial)).unwrap();
        let mut first_frame = 0;
        let mut block = || {
            first_frame += 600;
            RxBlock {
                first_frame,
                nch: 1,
                iq: vec![Iq32::default(); 600],
                overload: false,
                arrived: 0.0,
            }
        };
        assert!(job.rx(&block())); // subscribes
        // a 150 Hz envelope: three periods in a frame of 20 ms
        let (mut f, mut gap_at) = (300_000, 0.0);
        for (k, n) in [3000, 137, 8000, 1, 4999, 700, 12_000]
            .iter()
            .cycle()
            .take(42)
            .enumerate()
        {
            if k == 20 {
                gap_at = f as f64 / 60e3;
                f += 12_345; // lost
            }
            tap.send_frames(am(240, f, *n, dial, 150.0));
            f += *n as u64;
            if k % 3 != 1 {
                assert!(job.rx(&block()));
            }
        }
        let (mut n, mut gaps, mut last) = (0, 0, None);
        while let Ok(b) = rx.try_recv() {
            assert!(b[1] & crate::proto::FLAG_TIME != 0);
            let t = f64::from_le_bytes(b[AUDIO_HEADER..AUDIO_HEADER + 8].try_into().unwrap());
            let i: Vec<f64> = b[AUDIO_HEADER + 8..]
                .chunks(4)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f64)
                .collect();
            assert_eq!(i.len(), 480);
            let step = last.map(|l| t - l);
            last = Some(t);
            n += 1;
            if step.is_some_and(|d| (d - 0.02).abs() > 2e-6) {
                gaps += 1;
                assert!(
                    (step.unwrap() - 0.02 - 12_345.0 / 60e3).abs() < 2e-6,
                    "{step:?}"
                );
                continue;
            }
            // the start and the gap: the filters' and the AGC's transients
            let near = |x: f64| (t - UTC0 - x).abs() < 0.2;
            if near(5.0) || near(gap_at) {
                continue;
            }
            let (mut re, mut im) = (0.0, 0.0);
            for (k, v) in i.iter().enumerate() {
                let p = std::f64::consts::TAU * 150.0 * (t - UTC0 + k as f64 / 24e3);
                re += v * p.cos();
                im += v * p.sin();
            }
            let late = im.atan2(re) / (std::f64::consts::TAU * 150.0);
            assert!(late.abs() < 20e-6, "{t}: {late}");
        }
        assert!(n > 140, "{n}");
        assert_eq!(gaps, 1);
    }

    #[test]
    fn ratios() {
        assert_eq!(ratio(60_000.0), Some((4, 5)));
        assert_eq!(ratio(48_000.0), Some((1, 1)));
        assert_eq!(ratio(120_000.0), Some((2, 5)));
        assert_eq!(ratio(61_440.0), None);
    }
}
