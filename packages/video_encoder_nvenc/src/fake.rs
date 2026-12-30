//! A stand-in for the driver, so that the encoder runs without a GPU.
//!
//! It keeps to what `nvEncodeAPI.h` says of the calls (versions, order, buffers in use, B-frames
//! held back until their second reference is there) and answers misuse with the errors the
//! driver has for it. The pictures it "codes" hold their frame's number and first sample.
//!
//! The device number chooses what it can do; see the `DEVICE` constants.

use core::{
    cell::Cell,
    ffi::{c_char, c_int, c_uint, c_void},
    ptr,
};
use std::collections::BTreeMap;

use switchy_thread::sync::Arc;

use crate::{
    driver::{Cuda, Driver},
    ffi::{
        API_VERSION, BUFFER_FORMAT_NV12, CAPS_HEIGHT_MAX, CAPS_HEIGHT_MIN, CAPS_NUM_MAX_BFRAMES,
        CAPS_SUPPORT_10BIT_ENCODE, CAPS_SUPPORTED_RATECONTROL_MODES, CAPS_WIDTH_MAX,
        CAPS_WIDTH_MIN, CODEC_AV1, CODEC_H264, CODEC_HEVC, CapsParam, Config,
        CreateBitstreamBuffer, CreateInputBuffer, DEVICE_TYPE_CUDA, ERR_ENCODER_BUSY,
        ERR_NEED_MORE_INPUT, FunctionList, Guid, InitializeParams, LockBitstream, LockInputBuffer,
        OpenSessionParams, PIC_FLAG_EOS, PIC_FLAG_FORCEIDR, PIC_TYPE_IDR, PicParams, PresetConfig,
        SUCCESS, SequenceParamPayload, Status,
    },
};

/// Everything the newest cards do.
pub const DEVICE_FULL: i32 = 0;
/// H.264 only, without B-frames.
pub const DEVICE_OLD: i32 = 1;
/// Fails to encode the frame numbered 3.
pub const DEVICE_BROKEN: i32 = 2;
/// Has every session in use.
pub const DEVICE_TAKEN: i32 = 3;
/// How many devices there are.
const DEVICES: i32 = 4;

const ERR_INVALID_PARAM: Status = 8;
const ERR_INVALID_CALL: Status = 9;
const ERR_OUT_OF_MEMORY: Status = 10;
const ERR_INVALID_VERSION: Status = 15;

/// Bytes between rows, more than any test's frame needs.
const PITCH: usize = 512;

/// Parameter sets by x264, x265, and a sequence header by SVT-AV1.
const H264_HEADERS: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x1F, 0xAC, 0xD9, 0x40, 0x50, 0x05, 0xBB, 0x01, 0x10,
    0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0x00, 0xF1, 0x83, 0x19, 0x60, 0x00, 0x00,
    0x00, 0x01, 0x68, 0xEB, 0xE3, 0xCB, 0x22, 0xC0,
];
const HEVC_HEADERS: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00,
    0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x5A, 0x95, 0x98, 0x09, 0x00, 0x00, 0x00, 0x01,
    0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
    0x00, 0x5A, 0xA0, 0x06, 0xB2, 0x01, 0xE1, 0xD7, 0x96, 0x56, 0x69, 0x24, 0xCA, 0xF0, 0x16, 0xA0,
    0x20, 0x20, 0x20, 0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x0C, 0x04, 0x00, 0x00, 0x00,
    0x01, 0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62, 0x40,
];
const AV1_HEADERS: &[u8] = &[
    0x0A, 0x0B, 0x00, 0x00, 0x00, 0x24, 0xC6, 0xAB, 0xDF, 0x1A, 0xBE, 0x40, 0x10,
];

thread_local! {
    /// CUDA contexts, NVENC sessions and buffers alive on this thread.
    static LIVE: Cell<i32> = const { Cell::new(0) };
    /// Pushes of a CUDA context on this thread less its pops.
    static CURRENT: Cell<i32> = const { Cell::new(0) };
}

fn count(change: i32) {
    LIVE.set(LIVE.get() + change);
}

