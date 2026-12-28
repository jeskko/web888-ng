// SPDX-License-Identifier: GPL-3.0-or-later
//! A receiver for Digital Radio Mondiale below 30 MHz (DRM30, ETSI
//! ES 201 980 V4.2.1): robustness modes A to D in 4.5 to 10 kHz.
//!
//! Complex samples at 24 kHz in; out come what the station says of itself
//! (`info`), its text messages, and the audio as coded frames.

mod aac;
mod chest;
pub mod code;
pub mod info;
pub mod phy;
pub mod rx;
pub mod synth;
mod usac;

use info::{Coding, Frames, Info, Texts};
use num_complex::Complex32;
use rx::{Block, Demodulator};

/// What a receiver has to tell as it happens.
pub enum Event<'a> {
    /// A frame of the chosen service's audio, and whether its CRC is right.
    Audio(&'a [u8], bool),
    /// Something of `Receiver::info` may have changed.
    Info,
}

/// The whole receiver, for one of the services at a time.
#[derive(Default)]
pub struct Receiver {
    pub demodulator: Demodulator,
    pub info: Info,
    /// The service heard, by its short id; None: the first with audio.
    pub service: Option<u8>,
    texts: [Texts; 4],
    frames: Frames,
    /// Audio frames and those with a right CRC.
    pub audio: (u64, u64),
}

impl Receiver {
    pub fn new() -> Self {
        Self::default()
    }

    /// The service whose audio is given.
    pub fn heard(&self) -> Option<u8> {
        self.service.or_else(|| {
            let mut s = self.info.services.iter();
            s.find(|s| s.1.audio.is_some()).map(|s| *s.0)
        })
    }

