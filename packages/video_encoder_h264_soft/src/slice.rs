//! Changing `idr_pic_id` in the slice headers of an IDR picture.
//!
//! Every coding run of the crate numbers its IDR pictures from 0, but two IDR pictures in a row
//! must differ in this number (H.264 §7.4.3), or a decoder takes them for one.

use moosicbox_video_codec_config::{
    ConfigError,
    avc::{NAL_IDR, SpsInfo, nal_type},
    bits::{BitReader, BitWriter, escape, unescape},
    nal::annex_b_units,
};

/// The number `picture`, an Annex B access unit, carries if it is an IDR picture.
///
/// # Errors
///
/// * [`ConfigError::Truncated`] if a slice header is cut short
pub fn idr_pic_id(picture: &[u8], sps: &SpsInfo) -> Result<Option<u32>, ConfigError> {
    annex_b_units(picture)
        .find(|unit| nal_type(unit) == NAL_IDR)
        .map(|unit| {
            let rbsp = unescape(unit);
            let mut reader = BitReader::new(&rbsp);
            copy_to_id(&mut reader, &mut BitWriter::new(), sps)?;
            reader.ue()
        })
        .transpose()
}

/// `picture` with `idr_pic_id` in its IDR slices set to `id`.
///
/// `cabac` says how the slices are coded: CABAC data starts on a byte after the header.
///
/// # Errors
///
/// * [`ConfigError::Truncated`] if a slice header is cut short
pub fn with_idr_pic_id(
    picture: &[u8],
    sps: &SpsInfo,
    cabac: bool,
    id: u32,
) -> Result<Vec<u8>, ConfigError> {
    let mut out = Vec::with_capacity(picture.len() + 8);
    for unit in annex_b_units(picture) {
        out.extend([0, 0, 0, 1]);
        if nal_type(unit) == NAL_IDR {
            out.extend(rewrite(unit, sps, cabac, id)?);
        } else {
            out.extend(unit);
        }
    }
    Ok(out)
}

/// Copies the NAL header and the slice header up to `idr_pic_id`.
fn copy_to_id(
    reader: &mut BitReader<'_>,
    writer: &mut BitWriter,
    sps: &SpsInfo,
) -> Result<(), ConfigError> {
    writer.bits(8, reader.bits(8)?);
    // first_mb_in_slice, slice_type, pic_parameter_set_id
    for _ in 0..3 {
        writer.ue(reader.ue()?);
    }
    let frame_num_bits = sps.frame_num_bits.into();
    writer.bits(frame_num_bits, reader.bits(frame_num_bits)?);
    Ok(())
}

fn rewrite(unit: &[u8], sps: &SpsInfo, cabac: bool, id: u32) -> Result<Vec<u8>, ConfigError> {
    let rbsp = unescape(unit);
    let mut reader = BitReader::new(&rbsp);
    let mut writer = BitWriter::new();
    copy_to_id(&mut reader, &mut writer, sps)?;
    reader.ue()?;
    writer.ue(id);
    if !cabac {
        // The slice data follows bit by bit, up to the stop bit.
        let last = rbsp
            .iter()
            .rposition(|&byte| byte != 0)
            .ok_or(ConfigError::Truncated)?;
        let stop = last * 8 + 7 - rbsp[last].trailing_zeros() as usize;
        while reader.position() < stop {
            writer.flag(reader.flag()?);
        }
        writer.trailing();
        return Ok(escape(&writer.into_bytes()));
    }
    if let Some(bits) = sps.pic_order_cnt_bits {
        writer.bits(bits.into(), reader.bits(bits.into())?);
    }
    // no_output_of_prior_pics_flag, long_term_reference_flag
    writer.bits(2, reader.bits(2)?);
    writer.se(reader.se()?); // slice_qp_delta
    let filter = reader.ue()?; // disable_deblocking_filter_idc
    writer.ue(filter);
    if filter != 1 {
        writer.se(reader.se()?).se(reader.se()?);
    }
    while !writer.bit_len().is_multiple_of(8) {
        writer.flag(true); // cabac_alignment_one_bit
    }
    let mut out = writer.into_bytes();
    out.extend(
        rbsp.get(reader.position().div_ceil(8)..)
            .ok_or(ConfigError::Truncated)?,
    );
    Ok(escape(&out))
}

#[cfg(test)]
mod tests {
    use moosicbox_video_codec_config::avc::AvcConfig;
    use moosicbox_video_decoder_h264_soft::{DecoderOptions, H264Decoder, Packet};
    use moosicbox_video_encoder::synthetic;
    use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat};
    use oxideav_h264::encoder::session::{EncoderSession, SessionConfig};
    use pretty_assertions::assert_eq;

    use super::*;

    fn decode(stream: &[u8]) -> Vec<Vec<u8>> {
        let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
        decoder.send(&Packet::new(stream)).unwrap();
        decoder.flush().unwrap();
        decoder.receive().unwrap().unwrap().to_planes()
    }

    #[test]
    fn only_the_number_changes() {
        let spec = FrameSpec::new(PixelFormat::Yuv420p, 64, 48).unwrap();
        let planes = synthetic::picture(&spec, 0);
        for cabac in [false, true] {
            let mut config = SessionConfig::constant_qp(64, 48, 24);
            config.cabac = cabac;
            let mut session = EncoderSession::new(config);
            let picture = session
                .push_frame(&planes[0], &planes[1], &planes[2])
                .remove(0)
                .annex_b;
            let sets = AvcConfig::from_annex_b(&picture).unwrap();
            let sps = SpsInfo::parse(&sets.sps[0]).unwrap();
            assert_eq!(idr_pic_id(&picture, &sps), Ok(Some(0)));
            for id in [2, 77] {
                let changed = with_idr_pic_id(&picture, &sps, cabac, id).unwrap();
                assert_eq!(idr_pic_id(&changed, &sps), Ok(Some(id)));
                assert_eq!(decode(&changed), decode(&picture), "cabac {cabac}");
                let back = with_idr_pic_id(&changed, &sps, cabac, 0).unwrap();
                assert_eq!(back, picture);
            }
        }
    }

    #[test]
    fn a_cut_header_is_an_error_and_other_units_have_no_number() {
        let sps = {
            let session = EncoderSession::new(SessionConfig::constant_qp(64, 48, 24));
            let sets = AvcConfig::from_annex_b(&session.parameter_sets_annex_b()).unwrap();
            SpsInfo::parse(&sets.sps[0]).unwrap()
        };
        assert_eq!(idr_pic_id(&[0, 0, 1, 0x41, 0x9A], &sps), Ok(None));
        assert_eq!(
            idr_pic_id(&[0, 0, 1, 0x65, 0x88], &sps),
            Err(ConfigError::Truncated)
        );
        assert!(with_idr_pic_id(&[0, 0, 1, 0x65, 0x88], &sps, true, 1).is_err());
    }
}
