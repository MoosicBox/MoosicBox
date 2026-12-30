#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Backend selection, and decoders and encoders as nodes.

mod common;

use std::sync::Arc;

use common::{
    CORRUPT, Toy, at, coded, converters, counting, is_format, luma, settings, stream, times,
};
use moosicbox_video_pipeline::{
    BackendPreference, Chain, CodecRegistry, Data, EncodedVideoPacket, ErrorKind, ErrorPolicy,
    Format, PortKind, Pull, SelectError, StreamEvent,
    models::{
        CodecConfig, EncoderSettings, InvalidSettings, PixelFormat, Rational, Unsupported,
        VideoCodec,
    },
    nodes::{CaptureSink, DecodeNode, EncodeNode, MemorySource, NullSink, segment_starts},
};
use pretty_assertions::assert_eq;

fn encoders(toys: impl IntoIterator<Item = Toy>) -> CodecRegistry {
    let mut registry = CodecRegistry::new();
    for toy in toys {
        registry.register_encoder(toy);
    }
    registry
}

fn toy_registry() -> Arc<CodecRegistry> {
    let mut registry = encoders([Toy::encoder("soft", PixelFormat::Yuv420p)]);
    registry.register_decoder(Toy::decoder("toy"));
    Arc::new(registry)
}

#[test]
fn preference_orders_the_backends() {
    let registry = encoders([
        Toy::encoder("a", PixelFormat::Yuv420p),
        Toy::encoder("b", PixelFormat::Yuv420p),
        Toy::encoder("c", PixelFormat::Yuv420p),
    ]);
    let settings = settings(PixelFormat::Yuv420p, 16, 16);
    let chosen = |preference| {
        let selected = registry.open_encoder(&settings, &preference).unwrap();
        assert_eq!(selected.codec.config().bytes(), selected.backend.as_bytes());
        (selected.backend, selected.rejected)
    };
    assert_eq!(chosen(BackendPreference::any()), ("a".into(), vec![]));
    assert_eq!(
        chosen(BackendPreference::first(["c"])),
        ("c".into(), vec![])
    );
    assert_eq!(chosen(BackendPreference::only(["b"])), ("b".into(), vec![]));
    assert_eq!(
        chosen(BackendPreference::first(["gone", "b"])),
        (
            "b".into(),
            vec![(
                "gone".into(),
                Unsupported::Unavailable("not registered".into())
            )]
        )
    );
}

#[test]
fn selection_falls_back_and_says_why() {
    let mut small = Toy::encoder("small", PixelFormat::Yuv420p);
    small.capabilities.max_width = 8;
    let registry = encoders([
        Toy::encoder("hardware", PixelFormat::Yuv420p).missing("libfast.so.1 is not installed"),
        Toy::encoder("ten-bit", PixelFormat::Yuv420p10),
        small,
        Toy::encoder("busy", PixelFormat::Yuv420p).broken(),
        Toy::encoder("soft", PixelFormat::Yuv420p),
    ]);
    let settings = settings(PixelFormat::Yuv420p, 16, 16);
    let selected = registry
        .open_encoder(&settings, &BackendPreference::any())
        .unwrap();
    assert_eq!(selected.backend, "soft");
    let reasons = vec![
        (
            "hardware".to_string(),
            Unsupported::Unavailable("libfast.so.1 is not installed".into()),
        ),
        (
            "ten-bit".to_string(),
            Unsupported::PixelFormat(PixelFormat::Yuv420p),
        ),
        (
            "small".to_string(),
            Unsupported::Size {
                width: 16,
                height: 16,
                max_width: 8,
                max_height: 1_080,
            },
        ),
        (
            "busy".to_string(),
            Unsupported::Unavailable("device error: out of sessions".into()),
        ),
    ];
    assert_eq!(selected.rejected, reasons);

    let none = BackendPreference::only(["hardware", "ten-bit", "small", "busy"]);
    let error = registry.open_encoder(&settings, &none).unwrap_err();
    assert_eq!(
        error,
        SelectError::NoBackend {
            codec: VideoCodec::H264,
            rejected: reasons
        }
    );
    assert_eq!(
        error.to_string(),
        "no backend for h264: hardware unavailable: libfast.so.1 is not installed; \
         ten-bit does not handle Yuv420p frames; small 16x16 is larger than its 8x1080; \
         busy unavailable: device error: out of sessions"
    );
}

