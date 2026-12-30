//! Letting a part of the sound through.

use moosicbox_audio_pipeline::{
    Data, Emitter, ErrorKind, FormatInfo, Negotiated, PipelineError, Processor, Result,
    models::{NodeDescriptor, PortKind},
    segment::processor_descriptor,
};

/// Lets a part of the sound through, counted in samples.
pub struct Cut {
    skip: usize,
    take: usize,
}

impl Cut {
    pub const fn new(skip: usize, take: usize) -> Self {
        Self { skip, take }
    }
}

impl Processor for Cut {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("cut", PortKind::Pcm, PortKind::Pcm)
            .with_config("skip", &self.skip)
            .with_config("take", &self.take)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(mut block) = data else {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                "only sound can be cut",
            ));
        };
        let skip = self.skip.min(block.frames());
        self.skip -= skip;
        block.trim_start(skip);
        block.truncate(self.take);
        self.take -= block.frames();
        if block.is_empty() {
            return Ok(());
        }
        out.emit(Data::Pcm(block))
    }
}
