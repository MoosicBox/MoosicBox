//! A stand-in for libva and a driver, so that the encoder runs without a GPU.
//!
//! It keeps to what `va.h` says of the calls (order, sizes, who owns what) and answers misuse
//! with errors. A picture it "codes" is the headers it was given, followed by three bytes: the
//! picture's order with the top bit set, the first sample of what was uploaded, and that of
//! the picture it refers to.

use core::{
    cell::Cell,
    ffi::{c_char, c_int, c_uint, c_void},
    num::NonZeroU32,
    ptr,
};
use std::{collections::BTreeMap, path::Path};

use moosicbox_video_pipeline_models::{
    EncoderSettings, EncoderSpeed, FrameSpec, KeyframePolicy, PixelFormat, RateControl, Rational,
    VideoCodec,
};
use switchy_thread::sync::Arc;

use crate::{
    driver::{Display, Driver},
    ffi::{
        ATTRIB_NOT_SUPPORTED, BUFFER_ENC_CODED, BUFFER_ENC_MISC, BUFFER_ENC_PICTURE,
        BUFFER_ENC_SEQUENCE, BUFFER_ENC_SLICE, BUFFER_PACKED_HEADER, BUFFER_PACKED_HEADER_DATA,
        CODED_BAD_BITSTREAM, CONFIG_ENC_AV1_EXT2, CONFIG_ENC_PACKED_HEADERS,
        CONFIG_ENC_QUALITY_RANGE, CONFIG_MAX_PICTURE_HEIGHT, CONFIG_MAX_PICTURE_WIDTH,
        CONFIG_PREDICTION_DIRECTION, CONFIG_RATE_CONTROL, CONFIG_RT_FORMAT, CodedBufferSegment,
        ConfigAttrib, DrmFunctions, ENTRYPOINT_ENC_SLICE, ENTRYPOINT_ENC_SLICE_LP, Functions,
        INVALID_ID, Id, Image, ImageFormat, MessageCallback, PACKED_TYPE_SLICE,
        PREDICTION_DIRECTION_BI_NOT_EMPTY, PROFILE_AV1_PROFILE0, PROFILE_H264_CONSTRAINED_BASELINE,
        PROFILE_H264_HIGH, PROFILE_H264_MAIN, PROFILE_HEVC_MAIN, PROFILE_HEVC_MAIN10, PackedHeader,
        PictureAv1, PictureH264, PictureHevc, RC_CBR, RC_CQP, RC_QVBR, RC_VBR, RT_FORMAT_YUV420,
        RT_FORMAT_YUV420_10, RawDisplay, SUCCESS, SURFACE_ALIGNMENT_SIZE, SURFACE_MIN_HEIGHT,
        SURFACE_MIN_WIDTH, SequenceAv1, SequenceH264, SequenceHevc, SliceH264, SliceHevc, Status,
        SurfaceAttrib, TileGroupAv1, VALUE_INTEGER, Zeroed as _,
    },
};

/// What the stand-in is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    /// Codes everything, with every header taken from us; predicted HEVC slices need two lists.
    Full,
    /// Codes H.264 only, takes only sequence and picture headers and writes slice headers.
    Old,
    /// Like `Full`, on surfaces in multiples of 64x16.
    Coarse,
    /// Takes no headers, and writes parameter sets for 1280x720 whatever it is told.
    Stubborn,
    /// Fails on the fourth picture.
    Broken,
    /// Refuses the parameters of the fourth picture.
    Refusing,
    /// Marks what it codes as bad.
    Garbage,
}

const ERR_INVALID_CONFIG: Status = 4;
const ERR_INVALID_CONTEXT: Status = 5;
const ERR_INVALID_SURFACE: Status = 6;
const ERR_INVALID_BUFFER: Status = 7;
const ERR_INVALID_PARAMETER: Status = 0x12;
const ERR_ENCODING: Status = 0x18;

/// `VAEntrypointVLD`: decoding.
const ENTRYPOINT_VLD: c_int = 1;

/// More bytes between rows than any test's frame needs, and more than a tight layout has.
const PITCH_PADDING: usize = 48;

/// Parameter sets of 1280x720 by x264.
const H264_HEADERS: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x1F, 0xAC, 0xD9, 0x40, 0x50, 0x05, 0xBB, 0x01, 0x10,
    0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0x00, 0xF1, 0x83, 0x19, 0x60, 0x00, 0x00,
    0x00, 0x01, 0x68, 0xEB, 0xE3, 0xCB, 0x22, 0xC0,
];

thread_local! {
    /// The device that displays opened on this thread are.
    static DEVICE: Cell<Device> = const { Cell::new(Device::Full) };
    /// Displays alive on this thread, and objects that displays ended with.
    static LEAKED: Cell<usize> = const { Cell::new(0) };
    /// Pictures ended on this thread after their parameters were refused.
    static HALF_ENDED: Cell<usize> = const { Cell::new(0) };
}

/// What tests on this thread left behind.
pub fn leaked() -> usize {
    LEAKED.get()
}

/// How many pictures tests on this thread ended after their parameters were refused, which
/// crashes Mesa.
pub fn half_ended() -> usize {
    HALF_ENDED.get()
}

struct Buffer {
    kind: c_uint,
    bytes: Vec<u8>,
    segments: Vec<CodedBufferSegment>,
    mapped: bool,
}