/// What tests on this thread left behind: contexts, sessions and buffers not freed, and
/// contexts still current.
pub fn leaked() -> (i32, i32) {
    (LIVE.get(), CURRENT.get())
}

struct Picture {
    data: Vec<u8>,
    index: u64,
    key: bool,
}

struct Submission {
    output: usize,
    index: u64,
    sample: u8,
}

/// The state behind a session's handle.
struct Session {
    device: i32,
    codec: Option<Guid>,
    group: usize,
    /// Input buffers and whether each is locked.
    inputs: BTreeMap<usize, (Vec<u8>, bool)>,
    /// Output buffers, with a picture until it is read and overwritten.
    outputs: BTreeMap<usize, Option<Picture>>,
    held: Vec<Submission>,
    busy: bool,
    next_buffer: usize,
}

/// The driver, working.
pub fn driver() -> Arc<Driver> {
    let cuda = Cuda {
        init: cuda_init,
        device_get: cuda_device_get,
        context_create: cuda_context_create,
        context_push: cuda_context_push,
        context_pop: cuda_context_pop,
        context_destroy: cuda_context_destroy,
    };
    Arc::new(Driver::from_functions(cuda, max_version, create_instance).unwrap())
}

unsafe extern "C" fn cuda_init(flags: c_uint) -> c_int {
    c_int::from(flags != 0)
}

unsafe extern "C" fn cuda_device_get(device: *mut c_int, ordinal: c_int) -> c_int {
    if !(0..DEVICES).contains(&ordinal) {
        return 101; // CUDA_ERROR_INVALID_DEVICE
    }
    // SAFETY: the caller passes a place for one integer.
    unsafe { *device = ordinal };
    0
}

unsafe extern "C" fn cuda_context_create(
    context: *mut *mut c_void,
    _: c_uint,
    device: c_int,
) -> c_int {
    // SAFETY: the caller passes a place for one pointer.
    unsafe { *context = Box::into_raw(Box::new(device)).cast() };
    count(1);
    CURRENT.set(CURRENT.get() + 1);
    0
}

unsafe extern "C" fn cuda_context_push(_: *mut c_void) -> c_int {
    CURRENT.set(CURRENT.get() + 1);
    0
}

unsafe extern "C" fn cuda_context_pop(_: *mut *mut c_void) -> c_int {
    CURRENT.set(CURRENT.get() - 1);
    0
}

unsafe extern "C" fn cuda_context_destroy(context: *mut c_void) -> c_int {
    // SAFETY: made by `cuda_context_create`, and destroyed once.
    drop(unsafe { Box::from_raw(context.cast::<c_int>()) });
    count(-1);
    0
}

unsafe extern "C" fn max_version(version: *mut u32) -> Status {
    // SAFETY: the caller passes a place for one integer.
    unsafe { *version = 13 << 4 };
    SUCCESS
}

unsafe extern "C" fn create_instance(functions: *mut FunctionList) -> Status {
    // SAFETY: the caller passes a function list.
    let functions = unsafe { &mut *functions };
    if functions.version != FunctionList::VERSION {
        return ERR_INVALID_VERSION;
    }
    functions.get_encode_guid_count = Some(guid_count);
    functions.get_encode_guids = Some(guids);
    functions.get_encode_caps = Some(caps);
    functions.initialize_encoder = Some(initialize);
    functions.create_input_buffer = Some(create_input);
    functions.destroy_input_buffer = Some(destroy_input);
    functions.create_bitstream_buffer = Some(create_output);
    functions.destroy_bitstream_buffer = Some(destroy_output);
    functions.encode_picture = Some(encode);
    functions.lock_bitstream = Some(lock_output);
    functions.unlock_bitstream = Some(unlock_output);
    functions.lock_input_buffer = Some(lock_input);
    functions.unlock_input_buffer = Some(unlock_input);
    functions.get_sequence_params = Some(sequence_params);
    functions.destroy_encoder = Some(destroy);
    functions.open_encode_session_ex = Some(open);
    functions.get_last_error_string = Some(last_error);
    functions.get_encode_preset_config_ex = Some(preset_config);
    SUCCESS
}