#[test]
fn contradictory_requests_try_no_backend() {
    let toy = Toy::encoder("soft", PixelFormat::Yuv420p);
    let opened = toy.opened.clone();
    let mut registry = encoders([toy]);
    registry.register_decoder(Toy::decoder("toy"));
    let invalid = EncoderSettings {
        codec: VideoCodec::Mpeg2,
        ..settings(PixelFormat::Yuv420p, 16, 16)
    };
    assert_eq!(
        registry
            .open_encoder(&invalid, &BackendPreference::any())
            .unwrap_err(),
        SelectError::InvalidSettings(InvalidSettings::NotADeliveryCodec(VideoCodec::Mpeg2))
    );
    assert_eq!(*opened.lock().unwrap(), 0);

    let mismatched = stream().with_config(CodecConfig::Avc(vec![]));
    assert!(matches!(
        registry.open_decoder(&mismatched, &BackendPreference::any()),
        Err(SelectError::MismatchedConfig { .. })
    ));
    assert_eq!(
        CodecRegistry::new()
            .open_decoder(&stream(), &BackendPreference::any())
            .unwrap_err()
            .to_string(),
        "no backend for mpeg2: none to try"
    );
}

#[test]
fn registering_a_name_again_replaces_the_backend() {
    let mut registry = encoders([
        Toy::encoder("a", PixelFormat::Yuv420p).broken(),
        Toy::encoder("b", PixelFormat::Yuv420p),
    ]);
    registry.register_encoder(Toy::encoder("a", PixelFormat::Nv12));
    let capabilities = registry.encoder_capabilities();
    assert_eq!(capabilities.len(), 2);
    assert!(capabilities[0].pixel_formats.contains(&PixelFormat::Nv12));
}

#[test]
fn decoding_and_encoding_delays_lose_nothing() {
    let registry = toy_registry();
    let mut chain = Chain::new(MemorySource::new(stream().into(), coded(30, 10)).unwrap());
    let decode = chain.push(DecodeNode::new(
        Arc::clone(&registry),
        BackendPreference::any(),
    ));
    chain.push(
        EncodeNode::new(
            registry,
            settings(PixelFormat::Yuv420p, 16, 16),
            BackendPreference::any(),
        )
        // A third of a second at 25 frames a second: 8 1/3 frames.
        .with_forced_keyframes(segment_starts(Rational::new(1, 3).unwrap())),
    );
    let (sink, captured) = CaptureSink::new(PortKind::Packets);
    let summary = chain.into_segment(sink).unwrap().run_to_end().unwrap();

    let data = captured.data();
    assert_eq!(times(&data), (0..30).collect::<Vec<_>>());
    assert_eq!(
        data.iter().map(luma).collect::<Vec<_>>(),
        (0..30).collect::<Vec<_>>()
    );
    let keys: Vec<_> = data
        .iter()
        .filter(|data| matches!(data, Data::Packet(packet) if packet.keyframe))
        .map(|data| data.pts().ticks())
        .collect();
    assert_eq!(keys, [0, 9, 17, 25]);
    let events = captured.events();
    assert_eq!(events.len(), 2, "{events:?}");
    let StreamEvent::Format(Format::Packets(stream)) = &events[0] else {
        panic!("{events:?}");
    };
    assert_eq!(stream.config, Some(CodecConfig::Avc(b"soft".to_vec())));
    assert_eq!(summary.nodes[&decode].stats.items_out, 30);
}

#[test]
fn a_seek_resets_the_decoder_and_starts_a_new_encoder() {
    let encoder = Toy::encoder("soft", PixelFormat::Yuv420p);
    let opened = encoder.opened.clone();
    let mut registry = encoders([encoder]);
    registry.register_decoder(Toy::decoder("toy"));
    let registry = Arc::new(registry);
    let mut chain = Chain::new(MemorySource::new(stream().into(), coded(30, 10)).unwrap());
    chain.push(
        DecodeNode::new(Arc::clone(&registry), BackendPreference::any())
            .with_error_policy(ErrorPolicy::Fail),
    );
    chain.push(EncodeNode::new(
        registry,
        settings(PixelFormat::Yuv420p, 16, 16),
        BackendPreference::any(),
    ));
    let (sink, captured) = CaptureSink::new(PortKind::Packets);
    let mut segment = chain.into_segment(sink).unwrap();
    segment.start().unwrap();
    // Nothing was encoded yet, so the encoder is as good as new.
    segment.seek(at(3)).unwrap();
    assert_eq!(*opened.lock().unwrap(), 1);
    for _ in 0..6 {
        segment.step().unwrap();
    }
    assert_eq!(segment.seek(at(27)).unwrap(), at(20), "a keyframe");
    assert_eq!(*opened.lock().unwrap(), 2);
    segment.run_to_end().unwrap();
    // Sought after the end as well: both codecs were flushed.
    segment.seek(at(29)).unwrap();
    segment.run_to_end().unwrap();

    let data = captured.data();
    let by_epoch = |epoch| {
        let of_epoch: Vec<_> = data
            .iter()
            .filter(|data| data.epoch().0 == epoch)
            .cloned()
            .collect();
        assert!(
            matches!(&of_epoch[0], Data::Packet(packet) if packet.keyframe),
            "each run starts with a keyframe"
        );
        times(&of_epoch)
    };
    assert_eq!(by_epoch(1), [0, 1]);
    assert_eq!(by_epoch(2), (20..30).collect::<Vec<_>>());
    assert_eq!(by_epoch(3), (20..30).collect::<Vec<_>>());
    assert_eq!(
        captured.events().iter().filter(|e| is_format(e)).count(),
        1,
        "the same encoder settings give the same format"
    );
}

