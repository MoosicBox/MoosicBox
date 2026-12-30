//! The parts of libva's headers (`va.h`, `va_drm.h` and `va_enc_*.h`, 1.16 and later) that are
//! used.
//!
//! Field and constant names follow the headers, in Rust's case. Reserved fields must be zero,
//! so every structure is made with [`Zeroed::zeroed`]. Bit fields are plain integers here, with
//! constants for the bits and `SHIFT`s for the wider ones.

use core::{
    ffi::{c_char, c_int, c_uint, c_void},
    mem::MaybeUninit,
};

use libloading::Library;
use moosicbox_video_pipeline_models::Unsupported;

/// `VAStatus`.
pub type Status = c_int;
pub const SUCCESS: Status = 0;

/// `VADisplay`.
pub type RawDisplay = *mut c_void;

/// `VAGenericID` and the kinds of it: configurations, contexts, surfaces, buffers, images.
pub type Id = c_uint;
pub const INVALID_ID: Id = 0xFFFF_FFFF;

// VAProfile
pub const PROFILE_H264_MAIN: c_int = 6;
pub const PROFILE_H264_HIGH: c_int = 7;
pub const PROFILE_H264_CONSTRAINED_BASELINE: c_int = 13;
pub const PROFILE_HEVC_MAIN: c_int = 17;
pub const PROFILE_HEVC_MAIN10: c_int = 18;
pub const PROFILE_AV1_PROFILE0: c_int = 32;

// VAEntrypoint
pub const ENTRYPOINT_ENC_SLICE: c_int = 6;
pub const ENTRYPOINT_ENC_SLICE_LP: c_int = 8;

// VAConfigAttribType
pub const CONFIG_RT_FORMAT: c_uint = 0;
pub const CONFIG_RATE_CONTROL: c_uint = 5;
pub const CONFIG_ENC_PACKED_HEADERS: c_uint = 10;
pub const CONFIG_MAX_PICTURE_WIDTH: c_uint = 18;
pub const CONFIG_MAX_PICTURE_HEIGHT: c_uint = 19;
pub const CONFIG_ENC_QUALITY_RANGE: c_uint = 21;
pub const CONFIG_PREDICTION_DIRECTION: c_uint = 39;
pub const CONFIG_ENC_HEVC_FEATURES: c_uint = 50;
pub const CONFIG_ENC_HEVC_BLOCK_SIZES: c_uint = 51;
pub const CONFIG_ENC_AV1_EXT1: c_uint = 53;
pub const CONFIG_ENC_AV1_EXT2: c_uint = 54;
pub const ATTRIB_NOT_SUPPORTED: u32 = 0x8000_0000;

// VA_RT_FORMAT
pub const RT_FORMAT_YUV420: u32 = 0x1;
pub const RT_FORMAT_YUV420_10: u32 = 0x100;

// VA_RC
pub const RC_CBR: u32 = 0x2;
pub const RC_VBR: u32 = 0x4;
pub const RC_CQP: u32 = 0x10;
pub const RC_QVBR: u32 = 0x400;

/// `VA_PREDICTION_DIRECTION_BI_NOT_EMPTY`: predicted slices need both reference lists.
pub const PREDICTION_DIRECTION_BI_NOT_EMPTY: u32 = 0x4;

// VA_ENC_PACKED_HEADER
pub const PACKED_HEADER_SEQUENCE: u32 = 0x1;
pub const PACKED_HEADER_PICTURE: u32 = 0x2;
pub const PACKED_HEADER_SLICE: u32 = 0x4;

// VAEncPackedHeaderType
pub const PACKED_TYPE_SEQUENCE: u32 = 1;
pub const PACKED_TYPE_PICTURE: u32 = 2;
pub const PACKED_TYPE_SLICE: u32 = 3;

// VABufferType
pub const BUFFER_ENC_CODED: c_uint = 21;
pub const BUFFER_ENC_SEQUENCE: c_uint = 22;
pub const BUFFER_ENC_PICTURE: c_uint = 23;
pub const BUFFER_ENC_SLICE: c_uint = 24;
pub const BUFFER_PACKED_HEADER: c_uint = 25;
pub const BUFFER_PACKED_HEADER_DATA: c_uint = 26;
pub const BUFFER_ENC_MISC: c_uint = 27;

// VAEncMiscParameterType
pub const MISC_FRAME_RATE: u32 = 0;
pub const MISC_RATE_CONTROL: u32 = 1;
pub const MISC_HRD: u32 = 5;
pub const MISC_QUALITY_LEVEL: u32 = 6;

// VASurfaceAttribType
pub const SURFACE_PIXEL_FORMAT: c_int = 1;
pub const SURFACE_MIN_WIDTH: c_int = 2;
pub const SURFACE_MAX_WIDTH: c_int = 3;
pub const SURFACE_MIN_HEIGHT: c_int = 4;
pub const SURFACE_MAX_HEIGHT: c_int = 5;
pub const SURFACE_ALIGNMENT_SIZE: c_int = 10;
/// `VA_SURFACE_ATTRIB_SETTABLE`.
pub const SURFACE_ATTRIB_SETTABLE: u32 = 2;
/// `VAGenericValueTypeInteger`.
pub const VALUE_INTEGER: c_int = 1;

