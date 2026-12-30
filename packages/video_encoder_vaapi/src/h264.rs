//! H.264 headers and parameters: one slice a picture, each predicted from the one before.

use moosicbox_video_codec_config::{avc::write_vui_signal, bits::BitWriter};
use moosicbox_video_encoder::{EncodeError, level};
use moosicbox_video_pipeline_models::{CodecProfile, EncoderSettings};

use crate::{
    ffi::{
        INVALID_ID, PACKED_HEADER_PICTURE, PACKED_HEADER_SEQUENCE, PACKED_HEADER_SLICE,
        PACKED_TYPE_PICTURE, PACKED_TYPE_SEQUENCE, PACKED_TYPE_SLICE, PictureH264, RefH264,
        SequenceH264, SliceH264, Zeroed as _,
    },
    rate::Rate,
    session::{Header, Parameters, Shape},
    stream::{ORDER_BITS, Picture, extended_aspect, frame_clock, nal},
};

/// The NAL unit headers, with their `nal_ref_idc`.
const NAL_SPS: u8 = 0x67;
const NAL_PPS: u8 = 0x68;
const NAL_IDR: u8 = 0x65;
const NAL_SLICE: u8 = 0x41;

/// `slice_type`, for a slice of that sort.
const SLICE_P: u8 = 0;
const SLICE_I: u8 = 2;

/// The motion vector range in the bitstream restrictions: that of the format.
const LOG2_MAX_MV: u32 = 15;

/// `pic_init_qp`.
const INIT_QP: u8 = 26;

/// An H.264 stream.
pub struct H264Stream {
    settings: EncoderSettings,
    profile: CodecProfile,
    level: u8,
    /// The quantisers for keyframes and others.
    quantizers: (u8, u8),
    peak: u32,
    /// Macroblocks across and down.
    blocks: (u16, u16),
    /// Pairs of samples cropped at the right and the bottom.
    crop: (u32, u32),
}

impl H264Stream {
    /// The stream for `settings`: codes the whole surfaces of `shape` and crops them to the
    /// picture.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::NoLevel`] if no level allows the stream
    pub fn new(
        settings: &EncoderSettings,
        profile: CodecProfile,
        rate: &Rate,
        shape: &Shape,
    ) -> Result<Self, EncodeError> {
        let blocks = |side: u32| u16::try_from(side / 16).unwrap_or(u16::MAX);
        Ok(Self {
            settings: *settings,
            profile,
            level: level(settings, 1)?,
            quantizers: (rate.key_quantizer, rate.quantizer),
            peak: rate.peak,
            blocks: (blocks(shape.surface_width), blocks(shape.surface_height)),
            crop: (
                (shape.surface_width - shape.width) / 2,
                (shape.surface_height - shape.height) / 2,
            ),
        })
    }

    fn high(&self) -> bool {
        self.profile == CodecProfile::H264High
    }

    fn cabac(&self) -> bool {
        self.profile != CodecProfile::H264ConstrainedBaseline
    }

    const fn quantizer(&self, picture: &Picture) -> u8 {
        if picture.key() {
            self.quantizers.0
        } else {
            self.quantizers.1
        }
    }

