//! HEVC: the `HEVCDecoderConfigurationRecord` (`hvcC`, ISO/IEC 14496-15 §8.3.3) and the SPS.

use moosicbox_video_pipeline_models::CodecConfig;

use crate::{
    ConfigError,
    bits::{BitReader, unescape},
    nal::{annex_b_units, push_length_prefixed},
    push_u16_prefixed, push_unique, take_byte, take_u16_prefixed,
};

/// `nal_unit_type` of a video parameter set.
pub const NAL_VPS: u8 = 32;
/// `nal_unit_type` of a sequence parameter set.
pub const NAL_SPS: u8 = 33;
/// `nal_unit_type` of a picture parameter set.
pub const NAL_PPS: u8 = 34;
/// `nal_unit_type` of an access unit delimiter.
pub const NAL_AUD: u8 = 35;
/// `nal_unit_type` of filler data.
pub const NAL_FILLER: u8 = 38;

/// The largest coded dimension accepted (level 6.2 allows 16888 at most).
const MAX_DIMENSION: u32 = 16_888;

/// The bytes before the parameter set arrays in the record.
const FIXED_LENGTH: usize = 23;

/// The `nal_unit_type` of `unit`, 0 when it is empty.
#[must_use]
pub fn nal_type(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |byte| (byte >> 1) & 0x3F)
}

/// Whether an Annex B access unit holds an IDR picture (`IDR_W_RADL` or `IDR_N_LP`).
#[must_use]
pub fn is_idr(access_unit: &[u8]) -> bool {
    annex_b_units(access_unit).any(|unit| matches!(nal_type(unit), 19 | 20))
}

/// What a sequence parameter set says about the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpsInfo {
    /// The general part of `profile_tier_level`: profile space, tier and `profile_idc` in the
    /// first byte, 32 compatibility flags, 48 constraint bits, `general_level_idc`.
    pub profile_tier_level: [u8; 12],
    /// `sps_max_sub_layers_minus1` plus one.
    pub temporal_layers: u8,
    /// `sps_temporal_id_nesting_flag`.
    pub temporal_id_nested: bool,
    /// `chroma_format_idc`: 1 for 4:2:0.
    pub chroma_format_idc: u8,
    /// Bits per luma sample.
    pub bit_depth_luma: u8,
    /// Bits per chroma sample.
    pub bit_depth_chroma: u8,
    /// The width inside the conformance window.
    pub width: u32,
    /// The height inside the conformance window.
    pub height: u32,
}

impl SpsInfo {
    /// `general_profile_idc`: 1 for Main, 2 for Main 10.
    #[must_use]
    pub const fn profile_idc(&self) -> u8 {
        self.profile_tier_level[0] & 0x1F
    }

    /// `general_level_idc`: 30 times the level.
    #[must_use]
    pub const fn level_idc(&self) -> u8 {
        self.profile_tier_level[11]
    }

