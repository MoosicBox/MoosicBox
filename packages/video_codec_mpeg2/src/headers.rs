//! Sequence, group of pictures, and picture headers with their extensions (6.2.2, 6.2.3).

use moosicbox_video_pipeline_models::{
    ColorInfo, ColorPrimaries, ColorRange, FrameSpec, MatrixCoefficients, PixelFormat, Rational,
    TransferCharacteristics,
};

use crate::{
    bits::BitReader,
    error::DecodeError,
    tables::{DEFAULT_INTRA_MATRIX, ZIGZAG_SCAN},
};

/// The four quantiser matrices, in raster order.
#[derive(Clone, PartialEq, Eq)]
pub struct QuantMatrices {
    pub intra: [u8; 64],
    pub non_intra: [u8; 64],
    pub chroma_intra: [u8; 64],
    pub chroma_non_intra: [u8; 64],
}

impl Default for QuantMatrices {
    fn default() -> Self {
        Self {
            intra: DEFAULT_INTRA_MATRIX,
            non_intra: [16; 64],
            chroma_intra: DEFAULT_INTRA_MATRIX,
            chroma_non_intra: [16; 64],
        }
    }
}

fn read_matrix(reader: &mut BitReader<'_>) -> Option<[u8; 64]> {
    if !reader.flag() {
        return None;
    }
    let mut matrix = [0; 64];
    for at in ZIGZAG_SCAN {
        // Zero is forbidden; 1 keeps such a stream decodable.
        matrix[usize::from(at)] = byte(reader, 8).max(1);
    }
    Some(matrix)
}

impl QuantMatrices {
    /// Reads the luma matrices of a sequence header or quant matrix extension. A luma matrix
    /// also replaces the chroma one, until that is loaded by itself.
    fn read_luma(&mut self, reader: &mut BitReader<'_>) {
        if let Some(matrix) = read_matrix(reader) {
            self.intra = matrix;
            self.chroma_intra = matrix;
        }
        if let Some(matrix) = read_matrix(reader) {
            self.non_intra = matrix;
            self.chroma_non_intra = matrix;
        }
    }

    /// Applies a quant matrix extension, after its identifier.
    pub fn read_extension(&mut self, reader: &mut BitReader<'_>) {
        self.read_luma(reader);
        if let Some(matrix) = read_matrix(reader) {
            self.chroma_intra = matrix;
        }
        if let Some(matrix) = read_matrix(reader) {
            self.chroma_non_intra = matrix;
        }
    }
}

/// Up to 8 bits as a byte.
#[allow(clippy::cast_possible_truncation)] // count is at most 8
fn byte(reader: &mut BitReader<'_>, count: u32) -> u8 {
    reader.read(count) as u8
}

/// A sequence header with its extensions, as read.
#[derive(Clone)]
pub struct SequenceHeader {
    width: u32,
    height: u32,
    aspect_code: u8,
    frame_rate_code: u8,
    bit_rate: u32,
    pub matrices: QuantMatrices,
    extension: Option<SequenceExtension>,
    display: Option<SequenceDisplay>,
}

#[derive(Clone)]
struct SequenceExtension {
    profile_and_level: u8,
    progressive: bool,
    format: PixelFormat,
    low_delay: bool,
    rate_num: u32,
    rate_den: u32,
}

#[derive(Clone)]
struct SequenceDisplay {
    color: ColorInfo,
    width: u32,
    height: u32,
}

impl SequenceHeader {
    pub fn parse(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = BitReader::new(payload);
        let width = reader.read(12);
        let height = reader.read(12);
        let aspect_code = byte(&mut reader, 4);
        let frame_rate_code = byte(&mut reader, 4);
        let bit_rate = reader.read(18);
        reader.read(1 + 10 + 1); // marker, vbv_buffer_size, constrained_parameters_flag
        let mut matrices = QuantMatrices::default();
        matrices.read_luma(&mut reader);
        if reader.overrun() {
            return Err(DecodeError::InvalidSequence("truncated"));
        }
        Ok(Self {
            width,
            height,
            aspect_code,
            frame_rate_code,
            bit_rate,
            matrices,
            extension: None,
            display: None,
        })
    }

