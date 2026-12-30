//! Shared vocabulary of the `MoosicBox` audio pipeline (`moosicbox_audio_pipeline`).
//!
//! These types describe streams, formats, positions, graphs, measurements, and events
//! without any runtime or codec dependencies, so API and UI crates can depend on them
//! without pulling in the pipeline itself. See `spec/audio-pipeline/architecture.md`.
//!
//! # Main types
//!
//! * [`StreamSpec`], [`ChannelLayout`], [`ChannelMask`], [`SampleFormat`] - the shape of decoded audio
//! * [`Codec`], [`Container`], [`OutputFormat`], [`AudioCodecConfig`] - what an encode produces
//! * [`MediaPos`], [`Epoch`], [`TrackTag`] - positions in source time and seek generations
//! * [`Format`], [`PipelineDescription`] - the negotiated graph
//! * [`PipelineSnapshot`], [`NodeStats`], [`QueueStats`] - measurements
//! * [`PipelineEvent`] - observable events
//!
//! # Features
//!
//! * `serde` (default) - `Serialize`/`Deserialize` for every type
//!
//! The crate is `no_std`, with or without `serde`: it needs only `core` and `alloc`.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod codec;
pub mod event;
pub mod graph;
pub mod live;
pub mod signal_path;
pub mod spec;
pub mod stats;
pub mod time;

pub use codec::{
    AudioCodecConfig, Codec, Container, EncoderParams, OutputFormat, RateControl, SizeEstimate,
    TranscodeTier,
};
pub use event::{EventRecord, PipelineEvent};
pub use graph::{
    ByteFormat, CostUnit, EdgeDescription, EdgeId, ExecutorKind, Format, NodeDescriptor, NodeId,
    NodeKind, PacketFormat, PipelineDescription, PortKind, QueueDescription, QueueId,
    SegmentDescription, SegmentId,
};
pub use live::{
    ChannelLevel, LivePipeline, LivePipelineDetail, MonitorFrame, MonitorMessage, PipelineId,
};
pub use signal_path::{SignalPath, SignalQuality, SignalStage, SignalStageKind};
pub use spec::{ChannelLayout, ChannelMask, SampleFormat, StreamSpec};
pub use stats::{
    NodeSnapshot, NodeStats, PipelineSnapshot, PipelineState, QueueStats, SinkClockStats,
};
pub use time::{Epoch, MediaPos, TrackTag};

#[cfg(all(test, feature = "serde"))]
mod serde_tests {
    use std::{collections::BTreeMap, num::NonZeroU32};

    use pretty_assertions::assert_eq;
    use serde::{Serialize, de::DeserializeOwned};

