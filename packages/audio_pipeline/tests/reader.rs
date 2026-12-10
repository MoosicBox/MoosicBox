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

/// Reads like symphonia's `MediaSourceStream`: an `Interrupted` read is retried.
struct Retrying {
    reader: BlockingByteReader,
}

impl Source for Retrying {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("retrying", PortKind::Bytes)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Bytes(ByteFormat::default())))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        let mut buf = [0u8; 64];
        let n = loop {
            match self.reader.read(&mut buf) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                other => break other?,
            }
        };
        if n == 0 {
            return Ok(Pull::End);
        }
        out.emit(Data::Bytes(ByteChunk {
            data: Bytes::copy_from_slice(&buf[..n]),
            offset: 0,
            epoch: Epoch::INITIAL,
        }))?;
        Ok(Pull::More)
    }
}

/// Sends one chunk, then nothing more (and never ends).
struct Stalling {
    sent: bool,
}

impl Source for Stalling {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("stalling", PortKind::Bytes)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Bytes(ByteFormat::default())))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if !self.sent {
            self.sent = true;
            out.emit(Data::Bytes(ByteChunk {
                data: Bytes::from_static(&[1; 10]),
                offset: 0,
                epoch: Epoch::INITIAL,
            }))?;
        } else {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(Pull::More)
    }
}

#[test]
fn stopping_a_pipeline_releases_a_reader_that_retries_interrupted_reads() {
    // The reader is waiting for more bytes when the pipeline stops: the stop must end its
    // read, not leave it retrying forever.
    let mut builder = PipelineBuilder::new(Stalling { sent: false });
    builder.reader(100, |reader| Retrying { reader });
    let handle = builder.start(CaptureSink::new(PortKind::Bytes).0).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    let (done, stopped) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        handle.blocking().stop();
        done.send(()).unwrap();
    });
    stopped
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the pipeline never stopped: its reader kept retrying");
}

/// Fails once its reader has started reading.
struct FailingOnceRead {
    reading: std::sync::mpsc::Receiver<()>,
}

impl Source for FailingOnceRead {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("failing", PortKind::Bytes)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Bytes(ByteFormat::default())))
    }

    fn pull(&mut self, _out: &mut Emitter<'_>) -> Result<Pull> {
        self.reading.recv().ok();
        Err(moosicbox_audio_pipeline::PipelineError::new(
            moosicbox_audio_pipeline::ErrorKind::Io,
            "connection reset",
        ))
    }
}

/// Reads like symphonia's probe: a failed read is taken for the end of the stream, and
/// the stream is refused as unrecognized.
struct Probing {
    reader: BlockingByteReader,
    reading: std::sync::mpsc::Sender<()>,
}

impl Source for Probing {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("probing", PortKind::Packets)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        self.reading.send(()).ok();
        let mut buf = [0u8; 64];
        while let Ok(n) = self.reader.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
        Err(moosicbox_audio_pipeline::PipelineError::new(
            moosicbox_audio_pipeline::ErrorKind::Unsupported,
            "no suitable format reader found",
        ))
    }

    fn pull(&mut self, _out: &mut Emitter<'_>) -> Result<Pull> {
        Ok(Pull::End)
    }
}

#[test]
fn a_failure_is_reported_rather_than_the_failures_it_causes_downstream() {
    // The reader fails because the bytes it was reading failed: the pipeline reports why
    // the bytes failed, not that the reader then failed.
    let (reading, read) = std::sync::mpsc::channel();
    let mut builder = PipelineBuilder::new(FailingOnceRead { reading: read });
    builder.reader(100, |reader| Probing { reader, reading });
    let handle = builder
        .start(CaptureSink::new(PortKind::Packets).0)
        .unwrap();
    // Once every node has failed, however long the failures took to arrive
    handle.blocking().wait_exited();
    let error = handle.blocking().finished().unwrap_err();
    handle.blocking().stop();
    assert_eq!(
        error.kind,
        moosicbox_audio_pipeline::ErrorKind::Io,
        "{error}"
    );
    assert!(error.to_string().contains("connection reset"), "{error}");
}