    /// Applies a sequence extension, after its identifier.
    pub fn read_extension(&mut self, reader: &mut BitReader<'_>) -> Result<(), DecodeError> {
        let profile_and_level = byte(reader, 8);
        let progressive = reader.flag();
        let format = match reader.read(2) {
            1 => PixelFormat::Yuv420p,
            2 => PixelFormat::Yuv422p,
            3 => PixelFormat::Yuv444p,
            _ => return Err(DecodeError::InvalidSequence("reserved chroma format")),
        };
        let width_high = reader.read(2);
        let height_high = reader.read(2);
        let bit_rate_high = reader.read(12);
        reader.read(1 + 8); // marker, vbv_buffer_size_extension
        let low_delay = reader.flag();
        let rate_num = reader.read(2) + 1;
        let rate_den = reader.read(5) + 1;
        if reader.overrun() {
            return Err(DecodeError::InvalidSequence("truncated extension"));
        }
        self.width = self.width & 0xfff | width_high << 12;
        self.height = self.height & 0xfff | height_high << 12;
        self.bit_rate = self.bit_rate & 0x3_ffff | bit_rate_high << 18;
        self.extension = Some(SequenceExtension {
            profile_and_level,
            progressive,
            format,
            low_delay,
            rate_num,
            rate_den,
        });
        Ok(())
    }

    /// Applies a sequence display extension, after its identifier.
    pub fn read_display(&mut self, reader: &mut BitReader<'_>) {
        reader.read(3); // video_format
        let color = if reader.flag() {
            ColorInfo {
                primaries: ColorPrimaries::from_h273(byte(reader, 8)),
                transfer: TransferCharacteristics::from_h273(byte(reader, 8)),
                matrix: MatrixCoefficients::from_h273(byte(reader, 8)),
                range: ColorRange::Limited,
            }
        } else {
            ColorInfo::default()
        };
        let width = reader.read(14);
        reader.read(1);
        let height = reader.read(14);
        if !reader.overrun() {
            self.display = Some(SequenceDisplay {
                color,
                width,
                height,
            });
        }
    }

    /// The sequence the header and its extensions describe.
    pub fn info(&self) -> Result<SequenceInfo, DecodeError> {
        let format = self
            .extension
            .as_ref()
            .map_or(PixelFormat::Yuv420p, |extension| extension.format);
        let frame = FrameSpec::new(format, self.width, self.height)
            .ok_or(DecodeError::InvalidSequence("zero size"))?
            .with_sample_aspect(self.sample_aspect())
            .with_color(
                self.display
                    .as_ref()
                    .map_or_else(ColorInfo::default, |display| display.color),
            );
        let base_rate = match self.frame_rate_code {
            1 => (24_000, 1_001),
            2 => (24, 1),
            3 => (25, 1),
            4 => (30_000, 1_001),
            5 => (30, 1),
            6 => (50, 1),
            7 => (60_000, 1_001),
            8 => (60, 1),
            _ => return Err(DecodeError::InvalidSequence("reserved frame rate")),
        };
        let (num, den) = self
            .extension
            .as_ref()
            .map_or((1, 1), |extension| (extension.rate_num, extension.rate_den));
        let frame_rate = Rational::new(base_rate.0 * num, base_rate.1 * den)
            .ok_or(DecodeError::InvalidSequence("zero frame rate"))?;
        let extension = self.extension.as_ref();
        Ok(SequenceInfo {
            frame,
            frame_rate,
            mpeg1: extension.is_none(),
            progressive: extension.is_none_or(|extension| extension.progressive),
            low_delay: extension.is_some_and(|extension| extension.low_delay),
            profile_and_level: extension.map(|extension| extension.profile_and_level),
            // MPEG-1 writes an all-ones rate for "variable".
            bit_rate: Some(u64::from(self.bit_rate) * 400)
                .filter(|&rate| rate > 0 && !(extension.is_none() && self.bit_rate == 0x3_ffff)),
        })
    }