#[derive(Default)]
struct Surface {
    size: (u32, u32),
    /// The first sample's high byte, once there is one.
    sample: Option<u8>,
    /// The context it first held a reconstructed picture of. Like Mesa, the stand-in never
    /// forgets it, and refuses the surface as another context's picture.
    reconstructed_in: Option<Id>,
}

/// The picture between its begin and its end.
#[derive(Default)]
struct Open {
    target: Id,
    headers: Vec<u8>,
    /// The type of the header announced, and the sizes of its data.
    announced: Option<(u32, usize)>,
    has_slice_header: bool,
    picture: Option<Vec<u8>>,
    has_slice: bool,
    /// A parameter was refused, which leaves the picture good for nothing but beginning anew.
    refused: bool,
}

struct State {
    device: Device,
    next: Id,
    /// Configurations and their profiles.
    configs: BTreeMap<Id, c_int>,
    /// Contexts and their configurations.
    contexts: BTreeMap<Id, Id>,
    surfaces: BTreeMap<Id, Surface>,
    buffers: BTreeMap<Id, Buffer>,
    /// Images and their buffers.
    images: BTreeMap<Id, Id>,
    open: Option<Open>,
    sequence_seen: bool,
    pictures: u32,
}

impl State {
    const fn id(&mut self) -> Id {
        self.next += 1;
        self.next
    }

    fn profile(&self, context: Id) -> Option<c_int> {
        self.contexts
            .get(&context)
            .and_then(|config| self.configs.get(config))
            .copied()
    }
}

/// A driver whose displays are `device` when opened on this thread.
pub fn driver(device: Device) -> Arc<Driver> {
    DEVICE.set(device);
    let va = Functions {
        set_info_callback,
        initialize,
        terminate,
        error_str,
        query_vendor_string,
        max_num_profiles,
        max_num_entrypoints,
        query_config_profiles,
        query_config_entrypoints,
        get_config_attributes,
        create_config,
        destroy_config,
        query_surface_attributes,
        create_surfaces,
        destroy_surfaces,
        create_context,
        destroy_context,
        create_buffer,
        map_buffer,
        unmap_buffer,
        destroy_buffer,
        begin_picture,
        render_picture,
        end_picture,
        sync_surface,
        create_image,
        destroy_image,
        put_image,
    };
    Arc::new(Driver::from_functions(va, DrmFunctions { get_display }))
}

/// A file that can always be opened, in place of a render node.
pub fn node() -> &'static Path {
    Path::new("/dev/null")
}

/// A display that is `device`.
pub fn display(device: Device) -> Display {
    Display::open(driver(device), node()).unwrap()
}

/// Settings that every codec takes.
pub fn settings(codec: VideoCodec) -> EncoderSettings {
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
            b_frames: 0,
        },
        speed: EncoderSpeed::Balanced,
    }
}

/// The state behind a display.
///
/// # Safety
///
/// `display` must be from [`get_display`] and not terminated, and nothing else may borrow it.
unsafe fn state<'a>(display: RawDisplay) -> &'a mut State {
    // SAFETY: the caller vouches for it; every function here borrows it only while it runs.
    unsafe { &mut *display.cast::<State>() }
}

/// Reads a structure from a buffer that must be exactly its size.
fn parameter<T: crate::ffi::Zeroed>(bytes: &[u8]) -> Option<T> {
    // SAFETY: the bytes are as many as the structure's, which are integers of any value.
    (bytes.len() == size_of::<T>()).then(|| unsafe { ptr::read_unaligned(bytes.as_ptr().cast()) })
}

unsafe extern "C" fn get_display(node: c_int) -> RawDisplay {
    assert!(node >= 0);
    LEAKED.set(LEAKED.get() + 1);
    Box::into_raw(Box::new(State {
        device: DEVICE.get(),
        next: 0,
        configs: BTreeMap::new(),
        contexts: BTreeMap::new(),
        surfaces: BTreeMap::new(),
        buffers: BTreeMap::new(),
        images: BTreeMap::new(),
        open: None,
        sequence_seen: false,
        pictures: 0,
    }))
    .cast()
}

unsafe extern "C" fn set_info_callback(
    _: RawDisplay,
    _: Option<MessageCallback>,
    _: *mut c_void,
) -> Option<MessageCallback> {
    None
}

unsafe extern "C" fn initialize(_: RawDisplay, major: *mut c_int, minor: *mut c_int) -> Status {
    // SAFETY: the caller passes places for two integers.
    unsafe { (*major, *minor) = (1, 20) };
    SUCCESS
}

unsafe extern "C" fn terminate(display: RawDisplay) -> Status {
    // SAFETY: made by `get_display`, and given back once.
    let state = unsafe { Box::from_raw(display.cast::<State>()) };
    let left = state.configs.len()
        + state.contexts.len()
        + state.surfaces.len()
        + state.buffers.len()
        + state.images.len();
    LEAKED.set(LEAKED.get() - 1 + left);
    SUCCESS
}

unsafe extern "C" fn error_str(status: Status) -> *const c_char {
    match status {
        ERR_ENCODING => c"encoding error, so says the stand-in",
        _ => c"misuse, so says the stand-in",
    }
    .as_ptr()
}

unsafe extern "C" fn query_vendor_string(_: RawDisplay) -> *const c_char {
    c"stand-in".as_ptr()
}

unsafe extern "C" fn max_num_profiles(_: RawDisplay) -> c_int {
    8
}

unsafe extern "C" fn max_num_entrypoints(_: RawDisplay) -> c_int {
    4
}

