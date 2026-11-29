//! Ogg Opus.

use std::io::Write;

use shared_buffer::SharedBuffer;

use super::{
    ByteOut, ChannelLayout, Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
    PortKind, Processor, Result, StreamEvent, bitrate, byte_format, encode_error, pcm_spec,
    processor_descriptor, require,
};
use crate::opus_stream::{OpusEncodeBackend, OpusEncodeConfig, OpusStreamEncoder};

/// A writer the encoder owns while this node drains it.
mod shared_buffer {
    use std::sync::{Arc, Mutex, PoisonError};

    #[derive(Clone, Default)]
    pub struct SharedBuffer(pub Arc<Mutex<Vec<u8>>>);

    impl SharedBuffer {
        pub fn take(&self) -> Vec<u8> {
            std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    impl std::io::Write for SharedBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}

const RATES: &[u32] = &[8_000, 12_000, 16_000, 24_000, 48_000];
const LAYOUTS: &[ChannelLayout] = &[ChannelLayout::Mono, ChannelLayout::Stereo];

/// Ogg Opus (libopus, or the native encoder), ending with a proper end-of-stream page
/// (K25).
pub struct OpusEncoder {
    format: OutputFormat,
    encoder: Option<OpusStreamEncoder<SharedBuffer>>,
    buffer: SharedBuffer,
    pcm: Vec<f32>,
    output: ByteOut,
}

impl OpusEncoder {
    pub fn new(format: OutputFormat) -> Self {
        Self {
            format,
            encoder: None,
            buffer: SharedBuffer::default(),
            pcm: Vec::new(),
            output: ByteOut::starting_at(0, 0),
        }
    }

    fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        let bytes = self.buffer.take();
        self.output.emit(out, bytes)
    }
}

impl Processor for OpusEncoder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("opus_encoder", PortKind::Pcm, PortKind::Bytes)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        if let Some(constraint) = require(&spec, Some(RATES), Some(LAYOUTS)) {
            return Ok(Negotiated::Requires(constraint));
        }
        let backend = match self.format.params.extras.get("backend").map(String::as_str) {
            Some("native") => OpusEncodeBackend::Native,
            Some("libopus") => OpusEncodeBackend::Libopus,
            // The C encoder when it is built in, otherwise the native one.
            _ if cfg!(feature = "opus") => OpusEncodeBackend::Libopus,
            _ => OpusEncodeBackend::Native,
        };
        let config = OpusEncodeConfig {
            backend,
            sample_rate: spec.sample_rate,
            channels: u8::try_from(spec.channels.count()).unwrap_or(2),
            bitrate: bitrate(&self.format).unwrap_or(128_000),
            frame_size: spec.sample_rate as usize / 50,
            ..OpusEncodeConfig::default()
        };
        let encoder = OpusStreamEncoder::new(self.buffer.clone(), config)
            .map_err(|e| encode_error(format!("Opus: {e}")))?;
        self.encoder = Some(encoder);
        Ok(Negotiated::Output(byte_format(&self.format)))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return Err(encode_error("an encoder takes decoded audio"));
        };
        let encoder = self
            .encoder
            .as_mut()
            .ok_or_else(|| encode_error("the Opus encoder was not configured"))?;
        self.pcm.resize(block.frames() * block.channels(), 0.0);
        block.write_interleaved(&mut self.pcm);
        encoder
            .write(&self.pcm)
            .map_err(|e| encode_error(format!("Opus: {e}")))?;
        self.drain(out)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::EndOfStream)
            && let Some(encoder) = &mut self.encoder
        {
            if let Some(mut writer) = encoder
                .finish()
                .map_err(|e| encode_error(format!("Opus: {e}")))?
            {
                writer
                    .flush()
                    .map_err(|e| encode_error(format!("Opus: {e}")))?;
            }
            self.drain(out)?;
        }
        out.emit_event(event.clone())
    }
}
