//! An NVENC session: the driver's calls behind functions that cannot be misused.

use core::{
    ffi::{CStr, c_int, c_void},
    ptr, slice,
    time::Duration,
};

use moosicbox_video_encoder::{EncodeError, InputFrame};
use moosicbox_video_pipeline_models::Unsupported;
use switchy_thread::sync::Arc;

use crate::{
    driver::{Context, Driver, Entered},
    ffi::{
        API_VERSION, CapsParam, Config, CreateBitstreamBuffer, CreateInputBuffer, DEVICE_TYPE_CUDA,
        ERR_ENCODER_BUSY, ERR_NEED_MORE_INPUT, EncoderPtrFn, Guid, InitializeParams, LockBitstream,
        LockInputBuffer, OpenSessionParams, PIC_FLAG_EOS, PIC_FLAG_FORCEIDR,
        PIC_FLAG_OUTPUT_SPSPPS, PIC_STRUCT_FRAME, PIC_TYPE_IDR, PicParams, PresetConfig,
        STATUS_NAMES, SUCCESS, SequenceParamPayload, Status, StructFn, Zeroed,
    },
};

/// The most bytes of parameter sets the driver writes (`NV_MAX_SEQ_HDR_LEN` is 512).
const MAX_HEADER: u32 = 1_024;

/// How often and for how long to wait for a busy encoder.
const BUSY_RETRIES: u32 = 2_000;
const BUSY_WAIT: Duration = Duration::from_millis(1);

/// An encoding session on a device.
pub struct Session {
    context: Context,
    raw: *mut c_void,
    inputs: Vec<*mut c_void>,
    outputs: Vec<*mut c_void>,
}

// SAFETY: the pointers are handles of the driver, which may be used from any thread as long as
// one does at a time; the type is not `Sync`, which ensures that, and the CUDA context is
// made current on whatever thread makes a call.
#[allow(clippy::non_send_fields_in_send_ty)]
unsafe impl Send for Session {}

/// What the driver did with a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submitted {
    /// It and those held before it are coded: their outputs can be read, in the order they
    /// were submitted.
    Coded,
    /// It is held until later pictures are there.
    Held,
}

/// The shape of the pictures given to a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub width: u32,
    pub height: u32,
    /// `NV_ENC_BUFFER_FORMAT`.
    pub format: u32,
}

/// A coded picture read from an output buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coded {
    pub data: Vec<u8>,
    /// The number its frame was submitted with.
    pub index: u64,
    pub key: bool,
}

/// A function the driver left out of its list.
fn missing() -> EncodeError {
    EncodeError::Backend("the driver lacks an NVENC function".into())
}

fn status_name(status: Status) -> &'static str {
    usize::try_from(status)
        .ok()
        .and_then(|status| STATUS_NAMES.get(status))
        .unwrap_or(&"unknown error")
}

impl Session {
    /// Opens a session on device number `device`.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Unavailable`] if the device is missing, cannot encode, or has no
    ///   session left
    pub fn open(driver: Arc<Driver>, device: i32) -> Result<Self, Unsupported> {
        let unavailable = |reason: String| Unsupported::Unavailable(reason);
        let context = Context::new(driver, device)?;
        let entered = context
            .enter()
            .map_err(|error| unavailable(error.to_string()))?;
        let open = context
            .driver
            .nvenc
            .open_encode_session_ex
            .ok_or_else(|| unavailable(missing().to_string()))?;
        let mut params = OpenSessionParams::zeroed();
        params.version = OpenSessionParams::VERSION;
        params.device_type = DEVICE_TYPE_CUDA;
        params.device = context.device();
        params.api_version = API_VERSION;
        let mut raw = ptr::null_mut();
        // SAFETY: the parameters are those of the header's version stated in them, the device
        // is a live CUDA context, and there is room for the session's handle.
        let status = unsafe { open(&raw mut params, &raw mut raw) };
        drop(entered);
        let session = Self {
            context,
            raw,
            inputs: Vec::new(),
            outputs: Vec::new(),
        };
        // On failure there may still be a handle, which has to be destroyed as any other.
        if status != SUCCESS || session.raw.is_null() {
            return Err(unavailable(format!(
                "NVENC opens no session: {}",
                status_name(status)
            )));
        }
        Ok(session)
    }