/// `VA_PROGRESSIVE`.
pub const PROGRESSIVE: c_int = 1;
pub const FOURCC_NV12: u32 = u32::from_le_bytes(*b"NV12");
pub const FOURCC_P010: u32 = u32::from_le_bytes(*b"P010");
/// `VA_LSB_FIRST`.
pub const LSB_FIRST: u32 = 1;
/// `VA_CODED_BUF_STATUS_BAD_BITSTREAM`.
pub const CODED_BAD_BITSTREAM: u32 = 0x8000;

/// Structures for which all bytes zero is a value.
///
/// # Safety
///
/// Implemented only for types of integers, raw pointers, and arrays and structures of those.
pub unsafe trait Zeroed: Sized {
    /// The value with all bytes zero.
    fn zeroed() -> Self {
        // SAFETY: the implementor vouches that all bytes zero is a value of the type.
        unsafe { MaybeUninit::zeroed().assume_init() }
    }
}

macro_rules! zeroed {
    ($($name:ty),* $(,)?) => {
        $(
            // SAFETY: made of integers, raw pointers, and arrays and structures of those.
            unsafe impl Zeroed for $name {}
        )*
    };
}

zeroed!(
    FrameRate,
    Hrd,
    Image,
    ImageFormat,
    QualityLevel,
    RateControl,
    SurfaceAttrib,
);

/// Structures that parameter buffers hold.
///
/// # Safety
///
/// `KIND` must be the type of the buffers that hold this structure and nothing after it.
pub unsafe trait Parameter: Zeroed {
    /// The `VABufferType`.
    const KIND: c_uint;
}

macro_rules! parameters {
    ($($name:ty = $kind:expr;)*) => {
        zeroed!($($name),*);
        $(
            // SAFETY: the headers define the structure for buffers of this type.
            unsafe impl Parameter for $name {
                const KIND: c_uint = $kind;
            }
        )*
    };
}

parameters! {
    PackedHeader = BUFFER_PACKED_HEADER;
    Misc<FrameRate> = BUFFER_ENC_MISC;
    Misc<Hrd> = BUFFER_ENC_MISC;
    Misc<QualityLevel> = BUFFER_ENC_MISC;
    Misc<RateControl> = BUFFER_ENC_MISC;
    SequenceH264 = BUFFER_ENC_SEQUENCE;
    PictureH264 = BUFFER_ENC_PICTURE;
    SliceH264 = BUFFER_ENC_SLICE;
    SequenceHevc = BUFFER_ENC_SEQUENCE;
    PictureHevc = BUFFER_ENC_PICTURE;
    SliceHevc = BUFFER_ENC_SLICE;
    SequenceAv1 = BUFFER_ENC_SEQUENCE;
    PictureAv1 = BUFFER_ENC_PICTURE;
    TileGroupAv1 = BUFFER_ENC_SLICE;
}

/// `VAConfigAttrib`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ConfigAttrib {
    pub kind: c_uint,
    pub value: u32,
}

/// `VASurfaceAttrib` with its `VAGenericValue`, of which only integers are used.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SurfaceAttrib {
    pub kind: c_int,
    pub flags: u32,
    pub value_type: c_int,
    pub padding: u32,
    /// The union: an integer, and room for the pointers it could be.
    pub integer: c_int,
    pub rest: u32,
    /// Aligns the structure as the union's pointers do.
    pub align: [*const c_void; 0],
}

/// `VAImageFormat`.
#[repr(C)]
pub struct ImageFormat {
    pub fourcc: u32,
    pub byte_order: u32,
    pub bits_per_pixel: u32,
    pub depth: u32,
    pub masks: [u32; 4],
    pub reserved: [u32; 4],
}

/// `VAImage`.
#[repr(C)]
pub struct Image {
    /// `image_id`.
    pub id: Id,
    pub format: ImageFormat,
    pub buf: Id,
    pub width: u16,
    pub height: u16,
    pub data_size: u32,
    pub num_planes: u32,
    pub pitches: [u32; 3],
    pub offsets: [u32; 3],
    pub num_palette_entries: i32,
    pub entry_bytes: i32,
    pub component_order: [i8; 4],
    pub reserved: [u32; 4],
}

/// `VACodedBufferSegment`.
#[repr(C)]
pub struct CodedBufferSegment {
    pub size: u32,
    pub bit_offset: u32,
    pub status: u32,
    pub reserved: u32,
    pub buf: *mut c_void,
    pub next: *mut c_void,
    pub va_reserved: [u32; 4],
}

/// `VAEncPackedHeaderParameterBuffer`.
#[repr(C)]
pub struct PackedHeader {
    pub kind: u32,
    pub bit_length: u32,
    pub has_emulation_bytes: u8,
    pub reserved: [u32; 4],
}

/// `VAEncMiscParameterBuffer` followed by its data.
#[repr(C)]
pub struct Misc<T> {
    pub kind: u32,
    pub data: T,
}

/// `VAEncMiscParameterRateControl`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RateControl {
    pub bits_per_second: u32,
    pub target_percentage: u32,
    pub window_size: u32,
    pub initial_qp: u32,
    pub min_qp: u32,
    pub basic_unit_size: u32,
    pub rc_flags: u32,
    pub icq_quality_factor: u32,
    pub max_qp: u32,
    pub quality_factor: u32,
    pub target_frame_size: u32,
    pub reserved: [u32; 4],
}

