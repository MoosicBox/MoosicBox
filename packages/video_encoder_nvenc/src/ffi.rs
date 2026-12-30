//! The parts of NVIDIA's `nvEncodeAPI.h` (12.0) and `cuda.h` that are used.
//!
//! Field and constant names follow the headers, in Rust's case. Reserved fields must be zero,
//! so every structure is made with [`Zeroed::zeroed`].

use core::{
    ffi::{c_char, c_int, c_uint, c_void},
    mem::MaybeUninit,
};

/// `NVENCAPI_VERSION`: 12.0.
pub const API_VERSION: u32 = 12;

/// `NVENCAPI_STRUCT_VERSION`, with the flag that some structures carry on top.
const fn struct_version(version: u32, flagged: bool) -> u32 {
    API_VERSION | version << 16 | 0b111 << 28 | (flagged as u32) << 31
}

/// Structures for which all bytes zero is a value.
///
/// # Safety
///
/// Implemented only for types of integers, raw pointers, optional function pointers, and
/// arrays, structures and unions of those.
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
            // SAFETY: made of integers, raw pointers, optional function pointers, and arrays,
            // structures and unions of those.
            unsafe impl Zeroed for $name {}
        )*
    };
}

zeroed!(
    CapsParam,
    Config,
    CreateBitstreamBuffer,
    CreateInputBuffer,
    FunctionList,
    InitializeParams,
    LockBitstream,
    LockInputBuffer,
    OpenSessionParams,
    PicParams,
    PresetConfig,
    SequenceParamPayload,
);

/// A 128-bit name.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

macro_rules! guids {
    ($($name:ident = $a:literal, $b:literal, $c:literal, $d:expr;)*) => {
        $(pub const $name: Guid = Guid($a, $b, $c, $d);)*
    };
}

guids! {
    CODEC_H264 = 0x6bc8_2762, 0x4e63, 0x4ca4, [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf];
    CODEC_HEVC = 0x790c_dc88, 0x4522, 0x4d7b, [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03];
    CODEC_AV1 = 0x0a35_2289, 0x0aa7, 0x4759, [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54];
    PROFILE_H264_BASELINE = 0x0727_bcaa, 0x78c4, 0x4c83, [0x8c, 0x2f, 0xef, 0x3d, 0xff, 0x26, 0x7c, 0x6a];
    PROFILE_H264_MAIN = 0x60b5_c1d4, 0x67fe, 0x4790, [0x94, 0xd5, 0xc4, 0x72, 0x6d, 0x7b, 0x6e, 0x6d];
    PROFILE_H264_HIGH = 0xe7cb_c309, 0x4f7a, 0x4b89, [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10];
    PROFILE_HEVC_MAIN = 0xb514_c39a, 0xb55b, 0x40fa, [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec];
    PROFILE_HEVC_MAIN10 = 0xfa4d_2b6c, 0x3a5b, 0x411a, [0x80, 0x18, 0x0a, 0x3f, 0x5e, 0x3c, 0x9b, 0xe5];
    PROFILE_AV1_MAIN = 0x5f2a_39f5, 0xf14e, 0x4f95, [0x9a, 0x9e, 0xb7, 0x6d, 0x56, 0x8f, 0xcf, 0x97];
    PRESET_P1 = 0xfc0a_8d3e, 0x45f8, 0x4cf8, [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf];
    PRESET_P3 = 0x3685_0110, 0x3a07, 0x441f, [0x94, 0xd5, 0x36, 0x70, 0x63, 0x1f, 0x91, 0xf6];
    PRESET_P4 = 0x90a7_b826, 0xdf06, 0x4862, [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81];
    PRESET_P6 = 0x8e75_c279, 0x6299, 0x4ab6, [0x83, 0x02, 0x0b, 0x21, 0x5a, 0x33, 0x5c, 0xf5];
    PRESET_P7 = 0x8484_8c12, 0x6f71, 0x4c13, [0x93, 0x1b, 0x53, 0xe2, 0x83, 0xf5, 0x79, 0x74];
}