unsafe extern "C" fn open(params: *mut OpenSessionParams, encoder: *mut *mut c_void) -> Status {
    // SAFETY: the caller passes parameters with a context made by `cuda_context_create`.
    let (params, device) = unsafe { (&*params, *(*params).device.cast::<c_int>()) };
    if params.version != OpenSessionParams::VERSION || params.api_version != API_VERSION {
        return ERR_INVALID_VERSION;
    }
    if params.device_type != DEVICE_TYPE_CUDA || CURRENT.get() != 1 {
        return ERR_INVALID_PARAM;
    }
    if device == DEVICE_TAKEN {
        return ERR_OUT_OF_MEMORY;
    }
    let session = Session {
        device,
        codec: None,
        group: 1,
        inputs: BTreeMap::new(),
        outputs: BTreeMap::new(),
        held: Vec::new(),
        busy: true,
        next_buffer: 1,
    };
    // SAFETY: the caller passes a place for one pointer.
    unsafe { *encoder = Box::into_raw(Box::new(session)).cast() };
    count(1);
    SUCCESS
}

/// The session behind a handle.
///
/// # Safety
///
/// `encoder` must come from `open`, not be destroyed, and not be in use by another call.
unsafe fn session<'a>(encoder: *mut c_void) -> &'a mut Session {
    // SAFETY: the caller vouches for it.
    unsafe { &mut *encoder.cast::<Session>() }
}

unsafe extern "C" fn destroy(encoder: *mut c_void) -> Status {
    // SAFETY: the handle comes from `open` and is destroyed once.
    drop(unsafe { Box::from_raw(encoder.cast::<Session>()) });
    count(-1);
    SUCCESS
}

unsafe extern "C" fn last_error(_: *mut c_void) -> *const c_char {
    c"so says the stand-in".as_ptr()
}

fn codecs(device: i32) -> &'static [Guid] {
    if device == DEVICE_OLD {
        &[CODEC_H264]
    } else {
        &[CODEC_H264, CODEC_HEVC, CODEC_AV1]
    }
}

unsafe extern "C" fn guid_count(encoder: *mut c_void, count: *mut u32) -> Status {
    // SAFETY: a live handle and a place for one integer.
    unsafe { *count = u32::try_from(codecs(session(encoder).device).len()).unwrap_or(0) };
    SUCCESS
}

unsafe extern "C" fn guids(
    encoder: *mut c_void,
    guids: *mut Guid,
    size: u32,
    count: *mut u32,
) -> Status {
    // SAFETY: a live handle, room for `size` names, and a place for one integer.
    unsafe {
        let codecs = codecs(session(encoder).device);
        if (size as usize) < codecs.len() {
            return ERR_INVALID_PARAM;
        }
        ptr::copy_nonoverlapping(codecs.as_ptr(), guids, codecs.len());
        *count = u32::try_from(codecs.len()).unwrap_or(0);
    }
    SUCCESS
}

unsafe extern "C" fn caps(
    encoder: *mut c_void,
    _: Guid,
    param: *mut CapsParam,
    value: *mut c_int,
) -> Status {
    // SAFETY: a live handle, parameters, and a place for one integer.
    let (session, param, value) = unsafe { (session(encoder), &*param, &mut *value) };
    if param.version != CapsParam::VERSION {
        return ERR_INVALID_VERSION;
    }
    let old = session.device == DEVICE_OLD;
    *value = match param.caps_to_query {
        CAPS_NUM_MAX_BFRAMES => c_int::from(!old) * 4,
        CAPS_SUPPORTED_RATECONTROL_MODES => 0x3F,
        CAPS_WIDTH_MAX | CAPS_HEIGHT_MAX => 4_096,
        CAPS_SUPPORT_10BIT_ENCODE => c_int::from(!old),
        CAPS_WIDTH_MIN => 145,
        CAPS_HEIGHT_MIN => 49,
        _ => return ERR_INVALID_PARAM,
    };
    SUCCESS
}

