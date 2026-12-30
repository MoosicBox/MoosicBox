//! Tracks and fragments for the tests.
#![allow(dead_code)] // each test binary uses a part of it

use std::num::NonZeroU32;

use bytes::Bytes;
use moosicbox_mp4::{
    AacConfig, Edit, Fragment, InitSegment, OpusConfig, OpusMapping, Sample, SampleEntry, Track,
    TrackFragment, VideoEntry,
};
use moosicbox_video_pipeline_models::{
    CodecConfig, ColorInfo, FrameSpec, PixelFormat, Rational, Timestamp,
};

pub const AVCC: [u8; 7] = [1, 0x64, 0, 0x1F, 0xFF, 0xE0, 0];
pub const HVCC: [u8; 23] = [
    1, 1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 93, 0xF0, 0, 0xFC, 0xFD, 0xF8, 0xF8, 0, 0, 0x0F, 0,
];
pub const AV1C: [u8; 4] = [0x81, 8, 0x0C, 0];

pub const fn scale(ticks: u32) -> NonZeroU32 {
    NonZeroU32::new(ticks).unwrap()
}

/// 720x480 NTSC widescreen.
pub fn video(config: CodecConfig) -> SampleEntry {
    let frame = FrameSpec::new(PixelFormat::Yuv420p, 720, 480)
        .unwrap()
        .with_sample_aspect(Rational::new(32, 27).unwrap())
        .with_color(ColorInfo::NTSC);
    SampleEntry::Video(VideoEntry::new(config, &frame).unwrap())
}

pub fn aac() -> SampleEntry {
    SampleEntry::Aac(AacConfig {
        // LC, 48 kHz, stereo
        audio_specific_config: vec![0x11, 0x90],
        channels: 2,
        sample_rate: 48_000,
        bitrate: 128_000,
    })
}

pub fn surround() -> SampleEntry {
    SampleEntry::Opus(OpusConfig {
        channels: 6,
        pre_skip: 312,
        input_sample_rate: 44_100,
        output_gain: -256,
        mapping: Some(OpusMapping {
            family: 1,
            streams: 4,
            coupled_streams: 2,
            channel_mapping: vec![0, 4, 1, 2, 3, 5],
        }),
    })
}

/// A header with a track of every kind.
pub fn init() -> InitSegment {
    InitSegment::new(vec![
        Track::new(1, scale(30_000), video(CodecConfig::Avc(AVCC.to_vec()))),
        Track::new(2, scale(90_000), video(CodecConfig::Hevc(HVCC.to_vec()))),
        Track::new(3, scale(24_000), video(CodecConfig::Av1(AV1C.to_vec()))),
        Track::new(4, scale(48_000), aac())
            .with_language(*b"deu")
            .with_edit(Edit {
                start: 1_024,
                duration: None,
            }),
        Track::new(5, scale(48_000), surround()).with_edit(Edit {
            start: 312,
            duration: Some(96_000),
        }),
        Track::new(9, scale(48_000), SampleEntry::Opus(OpusConfig::stereo(312))),
    ])
    .with_duration(Timestamp::new(60_000, Rational::per_second(30_000)))
}

pub fn sample(data: &[u8], duration: u32, composition_offset: i32, keyframe: bool) -> Sample {
    Sample {
        data: Bytes::copy_from_slice(data),
        duration,
        composition_offset,
        keyframe,
    }
}

/// Three frames of video and two of audio.
pub fn fragment() -> Fragment {
    Fragment {
        sequence: 7,
        tracks: vec![
            TrackFragment {
                track_id: 1,
                base_decode_time: 1 << 33,
                samples: vec![
                    sample(&[1; 10], 1_001, 1_001, true),
                    sample(&[2; 3], 1_001, 2_002, false),
                    sample(&[3], 1_001, 0, false),
                ],
            },
            TrackFragment {
                track_id: 4,
                base_decode_time: 0,
                samples: vec![sample(&[4, 4], 1_024, 0, true), sample(&[], 1_024, 0, true)],
            },
        ],
    }
}