unsafe extern "C" fn query_config_profiles(
    display: RawDisplay,
    list: *mut c_int,
    count: *mut c_int,
) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    let profiles: &[c_int] = match state.device {
        Device::Old => &[
            PROFILE_H264_MAIN,
            PROFILE_H264_CONSTRAINED_BASELINE,
            PROFILE_HEVC_MAIN,
        ],
        _ => &[
            PROFILE_H264_MAIN,
            PROFILE_H264_HIGH,
            PROFILE_H264_CONSTRAINED_BASELINE,
            PROFILE_HEVC_MAIN,
            PROFILE_HEVC_MAIN10,
            PROFILE_AV1_PROFILE0,
        ],
    };
    // SAFETY: the list has room for 8, and there is a place for the number.
    unsafe {
        ptr::copy_nonoverlapping(profiles.as_ptr(), list, profiles.len());
        *count = c_int::try_from(profiles.len()).unwrap();
    }
    SUCCESS
}

unsafe extern "C" fn query_config_entrypoints(
    display: RawDisplay,
    profile: c_int,
    list: *mut c_int,
    count: *mut c_int,
) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    let entrypoints = match (state.device, profile) {
        (Device::Old, PROFILE_HEVC_MAIN) => vec![ENTRYPOINT_VLD],
        (_, PROFILE_AV1_PROFILE0) => vec![ENTRYPOINT_VLD, ENTRYPOINT_ENC_SLICE_LP],
        _ => vec![ENTRYPOINT_VLD, ENTRYPOINT_ENC_SLICE],
    };
    // SAFETY: the list has room for 4, and there is a place for the number.
    unsafe {
        ptr::copy_nonoverlapping(entrypoints.as_ptr(), list, entrypoints.len());
        *count = c_int::try_from(entrypoints.len()).unwrap();
    }
    SUCCESS
}

fn attribute(device: Device, profile: c_int, kind: c_uint) -> u32 {
    let hevc = matches!(profile, PROFILE_HEVC_MAIN | PROFILE_HEVC_MAIN10);
    match kind {
        CONFIG_RT_FORMAT => match profile {
            PROFILE_HEVC_MAIN10 | PROFILE_AV1_PROFILE0 => RT_FORMAT_YUV420 | RT_FORMAT_YUV420_10,
            _ => RT_FORMAT_YUV420,
        },
        CONFIG_RATE_CONTROL if device == Device::Old => RC_CQP | RC_VBR | RC_CBR,
        CONFIG_RATE_CONTROL => RC_CQP | RC_VBR | RC_CBR | RC_QVBR,
        CONFIG_ENC_PACKED_HEADERS => match device {
            Device::Old => 0b11,
            Device::Stubborn => 0,
            _ => 0b11111,
        },
        CONFIG_ENC_QUALITY_RANGE if device != Device::Old => 7,
        CONFIG_PREDICTION_DIRECTION if hevc => 0b11 | PREDICTION_DIRECTION_BI_NOT_EMPTY,
        CONFIG_MAX_PICTURE_WIDTH | CONFIG_MAX_PICTURE_HEIGHT if profile == PROFILE_AV1_PROFILE0 => {
            8_192
        }
        CONFIG_ENC_AV1_EXT2 if profile == PROFILE_AV1_PROFILE0 => 0b11 | 0b10 << 2 | 0b100 << 4,
        _ => ATTRIB_NOT_SUPPORTED,
    }
}

unsafe extern "C" fn get_config_attributes(
    display: RawDisplay,
    profile: c_int,
    _: c_int,
    attributes: *mut ConfigAttrib,
    count: c_int,
) -> Status {
    // SAFETY: the display is one of these, and there are as many attributes as stated.
    let (state, attributes) = unsafe {
        (
            state(display),
            core::slice::from_raw_parts_mut(attributes, usize::try_from(count).unwrap()),
        )
    };
    for entry in attributes {
        entry.value = attribute(state.device, profile, entry.kind);
    }
    SUCCESS
}

unsafe extern "C" fn create_config(
    display: RawDisplay,
    profile: c_int,
    _: c_int,
    attributes: *mut ConfigAttrib,
    count: c_int,
    config: *mut Id,
) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    for index in 0..usize::try_from(count).unwrap() {
        // SAFETY: there are as many attributes as stated.
        let asked = unsafe { *attributes.add(index) };
        let offered = attribute(state.device, profile, asked.kind);
        if asked.value == 0 || asked.value & offered != asked.value {
            return ERR_INVALID_PARAMETER;
        }
    }
    let id = state.id();
    state.configs.insert(id, profile);
    // SAFETY: the caller passes a place for one id.
    unsafe { *config = id };
    SUCCESS
}

unsafe extern "C" fn destroy_config(display: RawDisplay, config: Id) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    let used = state.contexts.values().any(|used| *used == config);
    if used || state.configs.remove(&config).is_none() {
        return ERR_INVALID_CONFIG;
    }
    SUCCESS
}

unsafe extern "C" fn query_surface_attributes(
    display: RawDisplay,
    config: Id,
    list: *mut SurfaceAttrib,
    count: *mut c_uint,
) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    if !state.configs.contains_key(&config) {
        return ERR_INVALID_CONFIG;
    }
    let mut values = vec![(SURFACE_MIN_WIDTH, 32), (SURFACE_MIN_HEIGHT, 32)];
    if state.device == Device::Coarse {
        values.push((SURFACE_ALIGNMENT_SIZE, 6 | 4 << 4));
    }
    // SAFETY: there is a place for the number, which says how much room the list has.
    unsafe {
        assert!(*count as usize >= values.len());
        *count = u32::try_from(values.len()).unwrap();
        for (index, (kind, value)) in values.into_iter().enumerate() {
            let mut attribute = SurfaceAttrib::zeroed();
            attribute.kind = kind;
            attribute.value_type = VALUE_INTEGER;
            attribute.integer = value;
            *list.add(index) = attribute;
        }
    }
    SUCCESS
}