    /// Reads a sequence parameter set, given as a NAL unit without a start code.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Invalid`] if the unit is not an SPS or a field is out of range
    /// * [`ConfigError::Truncated`] if the unit ends too early
    pub fn parse(unit: &[u8]) -> Result<Self, ConfigError> {
        if nal_type(unit) != NAL_SPS {
            return Err(ConfigError::Invalid("not an HEVC SPS"));
        }
        let rbsp = unescape(unit);
        let mut reader = BitReader::new(&rbsp);
        reader.skip(16 + 4)?; // the NAL header, sps_video_parameter_set_id
        let sub_layers = reader.small(3)?;
        if sub_layers > 6 {
            return Err(ConfigError::Invalid("more than 7 temporal layers"));
        }
        let temporal_id_nested = reader.flag()?;
        let mut profile_tier_level = [0; 12];
        for byte in &mut profile_tier_level {
            *byte = reader.small(8)?;
        }
        let mut present = Vec::new();
        for _ in 0..sub_layers {
            present.push((reader.flag()?, reader.flag()?));
        }
        if sub_layers > 0 {
            reader.skip(2 * (8 - usize::from(sub_layers)))?;
        }
        for (profile, level) in present {
            reader.skip(if profile { 88 } else { 0 } + if level { 8 } else { 0 })?;
        }
        reader.ue()?; // sps_seq_parameter_set_id
        let chroma_format_idc = u8::try_from(reader.ue()?)
            .ok()
            .filter(|format| *format <= 3)
            .ok_or(ConfigError::Invalid("chroma_format_idc above 3"))?;
        if chroma_format_idc == 3 {
            reader.flag()?; // separate_colour_plane_flag
        }
        let size = [reader.ue()?, reader.ue()?];
        let mut window = [0; 4]; // left, right, top, bottom
        if reader.flag()? {
            for side in &mut window {
                *side = reader.ue()?;
            }
        }
        let mut depths = [8; 2];
        for depth in &mut depths {
            *depth += u8::try_from(reader.ue()?)
                .ok()
                .filter(|extra| *extra <= 8)
                .ok_or(ConfigError::Invalid("bit depth above 16"))?;
        }
        let (sub_width, sub_height) = match chroma_format_idc {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        Ok(Self {
            profile_tier_level,
            temporal_layers: sub_layers + 1,
            temporal_id_nested,
            chroma_format_idc,
            bit_depth_luma: depths[0],
            bit_depth_chroma: depths[1],
            width: windowed(size[0], [window[0], window[1]], sub_width)?,
            height: windowed(size[1], [window[2], window[3]], sub_height)?,
        })
    }
}

fn windowed(size: u32, window: [u32; 2], unit: u64) -> Result<u32, ConfigError> {
    let outside = (u64::from(window[0]) + u64::from(window[1])) * unit;
    u64::from(size)
        .checked_sub(outside)
        .and_then(|size| u32::try_from(size).ok())
        .filter(|size| (1..=MAX_DIMENSION).contains(size))
        .ok_or(ConfigError::Invalid("picture size"))
}

/// An `HEVCDecoderConfigurationRecord`: the parameter sets a decoder needs before the first
/// sample. NAL lengths in samples are four bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HevcConfig {
    /// What the first SPS says.
    pub info: SpsInfo,
    /// The video parameter sets, as NAL units without start codes.
    pub vps: Vec<Vec<u8>>,
    /// The sequence parameter sets, as NAL units without start codes.
    pub sps: Vec<Vec<u8>>,
    /// The picture parameter sets, as NAL units without start codes.
    pub pps: Vec<Vec<u8>>,
}

impl HevcConfig {
    /// The configuration of these parameter sets.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Missing`] without a VPS, SPS or PPS
    /// * [`ConfigError::Invalid`] or [`ConfigError::Truncated`] if the first SPS is malformed,
    ///   or a set is not of its type
    pub fn new(
        vps: Vec<Vec<u8>>,
        sps: Vec<Vec<u8>>,
        pps: Vec<Vec<u8>>,
    ) -> Result<Self, ConfigError> {
        for (sets, name) in [(&vps, "VPS"), (&sps, "SPS"), (&pps, "PPS")] {
            if sets.is_empty() {
                return Err(ConfigError::Missing(name));
            }
        }
        for (sets, kind) in [(&vps, NAL_VPS), (&sps, NAL_SPS), (&pps, NAL_PPS)] {
            if sets.iter().any(|unit| nal_type(unit) != kind) {
                return Err(ConfigError::Invalid("parameter set of another type"));
            }
        }
        let info = SpsInfo::parse(&sps[0])?;
        Ok(Self {
            info,
            vps,
            sps,
            pps,
        })
    }

    /// The configuration of the parameter sets in an Annex B stream (an IDR access unit, or
    /// just the sets).
    ///
    /// # Errors
    ///
    /// * As [`Self::new`]
    pub fn from_annex_b(stream: &[u8]) -> Result<Self, ConfigError> {
        let mut vps = Vec::new();
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        for unit in annex_b_units(stream) {
            match nal_type(unit) {
                NAL_VPS => push_unique(&mut vps, unit),
                NAL_SPS => push_unique(&mut sps, unit),
                NAL_PPS => push_unique(&mut pps, unit),
                _ => {}
            }
        }
        Self::new(vps, sps, pps)
    }

