// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio to frames. A grid of tones covers the passband: the power of each
//! over the last symbol, five times a symbol. Every pair of tones a shift
//! apart is a place where a station may be; at each, in each of the five
//! timings, and with two ways to tell the tones apart (as they are, and each
//! by its own level: HF fades them one at a time), bits are read and frames
//! taken out. A frame passes with a good checksum and proper addresses; the
//! place where it is strongest and clearest says where it is (a strong one can
//! be read from its sidelobes too).

use crate::frame::Frame;
use crate::{RATE, crc};

/// How stations send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modem {
    /// 300 Bd, 200 Hz shift (HF, SSB).
    Hf,
    /// 1200 Bd, 1200 and 2200 Hz (VHF, FM).
    Bell202,
}

impl Modem {
    pub fn baud(self) -> f64 {
        match self {
            Modem::Hf => 300.0,
            Modem::Bell202 => 1200.0,
        }
    }
    pub fn shift(self) -> f64 {
        match self {
            Modem::Hf => 200.0,
            Modem::Bell202 => 1000.0,
        }
    }
    /// Between two tones of the grid (Hz): divides the shift and `RATE`.
    fn step(self) -> f64 {
        match self {
            Modem::Hf => 25.0,
            Modem::Bell202 => 100.0,
        }
    }
}

/// A frame with a good checksum.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// Seconds from the first sample.
    pub start: f64,
    pub end: f64,
    /// The middle of its tones (Hz).
    pub freq: f64,
    /// dB in 2500 Hz.
    pub snr: f32,
    /// Its bytes, with the checksum.
    pub bytes: usize,
    pub frame: Frame,
}

/// Timings tried a symbol.
const PHASES: usize = 5;
/// Bytes: two addresses, control and checksum.
const SHORTEST: usize = 17;

/// Bits a reader keeps, in words: the longest frame with its stuffing.
const WORDS: usize = 128;

/// One reader of bits. Between flags it only writes them down; a frame is
/// taken apart when its end has come.
/// (Small, and its older bits elsewhere: hundreds are gone through each
/// part, which must fit the first cache.)
#[derive(Clone)]
struct Reader {
    last: bool,
    /// The last 32 bits, and how many there have been.
    word: u32,
    count: u32,
    /// Where the last flag ended, none when what follows isn't a frame.
    from: Option<u32>,
    /// How far the tones were apart in all since, their sums, and the
    /// stronger ones' power.
    clear: f32,
    sum: f32,
    power: f32,
}

struct Found {
    clear: f32,
    place: usize,
    snr: f32,
    /// In symbols' fifths.
    end: u64,
    symbols: usize,
    bytes: usize,
    sum: u16,
    frame: Frame,
}

pub struct Decoder {
    modem: Modem,
    /// The first tone (Hz), how many there are, and how many make a shift.
    low: f64,
    tones: usize,
    apart: usize,
    /// Samples of a fifth of a symbol.
    part: usize,
    /// One turn of the slowest tone: `RATE / step` samples.
    wave: Vec<[f32; 2]>,
    /// Each tone's over a part.
    waves: Vec<[f32; 2]>,
    /// The last five parts' sums of each tone.
    sums: Vec<[[f32; 2]; PHASES]>,
    /// Those five together: over a symbol.
    all: Vec<[f32; 2]>,
    /// Each tone's power, its noise and its level while it is on.
    power: Vec<f32>,
    noise: Vec<f32>,
    level: Vec<f32>,
    readers: Vec<Reader>,
    /// `WORDS` words of each reader's bits.
    kept: Vec<u32>,
    x: Vec<f32>,
    parts: u64,
    waiting: Vec<Found>,
    #[cfg(feature = "contents")]
    keep: bool,
}

impl Decoder {
    /// Stations whose middle is from `lo` to `hi` (Hz).
    pub fn new(modem: Modem, lo: f64, hi: f64) -> Decoder {
        let step = modem.step();
        let first = ((lo - modem.shift() / 2.0) / step).ceil().max(1.0);
        let last = ((hi + modem.shift() / 2.0) / step).floor();
        let apart = (modem.shift() / step) as usize;
        let tones = ((last - first) as usize + 1).max(apart + 1);
        let turn = (RATE / step) as usize;
        let part = (RATE / modem.baud()) as usize / PHASES;
        let wave: Vec<[f32; 2]> = (0..turn)
            .map(|i| {
                let (s, c) = (std::f64::consts::TAU * i as f64 / turn as f64).sin_cos();
                [c as f32, s as f32]
            })
            .collect();
        let of = |t: usize| (0..part).map(move |i| (first as usize + t) * i % turn);
        let waves = (0..tones).flat_map(of).map(|i| wave[i]).collect();
        Decoder {
            modem,
            low: first * step,
            tones,
            apart,
            part,
            wave,
            waves,
            sums: vec![[[0.0; 2]; PHASES]; tones],
            all: vec![[0.0; 2]; tones],
            power: vec![0.0; tones],
            noise: vec![0.0; tones],
            level: vec![0.0; tones],
            readers: vec![Reader::new(); (tones - apart) * PHASES * 2],
            kept: vec![0; (tones - apart) * PHASES * 2 * WORDS],
            x: vec![],
            parts: 0,
            waiting: vec![],
            #[cfg(feature = "contents")]
            keep: false,
        }
    }