/// `NVENCSTATUS`.
pub type Status = c_int;
pub const SUCCESS: Status = 0;
pub const ERR_NEED_MORE_INPUT: Status = 17;
pub const ERR_ENCODER_BUSY: Status = 18;

/// The names of the other statuses, by value.
pub const STATUS_NAMES: [&str; 26] = [
    "success",
    "no encode device",
    "unsupported device",
    "invalid encoder device",
    "invalid device",
    "device does not exist",
    "invalid pointer",
    "invalid event",
    "invalid parameter",
    "invalid call",
    "out of memory",
    "encoder not initialized",
    "unsupported parameter",
    "lock busy",
    "not enough buffer",
    "invalid version",
    "map failed",
    "need more input",
    "encoder busy",
    "event not registered",
    "generic error",
    "incompatible client key",
    "unimplemented",
    "resource register failed",
    "resource not registered",
    "resource not mapped",
];

// NV_ENC_CAPS
pub const CAPS_NUM_MAX_BFRAMES: u32 = 0;
pub const CAPS_SUPPORTED_RATECONTROL_MODES: u32 = 1;
pub const CAPS_WIDTH_MAX: u32 = 16;
pub const CAPS_HEIGHT_MAX: u32 = 17;
pub const CAPS_SUPPORT_10BIT_ENCODE: u32 = 39;
pub const CAPS_WIDTH_MIN: u32 = 45;
pub const CAPS_HEIGHT_MIN: u32 = 46;

pub const DEVICE_TYPE_CUDA: u32 = 1;
pub const BUFFER_FORMAT_NV12: u32 = 0x1;
pub const BUFFER_FORMAT_YUV420_10BIT: u32 = 0x1_0000;
pub const TUNING_INFO_HIGH_QUALITY: u32 = 1;
pub const FRAME_FIELD_MODE_FRAME: u32 = 1;
pub const PIC_STRUCT_FRAME: u32 = 1;
pub const PIC_TYPE_IDR: u32 = 3;
pub const PIC_FLAG_FORCEIDR: u32 = 0x2;
pub const PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;
pub const PIC_FLAG_EOS: u32 = 0x8;
pub const PARAMS_RC_VBR: u32 = 1;
pub const PARAMS_RC_CBR: u32 = 2;
pub const ENTROPY_CODING_CABAC: u32 = 1;
pub const ENTROPY_CODING_CAVLC: u32 = 2;
pub const ADAPTIVE_TRANSFORM_AUTOSELECT: u32 = 0;
pub const ADAPTIVE_TRANSFORM_DISABLE: u32 = 1;
pub const BFRAME_REF_MODE_DISABLED: u32 = 0;
pub const VIDEO_FORMAT_UNSPECIFIED: u32 = 5;
/// `sliceMode`: `sliceModeData` is the number of slices.
pub const SLICE_MODE_COUNT: u32 = 3;

#[repr(C)]
pub struct CapsParam {
    pub version: u32,
    pub caps_to_query: u32,
    reserved: [u32; 62],
}

impl CapsParam {
    pub const VERSION: u32 = struct_version(1, false);
}

#[repr(C)]
pub struct CreateInputBuffer {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    memory_heap: u32,
    pub buffer_fmt: u32,
    reserved: u32,
    pub input_buffer: *mut c_void,
    p_sys_mem_buffer: *mut c_void,
    reserved1: [u32; 57],
    reserved2: [*mut c_void; 63],
}

impl CreateInputBuffer {
    pub const VERSION: u32 = struct_version(1, false);
}

#[repr(C)]
pub struct CreateBitstreamBuffer {
    pub version: u32,
    size: u32,
    memory_heap: u32,
    reserved: u32,
    pub bitstream_buffer: *mut c_void,
    bitstream_buffer_ptr: *mut c_void,
    reserved1: [u32; 58],
    reserved2: [*mut c_void; 64],
}

impl CreateBitstreamBuffer {
    pub const VERSION: u32 = struct_version(1, false);
}

