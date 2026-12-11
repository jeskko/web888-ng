// SPDX-License-Identifier: GPL-3.0-or-later
//! The audio chain on simulated hardware channels at 48 kS/s.

use num_complex::Complex64;
use web888_dsp::audio::{AUDIO_RATE, AudioChain, AudioSpec, Mode};
use web888_dsp::chan::Droop;
use web888_radio::*;
use web888_sim::*;

const F0: f64 = 7_074_000.0;

/// Amplitude of the real tone at `f` (Blackman-Harris windowed DFT).
fn amp(x: &[f32], f: f64) -> f64 {
    amp_at(x, f, AUDIO_RATE)
}

/// The same at audio rate `fs`.
fn amp_at(x: &[f32], f: f64, fs: f64) -> f64 {
    let n = x.len();
    let (a0, a1, a2, a3) = (0.35875, 0.48829, 0.14128, 0.01168);
    let mut acc = Complex64::new(0.0, 0.0);
    let mut wsum = 0.0;
    for (k, &v) in x.iter().enumerate() {
        let t = 2.0 * std::f64::consts::PI * k as f64 / (n - 1) as f64;
        let w = a0 - a1 * t.cos() + a2 * (2.0 * t).cos() - a3 * (3.0 * t).cos();
        acc += Complex64::from_polar(
            v as f64 * w,
            -2.0 * std::f64::consts::PI * f * k as f64 / fs,
        );
        wsum += w;
    }
    2.0 * acc.norm() / wsum
}

fn db(x: f64) -> f64 {
    20.0 * x.max(1e-12).log10()
}

/// Run `spec` on channel 0 tuned to F0 for `secs`; returns the audio after
/// the first 0.5 s and the power reading.
fn run(scene: Scene, spec: AudioSpec, secs: f64) -> (Vec<f32>, f32) {
    let mut r = SimRadio::new(SimConfig::hf(scene, Pacing::Free));
    r.set_rx_rate(10).unwrap(); // 48 kS/s
    r.tune_rx(0, F0).unwrap();
    let n = r.caps().rx_channels;
    let fs = rx_rate(ADC_HZ_HF, 10);
    let mut chain = AudioChain::new(
        spec,
        fs,
        Droop::Rx {
            adc_hz: ADC_HZ_HF,
            r2: 10,
        },
    );
    let mut buf = vec![Iq32::default(); 480 * n];
    let mut out = Vec::new();
    let mut frames = 0;
    let mut p = None;
    while (frames as f64) < secs * fs {
        let got = r.read_rx(&mut buf).unwrap();
        let block = RxBlock {
            first_frame: 0,
            nch: n,
            iq: buf[..got * n].to_vec(),
            overload: false,
            arrived: 0.0,
        };
        chain.process(block.channel(0), &mut out);
        frames += got;
        if (frames as f64) > 0.5 * fs {
            p = chain.take_power_db().or(p);
        }
    }
    (out[6000..].to_vec(), p.unwrap())
}

fn fixed(mode: Mode) -> AudioSpec {
    AudioSpec {
        agc: None,
        ..AudioSpec::new(mode)
    }
}

#[test]
fn usb_hears_upper_sideband_only() {
    let scene = Scene::new()
        .tone(F0 + 1500.0, -40.0)
        .tone(F0 - 1000.0, -40.0);
    let (a, p) = run(scene, fixed(Mode::Usb), 1.5);
    let want = db(amp(&a, 1500.0));
    // -40 dBFS sine: |z| 0.01 complex -> real part amplitude 0.01
    assert!((want + 40.0).abs() < 0.2, "{want:.2}");
    assert!(db(amp(&a, 1000.0)) < want - 70.0);
    assert!((p + 40.0).abs() < 0.3, "power {p}");
}

#[test]
fn lsb_mirrors() {
    let scene = Scene::new()
        .tone(F0 + 1500.0, -40.0)
        .tone(F0 - 1000.0, -40.0);
    let (a, _) = run(scene, fixed(Mode::Lsb), 1.5);
    let want = db(amp(&a, 1000.0));
    assert!((want + 40.0).abs() < 0.2, "{want:.2}");
    assert!(db(amp(&a, 1500.0)) < want - 70.0);
}