    fn enter(&self) -> Result<Entered, EncodeError> {
        self.context.enter()
    }

    /// Turns a status into an error that says what failed and what the driver has to say.
    fn check(&self, status: Status, what: &str) -> Result<(), EncodeError> {
        if status == SUCCESS {
            return Ok(());
        }
        let mut message = format!("NVENC failed to {what}: {}", status_name(status));
        if let Some(last_error) = self.context.driver.nvenc.get_last_error_string {
            // SAFETY: the session is open; the string is the driver's, ends in zero, and is
            // read before the next call can change it.
            let detail = unsafe {
                let text = last_error(self.raw);
                (!text.is_null()).then(|| CStr::from_ptr(text).to_string_lossy())
            };
            if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
                message = format!("{message} ({detail})");
            }
        }
        Err(EncodeError::Backend(message))
    }

    /// Calls `function` with `params`.
    fn call<T: Zeroed>(
        &self,
        function: Option<StructFn<T>>,
        params: &mut T,
        what: &str,
    ) -> Result<(), EncodeError> {
        let function = function.ok_or_else(missing)?;
        // SAFETY: the session is open, and the callers in this module give each function the
        // structure the header has for it, with its version and valid pointers in it.
        let status = unsafe { function(self.raw, params) };
        self.check(status, what)
    }

    /// Calls `function` with a buffer of this session.
    fn call_on(
        &self,
        function: Option<EncoderPtrFn>,
        buffer: *mut c_void,
        what: &str,
    ) -> Result<(), EncodeError> {
        let function = function.ok_or_else(missing)?;
        // SAFETY: the session is open and the buffer is one it made.
        let status = unsafe { function(self.raw, buffer) };
        self.check(status, what)
    }

    /// The codecs the device encodes.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn codecs(&self) -> Result<Vec<Guid>, EncodeError> {
        let _entered = self.enter()?;
        let nvenc = &self.context.driver.nvenc;
        let (count, list) =
            (nvenc.get_encode_guid_count.zip(nvenc.get_encode_guids)).ok_or_else(missing)?;
        let mut size = 0;
        // SAFETY: the session is open and there is room for one integer.
        let status = unsafe { count(self.raw, &raw mut size) };
        self.check(status, "count its codecs")?;
        let mut guids = vec![Guid(0, 0, 0, [0; 8]); size as usize];
        let mut written = 0;
        // SAFETY: the session is open and there is room for `size` names, as stated.
        let status = unsafe { list(self.raw, guids.as_mut_ptr(), size, &raw mut written) };
        self.check(status, "list its codecs")?;
        guids.truncate(written as usize);
        Ok(guids)
    }

    /// What the device can do with `codec`: the value of one of the `CAPS` constants.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn capability(&self, codec: Guid, capability: u32) -> Result<u32, EncodeError> {
        let _entered = self.enter()?;
        let get = self
            .context
            .driver
            .nvenc
            .get_encode_caps
            .ok_or_else(missing)?;
        let mut param = CapsParam::zeroed();
        param.version = CapsParam::VERSION;
        param.caps_to_query = capability;
        let mut value: c_int = 0;
        // SAFETY: the session is open, the parameters are of the version stated in them, and
        // there is room for one integer.
        let status = unsafe { get(self.raw, codec, &raw mut param, &raw mut value) };
        self.check(status, "report a capability")?;
        Ok(u32::try_from(value).unwrap_or(0))
    }

    /// The driver's configuration for `preset`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn preset(&self, codec: Guid, preset: Guid, tuning: u32) -> Result<Config, EncodeError> {
        let _entered = self.enter()?;
        let get = self
            .context
            .driver
            .nvenc
            .get_encode_preset_config_ex
            .ok_or_else(missing)?;
        // The structures are kilobytes in size.
        let mut config = Box::new(PresetConfig::zeroed());
        config.version = PresetConfig::VERSION;
        config.preset_cfg.version = Config::VERSION;
        // SAFETY: the session is open and the structures are of the versions stated in them.
        let status = unsafe { get(self.raw, codec, preset, tuning, &raw mut *config) };
        self.check(status, "give a preset")?;
        Ok(config.preset_cfg)
    }

    /// Sets the encoder up. `params` need not point to `config`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver refuses the configuration
    pub fn initialize(
        &self,
        mut params: InitializeParams,
        config: &mut Config,
    ) -> Result<(), EncodeError> {
        let _entered = self.enter()?;
        params.encode_config = config;
        self.call(
            self.context.driver.nvenc.initialize_encoder,
            &mut params,
            "start encoding",
        )
    }

    /// Makes `count` pairs of an input and an output buffer.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn create_buffers(&mut self, shape: &Shape, count: usize) -> Result<(), EncodeError> {
        let _entered = self.enter()?;
        let nvenc = &self.context.driver.nvenc;
        for _ in 0..count {
            let mut input = CreateInputBuffer::zeroed();
            input.version = CreateInputBuffer::VERSION;
            input.width = shape.width;
            input.height = shape.height;
            input.buffer_fmt = shape.format;
            self.call(nvenc.create_input_buffer, &mut input, "make a buffer")?;
            self.inputs.push(input.input_buffer);
            let mut output = CreateBitstreamBuffer::zeroed();
            output.version = CreateBitstreamBuffer::VERSION;
            self.call(nvenc.create_bitstream_buffer, &mut output, "make a buffer")?;
            self.outputs.push(output.bitstream_buffer);
        }
        Ok(())
    }

    /// The parameter sets (H.264, HEVC: Annex B) or the sequence header OBU (AV1).
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn headers(&self) -> Result<Vec<u8>, EncodeError> {
        let _entered = self.enter()?;
        let mut bytes = vec![0; MAX_HEADER as usize];
        let mut size = 0;
        let mut payload = SequenceParamPayload::zeroed();
        payload.version = SequenceParamPayload::VERSION;
        payload.in_buffer_size = MAX_HEADER;
        payload.sps_pps_buffer = bytes.as_mut_ptr().cast();
        payload.out_sps_pps_payload_size = &raw mut size;
        self.call(
            self.context.driver.nvenc.get_sequence_params,
            &mut payload,
            "give the parameter sets",
        )?;
        bytes.truncate(size as usize);
        Ok(bytes)
    }

    /// Copies `frame` into the input buffer of pair `pair` and submits it as frame `index`.
    ///
    /// The pair must not be in use: its output must have been read since it was last
    /// submitted.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Frame`] if the frame does not fit the buffer
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn submit(
        &self,
        pair: usize,
        shape: &Shape,
        frame: &InputFrame<'_>,
        index: u64,
        key: bool,
    ) -> Result<Submitted, EncodeError> {
        let _entered = self.enter()?;
        let mut params = Box::new(PicParams::zeroed());
        params.input_pitch = self.fill(self.inputs[pair], shape, frame)?;
        params.version = PicParams::VERSION;
        params.input_width = shape.width;
        params.input_height = shape.height;
        params.buffer_fmt = shape.format;
        params.picture_struct = PIC_STRUCT_FRAME;
        params.input_time_stamp = index;
        params.input_duration = 1;
        // Only a label; it stops counting after two years.
        params.frame_idx = u32::try_from(index).unwrap_or(u32::MAX);
        params.input_buffer = self.inputs[pair];
        params.output_bitstream = self.outputs[pair];
        if key {
            params.encode_pic_flags = PIC_FLAG_FORCEIDR | PIC_FLAG_OUTPUT_SPSPPS;
        }
        self.encode(&mut params)
    }

    /// Copies `frame` into input buffer `buffer` and returns the bytes between its rows.
    fn fill(
        &self,
        buffer: *mut c_void,
        shape: &Shape,
        frame: &InputFrame<'_>,
    ) -> Result<u32, EncodeError> {
        let nvenc = &self.context.driver.nvenc;
        let mut lock = LockInputBuffer::zeroed();
        lock.version = LockInputBuffer::VERSION;
        lock.input_buffer = buffer;
        self.call(nvenc.lock_input_buffer, &mut lock, "open an input buffer")?;
        let pitch = lock.pitch as usize;
        let luma = pitch * shape.height as usize;
        let chroma = pitch * shape.height.div_ceil(2) as usize;
        // SAFETY: while it is locked, the buffer is ours alone, at this address, and holds the
        // rows of Y and after them those of U/V, all `pitch` bytes apart (NV12, P010).
        let bytes =
            unsafe { slice::from_raw_parts_mut(lock.buffer_data_ptr.cast::<u8>(), luma + chroma) };
        let (luma, chroma) = bytes.split_at_mut(luma);
        let copied = frame.copy_semi_planar(luma, pitch, chroma, pitch);
        self.call_on(nvenc.unlock_input_buffer, buffer, "close an input buffer")?;
        copied.map(|()| lock.pitch)
    }

    /// Notes that no more pictures come: all those held are coded.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn finish(&self) -> Result<(), EncodeError> {
        let _entered = self.enter()?;
        let mut params = Box::new(PicParams::zeroed());
        params.version = PicParams::VERSION;
        params.encode_pic_flags = PIC_FLAG_EOS;
        self.encode(&mut params).map(|_| ())
    }

    fn encode(&self, params: &mut PicParams) -> Result<Submitted, EncodeError> {
        let encode = self
            .context
            .driver
            .nvenc
            .encode_picture
            .ok_or_else(missing)?;
        for _ in 0..BUSY_RETRIES {
            // SAFETY: the session is initialised, the parameters are of the version stated in
            // them, and the buffers in them are the session's or, at the end, none.
            match unsafe { encode(self.raw, params) } {
                SUCCESS => return Ok(Submitted::Coded),
                ERR_NEED_MORE_INPUT => return Ok(Submitted::Held),
                ERR_ENCODER_BUSY => switchy_thread::thread::sleep(BUSY_WAIT),
                status => self.check(status, "encode a picture")?,
            }
        }
        Err(EncodeError::Backend("the encoder stays busy".into()))
    }

    /// Reads the output buffer of pair `pair`, waiting for the device to fill it.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn read(&self, pair: usize) -> Result<Coded, EncodeError> {
        let _entered = self.enter()?;
        let nvenc = &self.context.driver.nvenc;
        let mut lock = Box::new(LockBitstream::zeroed());
        lock.version = LockBitstream::VERSION;
        lock.output_bitstream = self.outputs[pair];
        self.call(nvenc.lock_bitstream, &mut *lock, "open an output buffer")?;
        let size = lock.bitstream_size_in_bytes as usize;
        let data = if size == 0 || lock.bitstream_buffer_ptr.is_null() {
            Vec::new()
        } else {
            // SAFETY: while it is locked, the buffer holds this many bytes at this address.
            unsafe { slice::from_raw_parts(lock.bitstream_buffer_ptr.cast::<u8>(), size) }.to_vec()
        };
        self.call_on(
            nvenc.unlock_bitstream,
            self.outputs[pair],
            "close an output buffer",
        )?;
        Ok(Coded {
            data,
            index: lock.output_time_stamp,
            key: lock.picture_type == PIC_TYPE_IDR,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.raw.is_null() {
            return;
        }
        let _entered = self.enter();
        let nvenc = &self.context.driver.nvenc;
        let buffers = (self.inputs.iter().map(|&b| (nvenc.destroy_input_buffer, b)))
            .chain((self.outputs.iter()).map(|&b| (nvenc.destroy_bitstream_buffer, b)));
        for (destroy, buffer) in buffers {
            if let Err(error) = self.call_on(destroy, buffer, "free a buffer") {
                log::warn!("{error}");
            }
        }
        if let Some(destroy) = nvenc.destroy_encoder {
            // SAFETY: the session is open, its buffers are gone, and it is not used again.
            let status = unsafe { destroy(self.raw) };
            if status != SUCCESS {
                log::warn!("NVENC session not closed: {}", status_name(status));
            }
        }
    }
}
