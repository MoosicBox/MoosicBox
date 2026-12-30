//! Hand-built MPEG-1/2 bitstreams: headers, flat intra blocks, and motion vectors, written from
//! the standard's tables and independent of the decoder's.
#![allow(dead_code)] // each test binary uses its part

/// Bits, most significant first.
#[derive(Default)]
pub struct Bits {
    bytes: Vec<u8>,
    used: usize,
}

impl Bits {
    pub fn put(&mut self, value: u32, count: usize) -> &mut Self {
        for i in (0..count).rev() {
            self.bit(value >> i & 1 == 1);
        }
        self
    }

    /// Writes a code given as in the standard's tables, spaces ignored.
    pub fn code(&mut self, code: &str) -> &mut Self {
        for bit in code.bytes().filter(|&bit| bit != b' ') {
            self.bit(bit == b'1');
        }
        self
    }

    fn bit(&mut self, bit: bool) {
        if self.used.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if bit {
            *self.bytes.last_mut().unwrap() |= 0x80 >> (self.used % 8);
        }
        self.used += 1;
    }

    pub fn unit(&self, code: u8) -> Vec<u8> {
        [&[0, 0, 1, code], self.bytes.as_slice()].concat()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    I = 1,
    P = 2,
    B = 3,
    D = 4,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Structure {
    Top = 1,
    Bottom = 2,
    Frame = 3,
}

#[derive(Clone, Copy)]
pub struct Sequence {
    pub width: u32,
    pub height: u32,
    pub progressive: bool,
    pub low_delay: bool,
}

impl Sequence {
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            progressive: false,
            low_delay: false,
        }
    }

    /// The header alone, which makes the stream MPEG-1.
    pub fn mpeg1(self) -> Vec<u8> {
        let mut bits = Bits::default();
        bits.put(self.width, 12).put(self.height, 12);
        // Square samples (code 1 in both standards), 29.97 Hz, 1 Mbit/s.
        bits.put(1, 4)
            .put(4, 4)
            .put(2_500, 18)
            .put(1, 1)
            .put(20, 10);
        bits.put(0, 3).unit(0xb3)
    }

    pub fn bytes(self) -> Vec<u8> {
        let mut bits = Bits::default();
        bits.put(1, 4).put(0x48, 8).put(self.progressive.into(), 1);
        bits.put(1, 2).put(0, 4).put(0, 12).put(1, 1).put(0, 8);
        bits.put(self.low_delay.into(), 1).put(0, 7);
        [self.mpeg1(), bits.unit(0xb5)].concat()
    }
}

pub fn group(closed: bool, broken: bool) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.put(0x1000, 25)
        .put(closed.into(), 1)
        .put(broken.into(), 1);
    bits.unit(0xb8)
}

#[derive(Clone, Copy)]
pub struct Picture {
    pub kind: Kind,
    pub structure: Structure,
    pub temporal_reference: u32,
    pub top_field_first: bool,
    pub repeat_first_field: bool,
    pub progressive_frame: bool,
    pub frame_pred_frame_dct: bool,
}

impl Picture {
    pub const fn new(kind: Kind, structure: Structure, temporal_reference: u32) -> Self {
        Self {
            kind,
            structure,
            temporal_reference,
            top_field_first: matches!(structure, Structure::Frame),
            repeat_first_field: false,
            progressive_frame: false,
            frame_pred_frame_dct: false,
        }
    }

    /// The header alone (MPEG-1).
    pub fn mpeg1(self) -> Vec<u8> {
        let mut bits = Bits::default();
        bits.put(self.temporal_reference, 10)
            .put(self.kind as u32, 3)
            .put(0xffff, 16);
        if matches!(self.kind, Kind::P | Kind::B) {
            bits.put(0b0_001, 4);
        }
        if self.kind == Kind::B {
            bits.put(0b0_001, 4);
        }
        bits.put(0, 1).unit(0x00)
    }