#[test]
fn a_decoder_announces_the_frames_it_finds() {
    let packets = [98, 99, 100, 101]
        .map(|n| EncodedVideoPacket::new(vec![n], at(i64::from(n))).with_keyframe(true));
    let mut chain = Chain::new(MemorySource::new(stream().into(), packets).unwrap());
    chain.push(DecodeNode::new(toy_registry(), BackendPreference::any()));
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let widths: Vec<_> = captured
        .events()
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Format(Format::Frames(stream)) => Some(stream.frame.width.get()),
            _ => None,
        })
        .collect();
    assert_eq!(widths, [16, 32]);
    assert_eq!(times(&captured.data()), [98, 99, 100, 101]);
}

fn with_corruption(corrupt: std::ops::Range<usize>) -> MemorySource {
    let mut packets = coded(30, 1);
    for packet in &mut packets[corrupt] {
        packet.data = vec![CORRUPT].into();
    }
    MemorySource::new(stream().into(), packets).unwrap()
}

#[test]
fn corrupt_packets_are_skipped_up_to_a_limit() {
    let run = |corrupt, policy| {
        let mut chain = Chain::new(with_corruption(corrupt));
        let decode = chain.push(
            DecodeNode::new(toy_registry(), BackendPreference::any()).with_error_policy(policy),
        );
        let mut segment = chain.into_segment(NullSink::new(PortKind::Frames)).unwrap();
        let result = segment.run_to_end().map(|_| ());
        (result, segment.snapshot()[&decode].stats.clone())
    };
    let policy = ErrorPolicy::SkipPacket { max_consecutive: 3 };
    let (result, stats) = run(5..8, policy);
    result.unwrap();
    assert_eq!((stats.recovered_errors, stats.items_out), (3, 27));

    let (result, stats) = run(5..9, policy);
    assert_eq!(result.unwrap_err().kind, ErrorKind::Decode);
    assert_eq!(stats.recovered_errors, 3);

    let (result, _) = run(5..6, ErrorPolicy::Fail);
    assert_eq!(result.unwrap_err().kind, ErrorKind::Decode);
}

#[test]
fn an_encoder_gets_frames_in_its_size_and_layout() {
    let registry = Arc::new(encoders([
        Toy::encoder("deep", PixelFormat::P010),
        Toy::encoder("hardware", PixelFormat::Nv12),
    ]));
    let mut chain = Chain::new(counting(10)).with_converters(converters());
    let encode = chain.push(EncodeNode::new(
        registry,
        settings(PixelFormat::Yuv420p, 8, 4),
        BackendPreference::any(),
    ));
    let (sink, captured) = CaptureSink::new(PortKind::Packets);
    let summary = chain.into_segment(sink).unwrap().run_to_end().unwrap();
    assert_eq!(captured.data().len(), 10);
    let Some(Format::Packets(stream)) = &summary.nodes[&encode].output else {
        panic!("packets");
    };
    assert_eq!(stream.frame.format, PixelFormat::Nv12);
    assert_eq!(
        (stream.frame.width.get(), stream.frame.height.get()),
        (8, 4)
    );
    // Square became 2:1, so each pixel is half as wide as it is tall.
    assert_eq!(stream.frame.sample_aspect, Rational::new(1, 2).unwrap());
}

#[test]
fn a_node_without_a_backend_fails_with_every_reason() {
    let registry = Arc::new(encoders([
        Toy::encoder("hardware", PixelFormat::Nv12).missing("no device")
    ]));
    let mut chain = Chain::new(counting(10));
    let encode = chain.push(EncodeNode::new(
        registry,
        settings(PixelFormat::Yuv420p, 16, 16),
        BackendPreference::any(),
    ));
    let mut segment = chain
        .into_segment(NullSink::new(PortKind::Packets))
        .unwrap();
    let error = segment.step().unwrap_err();
    assert_eq!(
        (error.kind, error.node),
        (ErrorKind::Unsupported, Some(encode))
    );
    assert!(
        error.message.contains("hardware unavailable: no device"),
        "{error}"
    );
    let source = std::error::Error::source(&error).unwrap();
    assert!(source.downcast_ref::<SelectError>().is_some());
    assert_eq!(segment.step().unwrap(), Pull::End);
}