    /// Whether frames come with what they say, from the next one on.
    #[cfg(feature = "contents")]
    pub fn keep_contents(&mut self, on: bool) {
        self.keep = on;
    }

    /// The whole of an SSB passband.
    pub fn hf() -> Decoder {
        Decoder::new(Modem::Hf, 400.0, 2600.0)
    }

    pub fn push(&mut self, x: &[f32]) -> Vec<Heard> {
        self.x.extend_from_slice(x);
        let mut out = vec![];
        let x = std::mem::take(&mut self.x);
        let mut parts = x.chunks_exact(self.part);
        for p in &mut parts {
            self.powers(p);
            self.read();
            self.parts += 1;
            // the places and timings end within a symbol or two
            while let Some(f) = self.waiting.first()
                && self.parts > f.end + 3 * PHASES as u64
            {
                let of = |g: &Found| (g.sum, g.bytes) == (f.sum, f.bytes);
                let best = (0..self.waiting.len())
                    .filter(|&i| of(&self.waiting[i]))
                    .max_by(|&a, &b| self.waiting[a].clear.total_cmp(&self.waiting[b].clear));
                let key = (f.sum, f.bytes);
                let best = self.waiting.swap_remove(best.unwrap());
                self.waiting.retain(|g| (g.sum, g.bytes) != key);
                self.waiting.sort_by_key(|g| g.end);
                out.push(self.heard(best));
            }
        }
        self.x = parts.remainder().to_vec();
        out
    }

    /// What was waiting for more audio.
    pub fn finish(&mut self) -> Vec<Heard> {
        self.push(&vec![0.0; self.part * PHASES * 5])
    }

    fn heard(&self, f: Found) -> Heard {
        let end = f.end as f64 * self.part as f64 / RATE;
        let step = self.modem.step();
        #[cfg(feature = "contents")]
        let f = {
            let mut f = f;
            if !self.keep {
                f.frame.content = vec![];
            }
            f
        };
        Heard {
            start: end - f.symbols as f64 / self.modem.baud(),
            end,
            freq: self.low + f.place as f64 * step + self.modem.shift() / 2.0,
            snr: f.snr,
            bytes: f.bytes,
            frame: f.frame,
        }
    }

    /// The tones' powers over the symbol that ends with this part.
    fn powers(&mut self, x: &[f32]) {
        let turn = self.wave.len();
        let first = (self.low / self.modem.step()) as usize;
        let from = (self.parts % turn as u64) as usize * self.part % turn;
        let mut at = from * first % turn;
        let slot = (self.parts % PHASES as u64) as usize;
        let rate = (10.0 / (self.parts + 1) as f32).clamp(1.25e-3, 5e-2);
        for (t, sums) in self.sums.iter_mut().enumerate() {
            // the part's waves as at 0, then turned to where it starts
            let mut s = [0.0f32; 2];
            for (x, [c, d]) in x.iter().zip(&self.waves[t * self.part..]) {
                s[0] += x * c;
                s[1] += x * d;
            }
            let [c, d] = self.wave[at];
            at += from;
            if at >= turn {
                at -= turn;
            }
            let s = [s[0] * c - s[1] * d, s[0] * d + s[1] * c];
            let old = std::mem::replace(&mut sums[slot], s);
            let all = &mut self.all[t];
            if slot == 0 {
                // (afresh now and then: rounding adds up)
                *all = sums
                    .iter()
                    .fold([0.0; 2], |a, s| [a[0] + s[0], a[1] + s[1]]);
            } else {
                *all = [all[0] + s[0] - old[0], all[1] + s[1] - old[1]];
            }
            let [re, im] = *all;
            let p = re * re + im * im;
            self.power[t] = p;
            // (these once a symbol are enough)
            if !(t + slot).is_multiple_of(PHASES) {
                continue;
            }
            // the noise: what a fifth of the powers are below (a tone's share
            // of the time is less than the rest), as an average
            // (slowly: a frame of a few seconds must not raise it much)
            let n = &mut self.noise[t];
            if self.parts < 5 * PHASES as u64 {
                *n = n.max(p);
            } else if p < *n {
                *n *= 1.0 - rate;
            } else {
                *n *= 1.0 + rate / 4.0;
            }
            *n = n.max(1e-20);
            // the level rises within a symbol or two and falls over 30
            let l = &mut self.level[t];
            *l += (p - *l) * if p > *l { 0.5 } else { 0.035 };
        }
    }

