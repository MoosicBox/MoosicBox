//! Differential tests against the `brotli` crate (a dev-dependency only): streams it
//! writes at every quality and many window sizes, and corruptions of them, which must
//! never panic and must decode to the same bytes whenever both decoders accept them.

use std::io::{Read, Write};

use switchy_brotli::{Decoder, decompress};

fn compress(data: &[u8], quality: u32, lgwin: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut writer = brotli::CompressorWriter::new(&mut out, 4096, quality, lgwin);
        writer.write_all(data).unwrap();
    }
    out
}

fn reference(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    brotli::Decompressor::new(data, 4096)
        .read_to_end(&mut out)
        .ok()
        .map(|_| out)
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    fn byte(&mut self) -> u8 {
        self.next().to_le_bytes()[0]
    }
}

/// Inputs exercising literals, long matches, dictionary words, UTF-8 and binary data.
fn inputs() -> Vec<Vec<u8>> {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let text = "The quick brown fox jumps over the lazy dog. Il était une fois \
                une petite fille. Время — деньги. 時は金なり. ";
    let words = [
        "the ",
        "of ",
        "and ",
        "time ",
        "people ",
        "information ",
        "<div>",
        "</a>",
    ];
    let mut prose = Vec::new();
    while prose.len() < 300_000 {
        prose.extend_from_slice(words[rng.below(words.len())].as_bytes());
        if rng.below(20) == 0 {
            prose.extend_from_slice(text.as_bytes());
        }
    }
    let random: Vec<u8> = (0..70_000).map(|_| rng.byte()).collect();
    let mut mixed = Vec::new();
    while mixed.len() < 200_000 {
        match rng.below(4) {
            0 => mixed.extend((0..rng.below(300)).map(|_| rng.byte())),
            1 => mixed.extend(std::iter::repeat_n(rng.byte(), rng.below(5000))),
            2 => {
                let start = rng.below(mixed.len().max(1));
                let len = rng.below(2000).min(mixed.len() - start.min(mixed.len()));
                let copy = mixed[start..start + len].to_vec();
                mixed.extend(copy);
            }
            _ => mixed.extend_from_slice(text.as_bytes()),
        }
    }
    let signed: Vec<u8> = (0..50_000_i32)
        .flat_map(|i| (((i as f32) * 0.01).sin() * 3000.0).round().to_le_bytes())
        .map(|b: u8| b)
        .collect();
    vec![
        Vec::new(),
        b"a".to_vec(),
        text.as_bytes().to_vec(),
        prose,
        random,
        mixed,
        signed,
    ]
}

#[test]
fn reference_streams_at_every_quality_decode() {
    for (i, data) in inputs().iter().enumerate() {
        for quality in 0..=11 {
            for lgwin in [10, 16, 18, 22, 24] {
                if quality >= 10 && data.len() > 100_000 && lgwin != 22 {
                    continue;
                }
                let packed = compress(data, quality, lgwin);
                let out = decompress(&packed, usize::MAX)
                    .unwrap_or_else(|e| panic!("input {i} q{quality} w{lgwin}: {e}"));
                assert!(out == *data, "input {i} q{quality} w{lgwin}");
                // Streaming in odd-sized pieces.
                let mut decoder = Decoder::new(u64::MAX);
                let mut streamed = Vec::new();
                for piece in packed.chunks(997) {
                    decoder.push(piece, &mut streamed).unwrap();
                }
                decoder.finish().unwrap();
                assert!(streamed == *data, "input {i} q{quality} w{lgwin} streamed");
            }
        }
    }
}

fn mutate(rng: &mut Rng, data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    if out.is_empty() {
        return out;
    }
    for _ in 0..=rng.below(3) {
        let pos = rng.below(out.len());
        match rng.below(4) {
            0 => out[pos] ^= 1 << rng.below(8),
            1 => out[pos] = rng.byte(),
            2 => out.truncate(pos.max(1)),
            _ => out.insert(pos, rng.byte()),
        }
    }
    out
}

#[test]
fn corrupt_streams_never_panic_and_agree_with_the_reference() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut seeds = Vec::new();
    for data in inputs() {
        let data = &data[..data.len().min(20_000)];
        for quality in [0, 1, 5, 9, 11] {
            seeds.push(compress(data, quality, 18));
        }
    }
    let mut agreed = 0;
    for seed in &seeds {
        for _ in 0..150 {
            let bad = mutate(&mut rng, seed);
            let ours = decompress(&bad, 1 << 24);
            // Pieces of one byte exercise every resume point.
            let mut decoder = Decoder::new(1 << 24);
            let mut streamed = Vec::new();
            let streamed_result = bad
                .chunks(1)
                .try_for_each(|piece| decoder.push(piece, &mut streamed))
                .and_then(|()| decoder.finish());
            assert_eq!(ours.is_ok(), streamed_result.is_ok());
            if let Ok(out) = &ours {
                assert_eq!(out, &streamed);
            }
            match (&ours, reference(&bad)) {
                (Ok(a), Some(b)) => {
                    assert_eq!(*a, b);
                    agreed += 1;
                }
                (Err(_), None) => agreed += 1,
                // The reference stops at the end of the stream and ignores what follows.
                (Err(switchy_brotli::Error::TrailingData), Some(_)) => agreed += 1,
                (Ok(_), None) => panic!("only switchy_brotli accepted a corrupt stream"),
                (Err(e), Some(_)) => panic!("only the reference accepted a stream ({e})"),
            }
        }
    }
    assert_eq!(agreed, seeds.len() * 150);
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng(42);
    for len in [1, 2, 3, 5, 10, 100, 1000] {
        for _ in 0..2000 {
            let data: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
            let _ = decompress(&data, 1 << 20);
        }
    }
}