/// `NV_ENC_CONFIG_H264_VUI_PARAMETERS`, which HEVC uses too.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vui {
    overscan_info_present_flag: u32,
    overscan_info: u32,
    pub video_signal_type_present_flag: u32,
    pub video_format: u32,
    pub video_full_range_flag: u32,
    pub colour_description_present_flag: u32,
    pub colour_primaries: u32,
    pub transfer_characteristics: u32,
    pub colour_matrix: u32,
    chroma_sample_location: [u32; 3],
    bitstream_restriction_flag: u32,
    timing_info: [u32; 3],
    reserved: [u32; 12],
}

/// `NV_ENC_CONFIG_H264`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct H264Config {
    pub flags: u32,
    pub level: u32,
    pub idr_period: u32,
    separate_colour_plane_flag: u32,
    disable_deblocking_filter_idc: u32,
    num_temporal_layers: u32,
    sps_id: u32,
    pps_id: u32,
    pub adaptive_transform_mode: u32,
    fmo_mode: u32,
    bdirect_mode: u32,
    pub entropy_coding_mode: u32,
    stereo_mode: u32,
    intra_refresh_period: u32,
    intra_refresh_cnt: u32,
    max_num_ref_frames: u32,
    pub slice_mode: u32,
    pub slice_mode_data: u32,
    pub vui: Vui,
    ltr_num_frames: u32,
    ltr_trust_mode: u32,
    pub chroma_format_idc: u32,
    max_temporal_layers: u32,
    pub use_b_frames_as_ref: u32,
    num_ref_l0: u32,
    num_ref_l1: u32,
    reserved1: [u32; 267],
    reserved2: [*mut c_void; 64],
}

impl H264Config {
    pub const ENABLE_INTRA_REFRESH: u32 = 1 << 10;
    pub const OUTPUT_AUD: u32 = 1 << 6;
    pub const DISABLE_SPS_PPS: u32 = 1 << 7;
    pub const REPEAT_SPS_PPS: u32 = 1 << 12;
}

/// `NV_ENC_CONFIG_HEVC`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HevcConfig {
    pub level: u32,
    pub tier: u32,
    min_cu_size: u32,
    max_cu_size: u32,
    pub flags: u32,
    pub idr_period: u32,
    intra_refresh_period: u32,
    intra_refresh_cnt: u32,
    max_num_ref_frames_in_dpb: u32,
    ltr_num_frames: u32,
    vps_id: u32,
    sps_id: u32,
    pps_id: u32,
    pub slice_mode: u32,
    pub slice_mode_data: u32,
    max_temporal_layers_minus1: u32,
    pub vui: Vui,
    ltr_trust_mode: u32,
    pub use_b_frames_as_ref: u32,
    num_ref_l0: u32,
    num_ref_l1: u32,
    reserved1: [u32; 214],
    reserved2: [*mut c_void; 64],
}

impl HevcConfig {
    pub const OUTPUT_AUD: u32 = 1 << 4;
    pub const DISABLE_SPS_PPS: u32 = 1 << 6;
    pub const REPEAT_SPS_PPS: u32 = 1 << 7;
    pub const ENABLE_INTRA_REFRESH: u32 = 1 << 8;
    pub const CHROMA_FORMAT_IDC: u32 = 0b11 << 9;
    pub const CHROMA_FORMAT_420: u32 = 1 << 9;
    pub const PIXEL_BIT_DEPTH_MINUS8: u32 = 0b111 << 11;
    pub const PIXEL_BIT_DEPTH_10: u32 = 2 << 11;
}

/// `NV_ENC_CONFIG_AV1`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Av1Config {
    pub level: u32,
    pub tier: u32,
    min_part_size: u32,
    max_part_size: u32,
    pub flags: u32,
    pub idr_period: u32,
    intra_refresh_period: u32,
    intra_refresh_cnt: u32,
    max_num_ref_frames_in_dpb: u32,
    num_tile_columns: u32,
    num_tile_rows: u32,
    tile_widths: *mut u32,
    tile_heights: *mut u32,
    max_temporal_layers_minus1: u32,
    pub color_primaries: u32,
    pub transfer_characteristics: u32,
    pub matrix_coefficients: u32,
    pub color_range: u32,
    chroma_sample_position: u32,
    pub use_b_frames_as_ref: u32,
    film_grain_params: *mut c_void,
    num_fwd_refs: u32,
    num_bwd_refs: u32,
    reserved1: [u32; 235],
    reserved2: [*mut c_void; 62],
}

