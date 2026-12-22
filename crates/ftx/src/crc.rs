// SPDX-License-Identifier: GPL-3.0-or-later
//! CRC-14 of FT8/FT4 (polynomial 0x2757): computed over the 77 message
//! bits followed by 5 zero bits, and sent after them (91 bits in all).

const POLY: u16 = 0x2757;

/// The register's change for each byte shifted out of its top.
static TABLE: [u16; 256] = {
    let mut t = [0u16; 256];
    let mut b = 0;
    while b < 256 {
        let mut r = (b as u16) << 6;
        let mut k = 0;
        while k < 8 {
            r = if r & 0x2000 != 0 {
                r << 1 ^ POLY
            } else {
                r << 1
            } & 0x3fff;
            k += 1;
        }
        t[b] = r;
        b += 1;
    }
    t
};

/// CRC of the 77-bit message `m` (bit 76 is sent first).
pub fn crc14(m: u128) -> u16 {
    // 82 bits; the zeros before them change nothing
    let v = (m << 5).to_be_bytes();
    v[5..].iter().fold(0, |r, &b| {
        (r << 8 & 0x3fff) ^ TABLE[(r >> 6 ^ b as u16) as usize & 0xff]
    })
}

/// The 91 bits sent: message and CRC.
pub fn with_crc(m: u128) -> u128 {
    (m << 14) | crc14(m) as u128
}

/// The message of a 91-bit word whose CRC matches.
pub fn check(a91: u128) -> Option<u128> {
    let m = a91 >> 14;
    (crc14(m) as u128 == a91 & 0x3fff).then_some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the division bit by bit.
    #[test]
    fn matches_the_division() {
        let mut m = 1u128;
        for _ in 0..500 {
            m = m.wrapping_mul(0x2_4a3f_19c7_5d31_0b6f_8e21_77d5) ^ (m >> 61);
            let m = m & ((1 << 77) - 1);
            // 82 bits, then 14 zeros
            let mut r = 0u32;
            for i in (0..96).rev() {
                let bit = if i >= 14 { (m << 5) >> (i - 14) & 1 } else { 0 };
                r = r << 1 | bit as u32;
                if r & 0x4000 != 0 {
                    r ^= 0x4000 | POLY as u32;
                }
            }
            assert_eq!(crc14(m) as u32, r, "{m:x}");
        }
    }

    #[test]
    fn matches_ft8code() {
        // ft8code "CQ K1ABC FN42"
        let m = u128::from_str_radix(
            "00000000000000000000000000100000010011011110111100011010100010100001100110001",
            2,
        )
        .unwrap();
        assert_eq!(crc14(m), 0b00101100101110);
        assert_eq!(check(with_crc(m)), Some(m));
        assert_eq!(check(with_crc(m) ^ 1 << 40), None);
    }
}
