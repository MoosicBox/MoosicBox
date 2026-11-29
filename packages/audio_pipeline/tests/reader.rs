#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(not(feature = "simulator"))]
//! A segment reading the previous segment's bytes through a `BlockingByteReader`
//! (spec/audio-pipeline Phase 5).

use std::io::{Read, Seek, SeekFrom};

use bytes::Bytes;
use moosicbox_audio_pipeline::{
    BlockingByteReader, ByteChunk, Data, Emitter, FormatInfo, PipelineBuilder, PipelineOptions,
    Pull, Result, SeekTarget, Source, SourceCaps,
    models::{ByteFormat, Epoch, Format, MediaPos, NodeDescriptor, PipelineState, PortKind},
    nodes::{CaptureSink, MemoryByteSource},
    segment::source_descriptor,
};
use pretty_assertions::assert_eq;

/// Re-emits what it reads, 7 bytes at a time; seeks by byte through its reader.
struct Echo {
    reader: BlockingByteReader,
    position: u64,
}

impl Source for Echo {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("echo", PortKind::Bytes)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Bytes(ByteFormat::default())))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        let mut buf = [0u8; 7];
        let n = self.reader.read(&mut buf)?;
        if n == 0 {
            return Ok(Pull::End);
        }
        out.emit(Data::Bytes(ByteChunk {
            data: Bytes::copy_from_slice(&buf[..n]),
            offset: self.position,
            epoch: Epoch::INITIAL,
        }))?;
        self.position += n as u64;
        Ok(Pull::More)
    }

    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        let SeekTarget::Byte(offset) = to else {
            return Err(moosicbox_audio_pipeline::PipelineError::new(
                moosicbox_audio_pipeline::ErrorKind::Unsupported,
                "bytes only",
            ));
        };
        self.position = self.reader.seek(SeekFrom::Start(offset))?;
        Ok(MediaPos::new(self.position, std::num::NonZeroU32::MIN))
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: true,
            ..SourceCaps::default()
        }
    }
}

fn data() -> Bytes {
    Bytes::from((0..=255u8).cycle().take(5_000).collect::<Vec<_>>())
}

#[test]
fn a_reader_segment_reads_every_byte_from_upstream() {
    let mut builder = PipelineBuilder::new(
        MemoryByteSource::new(data(), ByteFormat::default()).with_chunk_len(100),
    );
    builder.reader(512, |reader| Echo {
        reader,
        position: 0,
    });
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    let handle = builder.start(sink).unwrap();
    handle.blocking().finished().unwrap();
    handle.blocking().wait_exited();
    assert_eq!(captured.take_bytes(), data().to_vec());
    let description = handle.describe();
    assert_eq!(description.segments.len(), 2);
    assert!(description.edges.iter().any(|edge| edge.queue.is_some()));
}

#[test]
fn seeks_route_to_the_reader_and_restart_the_byte_source() {
    let mut builder = PipelineBuilder::new(
        MemoryByteSource::new(data(), ByteFormat::default()).with_chunk_len(100),
    )
    .with_options(PipelineOptions {
        start_paused: true,
        linger: true,
        ..PipelineOptions::default()
    });
    builder.reader(512, |reader| Echo {
        reader,
        position: 0,
    });
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    let handle = builder.start(sink).unwrap();

    // Far backward after reading ahead, then play out.
    std::thread::sleep(std::time::Duration::from_millis(20));
    handle.blocking().seek_to(SeekTarget::Byte(4_000)).unwrap();
    handle.resume();
    handle.blocking().finished().unwrap();
    assert_eq!(captured.take_bytes(), data()[4_000..].to_vec());

    // After the end: seek back to the start (the byte source lingered for its reader).
    handle.blocking().seek_to(SeekTarget::Byte(10)).unwrap();
    handle.blocking().finished().unwrap();
    assert_eq!(captured.take_bytes(), data()[10..].to_vec());
    assert_eq!(handle.state(), PipelineState::Finished);
    handle.blocking().stop();
}