    fn sps(&self) -> Header {
        let mut bits = BitWriter::new();
        // The profile, and which profiles' decoders can play the stream.
        let (profile, constraints) = match self.profile {
            CodecProfile::H264ConstrainedBaseline => (66, 0xC0),
            CodecProfile::H264Main => (77, 0x40),
            _ => (100, 0),
        };
        bits.bits(8, profile)
            .bits(8, constraints)
            .bits(8, self.level.into())
            .ue(0); // seq_parameter_set_id
        if self.high() {
            bits.ue(1) // chroma_format_idc
                .ue(0) // bit_depth_luma_minus8
                .ue(0) // bit_depth_chroma_minus8
                .flag(false) // qpprime_y_zero_transform_bypass_flag
                .flag(false); // seq_scaling_matrix_present_flag
        }
        bits.ue(ORDER_BITS - 4) // log2_max_frame_num_minus4
            .ue(0) // pic_order_cnt_type
            .ue(ORDER_BITS + 1 - 4) // log2_max_pic_order_cnt_lsb_minus4
            .ue(1) // max_num_ref_frames
            .flag(false) // gaps_in_frame_num_value_allowed_flag
            .ue(u32::from(self.blocks.0) - 1)
            .ue(u32::from(self.blocks.1) - 1)
            .flag(true) // frame_mbs_only_flag
            .flag(true); // direct_8x8_inference_flag
        let (right, bottom) = self.crop;
        bits.flag(self.crop != (0, 0));
        if self.crop != (0, 0) {
            bits.ue(0).ue(right).ue(0).ue(bottom);
        }
        let frame = &self.settings.frame;
        let (units, scale) = frame_clock(self.settings.frame_rate);
        bits.flag(true); // vui_parameters_present_flag
        write_vui_signal(&mut bits, frame.sample_aspect, frame.color);
        bits.flag(false) // chroma_loc_info_present_flag
            .flag(true) // timing_info_present_flag
            .bits(32, units)
            .bits(32, scale.saturating_mul(2)) // in fields
            .flag(false) // fixed_frame_rate_flag
            .flag(false) // nal_hrd_parameters_present_flag
            .flag(false) // vcl_hrd_parameters_present_flag
            .flag(false) // pic_struct_present_flag
            .flag(true) // bitstream_restriction_flag
            .flag(true) // motion_vectors_over_pic_boundaries_flag
            .ue(0) // max_bytes_per_pic_denom
            .ue(0) // max_bits_per_mb_denom
            .ue(LOG2_MAX_MV)
            .ue(LOG2_MAX_MV)
            .ue(0) // max_num_reorder_frames
            .ue(1) // max_dec_frame_buffering
            .trailing();
        nal(&[NAL_SPS], bits)
    }

    fn pps(&self) -> Header {
        let mut bits = BitWriter::new();
        bits.ue(0) // pic_parameter_set_id
            .ue(0) // seq_parameter_set_id
            .flag(self.cabac())
            .flag(false) // bottom_field_pic_order_in_frame_present_flag
            .ue(0) // num_slice_groups_minus1
            .ue(0) // num_ref_idx_l0_default_active_minus1
            .ue(0) // num_ref_idx_l1_default_active_minus1
            .flag(false) // weighted_pred_flag
            .bits(2, 0) // weighted_bipred_idc
            .se(i32::from(INIT_QP) - 26)
            .se(0) // pic_init_qs_minus26
            .se(0) // chroma_qp_index_offset
            .flag(true) // deblocking_filter_control_present_flag
            .flag(false) // constrained_intra_pred_flag
            .flag(false); // redundant_pic_cnt_present_flag
        if self.high() {
            bits.flag(true) // transform_8x8_mode_flag
                .flag(false) // pic_scaling_matrix_present_flag
                .se(0); // second_chroma_qp_index_offset
        }
        bits.trailing();
        nal(&[NAL_PPS], bits)
    }

    fn slice_header(&self, picture: &Picture) -> Header {
        let slice = if picture.key() { SLICE_I } else { SLICE_P };
        let mut bits = BitWriter::new();
        bits.ue(0) // first_mb_in_slice
            .ue(u32::from(slice) + 5) // all slices of the picture are of this type
            .ue(0) // pic_parameter_set_id
            .bits(ORDER_BITS, picture.order()); // frame_num
        if picture.key() {
            bits.ue(idr_pic_id(picture).into());
        }
        bits.bits(ORDER_BITS + 1, 2 * picture.order()); // pic_order_cnt_lsb
        if picture.key() {
            bits.flag(false) // no_output_of_prior_pics_flag
                .flag(false); // long_term_reference_flag
        } else {
            bits.flag(false) // num_ref_idx_active_override_flag
                .flag(false) // ref_pic_list_modification_flag_l0
                .flag(false); // adaptive_ref_pic_marking_mode_flag
            if self.cabac() {
                bits.ue(0); // cabac_init_idc
            }
        }
        bits.se(self.qp_delta(picture).into())
            .ue(0) // disable_deblocking_filter_idc
            .se(0) // slice_alpha_c0_offset_div2
            .se(0); // slice_beta_offset_div2
        nal(&[if picture.key() { NAL_IDR } else { NAL_SLICE }], bits)
    }

    const fn qp_delta(&self, picture: &Picture) -> i8 {
        self.quantizer(picture).cast_signed() - INIT_QP.cast_signed()
    }

