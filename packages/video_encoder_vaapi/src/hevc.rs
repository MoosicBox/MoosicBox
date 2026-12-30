//! HEVC headers and parameters: one slice a picture, each predicted from the one before.

use moosicbox_video_codec_config::{avc::write_vui_signal, bits::BitWriter};
use moosicbox_video_encoder::{EncodeError, level};
use moosicbox_video_pipeline_models::EncoderSettings;

use crate::{
    ffi::{
        PACKED_HEADER_PICTURE, PACKED_HEADER_SEQUENCE, PACKED_HEADER_SLICE, PACKED_TYPE_PICTURE,
        PACKED_TYPE_SEQUENCE, PACKED_TYPE_SLICE, PictureHevc, RefHevc, SequenceHevc, SliceHevc,
        Zeroed as _,
    },
    limits::Offer,
    rate::Rate,
    session::{Header, Parameters, Shape},
    stream::{ORDER_BITS, Picture, extended_aspect, frame_clock, nal},
};

/// `nal_unit_type`s.
const NAL_TRAIL_R: u8 = 1;
const NAL_IDR_W_RADL: u8 = 19;
const NAL_VPS: u8 = 32;
const NAL_SPS: u8 = 33;
const NAL_PPS: u8 = 34;

/// `slice_type`.
const SLICE_B: u8 = 0;
const SLICE_P: u8 = 1;
const SLICE_I: u8 = 2;

/// The motion vector range in the bitstream restrictions: that of the format.
const LOG2_MAX_MV: u32 = 15;

/// `init_qp_minus26` plus 26.
const INIT_QP: u8 = 26;

const MAX_MERGE_CANDIDATES: u8 = 5;

/// Block sizes, as logarithms, and how deep transform blocks split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Blocks {
    max_coding: u8,
    min_coding: u8,
    max_transform: u8,
    min_transform: u8,
    depth_inter: u8,
    depth_intra: u8,
}

impl Blocks {
    /// The sizes the driver states (`VAConfigAttribValEncHEVCBlockSizes`), or those that the
    /// drivers from before they could be stated work with.
    fn new(offer: &Offer) -> Self {
        let Some(sizes) = offer.hevc_block_sizes else {
            return Self {
                max_coding: 5,
                min_coding: 4,
                max_transform: 5,
                min_transform: 2,
                depth_inter: 3,
                depth_intra: 3,
            };
        };
        let field = |index: u32| u8::try_from(sizes >> (2 * index) & 3).unwrap_or(0);
        Self {
            max_coding: field(0) + 3,
            min_coding: field(2) + 3,
            max_transform: field(3) + 2,
            min_transform: field(4) + 2,
            depth_inter: field(5),
            depth_intra: field(7),
        }
    }
}

/// The side of the smallest coding block, which the coded size must be a multiple of.
pub fn min_coding_block(offer: &Offer) -> u32 {
    1 << Blocks::new(offer).min_coding
}

/// The coding tools used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Independent flags of the format.
struct Tools {
    asymmetric_partitions: bool,
    adaptive_offset: bool,
    temporal_motion: bool,
    strong_smoothing: bool,
    sign_hiding: bool,
    transform_skip: bool,
    quantizer_delta: bool,
}

impl Tools {
    /// The tools the driver states (`VAConfigAttribValEncHEVCFeatures`, 2 bits each: 1 for
    /// those it has, 2 for those it cannot do without), or those that the drivers from before
    /// they could be stated work with. A controlled rate needs quantisers to vary.
    fn new(offer: &Offer, rate: &Rate) -> Self {
        let controlled = rate.control.is_some();
        let Some(features) = offer.hevc_features else {
            return Self {
                asymmetric_partitions: true,
                adaptive_offset: false,
                temporal_motion: false,
                strong_smoothing: false,
                sign_hiding: false,
                transform_skip: false,
                quantizer_delta: controlled,
            };
        };
        let has = |index: u32| features >> (2 * index) & 3 != 0;
        let needs = |index: u32| features >> (2 * index) & 2 != 0;
        Self {
            asymmetric_partitions: has(2),
            adaptive_offset: has(3),
            temporal_motion: has(5),
            strong_smoothing: has(6),
            sign_hiding: needs(8),
            transform_skip: needs(10),
            quantizer_delta: controlled && has(11) || needs(11),
        }
    }
}