unsafe extern "C" fn preset_config(
    _: *mut c_void,
    _: Guid,
    _: Guid,
    tuning: u32,
    config: *mut PresetConfig,
) -> Status {
    // SAFETY: the caller passes a preset configuration.
    let config = unsafe { &mut *config };
    if config.version != PresetConfig::VERSION || config.preset_cfg.version != Config::VERSION {
        return ERR_INVALID_VERSION;
    }
    config.preset_cfg.frame_interval_p = 4;
    if tuning == 1 {
        SUCCESS
    } else {
        ERR_INVALID_PARAM
    }
}

unsafe extern "C" fn initialize(encoder: *mut c_void, params: *mut InitializeParams) -> Status {
    // SAFETY: a live handle and parameters that point to a configuration.
    let (session, params, config) =
        unsafe { (session(encoder), &*params, &*(*params).encode_config) };
    if params.version != InitializeParams::VERSION || config.version != Config::VERSION {
        return ERR_INVALID_VERSION;
    }
    let Ok(group) = usize::try_from(config.frame_interval_p) else {
        return ERR_INVALID_PARAM;
    };
    if session.codec.is_some() || !codecs(session.device).contains(&params.encode_guid) {
        return ERR_INVALID_CALL;
    }
    session.codec = Some(params.encode_guid);
    session.group = group;
    SUCCESS
}

unsafe extern "C" fn create_input(encoder: *mut c_void, params: *mut CreateInputBuffer) -> Status {
    // SAFETY: a live handle and parameters.
    let (session, params) = unsafe { (session(encoder), &mut *params) };
    if params.version != CreateInputBuffer::VERSION {
        return ERR_INVALID_VERSION;
    }
    if session.codec.is_none() {
        return ERR_INVALID_CALL;
    }
    let rows = params.height as usize + params.height.div_ceil(2) as usize;
    let handle = session.next_buffer;
    session.next_buffer += 1;
    session
        .inputs
        .insert(handle, (vec![0; PITCH * rows], false));
    params.input_buffer = ptr::without_provenance_mut(handle);
    count(1);
    SUCCESS
}

unsafe extern "C" fn create_output(
    encoder: *mut c_void,
    params: *mut CreateBitstreamBuffer,
) -> Status {
    // SAFETY: a live handle and parameters.
    let (session, params) = unsafe { (session(encoder), &mut *params) };
    if params.version != CreateBitstreamBuffer::VERSION {
        return ERR_INVALID_VERSION;
    }
    let handle = session.next_buffer;
    session.next_buffer += 1;
    session.outputs.insert(handle, None);
    params.bitstream_buffer = ptr::without_provenance_mut(handle);
    count(1);
    SUCCESS
}

unsafe extern "C" fn destroy_input(encoder: *mut c_void, buffer: *mut c_void) -> Status {
    // SAFETY: a live handle.
    let session = unsafe { session(encoder) };
    if session.inputs.remove(&buffer.addr()).is_none() {
        return ERR_INVALID_PARAM;
    }
    count(-1);
    SUCCESS
}

unsafe extern "C" fn destroy_output(encoder: *mut c_void, buffer: *mut c_void) -> Status {
    // SAFETY: a live handle.
    let session = unsafe { session(encoder) };
    if session.outputs.remove(&buffer.addr()).is_none() {
        return ERR_INVALID_PARAM;
    }
    count(-1);
    SUCCESS
}

unsafe extern "C" fn lock_input(encoder: *mut c_void, params: *mut LockInputBuffer) -> Status {
    // SAFETY: a live handle and parameters.
    let (session, params) = unsafe { (session(encoder), &mut *params) };
    match session.inputs.get_mut(&params.input_buffer.addr()) {
        Some((memory, locked)) if !*locked => {
            *locked = true;
            params.buffer_data_ptr = memory.as_mut_ptr().cast();
            params.pitch = u32::try_from(PITCH).unwrap_or(0);
            SUCCESS
        }
        _ => ERR_INVALID_PARAM,
    }
}

unsafe extern "C" fn unlock_input(encoder: *mut c_void, buffer: *mut c_void) -> Status {
    // SAFETY: a live handle.
    let session = unsafe { session(encoder) };
    match session.inputs.get_mut(&buffer.addr()) {
        Some((_, locked)) if *locked => {
            *locked = false;
            SUCCESS
        }
        _ => ERR_INVALID_PARAM,
    }
}