unsafe extern "C" fn create_surfaces(
    display: RawDisplay,
    _: c_uint,
    width: c_uint,
    height: c_uint,
    surfaces: *mut Id,
    count: c_uint,
    attributes: *mut SurfaceAttrib,
    attribute_count: c_uint,
) -> Status {
    // SAFETY: the display is one of these, and there is as much room for ids as stated.
    let (state, surfaces) = unsafe {
        (
            state(display),
            core::slice::from_raw_parts_mut(surfaces, count as usize),
        )
    };
    // SAFETY: there is an attribute if that is stated.
    let format = unsafe { (*attributes).integer }.cast_unsigned();
    if attribute_count != 1 || !matches!(&format.to_le_bytes(), b"NV12" | b"P010") {
        return ERR_INVALID_PARAMETER;
    }
    for surface in surfaces {
        *surface = state.id();
        let made = Surface {
            size: (width, height),
            sample: None,
            reconstructed_in: None,
        };
        state.surfaces.insert(*surface, made);
    }
    SUCCESS
}

unsafe extern "C" fn destroy_surfaces(
    display: RawDisplay,
    surfaces: *mut Id,
    count: c_int,
) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    for index in 0..usize::try_from(count).unwrap() {
        // SAFETY: there are as many ids as stated.
        let id = unsafe { *surfaces.add(index) };
        if !state.contexts.is_empty() || state.surfaces.remove(&id).is_none() {
            return ERR_INVALID_SURFACE;
        }
    }
    SUCCESS
}

unsafe extern "C" fn create_context(
    display: RawDisplay,
    config: Id,
    width: c_int,
    height: c_int,
    _: c_int,
    targets: *mut Id,
    count: c_int,
    context: *mut Id,
) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    if !state.configs.contains_key(&config) {
        return ERR_INVALID_CONFIG;
    }
    for index in 0..usize::try_from(count).unwrap() {
        // SAFETY: there are as many ids as stated.
        let id = unsafe { *targets.add(index) };
        let size = (width.cast_unsigned(), height.cast_unsigned());
        if state.surfaces.get(&id).map(|surface| surface.size) != Some(size) {
            return ERR_INVALID_SURFACE;
        }
    }
    let id = state.id();
    state.contexts.insert(id, config);
    state.sequence_seen = false;
    // SAFETY: the caller passes a place for one id.
    unsafe { *context = id };
    SUCCESS
}

unsafe extern "C" fn destroy_context(display: RawDisplay, context: Id) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    if state.open.as_ref().is_some_and(|open| !open.refused) {
        return ERR_INVALID_CONTEXT;
    }
    state.open = None;
    if state.contexts.remove(&context).is_none() {
        return ERR_INVALID_CONTEXT;
    }
    SUCCESS
}

unsafe extern "C" fn create_buffer(
    display: RawDisplay,
    context: Id,
    kind: c_uint,
    size: c_uint,
    count: c_uint,
    data: *mut c_void,
    buffer: *mut Id,
) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    if !state.contexts.contains_key(&context) || count != 1 || size == 0 {
        return ERR_INVALID_CONTEXT;
    }
    let bytes = if data.is_null() {
        Vec::new()
    } else {
        // SAFETY: data is as large as stated.
        unsafe { core::slice::from_raw_parts(data.cast::<u8>(), size as usize) }.to_vec()
    };
    let id = state.id();
    state.buffers.insert(
        id,
        Buffer {
            kind,
            bytes,
            segments: Vec::new(),
            mapped: false,
        },
    );
    // SAFETY: the caller passes a place for one id.
    unsafe { *buffer = id };
    SUCCESS
}

unsafe extern "C" fn map_buffer(display: RawDisplay, buffer: Id, data: *mut *mut c_void) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    let status = if state.device == Device::Garbage {
        CODED_BAD_BITSTREAM
    } else {
        0
    };
    let Some(buffer) = state
        .buffers
        .get_mut(&buffer)
        .filter(|buffer| !buffer.mapped)
    else {
        return ERR_INVALID_BUFFER;
    };
    buffer.mapped = true;
    let place = if buffer.kind == BUFFER_ENC_CODED {
        // In two pieces, the first ending within the headers.
        let pieces: [&[u8]; 2] = buffer.bytes.split_at(3.min(buffer.bytes.len())).into();
        buffer.segments = pieces
            .map(|piece| CodedBufferSegment {
                size: u32::try_from(piece.len()).unwrap(),
                bit_offset: 0,
                status,
                reserved: 0,
                buf: piece.as_ptr().cast_mut().cast(),
                next: ptr::null_mut(),
                va_reserved: [0; 4],
            })
            .into();
        let segments = buffer.segments.as_mut_ptr();
        // SAFETY: there are two segments.
        unsafe { (*segments).next = segments.add(1).cast() };
        segments.cast()
    } else {
        buffer.bytes.as_mut_ptr().cast()
    };
    // SAFETY: the caller passes a place for one pointer.
    unsafe { *data = place };
    SUCCESS
}

