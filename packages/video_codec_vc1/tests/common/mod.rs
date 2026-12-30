//! VC-1 streams written by the tests: flat pictures of 2 by 2 macroblocks, whose samples are
//! known without another decoder.

#![allow(dead_code)]

/// Bits as a string of `0` and `1`, where spaces only separate.
#[derive(Default, Clone)]
pub struct Bits(String);

impl Bits {
    pub fn put(&mut self, bits: &str) -> &mut Self {
        self.0.extend(bits.chars().filter(|bit| *bit != ' '));
        self
    }

    pub fn number(&mut self, value: u32, count: usize) -> &mut Self {
        self.put(&format!("{value:0count$b}"))
    }

    /// The bits as a unit with its start code, a stop bit and emulation prevention.
    pub fn unit(&self, kind: u8) -> Vec<u8> {
        let mut bits = format!("{}1", self.0);
        while !bits.len().is_multiple_of(8) {
            bits.push('0');
        }
        let mut unit = vec![0, 0, 1, kind];
        for byte in bits.as_bytes().chunks(8) {
            let byte = byte.iter().fold(0, |byte, bit| byte << 1 | (bit - b'0'));
            if byte <= 3 && unit.len() > 5 && unit.ends_with(&[0, 0]) {
                unit.push(3);
            }
            unit.push(byte);
        }
        unit
    }
}

pub const FRAME: u8 = 0x0d;
pub const FIELD: u8 = 0x0c;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coding {
    Progressive,
    Interlaced,
    Fields,
}

/// What the headers of a stream say.
#[derive(Debug, Clone, Copy)]
pub struct Stream {
    pub width: u32,
    pub height: u32,
    pub interlace: bool,
    /// Factors of range mapping less 9, for luma and chroma.
    pub range_map: [Option<u32>; 2],
    /// Display information: sample aspect 40:33, 24000/1001 frames a second, BT.709.
    pub display: bool,
}

impl Stream {
    pub const PROGRESSIVE: Self = Self {
        width: 32,
        height: 32,
        interlace: false,
        range_map: [None; 2],
        display: false,
    };
    pub const INTERLACED: Self = Self {
        interlace: true,
        ..Self::PROGRESSIVE
    };

    /// The sequence header and the entry point.
    pub fn headers(&self) -> Vec<u8> {
        let mut bits = Bits::default();
        bits.put("11 000 01 00000000 0");
        bits.number(self.width / 2 - 1, 12)
            .number(self.height / 2 - 1, 12);
        // No pulldown, frame counter or interpolation.
        bits.put("0")
            .number(self.interlace.into(), 1)
            .put("0 0 1 0");
        if self.display {
            bits.put("1").number(31, 14).number(31, 14);
            bits.put("1 0101  1 0").number(1, 8).put("0010");
            bits.put("1").number(1, 8).number(1, 8).number(1, 8);
        } else {
            bits.put("0");
        }
        bits.put("0");
        let mut headers = bits.unit(0x0f);
        // A closed entry point with no tools and implicit quantizers.
        let mut bits = Bits::default();
        bits.put("0 1 0 0 0 0 0 00 0 0 00 0");
        for map in self.range_map {
            match map {
                None => bits.put("0"),
                Some(factor) => bits.put("1").number(factor, 3),
            };
        }
        headers.extend(bits.unit(0x0e));
        headers
    }

    /// The first bits of a picture. `kind` is the picture's code, for either field in one.
    pub fn picture(&self, coding: Coding, kind: &str) -> Bits {
        let mut bits = Bits::default();
        if self.interlace {
            bits.put(match coding {
                Coding::Progressive => "0",
                Coding::Interlaced => "10",
                Coding::Fields => "11",
            });
        }
        bits.put(kind);
        if kind != "1111" {
            // No rounding, and how chroma was subsampled.
            bits.put("0");
            if self.interlace {
                bits.put("0");
            }
        }
        bits
    }

    /// An intra picture with luma `level` above grey, as [`shown`] gives it.
    pub fn intra(&self, level: &str) -> Vec<u8> {
        let mut bits = self.picture(Coding::Progressive, "110");
        flat(&mut bits, level, false, 4);
        bits.unit(FRAME)
    }

    /// A P picture that is all skipped. `mode` is its motion mode, with changes of brightness.
    pub fn skipped(&self, mode: &str) -> Vec<u8> {
        let mut bits = self.picture(Coding::Progressive, "0");
        bits.put(QUANTIZER).put(mode).put(ALL_SET).put("00 00");
        bits.put("0 0");
        bits.unit(FRAME)
    }

    /// A B picture halfway between its references, all in direct mode without differences.
    pub fn between(&self) -> Vec<u8> {
        let mut bits = self.picture(Coding::Progressive, "10");
        bits.put("000").put(QUANTIZER).put("1");
        bits.put(ALL_SET).put(ALL_SET).put("00 00").put("0 0");
        bits.unit(FRAME)
    }
}

/// Quantizer 5 without half a step, whose DC step is 8.
pub const QUANTIZER: &str = "00101 0";
/// A bitplane with every flag set: inverted, by rows, none of which has any.
pub const ALL_SET: &str = "1 010 00";
/// One vector in quarter samples, with the quantizer of these streams.
pub const QUARTER: &str = "1";

/// The first DC differences of luma, 4 and 10, and -7 (table 154), and what they come out as.
pub const FOUR: &str = "00101 0";
pub const TEN: &str = "0010010 0";
pub const MINUS_SEVEN: &str = "001100 1";

/// The luma of a picture whose first DC difference is `level`.
pub fn shown(level: &str) -> u8 {
    match level {
        FOUR => 133,
        TEN => 139,
        MINUS_SEVEN => 120,
        _ => panic!("another level"),
    }
}

/// What follows the first bits of an intra picture or field with `count` macroblocks of one
/// luma level.
pub fn flat(bits: &mut Bits, level: &str, interlaced_frame: bool, count: usize) {
    bits.put(QUANTIZER);
    if interlaced_frame {
        bits.put(RAW);
    }
    bits.put(RAW).put("0 0 0");
    for index in 0..count {
        if interlaced_frame {
            // Lines of both fields together.
            bits.put("0");
        }
        // Nothing but DC coefficients, and no prediction of others.
        bits.put("1 0");
        bits.put(if index == 0 { level } else { "1" });
        bits.put("1 1 1  00 00");
    }
}

/// A bitplane that leaves the flags to the macroblocks.
pub const RAW: &str = "0 0000";