impl RateControl {
    /// `disable_bit_stuffing`.
    pub const DISABLE_BIT_STUFFING: u32 = 1 << 2;
}

/// `VAEncMiscParameterHRD`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Hrd {
    pub initial_buffer_fullness: u32,
    pub buffer_size: u32,
    pub reserved: [u32; 4],
}

/// `VAEncMiscParameterFrameRate`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FrameRate {
    pub framerate: u32,
    pub framerate_flags: u32,
    pub reserved: [u32; 4],
}

/// `VAEncMiscParameterBufferQualityLevel`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct QualityLevel {
    pub quality_level: u32,
    pub reserved: [u32; 4],
}

/// `VAPictureH264`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RefH264 {
    pub picture_id: Id,
    pub frame_idx: u32,
    pub flags: u32,
    pub top_field_order_cnt: i32,
    pub bottom_field_order_cnt: i32,
    pub reserved: [u32; 4],
}

impl RefH264 {
    /// `VA_PICTURE_H264_SHORT_TERM_REFERENCE`.
    pub const SHORT_TERM_REFERENCE: u32 = 8;
    /// An entry that is not used (`VA_PICTURE_H264_INVALID`).
    pub const INVALID: Self = Self {
        picture_id: INVALID_ID,
        frame_idx: 0,
        flags: 1,
        top_field_order_cnt: 0,
        bottom_field_order_cnt: 0,
        reserved: [0; 4],
    };
}

/// `VAEncSequenceParameterBufferH264`.
#[repr(C)]
pub struct SequenceH264 {
    pub seq_parameter_set_id: u8,
    pub level_idc: u8,
    pub intra_period: u32,
    pub intra_idr_period: u32,
    pub ip_period: u32,
    pub bits_per_second: u32,
    pub max_num_ref_frames: u32,
    pub picture_width_in_mbs: u16,
    pub picture_height_in_mbs: u16,
    pub seq_fields: u32,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub num_ref_frames_in_pic_order_cnt_cycle: u8,
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub offset_for_ref_frame: [i32; 256],
    pub frame_cropping_flag: u8,
    pub frame_crop_left_offset: u32,
    pub frame_crop_right_offset: u32,
    pub frame_crop_top_offset: u32,
    pub frame_crop_bottom_offset: u32,
    pub vui_parameters_present_flag: u8,
    pub vui_fields: u32,
    pub aspect_ratio_idc: u8,
    pub sar_width: u32,
    pub sar_height: u32,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub reserved: [u32; 4],
}

impl SequenceH264 {
    /// `chroma_format_idc` 1.
    pub const CHROMA_420: u32 = 1;
    pub const FRAME_MBS_ONLY: u32 = 1 << 2;
    pub const DIRECT_8X8_INFERENCE: u32 = 1 << 5;
    pub const LOG2_MAX_FRAME_NUM_MINUS4_SHIFT: u32 = 6;
    pub const LOG2_MAX_POC_LSB_MINUS4_SHIFT: u32 = 12;
    pub const VUI_ASPECT_RATIO: u32 = 1;
    pub const VUI_TIMING: u32 = 1 << 1;
    pub const VUI_BITSTREAM_RESTRICTION: u32 = 1 << 2;
    pub const VUI_LOG2_MAX_MV_HORIZONTAL_SHIFT: u32 = 3;
    pub const VUI_LOG2_MAX_MV_VERTICAL_SHIFT: u32 = 8;
    pub const VUI_MV_OVER_BOUNDARIES: u32 = 1 << 15;
}

/// `VAEncPictureParameterBufferH264`.
#[repr(C)]
pub struct PictureH264 {
    pub curr_pic: RefH264,
    pub reference_frames: [RefH264; 16],
    pub coded_buf: Id,
    pub pic_parameter_set_id: u8,
    pub seq_parameter_set_id: u8,
    pub last_picture: u8,
    pub frame_num: u16,
    pub pic_init_qp: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
    pub pic_fields: u32,
    pub reserved: [u32; 4],
}

impl PictureH264 {
    pub const IDR: u32 = 1;
    /// `reference_pic_flag` 1.
    pub const REFERENCE: u32 = 1 << 1;
    pub const ENTROPY_CODING_MODE: u32 = 1 << 3;
    pub const TRANSFORM_8X8_MODE: u32 = 1 << 8;
    pub const DEBLOCKING_FILTER_CONTROL_PRESENT: u32 = 1 << 9;
}

/// `VAEncSliceParameterBufferH264`.
#[repr(C)]
pub struct SliceH264 {
    pub macroblock_address: u32,
    pub num_macroblocks: u32,
    pub macroblock_info: Id,
    pub slice_type: u8,
    pub pic_parameter_set_id: u8,
    pub idr_pic_id: u16,
    pub pic_order_cnt_lsb: u16,
    pub delta_pic_order_cnt_bottom: i32,
    pub delta_pic_order_cnt: [i32; 2],
    pub direct_spatial_mv_pred_flag: u8,
    pub num_ref_idx_active_override_flag: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub ref_pic_list0: [RefH264; 32],
    pub ref_pic_list1: [RefH264; 32],
    pub luma_log2_weight_denom: u8,
    pub chroma_log2_weight_denom: u8,
    pub weights: [WeightsH264; 2],
    pub cabac_init_idc: u8,
    pub slice_qp_delta: i8,
    pub disable_deblocking_filter_idc: u8,
    pub slice_alpha_c0_offset_div2: i8,
    pub slice_beta_offset_div2: i8,
    pub reserved: [u32; 4],
}