    pub fn push(&mut self, x: &[Complex32], out: &mut dyn FnMut(&Info, Event)) {
        let locked = self.demodulator.locked();
        let heard = self.heard();
        let Self {
            demodulator,
            info,
            texts,
            frames,
            audio,
            ..
        } = self;
        demodulator.push(x, &mut |protection, block| match block {
            Block::Fac(b, _) => {
                info.fac(b);
                out(info, Event::Info);
            }
            Block::Sdc(b) => {
                info.sdc(b, protection);
                out(info, Event::Info);
            }
            Block::Msc(b) => {
                let ids: Vec<u8> = info.services.keys().copied().collect();
                for id in ids {
                    let Some(a) = info.services[&id].audio.clone() else {
                        continue;
                    };
                    let Some(mut s) = info.stream(b, a.stream as usize) else {
                        continue;
                    };
                    if a.text && s.len() >= 4 {
                        let t = s.split_off(s.len() - 4);
                        if let Some(t) = texts[id as usize & 3].push([t[0], t[1], t[2], t[3]]) {
                            info.services.get_mut(&id).unwrap().text = t;
                            out(info, Event::Info);
                        }
                    }
                    if Some(id) == heard {
                        let mut give = |f: &[u8], ok: bool| {
                            audio.0 += 1;
                            audio.1 += ok as u64;
                            out(info, Event::Audio(f, ok));
                        };
                        match a.coding {
                            Coding::XheAac => frames.push(&s, &mut give),
                            Coding::Aac if a.supported() => aac::super_frame(&s, &a, &mut give),
                            _ => {}
                        }
                    }
                }
            }
        });
        if locked && !self.demodulator.locked() {
            self.texts = Default::default();
            self.frames = Frames::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::code::Qam;
    use crate::phy::Mode;
    use crate::rx::{Block, Demodulator, Protection};
    use crate::synth::*;

    fn run(
        setup: Setup,
        paths: &[Path],
        offset: f32,
        snr: f32,
        seconds: usize,
    ) -> (usize, usize, usize, usize) {
        let mut rng = Rng(77);
        let mut tx = Transmitter::new(setup, "Test");
        let n = tx.stream_len();
        let mut sent: Vec<Vec<u8>> = Vec::new();
        let mut x = Vec::new();
        for _ in 0..seconds * 10 / 12 {
            let f: Vec<Vec<u8>> = (0..3)
                .map(|_| (0..n).map(|_| rng.bits() as u8).collect())
                .collect();
            x.extend(tx.super_frame([&f[0], &f[1], &f[2]]));
            sent.extend(f);
        }
        let x = channel(&x, paths, offset, snr, 10_000.0, &mut rng);
        let x = &x[5000..];
        let mut d = Demodulator::new();
        let (mut fac, mut sdc, mut msc, mut good) = (0, 0, 0, 0);
        for c in x.chunks(1024) {
            d.push(c, &mut |p: &mut Option<Protection>, b: Block| match b {
                Block::Fac(..) => fac += 1,
                Block::Sdc(_) => {
                    sdc += 1;
                    *p = Some(Protection {
                        higher: 0,
                        levels: [0, setup.protection],
                    });
                }
                Block::Msc(b) => {
                    msc += 1;
                    let o: Vec<u8> = b
                        .as_chunks::<8>()
                        .0
                        .iter()
                        .map(|c| c.iter().fold(0, |a, b| a << 1 | b))
                        .collect();
                    good += sent.contains(&o) as usize;
                }
            });
        }
        eprintln!(
            "{:?} {:?} snr {snr}: fac {fac} sdc {sdc} msc {msc} good {good} of {} {:?}",
            setup.mode,
            setup.msc,
            sent.len(),
            d.quality
        );
        (fac, sdc, msc, good)
    }

    /// A text message's four octets a frame, over and over.
    fn message(t: &str) -> Vec<[u8; 4]> {
        let parts: Vec<&[u8]> = t.as_bytes().chunks(16).collect();
        let mut out = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            let (first, last) = (i == 0, i + 1 == parts.len());
            let mut s = vec![
                (first as u8) << 6 | (last as u8) << 5 | (p.len() as u8 - 1),
                if first { 0xf0 } else { (i as u8) << 4 },
            ];
            s.extend(*p);
            let crc = crate::code::crc16(crate::code::bits(&s)) as u16;
            s.extend(crc.to_be_bytes());
            s.resize(s.len().div_ceil(4) * 4, 0);
            out.push([0xff; 4]);
            out.extend(s.chunks(4).map(|c| [c[0], c[1], c[2], c[3]]));
        }
        out
    }

    /// xHE-AAC audio super frames of `len` octets from audio frames.
    struct Framer {
        fifo: std::collections::VecDeque<u8>,
        borders: std::collections::VecDeque<usize>,
    }

    impl Framer {
        fn super_frame(&mut self, len: usize, next: &mut dyn FnMut() -> Vec<u8>) -> Vec<u8> {
            use crate::code::{bits, crc8, crc16};
            let mut payload = len - 2;
            let mut b = Vec::new();
            // borders from the last super frame count from its end
            let mut at = 0;
            loop {
                if at < self.fifo.len() {
                    // the frame that is open goes on
                    let end = self.borders[0];
                    if end + 2 >= payload {
                        break;
                    }
                    self.borders.pop_front();
                    at = end;
                } else {
                    b.push(at);
                    payload -= 2;
                    let f = next();
                    let crc = crc16(bits(&f)) as u16;
                    self.fifo.extend(f);
                    self.fifo.extend(crc.to_be_bytes());
                    self.borders.push_back(self.fifo.len());
                }
            }
            let mut s = vec![(b.len() as u8) << 4];
            s.push(crc8(bits(&s)) as u8);
            s.extend(self.fifo.drain(..payload));
            for e in &mut self.borders {
                *e -= payload;
            }
            for at in b.iter().rev() {
                s.extend(((at << 4 | b.len()) as u16).to_be_bytes());
            }
            assert_eq!(s.len(), len);
            s
        }
    }

    #[test]
    fn name_text_and_audio_frames() {
        let setup = Setup {
            mode: Mode::B,
            occupancy: 3,
            msc: Qam::Q16,
            sdc: Qam::Q4,
            long: true,
            protection: 0,
        };
        let mut rng = Rng(3);
        let mut tx = Transmitter::new(setup, "Radio Näyte");
        let n = tx.stream_len();
        let text = "A text message that takes more than one segment: åäö";
        let message = message(text);
        let mut framer = Framer {
            fifo: Default::default(),
            borders: Default::default(),
        };
        let mut sent: Vec<Vec<u8>> = Vec::new();
        let mut x = Vec::new();
        let mut i = 0;
        for _ in 0..16 {
            let mut one = || {
                let mut s = framer.super_frame(n - 4, &mut || {
                    let len = 60 + rng.bits() as usize % 90;
                    sent.push((0..len).map(|_| rng.bits() as u8).collect());
                    sent.last().unwrap().clone()
                });
                s.extend(message[i % message.len()]);
                i += 1;
                s
            };
            let f = [one(), one(), one()];
            x.extend(tx.super_frame([&f[0], &f[1], &f[2]]));
        }
        let mut rng = Rng(9);
        let paths = [Path(0.0, 1.0, 0.3, 0.0), Path(1.5, 0.6, 0.3, 0.2)];
        let x = channel(&x, &paths, -61.0, 25.0, 10_000.0, &mut rng);
        let mut r = crate::Receiver::new();
        let mut got: Vec<Vec<u8>> = Vec::new();
        for c in x.chunks(3000) {
            r.push(c, &mut |_, e| {
                if let crate::Event::Audio(f, true) = e {
                    got.push(f.to_vec());
                }
            });
        }
        let s = &r.info.services[&0];
        assert_eq!((s.id, s.label.as_str()), (0xabcdef, "Radio Näyte"));
        assert_eq!(s.text, text);
        // every frame from the first one that is whole
        let from = sent.iter().position(|s| *s == got[0]).unwrap();
        assert!(got.len() > 100, "{}", got.len());
        assert_eq!(got[..], sent[from..from + got.len()]);
    }

    #[test]
    fn every_mode_through_noise() {
        for (mode, occupancy) in [
            (Mode::A, 2),
            (Mode::A, 3),
            (Mode::B, 1),
            (Mode::B, 3),
            (Mode::C, 3),
            (Mode::D, 3),
        ] {
            let setup = Setup {
                mode,
                occupancy,
                msc: Qam::Q64,
                sdc: Qam::Q16,
                long: true,
                protection: 0,
            };
            let (fac, sdc, _, good) = run(setup, &[Path(0.0, 1.0, 0.0, 0.0)], 137.0, 20.0, 12);
            assert!(fac > 22 && sdc > 6 && good > 12, "{mode:?} {occupancy}");
        }
    }
}