impl Av1Config {
    pub const OUTPUT_ANNEX_B: u32 = 1 << 0;
    pub const DISABLE_SEQ_HDR: u32 = 1 << 4;
    pub const REPEAT_SEQ_HDR: u32 = 1 << 5;
    pub const ENABLE_INTRA_REFRESH: u32 = 1 << 6;
    pub const CHROMA_FORMAT_IDC: u32 = 0b11 << 7;
    pub const CHROMA_FORMAT_420: u32 = 1 << 7;
    /// `inputPixelBitDepthMinus8` and `pixelBitDepthMinus8`.
    pub const PIXEL_BIT_DEPTHS_MINUS8: u32 = 0b111 << 12 | 0b111 << 15;
    pub const PIXEL_BIT_DEPTHS_10: u32 = 2 << 12 | 2 << 15;
}

/// `NV_ENC_CODEC_CONFIG`: which one it is follows from the codec's GUID.
#[repr(C)]
#[derive(Clone, Copy)]
pub union CodecConfig {
    pub h264: H264Config,
    pub hevc: HevcConfig,
    pub av1: Av1Config,
    reserved: [u32; 320],
}

/// `NV_ENC_QP`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Qp {
    pub inter_p: u32,
    pub inter_b: u32,
    pub intra: u32,
}

/// `NV_ENC_RC_PARAMS`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RcParams {
    version: u32,
    pub rate_control_mode: u32,
    const_qp: Qp,
    pub average_bit_rate: u32,
    pub max_bit_rate: u32,
    pub vbv_buffer_size: u32,
    pub vbv_initial_delay: u32,
    pub flags: u32,
    min_qp: Qp,
    max_qp: Qp,
    initial_rc_qp: Qp,
    temporal_layer_idx_mask: u32,
    temporal_layer_qp: [u8; 8],
    pub target_quality: u8,
    pub target_quality_lsb: u8,
    pub lookahead_depth: u16,
    low_delay_key_frame_scale: u8,
    dc_qp_index_offsets: [i8; 3],
    qp_map_mode: u32,
    multi_pass: u32,
    alpha_layer_bitrate_ratio: u32,
    chroma_qp_index_offsets: [i8; 2],
    reserved2: u16,
    reserved: [u32; 4],
}

impl RcParams {
    pub const ENABLE_LOOKAHEAD: u32 = 1 << 5;
    pub const DISABLE_IADAPT: u32 = 1 << 6;
    pub const DISABLE_BADAPT: u32 = 1 << 7;
    pub const ENABLE_NON_REF_P: u32 = 1 << 10;
}

/// `NV_ENC_CONFIG`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Config {
    pub version: u32,
    pub profile_guid: Guid,
    pub gop_length: u32,
    pub frame_interval_p: i32,
    mono_chrome_encoding: u32,
    pub frame_field_mode: u32,
    mv_precision: u32,
    pub rc: RcParams,
    pub codec: CodecConfig,
    reserved: [u32; 278],
    reserved2: [*mut c_void; 64],
}

impl Config {
    pub const VERSION: u32 = struct_version(8, true);
}

/// `NV_ENC_INITIALIZE_PARAMS`.
#[repr(C)]
pub struct InitializeParams {
    pub version: u32,
    pub encode_guid: Guid,
    pub preset_guid: Guid,
    pub encode_width: u32,
    pub encode_height: u32,
    pub dar_width: u32,
    pub dar_height: u32,
    pub frame_rate_num: u32,
    pub frame_rate_den: u32,
    enable_encode_async: u32,
    pub enable_ptd: u32,
    flags: u32,
    priv_data_size: u32,
    priv_data: *mut c_void,
    pub encode_config: *mut Config,
    pub max_encode_width: u32,
    pub max_encode_height: u32,
    max_me_hint_counts_per_block: [[u32; 4]; 2],
    pub tuning_info: u32,
    buffer_format: u32,
    reserved: [u32; 287],
    reserved2: [*mut c_void; 64],
}

