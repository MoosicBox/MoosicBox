//! One coding run of the crate, for 8 or 10-bit samples.

use moosicbox_video_encoder::EncodeError;
use rav1e::prelude::{Config, Context, EncoderStatus, FrameType, Pixel};

/// A coded temporal unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// Its OBUs, a temporal delimiter first.
    pub data: Vec<u8>,
    /// The frame it shows, counted from the start of the run.
    pub index: u64,
    /// Whether decoding can start here.
    pub key: bool,
}

/// A coding run: a stream of its own that begins with a key frame.
pub trait Coder: Send {
    /// Encodes the next frame, given as unpadded planes, and appends the units that are ready.
    fn push(&mut self, planes: &[Vec<u8>; 3], out: &mut Vec<Unit>) -> Result<(), EncodeError>;

    /// Ends the run and appends the units still held back.
    fn finish(&mut self, out: &mut Vec<Unit>) -> Result<(), EncodeError>;
}

/// Starts a run.
///
/// # Errors
///
/// * [`EncodeError::Backend`] if the crate refuses the configuration
pub fn start(config: &Config, bit_depth: u8) -> Result<Box<dyn Coder>, EncodeError> {
    let refused = |error| EncodeError::Backend(format!("{error}"));
    Ok(if bit_depth > 8 {
        Box::new(config.new_context::<u16>().map_err(refused)?)
    } else {
        Box::new(config.new_context::<u8>().map_err(refused)?)
    })
}

/// Collects the units that are ready.
fn drain<T: Pixel>(context: &mut Context<T>, out: &mut Vec<Unit>) -> Result<(), EncodeError> {
    loop {
        match context.receive_packet() {
            Ok(packet) => out.push(Unit {
                data: packet.data,
                index: packet.input_frameno,
                key: packet.frame_type == FrameType::KEY,
            }),
            Err(EncoderStatus::Encoded) => {}
            Err(EncoderStatus::NeedMoreData | EncoderStatus::LimitReached) => return Ok(()),
            Err(status) => return Err(EncodeError::Backend(status.to_string())),
        }
    }
}

impl<T: Pixel> Coder for Context<T> {
    fn push(&mut self, planes: &[Vec<u8>; 3], out: &mut Vec<Unit>) -> Result<(), EncodeError> {
        let mut frame = self.new_frame();
        for (target, source) in frame.planes.iter_mut().zip(planes) {
            let sample = size_of::<T>();
            let row = (target.cfg.width) * sample;
            target.copy_from_raw_u8(source, row, sample);
        }
        self.send_frame(frame)
            .map_err(|status| EncodeError::Backend(status.to_string()))?;
        drain(self, out)
    }

    fn finish(&mut self, out: &mut Vec<Unit>) -> Result<(), EncodeError> {
        self.flush();
        drain(self, out)
    }
}
