//! H.264: the `AVCDecoderConfigurationRecord` (`avcC`, ISO/IEC 14496-15 §5.3.3) and the SPS.

use moosicbox_video_pipeline_models::{CodecConfig, ColorInfo, ColorRange, Rational};

use crate::{
    ConfigError,
    bits::{BitReader, BitWriter, escape, unescape},
    nal::{annex_b_units, push_length_prefixed},
    push_u16_prefixed, push_unique, take_byte, take_u16_prefixed,
};

/// `nal_unit_type` of an IDR slice.
pub const NAL_IDR: u8 = 5;
/// `nal_unit_type` of a sequence parameter set.
pub const NAL_SPS: u8 = 7;
/// `nal_unit_type` of a picture parameter set.
pub const NAL_PPS: u8 = 8;
/// `nal_unit_type` of an access unit delimiter.
pub const NAL_AUD: u8 = 9;
/// `nal_unit_type` of filler data.
pub const NAL_FILLER: u8 = 12;

/// The largest coded dimension accepted (level 6.2 allows 16384 at most).
const MAX_DIMENSION: u32 = 16_384;

/// The `nal_unit_type` of `unit`, 0 when it is empty.
#[must_use]
pub fn nal_type(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |byte| byte & 0x1F)
}

/// Whether an Annex B access unit holds an IDR picture.
#[must_use]
pub fn is_idr(access_unit: &[u8]) -> bool {
    annex_b_units(access_unit).any(|unit| nal_type(unit) == NAL_IDR)
}

/// What a sequence parameter set says about the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpsInfo {
    /// `profile_idc`.
    pub profile_idc: u8,
    /// The constraint set flags byte.
    pub constraints: u8,
    /// `level_idc`.
    pub level_idc: u8,
    /// `chroma_format_idc`: 1 for 4:2:0.
    pub chroma_format_idc: u8,
    /// Bits per luma sample.
    pub bit_depth_luma: u8,
    /// Bits per chroma sample.
    pub bit_depth_chroma: u8,
    /// The width after cropping.
    pub width: u32,
    /// The height after cropping.
    pub height: u32,
    /// How many bits `frame_num` has in slice headers.
    pub frame_num_bits: u8,
    /// How many bits `pic_order_cnt_lsb` has in slice headers, when it is there
    /// (`pic_order_cnt_type` 0).
    pub pic_order_cnt_bits: Option<u8>,
    /// The most reference frames a picture may use.
    pub max_num_ref_frames: u32,
    /// Where `vui_parameters_present_flag` is, in bits from the start of the unescaped unit.
    vui_flag_position: usize,
    /// `vui_parameters_present_flag`.
    has_vui: bool,
}

const fn has_chroma_info(profile_idc: u8) -> bool {
    matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    )
}

