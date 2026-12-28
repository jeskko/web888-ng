// SPDX-License-Identifier: GPL-3.0-or-later
//! DRM's older AAC (clause 5.4: MPEG-4 ER AAC scalable, 960 samples a
//! frame, reordered Huffman codewords, virtual codebooks) to the error
//! resilient AAC-LC that decoders know. The parts are the same in another
//! order; their lengths take some parsing: side information, noise shaping,
//! spectrum. Mono without SBR so far, which is what is on the air in Europe.

use crate::code::{bits, crc8};
use crate::info::{Audio, Coding, Reader};

/// How many codes of each length, from one bit, the scale factors' Huffman
/// code has. It is canonical, so this is all it takes to step over them.
const SCALE: [u16; 19] = [1, 0, 1, 3, 2, 4, 3, 5, 4, 6, 6, 6, 5, 8, 4, 7, 3, 7, 46];

struct Parser<'a> {
    r: Reader<'a>,
    all: usize,
}

impl Parser<'_> {
    fn at(&self) -> usize {
        self.all - self.r.left()
    }
    fn get(&mut self, n: usize) -> Option<u32> {
        (self.r.left() >= n).then(|| self.r.get(n))
    }

    fn skip_scale(&mut self) -> Option<()> {
        let (mut code, mut first) = (0i32, 0i32);
        for n in SCALE {
            code = code << 1 | self.get(1)? as i32;
            first <<= 1;
            if code < first + n as i32 {
                return Some(());
            }
            first += n as i32;
        }
        None
    }

    /// `section_data()` with 5-bit codebooks and `scale_factor_data()`.
    fn sections(&mut self, short: bool, max: usize, groups: usize) -> Option<()> {
        let mut scaled = 0;
        let size = if short { 3 } else { 5 };
        for _ in 0..groups {
            let mut band = 0;
            while band < max {
                let book = self.get(5)?;
                let mut n = 0;
                if book == 11 || book >= 16 {
                    n = 1; // the virtual codebooks are for one band each
                } else {
                    loop {
                        let v = self.get(size)?;
                        n += v as usize;
                        if v != (1 << size) - 1 {
                            break;
                        }
                    }
                }
                // 12 and 13 (noise) aren't used
                if n == 0 || band + n > max || book == 12 || book == 13 {
                    return None;
                }
                if book != 0 {
                    scaled += n;
                }
                band += n;
            }
        }
        for _ in 0..scaled {
            self.skip_scale()?;
        }
        Some(())
    }

    /// `tns_data()`.
    fn noise_shaping(&mut self, short: bool) -> Option<()> {
        for _ in 0..if short { 8 } else { 1 } {
            let filters = self.get(if short { 1 } else { 2 })?;
            if filters == 0 {
                continue;
            }
            let resolution = self.get(1)?;
            for _ in 0..filters {
                self.get(if short { 4 } else { 6 })?;
                let order = self.get(if short { 3 } else { 5 })?;
                if order > 0 {
                    self.get(1)?;
                    let compress = self.get(1)?;
                    self.get((order * (3 + resolution - compress)) as usize)?;
                }
            }
        }
        Some(())
    }
}

/// One audio frame; `crc`: its CRC from the super frame, over all but the
/// spectrum. None: broken.
fn frame(octets: &[u8], crc: u8) -> Option<Vec<u8>> {
    let all: Vec<u8> = bits(octets).collect();
    let mut p = Parser {
        r: Reader(&all),
        all: all.len(),
    };
    // aac_scalable_main_header
    p.get(1)?;
    let short = p.get(2)? == 2;
    p.get(1)?;
    let (max, groups);
    if short {
        max = p.get(4)?;
        groups = 1 + (!p.get(7)? & 0x7f).count_ones() as usize;
    } else {
        max = p.get(6)?;
        groups = 1;
    }
    let ics = p.at();
    let shaped = p.get(1)? == 1;
    if p.get(1)? == 1 {
        return None; // long term prediction
    }
    let gain = p.at();
    p.get(8)?;
    let sections = p.at();
    p.sections(short, max as usize, groups)?;
    let lengths = p.at();
    let coded = p.get(14)? as usize;
    p.get(6)?;
    let noise = p.at();
    if shaped {
        p.noise_shaping(short)?;
    }
    let spectrum = p.at();
    // (8 bits of CRC let some of the broken ones through: what doesn't add
    // up isn't good either)
    if spectrum + coded > all.len() || crc8(all[..spectrum].iter().copied()) != crc as u32 {
        return None;
    }
    let mut out = vec![0; 4]; // the element's tag
    out.extend(&all[gain..sections]);
    out.extend(&all[..ics]);
    if !short {
        out.push(0); // no prediction
    }
    out.extend(&all[sections..lengths]);
    out.extend([0, shaped as u8, 0]); // no pulses, no gain control
    out.extend(&all[lengths..noise]);
    // what follows the spectrum is filling (or SBR, elsewhere): a decoder
    // would take it for an extension
    out.extend(&all[noise..spectrum + coded]);
    let end = out.len().next_multiple_of(8);
    out.resize(end, 0);
    Some(
        out.chunks(8)
            .map(|b| b.iter().fold(0, |a, b| a << 1 | b))
            .collect(),
    )
}