/// An HEVC stream.
pub struct HevcStream {
    settings: EncoderSettings,
    level: u8,
    ten_bit: bool,
    /// The quantisers for keyframes and others.
    quantizers: (u8, u8),
    peak: u32,
    blocks: Blocks,
    tools: Tools,
    /// Whether predicted slices name the reference in both lists.
    two_lists: bool,
    /// The coded size.
    width: u32,
    height: u32,
    /// Pairs of samples cropped at the right and the bottom.
    crop: (u32, u32),
}

impl HevcStream {
    /// The stream for `settings`: codes the whole surfaces of `shape` and crops them to the
    /// picture.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::NoLevel`] if no level allows the stream
    pub fn new(
        settings: &EncoderSettings,
        offer: &Offer,
        rate: &Rate,
        shape: &Shape,
    ) -> Result<Self, EncodeError> {
        Ok(Self {
            settings: *settings,
            level: level(settings, 1)?,
            ten_bit: shape.ten_bit,
            quantizers: (rate.key_quantizer, rate.quantizer),
            peak: rate.peak,
            blocks: Blocks::new(offer),
            tools: Tools::new(offer, rate),
            two_lists: offer.two_lists,
            width: shape.surface_width,
            height: shape.surface_height,
            crop: (
                (shape.surface_width - shape.width) / 2,
                (shape.surface_height - shape.height) / 2,
            ),
        })
    }

    const fn slice_type(&self, picture: &Picture) -> u8 {
        if picture.key() {
            SLICE_I
        } else if self.two_lists {
            SLICE_B
        } else {
            SLICE_P
        }
    }

    const fn qp_delta(&self, picture: &Picture) -> i8 {
        let quantizer = if picture.key() {
            self.quantizers.0
        } else {
            self.quantizers.1
        };
        quantizer.cast_signed() - INIT_QP.cast_signed()
    }

    const fn profile_idc(&self) -> u8 {
        if self.ten_bit { 2 } else { 1 }
    }

    /// `profile_tier_level`, for one layer.
    fn profile_tier_level(&self, bits: &mut BitWriter) {
        // Main streams are Main 10 streams as well.
        let compatible = if self.ten_bit { 1 << 29 } else { 0b11 << 29 };
        bits.bits(2, 0) // general_profile_space
            .flag(false) // general_tier_flag
            .bits(5, self.profile_idc().into())
            .bits(32, compatible)
            .flag(true) // general_progressive_source_flag
            .flag(false) // general_interlaced_source_flag
            .flag(true) // general_non_packed_constraint_flag
            .flag(true) // general_frame_only_constraint_flag
            .bits(32, 0)
            .bits(12, 0)
            .bits(8, self.level.into());
    }

    /// `sps_max_dec_pic_buffering_minus1` and the like: one reference, nothing reordered.
    fn ordering(bits: &mut BitWriter) {
        bits.flag(true) // sub_layer_ordering_info_present_flag
            .ue(1)
            .ue(0)
            .ue(0);
    }

    fn vps(&self) -> Header {
        let mut bits = BitWriter::new();
        bits.bits(4, 0) // vps_video_parameter_set_id
            .flag(true) // vps_base_layer_internal_flag
            .flag(true) // vps_base_layer_available_flag
            .bits(6, 0) // vps_max_layers_minus1
            .bits(3, 0) // vps_max_sub_layers_minus1
            .flag(true) // vps_temporal_id_nesting_flag
            .bits(16, 0xFFFF);
        self.profile_tier_level(&mut bits);
        Self::ordering(&mut bits);
        let (units, scale) = frame_clock(self.settings.frame_rate);
        bits.bits(6, 0) // vps_max_layer_id
            .ue(0) // vps_num_layer_sets_minus1
            .flag(true) // vps_timing_info_present_flag
            .bits(32, units)
            .bits(32, scale)
            .flag(false) // vps_poc_proportional_to_timing_flag
            .ue(0) // vps_num_hrd_parameters
            .flag(false) // vps_extension_flag
            .trailing();
        nal(&nal_header(NAL_VPS), bits)
    }