#[test]
fn cw_pitch_and_narrow_filter() {
    // 100 Hz above the dial -> pitch + 100; 600 Hz above is outside +-250
    let scene = Scene::new().tone(F0 + 100.0, -60.0).tone(F0 + 600.0, -40.0);
    let (a, _) = run(scene, fixed(Mode::Cw), 1.5);
    let want = db(amp(&a, 800.0));
    assert!((want + 60.0).abs() < 0.3, "{want:.2}");
    assert!(db(amp(&a, 1300.0)) < -110.0, "{:.1}", db(amp(&a, 1300.0)));
}

#[test]
fn am_demodulates_with_agc() {
    let scene = Scene::new().am(F0, -50.0, 1000.0, 0.5);
    let (a, p) = run(scene, AudioSpec::new(Mode::Am), 2.0);
    let tone = amp(&a[6000..], 1000.0);
    // carrier-referenced: 100 % modulation peaks at the target, so 50 %
    // gives half of it
    let target = 0.3;
    assert!((tone / (0.5 * target) - 1.0).abs() < 0.05, "tone {tone}");
    assert!(p < -45.0 && p > -52.0, "power {p}");
}

#[test]
fn am_agc_keeps_the_modulation_depth_at_any_level() {
    // 50 % at -70 dBFS and 25 % at -20 dBFS: the same loudness for the
    // same depth, and the shallower one 6 dB quieter
    let (weak, _) = run(
        Scene::new().am(F0, -70.0, 1000.0, 0.5),
        AudioSpec::new(Mode::Am),
        2.0,
    );
    let (strong, _) = run(
        Scene::new().am(F0, -20.0, 1000.0, 0.25),
        AudioSpec::new(Mode::Am),
        2.0,
    );
    let w = db(amp(&weak[6000..], 1000.0));
    let s = db(amp(&strong[6000..], 1000.0));
    assert!((w - db(0.15)).abs() < 0.5, "weak {w:.2} dB");
    assert!(
        (w - s - 6.02).abs() < 0.5,
        "depth difference {:.2} dB",
        w - s
    );
}

#[test]
fn am_at_24k_hears_8_khz() {
    // 50 % at 8 kHz: outside the 12 kS/s chain, heard at 24 kS/s with a
    // +-10 kHz passband
    let scene = || Scene::new().am(F0, -50.0, 8000.0, 0.5);
    let wide = AudioSpec {
        rate: 24_000.0,
        lo_hz: -10_000.0,
        hi_hz: 10_000.0,
        ..AudioSpec::new(Mode::Am)
    };
    let (a, _) = run(scene(), wide, 2.0);
    // run() drops 6000 samples: 0.25 s here; skip the AGC's start too
    let tone = amp_at(&a[12_000..], 8000.0, 24_000.0);
    assert!((tone / (0.5 * 0.3) - 1.0).abs() < 0.05, "tone {tone}");
    let (n, _) = run(scene(), AudioSpec::new(Mode::Am), 2.0);
    assert!(db(amp(&n[6000..], 8000.0)) < -80.0);
    // edges past 10 kHz are clamped
    assert_eq!(wide.clamped().hi_hz, 10_000.0);
    let past = AudioSpec {
        hi_hz: 12_000.0,
        ..wide
    };
    assert_eq!(past.clamped().hi_hz, 10_000.0);
}