    use super::*;

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
        let json = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, value, "{json}");
    }

    const fn spec() -> StreamSpec {
        StreamSpec::new(44_100, ChannelLayout::Surround5_1, SampleFormat::S24)
    }

    #[test]
    fn every_type_round_trips() {
        round_trip(&spec());
        round_trip(&ChannelLayout::Discrete(3));
        round_trip(&ChannelLayout::from_mask(ChannelMask::SURROUND_5_0));
        round_trip(&AudioCodecConfig::AudioSpecificConfig(vec![0x11, 0x90]));
        round_trip(&MediaPos::new(12_345, NonZeroU32::new(48_000).unwrap()));
        round_trip(&Epoch(7));
        round_trip(&TrackTag(9));
        let mut params = EncoderParams {
            rate_control: Some(RateControl::ConstantBitrate {
                bits_per_second: 320_000,
            }),
            compression_level: Some(5),
            extras: BTreeMap::new(),
        };
        params.extras.insert("reservoir".into(), "off".into());
        round_trip(&OutputFormat {
            codec: Codec::Mp3,
            container: Container::Mp3,
            params,
        });
        round_trip(&TranscodeTier::RangeAddressable);
        round_trip(&SizeEstimate {
            bytes: 1,
            exact: false,
        });

        let format = Format::Packets(PacketFormat {
            codec: Codec::Pcm(SampleFormat::S16),
            spec: spec(),
            frames_per_packet: None,
        });
        let mut description = PipelineDescription::default();
        description.nodes.insert(
            NodeId(0),
            NodeDescriptor::new(
                "decoder",
                NodeKind::Processor,
                Some(PortKind::Packets),
                Some(PortKind::Pcm),
            )
            .with_config("codec", "flac"),
        );
        description.edges.push(EdgeDescription {
            id: EdgeId(0),
            from: NodeId(0),
            to: NodeId(1),
            kind: PortKind::Packets,
            format: Some(format.clone()),
            queue: Some(QueueId(0)),
        });
        description.segments.push(SegmentDescription {
            id: SegmentId(0),
            executor: ExecutorKind::Thread,
            nodes: vec![NodeId(0)],
        });
        description.queues.insert(
            QueueId(0),
            QueueDescription {
                id: QueueId(0),
                unit: CostUnit::Bytes,
                capacity: 4096,
            },
        );
        round_trip(&description);

        let mut snapshot = PipelineSnapshot {
            state: PipelineState::Running,
            epoch: Epoch(1),
            nodes: BTreeMap::new(),
            queues: BTreeMap::new(),
            clock: Some(SinkClockStats {
                epoch: Epoch(1),
                track: Some(TrackTag(2)),
                played: Some(MediaPos::new(10, NonZeroU32::new(44_100).unwrap())),
                underruns: 0,
                latency_frames: 512,
                ended: false,
            }),
        };
        snapshot.nodes.insert(
            NodeId(0),
            NodeSnapshot {
                descriptor: description.nodes[&NodeId(0)].clone(),
                stats: NodeStats {
                    last_error: Some("bad packet".into()),
                    ..NodeStats::default()
                },
                bypassed: false,
            },
        );
        snapshot
            .queues
            .insert(QueueId(0), QueueStats::new(CostUnit::Frames, 88_200));
        round_trip(&snapshot);

        round_trip(&EventRecord {
            seq: 3,
            at_micros: 1_000,
            event: PipelineEvent::FormatChanged {
                edge: EdgeId(0),
                format,
            },
        });
    }

    #[test]
    fn live_pipelines_serialize() {
        let pipeline = LivePipeline {
            id: PipelineId(4),
            label: "playback: player 1".into(),
            started_at_millis: 1_700_000_000_000,
            snapshot: PipelineSnapshot {
                state: PipelineState::Running,
                epoch: Epoch(0),
                nodes: BTreeMap::new(),
                queues: BTreeMap::new(),
                clock: None,
            },
        };
        round_trip(&pipeline);
        let detail = LivePipelineDetail {
            pipeline,
            description: PipelineDescription::default(),
        };
        round_trip(&detail);
        let json = serde_json::to_value(&detail).unwrap();
        assert_eq!(json["ID"], 4, "{json}");
        assert_eq!(json["LABEL"], "playback: player 1");
        assert!(json["DESCRIPTION"]["NODES"].is_object(), "{json}");
        let frame = MonitorMessage::Monitor(MonitorFrame {
            track: Some(TrackTag(1)),
            pts: MediaPos::new(480, NonZeroU32::new(48_000).unwrap()),
            levels: vec![ChannelLevel {
                peak: 0.5,
                rms: 0.25,
            }],
            spectrum: vec![0.0, 0.5],
        });
        round_trip(&frame);
        let json = serde_json::to_value(&frame).unwrap();
        assert_eq!(json["type"], "MONITOR");
        assert_eq!(json["value"]["LEVELS"][0]["PEAK"], 0.5);
        round_trip(&MonitorMessage::Closed);
    }

    #[test]
    fn serde_uses_screaming_snake_case() {
        let json = serde_json::to_value(PipelineEvent::Lagged { missed: 2 }).unwrap();
        assert_eq!(json["type"], "LAGGED");
        let json = serde_json::to_value(ChannelLayout::Surround5_1).unwrap();
        assert_eq!(json, "SURROUND5_1");
        let json = serde_json::to_value(spec()).unwrap();
        assert!(json.get("SAMPLE_RATE").is_some(), "{json}");
    }

    #[test]
    fn zero_rate_positions_do_not_deserialize() {
        let result = serde_json::from_str::<MediaPos>(r#"{"FRAMES":1,"RATE":0}"#);
        assert!(result.is_err());
    }
}