    fn sps(&self) -> Header {
        let blocks = &self.blocks;
        let mut bits = BitWriter::new();
        bits.bits(4, 0) // sps_video_parameter_set_id
            .bits(3, 0) // sps_max_sub_layers_minus1
            .flag(true); // sps_temporal_id_nesting_flag
        self.profile_tier_level(&mut bits);
        let depth = if self.ten_bit { 2 } else { 0 };
        bits.ue(0) // sps_seq_parameter_set_id
            .ue(1) // chroma_format_idc
            .ue(self.width)
            .ue(self.height)
            .flag(self.crop != (0, 0));
        if self.crop != (0, 0) {
            bits.ue(0).ue(self.crop.0).ue(0).ue(self.crop.1);
        }
        bits.ue(depth) // bit_depth_luma_minus8
            .ue(depth) // bit_depth_chroma_minus8
            .ue(ORDER_BITS - 4); // log2_max_pic_order_cnt_lsb_minus4
        Self::ordering(&mut bits);
        bits.ue((blocks.min_coding - 3).into())
            .ue((blocks.max_coding - blocks.min_coding).into())
            .ue((blocks.min_transform - 2).into())
            .ue((blocks.max_transform - blocks.min_transform).into())
            .ue(blocks.depth_inter.into())
            .ue(blocks.depth_intra.into())
            .flag(false) // scaling_list_enabled_flag
            .flag(self.tools.asymmetric_partitions)
            .flag(self.tools.adaptive_offset)
            .flag(false) // pcm_enabled_flag
            .ue(0) // num_short_term_ref_pic_sets: slices carry their own
            .flag(false) // long_term_ref_pics_present_flag
            .flag(self.tools.temporal_motion)
            .flag(self.tools.strong_smoothing)
            .flag(true); // vui_parameters_present_flag
        self.vui(&mut bits);
        bits.flag(false) // sps_extension_present_flag
            .trailing();
        nal(&nal_header(NAL_SPS), bits)
    }

    fn vui(&self, bits: &mut BitWriter) {
        let frame = &self.settings.frame;
        let (units, scale) = frame_clock(self.settings.frame_rate);
        write_vui_signal(bits, frame.sample_aspect, frame.color);
        bits.flag(false) // chroma_loc_info_present_flag
            .flag(false) // neutral_chroma_indication_flag
            .flag(false) // field_seq_flag
            .flag(false) // frame_field_info_present_flag
            .flag(false) // default_display_window_flag
            .flag(true) // vui_timing_info_present_flag
            .bits(32, units)
            .bits(32, scale)
            .flag(false) // vui_poc_proportional_to_timing_flag
            .flag(false) // vui_hrd_parameters_present_flag
            .flag(true) // bitstream_restriction_flag
            .flag(false) // tiles_fixed_structure_flag
            .flag(true) // motion_vectors_over_pic_boundaries_flag
            .flag(true) // restricted_ref_pic_lists_flag
            .ue(0) // min_spatial_segmentation_idc
            .ue(0) // max_bytes_per_pic_denom
            .ue(0) // max_bits_per_min_cu_denom
            .ue(LOG2_MAX_MV)
            .ue(LOG2_MAX_MV);
    }

    fn pps(&self) -> Header {
        let mut bits = BitWriter::new();
        bits.ue(0) // pps_pic_parameter_set_id
            .ue(0) // pps_seq_parameter_set_id
            .flag(false) // dependent_slice_segments_enabled_flag
            .flag(false) // output_flag_present_flag
            .bits(3, 0) // num_extra_slice_header_bits
            .flag(self.tools.sign_hiding)
            .flag(false) // cabac_init_present_flag
            .ue(0) // num_ref_idx_l0_default_active_minus1
            .ue(0) // num_ref_idx_l1_default_active_minus1
            .se(i32::from(INIT_QP) - 26)
            .flag(false) // constrained_intra_pred_flag
            .flag(self.tools.transform_skip)
            .flag(self.tools.quantizer_delta);
        if self.tools.quantizer_delta {
            bits.ue(0); // diff_cu_qp_delta_depth
        }
        bits.se(0) // pps_cb_qp_offset
            .se(0) // pps_cr_qp_offset
            .flag(false) // pps_slice_chroma_qp_offsets_present_flag
            .flag(false) // weighted_pred_flag
            .flag(false) // weighted_bipred_flag
            .flag(false) // transquant_bypass_enabled_flag
            .flag(false) // tiles_enabled_flag
            .flag(false) // entropy_coding_sync_enabled_flag
            .flag(true) // pps_loop_filter_across_slices_enabled_flag
            .flag(false) // deblocking_filter_control_present_flag
            .flag(false) // pps_scaling_list_data_present_flag
            .flag(false) // lists_modification_present_flag
            .ue(0) // log2_parallel_merge_level_minus2
            .flag(false) // slice_segment_header_extension_present_flag
            .flag(false) // pps_extension_present_flag
            .trailing();
        nal(&nal_header(NAL_PPS), bits)
    }

