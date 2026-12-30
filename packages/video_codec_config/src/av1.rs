//! AV1: the `AV1CodecConfigurationRecord` (`av1C`, AV1-ISOBMFF §2.3) and the sequence header.

use moosicbox_video_pipeline_models::{
    CodecConfig, ColorInfo, ColorPrimaries, ColorRange, MatrixCoefficients, TransferCharacteristics,
};

use crate::{ConfigError, bits::BitReader, push_unique, take_byte};

/// `obu_type` of a sequence header.
pub const OBU_SEQUENCE_HEADER: u8 = 1;
/// `obu_type` of a temporal delimiter.
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
/// `obu_type` of a tile list.
pub const OBU_TILE_LIST: u8 = 8;
/// `obu_type` of padding.
pub const OBU_PADDING: u8 = 15;

/// One open bitstream unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obu<'a> {
    /// `obu_type`.
    pub kind: u8,
    /// The header byte, without the size flag's meaning applied.
    header: u8,
    /// The extension byte (temporal and spatial layer), if any.
    extension: Option<u8>,
    /// What the header describes.
    pub payload: &'a [u8],
}

impl Obu<'_> {
    /// Appends the unit with an explicit size (`obu_has_size_field`).
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Invalid`] if the payload is longer than the format allows
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), ConfigError> {
        out.push(self.header | 2);
        out.extend(self.extension);
        let mut size =
            u32::try_from(self.payload.len()).map_err(|_| ConfigError::Invalid("OBU too long"))?;
        loop {
            let byte = (size & 0x7F) as u8;
            size >>= 7;
            if size == 0 {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
        out.extend_from_slice(self.payload);
        Ok(())
    }
}

/// The OBUs of a temporal unit in the low-overhead format. A unit without a size, which can
/// only be the last, takes the rest.
///
/// # Errors
///
/// * [`ConfigError::Truncated`] if a unit runs past the end
/// * [`ConfigError::Invalid`] if a header has its forbidden bit set, or a size is above 32 bits
pub fn obus(mut data: &[u8]) -> Result<Vec<Obu<'_>>, ConfigError> {
    let mut units = Vec::new();
    while !data.is_empty() {
        let header = take_byte(&mut data)?;
        if header & 0x80 != 0 {
            return Err(ConfigError::Invalid("OBU forbidden bit"));
        }
        let extension = if header & 4 != 0 {
            Some(take_byte(&mut data)?)
        } else {
            None
        };
        let size = if header & 2 != 0 {
            leb128(&mut data)?
        } else {
            data.len()
        };
        let (payload, rest) = data.split_at_checked(size).ok_or(ConfigError::Truncated)?;
        data = rest;
        units.push(Obu {
            kind: (header >> 3) & 0xF,
            header,
            extension,
            payload,
        });
    }
    Ok(units)
}

fn leb128(data: &mut &[u8]) -> Result<usize, ConfigError> {
    let mut value = 0_u64;
    for shift in 0..8 {
        let byte = take_byte(data)?;
        value |= u64::from(byte & 0x7F) << (shift * 7);
        if byte & 0x80 == 0 {
            return u32::try_from(value)
                .ok()
                .and_then(|value| usize::try_from(value).ok())
                .ok_or(ConfigError::Invalid("OBU size above 32 bits"));
        }
    }
    Err(ConfigError::Invalid("OBU size above 8 bytes"))
}

/// What a sequence header says about the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SequenceHeader {
    /// `seq_profile`: 0 for Main.
    pub profile: u8,
    /// `seq_level_idx` of the first operating point.
    pub level_idx: u8,
    /// `seq_tier` of the first operating point.
    pub high_tier: bool,
    /// Bits per sample: 8, 10 or 12.
    pub bit_depth: u8,
    /// Whether there is no chroma.
    pub monochrome: bool,
    /// The chroma subsampling (horizontal, vertical); both for 4:2:0.
    pub subsampling: (bool, bool),
    /// `chroma_sample_position`.
    pub chroma_sample_position: u8,
    /// The largest frame width.
    pub width: u32,
    /// The largest frame height.
    pub height: u32,
    /// The colour signalled.
    pub color: ColorInfo,
}

impl SequenceHeader {
    /// Reads the payload of a sequence header OBU (AV1 §5.5).
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] if it ends too early
    /// * [`ConfigError::Invalid`] if the profile is reserved
    pub fn parse(payload: &[u8]) -> Result<Self, ConfigError> {
        let mut reader = BitReader::new(payload);
        let profile = reader.small(3)?;
        if profile > 2 {
            return Err(ConfigError::Invalid("reserved AV1 profile"));
        }
        reader.flag()?; // still_picture
        let reduced = reader.flag()?;
        let (level_idx, high_tier) = if reduced {
            (reader.small(5)?, false)
        } else {
            operating_points(&mut reader)?
        };
        let width_bits = reader.bits(4)? + 1;
        let height_bits = reader.bits(4)? + 1;
        let width = reader.bits(width_bits)? + 1;
        let height = reader.bits(height_bits)? + 1;
        if !reduced && reader.flag()? {
            reader.skip(7)?; // frame id lengths
        }
        reader.skip(3)?; // 128x128 superblocks, filter intra, intra edge filter
        if !reduced {
            reader.skip(4)?; // interintra, masked compound, warped motion, dual filter
            let order_hint = reader.flag()?;
            if order_hint {
                reader.skip(2)?; // jnt_comp, ref_frame_mvs
            }
            // seq_choose_screen_content_tools, else seq_force_screen_content_tools
            let screen_content = reader.flag()? || reader.flag()?;
            if screen_content && !reader.flag()? {
                reader.flag()?; // seq_force_integer_mv
            }
            if order_hint {
                reader.skip(3)?;
            }
        }
        reader.skip(3)?; // superres, cdef, restoration

        let high_bit_depth = reader.flag()?;
        let twelve = profile == 2 && high_bit_depth && reader.flag()?;
        let monochrome = profile != 1 && reader.flag()?;
        let mut codes = [2; 3];
        if reader.flag()? {
            for code in &mut codes {
                *code = reader.small(8)?;
            }
        }
        // sRGB implies full-range 4:4:4.
        let srgb = !monochrome && codes == [1, 13, 0];
        let full_range = srgb || reader.flag()?;
        let subsampling = if monochrome {
            (true, true)
        } else if srgb {
            (false, false)
        } else {
            match profile {
                0 => (true, true),
                1 => (false, false),
                _ if twelve => {
                    let horizontal = reader.flag()?;
                    (horizontal, horizontal && reader.flag()?)
                }
                _ => (true, false),
            }
        };
        let chroma_sample_position = if !monochrome && subsampling == (true, true) {
            reader.small(2)?
        } else {
            0
        };
        Ok(Self {
            profile,
            level_idx,
            high_tier,
            bit_depth: match (high_bit_depth, twelve) {
                (false, _) => 8,
                (true, false) => 10,
                (true, true) => 12,
            },
            monochrome,
            subsampling,
            chroma_sample_position,
            width,
            height,
            color: ColorInfo {
                primaries: ColorPrimaries::from_h273(codes[0]),
                transfer: TransferCharacteristics::from_h273(codes[1]),
                matrix: MatrixCoefficients::from_h273(codes[2]),
                range: if full_range {
                    ColorRange::Full
                } else {
                    ColorRange::Limited
                },
            },
        })
    }
}

/// Reads the timing and operating points; returns the first point's level and tier.
fn operating_points(reader: &mut BitReader<'_>) -> Result<(u8, bool), ConfigError> {
    let mut delay_bits = None;
    if reader.flag()? {
        reader.skip(64)?; // num_units_in_display_tick, time_scale
        if reader.flag()? {
            reader.ue()?; // num_ticks_per_picture_minus_1
        }
        if reader.flag()? {
            delay_bits = Some(reader.bits(5)? as usize + 1);
            reader.skip(32 + 5 + 5)?;
        }
    }
    let display_delay = reader.flag()?;
    let points = reader.bits(5)? + 1;
    let mut first = None;
    for _ in 0..points {
        reader.skip(12)?; // operating_point_idc
        let level = reader.small(5)?;
        let high_tier = level > 7 && reader.flag()?;
        if let Some(bits) = delay_bits
            && reader.flag()?
        {
            reader.skip(2 * bits + 1)?;
        }
        if display_delay && reader.flag()? {
            reader.skip(4)?;
        }
        first.get_or_insert((level, high_tier));
    }
    first.ok_or(ConfigError::Missing("an operating point"))
}

/// An `AV1CodecConfigurationRecord`: the sequence header a decoder needs before the first
/// sample.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Av1Config {
    /// What the sequence header says.
    pub sequence: SequenceHeader,
    /// The sequence header OBU, with its size.
    pub obu: Vec<u8>,
}

impl Av1Config {
    /// The configuration of the sequence header in a temporal unit (or just the header OBU).
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Missing`] without a sequence header
    /// * [`ConfigError::Invalid`] if there are two different ones, or one is malformed
    /// * [`ConfigError::Truncated`] if the data ends too early
    pub fn from_temporal_unit(data: &[u8]) -> Result<Self, ConfigError> {
        let mut headers = Vec::new();
        for unit in obus(data)? {
            if unit.kind == OBU_SEQUENCE_HEADER {
                let mut bytes = Vec::new();
                unit.write(&mut bytes)?;
                push_unique(&mut headers, &bytes);
            }
        }
        if headers.len() > 1 {
            return Err(ConfigError::Invalid("two sequence headers"));
        }
        let obu = headers
            .pop()
            .ok_or(ConfigError::Missing("sequence header"))?;
        let sequence = SequenceHeader::parse(obus(&obu)?[0].payload)?;
        Ok(Self { sequence, obu })
    }

    /// Writes the record.
    #[must_use]
    pub fn to_codec_config(&self) -> CodecConfig {
        let sequence = &self.sequence;
        let mut out = vec![
            0x81, // marker, version
            (sequence.profile << 5) | sequence.level_idx,
            (u8::from(sequence.high_tier) << 7)
                | (u8::from(sequence.bit_depth > 8) << 6)
                | (u8::from(sequence.bit_depth > 10) << 5)
                | (u8::from(sequence.monochrome) << 4)
                | (u8::from(sequence.subsampling.0) << 3)
                | (u8::from(sequence.subsampling.1) << 2)
                | sequence.chroma_sample_position,
            0, // no initial presentation delay
        ];
        out.extend_from_slice(&self.obu);
        CodecConfig::Av1(out)
    }

    /// Reads a record.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] if the record ends too early
    /// * [`ConfigError::Invalid`] if its version is not 1 or its sequence header is malformed
    /// * [`ConfigError::Missing`] if it holds no sequence header
    pub fn parse(record: &[u8]) -> Result<Self, ConfigError> {
        let (fixed, units) = record
            .split_first_chunk::<4>()
            .ok_or(ConfigError::Truncated)?;
        if fixed[0] != 0x81 {
            return Err(ConfigError::Invalid("av1C version"));
        }
        Self::from_temporal_unit(units)
    }
}