    pub fn bytes(self) -> Vec<u8> {
        let mut bits = Bits::default();
        let forward = matches!(self.kind, Kind::P | Kind::B);
        let f_code = |used: bool| if used { 0x11 } else { 0xff };
        bits.put(8, 4)
            .put(f_code(forward), 8)
            .put(f_code(self.kind == Kind::B), 8)
            .put(0, 2)
            .put(self.structure as u32, 2)
            .put(self.top_field_first.into(), 1)
            .put(self.frame_pred_frame_dct.into(), 1)
            .put(0, 4) // concealment, q_scale_type, intra_vlc_format, alternate_scan
            .put(self.repeat_first_field.into(), 1)
            .put(self.progressive_frame.into(), 1)
            .put(self.progressive_frame.into(), 1)
            .put(0, 1);
        [self.mpeg1(), bits.unit(0xb5)].concat()
    }
}

/// Writes macroblocks of one slice, keeping the DC predictors.
pub struct Slice {
    pub bits: Bits,
    row: u8,
    dc: [i32; 3],
}

impl Slice {
    pub fn new(row: u8) -> Self {
        let mut bits = Bits::default();
        bits.put(4, 5).put(0, 1); // quantiser_scale_code, extra_bit_slice
        Self {
            bits,
            row,
            dc: [128; 3],
        }
    }

    /// An intra macroblock's block with the flat value `value`.
    pub fn flat_block(&mut self, component: usize, value: u8) {
        const LUMA: [&str; 9] = [
            "100", "00", "01", "101", "110", "1110", "11110", "111110", "1111110",
        ];
        const CHROMA: [&str; 9] = [
            "00", "01", "10", "110", "1110", "11110", "111110", "1111110", "11111110",
        ];
        let difference = i32::from(value) - self.dc[component];
        self.dc[component] = value.into();
        let size = (i32::BITS - difference.abs().leading_zeros()) as usize;
        self.bits.code(if component == 0 {
            LUMA[size]
        } else {
            CHROMA[size]
        });
        let coded = if difference < 0 {
            difference + (1 << size) - 1
        } else {
            difference
        };
        self.bits.put(coded.cast_unsigned(), size);
    }

    /// A 4:2:0 intra macroblock right after the last one, from its six blocks' values.
    /// `field_dct` is written when the picture has the flag.
    pub fn intra(&mut self, kind: Kind, field_dct: Option<bool>, blocks: [u8; 6]) {
        self.bits.code("1"); // macroblock_address_increment
        self.bits.code(match kind {
            Kind::I | Kind::D => "1",
            Kind::P | Kind::B => "00011",
        });
        if let Some(field_dct) = field_dct {
            self.bits.put(field_dct.into(), 1);
        }
        for (i, value) in blocks.into_iter().enumerate() {
            self.flat_block(i.saturating_sub(3), value);
            if kind != Kind::D {
                self.bits.code("10"); // end of block
            }
        }
        if kind == Kind::D {
            self.bits.code("1"); // end_of_macroblock
        }
    }

    /// One component of a motion vector, coded with `f_code` 1.
    pub fn motion(&mut self, delta: i32) {
        const CODES: [&str; 17] = [
            "1",
            "01",
            "001",
            "0001",
            "0000 11",
            "0000 101",
            "0000 100",
            "0000 011",
            "0000 0101 1",
            "0000 0101 0",
            "0000 0100 1",
            "0000 0100 01",
            "0000 0100 00",
            "0000 0011 11",
            "0000 0011 10",
            "0000 0011 01",
            "0000 0011 00",
        ];
        self.bits.code(CODES[delta.unsigned_abs() as usize]);
        if delta != 0 {
            self.bits.put((delta < 0).into(), 1);
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.bits.unit(self.row + 1)
    }
}

/// An intra picture (or field) of `mb_width`×`mb_height` macroblocks filled with `value`.
pub fn flat_picture(picture: Picture, mb_width: usize, mb_height: u8, value: u8) -> Vec<u8> {
    let has_dct_type = picture.structure == Structure::Frame && !picture.frame_pred_frame_dct;
    let mut bytes = picture.bytes();
    for row in 0..mb_height {
        let mut slice = Slice::new(row);
        for _ in 0..mb_width {
            slice.intra(picture.kind, has_dct_type.then_some(false), [value; 6]);
        }
        bytes.extend(slice.bytes());
    }
    bytes
}

/// A small deterministic generator (xorshift).
pub struct Random(pub u32);

impl Random {
    pub const fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    pub const fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }
}