    fn slice_header(&self, picture: &Picture) -> Header {
        let slice = self.slice_type(picture);
        let mut bits = BitWriter::new();
        bits.flag(true); // first_slice_segment_in_pic_flag
        if picture.key() {
            bits.flag(false); // no_output_of_prior_pics_flag
        }
        bits.ue(0) // slice_pic_parameter_set_id
            .ue(slice.into());
        if !picture.key() {
            bits.bits(ORDER_BITS, picture.order()) // slice_pic_order_cnt_lsb
                .flag(false) // short_term_ref_pic_set_sps_flag
                .ue(1) // num_negative_pics
                .ue(0) // num_positive_pics
                .ue(0) // delta_poc_s0_minus1
                .flag(true); // used_by_curr_pic_s0_flag
            if self.tools.temporal_motion {
                bits.flag(true); // slice_temporal_mvp_enabled_flag
            }
        }
        if self.tools.adaptive_offset {
            bits.flag(true) // slice_sao_luma_flag
                .flag(true); // slice_sao_chroma_flag
        }
        if !picture.key() {
            bits.flag(false); // num_ref_idx_active_override_flag
            if slice == SLICE_B {
                bits.flag(false); // mvd_l1_zero_flag
                if self.tools.temporal_motion {
                    bits.flag(true); // collocated_from_l0_flag
                }
            }
            bits.ue(u32::from(5 - MAX_MERGE_CANDIDATES)); // five_minus_max_num_merge_cand
        }
        bits.se(self.qp_delta(picture).into())
            .flag(true) // slice_loop_filter_across_slices_enabled_flag
            .trailing(); // byte_alignment(), which belongs to the header
        nal(&nal_header(nal_type(picture)), bits)
    }

    /// The sequence parameters.
    pub fn sequence(&self) -> SequenceHevc {
        let mut sequence = SequenceHevc::zeroed();
        let interval = self.settings.keyframes.max_interval.get();
        let side = |side: u32| u16::try_from(side).unwrap_or(u16::MAX);
        let (blocks, tools) = (&self.blocks, &self.tools);
        sequence.general_profile_idc = self.profile_idc();
        sequence.general_level_idc = self.level;
        sequence.intra_period = interval;
        sequence.intra_idr_period = interval;
        sequence.ip_period = 1;
        sequence.bits_per_second = self.peak;
        sequence.pic_width_in_luma_samples = side(self.width);
        sequence.pic_height_in_luma_samples = side(self.height);
        let depth = if self.ten_bit { 2 } else { 0 };
        sequence.seq_fields = SequenceHevc::CHROMA_420
            | depth << SequenceHevc::BIT_DEPTH_LUMA_MINUS8_SHIFT
            | depth << SequenceHevc::BIT_DEPTH_CHROMA_MINUS8_SHIFT
            | flags(&[
                (tools.strong_smoothing, SequenceHevc::STRONG_INTRA_SMOOTHING),
                (tools.asymmetric_partitions, SequenceHevc::AMP),
                (tools.adaptive_offset, SequenceHevc::SAMPLE_ADAPTIVE_OFFSET),
                (tools.temporal_motion, SequenceHevc::TEMPORAL_MVP),
            ]);
        sequence.log2_min_luma_coding_block_size_minus3 = blocks.min_coding - 3;
        sequence.log2_diff_max_min_luma_coding_block_size = blocks.max_coding - blocks.min_coding;
        sequence.log2_min_transform_block_size_minus2 = blocks.min_transform - 2;
        sequence.log2_diff_max_min_transform_block_size =
            blocks.max_transform - blocks.min_transform;
        sequence.max_transform_hierarchy_depth_inter = blocks.depth_inter;
        sequence.max_transform_hierarchy_depth_intra = blocks.depth_intra;
        sequence.vui_parameters_present_flag = 1;
        sequence.vui_fields = SequenceHevc::VUI_TIMING;
        if let Some((code, width, height)) = extended_aspect(self.settings.frame.sample_aspect) {
            sequence.vui_fields |= SequenceHevc::VUI_ASPECT_RATIO;
            sequence.aspect_ratio_idc = code;
            sequence.sar_width = width;
            sequence.sar_height = height;
        }
        (sequence.vui_num_units_in_tick, sequence.vui_time_scale) =
            frame_clock(self.settings.frame_rate);
        sequence
    }