    /// The sequence parameters.
    pub fn sequence(&self) -> SequenceH264 {
        let mut sequence = SequenceH264::zeroed();
        let interval = self.settings.keyframes.max_interval.get();
        sequence.level_idc = self.level;
        sequence.intra_period = interval;
        sequence.intra_idr_period = interval;
        sequence.ip_period = 1;
        sequence.bits_per_second = self.peak;
        sequence.max_num_ref_frames = 1;
        (
            sequence.picture_width_in_mbs,
            sequence.picture_height_in_mbs,
        ) = self.blocks;
        sequence.seq_fields = SequenceH264::CHROMA_420
            | SequenceH264::FRAME_MBS_ONLY
            | SequenceH264::DIRECT_8X8_INFERENCE
            | (ORDER_BITS - 4) << SequenceH264::LOG2_MAX_FRAME_NUM_MINUS4_SHIFT
            | (ORDER_BITS + 1 - 4) << SequenceH264::LOG2_MAX_POC_LSB_MINUS4_SHIFT;
        sequence.frame_cropping_flag = (self.crop != (0, 0)).into();
        sequence.frame_crop_right_offset = self.crop.0;
        sequence.frame_crop_bottom_offset = self.crop.1;
        sequence.vui_parameters_present_flag = 1;
        sequence.vui_fields = SequenceH264::VUI_TIMING
            | SequenceH264::VUI_BITSTREAM_RESTRICTION
            | SequenceH264::VUI_MV_OVER_BOUNDARIES
            | LOG2_MAX_MV << SequenceH264::VUI_LOG2_MAX_MV_HORIZONTAL_SHIFT
            | LOG2_MAX_MV << SequenceH264::VUI_LOG2_MAX_MV_VERTICAL_SHIFT;
        if let Some((code, width, height)) = extended_aspect(self.settings.frame.sample_aspect) {
            sequence.vui_fields |= SequenceH264::VUI_ASPECT_RATIO;
            sequence.aspect_ratio_idc = code;
            sequence.sar_width = width;
            sequence.sar_height = height;
        }
        let (units, scale) = frame_clock(self.settings.frame_rate);
        sequence.num_units_in_tick = units;
        sequence.time_scale = scale.saturating_mul(2);
        sequence
    }

    fn picture(&self, picture: &Picture) -> PictureH264 {
        let mut parameters = PictureH264::zeroed();
        parameters.curr_pic = reference(picture.surface, picture.number, 0);
        parameters.reference_frames = [RefH264::INVALID; 16];
        parameters.coded_buf = picture.coded;
        parameters.frame_num = u16::try_from(picture.order()).unwrap_or(0);
        parameters.pic_init_qp = INIT_QP;
        parameters.pic_fields =
            PictureH264::REFERENCE | PictureH264::DEBLOCKING_FILTER_CONTROL_PRESENT;
        if self.cabac() {
            parameters.pic_fields |= PictureH264::ENTROPY_CODING_MODE;
        }
        if self.high() {
            parameters.pic_fields |= PictureH264::TRANSFORM_8X8_MODE;
        }
        if picture.key() {
            parameters.pic_fields |= PictureH264::IDR;
        } else {
            parameters.reference_frames[0] = before(picture);
        }
        parameters
    }

    fn slice(&self, picture: &Picture) -> SliceH264 {
        let mut slice = SliceH264::zeroed();
        slice.num_macroblocks = u32::from(self.blocks.0) * u32::from(self.blocks.1);
        slice.macroblock_info = INVALID_ID;
        slice.slice_type = if picture.key() { SLICE_I } else { SLICE_P };
        slice.idr_pic_id = idr_pic_id(picture);
        slice.pic_order_cnt_lsb = u16::try_from(2 * picture.order()).unwrap_or(0);
        slice.ref_pic_list0 = [RefH264::INVALID; 32];
        slice.ref_pic_list1 = [RefH264::INVALID; 32];
        if !picture.key() {
            slice.ref_pic_list0[0] = before(picture);
        }
        slice.slice_qp_delta = self.qp_delta(picture);
        slice
    }

    /// Adds the picture's parameters and headers.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn describe(
        &self,
        picture: &Picture,
        parameters: &mut Parameters<'_>,
    ) -> Result<(), EncodeError> {
        if picture.key() {
            parameters.add_header(PACKED_HEADER_SEQUENCE, PACKED_TYPE_SEQUENCE, &self.sps())?;
        }
        parameters.add(&self.picture(picture))?;
        if picture.key() {
            parameters.add_header(PACKED_HEADER_PICTURE, PACKED_TYPE_PICTURE, &self.pps())?;
        }
        parameters.add_header(
            PACKED_HEADER_SLICE,
            PACKED_TYPE_SLICE,
            &self.slice_header(picture),
        )?;
        parameters.add(&self.slice(picture))
    }
}

