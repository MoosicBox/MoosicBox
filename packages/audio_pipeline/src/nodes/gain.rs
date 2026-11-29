//! Volume.

use moosicbox_audio_pipeline_models::{NodeDescriptor, PortKind};

use crate::{
    error::Result,
    item::{Data, FormatInfo},
    node::{Negotiated, Processor, pcm_spec},
    param::{ParamHandle, ParamSmoother, ParamSpec},
    segment::{Emitter, processor_descriptor},
};

/// The `volume` parameter: a linear gain from 0 (mute) to 4 (+12 dB).
pub const VOLUME: ParamSpec = ParamSpec {
    name: "volume",
    default: 1.0,
    min: 0.0,
    max: 4.0,
};

/// How long a volume change takes to ramp in, in milliseconds.
pub const RAMP_MILLIS: u32 = 10;

/// Scales every sample by the `volume` parameter. Changes ramp in linearly over
/// [`RAMP_MILLIS`] so they never click. At unity gain the audio passes untouched.
pub struct Gain {
    smoother: ParamSmoother,
    ramp: Vec<f32>,
}

impl Default for Gain {
    fn default() -> Self {
        Self::new()
    }
}

impl Gain {
    /// A gain at unity.
    #[must_use]
    pub fn new() -> Self {
        Self::with_handle(ParamHandle::new(VOLUME))
    }

    /// A gain following an existing `volume` handle (for example one shared by every
    /// output of a zone).
    #[must_use]
    pub fn with_handle(handle: ParamHandle) -> Self {
        Self {
            smoother: ParamSmoother::new(handle, 0),
            ramp: vec![],
        }
    }

    /// The handle that sets the volume.
    #[must_use]
    pub fn volume(&self) -> ParamHandle {
        self.smoother.handle().clone()
    }
}

impl Processor for Gain {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("gain", PortKind::Pcm, PortKind::Pcm)
            .with_config("volume", &self.smoother.handle().get())
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        self.smoother
            .set_ramp_frames(spec.sample_rate / 1000 * RAMP_MILLIS);
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(mut block) = data else {
            return out.emit(data);
        };
        self.smoother.update();
        if self.smoother.is_settled() {
            let gain = self.smoother.value();
            #[allow(clippy::float_cmp)] // exact unity is the documented fast path
            if gain != 1.0 {
                for sample in block.samples_mut() {
                    *sample *= gain;
                }
            }
        } else {
            self.ramp.clear();
            self.ramp
                .extend((0..block.frames()).map(|_| self.smoother.next()));
            for plane in block.planes_mut() {
                for (sample, gain) in plane.iter_mut().zip(&self.ramp) {
                    *sample *= gain;
                }
            }
        }
        out.emit(Data::Pcm(block))
    }
}