    fn sample_aspect(&self) -> Rational {
        if self.extension.is_none() {
            // MPEG-1 codes the pixel's height over its width.
            let height_over_width = match self.aspect_code {
                2 => 6_735,
                3 => 7_031,
                4 => 7_615,
                5 => 8_055,
                6 => 8_437,
                7 => 8_935,
                8 => 9_157,
                9 => 9_815,
                10 => 10_255,
                11 => 10_695,
                12 => 10_950,
                13 => 11_575,
                14 => 12_015,
                _ => 10_000,
            };
            return Rational::new(10_000, height_over_width).unwrap_or(Rational::ONE);
        }
        let (aspect_width, aspect_height) = match self.aspect_code {
            2 => (4, 3),
            3 => (16, 9),
            4 => (221, 100),
            _ => return Rational::ONE,
        };
        // The display aspect belongs to the display area. Widescreen DVDs, however, put the
        // 4:3 pan-scan window (540 of 720 columns) there and mean the whole frame, so an area
        // much smaller than the frame is not used.
        let (width, height) = self
            .display
            .as_ref()
            .map(|display| (display.width, display.height))
            .filter(|&(width, height)| {
                width * 10 >= self.width * 9
                    && height * 10 >= self.height * 9
                    && width * 9 <= self.width * 10
                    && height * 9 <= self.height * 10
            })
            .unwrap_or((self.width, self.height));
        Rational::new(aspect_width * height, aspect_height * width)
            .map_or(Rational::ONE, Rational::reduced)
    }
}

/// What a sequence header and its extensions say about the pictures that follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceInfo {
    /// The shape of decoded frames.
    pub frame: FrameSpec,
    /// Frames per second.
    pub frame_rate: Rational,
    /// Whether this is MPEG-1 (ISO/IEC 11172-2) rather than MPEG-2 video.
    pub mpeg1: bool,
    /// Whether every picture is a progressive frame.
    pub progressive: bool,
    /// Whether the sequence promises to hold no B pictures, so frames need no reordering.
    pub low_delay: bool,
    /// MPEG-2 `profile_and_level_indication` (`0x48` is main profile at main level).
    pub profile_and_level: Option<u8>,
    /// Bits per second, when stated.
    pub bit_rate: Option<u64>,
}

impl SequenceInfo {
    /// Width in macroblocks.
    pub(crate) const fn mb_width(&self) -> usize {
        self.frame.width.get().div_ceil(16) as usize
    }

    /// Height of a frame in macroblocks; even for interlaced sequences, whose fields are whole
    /// macroblocks tall.
    pub(crate) const fn mb_height(&self) -> usize {
        if self.progressive {
            self.frame.height.get().div_ceil(16) as usize
        } else {
            self.frame.height.get().div_ceil(32) as usize * 2
        }
    }
}

/// How a picture is coded (`picture_coding_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PictureType {
    /// Intra-coded: decodable by itself.
    I,
    /// Predicted from an earlier reference picture.
    P,
    /// Predicted from an earlier and a later reference picture; never a reference itself.
    B,
    /// MPEG-1 DC-only picture, for fast visible search.
    D,
}

/// `picture_structure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Structure {
    TopField,
    BottomField,
    Frame,
}

impl Structure {
    /// The field's parity (0 top, 1 bottom), `None` for a frame picture.
    pub const fn parity(self) -> Option<usize> {
        match self {
            Self::TopField => Some(0),
            Self::BottomField => Some(1),
            Self::Frame => None,
        }
    }
}

/// A picture header with its coding extension; for MPEG-1, with the values that mean the same.
#[derive(Clone)]
#[allow(clippy::struct_excessive_bools)] // the bitstream's own flags
pub struct PictureHeader {
    pub temporal_reference: u16,
    pub kind: PictureType,
    /// MPEG-1: vectors are in whole pixels, by direction.
    pub full_pel: [bool; 2],
    /// By direction, then horizontal and vertical.
    pub f_code: [[u8; 2]; 2],
    pub intra_dc_precision: u8,
    pub structure: Structure,
    pub top_field_first: bool,
    pub frame_pred_frame_dct: bool,
    pub concealment_vectors: bool,
    pub non_linear_scale: bool,
    pub intra_vlc_format: bool,
    pub alternate_scan: bool,
    pub repeat_first_field: bool,
    pub progressive_frame: bool,
    /// Whether a picture coding extension was read.
    pub extended: bool,
}

