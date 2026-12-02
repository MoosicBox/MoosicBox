#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]

use moosicbox_opus::OpusDecoder;
use symphonia::core::{
    audio::Position,
    codecs::audio::{AudioCodecParameters, AudioDecoderOptions},
};
use symphonia::core::{
    audio::{Audio, GenericAudioBufferRef},
    codecs::audio::AudioDecoder,
};

fn samples(buffer: GenericAudioBufferRef<'_>, channel: usize) -> Vec<f32> {
    let GenericAudioBufferRef::F32(buffer) = buffer else {
        panic!("adapter must return f32")
    };
    buffer.plane(channel).unwrap().to_vec()
}

fn params(rate: u32, stereo: bool) -> AudioCodecParameters {
    let mut params = AudioCodecParameters::new();
    params.with_sample_rate(rate).with_channels(
        (if stereo {
            Position::FRONT_LEFT | Position::FRONT_RIGHT
        } else {
            Position::FRONT_LEFT
        })
        .into(),
    );
    params
}

#[test]
fn gapless_option_controls_packet_trimming() {
    let params = params(48000, false);
    let bytes = &[0xf8, 0xff, 0xfe];
    let trimmed = trimmed_packet(0, 0, 960, 120, 240, bytes);
    for enabled in [false, true] {
        let options = AudioDecoderOptions::default().gapless(enabled);
        let mut decoder = OpusDecoder::try_new(&params, &options).unwrap();
        assert_eq!(
            decoder.decode(&trimmed).unwrap().frames(),
            if enabled { 600 } else { 960 }
        );
    }
}

// A real libopus 20 ms CELT silence packet, including its TOC byte.
const SILENCE: &[u8] = &[0xf8, 0xff, 0xfe];

#[test]
fn native_packet_reset_and_trimming() {
    let params = params(48000, false);
    let mut adapter = OpusDecoder::try_new(&params, &AudioDecoderOptions::default()).unwrap();
    let mut direct = moosicbox_opus_native::Decoder::new(
        moosicbox_opus_native::SampleRate::Hz48000,
        moosicbox_opus_native::Channels::Mono,
    )
    .unwrap();
    let mut expected = vec![0; 5760];
    let count = direct.decode(Some(SILENCE), &mut expected, false).unwrap();
    assert_eq!(count, 960);
    let packet = make_packet(0, 0, 960, SILENCE);
    let first = samples(adapter.decode(&packet).unwrap(), 0);
    assert_eq!(
        first,
        expected[..count]
            .iter()
            .map(|s| f32::from(*s) / 32768.0)
            .collect::<Vec<_>>()
    );
    adapter.reset();
    assert_eq!(adapter.last_decoded().frames(), 0);
    assert_eq!(samples(adapter.decode(&packet).unwrap(), 0), first);
    adapter.reset();
    let trimmed = trimmed_packet(0, 0, 960, 120, 240, SILENCE);
    assert_eq!(
        samples(adapter.decode(&trimmed).unwrap(), 0),
        &first[120..720]
    );
}

#[test]
fn native_multiframe_packet_is_delivered_intact() {
    // Code 1, two identical 20 ms CELT frames.
    let packet = make_packet(0, 0, 1920, &[0xf9, 0xff, 0xfe, 0xff, 0xfe]);
    let mut adapter =
        OpusDecoder::try_new(&params(48000, false), &AudioDecoderOptions::default()).unwrap();
    assert_eq!(adapter.decode(&packet).unwrap().frames(), 1920);
}

#[test]
fn multiframe_reset_trim_and_error_clear() {
    // Code 3 CBR: six 20 ms frames = maximum legal 120 ms packet.
    let mut bytes = vec![0xfb, 6];
    for _ in 0..6 {
        bytes.extend_from_slice(&SILENCE[1..]);
    }
    let packet = make_packet(0, 0, 5760, &bytes);
    let mut adapter =
        OpusDecoder::try_new(&params(48000, false), &AudioDecoderOptions::default()).unwrap();
    let first = samples(adapter.decode(&packet).unwrap(), 0);
    assert_eq!(first.len(), 5760);
    adapter.reset();
    assert_eq!(adapter.last_decoded().frames(), 0);
    assert_eq!(samples(adapter.decode(&packet).unwrap(), 0), first);
    adapter.reset();
    let trimmed = trimmed_packet(0, 0, 5760, 312, 111, &bytes);
    assert_eq!(
        samples(adapter.decode(&trimmed).unwrap(), 0),
        &first[312..5649]
    );
    let invalid = make_packet(0, 0, 0, &[]);
    assert!(adapter.decode(&invalid).is_err());
    assert_eq!(adapter.last_decoded().frames(), 0);
}

fn make_packet(track: u32, ts: u64, dur: u64, data: &[u8]) -> symphonia::core::packet::Packet {
    symphonia::core::packet::Packet::new(
        track,
        symphonia::core::units::Timestamp::from(ts as i64),
        dur.into(),
        data,
    )
}

fn trimmed_packet(
    track: u32,
    ts: u64,
    dur: u64,
    start: u32,
    end: u32,
    data: &[u8],
) -> symphonia::core::packet::Packet {
    let mut packet = make_packet(track, ts, dur, data);
    packet.trim_start = start.into();
    packet.trim_end = end.into();
    packet
}