/// The prediction weights of one list in a [`SliceH264`].
#[repr(C)]
pub struct WeightsH264 {
    pub luma_flag: u8,
    pub luma_weight: [i16; 32],
    pub luma_offset: [i16; 32],
    pub chroma_flag: u8,
    pub chroma_weight: [[i16; 2]; 32],
    pub chroma_offset: [[i16; 2]; 32],
}

/// `VAPictureHEVC`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RefHevc {
    pub picture_id: Id,
    pub pic_order_cnt: i32,
    pub flags: u32,
    pub reserved: [u32; 4],
}

impl RefHevc {
    /// `VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE`.
    pub const RPS_ST_CURR_BEFORE: u32 = 0x10;
    /// An entry that is not used (`VA_PICTURE_HEVC_INVALID`).
    pub const INVALID: Self = Self {
        picture_id: INVALID_ID,
        pic_order_cnt: 0,
        flags: 1,
        reserved: [0; 4],
    };
}

/// `VAEncSequenceParameterBufferHEVC`.
#[repr(C)]
pub struct SequenceHevc {
    pub general_profile_idc: u8,
    pub general_level_idc: u8,
    pub general_tier_flag: u8,
    pub intra_period: u32,
    pub intra_idr_period: u32,
    pub ip_period: u32,
    pub bits_per_second: u32,
    pub pic_width_in_luma_samples: u16,
    pub pic_height_in_luma_samples: u16,
    pub seq_fields: u32,
    pub log2_min_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_luma_coding_block_size: u8,
    pub log2_min_transform_block_size_minus2: u8,
    pub log2_diff_max_min_transform_block_size: u8,
    pub max_transform_hierarchy_depth_inter: u8,
    pub max_transform_hierarchy_depth_intra: u8,
    pub pcm: [u32; 4],
    pub vui_parameters_present_flag: u8,
    pub vui_fields: u32,
    pub aspect_ratio_idc: u8,
    pub sar_width: u32,
    pub sar_height: u32,
    pub vui_num_units_in_tick: u32,
    pub vui_time_scale: u32,
    pub min_spatial_segmentation_idc: u16,
    pub max_bytes_per_pic_denom: u8,
    pub max_bits_per_min_cu_denom: u8,
    pub scc_fields: u32,
    pub reserved: [u32; 7],
}

impl SequenceHevc {
    /// `chroma_format_idc` 1.
    pub const CHROMA_420: u32 = 1;
    pub const BIT_DEPTH_LUMA_MINUS8_SHIFT: u32 = 3;
    pub const BIT_DEPTH_CHROMA_MINUS8_SHIFT: u32 = 6;
    pub const STRONG_INTRA_SMOOTHING: u32 = 1 << 10;
    pub const AMP: u32 = 1 << 11;
    pub const SAMPLE_ADAPTIVE_OFFSET: u32 = 1 << 12;
    pub const TEMPORAL_MVP: u32 = 1 << 15;
    pub const VUI_ASPECT_RATIO: u32 = 1;
    pub const VUI_TIMING: u32 = 1 << 3;
}

/// `VAEncPictureParameterBufferHEVC`.
#[repr(C)]
pub struct PictureHevc {
    pub decoded_curr_pic: RefHevc,
    pub reference_frames: [RefHevc; 15],
    pub coded_buf: Id,
    pub collocated_ref_pic_index: u8,
    pub last_picture: u8,
    pub pic_init_qp: u8,
    pub diff_cu_qp_delta_depth: u8,
    pub pps_cb_qp_offset: i8,
    pub pps_cr_qp_offset: i8,
    pub num_tile_columns_minus1: u8,
    pub num_tile_rows_minus1: u8,
    pub column_width_minus1: [u8; 19],
    pub row_height_minus1: [u8; 21],
    pub log2_parallel_merge_level_minus2: u8,
    pub ctu_max_bitsize_allowed: u8,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub slice_pic_parameter_set_id: u8,
    pub nal_unit_type: u8,
    pub pic_fields: u32,
    pub hierarchical_level_plus1: u8,
    pub byte_reserved: u8,
    pub scc_fields: u16,
    pub reserved: [u32; 15],
}

impl PictureHevc {
    pub const IDR: u32 = 1;
    pub const CODING_TYPE_SHIFT: u32 = 1;
    pub const REFERENCE: u32 = 1 << 4;
    pub const SIGN_DATA_HIDING: u32 = 1 << 6;
    pub const TRANSFORM_SKIP: u32 = 1 << 8;
    pub const CU_QP_DELTA: u32 = 1 << 9;
    pub const LOOP_FILTER_ACROSS_SLICES: u32 = 1 << 16;
}

