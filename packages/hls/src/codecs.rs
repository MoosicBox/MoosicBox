//! Codec strings (RFC 6381), which tell a player whether it can play a rendition before it
//! loads any of it.
//!
//! They describe the sample entries `moosicbox_mp4` writes, from the same configuration.

use std::fmt::Write as _;

use moosicbox_video_pipeline_models::CodecConfig;

use crate::error::Error;

/// Opus.
pub const OPUS: &str = "opus";
/// AAC-LC, the usual kind of AAC.
pub const AAC_LC: &str = "mp4a.40.2";

/// The codec string of video with the configuration `config`: `avc1.PPCCLL`, `hvc1.…` or
/// `av01.P.LLT.DD`.
///
/// # Errors
///
/// * If the codec is not H.264, HEVC or AV1
/// * If the configuration is not an `avcC`, `hvcC` or `av1C` record
pub fn video(config: &CodecConfig) -> Result<String, Error> {
    match config {
        CodecConfig::Avc(record) => avc1(record),
        CodecConfig::Hevc(record) => hvc1(record),
        CodecConfig::Av1(record) => av01(record),
        CodecConfig::Mpeg2SequenceHeader(_) | CodecConfig::Vc1(_) => {
            Err(Error::UnsupportedCodec(config.codec()))
        }
    }
}

/// The codec string of H.264 with the `avcC` record `record`, such as `avc1.64001f`: its
/// profile, constraint flags and level in hexadecimal.
///
/// # Errors
///
/// * If `record` is not an `avcC` record
pub fn avc1(record: &[u8]) -> Result<String, Error> {
    let [1, profile, constraints, level, _, _, ..] = record else {
        return Err(Error::InvalidConfig);
    };
    Ok(format!("avc1.{profile:02x}{constraints:02x}{level:02x}"))
}

/// The codec string of HEVC with the `hvcC` record `record`, such as `hvc1.1.6.L93.B0`
/// (ISO/IEC 14496-15, annex E): its profile, compatibility flags, tier and level, and
/// constraint flags.
///
/// # Errors
///
/// * If `record` is not an `hvcC` record
pub fn hvc1(record: &[u8]) -> Result<String, Error> {
    // 23 bytes precede the parameter sets
    let Some([1, profile, c0, c1, c2, c3, constraints @ .., level]) = record
        .first_chunk::<23>()
        .and_then(|x| x.first_chunk::<13>())
    else {
        return Err(Error::InvalidConfig);
    };
    let space = ["", "A", "B", "C"][usize::from(profile >> 6)];
    let tier = if profile & 0x20 == 0 { 'L' } else { 'H' };
    let profile = profile & 0x1F;
    // From flag 31 down to flag 0
    let compatibility = u32::from_be_bytes([*c0, *c1, *c2, *c3]).reverse_bits();
    let mut codec = format!("hvc1.{space}{profile}.{compatibility:X}.{tier}{level}");
    let used = constraints
        .iter()
        .rposition(|x| *x != 0)
        .map_or(0, |x| x + 1);
    for byte in &constraints[..used] {
        // Writing to a string does not fail
        let _ = write!(codec, ".{byte:X}");
    }
    Ok(codec)
}

/// The codec string of AV1 with the `av1C` record `record`, such as `av01.0.08M.10`: its
/// profile, level and tier, and bit depth.
///
/// The optional fields for colour are left out, which stands for BT.709 in limited range, 4:2:0.
///
/// # Errors
///
/// * If `record` is not an `av1C` record
pub fn av01(record: &[u8]) -> Result<String, Error> {
    let [0x81, profile_level, format, _, ..] = record else {
        return Err(Error::InvalidConfig);
    };
    let profile = profile_level >> 5;
    let level = profile_level & 0x1F;
    let tier = if format & 0x80 == 0 { 'M' } else { 'H' };
    let depth = match (format & 0x40 != 0, format & 0x20 != 0) {
        (false, _) => 8,
        (true, false) => 10,
        (true, true) => 12,
    };
    Ok(format!("av01.{profile}.{level:02}{tier}.{depth:02}"))
}