unsafe extern "C" fn unmap_buffer(display: RawDisplay, buffer: Id) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    match state.buffers.get_mut(&buffer) {
        Some(buffer) if buffer.mapped => {
            buffer.mapped = false;
            SUCCESS
        }
        _ => ERR_INVALID_BUFFER,
    }
}

unsafe extern "C" fn destroy_buffer(display: RawDisplay, buffer: Id) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    if state.buffers.remove(&buffer).is_none() {
        return ERR_INVALID_BUFFER;
    }
    SUCCESS
}

unsafe extern "C" fn begin_picture(display: RawDisplay, context: Id, target: Id) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    // A picture whose parameters were refused is forgotten, as drivers do.
    let busy = state.open.as_ref().is_some_and(|open| !open.refused);
    if !state.contexts.contains_key(&context) || busy {
        return ERR_INVALID_CONTEXT;
    }
    let uploaded = state.surfaces.get(&target).and_then(|target| target.sample);
    if uploaded.is_none() {
        return ERR_INVALID_SURFACE;
    }
    state.open = Some(Open {
        target,
        ..Open::default()
    });
    SUCCESS
}

unsafe extern "C" fn render_picture(
    display: RawDisplay,
    context: Id,
    buffers: *mut Id,
    count: c_int,
) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    let Some(profile) = state.profile(context) else {
        return ERR_INVALID_CONTEXT;
    };
    let Some(open) = &mut state.open else {
        return ERR_INVALID_CONTEXT;
    };
    for index in 0..usize::try_from(count).unwrap() {
        // SAFETY: there are as many ids as stated.
        let id = unsafe { *buffers.add(index) };
        let Some(buffer) = state.buffers.get(&id) else {
            return ERR_INVALID_BUFFER;
        };
        let size = buffer.bytes.len();
        let fine = match buffer.kind {
            BUFFER_ENC_SEQUENCE => {
                state.sequence_seen = true;
                size == match profile {
                    PROFILE_HEVC_MAIN | PROFILE_HEVC_MAIN10 => size_of::<SequenceHevc>(),
                    PROFILE_AV1_PROFILE0 => size_of::<SequenceAv1>(),
                    _ => size_of::<SequenceH264>(),
                }
            }
            BUFFER_ENC_PICTURE => {
                open.picture = Some(buffer.bytes.clone());
                let refusing = state.device == Device::Refusing && state.pictures == 3;
                let surface = described(profile, &buffer.bytes)
                    .and_then(|picture| state.surfaces.get_mut(&picture.surface));
                state.sequence_seen
                    && !refusing
                    && surface.is_some_and(|surface| {
                        *surface.reconstructed_in.get_or_insert(context) == context
                    })
            }
            BUFFER_ENC_SLICE => {
                open.has_slice = true;
                size == match profile {
                    PROFILE_HEVC_MAIN | PROFILE_HEVC_MAIN10 => size_of::<SliceHevc>(),
                    PROFILE_AV1_PROFILE0 => size_of::<TileGroupAv1>(),
                    _ => size_of::<SliceH264>(),
                }
            }
            BUFFER_ENC_MISC => state.sequence_seen,
            BUFFER_PACKED_HEADER => {
                parameter::<PackedHeader>(&buffer.bytes).is_some_and(|header| {
                    open.has_slice_header |= header.kind == PACKED_TYPE_SLICE;
                    let size = header.bit_length.div_ceil(8) as usize;
                    header.has_emulation_bytes == 1
                        && open.announced.replace((header.kind, size)).is_none()
                })
            }
            BUFFER_PACKED_HEADER_DATA => {
                open.headers.extend_from_slice(&buffer.bytes);
                open.announced
                    .take()
                    .is_some_and(|(_, bytes)| bytes == size)
            }
            _ => false,
        };
        if !fine {
            open.refused = true;
            return ERR_INVALID_PARAMETER;
        }
    }
    SUCCESS
}

/// What the picture parameters say of the picture.
struct Described {
    order: u32,
    key: bool,
    surface: Id,
    reference: Id,
    coded: Id,
    /// Where the size of an AV1 frame unit is.
    size_offset: Option<usize>,
}

fn described(profile: c_int, bytes: &[u8]) -> Option<Described> {
    Some(match profile {
        PROFILE_HEVC_MAIN | PROFILE_HEVC_MAIN10 => {
            let picture: PictureHevc = parameter(bytes)?;
            Described {
                order: picture.decoded_curr_pic.pic_order_cnt.cast_unsigned(),
                key: picture.pic_fields & PictureHevc::IDR != 0,
                surface: picture.decoded_curr_pic.picture_id,
                reference: picture.reference_frames[0].picture_id,
                coded: picture.coded_buf,
                size_offset: None,
            }
        }
        PROFILE_AV1_PROFILE0 => {
            let picture: PictureAv1 = parameter(bytes)?;
            Described {
                order: picture.order_hint.into(),
                key: picture.picture_flags & PictureAv1::INTER_FRAME == 0,
                surface: picture.reconstructed_frame,
                reference: picture.reference_frames[0],
                coded: picture.coded_buf,
                size_offset: Some(picture.byte_offset_frame_hdr_obu_size as usize),
            }
        }
        _ => {
            let picture: PictureH264 = parameter(bytes)?;
            Described {
                order: picture.curr_pic.top_field_order_cnt.cast_unsigned() / 2,
                key: picture.pic_fields & PictureH264::IDR != 0,
                surface: picture.curr_pic.picture_id,
                reference: picture.reference_frames[0].picture_id,
                coded: picture.coded_buf,
                size_offset: None,
            }
        }
    })
}