    fn picture(&self, picture: &Picture) -> PictureHevc {
        let tools = &self.tools;
        let mut parameters = PictureHevc::zeroed();
        parameters.decoded_curr_pic = reference(picture.surface, picture.number, 0);
        parameters.reference_frames = [RefHevc::INVALID; 15];
        parameters.coded_buf = picture.coded;
        parameters.collocated_ref_pic_index = 0xFF;
        parameters.pic_init_qp = INIT_QP;
        parameters.nal_unit_type = nal_type(picture);
        // coding_type: 1 for intra, 2 for predicted pictures, whichever slices those have.
        let coding_type = if picture.key() { 1 } else { 2 };
        parameters.pic_fields = coding_type << PictureHevc::CODING_TYPE_SHIFT
            | PictureHevc::REFERENCE
            | PictureHevc::LOOP_FILTER_ACROSS_SLICES
            | flags(&[
                (picture.key(), PictureHevc::IDR),
                (tools.sign_hiding, PictureHevc::SIGN_DATA_HIDING),
                (tools.transform_skip, PictureHevc::TRANSFORM_SKIP),
                (tools.quantizer_delta, PictureHevc::CU_QP_DELTA),
            ]);
        if !picture.key() {
            parameters.reference_frames[0] = before(picture);
            if tools.temporal_motion {
                parameters.collocated_ref_pic_index = 0;
            }
        }
        parameters
    }

