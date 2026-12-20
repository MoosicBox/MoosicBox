//! The push-based decoders against the slice decoder: every fixture split at many sizes,
//! corrupted inputs, tight output limits and compression round trips.

use std::path::Path;

use switchy_deflate::{
    Decoder, Error, Format, InflateError, Inflater, Level, Status, compress, decompress,
};

fn fixtures() -> Vec<(String, Format, Vec<u8>)> {
    let dir = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"));
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let format = if name.ends_with(".gz") {
            Format::Gzip
        } else if name.ends_with(".deflate") {
            Format::Raw
        } else if name.ends_with(".zz") {
            Format::Zlib
        } else {
            continue;
        };
        out.push((name, format, std::fs::read(&path).unwrap()));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn stream(format: Format, data: &[u8], chunk: usize, limit: u64) -> Result<Vec<u8>, Error> {
    let mut decoder = Decoder::new(format, limit);
    let mut out = Vec::new();
    for piece in data.chunks(chunk.max(1)) {
        decoder.push(piece, &mut out)?;
    }
    decoder.finish(&mut out)?;
    Ok(out)
}

#[test]
fn every_fixture_decodes_identically_at_any_split() {
    let fixtures = fixtures();
    assert!(fixtures.len() > 50);
    for (name, format, data) in &fixtures {
        let expected = decompress(*format, data, usize::MAX).unwrap();
        for chunk in [1, 2, 3, 7, 64, 1000, 4096, usize::MAX] {
            let got = stream(*format, data, chunk, u64::MAX).unwrap();
            assert!(got == expected, "{name} at chunks of {chunk}");
        }
        // zlib streams also decode as zlib-or-raw, and raw ones as raw.
        if *format == Format::Zlib {
            assert_eq!(
                decompress(Format::ZlibOrRaw, data, usize::MAX).unwrap(),
                expected
            );
            assert_eq!(
                stream(Format::ZlibOrRaw, data, 5, u64::MAX).unwrap(),
                expected
            );
        }
    }
}

#[test]
fn output_limits_are_exact_when_streaming() {
    for (name, format, data) in fixtures() {
        let expected = decompress(format, &data, usize::MAX).unwrap();
        let len = expected.len() as u64;
        assert_eq!(stream(format, &data, 333, len).unwrap(), expected, "{name}");
        if len > 0 {
            assert_eq!(
                stream(format, &data, 333, len - 1),
                Err(Error::OutputLimit),
                "{name}"
            );
        }
    }
}

/// The xorshift corruption `reference.rs` uses.
fn mutate(data: &[u8], index: u64) -> Vec<u8> {
    let mut state = index.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut out = data.to_vec();
    if out.is_empty() {
        return out;
    }
    let kind = next() % 3;
    let pos = usize::try_from(next() % out.len() as u64).unwrap();
    match kind {
        0 => out[pos] ^= 1 << (next() % 8),
        1 => out.truncate(pos),
        _ => out[pos] = next().to_le_bytes()[0],
    }
    out
}

#[test]
fn corrupt_streams_never_panic_and_agree_on_success() {
    for (name, format, data) in fixtures() {
        for index in 0..40 {
            let bad = mutate(&data, index);
            let whole = decompress(format, &bad, 1 << 24);
            for chunk in [1, 17, 4096] {
                let streamed = stream(format, &bad, chunk, 1 << 24);
                // The slice decoder stops at the end of a stream; the streaming one also
                // judges what follows (zlib rejects trailing bytes), so only a streaming
                // success implies a slice success with the same bytes.
                if let Ok(out) = &streamed {
                    assert_eq!(whole.as_ref().ok(), Some(out), "{name} #{index} by {chunk}");
                }
            }
        }
    }
}

#[test]
fn tiny_output_buffers_and_limits_never_panic() {
    let data: Vec<u8> = (0..20_000_u32)
        .map(|i| (i % 251).to_le_bytes()[0] ^ (i / 97).to_le_bytes()[0])
        .collect();
    for level in [Level::Fast, Level::Balanced, Level::Best, Level::RunLength] {
        let packed = compress(Format::Zlib, level, &data);
        for limit in (0..300).chain([19_999, 20_000]) {
            let result = decompress(Format::Zlib, &packed, limit);
            if limit >= data.len() {
                assert_eq!(result.unwrap(), data);
            } else {
                assert_eq!(result, Err(InflateError::Limit), "{level:?} limit {limit}");
            }
        }
        // Output slices of every small size, recycled with the history kept.
        for step in [1, 2, 9, 100, 259, 300] {
            let mut inflater = Inflater::new(Format::Zlib);
            let mut out = vec![0; data.len() + step];
            let mut filled = 0;
            loop {
                let end = (filled + step).min(out.len());
                match inflater
                    .inflate(&packed, &mut out[..end], &mut filled)
                    .unwrap()
                {
                    Status::Done => break,
                    Status::OutputFull => {}
                }
            }
            assert_eq!(&out[..filled], &data[..], "{level:?} step {step}");
        }
    }
}

#[test]
fn compression_round_trips_through_every_decoder() {
    let mut seed = 0x1234_5678_u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed.to_le_bytes()[0]
    };
    let text = b"The quick brown fox jumps over the lazy dog. ".repeat(3000);
    let random: Vec<u8> = (0..70_000).map(|_| noise()).collect();
    let mixed: Vec<u8> = (0..200_000_u32)
        .map(|i| if i % 1000 < 700 { b'a' } else { noise() })
        .collect();
    for data in [&b""[..], b"a", &text, &random, &mixed] {
        for format in [Format::Raw, Format::Zlib, Format::Gzip] {
            for level in 0..=9 {
                let level = Level::from_zlib(level);
                let packed = compress(format, level, data);
                assert_eq!(decompress(format, &packed, usize::MAX).unwrap(), data);
                assert_eq!(stream(format, &packed, 999, u64::MAX).unwrap(), data);
            }
        }
    }
    // Higher levels never do worse on compressible text.
    let fast = compress(Format::Raw, Level::Fast, &text).len();
    let balanced = compress(Format::Raw, Level::Balanced, &text).len();
    let best = compress(Format::Raw, Level::Best, &text).len();
    assert!(
        best <= balanced && balanced <= fast,
        "{best} {balanced} {fast}"
    );
}