#[test]
fn noise_blanker_restores_a_tone_under_impulses() {
    // USB: a -100 dBFS tone at +1 kHz in noise (about 15 dB SNR in the
    // passband), plus 100 Hz impulses 40 dB over the tone, a few samples
    // long as they leave the hardware CIC
    let fs: f64 = 48_000.0;
    let secs = 3.0;
    let n = (fs * secs) as usize;
    let mut rng = 0x1234_5678u64;
    let mut gauss = || {
        let mut u = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            ((rng >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        let (a, b) = (u(), u());
        let r = (-2.0 * a.ln()).sqrt();
        (
            r * (2.0 * std::f64::consts::PI * b).cos(),
            r * (2.0 * std::f64::consts::PI * b).sin(),
        )
    };
    let tone_a = 10f64.powf(-100.0 / 20.0);
    let noise_rms = tone_a * 10f64.powf(-15.0 / 20.0) * (fs / 2400.0).sqrt() / 2f64.sqrt();
    let full = RX_SINE_FULL_SCALE;
    let clean: Vec<Iq32> = (0..n)
        .map(|k| {
            let ph = 2.0 * std::f64::consts::PI * 1000.0 * k as f64 / fs;
            let (gi, gq) = gauss();
            Iq32 {
                i: ((tone_a * ph.cos() + noise_rms * gi) * full) as i32,
                q: ((tone_a * ph.sin() + noise_rms * gq) * full) as i32,
            }
        })
        .collect();
    let mut noisy = clean.clone();
    for k in (0..n).step_by(480) {
        for (j, a) in [0.5, 1.0, 0.7, 0.3].iter().enumerate() {
            if k + j < n {
                noisy[k + j].i += (a * 100.0 * tone_a * full) as i32;
                noisy[k + j].q -= (a * 60.0 * tone_a * full) as i32;
            }
        }
    }
    let snr = |iq: &[Iq32], nb: Option<f32>| {
        let mut spec = fixed(Mode::Usb);
        spec.gain_db = 60.0;
        spec.nb = nb;
        let mut chain = AudioChain::new(spec, fs, Droop::None);
        let mut out = Vec::new();
        for c in iq.chunks(240) {
            chain.process(c.iter().copied(), &mut out);
        }
        let a = &out[6000..];
        let t = amp(a, 1000.0);
        let total = a.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / a.len() as f64;
        db(t / 2f64.sqrt()) - 0.5 * db(total - t * t / 2.0)
    };
    let clean_snr = snr(&clean, None);
    let hit = snr(&noisy, None);
    let blanked = snr(&noisy, Some(8.0));
    eprintln!("SNR: clean {clean_snr:.1} dB, impulses {hit:.1} dB, blanked {blanked:.1} dB");
    assert!(
        hit < clean_snr - 10.0,
        "impulses: {hit:.1} dB (clean {clean_snr:.1})"
    );
    assert!(
        blanked > clean_snr - 3.0,
        "blanked: {blanked:.1} dB (clean {clean_snr:.1}, hit {hit:.1})"
    );
}

#[test]
fn notch_takes_a_carrier_out_of_usb() {
    // a heterodyne at +1 kHz, 35 dB over the noise in a 23 Hz bin
    let scene = || Scene::new().tone(F0 + 1000.0, -90.0).noise(-140.0);
    let (off, _) = run(scene(), fixed(Mode::Usb), 3.0);
    let on_spec = AudioSpec {
        notch: true,
        ..fixed(Mode::Usb)
    };
    let (on, _) = run(scene(), on_spec, 3.0);
    // from 1.5 s on (run() starts at 0.5 s)
    let (a, b) = (&off[12_000..], &on[12_000..]);
    let drop = db(amp(a, 1000.0)) - db(amp(b, 1000.0));
    assert!(drop > 25.0, "carrier down {drop:.1} dB");
    // the noise beside it stays
    let p = |x: &[f32]| x.iter().map(|v| (v * v) as f64).sum::<f64>();
    let rest = |x: &[f32]| p(x) - (amp(x, 1000.0).powi(2) / 2.0) * x.len() as f64;
    let noise = 10.0 * (rest(b) / rest(a)).log10();
    assert!(noise.abs() < 1.0, "noise {noise:.2} dB");
}

#[test]
fn squelch_mutes_a_quiet_channel() {
    let mut spec = AudioSpec::new(Mode::Am);
    spec.squelch_db = Some(-60.0);
    let (a, _) = run(Scene::new().adc_noise(), spec, 1.0);
    assert!(a.iter().all(|&x| x == 0.0), "closed on noise");
    let (a, _) = run(Scene::new().am(F0, -40.0, 1000.0, 0.5), spec, 1.0);
    assert!(amp(&a, 1000.0) > 0.1, "open on a signal");
}

#[test]
fn spec_changes_take_effect() {
    let mut chain = AudioChain::new(fixed(Mode::Usb), 48_000.0, Droop::None);
    let mut s = AudioSpec::new(Mode::Am);
    s.lo_hz = -9000.0;
    s.hi_hz = 9000.0;
    chain.set_spec(s);
    assert_eq!((chain.spec().lo_hz, chain.spec().hi_hz), (-5000.0, 5000.0));
    assert!(
        chain.gain_db() > 85.0,
        "AGC starts at max gain (the carrier AGC's: 0.3 / 1e-5)"
    );
}

/// A carrier at F0 with a tone 1500 Hz above and one 1000 Hz below.
fn two_sidebands() -> Scene {
    Scene::new()
        .tone(F0, -40.0)
        .tone(F0 + 1500.0, -50.0)
        .tone(F0 - 1000.0, -50.0)
}

#[test]
fn sar_and_sal_keep_one_sideband() {
    let (u, _) = run(two_sidebands(), AudioSpec::new(Mode::Sar), 2.0);
    let (l, _) = run(two_sidebands(), AudioSpec::new(Mode::Sal), 2.0);
    let (u, l) = (&u[6000..], &l[6000..]);
    // the tones are 10 dB under the carrier: 0.316 of it, doubled, x 0.3
    assert!(
        (amp(u, 1500.0) / 0.19 - 1.0).abs() < 0.05,
        "{}",
        amp(u, 1500.0)
    );
    assert!(
        (amp(l, 1000.0) / 0.19 - 1.0).abs() < 0.05,
        "{}",
        amp(l, 1000.0)
    );
    assert!(db(amp(u, 1000.0)) < -70.0, "{:.1}", db(amp(u, 1000.0)));
    assert!(db(amp(l, 1500.0)) < -70.0, "{:.1}", db(amp(l, 1500.0)));
}

#[test]
fn sas_is_stereo_lower_left() {
    let mut chain = AudioChain::new(AudioSpec::new(Mode::Sas), 48_000.0, Droop::None);
    assert_eq!(chain.channels(), 2);
    let (a, _) = run(two_sidebands(), AudioSpec::new(Mode::Sas), 2.0);
    let (l, r): (Vec<f32>, Vec<f32>) = a[12_000..].chunks(2).map(|f| (f[0], f[1])).unzip();
    assert!(db(amp(&l, 1000.0)) - db(amp(&l, 1500.0)) > 40.0);
    assert!(db(amp(&r, 1500.0)) - db(amp(&r, 1000.0)) > 40.0);
    // a mono mode again: one channel
    chain.set_spec(AudioSpec::new(Mode::Sam));
    assert_eq!(chain.channels(), 1);
}

/// `secs` of a complex tone at `f` Hz, amplitude `a`, at `fs`.
fn ctone(f: f64, a: f64, fs: f64, secs: f64) -> Vec<web888_dsp::C32> {
    (0..(fs * secs) as usize)
        .map(|k| {
            let p =
                (2.0 * std::f64::consts::PI * f / fs * k as f64).rem_euclid(std::f64::consts::TAU);
            web888_dsp::C32::from_polar(a as f32, p as f32)
        })
        .collect()
}

#[test]
fn a_narrow_passband_still_rejects_what_would_fold_into_it() {
    // at 60 kS/s, USB: the decimator's wide transition for 300..2700 Hz;
    // 13.5 kHz folds to 1.5 kHz at 12 kS/s
    let fs = 60_000.0;
    let level = |f: f64, a: f64| {
        let mut chain = AudioChain::new(fixed(Mode::Usb), fs, Droop::None);
        let mut out = Vec::new();
        chain.process_c32(ctone(f, a, fs, 2.0), &mut out);
        db(amp(&out[6000..], 1500.0))
    };
    let wanted = level(1500.0, 1e-3);
    let folded = level(13_500.0, 1e-1) - 40.0;
    assert!(wanted - folded > 75.0, "{wanted:.1} / {folded:.1} dB");
}

#[test]
fn a_passband_change_keeps_the_tone() {
    // AM then USB: the decimator's taps change, its history stays
    let fs = 60_000.0;
    let mut chain = AudioChain::new(fixed(Mode::Am), fs, Droop::None);
    let x = ctone(1500.0, 1e-3, fs, 2.0);
    let mut am = Vec::new();
    chain.process_c32(x[..60_000].iter().copied(), &mut am);
    chain.set_spec(fixed(Mode::Usb));
    let mut usb = Vec::new();
    chain.process_c32(x[60_000..].iter().copied(), &mut usb);
    assert!(usb.len() > 11_000, "{}", usb.len());
    let a = amp(&usb[usb.len() - 6000..], 1500.0);
    assert!(a > 0.0 && db(a).is_finite(), "{a}");
}

/// Amplitude of the complex tone at `f` (positive or negative) in
/// interleaved I/Q (Blackman-Harris windowed DFT).
fn camp(iq: &[f32], f: f64) -> f64 {
    let n = iq.len() / 2;
    let (a0, a1, a2, a3) = (0.35875, 0.48829, 0.14128, 0.01168);
    let mut acc = Complex64::new(0.0, 0.0);
    let mut wsum = 0.0;
    for (k, p) in iq.as_chunks::<2>().0.iter().enumerate() {
        let t = 2.0 * std::f64::consts::PI * k as f64 / (n - 1) as f64;
        let w = a0 - a1 * t.cos() + a2 * (2.0 * t).cos() - a3 * (3.0 * t).cos();
        let z = Complex64::new(p[0] as f64, p[1] as f64);
        acc += z
            * w
            * Complex64::from_polar(1.0, -2.0 * std::f64::consts::PI * f * k as f64 / AUDIO_RATE);
        wsum += w;
    }
    acc.norm() / wsum
}

#[test]
fn iq_is_the_channel_with_both_sides_apart() {
    let (a, _) = run(two_sidebands(), fixed(Mode::Iq), 2.0);
    let a = &a[12_000..];
    let c = camp(a, 0.0);
    // the carrier at -40 dBFS: |z| = 0.01 at 0 dB gain
    assert!((db(c) + 40.0).abs() < 1.0, "{:.2}", db(c));
    // the tones 10 dB under it, each on its own side, no images
    assert!((db(camp(a, 1500.0) / c) + 10.0).abs() < 0.5);
    assert!((db(camp(a, -1000.0) / c) + 10.0).abs() < 0.5);
    assert!(
        db(camp(a, -1500.0) / c) < -60.0,
        "{:.1}",
        db(camp(a, -1500.0) / c)
    );
    assert!(
        db(camp(a, 1000.0) / c) < -60.0,
        "{:.1}",
        db(camp(a, 1000.0) / c)
    );

    // with the AGC: both parts get the same gain, the peak near its target
    let (a, _) = run(two_sidebands(), AudioSpec::new(Mode::Iq), 2.0);
    let a = &a[12_000..];
    let peak = a
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| p[0].hypot(p[1]))
        .fold(0.0f32, f32::max);
    assert!((peak - 0.3).abs() < 0.05, "{peak}");
    assert!(db(camp(a, 1000.0) / camp(a, 0.0)) < -60.0);
}

/// An FM carrier `off` Hz from the dial at `fs`: a `tone` Hz tone at
/// `dev` Hz deviation, amplitude `a`, for `secs`.
fn fm(off: f64, tone: f64, dev: f64, a: f32, fs: f64, secs: f64) -> Vec<web888_dsp::C32> {
    let n = (fs * secs) as usize;
    let mut ph = 0.0f64;
    (0..n)
        .map(|k| {
            let f = off + dev * (2.0 * std::f64::consts::PI * tone * k as f64 / fs).sin();
            ph += 2.0 * std::f64::consts::PI * f / fs;
            web888_dsp::C32::from_polar(a, ph as f32)
        })
        .collect()
}

#[test]
fn nbfm_demodulates_the_deviation() {
    use web888_dsp::demod::FM_DEV_HZ;
    let fs = 48_000.0;
    let level = |off: f64, a: f32| {
        let mut chain = AudioChain::new(AudioSpec::new(Mode::Nbfm), fs, Droop::None);
        let mut out = Vec::new();
        chain.process_c32(fm(off, 1000.0, 2500.0, a, fs, 2.0), &mut out);
        let x = &out[6000..];
        // the tone, and what isn't it (distortion and noise)
        let t = amp(x, 1000.0);
        let h = amp(x, 2000.0).max(amp(x, 3000.0));
        (t, h)
    };
    // 2.5 kHz deviation reads half of FM_DEV_HZ's 0.5; the de-emphasis is
    // unity at 1 kHz; the level doesn't follow the signal's
    let want = 0.5 * 2500.0 / FM_DEV_HZ;
    for a in [1e-1, 1e-4] {
        let (t, h) = level(0.0, a);
        assert!((db(t) - db(want)).abs() < 0.5, "{a}: {:.2} dB", db(t));
        assert!(
            db(t) - db(h) > 30.0,
            "{a}: harmonics {:.1} dB down",
            db(t) - db(h)
        );
    }
    // a carrier 1 kHz off the dial: the same tone (DC blocked)
    let (t, _) = level(1000.0, 1e-2);
    assert!((db(t) - db(want)).abs() < 0.5, "{:.2} dB", db(t));
}

#[test]
fn nbfm_squelch_closes_on_noise() {
    let fs = 48_000.0;
    let mut spec = AudioSpec::new(Mode::Nbfm);
    assert!(spec.agc.is_none());
    spec.squelch_db = Some(-60.0);
    let mut chain = AudioChain::new(spec, fs, Droop::None);
    // noise at about -80 dBFS in the channel
    let mut s = 1u32;
    let mut rnd = || {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        s as f32 / u32::MAX as f32 - 0.5
    };
    let x: Vec<_> = (0..96_000)
        .map(|_| web888_dsp::C32::new(rnd(), rnd()) * 2e-4)
        .collect();
    let mut out = Vec::new();
    chain.process_c32(x, &mut out);
    assert!(chain.squelched());
    assert!(out[out.len() - 6000..].iter().all(|&v| v == 0.0));
}

/// `delay_s` is how late the audio comes out: a tone switched on at a
/// known input sample is half up in the output that much later (the
/// filters are linear-phase: their step responses are half up at their
/// group delays). Timestamps of audio frames rest on this
/// (`doc/api.md` §8.5).
#[test]
fn the_chain_says_its_own_delay() {
    let fs = 48_000.0;
    for (name, spec) in [
        ("usb 12k", fixed(Mode::Usb)),
        (
            "usb 24k",
            AudioSpec {
                rate: 24_000.0,
                ..fixed(Mode::Usb)
            },
        ),
        (
            "usb nr",
            AudioSpec {
                nr: 0.05,
                ..fixed(Mode::Usb)
            },
        ),
        (
            "usb wide",
            AudioSpec {
                lo_hz: 50.0,
                hi_hz: 5000.0,
                ..fixed(Mode::Usb)
            },
        ),
    ] {
        let mut chain = AudioChain::new(spec, fs, Droop::None);
        let rate = chain.spec().rate;
        let on = 24_000usize; // the tone starts at 0.5 s
        let x: Vec<web888_dsp::C32> = (0..96_000)
            .map(|k| {
                if k < on {
                    web888_dsp::C32::new(0.0, 0.0)
                } else {
                    let p = 2.0 * std::f64::consts::PI * 1000.0 * k as f64 / fs;
                    web888_dsp::C32::new((0.1 * p.cos()) as f32, (0.1 * p.sin()) as f32)
                }
            })
            .collect();
        let mut out = Vec::new();
        chain.process_c32(x, &mut out);
        // the envelope: the largest |sample| over each 1 ms
        let w = (rate / 1000.0) as usize;
        let env: Vec<f32> = out
            .windows(w)
            .map(|v| v.iter().fold(0.0f32, |m, s| m.max(s.abs())))
            .collect();
        let full = env[env.len() - 1000];
        let half = env.iter().position(|&e| e >= full / 2.0).unwrap() as f64 + w as f64 / 2.0;
        let got = half / rate - on as f64 / fs;
        let want = chain.delay_s();
        assert!(
            (got - want).abs() < 0.6e-3,
            "{name}: half up {:.2} ms after the step, delay_s {:.2} ms",
            got * 1e3,
            want * 1e3
        );
    }
}