impl InitializeParams {
    pub const VERSION: u32 = struct_version(5, true);
}

/// `NV_ENC_PRESET_CONFIG`.
#[repr(C)]
pub struct PresetConfig {
    pub version: u32,
    pub preset_cfg: Config,
    reserved1: [u32; 255],
    reserved2: [*mut c_void; 64],
}

impl PresetConfig {
    pub const VERSION: u32 = struct_version(4, true);
}

/// `NV_ENC_PIC_PARAMS`.
#[repr(C)]
pub struct PicParams {
    pub version: u32,
    pub input_width: u32,
    pub input_height: u32,
    pub input_pitch: u32,
    pub encode_pic_flags: u32,
    pub frame_idx: u32,
    pub input_time_stamp: u64,
    pub input_duration: u64,
    pub input_buffer: *mut c_void,
    pub output_bitstream: *mut c_void,
    completion_event: *mut c_void,
    pub buffer_fmt: u32,
    pub picture_struct: u32,
    picture_type: u32,
    codec_params: [u64; 194],
    me_hint_counts_per_block: [[u32; 4]; 2],
    me_external_hints: *mut c_void,
    reserved1: [u32; 6],
    reserved2: [*mut c_void; 2],
    qp_delta_map: *mut i8,
    qp_delta_map_size: u32,
    reserved_bit_fields: u32,
    me_hint_ref_pic_dist: [u16; 2],
    alpha_buffer: *mut c_void,
    me_external_sb_hints: *mut c_void,
    me_sb_hints_count: u32,
    reserved3: [u32; 285],
    reserved4: [*mut c_void; 58],
}

impl PicParams {
    pub const VERSION: u32 = struct_version(6, true);
}

/// `NV_ENC_LOCK_BITSTREAM`.
#[repr(C)]
pub struct LockBitstream {
    pub version: u32,
    flags: u32,
    pub output_bitstream: *mut c_void,
    slice_offsets: *mut u32,
    frame_idx: u32,
    hw_encode_status: u32,
    num_slices: u32,
    pub bitstream_size_in_bytes: u32,
    pub output_time_stamp: u64,
    output_duration: u64,
    pub bitstream_buffer_ptr: *mut c_void,
    pub picture_type: u32,
    picture_struct: u32,
    frame_avg_qp: u32,
    frame_satd: u32,
    ltr_frame_idx: u32,
    ltr_frame_bitmap: u32,
    temporal_id: u32,
    reserved: [u32; 12],
    block_counts: [u32; 2],
    average_mv: [i32; 2],
    alpha_layer_size_in_bytes: u32,
    reserved1: [u32; 218],
    reserved2: [*mut c_void; 64],
}

impl LockBitstream {
    pub const VERSION: u32 = struct_version(2, false);
}

/// `NV_ENC_LOCK_INPUT_BUFFER`.
#[repr(C)]
pub struct LockInputBuffer {
    pub version: u32,
    flags: u32,
    pub input_buffer: *mut c_void,
    pub buffer_data_ptr: *mut c_void,
    pub pitch: u32,
    reserved1: [u32; 251],
    reserved2: [*mut c_void; 64],
}

impl LockInputBuffer {
    pub const VERSION: u32 = struct_version(1, false);
}

/// `NV_ENC_SEQUENCE_PARAM_PAYLOAD`.
#[repr(C)]
pub struct SequenceParamPayload {
    pub version: u32,
    pub in_buffer_size: u32,
    sps_id: u32,
    pps_id: u32,
    pub sps_pps_buffer: *mut c_void,
    pub out_sps_pps_payload_size: *mut u32,
    reserved: [u32; 250],
    reserved2: [*mut c_void; 64],
}

impl SequenceParamPayload {
    pub const VERSION: u32 = struct_version(1, false);
}

/// `NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS`.
#[repr(C)]
pub struct OpenSessionParams {
    pub version: u32,
    pub device_type: u32,
    pub device: *mut c_void,
    reserved: *mut c_void,
    pub api_version: u32,
    reserved1: [u32; 253],
    reserved2: [*mut c_void; 64],
}