/// Adds `more` to a size in the bytes of its present length, as drivers fill it in.
fn enlarge(size: &mut [u8], more: usize) {
    let length = 1 + size.iter().take_while(|byte| *byte & 0x80 != 0).count();
    let old =
        (size[..length].iter().rev()).fold(0, |all, byte| all << 7 | usize::from(byte & 0x7F));
    for (index, byte) in size[..length].iter_mut().enumerate() {
        let part = u8::try_from((old + more) >> (7 * index) & 0x7F).unwrap();
        *byte = *byte & 0x80 | part;
    }
}

unsafe extern "C" fn end_picture(display: RawDisplay, context: Id) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    let Some(open) = state.open.take() else {
        return ERR_INVALID_CONTEXT;
    };
    if open.refused {
        // Where Mesa crashes.
        HALF_ENDED.set(HALF_ENDED.get() + 1);
        return ERR_INVALID_CONTEXT;
    }
    state.pictures += 1;
    if state.device == Device::Broken && state.pictures == 4 {
        return ERR_ENCODING;
    }
    let described = state
        .profile(context)
        .and_then(|profile| described(profile, open.picture.as_deref()?));
    let Some(picture) = described.filter(|_| open.has_slice && open.announced.is_none()) else {
        return ERR_INVALID_PARAMETER;
    };
    let sample = state.surfaces[&open.target].sample.unwrap();
    let referred = if picture.key {
        assert_eq!(picture.reference, INVALID_ID);
        1
    } else {
        match state.surfaces.get(&picture.reference) {
            Some(Surface {
                sample: Some(sample),
                ..
            }) if picture.reference != picture.surface => *sample,
            _ => return ERR_INVALID_SURFACE,
        }
    };
    let Some(surface) = state.surfaces.get_mut(&picture.surface) else {
        return ERR_INVALID_SURFACE;
    };
    surface.sample = Some(sample);

    let mut out = Vec::new();
    if state.device == Device::Stubborn && picture.key {
        out.extend_from_slice(H264_HEADERS);
    }
    out.extend(open.headers);
    if !open.has_slice_header && picture.size_offset.is_none() {
        out.extend([0, 0, 0, 1, if picture.key { 0x65 } else { 0x41 }]);
    }
    let body = [0x80 | (picture.order & 0x7F) as u8, sample, referred];
    if let Some(offset) = picture.size_offset {
        enlarge(&mut out[offset..], body.len());
    }
    out.extend(body);
    match state.buffers.get_mut(&picture.coded) {
        Some(coded) if coded.kind == BUFFER_ENC_CODED => coded.bytes = out,
        _ => return ERR_INVALID_BUFFER,
    }
    SUCCESS
}

unsafe extern "C" fn sync_surface(display: RawDisplay, surface: Id) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    if state.open.is_some() || !state.surfaces.contains_key(&surface) {
        return ERR_INVALID_SURFACE;
    }
    SUCCESS
}

unsafe extern "C" fn create_image(
    display: RawDisplay,
    format: *mut ImageFormat,
    width: c_int,
    height: c_int,
    image: *mut Image,
) -> Status {
    // SAFETY: the display is one of these, and there is a format.
    let (state, fourcc) = unsafe { (state(display), (*format).fourcc) };
    let sample = match &fourcc.to_le_bytes() {
        b"NV12" => 1,
        b"P010" => 2,
        _ => return ERR_INVALID_PARAMETER,
    };
    let (width, height) = (
        usize::try_from(width).unwrap(),
        usize::try_from(height).unwrap(),
    );
    let pitch = width * sample + PITCH_PADDING;
    let size = pitch * height * 3 / 2;
    let (id, buffer) = (state.id(), state.id());
    state.images.insert(id, buffer);
    state.buffers.insert(
        buffer,
        Buffer {
            kind: INVALID_ID,
            bytes: vec![0; size],
            segments: Vec::new(),
            mapped: false,
        },
    );
    let mut made = Image::zeroed();
    made.id = id;
    made.buf = buffer;
    made.format.fourcc = fourcc;
    made.data_size = u32::try_from(size).unwrap();
    made.num_planes = 2;
    made.pitches = [u32::try_from(pitch).unwrap(); 3];
    made.offsets[1] = u32::try_from(pitch * height).unwrap();
    // SAFETY: the caller passes a place for one image.
    unsafe { *image = made };
    SUCCESS
}

unsafe extern "C" fn destroy_image(display: RawDisplay, image: Id) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    let buffer = state.images.remove(&image);
    if buffer
        .and_then(|buffer| state.buffers.remove(&buffer))
        .is_none()
    {
        return ERR_INVALID_PARAMETER;
    }
    SUCCESS
}

unsafe extern "C" fn put_image(
    display: RawDisplay,
    surface: Id,
    image: Id,
    _: c_int,
    _: c_int,
    width: c_uint,
    height: c_uint,
    _: c_int,
    _: c_int,
    _: c_uint,
    _: c_uint,
) -> Status {
    // SAFETY: the display is one of these.
    let state = unsafe { state(display) };
    let bytes = state
        .images
        .get(&image)
        .and_then(|buffer| state.buffers.get(buffer))
        .filter(|buffer| !buffer.mapped)
        .map(|buffer| &buffer.bytes);
    match (state.surfaces.get_mut(&surface), bytes) {
        (Some(surface), Some(bytes)) if surface.size == (width, height) => {
            // The high byte of a 10-bit sample, whose row is over twice as long.
            let ten_bit = bytes.len() * 2 / 3 / height as usize > 2 * width as usize;
            surface.sample = Some(bytes[usize::from(ten_bit)]);
            SUCCESS
        }
        _ => ERR_INVALID_SURFACE,
    }
}

