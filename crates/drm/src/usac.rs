// SPDX-License-Identifier: GPL-3.0-or-later
//! xHE-AAC's configuration as DRM sends it (`xHEAACStaticConfig`, clause
//! 5.3.2: only what isn't fixed in DRM) to what a decoder expects: MPEG-4's
//! AudioSpecificConfig with ISO/IEC 23003-3's UsacConfig.

use crate::info::{Audio, Coding, Reader};

struct Copy<'a> {
    from: Reader<'a>,
    to: Vec<u8>,
}

impl Copy<'_> {
    fn put(&mut self, v: u32, n: usize) {
        self.to.extend((0..n).rev().map(|i| (v >> i & 1) as u8));
    }
    /// From one to the other.
    fn copy(&mut self, n: usize) -> u32 {
        let v = self.from.get(n);
        self.put(v, n);
        v
    }
    /// `escapedValue()`.
    fn escaped(&mut self, sizes: [usize; 3]) -> u32 {
        let mut sum = 0;
        for n in sizes {
            if n == 0 {
                break;
            }
            let v = self.copy(n);
            sum += v;
            if v != (1 << n) - 1 {
                break;
            }
        }
        sum
    }

    fn sbr(&mut self) {
        self.copy(3); // harmonicSBR, bs_interTes, bs_pvc
        self.copy(8); // start and stop frequency
        let (one, two) = (self.copy(1), self.copy(1));
        self.copy(5 * one as usize);
        self.copy(6 * two as usize);
    }

    fn mps212(&mut self, residual: bool) {
        self.copy(6); // bsFreqRes, bsFixedGainDMX
        let shaped = self.from.get(1);
        self.put(3 * shaped, 2); // bsTempShapeConfig
        self.put(0, 2); // bsDecorrConfig
        self.copy(2); // bsHighRateMode, bsPhaseCoding
        if self.copy(1) == 1 {
            self.copy(5);
        }
        if residual {
            self.copy(6);
        }
    }
}

/// MPEG's index of a sampling rate.
fn rate_index(hz: u32) -> Option<u32> {
    Some(match hz {
        48_000 => 3,
        38_400 => 0x12,
        32_000 => 5,
        24_000 => 6,
        19_200 => 0x17,
        16_000 => 8,
        12_000 => 9,
        9600 => 0x1b,
        _ => return None,
    })
}

impl Audio {
    /// The AudioSpecificConfig for a decoder. None: not one that is
    /// understood.
    pub fn specific_config(&self) -> Option<Vec<u8>> {
        if self.coding == Coding::Aac {
            return crate::aac::specific_config(self);
        }
        if self.coding != Coding::XheAac || self.config.is_empty() {
            return None;
        }
        let bits: Vec<u8> = crate::code::bits(&self.config).collect();
        let stereo = self.mode == 2;
        let index = rate_index(self.rate)?;
        let mut c = Copy {
            from: Reader(&bits),
            to: Vec::new(),
        };
        c.put(31, 5);
        c.put(42 - 32, 6);
        if index < 15 {
            c.put(index, 4);
        } else {
            c.put(15, 4);
            c.put(self.rate, 24);
        }
        c.put(1 + stereo as u32, 4);
        // UsacConfig
        c.put(index, 5);
        let frame = c.from.get(2) + 1;
        c.put(frame, 3);
        c.put(1 + stereo as u32, 5);
        // the elements: how many comes first there, after the first here
        let at = c.to.len();
        c.put(stereo as u32, 2);
        c.put(0, 1); // tw_mdct
        c.copy(1); // noiseFilling
        if frame > 1 {
            c.sbr();
        }
        if stereo {
            let config = if frame > 1 {
                c.copy(2)
            } else {
                // the field is there without SBR too
                c.put(0, 2);
                0
            };
            if config > 0 {
                c.mps212(config > 1);
            }
        }
        let first = c.to.split_off(at);
        let extensions = {
            let mut sum = 0;
            for n in [2, 4, 8] {
                let v = c.from.get(n);
                sum += v;
                if v != (1 << n) - 1 {
                    break;
                }
            }
            sum
        };
        if extensions >= 15 {
            return None;
        }
        c.put(extensions, 4);
        c.to.extend(first);
        for _ in 0..extensions {
            c.put(3, 2);
            c.escaped([4, 8, 16]);
            let octets = c.escaped([4, 8, 16]);
            if c.copy(1) == 1 {
                c.escaped([8, 16, 0]);
            }
            c.copy(1);
            c.copy(8 * octets.min(256) as usize);
        }
        if c.copy(1) == 1 {
            let n = c.from.left();
            c.copy(n.min(32));
            for _ in 0..c.from.left() {
                c.copy(1);
            }
        }
        while !c.to.len().is_multiple_of(8) {
            c.to.push(0);
        }
        Some(
            c.to.chunks(8)
                .map(|b| b.iter().fold(0, |a, b| a << 1 | b))
                .collect(),
        )
    }

    /// Hz of the decoder's output and samples of a frame there.
    pub fn output(&self) -> (u32, usize) {
        if self.coding == Coding::Aac {
            return (self.rate, 960);
        }
        let frame = self.config.first().map_or(0, |c| c >> 6);
        let n = [1024, 2048, 2048, 4096][frame as usize];
        (self.rate, n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stations_configuration() {
        // CNR-1 on 5655 kHz, as heard in November 2026
        let a = Audio {
            stream: 0,
            coding: Coding::XheAac,
            sbr: false,
            mode: 0,
            rate: 32_000,
            text: false,
            surround: 0,
            config: vec![112, 154, 232],
        };
        assert_eq!(a.output(), (32_000, 2048));
        let c = a.specific_config().unwrap();
        // object type 42, 32 kHz, mono; 32 kHz, frame length 2, mono
        assert_eq!(c[..4], [0xf9, 0x4a, 0x25, 0x41]);
    }
}