/// The frames of an audio super frame (`aac_super_frame`): `f(frame,
/// whether it is good)`; an empty one for each that isn't.
pub fn super_frame(s: &[u8], audio: &Audio, f: &mut dyn FnMut(&[u8], bool)) {
    let n = match audio.rate {
        12_000 => 5,
        24_000 => 10,
        _ => return,
    };
    let header = ((n - 1) * 12usize).div_ceil(8);
    let Some(payload) = s.get(header + n..) else {
        return;
    };
    let all: Vec<u8> = bits(&s[..header]).collect();
    let mut r = Reader(&all);
    let mut borders = vec![0];
    for _ in 1..n {
        borders.push(r.get(12) as usize);
    }
    borders.push(payload.len());
    for i in 0..n {
        let part = (borders[i] <= borders[i + 1])
            .then(|| payload.get(borders[i]..borders[i + 1]))
            .flatten();
        match part.and_then(|p| frame(p, s[header + i])) {
            Some(v) => f(&v, true),
            None => f(&[], false),
        }
    }
}

impl Audio {
    /// Whether the audio's coding is one that this makes frames of.
    pub fn supported(&self) -> bool {
        match self.coding {
            Coding::XheAac => self.surround == 0,
            Coding::Aac => self.mode == 0 && !self.sbr && self.rate > 0 && self.rate < 48_000,
            Coding::Other => false,
        }
    }
}

/// AudioSpecificConfig: ER AAC-LC, mono, 960 samples, with the two of the
/// resilience tools.
pub fn specific_config(audio: &Audio) -> Option<Vec<u8>> {
    if audio.coding != Coding::Aac || !audio.supported() {
        return None;
    }
    let index = if audio.rate == 12_000 { 9 } else { 6 };
    // object 17 (5 bits), rate (4), channels (4), 960, no core, extension;
    // section, no scale factor, spectrum; no more; no error protection (2)
    let v: u32 = 17 << 19 | index << 15 | 1 << 11 | 0b101 << 8 | 0b1010 << 4;
    Some(v.to_be_bytes()[1..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(b: &mut Vec<u8>, v: u32, n: usize) {
        b.extend((0..n).rev().map(|i| (v >> i & 1) as u8));
    }
    fn octets(b: &[u8]) -> Vec<u8> {
        let mut b = b.to_vec();
        b.resize(b.len().next_multiple_of(8), 0);
        b.chunks(8)
            .map(|c| c.iter().fold(0, |a, b| a << 1 | b))
            .collect()
    }

    /// A long block of three bands: codebook 0, then 11 with a scale factor,
    /// then two bands' section of codebook 5; and 9 bits of spectrum.
    fn made() -> (Vec<u8>, u8, Vec<u8>) {
        let mut b = Vec::new();
        put(&mut b, 0b0001, 4); // reserved, only long, sine or not
        put(&mut b, 4, 6);
        put(&mut b, 0b10, 2); // noise shaping, no prediction
        put(&mut b, 100, 8);
        put(&mut b, 0, 5);
        put(&mut b, 1, 5);
        put(&mut b, 16, 5);
        put(&mut b, 5, 5);
        put(&mut b, 2, 5);
        put(&mut b, 0b0, 1); // 60
        put(&mut b, 0b1011, 4); // 58
        put(&mut b, 0b11110111, 8); // 68
        put(&mut b, 9, 14);
        put(&mut b, 9, 6);
        put(&mut b, 1, 2); // one filter
        put(&mut b, 1, 1); // 4 bits a coefficient
        put(&mut b, 3, 6);
        put(&mut b, 2, 5);
        put(&mut b, 0b01, 2); // compressed: 3
        put(&mut b, 0b10_1110, 6);
        let crc = crc8(b.iter().copied()) as u8;
        put(&mut b, 0b1_0110_1101, 9);
        let mut e = Vec::new();
        put(&mut e, 0, 4);
        put(&mut e, 100, 8);
        put(&mut e, 0b0001, 4);
        put(&mut e, 4, 6);
        put(&mut e, 0, 1);
        put(&mut e, 0b0_0000_0000_1100_0000_1010_0010, 25);
        put(&mut e, 0b0_1011_1111_0111, 13);
        put(&mut e, 0b010, 3);
        put(&mut e, 9 << 6 | 9, 20);
        put(&mut e, 0b01_1000_0110_0010_0110_1110, 22);
        put(&mut e, 0b1_0110_1101, 9);
        (octets(&b), crc, octets(&e))
    }

    #[test]
    fn parts_in_their_new_order() {
        let (mut b, crc, want) = made();
        b.extend([0xff; 3]); // filling
        assert_eq!(frame(&b, crc), Some(want));
        assert_eq!(frame(&b, crc ^ 1), None);
        assert_eq!(frame(&b[..b.len() - 4], crc), None);
    }

    #[test]
    fn a_super_frame() {
        let (b, crc, want) = made();
        let mut s = Vec::new();
        let n = b.len() as u32;
        for i in 1..5 {
            put(&mut s, i * n, 12);
        }
        let mut s = octets(&s);
        s.extend([crc, crc, crc ^ 4, crc, crc]);
        (0..5).for_each(|_| s.extend(&b));
        let audio = Audio {
            stream: 0,
            coding: Coding::Aac,
            sbr: false,
            mode: 0,
            rate: 12_000,
            text: false,
            surround: 0,
            config: Vec::new(),
        };
        let mut got = Vec::new();
        super_frame(&s, &audio, &mut |f, ok| got.push((f.to_vec(), ok)));
        assert_eq!(got.len(), 5);
        for (i, g) in got.iter().enumerate() {
            assert_eq!(g.1, i != 2);
            assert_eq!(g.0, if g.1 { want.clone() } else { vec![] });
        }
        assert_eq!(specific_config(&audio).unwrap(), [0x8c, 0x8d, 0xa0]);
    }
}