    fn slice(&self, picture: &Picture) -> SliceHevc {
        let tools = &self.tools;
        let across = |side: u32| side.div_ceil(1 << self.blocks.max_coding);
        let mut slice = SliceHevc::zeroed();
        slice.num_ctu_in_slice = across(self.width) * across(self.height);
        slice.slice_type = self.slice_type(picture);
        slice.ref_pic_list0 = [RefHevc::INVALID; 15];
        slice.ref_pic_list1 = [RefHevc::INVALID; 15];
        slice.max_num_merge_cand = MAX_MERGE_CANDIDATES;
        slice.slice_qp_delta = self.qp_delta(picture);
        slice.slice_fields = SliceHevc::LAST_SLICE_OF_PIC
            | SliceHevc::LOOP_FILTER_ACROSS_SLICES
            | SliceHevc::COLLOCATED_FROM_L0
            | flags(&[
                (tools.adaptive_offset, SliceHevc::SAO_LUMA),
                (tools.adaptive_offset, SliceHevc::SAO_CHROMA),
                (
                    tools.temporal_motion && !picture.key(),
                    SliceHevc::TEMPORAL_MVP,
                ),
            ]);
        if !picture.key() {
            slice.ref_pic_list0[0] = before(picture);
            if self.two_lists {
                slice.ref_pic_list1[0] = before(picture);
            }
        }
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
            // Both are "the sequence header" to the driver.
            let (mut both, sps) = (self.vps(), self.sps());
            both.data.extend(sps.data);
            both.bits = both.data.len() * 8;
            parameters.add_header(PACKED_HEADER_SEQUENCE, PACKED_TYPE_SEQUENCE, &both)?;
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

/// The bits whose conditions hold.
fn flags(bits: &[(bool, u32)]) -> u32 {
    (bits.iter())
        .filter(|(set, _)| *set)
        .fold(0, |all, (_, bit)| all | bit)
}

const fn nal_type(picture: &Picture) -> u8 {
    if picture.key() {
        NAL_IDR_W_RADL
    } else {
        NAL_TRAIL_R
    }
}

/// The NAL unit header: layer 0, temporal layer 0.
const fn nal_header(nal_type: u8) -> [u8; 2] {
    [nal_type << 1, 1]
}

const fn reference(surface: u32, number: u32, flags: u32) -> RefHevc {
    RefHevc {
        picture_id: surface,
        pic_order_cnt: number.cast_signed(),
        flags,
        reserved: [0; 4],
    }
}

/// The picture before `picture`.
const fn before(picture: &Picture) -> RefHevc {
    reference(
        picture.reference,
        picture.number - 1,
        RefHevc::RPS_ST_CURR_BEFORE,
    )
}

#[cfg(test)]
mod tests {
    use moosicbox_video_codec_config::hevc::{HevcConfig, SpsInfo};
    use moosicbox_video_pipeline_models::{CodecProfile, VideoCodec};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{
        fake::settings,
        ffi::{INVALID_ID, RC_CQP, RC_VBR},
        limits::tests::offer,
    };

    /// As a newer driver states them: 64x64 to 8x8 coding blocks, 32x32 to 4x4 transforms two
    /// deep; and all tools of [`Tools`] but sign hiding, none of them needed.
    const BLOCK_SIZES: u32 = 0b10_10_10_10_00_11_00_11_11;
    const FEATURES: u32 = 0b01_01_00_00_00_01_01_00_01_01_00_00;

    fn stream(offer: &Offer, ten_bit: bool) -> HevcStream {
        let settings = settings(VideoCodec::Hevc);
        let shape = Shape {
            width: 1_920,
            height: 1_080,
            surface_width: 1_920,
            surface_height: 1_088,
            ten_bit,
        };
        let rate = Rate::new(&settings, offer.rate_controls);
        HevcStream::new(&settings, offer, &rate, &shape).unwrap()
    }

    #[test]
    fn parameter_sets_say_what_the_stream_is() {
        for (profile, idc, depth) in [
            (CodecProfile::HevcMain, 1, 8),
            (CodecProfile::HevcMain10, 2, 10),
        ] {
            let stream = stream(&offer(profile), depth == 10);
            let info = SpsInfo::parse(&stream.sps().data[4..]).unwrap();
            assert_eq!(info.profile_idc(), idc);
            assert_eq!(info.level_idc(), stream.level);
            assert_eq!((info.bit_depth_luma, info.bit_depth_chroma), (depth, depth));
            assert_eq!((info.width, info.height), (1_920, 1_080));
            let all = [stream.vps().data, stream.sps().data, stream.pps().data].concat();
            assert!(HevcConfig::from_annex_b(&all).is_ok());
        }
    }

    #[test]
    fn blocks_and_tools_are_the_drivers() {
        let old = offer(CodecProfile::HevcMain);
        assert_eq!(min_coding_block(&old), 16);
        let new = Offer {
            hevc_block_sizes: Some(BLOCK_SIZES),
            hevc_features: Some(FEATURES),
            ..old
        };
        assert_eq!(min_coding_block(&new), 8);
        assert_eq!(
            Blocks::new(&new),
            Blocks {
                max_coding: 6,
                min_coding: 3,
                max_transform: 5,
                min_transform: 2,
                depth_inter: 2,
                depth_intra: 2,
            }
        );
        let mut settings = settings(VideoCodec::Hevc);
        let constant = Rate::new(&settings, RC_CQP);
        settings.rate_control = moosicbox_video_pipeline_models::RateControl::Cbr {
            kbps: core::num::NonZeroU32::MIN,
        };
        let controlled = Rate::new(&settings, RC_VBR);
        let tools = Tools::new(&new, &constant);
        assert!(tools.asymmetric_partitions && tools.adaptive_offset);
        assert!(tools.temporal_motion && tools.strong_smoothing);
        assert!(!tools.sign_hiding && !tools.transform_skip && !tools.quantizer_delta);
        assert!(Tools::new(&new, &controlled).quantizer_delta);
        assert!(Tools::new(&old, &controlled).quantizer_delta);
        let needed = Offer {
            hevc_features: Some(FEATURES | 0b10 << 22 | 0b10 << 16),
            ..new
        };
        let tools = Tools::new(&needed, &constant);
        assert!(tools.sign_hiding && tools.quantizer_delta);
    }

    #[test]
    fn structures_follow_the_picture() {
        let plain = offer(CodecProfile::HevcMain);
        let key = Picture {
            number: 0,
            keys: 0,
            surface: 5,
            reference: 6,
            coded: 7,
        };
        let next = Picture { number: 300, ..key };
        let stream = self::stream(&plain, false);
        assert_eq!(stream.picture(&key).nal_unit_type, 19);
        assert_eq!(
            stream.picture(&key).reference_frames[0].picture_id,
            INVALID_ID
        );
        let picture = stream.picture(&next);
        assert_eq!(picture.nal_unit_type, 1);
        assert_eq!(picture.reference_frames[0].pic_order_cnt, 299);
        let slice = stream.slice(&next);
        assert_eq!(slice.slice_type, SLICE_P);
        assert_eq!(slice.num_ctu_in_slice, 60 * 34);
        assert_eq!(slice.ref_pic_list0[0].picture_id, 6);
        assert_eq!(slice.ref_pic_list1[0].picture_id, INVALID_ID);

        // Where predicted slices need two lists, both hold the reference.
        let stream = self::stream(
            &Offer {
                two_lists: true,
                ..plain
            },
            false,
        );
        let slice = stream.slice(&next);
        assert_eq!(slice.slice_type, SLICE_B);
        assert_eq!(slice.ref_pic_list1[0].picture_id, 6);
        assert_eq!(stream.slice(&key).slice_type, SLICE_I);
    }
}