mod tests {
    use moosicbox_video_codec_config::nal::length_prefixed_units;
    use moosicbox_video_encoder::{EncodeError, EncodedPacket, Encoder as _, synthetic};
    use moosicbox_video_pipeline::{BackendPreference, CodecRegistry, EncoderFactory};
    use moosicbox_video_pipeline_models::{CodecConfig, CodecProfile, Unsupported};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{encoder::VaapiEncoder, factory::VaapiFactory};

    const CODECS: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1];

    fn open(device: Device, settings: &EncoderSettings) -> Result<VaapiEncoder, EncodeError> {
        VaapiEncoder::open(driver(device), node(), settings)
    }

    /// The high byte of the first sample of frame `index`.
    fn first_sample(settings: &EncoderSettings, index: u32) -> u8 {
        let planar = settings.frame.with_format(PixelFormat::Yuv420p);
        synthetic::picture(&planar, index)[0][0]
    }

    fn encode(
        encoder: &mut VaapiEncoder,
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
        assert!(encoder.receive().is_none());
        Ok(packets)
    }

    #[test]
    fn frames_are_coded_one_for_one_from_the_one_before() {
        const FORCED: [u32; 4] = [0, 3, 4, 13];
        const KEYS: [u32; 7] = [0, 3, 4, 12, 13, 21, 29];
        for (device, codec, format) in [
            (Device::Full, VideoCodec::H264, PixelFormat::Yuv420p),
            (Device::Old, VideoCodec::H264, PixelFormat::Nv12),
            (Device::Full, VideoCodec::Hevc, PixelFormat::Yuv420p),
            (Device::Coarse, VideoCodec::Hevc, PixelFormat::P010),
            (Device::Full, VideoCodec::Av1, PixelFormat::Nv12),
            (Device::Full, VideoCodec::Av1, PixelFormat::Yuv420p10),
        ] {
            let mut settings = settings(codec);
            settings.frame.format = format;
            let mut encoder = open(device, &settings).unwrap();
            let packets = encode(&mut encoder, &settings, 30, &FORCED).unwrap();
            assert_eq!(packets.len(), 30);
            let mut last_key = 0;
            for (index, packet) in (0..).zip(&packets) {
                let what = format!("{device:?} {codec} {format:?} frame {index}");
                assert_eq!(packet.key, KEYS.contains(&index), "{what}");
                if packet.key {
                    last_key = index;
                }
                let order = 0x80 | u8::try_from(index - last_key).unwrap();
                let before = if packet.key {
                    1
                } else {
                    first_sample(&settings, index - 1)
                };
                assert_eq!(
                    packet.data[packet.data.len() - 3..],
                    [order, first_sample(&settings, index), before],
                    "{what}"
                );
                assert_eq!(packet.pts.ticks(), i64::from(index) * 40);
                assert_eq!(packet.dts, packet.pts);
            }
        }
        assert_eq!(leaked(), 0);
    }

    #[test]
    fn samples_and_configs_are_well_formed() {
        for codec in CODECS {
            let settings = settings(codec);
            let mut encoder = open(Device::Full, &settings).unwrap();
            let packets = encode(&mut encoder, &settings, 2, &[]).unwrap();
            match encoder.config() {
                CodecConfig::Av1(record) => {
                    use moosicbox_video_codec_config::av1::{Av1Config, obus};

                    let kinds = |packet: &EncodedPacket| -> Vec<_> {
                        let units = obus(&packet.data).unwrap();
                        units.iter().map(|unit| unit.kind).collect()
                    };
                    assert!(Av1Config::parse(record).is_ok());
                    // A sequence header with keyframes, then the frame, whose size the
                    // stand-in found where it was told.
                    assert_eq!(kinds(&packets[0]), [1, 6]);
                    assert_eq!(kinds(&packets[1]), [6]);
                }
                // Parameter sets stay in the record.
                config => {
                    assert_eq!(config.codec(), codec);
                    for packet in &packets {
                        assert_eq!(length_prefixed_units(&packet.data).unwrap().len(), 1);
                    }
                }
            }
        }
    }

    #[test]
    fn rates_are_controlled_in_every_mode() {
        let kbps = |value| NonZeroU32::new(value).unwrap();
        for rate_control in [
            RateControl::ConstantQuality {
                level: 25,
                max_kbps: Some(kbps(500)),
            },
            RateControl::Vbr {
                target_kbps: kbps(300),
                max_kbps: kbps(500),
            },
            RateControl::Cbr { kbps: kbps(500) },
        ] {
            for (device, codec) in [
                (Device::Old, VideoCodec::H264),
                (Device::Full, VideoCodec::Hevc),
                (Device::Full, VideoCodec::Av1),
            ] {
                let settings = EncoderSettings {
                    rate_control,
                    ..settings(codec)
                };
                let mut encoder = open(device, &settings).unwrap();
                assert!(encode(&mut encoder, &settings, 10, &[]).is_ok());
            }
        }
    }

    #[test]
    fn headers_the_driver_writes_are_believed() {
        // It codes 1280x720 whatever it is told, which has to be noticed.
        let mut settings = settings(VideoCodec::H264);
        let error = open(Device::Stubborn, &settings).unwrap_err();
        assert!(error.to_string().contains("makes 1280x720 of 160x90"));
        settings.frame = FrameSpec::new(PixelFormat::Nv12, 1_280, 720).unwrap();
        let encoder = open(Device::Stubborn, &settings).unwrap();
        // The record has the driver's SPS, not ours.
        let record = encoder.config().bytes();
        assert!(record.windows(8).any(|part| part == &H264_HEADERS[4..12]));
        drop(encoder);
        assert_eq!(leaked(), 0);
    }

    #[test]
    fn a_failing_driver_is_an_error_with_its_reason() {
        let settings = settings(VideoCodec::H264);
        // The trial is its first picture.
        let mut encoder = open(Device::Broken, &settings).unwrap();
        assert_eq!(
            encode(&mut encoder, &settings, 8, &[]),
            Err(EncodeError::Backend(
                "encoding a picture failed: encoding error, so says the stand-in".into()
            ))
        );
        drop(encoder);
        assert!(matches!(
            open(Device::Garbage, &settings),
            Err(EncodeError::Backend(_))
        ));
        assert_eq!(leaked(), 0);
    }

    #[test]
    fn refused_parameters_end_no_picture() {
        let settings = settings(VideoCodec::H264);
        let mut encoder = open(Device::Refusing, &settings).unwrap();
        assert_eq!(
            encode(&mut encoder, &settings, 8, &[]),
            Err(EncodeError::Backend(
                "describing a picture failed: misuse, so says the stand-in".into()
            ))
        );
        assert_eq!(half_ended(), 0);
        drop(encoder);
        assert_eq!(leaked(), 0);
    }

    #[test]
    fn what_the_device_cannot_do_is_refused() {
        let refusal = |device, settings: &EncoderSettings| match open(device, settings) {
            Err(EncodeError::Unsupported(reason)) => reason,
            other => panic!("{other:?}"),
        };
        let mut b_frames = settings(VideoCodec::H264);
        b_frames.keyframes.b_frames = 1;
        assert!(matches!(
            refusal(Device::Full, &b_frames),
            Unsupported::BFrames { max: 0, .. }
        ));
        let mut high = settings(VideoCodec::H264);
        high.profile = Some(CodecProfile::H264High);
        assert_eq!(
            refusal(Device::Old, &high),
            Unsupported::Profile(CodecProfile::H264High)
        );
        let mut small = settings(VideoCodec::H264);
        small.frame = FrameSpec::new(PixelFormat::Nv12, 16, 16).unwrap();
        assert!(
            refusal(Device::Full, &small)
                .to_string()
                .contains("smaller than its 32x32")
        );
        assert!(
            refusal(Device::Coarse, &settings(VideoCodec::Av1))
                .to_string()
                .contains("multiples of 64x16")
        );
        assert!(
            refusal(Device::Old, &settings(VideoCodec::Av1))
                .to_string()
                .contains("does not encode av1")
        );
        let missing = VaapiEncoder::open(
            driver(Device::Full),
            Path::new("/dev/dri/no-such-node"),
            &settings(VideoCodec::H264),
        );
        assert!(
            missing
                .unwrap_err()
                .to_string()
                .contains("/dev/dri/no-such-node cannot be opened")
        );
        assert_eq!(leaked(), 0);
    }

    #[test]
    fn misuse_is_an_error() {
        let settings = settings(VideoCodec::H264);
        let mut encoder = open(Device::Full, &settings).unwrap();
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
        let all = VaapiFactory::with_driver(&Ok(driver(Device::Full)), node());
        let names: Vec<_> = all.iter().map(EncoderFactory::name).collect();
        assert_eq!(names, ["vaapi-h264", "vaapi-hevc", "vaapi-av1"]);
        assert!(all.iter().all(|factory| factory.availability().is_ok()));
        assert!(matches!(
            all[0].open_native(&settings(VideoCodec::Av1)),
            Err(EncodeError::Unsupported(Unsupported::Codec(
                VideoCodec::Av1
            )))
        ));

        let old = VaapiFactory::with_driver(&Ok(driver(Device::Old)), node());
        assert!(old[0].availability().is_ok());
        assert_eq!(
            old[2].availability(),
            Err(Unsupported::Unavailable(
                "the GPU's driver (stand-in) does not encode av1".into()
            ))
        );
        assert!(old[2].capabilities().codecs.is_empty());
        assert_eq!(leaked(), 0);
    }

    #[test]
    fn the_registry_opens_the_codec_or_says_why_not() {
        let settings = settings(VideoCodec::Hevc);
        let mut registry = CodecRegistry::new();
        for factory in VaapiFactory::with_driver(&Ok(driver(Device::Full)), node()) {
            registry.register_encoder(factory);
        }
        let selected = registry
            .open_encoder(&settings, &BackendPreference::any())
            .unwrap();
        assert_eq!(selected.backend, "vaapi-hevc");

        let missing = Unsupported::Unavailable("no driver".into());
        let mut registry = CodecRegistry::new();
        for factory in VaapiFactory::with_driver(&Err(missing), node()) {
            registry.register_encoder(factory);
        }
        let error = registry
            .open_encoder(&settings, &BackendPreference::any())
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("vaapi-hevc unavailable: no driver")
        );
    }
}