/// `VAEncSliceParameterBufferHEVC`.
#[repr(C)]
pub struct SliceHevc {
    pub slice_segment_address: u32,
    pub num_ctu_in_slice: u32,
    pub slice_type: u8,
    pub slice_pic_parameter_set_id: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub ref_pic_list0: [RefHevc; 15],
    pub ref_pic_list1: [RefHevc; 15],
    pub luma_log2_weight_denom: u8,
    pub delta_chroma_log2_weight_denom: i8,
    /// The weights and offsets of both lists, 6 times 15 bytes each.
    pub weights: [i8; 180],
    pub max_num_merge_cand: u8,
    pub slice_qp_delta: i8,
    pub slice_cb_qp_offset: i8,
    pub slice_cr_qp_offset: i8,
    pub slice_beta_offset_div2: i8,
    pub slice_tc_offset_div2: i8,
    pub slice_fields: u32,
    pub pred_weight_table_bit_offset: u32,
    pub pred_weight_table_bit_length: u32,
    pub reserved: [u32; 6],
}

impl SliceHevc {
    pub const LAST_SLICE_OF_PIC: u32 = 1;
    pub const TEMPORAL_MVP: u32 = 1 << 4;
    pub const SAO_LUMA: u32 = 1 << 5;
    pub const SAO_CHROMA: u32 = 1 << 6;
    pub const LOOP_FILTER_ACROSS_SLICES: u32 = 1 << 12;
    pub const COLLOCATED_FROM_L0: u32 = 1 << 13;
}

/// `VAEncSequenceParameterBufferAV1`.
#[repr(C)]
pub struct SequenceAv1 {
    pub seq_profile: u8,
    pub seq_level_idx: u8,
    pub seq_tier: u8,
    pub hierarchical_flag: u8,
    pub intra_period: u32,
    pub ip_period: u32,
    pub bits_per_second: u32,
    pub seq_fields: u32,
    pub order_hint_bits_minus_1: u8,
    pub reserved: [u32; 16],
}

impl SequenceAv1 {
    pub const ORDER_HINT: u32 = 1 << 8;
    pub const CDEF: u32 = 1 << 12;
    pub const BIT_DEPTH_MINUS8_SHIFT: u32 = 14;
    /// `subsampling_x` and `subsampling_y`.
    pub const SUBSAMPLING_420: u32 = 0b11 << 17;
}

/// `VAEncSegParamAV1`.
#[repr(C)]
pub struct SegmentsAv1 {
    pub seg_flags: u8,
    pub segment_number: u8,
    pub feature_data: [[i16; 8]; 8],
    pub feature_mask: [u8; 8],
    pub reserved: [u32; 4],
}

/// `VAEncWarpedMotionParamsAV1`.
#[repr(C)]
pub struct WarpedMotionAv1 {
    pub kind: c_uint,
    pub matrix: [i32; 8],
    pub invalid: u8,
    pub reserved: [u32; 4],
}

/// `VAEncPictureParameterBufferAV1`.
#[repr(C)]
pub struct PictureAv1 {
    pub frame_width_minus_1: u16,
    pub frame_height_minus_1: u16,
    pub reconstructed_frame: Id,
    pub coded_buf: Id,
    pub reference_frames: [Id; 8],
    pub ref_frame_idx: [u8; 7],
    pub hierarchical_level_plus1: u8,
    pub primary_ref_frame: u8,
    pub order_hint: u8,
    pub refresh_frame_flags: u8,
    pub reserved1: u8,
    pub ref_frame_ctrl_l0: u32,
    pub ref_frame_ctrl_l1: u32,
    pub picture_flags: u32,
    pub seg_id_block_size: u8,
    pub num_tile_groups_minus1: u8,
    pub temporal_id: u8,
    pub filter_level: [u8; 2],
    pub filter_level_u: u8,
    pub filter_level_v: u8,
    pub loop_filter_flags: u8,
    pub superres_scale_denominator: u8,
    pub interpolation_filter: u8,
    pub ref_deltas: [i8; 8],
    pub mode_deltas: [i8; 2],
    pub base_qindex: u8,
    /// Of luma DC, U DC, U AC, V DC and V AC.
    pub delta_q: [i8; 5],
    pub min_base_qindex: u8,
    pub max_base_qindex: u8,
    pub qmatrix_flags: u16,
    pub reserved2: u16,
    pub mode_control_flags: u32,
    pub segments: SegmentsAv1,
    pub tile_cols: u8,
    pub tile_rows: u8,
    pub reserved3: u16,
    pub width_in_sbs_minus_1: [u16; 63],
    pub height_in_sbs_minus_1: [u16; 63],
    pub context_update_tile_id: u16,
    pub cdef_damping_minus_3: u8,
    pub cdef_bits: u8,
    pub cdef_y_strengths: [u8; 8],
    pub cdef_uv_strengths: [u8; 8],
    pub loop_restoration_flags: u16,
    pub wm: [WarpedMotionAv1; 7],
    pub bit_offset_qindex: u32,
    pub bit_offset_segmentation: u32,
    pub bit_offset_loopfilter_params: u32,
    pub bit_offset_cdef_params: u32,
    pub size_in_bits_cdef_params: u32,
    pub byte_offset_frame_hdr_obu_size: u32,
    pub size_in_bits_frame_hdr_obu: u32,
    pub tile_group_obu_hdr_info: u8,
    pub number_skip_frames: u8,
    pub reserved4: u16,
    pub skip_frames_reduced_size: i32,
    pub reserved: [u32; 16],
}