impl Session {
    /// Codes the frames held, the last one first if the others are its B-frames, into their
    /// output buffers in the order these were submitted.
    fn code(&mut self, key: bool) {
        let mut frames = std::mem::take(&mut self.held);
        let outputs: Vec<_> = frames.iter().map(|frame| frame.output).collect();
        // A keyframe is no B-frame's second reference in a closed group, and an AV1 unit is
        // shown when it is decoded.
        if !key && self.codec != Some(CODEC_AV1) {
            frames.rotate_right(1);
        }
        let last = frames.len() - 1;
        for (position, (frame, output)) in frames.into_iter().zip(outputs).enumerate() {
            let key = key && position == last;
            let picture = Picture {
                data: self.stream(&frame, key),
                index: frame.index,
                key,
            };
            self.outputs.insert(output, Some(picture));
        }
    }

    /// A picture that says which frame it is.
    fn stream(&self, frame: &Submission, key: bool) -> Vec<u8> {
        let body = [
            0x80 | u8::try_from(frame.index).unwrap_or(0x7F),
            frame.sample,
            0x80,
        ];
        let (headers, start): (&[u8], &[u8]) = match (self.codec, key) {
            (Some(CODEC_H264), true) => (H264_HEADERS, &[0, 0, 0, 1, 0x65]),
            (Some(CODEC_H264), false) => (&[], &[0, 0, 0, 1, 0x41]),
            (Some(CODEC_HEVC), true) => (HEVC_HEADERS, &[0, 0, 0, 1, 19 << 1, 1]),
            (Some(CODEC_HEVC), false) => (&[], &[0, 0, 0, 1, 1 << 1, 1]),
            (_, true) => (AV1_HEADERS, &[0x32, 3]),
            (_, false) => (&[], &[0x32, 3]),
        };
        let delimiter: &[u8] = match self.codec {
            Some(CODEC_AV1) => &[0x12, 0],
            _ => &[],
        };
        [delimiter, headers, start, &body].concat()
    }
}

unsafe extern "C" fn encode(encoder: *mut c_void, params: *mut PicParams) -> Status {
    // SAFETY: a live handle and parameters.
    let (session, params) = unsafe { (session(encoder), &*params) };
    if params.version != PicParams::VERSION {
        return ERR_INVALID_VERSION;
    }
    if session.codec.is_none() || CURRENT.get() != 1 {
        return ERR_INVALID_CALL;
    }
    // Busy once, and then not.
    if std::mem::take(&mut session.busy) {
        return ERR_ENCODER_BUSY;
    }
    if params.encode_pic_flags & PIC_FLAG_EOS != 0 {
        if !session.held.is_empty() {
            session.code(false);
        }
        return SUCCESS;
    }
    if session.device == DEVICE_BROKEN && params.input_time_stamp == 3 {
        return ERR_INVALID_CALL;
    }
    let output = params.output_bitstream.addr();
    let in_use = session.held.iter().any(|frame| frame.output == output);
    let Some((memory, false)) = session.inputs.get(&params.input_buffer.addr()) else {
        return ERR_INVALID_PARAM;
    };
    if in_use || !session.outputs.contains_key(&output) || params.input_pitch as usize != PITCH {
        return ERR_INVALID_PARAM;
    }
    // 10-bit samples have their value in the high byte.
    let byte = usize::from(params.buffer_fmt != BUFFER_FORMAT_NV12);
    session.held.push(Submission {
        output,
        index: params.input_time_stamp,
        sample: memory[byte],
    });
    let key = params.encode_pic_flags & PIC_FLAG_FORCEIDR != 0;
    if key || session.held.len() == session.group {
        session.code(key);
        SUCCESS
    } else {
        ERR_NEED_MORE_INPUT
    }
}