impl PictureHeader {
    pub fn parse(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = BitReader::new(payload);
        #[allow(clippy::cast_possible_truncation)] // 10 bits
        let temporal_reference = reader.read(10) as u16;
        let kind = match reader.read(3) {
            1 => PictureType::I,
            2 => PictureType::P,
            3 => PictureType::B,
            4 => PictureType::D,
            _ => return Err(DecodeError::InvalidPicture("reserved coding type")),
        };
        reader.read(16); // vbv_delay
        let mut full_pel = [false; 2];
        let mut f_code = [[0; 2]; 2];
        let directions = match kind {
            PictureType::I | PictureType::D => 0,
            PictureType::P => 1,
            PictureType::B => 2,
        };
        for direction in 0..directions {
            full_pel[direction] = reader.flag();
            f_code[direction] = [byte(&mut reader, 3); 2];
        }
        if reader.overrun() {
            return Err(DecodeError::InvalidPicture("truncated"));
        }
        Ok(Self {
            temporal_reference,
            kind,
            full_pel,
            f_code,
            intra_dc_precision: 0,
            structure: Structure::Frame,
            top_field_first: true,
            frame_pred_frame_dct: true,
            concealment_vectors: false,
            non_linear_scale: false,
            intra_vlc_format: false,
            alternate_scan: false,
            repeat_first_field: false,
            progressive_frame: true,
            extended: false,
        })
    }

    /// Applies a picture coding extension, after its identifier.
    pub fn read_extension(&mut self, reader: &mut BitReader<'_>) -> Result<(), DecodeError> {
        for f_code in self.f_code.iter_mut().flatten() {
            *f_code = byte(reader, 4);
        }
        self.full_pel = [false; 2];
        self.intra_dc_precision = byte(reader, 2);
        self.structure = match reader.read(2) {
            1 => Structure::TopField,
            2 => Structure::BottomField,
            3 => Structure::Frame,
            _ => return Err(DecodeError::InvalidPicture("reserved picture structure")),
        };
        self.top_field_first = reader.flag();
        self.frame_pred_frame_dct = reader.flag();
        self.concealment_vectors = reader.flag();
        self.non_linear_scale = reader.flag();
        self.intra_vlc_format = reader.flag();
        self.alternate_scan = reader.flag();
        self.repeat_first_field = reader.flag();
        reader.read(1); // chroma_420_type
        self.progressive_frame = reader.flag();
        if reader.overrun() {
            return Err(DecodeError::InvalidPicture("truncated coding extension"));
        }
        self.extended = true;
        Ok(())
    }
}

/// The part of a group of pictures header decoding needs.
#[derive(Debug, Clone, Copy)]
pub struct GroupHeader {
    /// The first B pictures do not refer to the group before.
    pub closed: bool,
    /// The group before was cut away; the first B pictures cannot be decoded.
    pub broken: bool,
}