impl OpenSessionParams {
    pub const VERSION: u32 = struct_version(1, false);
}

/// A function that is not used, by its address.
type Unused = usize;
pub type EncoderFn = unsafe extern "C" fn(encoder: *mut c_void) -> Status;
pub type EncoderPtrFn = unsafe extern "C" fn(encoder: *mut c_void, object: *mut c_void) -> Status;
pub type StructFn<T> = unsafe extern "C" fn(encoder: *mut c_void, params: *mut T) -> Status;
pub type GetGuidCountFn = unsafe extern "C" fn(encoder: *mut c_void, count: *mut u32) -> Status;
pub type GetGuidsFn = unsafe extern "C" fn(
    encoder: *mut c_void,
    guids: *mut Guid,
    size: u32,
    count: *mut u32,
) -> Status;
pub type GetCapsFn = unsafe extern "C" fn(
    encoder: *mut c_void,
    codec: Guid,
    param: *mut CapsParam,
    value: *mut c_int,
) -> Status;
pub type GetPresetConfigFn = unsafe extern "C" fn(
    encoder: *mut c_void,
    codec: Guid,
    preset: Guid,
    tuning: u32,
    config: *mut PresetConfig,
) -> Status;
pub type OpenSessionFn =
    unsafe extern "C" fn(params: *mut OpenSessionParams, encoder: *mut *mut c_void) -> Status;
pub type GetLastErrorFn = unsafe extern "C" fn(encoder: *mut c_void) -> *const c_char;

/// `NV_ENCODE_API_FUNCTION_LIST`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FunctionList {
    pub version: u32,
    reserved: u32,
    open_encode_session: Unused,
    pub get_encode_guid_count: Option<GetGuidCountFn>,
    get_encode_profile_guids: [Unused; 2],
    pub get_encode_guids: Option<GetGuidsFn>,
    get_input_formats: [Unused; 2],
    pub get_encode_caps: Option<GetCapsFn>,
    get_encode_presets: [Unused; 3],
    pub initialize_encoder: Option<StructFn<InitializeParams>>,
    pub create_input_buffer: Option<StructFn<CreateInputBuffer>>,
    pub destroy_input_buffer: Option<EncoderPtrFn>,
    pub create_bitstream_buffer: Option<StructFn<CreateBitstreamBuffer>>,
    pub destroy_bitstream_buffer: Option<EncoderPtrFn>,
    pub encode_picture: Option<StructFn<PicParams>>,
    pub lock_bitstream: Option<StructFn<LockBitstream>>,
    pub unlock_bitstream: Option<EncoderPtrFn>,
    pub lock_input_buffer: Option<StructFn<LockInputBuffer>>,
    pub unlock_input_buffer: Option<EncoderPtrFn>,
    get_encode_stats: Unused,
    pub get_sequence_params: Option<StructFn<SequenceParamPayload>>,
    async_events_and_resources: [Unused; 4],
    pub destroy_encoder: Option<EncoderFn>,
    invalidate_ref_frames: Unused,
    pub open_encode_session_ex: Option<OpenSessionFn>,
    resources_and_motion: [Unused; 7],
    pub get_last_error_string: Option<GetLastErrorFn>,
    set_io_cuda_streams: Unused,
    pub get_encode_preset_config_ex: Option<GetPresetConfigFn>,
    get_sequence_param_ex: Unused,
    reserved2: [Unused; 277],
}

impl FunctionList {
    pub const VERSION: u32 = struct_version(2, false);
}

/// `NvEncodeAPIGetMaxSupportedVersion`: major version from bit 4, minor below.
pub type GetMaxVersionFn = unsafe extern "C" fn(version: *mut u32) -> Status;
/// `NvEncodeAPICreateInstance`.
pub type CreateInstanceFn = unsafe extern "C" fn(functions: *mut FunctionList) -> Status;

/// `CUresult`.
pub type CudaStatus = c_int;
pub type CudaInitFn = unsafe extern "C" fn(flags: c_uint) -> CudaStatus;
pub type CudaDeviceGetFn = unsafe extern "C" fn(device: *mut c_int, ordinal: c_int) -> CudaStatus;
pub type CudaContextCreateFn =
    unsafe extern "C" fn(context: *mut *mut c_void, flags: c_uint, device: c_int) -> CudaStatus;
