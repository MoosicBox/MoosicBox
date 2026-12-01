//! Stereo CELT anti-collapse against pinned C.
//!
//! `fixtures/celt_stereo_anti_collapse_16k.packets` is the first 42 packets of
//! a 16 kHz stereo CELT stream from the libopus-exact encoder (length-prefixed,
//! little-endian u32). Packet 39 is a transient, dual-stereo frame with
//! anti-collapse on, whose noise fill draws one seed for both channels in the
//! reference order (band outer, channel inner). The `.pcm` fixture is the
//! pinned C decoder's output for those packets (libopus 34bba701, fixed point,
//! interleaved little-endian i16), recorded with `tests/output_oracle.py
//! --decode 16000 2`. The native decoder must reproduce it exactly.
#![cfg(feature = "celt")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_opus_native::{Channels, Decoder, SampleRate};

#[test]
fn stereo_anti_collapse_matches_pinned_c_decoder_exactly() {
    let packets = include_bytes!("fixtures/celt_stereo_anti_collapse_16k.packets");
    let expected: Vec<i16> = include_bytes!("fixtures/celt_stereo_anti_collapse_16k.pcm")
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&bytes| i16::from_le_bytes(bytes))
        .collect();
    let mut decoder = Decoder::new(SampleRate::Hz16000, Channels::Stereo).unwrap();
    let mut actual = Vec::new();
    let mut rest = packets.as_slice();
    let mut count = 0;
    while !rest.is_empty() {
        let length = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        let mut output = vec![0_i16; 320 * 2];
        assert_eq!(
            decoder
                .decode(Some(&rest[4..4 + length]), &mut output, false)
                .unwrap(),
            320
        );
        actual.extend_from_slice(&output);
        rest = &rest[4 + length..];
        count += 1;
    }
    assert_eq!(count, 42);
    assert_eq!(actual.len(), expected.len());
    let first = actual.iter().zip(&expected).position(|(a, b)| a != b);
    assert_eq!(first, None, "first sample differing from pinned C");
}