    fn read(&mut self) {
        let phase = (self.parts % PHASES as u64) as usize;
        let places = self.tones - self.apart;
        for place in 0..places {
            let (lo, hi) = (place, place + self.apart);
            let (down, up) = (self.power[lo], self.power[hi]);
            // (each by its level, both times the two levels: no division)
            let (d, u) = (down * self.level[hi], up * self.level[lo]);
            let top = down.max(up);
            for (way, (d, u)) in [(down, up), (d, u)].into_iter().enumerate() {
                let i = (phase * places + place) * 2 + way;
                let r = &mut self.readers[i];
                let kept = &mut self.kept[i * WORDS..(i + 1) * WORDS];
                if !r.bit(d, u, top, kept) {
                    continue;
                }
                if let Some((b, bits)) = r.frame(kept)
                    && let Some((body, sum)) = b.split_last_chunk::<2>()
                    && let Some(frame) = Frame::read(body)
                {
                    let noise = (self.noise[lo] + self.noise[hi]) / 2.0 / -(0.8f32.ln());
                    let snr = (r.power / bits as f32 / noise - 1.0).max(0.01);
                    self.waiting.push(Found {
                        clear: r.power * r.clear / (r.sum + 1e-20),
                        place,
                        snr: 10.0 * (snr * (self.modem.baud() / 2500.0) as f32).log10(),
                        end: self.parts + 1,
                        symbols: bits + 16,
                        bytes: b.len(),
                        sum: u16::from_le_bytes(*sum),
                        frame,
                    });
                }
                r.start();
            }
        }
    }
}

impl Reader {
    fn new() -> Reader {
        Reader {
            last: false,
            word: 0,
            count: 0,
            from: None,
            clear: 0.0,
            sum: 0.0,
            power: 0.0,
        }
    }

    /// The start of a frame, after a flag.
    fn start(&mut self) {
        self.from = Some(self.count);
        (self.clear, self.sum, self.power) = (0.0, 0.0, 0.0);
    }

    /// The next tones' powers. Whether a flag has come.
    #[inline(always)]
    fn bit(&mut self, d: f32, u: f32, power: f32, kept: &mut [u32]) -> bool {
        let up = u > d;
        self.word = self.word << 1 | u32::from(up == self.last);
        self.last = up;
        self.count = self.count.wrapping_add(1);
        if self.count.is_multiple_of(32) {
            kept[self.count as usize / 32 % WORDS] = self.word;
        }
        self.clear += (u - d).abs();
        self.sum += u + d;
        self.power += power;
        if self.word & 0x7f == 0x7f {
            self.from = None;
        }
        self.word & 0xff == 0x7e
    }

    /// The frame before the flag that has just come, and its bits on the air,
    /// if it is one with a good checksum.
    fn frame(&self, kept: &[u32]) -> Option<(Vec<u8>, usize)> {
        let bits = self.count.wrapping_sub(self.from?) as usize;
        if !(SHORTEST * 8 + 8..=WORDS * 32 - 64).contains(&bits) {
            return None;
        }
        let bits = bits - 8;
        let first = self.from?;
        let newest = self.count / 32 * 32;
        let bit = |i: usize| {
            let at = first.wrapping_add(i as u32);
            // (word k holds the 32 bits before 32 k)
            if at >= newest {
                self.word >> (self.count - 1 - at) & 1
            } else {
                kept[(at as usize / 32 + 1) % WORDS] >> (31 - at % 32) & 1
            }
        };
        let (mut b, mut n, mut ones) = (Vec::with_capacity(bits / 8), 0usize, 0);
        for i in 0..bits {
            let v = bit(i);
            if ones == 5 && v == 0 {
                ones = 0;
                continue;
            }
            ones = if v == 1 { ones + 1 } else { 0 };
            if n.is_multiple_of(8) {
                b.push(0);
            }
            b[n / 8] |= (v as u8) << (n % 8);
            n += 1;
        }
        (n.is_multiple_of(8) && b.len() >= SHORTEST && crc(&b) == 0xf0b8).then_some((b, bits))
    }
}