fn skip_scaling_list(reader: &mut BitReader<'_>, size: u32) -> Result<(), ConfigError> {
    let mut last = 8_i64;
    let mut next = 8_i64;
    for _ in 0..size {
        if next != 0 {
            next = (last + i64::from(reader.se()?)).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Ok(())
}

impl SpsInfo {
    /// Reads a sequence parameter set, given as a NAL unit without a start code.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Invalid`] if the unit is not an SPS or a field is out of range
    /// * [`ConfigError::Truncated`] if the unit ends too early
    pub fn parse(unit: &[u8]) -> Result<Self, ConfigError> {
        if nal_type(unit) != NAL_SPS {
            return Err(ConfigError::Invalid("not an H.264 SPS"));
        }
        let rbsp = unescape(unit);
        let mut reader = BitReader::new(&rbsp);
        reader.skip(8)?;
        let profile_idc = reader.small(8)?;
        let constraints = reader.small(8)?;
        let level_idc = reader.small(8)?;
        reader.ue()?; // seq_parameter_set_id
        let mut chroma_format_idc = 1;
        let mut separate_planes = false;
        let mut depths = [8; 2];
        if has_chroma_info(profile_idc) {
            chroma_format_idc = u8::try_from(reader.ue()?)
                .ok()
                .filter(|format| *format <= 3)
                .ok_or(ConfigError::Invalid("chroma_format_idc above 3"))?;
            separate_planes = chroma_format_idc == 3 && reader.flag()?;
            for depth in &mut depths {
                *depth = u8::try_from(reader.ue()?)
                    .ok()
                    .filter(|extra| *extra <= 6)
                    .ok_or(ConfigError::Invalid("bit depth above 14"))?
                    + 8;
            }
            reader.flag()?; // qpprime_y_zero_transform_bypass_flag
            if reader.flag()? {
                for list in 0..if chroma_format_idc == 3 { 12 } else { 8 } {
                    if reader.flag()? {
                        skip_scaling_list(&mut reader, if list < 6 { 16 } else { 64 })?;
                    }
                }
            }
        }
        let frame_num_bits = counter_bits(&mut reader)?;
        let mut pic_order_cnt_bits = None;
        match reader.ue()? {
            0 => pic_order_cnt_bits = Some(counter_bits(&mut reader)?),
            1 => {
                reader.flag()?; // delta_pic_order_always_zero_flag
                reader.se()?; // offset_for_non_ref_pic
                reader.se()?; // offset_for_top_to_bottom_field
                let cycle = reader.ue()?;
                if cycle > 255 {
                    return Err(ConfigError::Invalid("picture order cycle above 255"));
                }
                for _ in 0..cycle {
                    reader.se()?; // offset_for_ref_frame
                }
            }
            2 => {}
            _ => return Err(ConfigError::Invalid("pic_order_cnt_type above 2")),
        }
        let max_num_ref_frames = reader.ue()?;
        reader.flag()?; // gaps_in_frame_num_value_allowed_flag
        let width_mbs = reader.ue()?;
        let height_units = reader.ue()?;
        let frames_only = reader.flag()?;
        if !frames_only {
            reader.flag()?; // mb_adaptive_frame_field_flag
        }
        reader.flag()?; // direct_8x8_inference_flag
        let mut crop = [0; 4]; // left, right, top, bottom
        if reader.flag()? {
            for side in &mut crop {
                *side = reader.ue()?;
            }
        }
        let vui_flag_position = reader.position();
        let has_vui = reader.flag()?;

        // Table 6-1: monochrome and separate planes crop in luma samples.
        let (sub_width, sub_height) = match chroma_format_idc {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        debug_assert!(!separate_planes || (sub_width, sub_height) == (1, 1));
        let field_factor = if frames_only { 1 } else { 2 };
        let width = cropped(width_mbs, 16, [crop[0], crop[1]], sub_width)?;
        let height = cropped(
            height_units,
            16 * field_factor,
            [crop[2], crop[3]],
            sub_height * field_factor,
        )?;
        Ok(Self {
            profile_idc,
            constraints,
            level_idc,
            chroma_format_idc,
            bit_depth_luma: depths[0],
            bit_depth_chroma: depths[1],
            width,
            height,
            frame_num_bits,
            pic_order_cnt_bits,
            max_num_ref_frames,
            vui_flag_position,
            has_vui,
        })
    }
}

/// Reads a counter's size, coded as its bits less four.
fn counter_bits(reader: &mut BitReader<'_>) -> Result<u8, ConfigError> {
    u8::try_from(reader.ue()?)
        .ok()
        .filter(|extra| *extra <= 12)
        .map(|extra| extra + 4)
        .ok_or(ConfigError::Invalid("counter above 16 bits"))
}

/// `(units_minus1 + 1) * unit` samples less the cropping on both sides.
fn cropped(
    units_minus1: u32,
    unit: u32,
    crop: [u32; 2],
    crop_unit: u32,
) -> Result<u32, ConfigError> {
    let coded = u64::from(units_minus1) * u64::from(unit) + u64::from(unit);
    let crop = (u64::from(crop[0]) + u64::from(crop[1])) * u64::from(crop_unit);
    coded
        .checked_sub(crop)
        .filter(|size| *size > 0)
        .and_then(|size| u32::try_from(size).ok())
        .filter(|size| *size <= MAX_DIMENSION)
        .ok_or(ConfigError::Invalid("picture size"))
}

/// The aspect ratio codes of table E-1, from `aspect_ratio_idc` 1.
const SAMPLE_ASPECTS: [(u32, u32); 16] = [
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

/// `aspect_ratio_idc` for "the ratio follows".
const EXTENDED_SAR: u32 = 255;

/// Writes the first two parts of the VUI, which H.264 (§E.1.1) and HEVC (§E.2.1) share up to
/// `video_signal_type`: the sample aspect ratio, no overscan, and the colour.
///
/// An aspect whose terms exceed 16 bits is not signalled.
pub fn write_vui_signal(writer: &mut BitWriter, sample_aspect: Rational, color: ColorInfo) {
    let aspect = sample_aspect.reduced();
    let known = SAMPLE_ASPECTS
        .iter()
        .zip(1..)
        .find(|(terms, _)| **terms == (aspect.num(), aspect.den()));
    let fits = aspect.num() <= 0xFFFF && aspect.den() <= 0xFFFF;
    writer.flag(known.is_some() || fits);
    if let Some((_, code)) = known {
        writer.bits(8, code);
    } else if fits {
        writer
            .bits(8, EXTENDED_SAR)
            .bits(16, aspect.num())
            .bits(16, aspect.den());
    }
    writer.flag(false); // overscan_info_present_flag
    writer
        .flag(true) // video_signal_type_present_flag
        .bits(3, 5) // video_format: unspecified
        .flag(color.range == ColorRange::Full)
        .flag(true) // colour_description_present_flag
        .bits(8, u32::from(color.primaries.h273()))
        .bits(8, u32::from(color.transfer.h273()))
        .bits(8, u32::from(color.matrix.h273()));
}

/// The sequence parameter set `unit` with its sample aspect ratio and colour replaced, for
/// encoders that cannot signal them. The rest, any timing and HRD parameters included, is kept.
///
/// # Errors
///
/// * [`ConfigError::Invalid`] if the unit is not an SPS or a field is out of range
/// * [`ConfigError::Truncated`] if the unit ends too early
pub fn with_vui_signal(
    unit: &[u8],
    sample_aspect: Rational,
    color: ColorInfo,
) -> Result<Vec<u8>, ConfigError> {
    let info = SpsInfo::parse(unit)?;
    let rbsp = unescape(unit);
    let mut reader = BitReader::new(&rbsp);
    let mut writer = BitWriter::new();
    for _ in 0..info.vui_flag_position {
        writer.flag(reader.flag()?);
    }
    reader.flag()?;
    writer.flag(true);
    write_vui_signal(&mut writer, sample_aspect, color);
    if info.has_vui {
        if reader.flag()? && reader.bits(8)? == EXTENDED_SAR {
            reader.skip(32)?;
        }
        if reader.flag()? {
            reader.flag()?; // overscan_appropriate_flag
        }
        if reader.flag()? {
            reader.skip(4)?; // video_format, video_full_range_flag
            if reader.flag()? {
                reader.skip(24)?;
            }
        }
        // What follows, up to the stop bit, is the same in the new VUI.
        let last = rbsp
            .iter()
            .rposition(|&byte| byte != 0)
            .ok_or(ConfigError::Truncated)?;
        let stop = last * 8 + 7 - rbsp[last].trailing_zeros() as usize;
        while reader.position() < stop {
            writer.flag(reader.flag()?);
        }
    } else {
        // No chroma location, timing, HRD (NAL, VCL), picture structure, or restrictions.
        writer.bits(6, 0);
    }
    writer.trailing();
    Ok(escape(&writer.into_bytes()))
}

/// An `AVCDecoderConfigurationRecord`: the parameter sets a decoder needs before the first
/// sample. NAL lengths in samples are four bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AvcConfig {
    /// What the first SPS says.
    pub info: SpsInfo,
    /// The sequence parameter sets, as NAL units without start codes.
    pub sps: Vec<Vec<u8>>,
    /// The picture parameter sets, as NAL units without start codes.
    pub pps: Vec<Vec<u8>>,
}

impl AvcConfig {
    /// The configuration of these parameter sets.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Missing`] without an SPS or PPS
    /// * [`ConfigError::Invalid`] or [`ConfigError::Truncated`] if the first SPS is malformed,
    ///   or a set is not of its type
    pub fn new(sps: Vec<Vec<u8>>, pps: Vec<Vec<u8>>) -> Result<Self, ConfigError> {
        let info = SpsInfo::parse(sps.first().ok_or(ConfigError::Missing("SPS"))?)?;
        if pps.is_empty() {
            return Err(ConfigError::Missing("PPS"));
        }
        if sps.iter().any(|unit| nal_type(unit) != NAL_SPS)
            || pps.iter().any(|unit| nal_type(unit) != NAL_PPS)
        {
            return Err(ConfigError::Invalid("parameter set of another type"));
        }
        Ok(Self { info, sps, pps })
    }

    /// The configuration of the parameter sets in an Annex B stream (an IDR access unit, or
    /// just the sets).
    ///
    /// # Errors
    ///
    /// * As [`Self::new`]
    pub fn from_annex_b(stream: &[u8]) -> Result<Self, ConfigError> {
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        for unit in annex_b_units(stream) {
            match nal_type(unit) {
                NAL_SPS => push_unique(&mut sps, unit),
                NAL_PPS => push_unique(&mut pps, unit),
                _ => {}
            }
        }
        Self::new(sps, pps)
    }

    /// Writes the record.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Invalid`] if there are more sets, or longer ones, than the record can
    ///   hold
    pub fn to_codec_config(&self) -> Result<CodecConfig, ConfigError> {
        let too_many = |_| ConfigError::Invalid("too many parameter sets");
        let sps_count = u8::try_from(self.sps.len()).map_err(too_many)?;
        let pps_count = u8::try_from(self.pps.len()).map_err(too_many)?;
        if sps_count > 31 {
            return Err(ConfigError::Invalid("too many parameter sets"));
        }
        let info = &self.info;
        let mut out = vec![
            1, // configurationVersion
            info.profile_idc,
            info.constraints,
            info.level_idc,
            0xFC | 3, // lengthSizeMinusOne
            0xE0 | sps_count,
        ];
        for unit in &self.sps {
            push_u16_prefixed(&mut out, unit)?;
        }
        out.push(pps_count);
        for unit in &self.pps {
            push_u16_prefixed(&mut out, unit)?;
        }
        if matches!(info.profile_idc, 100 | 110 | 122 | 144) {
            out.extend_from_slice(&[
                0xFC | info.chroma_format_idc,
                0xF8 | (info.bit_depth_luma - 8),
                0xF8 | (info.bit_depth_chroma - 8),
                0, // no SPS extensions
            ]);
        }
        Ok(CodecConfig::Avc(out))
    }

    /// Reads a record.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] if the record ends too early
    /// * [`ConfigError::Invalid`] if its version is not 1, its NAL lengths are not four bytes,
    ///   or a parameter set is malformed
    /// * [`ConfigError::Missing`] if it holds no SPS or PPS
    pub fn parse(mut record: &[u8]) -> Result<Self, ConfigError> {
        let data = &mut record;
        if take_byte(data)? != 1 {
            return Err(ConfigError::Invalid("avcC version"));
        }
        for _ in 0..3 {
            take_byte(data)?; // profile, compatibility, level: the SPS says them too
        }
        if take_byte(data)? & 3 != 3 {
            return Err(ConfigError::Invalid("NAL lengths other than four bytes"));
        }
        let mut sets = [Vec::new(), Vec::new()];
        for (sets, mask) in sets.iter_mut().zip([0x1F, 0xFF]) {
            for _ in 0..take_byte(data)? & mask {
                sets.push(take_u16_prefixed(data)?.to_vec());
            }
        }
        let [sps, pps] = sets;
        Self::new(sps, pps)
    }
}

/// An Annex B access unit as an MP4 sample for an `avc1` entry: four-byte lengths instead of
/// start codes, and without what the entry holds (parameter sets) or MP4 does not want
/// (delimiters, filler).
///
/// # Errors
///
/// * [`ConfigError::Missing`] if no other unit is in there
/// * [`ConfigError::Invalid`] if a unit is too long
pub fn sample(access_unit: &[u8]) -> Result<Vec<u8>, ConfigError> {
    let mut out = Vec::with_capacity(access_unit.len());
    for unit in annex_b_units(access_unit) {
        if !matches!(nal_type(unit), NAL_SPS | NAL_PPS | NAL_AUD | NAL_FILLER) {
            push_length_prefixed(&mut out, unit)?;
        }
    }
    if out.is_empty() {
        return Err(ConfigError::Missing("a coded picture"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nal::length_prefixed_units;
    use pretty_assertions::assert_eq;

    /// An SPS by x264: High, level 3.1, 1280x720, with VUI and timing.
    const X264_SPS: &[u8] = &[
        0x67, 0x64, 0x00, 0x1F, 0xAC, 0xD9, 0x40, 0x50, 0x05, 0xBB, 0x01, 0x10, 0x00, 0x00, 0x03,
        0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0x00, 0xF1, 0x83, 0x19, 0x60,
    ];
    const PPS: &[u8] = &[0x68, 0xEB, 0xE3, 0xCB, 0x22, 0xC0];

    /// A 1920x1080 Baseline SPS (cropped from 1088) without VUI.
    fn plain_sps() -> Vec<u8> {
        let mut writer = BitWriter::new();
        writer
            .bits(8, 0x67)
            .bits(8, 66)
            .bits(8, 0x40)
            .bits(8, 40)
            .ue(0)
            .ue(0)
            .ue(2)
            .ue(1)
            .flag(false)
            .ue(119)
            .ue(67)
            .flag(true)
            .flag(true)
            .flag(true)
            .ue(0)
            .ue(0)
            .ue(0)
            .ue(4)
            .flag(false)
            .trailing();
        escape(&writer.into_bytes())
    }

    fn stream(units: &[&[u8]]) -> Vec<u8> {
        units
            .iter()
            .flat_map(|unit| [&[0, 0, 0, 1], *unit].concat())
            .collect()
    }

    #[test]
    fn sps_fields_are_read() {
        let info = SpsInfo::parse(X264_SPS).unwrap();
        assert_eq!((info.width, info.height), (1_280, 720));
        assert_eq!((info.profile_idc, info.level_idc), (100, 31));
        assert_eq!(info.chroma_format_idc, 1);
        assert_eq!((info.bit_depth_luma, info.bit_depth_chroma), (8, 8));
        assert!(info.has_vui);
        let info = SpsInfo::parse(&plain_sps()).unwrap();
        assert_eq!((info.width, info.height), (1_920, 1_080));
        assert_eq!(info.constraints, 0x40);
        assert_eq!((info.frame_num_bits, info.pic_order_cnt_bits), (4, None));
        assert!(!info.has_vui);
    }

    #[test]
    fn malformed_sps_are_errors() {
        assert!(matches!(SpsInfo::parse(PPS), Err(ConfigError::Invalid(_))));
        assert!(SpsInfo::parse(&[]).is_err());
        for length in 1..10 {
            assert!(SpsInfo::parse(&X264_SPS[..length]).is_err(), "{length}");
        }
        // Every single corrupted byte is an SPS or an error, never a panic.
        for position in 1..X264_SPS.len() {
            for value in 0..=255 {
                let mut unit = X264_SPS.to_vec();
                unit[position] = value;
                let _ = SpsInfo::parse(&unit);
                let _ = with_vui_signal(&unit, Rational::ONE, ColorInfo::BT709);
            }
        }
    }

    #[test]
    fn record_round_trips() {
        let config = AvcConfig::from_annex_b(&stream(&[X264_SPS, PPS, PPS, &[0x65, 1]])).unwrap();
        assert_eq!(config.pps.len(), 1);
        let record = config.to_codec_config().unwrap();
        let bytes = record.bytes();
        assert_eq!(&bytes[..6], [1, 0x64, 0, 0x1F, 0xFF, 0xE1]);
        // The same end as FFmpeg writes for this stream.
        assert_eq!(&bytes[bytes.len() - 4..], [0xFD, 0xF8, 0xF8, 0x00]);
        assert_eq!(AvcConfig::parse(bytes).unwrap(), config);
        for length in 0..bytes.len() - 4 {
            assert!(AvcConfig::parse(&bytes[..length]).is_err(), "{length}");
        }
        let baseline = AvcConfig::new(vec![plain_sps()], vec![PPS.to_vec()]).unwrap();
        let record = baseline.to_codec_config().unwrap();
        assert_eq!(record.bytes().last(), PPS.last());
        assert_eq!(AvcConfig::parse(record.bytes()).unwrap(), baseline);
    }

    #[test]
    fn records_need_their_sets() {
        assert_eq!(
            AvcConfig::from_annex_b(&stream(&[PPS])),
            Err(ConfigError::Missing("SPS"))
        );
        assert_eq!(
            AvcConfig::from_annex_b(&stream(&[X264_SPS])),
            Err(ConfigError::Missing("PPS"))
        );
        assert!(AvcConfig::new(vec![X264_SPS.to_vec()], vec![X264_SPS.to_vec()]).is_err());
        assert!(AvcConfig::parse(&[2, 0, 0, 0, 0xFF]).is_err());
        assert!(AvcConfig::parse(&[1, 0, 0, 0, 0xFC]).is_err());
        let many = AvcConfig {
            sps: vec![X264_SPS.to_vec(); 32],
            ..AvcConfig::new(vec![X264_SPS.to_vec()], vec![PPS.to_vec()]).unwrap()
        };
        assert!(many.to_codec_config().is_err());
    }

    #[test]
    fn vui_signal_is_added_or_replaced() {
        let aspect = Rational::new(32, 27).unwrap();
        for original in [plain_sps(), X264_SPS.to_vec()] {
            let before = SpsInfo::parse(&original).unwrap();
            let unit = with_vui_signal(&original, aspect, ColorInfo::NTSC).unwrap();
            let info = SpsInfo::parse(&unit).unwrap();
            assert!(info.has_vui);
            assert_eq!((info.width, info.height), (before.width, before.height));
            let rbsp = unescape(&unit);
            let mut reader = BitReader::new(&rbsp);
            reader.skip(info.vui_flag_position + 1).unwrap();
            assert!(reader.flag().unwrap());
            assert_eq!(reader.bits(8), Ok(EXTENDED_SAR));
            assert_eq!(reader.bits(16), Ok(32));
            assert_eq!(reader.bits(16), Ok(27));
            assert_eq!(reader.flag(), Ok(false));
            assert_eq!(reader.flag(), Ok(true));
            assert_eq!(reader.bits(3), Ok(5));
            assert_eq!(reader.flag(), Ok(false));
            assert_eq!(reader.flag(), Ok(true));
            assert_eq!(reader.bits(24), Ok(0x06_06_06));
            // Doing it again changes nothing, so the tail was kept whole.
            assert_eq!(
                with_vui_signal(&unit, aspect, ColorInfo::NTSC).unwrap(),
                unit
            );
        }
        // Back to what x264 wrote: square pixels and its own timing, plus the colour.
        let square = with_vui_signal(X264_SPS, Rational::ONE, ColorInfo::BT709).unwrap();
        let again = with_vui_signal(
            &with_vui_signal(X264_SPS, aspect, ColorInfo::PAL).unwrap(),
            Rational::ONE,
            ColorInfo::BT709,
        )
        .unwrap();
        assert_eq!(square, again);
    }

    #[test]
    fn samples_hold_only_what_the_entry_does_not() {
        let unit = stream(&[
            &[0x09, 0xF0],
            X264_SPS,
            PPS,
            &[0x06, 5],
            &[0x65, 1, 2],
            &[0x0C, 0xFF],
        ]);
        assert!(is_idr(&unit));
        let sample = sample(&unit).unwrap();
        assert_eq!(
            length_prefixed_units(&sample).unwrap(),
            [&[0x06_u8, 5][..], &[0x65, 1, 2]]
        );
        assert!(!is_idr(&stream(&[&[0x41, 1]])));
        assert!(super::sample(&stream(&[X264_SPS])).is_err());
    }
}