/// Differs from one IDR picture to the next, which may follow it directly.
fn idr_pic_id(picture: &Picture) -> u16 {
    u16::from(picture.key() && !picture.keys.is_multiple_of(2))
}

const fn reference(surface: u32, number: u32, flags: u32) -> RefH264 {
    let order = 2 * number.cast_signed();
    RefH264 {
        picture_id: surface,
        frame_idx: number % (1 << ORDER_BITS),
        flags,
        top_field_order_cnt: order,
        bottom_field_order_cnt: order,
        reserved: [0; 4],
    }
}

/// The picture before `picture`.
const fn before(picture: &Picture) -> RefH264 {
    reference(
        picture.reference,
        picture.number - 1,
        RefH264::SHORT_TERM_REFERENCE,
    )
}

#[cfg(test)]
mod tests {
    use moosicbox_video_codec_config::avc::{AvcConfig, SpsInfo};
    use moosicbox_video_pipeline_models::VideoCodec;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{fake::settings, ffi::RC_CQP};

    fn stream(profile: CodecProfile) -> H264Stream {
        let settings = settings(VideoCodec::H264);
        let shape = Shape {
            width: 1_920,
            height: 1_080,
            surface_width: 1_920,
            surface_height: 1_088,
            ten_bit: false,
        };
        H264Stream::new(&settings, profile, &Rate::new(&settings, RC_CQP), &shape).unwrap()
    }

    #[test]
    fn parameter_sets_say_what_the_stream_is() {
        for (profile, idc, constraints) in [
            (CodecProfile::H264High, 100, 0),
            (CodecProfile::H264Main, 77, 0x40),
            (CodecProfile::H264ConstrainedBaseline, 66, 0xC0),
        ] {
            let stream = stream(profile);
            let info = SpsInfo::parse(&stream.sps().data[4..]).unwrap();
            assert_eq!((info.profile_idc, info.constraints), (idc, constraints));
            assert_eq!((info.width, info.height), (1_920, 1_080));
            assert_eq!(info.level_idc, stream.level);
            assert_eq!((info.frame_num_bits, info.pic_order_cnt_bits), (8, Some(9)));
            assert_eq!(info.max_num_ref_frames, 1);
            let both = [stream.sps().data, stream.pps().data].concat();
            assert!(AvcConfig::from_annex_b(&both).is_ok());
        }
    }

    #[test]
    fn structures_and_headers_agree() {
        let stream = stream(CodecProfile::H264High);
        let sequence = stream.sequence();
        assert_eq!(
            (
                sequence.picture_width_in_mbs,
                sequence.picture_height_in_mbs
            ),
            (120, 68)
        );
        assert_eq!(sequence.frame_crop_bottom_offset, 4);

        let mut picture = Picture {
            number: 0,
            keys: 1,
            surface: 5,
            reference: 6,
            coded: 7,
        };
        let key = stream.picture(&picture);
        assert_eq!(key.pic_fields, 0b11_0000_1011);
        assert_eq!(key.reference_frames[0].picture_id, INVALID_ID);
        assert_eq!(stream.slice(&picture).idr_pic_id, 1);
        // first_mb 1, slice_type 0001000, pps 1, frame_num 0, idr_pic_id 010, 9 bits of order
        assert_eq!(
            stream.slice_header(&picture).data[..8],
            [0, 0, 0, 1, 0x65, 0b1000_1000, 0b1000_0000, 0b0010_0000]
        );

        picture.number = 300;
        let next = stream.picture(&picture);
        assert_eq!(
            (next.frame_num, next.curr_pic.top_field_order_cnt),
            (44, 600)
        );
        assert_eq!(next.reference_frames[0].picture_id, 6);
        assert_eq!(next.reference_frames[0].frame_idx, 43);
        let slice = stream.slice(&picture);
        assert_eq!((slice.slice_type, slice.pic_order_cnt_lsb), (SLICE_P, 88));
        assert_eq!(slice.ref_pic_list0[0].top_field_order_cnt, 598);
        assert_eq!(slice.ref_pic_list0[1].picture_id, INVALID_ID);
        assert_eq!(slice.num_macroblocks, 8_160);
    }
}