impl PictureAv1 {
    /// `frame_type` 1: an inter frame. A key frame is 0.
    pub const INTER_FRAME: u32 = 1;
    pub const ERROR_RESILIENT_MODE: u32 = 1 << 2;
    pub const REDUCED_TX_SET: u32 = 1 << 8;
    pub const ENABLE_FRAME_OBU: u32 = 1 << 9;
    pub const TX_MODE_SHIFT: u32 = 7;
    /// `obu_has_size_field` of the tile group.
    pub const TILE_GROUP_HAS_SIZE: u8 = 1 << 1;
}

/// `VAEncTileGroupBufferAV1`.
#[repr(C)]
pub struct TileGroupAv1 {
    pub tg_start: u8,
    pub tg_end: u8,
    pub reserved: [u32; 4],
}

/// Called with messages of the driver.
pub type MessageCallback = unsafe extern "C" fn(*mut c_void, *const c_char);

macro_rules! functions {
    (
        $(#[$meta:meta])*
        $name:ident {
            $($field:ident = $symbol:literal: fn($($argument:ty),* $(,)?) $(-> $result:ty)?;)*
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy)]
        pub struct $name {
            $(pub $field: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
        }

        impl $name {
            /// Looks up every function in `library`.
            ///
            /// # Errors
            ///
            /// * [`Unsupported::Unavailable`] if one is missing
            pub fn load(library: &Library) -> Result<Self, Unsupported> {
                Ok(Self {
                    $(
                        // SAFETY: the field's type is that of the function in the headers.
                        $field: unsafe { library.get($symbol) }
                            .map(|function| *function)
                            .map_err(|error| {
                                Unsupported::Unavailable(format!(
                                    "libva has no {} ({error})",
                                    $symbol
                                ))
                            })?,
                    )*
                })
            }
        }
    };
}

functions! {
    /// The functions of `libva-drm.so.2`.
    DrmFunctions {
        get_display = "vaGetDisplayDRM": fn(c_int) -> RawDisplay;
    }
}

functions! {
    /// The functions of `libva.so.2`.
    Functions {
        set_info_callback = "vaSetInfoCallback":
            fn(RawDisplay, Option<MessageCallback>, *mut c_void) -> Option<MessageCallback>;
        initialize = "vaInitialize": fn(RawDisplay, *mut c_int, *mut c_int) -> Status;
        terminate = "vaTerminate": fn(RawDisplay) -> Status;
        error_str = "vaErrorStr": fn(Status) -> *const c_char;
        query_vendor_string = "vaQueryVendorString": fn(RawDisplay) -> *const c_char;
        max_num_profiles = "vaMaxNumProfiles": fn(RawDisplay) -> c_int;
        max_num_entrypoints = "vaMaxNumEntrypoints": fn(RawDisplay) -> c_int;
        query_config_profiles = "vaQueryConfigProfiles":
            fn(RawDisplay, *mut c_int, *mut c_int) -> Status;
        query_config_entrypoints = "vaQueryConfigEntrypoints":
            fn(RawDisplay, c_int, *mut c_int, *mut c_int) -> Status;
        get_config_attributes = "vaGetConfigAttributes":
            fn(RawDisplay, c_int, c_int, *mut ConfigAttrib, c_int) -> Status;
        create_config = "vaCreateConfig":
            fn(RawDisplay, c_int, c_int, *mut ConfigAttrib, c_int, *mut Id) -> Status;
        destroy_config = "vaDestroyConfig": fn(RawDisplay, Id) -> Status;
        query_surface_attributes = "vaQuerySurfaceAttributes":
            fn(RawDisplay, Id, *mut SurfaceAttrib, *mut c_uint) -> Status;
        create_surfaces = "vaCreateSurfaces": fn(
            RawDisplay, c_uint, c_uint, c_uint, *mut Id, c_uint, *mut SurfaceAttrib, c_uint,
        ) -> Status;
        destroy_surfaces = "vaDestroySurfaces": fn(RawDisplay, *mut Id, c_int) -> Status;
        create_context = "vaCreateContext":
            fn(RawDisplay, Id, c_int, c_int, c_int, *mut Id, c_int, *mut Id) -> Status;
        destroy_context = "vaDestroyContext": fn(RawDisplay, Id) -> Status;
        create_buffer = "vaCreateBuffer":
            fn(RawDisplay, Id, c_uint, c_uint, c_uint, *mut c_void, *mut Id) -> Status;
        map_buffer = "vaMapBuffer": fn(RawDisplay, Id, *mut *mut c_void) -> Status;
        unmap_buffer = "vaUnmapBuffer": fn(RawDisplay, Id) -> Status;
        destroy_buffer = "vaDestroyBuffer": fn(RawDisplay, Id) -> Status;
        begin_picture = "vaBeginPicture": fn(RawDisplay, Id, Id) -> Status;
        render_picture = "vaRenderPicture": fn(RawDisplay, Id, *mut Id, c_int) -> Status;
        end_picture = "vaEndPicture": fn(RawDisplay, Id) -> Status;
        sync_surface = "vaSyncSurface": fn(RawDisplay, Id) -> Status;
        create_image = "vaCreateImage":
            fn(RawDisplay, *mut ImageFormat, c_int, c_int, *mut Image) -> Status;
        destroy_image = "vaDestroyImage": fn(RawDisplay, Id) -> Status;
        put_image = "vaPutImage": fn(
            RawDisplay, Id, Id, c_int, c_int, c_uint, c_uint, c_int, c_int, c_uint, c_uint,
        ) -> Status;
    }
}

#[cfg(test)]
mod tests {
    use core::mem::{align_of, offset_of, size_of};

    use pretty_assertions::assert_eq;

    use super::*;

    /// The numbers are what gcc prints for the structures of libva's headers on x86-64, checked
    /// against libva 2.24.1 (`sizeof` and `offsetof` of each structure).
    #[test]
    fn sizes_are_those_of_the_headers() {
        assert_eq!(size_of::<ConfigAttrib>(), 8);
        assert_eq!(
            (size_of::<SurfaceAttrib>(), align_of::<SurfaceAttrib>()),
            (24, 8)
        );
        assert_eq!(size_of::<ImageFormat>(), 48);
        assert_eq!(size_of::<Image>(), 120);
        assert_eq!(size_of::<CodedBufferSegment>(), 48);
        assert_eq!(size_of::<PackedHeader>(), 28);
        assert_eq!(size_of::<Misc<RateControl>>(), 4 + 60);
        assert_eq!(size_of::<Misc<Hrd>>(), 4 + 24);
        assert_eq!(size_of::<Misc<FrameRate>>(), 4 + 24);
        assert_eq!(size_of::<Misc<QualityLevel>>(), 4 + 20);
        assert_eq!(size_of::<RefH264>(), 36);
        assert_eq!(size_of::<SequenceH264>(), 1_132);
        assert_eq!(size_of::<PictureH264>(), 648);
        assert_eq!(size_of::<SliceH264>(), 3_140);
        assert_eq!(size_of::<RefHevc>(), 28);
        assert_eq!(size_of::<SequenceHevc>(), 116);
        assert_eq!(size_of::<PictureHevc>(), 576);
        assert_eq!(size_of::<SliceHevc>(), 1_076);
        assert_eq!(size_of::<SequenceAv1>(), 88);
        assert_eq!(size_of::<PictureAv1>(), 1_032);
        assert_eq!(size_of::<TileGroupAv1>(), 20);
        assert_eq!(size_of::<SegmentsAv1>(), 156);
        assert_eq!(size_of::<WarpedMotionAv1>(), 56);
    }

    #[test]
    fn offsets_are_those_of_the_headers() {
        assert_eq!(offset_of!(SurfaceAttrib, value_type), 8);
        assert_eq!(offset_of!(SurfaceAttrib, integer), 16);
        assert_eq!(offset_of!(Image, buf), 52);
        assert_eq!(offset_of!(Image, width), 56);
        assert_eq!(offset_of!(Image, data_size), 60);
        assert_eq!(offset_of!(Image, component_order), 100);
        assert_eq!(offset_of!(Image, reserved), 104);
        assert_eq!(offset_of!(Image, pitches), 68);
        assert_eq!(offset_of!(Image, offsets), 80);
        assert_eq!(offset_of!(CodedBufferSegment, buf), 16);
        assert_eq!(offset_of!(CodedBufferSegment, next), 24);
        assert_eq!(offset_of!(PackedHeader, has_emulation_bytes), 8);
        assert_eq!(offset_of!(PackedHeader, reserved), 12);
        assert_eq!(offset_of!(Misc<RateControl>, data), 4);
        assert_eq!(offset_of!(RateControl, rc_flags), 24);
        assert_eq!(offset_of!(RateControl, icq_quality_factor), 28);
        assert_eq!(offset_of!(RateControl, max_qp), 32);
        assert_eq!(offset_of!(RateControl, quality_factor), 36);
        assert_eq!(offset_of!(RateControl, target_frame_size), 40);
    }

    #[test]
    fn h264_offsets_are_those_of_the_headers() {
        assert_eq!(offset_of!(SequenceH264, intra_period), 4);
        assert_eq!(offset_of!(SequenceH264, picture_width_in_mbs), 24);
        assert_eq!(offset_of!(SequenceH264, seq_fields), 28);
        assert_eq!(offset_of!(SequenceH264, bit_depth_luma_minus8), 32);
        assert_eq!(offset_of!(SequenceH264, offset_for_non_ref_pic), 36);
        assert_eq!(offset_of!(SequenceH264, offset_for_ref_frame), 44);
        assert_eq!(offset_of!(SequenceH264, frame_cropping_flag), 1_068);
        assert_eq!(offset_of!(SequenceH264, frame_crop_bottom_offset), 1_084);
        assert_eq!(offset_of!(SequenceH264, vui_fields), 1_092);
        assert_eq!(offset_of!(SequenceH264, sar_width), 1_100);
        assert_eq!(offset_of!(SequenceH264, time_scale), 1_112);
        assert_eq!(offset_of!(PictureH264, reference_frames), 36);
        assert_eq!(offset_of!(PictureH264, coded_buf), 612);
        assert_eq!(offset_of!(PictureH264, last_picture), 618);
        assert_eq!(offset_of!(PictureH264, frame_num), 620);
        assert_eq!(offset_of!(PictureH264, pic_init_qp), 622);
        assert_eq!(offset_of!(PictureH264, second_chroma_qp_index_offset), 626);
        assert_eq!(offset_of!(PictureH264, pic_fields), 628);
        assert_eq!(offset_of!(SliceH264, slice_type), 12);
        assert_eq!(offset_of!(SliceH264, pic_order_cnt_lsb), 16);
        assert_eq!(offset_of!(SliceH264, delta_pic_order_cnt_bottom), 20);
        assert_eq!(offset_of!(SliceH264, direct_spatial_mv_pred_flag), 32);
        assert_eq!(offset_of!(SliceH264, ref_pic_list0), 36);
        assert_eq!(offset_of!(SliceH264, ref_pic_list1), 1_188);
        assert_eq!(offset_of!(SliceH264, luma_log2_weight_denom), 2_340);
        // `luma_weight_l0_flag` and `luma_weight_l1_flag`.
        assert_eq!(offset_of!(SliceH264, weights), 2_342);
        assert_eq!(
            offset_of!(SliceH264, weights) + size_of::<WeightsH264>(),
            2_730
        );
        assert_eq!(offset_of!(SliceH264, cabac_init_idc), 3_118);
        assert_eq!(offset_of!(SliceH264, slice_beta_offset_div2), 3_122);
    }

    #[test]
    fn hevc_offsets_are_those_of_the_headers() {
        assert_eq!(offset_of!(SequenceHevc, intra_period), 4);
        assert_eq!(offset_of!(SequenceHevc, seq_fields), 24);
        assert_eq!(offset_of!(SequenceHevc, pic_width_in_luma_samples), 20);
        assert_eq!(offset_of!(SequenceHevc, pcm), 36);
        assert_eq!(offset_of!(SequenceHevc, vui_fields), 56);
        assert_eq!(offset_of!(SequenceHevc, vui_time_scale), 76);
        assert_eq!(offset_of!(SequenceHevc, scc_fields), 84);
        assert_eq!(offset_of!(PictureHevc, coded_buf), 448);
        assert_eq!(offset_of!(PictureHevc, reference_frames), 28);
        assert_eq!(offset_of!(PictureHevc, pic_init_qp), 454);
        assert_eq!(offset_of!(PictureHevc, column_width_minus1), 460);
        assert_eq!(offset_of!(PictureHevc, row_height_minus1), 479);
        assert_eq!(offset_of!(PictureHevc, nal_unit_type), 505);
        assert_eq!(offset_of!(PictureHevc, pic_fields), 508);
        assert_eq!(offset_of!(PictureHevc, hierarchical_level_plus1), 512);
        assert_eq!(offset_of!(PictureHevc, scc_fields), 514);
        assert_eq!(offset_of!(SliceHevc, ref_pic_list0), 12);
        assert_eq!(offset_of!(SliceHevc, luma_log2_weight_denom), 852);
        assert_eq!(offset_of!(SliceHevc, max_num_merge_cand), 1_034);
        assert_eq!(offset_of!(SliceHevc, ref_pic_list1), 432);
        assert_eq!(offset_of!(SliceHevc, slice_tc_offset_div2), 1_039);
        assert_eq!(offset_of!(SliceHevc, slice_fields), 1_040);
        assert_eq!(offset_of!(SliceHevc, pred_weight_table_bit_offset), 1_044);
    }

    #[test]
    fn av1_offsets_are_those_of_the_headers() {
        assert_eq!(offset_of!(SequenceAv1, seq_fields), 16);
        assert_eq!(offset_of!(SequenceAv1, order_hint_bits_minus_1), 20);
        assert_eq!(offset_of!(PictureAv1, ref_frame_idx), 44);
        assert_eq!(offset_of!(PictureAv1, refresh_frame_flags), 54);
        assert_eq!(offset_of!(PictureAv1, ref_frame_ctrl_l0), 56);
        assert_eq!(offset_of!(PictureAv1, picture_flags), 64);
        assert_eq!(offset_of!(PictureAv1, filter_level), 71);
        assert_eq!(offset_of!(PictureAv1, loop_filter_flags), 75);
        assert_eq!(offset_of!(PictureAv1, ref_deltas), 78);
        assert_eq!(offset_of!(PictureAv1, base_qindex), 88);
        assert_eq!(offset_of!(PictureAv1, max_base_qindex), 95);
        assert_eq!(offset_of!(PictureAv1, qmatrix_flags), 96);
        assert_eq!(offset_of!(PictureAv1, mode_control_flags), 100);
        assert_eq!(offset_of!(PictureAv1, segments), 104);
        assert_eq!(offset_of!(PictureAv1, tile_cols), 260);
        assert_eq!(offset_of!(PictureAv1, width_in_sbs_minus_1), 264);
        assert_eq!(offset_of!(PictureAv1, context_update_tile_id), 516);
        assert_eq!(offset_of!(PictureAv1, cdef_uv_strengths), 528);
        assert_eq!(offset_of!(PictureAv1, loop_restoration_flags), 536);
        assert_eq!(offset_of!(PictureAv1, wm), 540);
        assert_eq!(offset_of!(PictureAv1, bit_offset_qindex), 932);
        assert_eq!(offset_of!(PictureAv1, size_in_bits_frame_hdr_obu), 956);
        assert_eq!(offset_of!(PictureAv1, tile_group_obu_hdr_info), 960);
        assert_eq!(offset_of!(PictureAv1, skip_frames_reduced_size), 964);
    }
}
