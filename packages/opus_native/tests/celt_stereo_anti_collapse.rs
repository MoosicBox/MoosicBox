//! Stereo CELT streams against recorded pinned C decoder output.
//!
//! Each `fixtures/*.packets` file holds length-prefixed (little-endian u32)
//! packets; the matching `.pcm` is the pinned C decoder's output for them
//! (libopus 34bba701, fixed point, interleaved little-endian i16), recorded
//! with `tests/output_oracle.py --decode RATE 2`. The native decoder must
//! reproduce it exactly.
//!
//! * `celt_stereo_anti_collapse_16k`: the first 42 packets of a 16 kHz stereo
//!   CELT stream from the libopus-exact encoder. Packet 39 is a transient,
//!   dual-stereo frame with anti-collapse on, whose noise fill draws one seed
//!   for both channels in the reference order (band outer, channel inner).
//! * `celt_stereo_postfilter_24k`: 40 packets of 24 kHz stereo CELT, 20 ms,
//!   64 kbit/s CBR, coded by pinned C `opus_encode` (forced CELT, complexity
//!   10) from 200 ms segments alternating harmonic-rich low pitches and
//!   sparse tonal high bands. The pitch post-filter turns on and off and
//!   changes period (18 to 430), gain (96, 120 and 144 in Q8) and tapset
//!   (0, 1 and 2) across consecutive frames, including transient frames, so
//!   both channels' comb-filter history and its cross-faded transitions are
//!   exercised.
#![cfg(feature = "celt")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_opus_native::{Channels, Decoder, SampleRate};

/// Decode a length-prefixed fixture stream; return the packet count and PCM.
fn decode(rate: SampleRate, frame: usize, packets: &[u8]) -> (usize, Vec<i16>) {
    let mut decoder = Decoder::new(rate, Channels::Stereo).unwrap();
    let mut pcm = Vec::new();
    let mut rest = packets;
    let mut count = 0;
    while !rest.is_empty() {
        let length = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        let mut output = vec![0_i16; frame * 2];
        assert_eq!(
            decoder
                .decode(Some(&rest[4..4 + length]), &mut output, false)
                .unwrap(),
            frame
        );
        pcm.extend_from_slice(&output);
        rest = &rest[4 + length..];
        count += 1;
    }
    (count, pcm)
}

fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&bytes| i16::from_le_bytes(bytes))
        .collect()
}

#[test]
fn stereo_anti_collapse_matches_pinned_c_decoder_exactly() {
    let (count, actual) = decode(
        SampleRate::Hz16000,
        320,
        include_bytes!("fixtures/celt_stereo_anti_collapse_16k.packets"),
    );
    let expected = samples(include_bytes!("fixtures/celt_stereo_anti_collapse_16k.pcm"));
    assert_eq!(count, 42);
    assert_eq!(actual.len(), expected.len());
    let first = actual.iter().zip(&expected).position(|(a, b)| a != b);
    assert_eq!(first, None, "first sample differing from pinned C");
}

#[test]
fn stereo_postfilter_transitions_match_pinned_c_decoder_exactly() {
    let (count, actual) = decode(
        SampleRate::Hz24000,
        480,
        include_bytes!("fixtures/celt_stereo_postfilter_24k.packets"),
    );
    let expected = samples(include_bytes!("fixtures/celt_stereo_postfilter_24k.pcm"));
    assert_eq!(count, 40);
    assert_eq!(actual.len(), expected.len());
    let first = actual.iter().zip(&expected).position(|(a, b)| a != b);
    assert_eq!(first, None, "first sample differing from pinned C");
}
