#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(not(feature = "simulator"))]
//! The byte stream sink: a pipeline's bytes to async code with backpressure, and with the
//! pipeline's error at the end of a failed run (spec/audio-pipeline Phase 7).

use std::time::Duration;

use bytes::Bytes;
use moosicbox_audio_pipeline::{
    ByteChunk, Data, Emitter, ErrorKind, FormatInfo, PipelineBuilder, PipelineError, Pull, Result,
    Source,
    models::{ByteFormat, Epoch, Format, NodeDescriptor, PortKind},
    nodes::{MemoryByteSource, byte_stream},
    segment::source_descriptor,
};

fn data(len: usize) -> Bytes {
    (0..len).map(|i| (i % 251) as u8).collect::<Vec<_>>().into()
}

/// Emits 100-byte chunks; fails (or stalls) after `limit` bytes.
struct Faulty {
    limit: u64,
    position: u64,
    stall: bool,
}

impl Source for Faulty {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("faulty", PortKind::Bytes)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(FormatInfo::new(Format::Bytes(ByteFormat::default())))
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if self.position >= self.limit {
            if self.stall {
                // Endless data: only a stop ends this source.
                self.limit += 100;
            } else {
                return Err(PipelineError::new(ErrorKind::Io, "disk on fire"));
            }
        }
        out.emit(Data::Bytes(ByteChunk {
            data: Bytes::from(vec![7u8; 100]),
            offset: self.position,
            epoch: Epoch::INITIAL,
        }))?;
        self.position += 100;
        Ok(Pull::More)
    }
}

fn runtime() -> switchy_async::runtime::Runtime {
    switchy_async::runtime::Builder::new()
        .flavor(switchy_async::RuntimeFlavor::MultiThread)
        .build()
        .unwrap()
}

#[test]
fn every_byte_arrives_in_order_with_backpressure() {
    runtime().block_on(async {
        let expected = data(1_000_000);
        let (sink, stream) = byte_stream(4_096);
        let builder = PipelineBuilder::new(
            MemoryByteSource::new(expected.clone(), ByteFormat::default()).with_chunk_len(1_000),
        );
        let handle = builder.start(sink).unwrap();
        let mut stream = stream.with_handle(handle.clone());
        let mut received = vec![];
        while let Some(chunk) = stream.next().await {
            received.extend_from_slice(&chunk.unwrap());
            // A slow consumer: the producer must wait rather than buffer everything.
            if received.len() % 100_000 < 1_000 {
                switchy_async::time::sleep(Duration::from_millis(1)).await;
            }
        }
        assert!(received == expected);
        let stats = stream.stats();
        // Bounded: never more than the capacity plus the one chunk let in when it had room.
        assert!(stats.high_watermark <= 4_096 + 1_000, "{stats:?}");
        assert!(
            stats.producer_waits > 0,
            "the producer never waited: {stats:?}"
        );
        handle.finished().await.unwrap();
    });
}

#[test]
fn a_failure_ends_the_stream_with_the_pipelines_error() {
    runtime().block_on(async {
        let (sink, stream) = byte_stream(1_000_000);
        let source = Faulty {
            limit: 5_000,
            position: 0,
            stall: false,
        };
        let handle = PipelineBuilder::new(source).start(sink).unwrap();
        let mut stream = stream.with_handle(handle);
        let mut last = None;
        while let Some(item) = stream.next().await {
            last = Some(item);
        }
        let error = last.unwrap().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Io, "{error}");
        assert!(error.to_string().contains("disk on fire"), "{error}");
    });
}

#[test]
fn dropping_the_stream_stops_the_pipeline() {
    runtime().block_on(async {
        let (sink, stream) = byte_stream(1_000);
        let source = Faulty {
            limit: 0,
            position: 0,
            stall: true,
        };
        let handle = PipelineBuilder::new(source).start(sink).unwrap();
        let mut stream = stream.with_handle(handle.clone());
        assert!(stream.next().await.unwrap().is_ok());
        drop(stream);
        let outcome = switchy_async::time::timeout(Duration::from_secs(10), handle.finished())
            .await
            .expect("the pipeline kept running after its consumer left");
        assert!(outcome.is_err());
        handle.stop().await;
    });
}