impl GroupHeader {
    pub fn parse(payload: &[u8]) -> Self {
        let mut reader = BitReader::new(payload);
        reader.read(25); // time_code
        Self {
            closed: reader.flag(),
            broken: reader.flag(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// The sequence header and extension of an NTSC DVD, 16:9, 9.8 Mbit/s.
    const HEADER: [u8; 8] = [0x2d, 0x01, 0xe0, 0x34, 0x17, 0xed, 0x23, 0x80];
    const EXTENSION: [u8; 6] = [0x14, 0x82, 0x00, 0x01, 0x00, 0x00];

    fn dvd() -> SequenceHeader {
        let mut header = SequenceHeader::parse(&HEADER).unwrap();
        let mut reader = BitReader::new(&EXTENSION);
        assert_eq!(reader.read(4), 1);
        header.read_extension(&mut reader).unwrap();
        header
    }

    #[test]
    fn dvd_sequence() {
        let info = dvd().info().unwrap();
        assert_eq!(
            (info.frame.width.get(), info.frame.height.get()),
            (720, 480)
        );
        assert_eq!(info.frame.format, PixelFormat::Yuv420p);
        assert_eq!(info.frame.sample_aspect, Rational::new(32, 27).unwrap());
        assert_eq!(info.frame_rate, Rational::new(30_000, 1_001).unwrap());
        assert!(!info.mpeg1 && !info.progressive && !info.low_delay);
        assert_eq!(info.profile_and_level, Some(0x48));
        assert_eq!(info.bit_rate, Some(9_800_000));
        assert_eq!((info.mb_width(), info.mb_height()), (45, 30));
    }

    #[test]
    fn display_size_sets_the_aspect_unless_it_is_a_pan_scan_window() {
        let with_display = |width, height| {
            let mut header = dvd();
            header.display = Some(SequenceDisplay {
                color: ColorInfo::default(),
                width,
                height,
            });
            header.info().unwrap().frame.sample_aspect
        };
        assert_eq!(with_display(704, 480), Rational::new(40, 33).unwrap());
        assert_eq!(with_display(540, 480), Rational::new(32, 27).unwrap());
        assert_eq!(with_display(0, 0), Rational::new(32, 27).unwrap());
    }

    #[test]
    fn display_extension_carries_colour() {
        let mut header = dvd();
        // video_format 2, colour_description, 5/5/5, 720x576.
        let mut reader = BitReader::new(&[0x50, 0x50, 0x50, 0x50, 0xb4, 0x21, 0x20, 0x00]);
        header.read_display(&mut reader);
        let color = header.info().unwrap().frame.color;
        assert_eq!(color.primaries, ColorPrimaries::Bt470Bg);
        assert_eq!(color.matrix, MatrixCoefficients::Bt470Bg);
        assert_eq!(
            header.display.as_ref().map(|d| (d.width, d.height)),
            Some((720, 576))
        );
        // A truncated one is ignored.
        let mut header = dvd();
        header.read_display(&mut BitReader::new(&[0x50]));
        assert!(header.display.is_none());
    }

    #[test]
    fn mpeg1_sequence() {
        let info = SequenceHeader::parse(&HEADER).unwrap().info().unwrap();
        assert!(info.mpeg1 && info.progressive);
        assert_eq!(
            info.frame.sample_aspect,
            Rational::new(10_000, 7_031).unwrap()
        );
        assert_eq!(info.profile_and_level, None);
    }

    #[test]
    fn malformed_sequences_are_refused() {
        assert_eq!(
            SequenceHeader::parse(&HEADER[..6]).err(),
            Some(DecodeError::InvalidSequence("truncated"))
        );
        let mut zero = HEADER;
        zero[0] = 0;
        zero[1] = 0;
        assert!(SequenceHeader::parse(&zero).unwrap().info().is_err());
        let mut rate = HEADER;
        rate[3] = 0x30;
        assert!(SequenceHeader::parse(&rate).unwrap().info().is_err());
        let mut chroma = BitReader::new(&[0x48, 0x00, 0, 0, 0, 0]);
        assert!(dvd().read_extension(&mut chroma).is_err());
        assert!(
            dvd()
                .read_extension(&mut BitReader::new(&[0x48, 0x20]))
                .is_err()
        );
    }

    #[test]
    fn matrices_load_in_zigzag_order_and_reach_chroma() {
        let mut payload = HEADER.to_vec();
        payload[7] |= 2; // load_intra_quantiser_matrix, then 64 values shifted by one bit
        let mut bits: Vec<u8> = (1..=64).collect();
        bits.push(0);
        let mut carry = payload.pop().unwrap() & 0xfe;
        for value in bits {
            payload.push(carry | value >> 7);
            carry = value << 1;
        }
        let matrices = SequenceHeader::parse(&payload).unwrap().matrices;
        assert_eq!(matrices.intra[..3], [1, 2, 6]);
        assert_eq!(matrices.intra[63], 64);
        assert_eq!(matrices.chroma_intra, matrices.intra);
        assert_eq!(matrices.non_intra, [16; 64]);
    }

    #[test]
    fn malformed_pictures_are_refused() {
        assert!(PictureHeader::parse(&[0x00, 0x28, 0, 0]).is_err()); // type 5
        assert!(PictureHeader::parse(&[0x00]).is_err());
        let mut picture = PictureHeader::parse(&[0x00, 0x08, 0, 0]).unwrap();
        assert_eq!(picture.kind, PictureType::I);
        assert!(
            picture
                .read_extension(&mut BitReader::new(&[0; 4]))
                .is_err()
        );
        assert!(!picture.extended);
    }
}