/// The codec string of AAC with the `AudioSpecificConfig` `config`: `mp4a.40.` and the audio
/// object type, so [`AAC_LC`] for AAC-LC.
///
/// # Errors
///
/// * If `config` is not an `AudioSpecificConfig`
pub fn aac(config: &[u8]) -> Result<String, Error> {
    let [first, second, ..] = config else {
        return Err(Error::InvalidConfig);
    };
    let object_type = match first >> 3 {
        0 => return Err(Error::InvalidConfig),
        // An escape for types from 32 on, in the next six bits
        31 => 32 + ((first & 0x07) << 3 | second >> 5),
        object_type => object_type,
    };
    Ok(format!("mp4a.40.{object_type}"))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    /// An `hvcC` record that starts with these general profile, tier and level fields.
    fn hvcc(profile: u8, compatibility: u32, constraints: [u8; 6], level: u8) -> Vec<u8> {
        let mut record = vec![1, profile];
        record.extend(compatibility.to_be_bytes());
        record.extend(constraints);
        record.push(level);
        record.resize(23, 0);
        record
    }

    #[test]
    fn h264_is_profile_constraints_and_level() {
        let config = |x: [u8; 3]| CodecConfig::Avc(vec![1, x[0], x[1], x[2], 0xFF, 0xE1]);
        assert_eq!(video(&config([0x64, 0, 0x1F])).unwrap(), "avc1.64001f");
        assert_eq!(video(&config([0x42, 0xE0, 0x1E])).unwrap(), "avc1.42e01e");
        assert_eq!(video(&config([0x4D, 0x40, 0x28])).unwrap(), "avc1.4d4028");
    }

    #[test]
    fn hevc_reverses_compatibility_and_drops_trailing_zeros() {
        // Main, compatible with Main and Main 10, level 3.1
        let main = hvcc(1, 0x6000_0000, [0xB0, 0, 0, 0, 0, 0], 93);
        assert_eq!(video(&CodecConfig::Hevc(main)).unwrap(), "hvc1.1.6.L93.B0");
        // Main 10, high tier, level 5.1
        let main10 = hvcc(0x22, 0x2000_0000, [0x90, 0, 0, 0, 0, 0], 153);
        assert_eq!(hvc1(&main10).unwrap(), "hvc1.2.4.H153.90");
        // No constraints, and some with a gap, in another profile space
        assert_eq!(
            hvc1(&hvcc(1, 0x6000_0000, [0; 6], 120)).unwrap(),
            "hvc1.1.6.L120"
        );
        let gap = hvcc(0x84, 0x0800_0000, [0x9D, 0, 8, 0, 0, 0], 120);
        assert_eq!(hvc1(&gap).unwrap(), "hvc1.B4.10.L120.9D.0.8");
    }

    #[test]
    fn av1_is_profile_level_tier_and_depth() {
        let config = |x, y| CodecConfig::Av1(vec![0x81, x, y, 0]);
        assert_eq!(video(&config(8, 0x0C)).unwrap(), "av01.0.08M.08");
        assert_eq!(video(&config(13, 0xCC)).unwrap(), "av01.0.13H.10");
        assert_eq!(video(&config(2 << 5 | 5, 0x60)).unwrap(), "av01.2.05M.12");
    }

    #[test]
    fn aac_is_its_object_type() {
        assert_eq!(aac(&[0x11, 0x90]).unwrap(), AAC_LC);
        // HE-AAC with explicit signalling
        assert_eq!(aac(&[0x2B, 0x11, 0x88, 0]).unwrap(), "mp4a.40.5");
        // xHE-AAC, type 42: the escape and 10
        assert_eq!(aac(&[0xF9, 0x40]).unwrap(), "mp4a.40.42");
    }

    #[test]
    fn other_bytes_are_refused() {
        for config in [
            CodecConfig::Avc(vec![]),
            CodecConfig::Avc(vec![0, 0, 0, 1, 0x67, 0x64]),
            CodecConfig::Avc(vec![1, 0x64, 0]),
            CodecConfig::Hevc(vec![1; 22]),
            CodecConfig::Hevc(vec![0; 23]),
            CodecConfig::Av1(vec![0x81, 8, 0x0C]),
            CodecConfig::Av1(vec![0x0A, 8, 0x0C, 0]),
        ] {
            assert_eq!(video(&config), Err(Error::InvalidConfig), "{config:?}");
        }
        assert_eq!(aac(&[0x11]), Err(Error::InvalidConfig));
        assert_eq!(aac(&[0, 0]), Err(Error::InvalidConfig));
        let mpeg2 = CodecConfig::Mpeg2SequenceHeader(vec![0, 0, 1, 0xB3]);
        assert_eq!(video(&mpeg2), Err(Error::UnsupportedCodec(mpeg2.codec())));
    }
}