unsafe extern "C" fn lock_output(encoder: *mut c_void, params: *mut LockBitstream) -> Status {
    // SAFETY: a live handle and parameters.
    let (session, params) = unsafe { (session(encoder), &mut *params) };
    if params.version != LockBitstream::VERSION {
        return ERR_INVALID_VERSION;
    }
    let Some(Some(picture)) = session.outputs.get_mut(&params.output_bitstream.addr()) else {
        return ERR_INVALID_PARAM;
    };
    params.bitstream_buffer_ptr = picture.data.as_mut_ptr().cast();
    params.bitstream_size_in_bytes = u32::try_from(picture.data.len()).unwrap_or(0);
    params.output_time_stamp = picture.index;
    params.picture_type = if picture.key { PIC_TYPE_IDR } else { 0 };
    SUCCESS
}

unsafe extern "C" fn unlock_output(encoder: *mut c_void, buffer: *mut c_void) -> Status {
    // SAFETY: a live handle.
    let session = unsafe { session(encoder) };
    match session.outputs.get_mut(&buffer.addr()) {
        Some(picture) if picture.is_some() => {
            *picture = None;
            SUCCESS
        }
        _ => ERR_INVALID_PARAM,
    }
}

unsafe extern "C" fn sequence_params(
    encoder: *mut c_void,
    params: *mut SequenceParamPayload,
) -> Status {
    // SAFETY: a live handle and parameters.
    let (session, params) = unsafe { (session(encoder), &*params) };
    let headers = match session.codec {
        Some(CODEC_H264) => H264_HEADERS,
        Some(CODEC_HEVC) => HEVC_HEADERS,
        Some(_) => AV1_HEADERS,
        None => return ERR_INVALID_CALL,
    };
    if params.version != SequenceParamPayload::VERSION
        || (params.in_buffer_size as usize) < headers.len()
    {
        return ERR_INVALID_PARAM;
    }
    // SAFETY: the buffer is as large as stated, and there is a place for one integer.
    unsafe {
        ptr::copy_nonoverlapping(
            headers.as_ptr(),
            params.sps_pps_buffer.cast(),
            headers.len(),
        );
        *params.out_sps_pps_payload_size = u32::try_from(headers.len()).unwrap_or(0);
    }
    SUCCESS
}

mod tests {
    use core::num::NonZeroU32;

    use moosicbox_video_encoder::{EncodeError, EncodedPacket, Encoder as _, synthetic};
    use moosicbox_video_pipeline::{BackendPreference, CodecRegistry, EncoderFactory};
    use moosicbox_video_pipeline_models::{
        CodecConfig, EncoderSettings, EncoderSpeed, FrameSpec, KeyframePolicy, PixelFormat,
        RateControl, Rational, Unsupported, VideoCodec,
    };
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{encoder::NvencEncoder, factory::NvencFactory};

    fn settings(codec: VideoCodec, b_frames: u8) -> EncoderSettings {
        EncoderSettings {
            codec,
            frame: FrameSpec::new(PixelFormat::Yuv420p, 160, 90).unwrap(),
            frame_rate: Rational::new(25, 1).unwrap(),
            time_base: Rational::MILLISECONDS,
            profile: None,
            level: None,
            rate_control: RateControl::ConstantQuality {
                level: 25,
                max_kbps: None,
            },
            buffer_kbits: None,
            keyframes: KeyframePolicy {
                max_interval: NonZeroU32::new(8).unwrap(),
                closed_gop: true,
                scene_cut: false,
                b_frames,
            },
            speed: EncoderSpeed::Balanced,
        }
    }

    /// The first sample of frame `index`, as the packets repeat it.
    fn first_sample(settings: &EncoderSettings, index: u32) -> u8 {
        let planar = settings.frame.with_format(PixelFormat::Yuv420p);
        synthetic::picture(&planar, index)[0][0]
    }

    fn encode(
        encoder: &mut NvencEncoder,
        settings: &EncoderSettings,
        frames: u32,
        forced: &[u32],
    ) -> Result<Vec<EncodedPacket>, EncodeError> {
        let mut packets = Vec::new();
        for index in 0..frames {
            let planes = synthetic::picture(&settings.frame, index);
            let frame = synthetic::frame(&settings.frame, &planes, index, settings.frame_rate)?;
            encoder.send(&frame, forced.contains(&index))?;
            packets.extend(std::iter::from_fn(|| encoder.receive()));
        }
        encoder.flush()?;
        packets.extend(std::iter::from_fn(|| encoder.receive()));
        Ok(packets)
    }