pub type CudaContextFn = unsafe extern "C" fn(context: *mut c_void) -> CudaStatus;
pub type CudaContextPopFn = unsafe extern "C" fn(context: *mut *mut c_void) -> CudaStatus;

/// The sizes and offsets a C compiler gives for `nvEncodeAPI.h` 12.0 on 64-bit targets, and
/// the values of its version macros.
#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use core::mem::{align_of, offset_of, size_of};

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn structures_have_the_headers_sizes() {
        assert_eq!((size_of::<Guid>(), align_of::<Guid>()), (16, 4));
        assert_eq!(size_of::<CapsParam>(), 256);
        assert_eq!(size_of::<CreateInputBuffer>(), 776);
        assert_eq!(size_of::<CreateBitstreamBuffer>(), 776);
        assert_eq!(size_of::<Vui>(), 112);
        assert_eq!(size_of::<H264Config>(), 1_792);
        assert_eq!(size_of::<HevcConfig>(), 1_560);
        assert_eq!(size_of::<Av1Config>(), 1_552);
        assert_eq!(size_of::<CodecConfig>(), 1_792);
        assert_eq!(size_of::<RcParams>(), 128);
        assert_eq!(size_of::<Config>(), 3_584);
        assert_eq!(size_of::<InitializeParams>(), 1_808);
        assert_eq!(size_of::<PresetConfig>(), 5_128);
        assert_eq!(size_of::<PicParams>(), 3_360);
        assert_eq!(size_of::<LockBitstream>(), 1_544);
        assert_eq!(size_of::<LockInputBuffer>(), 1_544);
        assert_eq!(size_of::<SequenceParamPayload>(), 1_544);
        assert_eq!(size_of::<OpenSessionParams>(), 1_552);
        assert_eq!(size_of::<FunctionList>(), 2_552);
    }

    #[test]
    fn fields_are_where_the_header_has_them() {
        assert_eq!(offset_of!(H264Config, vui), 72);
        assert_eq!(offset_of!(H264Config, chroma_format_idc), 192);
        assert_eq!(offset_of!(H264Config, use_b_frames_as_ref), 200);
        assert_eq!(offset_of!(HevcConfig, vui), 64);
        assert_eq!(offset_of!(HevcConfig, use_b_frames_as_ref), 180);
        assert_eq!(offset_of!(Av1Config, tile_widths), 48);
        assert_eq!(offset_of!(Av1Config, color_primaries), 68);
        assert_eq!(offset_of!(Av1Config, use_b_frames_as_ref), 88);
        assert_eq!(offset_of!(RcParams, target_quality), 88);
        assert_eq!(offset_of!(RcParams, lookahead_depth), 90);
        assert_eq!(offset_of!(RcParams, multi_pass), 100);
        assert_eq!(offset_of!(Config, rc), 40);
        assert_eq!(offset_of!(Config, codec), 168);
        assert_eq!(offset_of!(InitializeParams, priv_data), 80);
        assert_eq!(offset_of!(InitializeParams, encode_config), 88);
        assert_eq!(offset_of!(InitializeParams, tuning_info), 136);
        assert_eq!(offset_of!(PresetConfig, preset_cfg), 8);
        assert_eq!(offset_of!(PicParams, input_buffer), 40);
        assert_eq!(offset_of!(PicParams, codec_params), 80);
        assert_eq!(offset_of!(PicParams, me_hint_counts_per_block), 1_632);
        assert_eq!(offset_of!(LockBitstream, bitstream_size_in_bytes), 36);
        assert_eq!(offset_of!(LockBitstream, output_time_stamp), 40);
        assert_eq!(offset_of!(LockBitstream, bitstream_buffer_ptr), 56);
        assert_eq!(offset_of!(LockBitstream, picture_type), 64);
        assert_eq!(offset_of!(LockInputBuffer, buffer_data_ptr), 16);
        assert_eq!(offset_of!(LockInputBuffer, pitch), 24);
        assert_eq!(offset_of!(CreateInputBuffer, input_buffer), 24);
        assert_eq!(offset_of!(CreateBitstreamBuffer, bitstream_buffer), 16);
        assert_eq!(offset_of!(SequenceParamPayload, sps_pps_buffer), 16);
        assert_eq!(offset_of!(OpenSessionParams, api_version), 24);
    }

    #[test]
    fn functions_are_where_the_header_has_them() {
        assert_eq!(offset_of!(FunctionList, get_encode_caps), 64);
        assert_eq!(offset_of!(FunctionList, initialize_encoder), 96);
        assert_eq!(offset_of!(FunctionList, encode_picture), 136);
        assert_eq!(offset_of!(FunctionList, unlock_input_buffer), 168);
        assert_eq!(offset_of!(FunctionList, get_sequence_params), 184);
        assert_eq!(offset_of!(FunctionList, destroy_encoder), 224);
        assert_eq!(offset_of!(FunctionList, open_encode_session_ex), 240);
        assert_eq!(offset_of!(FunctionList, get_last_error_string), 304);
        assert_eq!(offset_of!(FunctionList, get_encode_preset_config_ex), 320);
    }

    /// The words with one bit field set, as the C compiler lays them out.
    #[test]
    fn bit_fields_are_where_the_header_has_them() {
        assert_eq!(H264Config::OUTPUT_AUD, 0x40);
        assert_eq!(H264Config::DISABLE_SPS_PPS, 0x80);
        assert_eq!(H264Config::ENABLE_INTRA_REFRESH, 0x400);
        assert_eq!(H264Config::REPEAT_SPS_PPS, 0x1000);
        assert_eq!(HevcConfig::OUTPUT_AUD, 0x10);
        assert_eq!(HevcConfig::DISABLE_SPS_PPS, 0x40);
        assert_eq!(HevcConfig::REPEAT_SPS_PPS, 0x80);
        assert_eq!(HevcConfig::ENABLE_INTRA_REFRESH, 0x100);
        assert_eq!(HevcConfig::CHROMA_FORMAT_420, 0x200);
        assert_eq!(HevcConfig::PIXEL_BIT_DEPTH_10, 0x1000);
        assert_eq!(Av1Config::OUTPUT_ANNEX_B, 0x1);
        assert_eq!(Av1Config::DISABLE_SEQ_HDR, 0x10);
        assert_eq!(Av1Config::REPEAT_SEQ_HDR, 0x20);
        assert_eq!(Av1Config::ENABLE_INTRA_REFRESH, 0x40);
        assert_eq!(Av1Config::CHROMA_FORMAT_420, 0x80);
        assert_eq!(Av1Config::PIXEL_BIT_DEPTHS_10, 0x1_2000);
        assert_eq!(RcParams::ENABLE_LOOKAHEAD, 0x20);
        assert_eq!(RcParams::DISABLE_IADAPT, 0x40);
        assert_eq!(RcParams::DISABLE_BADAPT, 0x80);
        assert_eq!(RcParams::ENABLE_NON_REF_P, 0x400);
    }

    #[test]
    fn versions_are_the_headers_macros() {
        assert_eq!(CapsParam::VERSION, 0x7001_000C);
        assert_eq!(CreateInputBuffer::VERSION, 0x7001_000C);
        assert_eq!(CreateBitstreamBuffer::VERSION, 0x7001_000C);
        assert_eq!(Config::VERSION, 0xF008_000C);
        assert_eq!(InitializeParams::VERSION, 0xF005_000C);
        assert_eq!(PresetConfig::VERSION, 0xF004_000C);
        assert_eq!(PicParams::VERSION, 0xF006_000C);
        assert_eq!(LockBitstream::VERSION, 0x7002_000C);
        assert_eq!(LockInputBuffer::VERSION, 0x7001_000C);
        assert_eq!(SequenceParamPayload::VERSION, 0x7001_000C);
        assert_eq!(OpenSessionParams::VERSION, 0x7001_000C);
        assert_eq!(FunctionList::VERSION, 0x7002_000C);
    }
}