/// A temporal unit as an MP4 sample.
///
/// Every OBU gets a size. Temporal delimiters, tile lists and padding, which samples should
/// not hold, are left out. The sequence header stays: a sync sample may repeat it, and
/// decoders that join there want it.
///
/// # Errors
///
/// * [`ConfigError::Truncated`] or [`ConfigError::Invalid`] if the unit is malformed
/// * [`ConfigError::Missing`] if nothing is left
pub fn sample(temporal_unit: &[u8]) -> Result<Vec<u8>, ConfigError> {
    let mut out = Vec::with_capacity(temporal_unit.len());
    for unit in obus(temporal_unit)? {
        if !matches!(
            unit.kind,
            OBU_TEMPORAL_DELIMITER | OBU_TILE_LIST | OBU_PADDING
        ) {
            unit.write(&mut out)?;
        }
    }
    if out.is_empty() {
        return Err(ConfigError::Missing("a coded frame"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// The start of a temporal unit by SVT-AV1: a delimiter and the sequence header of an
    /// 854x480 Main stream.
    const HEADERS: &[u8] = &[
        0x12, 0x00, 0x0A, 0x0B, 0x00, 0x00, 0x00, 0x24, 0xC6, 0xAB, 0xDF, 0x1A, 0xBE, 0x40, 0x10,
    ];
    const FRAME: &[u8] = &[0x32, 0x03, 0x10, 0x20, 0x30];

    #[test]
    fn sequence_header_is_read() {
        let config = Av1Config::from_temporal_unit(HEADERS).unwrap();
        let sequence = config.sequence;
        assert_eq!((sequence.width, sequence.height), (854, 480));
        assert_eq!((sequence.profile, sequence.high_tier), (0, false));
        assert_eq!(sequence.bit_depth, 8);
        assert!(!sequence.monochrome);
        assert_eq!(sequence.subsampling, (true, true));
        assert_eq!(sequence.color, ColorInfo::default());
    }

    #[test]
    fn record_round_trips() {
        let config = Av1Config::from_temporal_unit(&[HEADERS, FRAME].concat()).unwrap();
        let record = config.to_codec_config();
        let bytes = record.bytes();
        assert_eq!(bytes[0], 0x81);
        assert_eq!(bytes[2] & 0xFC, 0x0C);
        assert_eq!(&bytes[4..], &HEADERS[2..]);
        assert_eq!(Av1Config::parse(bytes).unwrap(), config);
        for length in 0..bytes.len() - 1 {
            assert!(Av1Config::parse(&bytes[..length]).is_err(), "{length}");
        }
        let mut wrong = bytes.to_vec();
        wrong[0] = 0x82;
        assert!(Av1Config::parse(&wrong).is_err());
    }

    #[test]
    fn malformed_units_are_errors() {
        assert_eq!(
            Av1Config::from_temporal_unit(FRAME),
            Err(ConfigError::Missing("sequence header"))
        );
        assert_eq!(
            obus(&[0x80]),
            Err(ConfigError::Invalid("OBU forbidden bit"))
        );
        assert_eq!(obus(&[0x32, 5, 0]), Err(ConfigError::Truncated));
        assert_eq!(obus(&[0x36]), Err(ConfigError::Truncated));
        assert!(obus(&[0x32, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        let mut other = HEADERS[2..].to_vec();
        other[5] ^= 1;
        assert!(Av1Config::from_temporal_unit(&[HEADERS, &other].concat()).is_err());
        for position in 4..HEADERS.len() {
            for value in 0..=255 {
                let mut unit = HEADERS.to_vec();
                unit[position] = value;
                let _ = Av1Config::from_temporal_unit(&unit);
            }
        }
    }

    #[test]
    fn samples_drop_delimiters_and_add_sizes() {
        // The last unit has no size of its own.
        let unit = [HEADERS, &[0x7A, 1, 0x80], &[0x30, 0x10, 0x20, 0x30]].concat();
        assert_eq!(sample(&unit).unwrap(), [&HEADERS[2..], FRAME].concat());
        assert!(sample(&[0x12, 0]).is_err());
        let long = Obu {
            kind: 6,
            header: 0x30,
            extension: Some(0x20),
            payload: &[7; 300],
        };
        let mut bytes = Vec::new();
        long.write(&mut bytes).unwrap();
        assert_eq!(&bytes[..4], [0x32, 0x20, 0xAC, 0x02]);
    }
}