    /// The frame number and first sample in a packet, and its times in frames.
    fn read(packet: &EncodedPacket) -> (u32, u8, i64, i64) {
        let body = &packet.data[packet.data.len() - 3..];
        (
            u32::from(body[0] & 0x7F),
            body[1],
            packet.pts.ticks() / 40,
            packet.dts.ticks() / 40,
        )
    }

    #[test]
    fn frames_arrive_whole_in_order_and_on_time() {
        for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
            for b_frames in [0, 1, 3] {
                for format in [PixelFormat::Yuv420p, PixelFormat::P010] {
                    if codec == VideoCodec::H264 && format == PixelFormat::P010 {
                        continue;
                    }
                    let mut settings = settings(codec, b_frames);
                    settings.frame.format = format;
                    let mut encoder = NvencEncoder::open(driver(), DEVICE_FULL, &settings).unwrap();
                    let packets = encode(&mut encoder, &settings, 30, &[0, 3, 4, 13]).unwrap();
                    let mut read: Vec<_> = packets.iter().map(read).collect();
                    assert!(read.iter().all(|(_, _, pts, dts)| dts <= pts));
                    assert!(read.windows(2).all(|pair| pair[0].3 < pair[1].3));
                    read.sort_unstable();
                    let expected: Vec<_> = (0..30)
                        .map(|index| (index, first_sample(&settings, index), i64::from(index)))
                        .collect();
                    let read: Vec<_> = read.iter().map(|&(a, b, c, _)| (a, b, c)).collect();
                    assert_eq!(read, expected, "{codec} {b_frames} {format:?}");
                }
            }
        }
        assert_eq!(leaked(), (0, 0));
    }

    #[test]
    fn keyframes_are_where_asked_and_at_the_interval_only() {
        for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
            let settings = settings(codec, 2);
            let mut encoder = NvencEncoder::open(driver(), DEVICE_FULL, &settings).unwrap();
            let packets = encode(&mut encoder, &settings, 30, &[0, 3, 4, 13]).unwrap();
            let keys: Vec<_> = packets.iter().filter(|packet| packet.key).collect();
            let frames: Vec<_> = keys.iter().map(|packet| read(packet).0).collect();
            assert_eq!(frames, [0, 3, 4, 12, 13, 21, 29], "{codec}");
            // Closed groups: nothing after a keyframe is shown before it.
            for (position, packet) in packets.iter().enumerate().filter(|(_, p)| p.key) {
                assert!(
                    packets[position..]
                        .iter()
                        .all(|later| later.pts >= packet.pts)
                );
            }
        }
    }

    #[test]
    fn the_config_comes_from_the_drivers_headers() {
        for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
            let settings = settings(codec, 0);
            let mut encoder = NvencEncoder::open(driver(), DEVICE_FULL, &settings).unwrap();
            assert_eq!(encoder.config().codec(), codec);
            let packets = encode(&mut encoder, &settings, 2, &[]).unwrap();
            // Parameter sets stay in the record, except AV1's sequence header.
            let size = packets[0].data.len() - packets[1].data.len();
            let expected = match encoder.config() {
                CodecConfig::Av1(_) => AV1_HEADERS.len(),
                _ => 0,
            };
            assert_eq!(size, expected, "{codec}");
        }
    }

    #[test]
    fn a_failing_driver_is_an_error_with_its_reason() {
        let settings = settings(VideoCodec::H264, 0);
        let mut encoder = NvencEncoder::open(driver(), DEVICE_BROKEN, &settings).unwrap();
        let error = encode(&mut encoder, &settings, 8, &[]).unwrap_err();
        assert_eq!(
            error,
            EncodeError::Backend(
                "NVENC failed to encode a picture: invalid call (so says the stand-in)".into()
            )
        );
        drop(encoder);
        assert_eq!(leaked(), (0, 0));
    }

    #[test]
    fn what_the_device_cannot_do_is_refused() {
        let open = |device, settings: &EncoderSettings| {
            NvencEncoder::open(driver(), device, settings).unwrap_err()
        };
        let good = settings(VideoCodec::H264, 0);
        assert!(matches!(
            open(DEVICE_OLD, &settings(VideoCodec::H264, 1)),
            EncodeError::Unsupported(Unsupported::BFrames { max: 0, .. })
        ));
        assert_eq!(
            open(DEVICE_OLD, &settings(VideoCodec::Av1, 0)).to_string(),
            "unsupported by this encoder: unavailable: the GPU does not encode av1"
        );
        assert!(open(DEVICES, &good).to_string().contains("no device 4"));
        assert!(
            open(DEVICE_TAKEN, &good)
                .to_string()
                .contains("out of memory")
        );
        let mut small = good;
        small.frame = FrameSpec::new(PixelFormat::Nv12, 144, 90).unwrap();
        assert!(open(DEVICE_FULL, &small).to_string().contains("smaller"));
        let mut deep = good;
        deep.frame.format = PixelFormat::P010;
        assert!(matches!(
            open(DEVICE_FULL, &deep),
            EncodeError::Unsupported(Unsupported::PixelFormat(_))
        ));
        assert_eq!(leaked(), (0, 0));
    }

    #[test]
    fn misuse_is_an_error() {
        let settings = settings(VideoCodec::H264, 2);
        let mut encoder = NvencEncoder::open(driver(), DEVICE_FULL, &settings).unwrap();
        let other = FrameSpec::new(PixelFormat::Yuv420p, 200, 90).unwrap();
        let planes = synthetic::picture(&other, 0);
        let wrong = synthetic::frame(&other, &planes, 0, settings.frame_rate).unwrap();
        assert!(matches!(
            encoder.send(&wrong, false),
            Err(EncodeError::Frame(_))
        ));
        encoder.flush().unwrap();
        encoder.flush().unwrap();
        assert_eq!(encoder.send(&wrong, false), Err(EncodeError::Flushed));
    }

    #[test]
    fn factories_tell_what_the_device_does() {
        let all = NvencFactory::with_driver(&Ok(driver()), DEVICE_FULL);
        let names: Vec<_> = all.iter().map(EncoderFactory::name).collect();
        assert_eq!(names, ["nvenc-h264", "nvenc-hevc", "nvenc-av1"]);
        assert!(all.iter().all(|factory| factory.availability().is_ok()));
        let hevc = all[1].capabilities();
        assert_eq!((hevc.max_width, hevc.max_b_frames), (4_096, 4));
        assert!(hevc.pixel_formats.contains(&PixelFormat::P010));
        assert!(
            !all[0]
                .capabilities()
                .pixel_formats
                .contains(&PixelFormat::P010)
        );

        let old = NvencFactory::with_driver(&Ok(driver()), DEVICE_OLD);
        assert!(old[0].availability().is_ok());
        assert_eq!(
            old[2].availability(),
            Err(Unsupported::Unavailable(
                "the GPU does not encode av1".into()
            ))
        );
        assert!(old[2].capabilities().codecs.is_empty());
        assert_eq!(leaked(), (0, 0));
    }

    #[test]
    fn the_registry_opens_the_codec_or_says_why_not() {
        let settings = settings(VideoCodec::Hevc, 2);
        let mut registry = CodecRegistry::new();
        for factory in NvencFactory::with_driver(&Ok(driver()), DEVICE_FULL) {
            registry.register_encoder(factory);
        }
        let selected = registry
            .open_encoder(&settings, &BackendPreference::any())
            .unwrap();
        assert_eq!(selected.backend, "nvenc-hevc");
        assert_eq!(selected.rejected.len(), 1);

        let missing = Unsupported::Unavailable("no driver".into());
        let mut registry = CodecRegistry::new();
        for factory in NvencFactory::with_driver(&Err(missing), 0) {
            assert!(factory.open_native(&settings).is_err());
            registry.register_encoder(factory);
        }
        let error = registry
            .open_encoder(&settings, &BackendPreference::any())
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("nvenc-hevc unavailable: no driver")
        );
    }
}