    /// Writes the record, every array marked complete (nothing in band, for `hvc1`).
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Invalid`] if there are more sets, or longer ones, than the record can
    ///   hold
    pub fn to_codec_config(&self) -> Result<CodecConfig, ConfigError> {
        let info = &self.info;
        let mut out = vec![1]; // configurationVersion
        out.extend_from_slice(&info.profile_tier_level);
        out.extend_from_slice(&[
            0xF0,
            0,    // min_spatial_segmentation_idc: not said
            0xFC, // parallelismType: not said
            0xFC | info.chroma_format_idc,
            0xF8 | (info.bit_depth_luma - 8),
            0xF8 | (info.bit_depth_chroma - 8),
            0,
            0, // avgFrameRate: not said
            (info.temporal_layers << 3) | (u8::from(info.temporal_id_nested) << 2) | 3,
            3, // numOfArrays
        ]);
        debug_assert_eq!(out.len(), FIXED_LENGTH);
        for (sets, kind) in [
            (&self.vps, NAL_VPS),
            (&self.sps, NAL_SPS),
            (&self.pps, NAL_PPS),
        ] {
            let count = u16::try_from(sets.len())
                .map_err(|_| ConfigError::Invalid("too many parameter sets"))?;
            out.push(0x80 | kind);
            out.extend_from_slice(&count.to_be_bytes());
            for unit in sets {
                push_u16_prefixed(&mut out, unit)?;
            }
        }
        Ok(CodecConfig::Hevc(out))
    }

    /// Reads a record.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] if the record ends too early
    /// * [`ConfigError::Invalid`] if its version is not 1, its NAL lengths are not four bytes,
    ///   or a parameter set is malformed
    /// * [`ConfigError::Missing`] if it lacks a VPS, SPS or PPS
    pub fn parse(record: &[u8]) -> Result<Self, ConfigError> {
        let (fixed, mut rest) = record
            .split_first_chunk::<FIXED_LENGTH>()
            .ok_or(ConfigError::Truncated)?;
        if fixed[0] != 1 {
            return Err(ConfigError::Invalid("hvcC version"));
        }
        if fixed[21] & 3 != 3 {
            return Err(ConfigError::Invalid("NAL lengths other than four bytes"));
        }
        let data = &mut rest;
        let mut vps = Vec::new();
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        for _ in 0..fixed[22] {
            let kind = take_byte(data)? & 0x3F;
            let count = u16::from_be_bytes([take_byte(data)?, take_byte(data)?]);
            for _ in 0..count {
                let unit = take_u16_prefixed(data)?.to_vec();
                match kind {
                    NAL_VPS => vps.push(unit),
                    NAL_SPS => sps.push(unit),
                    NAL_PPS => pps.push(unit),
                    _ => {}
                }
            }
        }
        Self::new(vps, sps, pps)
    }
}

/// An Annex B access unit as an MP4 sample for an `hvc1` entry: four-byte lengths instead of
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
        if !matches!(
            nal_type(unit),
            NAL_VPS | NAL_SPS | NAL_PPS | NAL_AUD | NAL_FILLER
        ) {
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

    // Parameter sets by x265: Main, level 3, 854x480 (coded 856 wide).
    const VPS: &[u8] = &[
        0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00,
        0x03, 0x00, 0x00, 0x03, 0x00, 0x5A, 0x95, 0x98, 0x09,
    ];
    const SPS: &[u8] = &[
        0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x5A, 0xA0, 0x06, 0xB2, 0x01, 0xE1, 0xD7, 0x96, 0x56, 0x69, 0x24, 0xCA, 0xF0,
        0x16, 0xA0, 0x20, 0x20, 0x20, 0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x0C, 0x04,
    ];
    const PPS: &[u8] = &[0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62, 0x40];
    // The start of an SPS by x265: Main 10, level 4, 1920x1080.
    const SPS_TEN: &[u8] = &[
        0x42, 0x01, 0x01, 0x02, 0x20, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x78, 0xA0, 0x03, 0xC0, 0x80, 0x10, 0xE4, 0xD9, 0x65, 0x66, 0x92, 0x4C, 0xAF,
        0x01, 0x68, 0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xC0, 0x40,
    ];

    fn stream(units: &[&[u8]]) -> Vec<u8> {
        units
            .iter()
            .flat_map(|unit| [&[0, 0, 0, 1], *unit].concat())
            .collect()
    }

    fn config() -> HevcConfig {
        HevcConfig::from_annex_b(&stream(&[VPS, SPS, PPS, VPS, &[0x26, 1, 7]])).unwrap()
    }

    #[test]
    fn sps_fields_are_read() {
        let info = SpsInfo::parse(SPS).unwrap();
        assert_eq!((info.width, info.height), (854, 480));
        assert_eq!((info.profile_idc(), info.level_idc()), (1, 90));
        assert_eq!((info.bit_depth_luma, info.bit_depth_chroma), (8, 8));
        assert_eq!((info.temporal_layers, info.temporal_id_nested), (1, true));
        let info = SpsInfo::parse(SPS_TEN).unwrap();
        assert_eq!((info.width, info.height), (1_920, 1_080));
        assert_eq!((info.profile_idc(), info.level_idc()), (2, 120));
        assert_eq!((info.bit_depth_luma, info.bit_depth_chroma), (10, 10));
    }

    #[test]
    fn malformed_sps_are_errors() {
        assert!(SpsInfo::parse(PPS).is_err());
        assert!(SpsInfo::parse(&[]).is_err());
        for length in 2..24 {
            assert!(SpsInfo::parse(&SPS[..length]).is_err(), "{length}");
        }
        for position in 2..SPS.len() {
            for value in 0..=255 {
                let mut unit = SPS.to_vec();
                unit[position] = value;
                let _ = SpsInfo::parse(&unit);
            }
        }
    }

    #[test]
    fn record_round_trips() {
        let config = config();
        assert_eq!(config.vps.len(), 1);
        let record = config.to_codec_config().unwrap();
        let bytes = record.bytes();
        // The same fields as FFmpeg writes for this stream.
        assert_eq!(
            &bytes[..FIXED_LENGTH],
            [
                0x01, 0x01, 0x60, 0x00, 0x00, 0x00, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5A, 0xF0,
                0x00, 0xFC, 0xFD, 0xF8, 0xF8, 0x00, 0x00, 0x0F, 0x03,
            ]
        );
        assert_eq!(&bytes[FIXED_LENGTH..FIXED_LENGTH + 5], [0xA0, 0, 1, 0, 24]);
        assert_eq!(HevcConfig::parse(bytes).unwrap(), config);
        for length in 0..bytes.len() {
            assert!(HevcConfig::parse(&bytes[..length]).is_err(), "{length}");
        }
    }

    #[test]
    fn records_need_their_sets() {
        for (units, missing) in [
            ([SPS, PPS], "VPS"),
            ([VPS, PPS], "SPS"),
            ([VPS, SPS], "PPS"),
        ] {
            assert_eq!(
                HevcConfig::from_annex_b(&stream(&units)),
                Err(ConfigError::Missing(missing))
            );
        }
        let swapped = HevcConfig::new(vec![SPS.to_vec()], vec![SPS.to_vec()], vec![PPS.to_vec()]);
        assert!(matches!(swapped, Err(ConfigError::Invalid(_))));
        let mut bytes = config().to_codec_config().unwrap().bytes().to_vec();
        bytes[0] = 0;
        assert!(HevcConfig::parse(&bytes).is_err());
        bytes[0] = 1;
        bytes[21] = 0x0C;
        assert!(HevcConfig::parse(&bytes).is_err());
    }

    #[test]
    fn samples_hold_only_what_the_entry_does_not() {
        let unit = stream(&[
            &[0x46, 1, 0x50],
            VPS,
            SPS,
            PPS,
            &[0x4E, 1, 5],
            &[0x26, 1, 7],
        ]);
        assert!(is_idr(&unit));
        assert_eq!(
            length_prefixed_units(&sample(&unit).unwrap()).unwrap(),
            [&[0x4E_u8, 1, 5][..], &[0x26, 1, 7]]
        );
        assert!(!is_idr(&stream(&[&[0x02, 1, 7]])));
        assert!(sample(&stream(&[VPS, SPS, PPS])).is_err());
    }
}
