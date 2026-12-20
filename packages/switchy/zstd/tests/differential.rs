//! Differential tests against libzstd through the `zstd` crate (a dev-dependency only):
//! frames at every level and several window sizes and with trained dictionaries, and
//! corruptions of them, which must never panic and must decode to the same bytes
//! whenever both decoders accept them.

use switchy_zstd::{Decoder, Dictionary, decompress};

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

fn inputs() -> Vec<Vec<u8>> {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let words = [
        "the ",
        "zstd ",
        "frame ",
        "block ",
        "sequence ",
        "literal ",
        "\n",
        "{\"a\":1}",
    ];
    let mut text = Vec::new();
    while text.len() < 400_000 {
        text.extend_from_slice(words[rng.below(words.len())].as_bytes());
    }
    let random: Vec<u8> = (0..100_000).map(|_| rng.byte()).collect();
    let mut mixed = Vec::new();
    while mixed.len() < 300_000 {
        match rng.below(4) {
            0 => mixed.extend((0..rng.below(300)).map(|_| rng.byte())),
            1 => mixed.extend(std::iter::repeat_n(rng.byte(), rng.below(5000))),
            2 if !mixed.is_empty() => {
                let start = rng.below(mixed.len());
                let len = rng.below(3000).min(mixed.len() - start);
                let copy = mixed[start..start + len].to_vec();
                mixed.extend(copy);
            }
            _ => mixed.extend_from_slice(b"0123456789abcdef"),
        }
    }
    vec![Vec::new(), b"x".to_vec(), text, random, mixed]
}

fn compress(data: &[u8], level: i32, window_log: u32) -> Vec<u8> {
    let mut compressor = zstd::bulk::Compressor::new(level).unwrap();
    compressor
        .set_parameter(zstd::zstd_safe::CParameter::WindowLog(window_log))
        .unwrap();
    compressor
        .set_parameter(zstd::zstd_safe::CParameter::ChecksumFlag(true))
        .unwrap();
    compressor.compress(data).unwrap()
}

#[test]
fn reference_frames_at_every_level_decode() {
    for (i, data) in inputs().iter().enumerate() {
        for level in [-5, -1, 1, 2, 3, 5, 7, 9, 12, 15, 19, 22] {
            for window_log in [10, 17, 23] {
                if level > 15 && data.len() > 200_000 && window_log != 23 {
                    continue;
                }
                let packed = compress(data, level, window_log);
                let out = decompress(&packed, usize::MAX)
                    .unwrap_or_else(|e| panic!("input {i} level {level} wlog {window_log}: {e}"));
                assert!(out == *data, "input {i} level {level} wlog {window_log}");
                let mut decoder = Decoder::new(u64::MAX);
                let mut streamed = Vec::new();
                for piece in packed.chunks(1013) {
                    decoder.push(piece, &mut streamed).unwrap();
                }
                decoder.finish().unwrap();
                assert!(streamed == *data);
            }
        }
    }
}

#[test]
fn trained_dictionaries_decode() {
    let mut rng = Rng(5);
    let samples: Vec<Vec<u8>> = (0..400)
        .map(|i| {
            format!(
                "{{\"id\":{i},\"name\":\"user{}\",\"tags\":[\"alpha\",\"beta\"],\"score\":{}}}",
                rng.below(1000),
                rng.below(100)
            )
            .into_bytes()
        })
        .collect();
    let dictionary = zstd::dict::from_samples(&samples, 4096).unwrap();
    let ours = Dictionary::new(&dictionary).unwrap();
    for level in [1, 3, 9, 19] {
        let mut compressor = zstd::bulk::Compressor::with_dictionary(level, &dictionary).unwrap();
        for sample in samples.iter().step_by(37) {
            let packed = compressor.compress(sample).unwrap();
            let mut decoder = Decoder::new(u64::MAX);
            decoder.add_dictionary(ours.clone());
            let mut out = Vec::new();
            decoder.push(&packed, &mut out).unwrap();
            decoder.finish().unwrap();
            assert_eq!(&out, sample, "level {level}");
        }
    }
}

fn reference(data: &[u8]) -> Option<Vec<u8>> {
    zstd::stream::decode_all(data).ok()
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
fn corrupt_frames_never_panic_and_agree_with_the_reference() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut seeds = Vec::new();
    for data in inputs() {
        let data = &data[..data.len().min(30_000)];
        for level in [1, 3, 19] {
            // Without a checksum, so corrupt data that still parses reaches the end.
            let mut compressor = zstd::bulk::Compressor::new(level).unwrap();
            seeds.push(compressor.compress(data).unwrap());
        }
    }
    let mut stricter = 0;
    let total = seeds.len() * 200;
    for seed in &seeds {
        for _ in 0..200 {
            let bad = mutate(&mut rng, seed);
            let ours = decompress(&bad, 1 << 24);
            let mut decoder = Decoder::new(1 << 24);
            let mut streamed = Vec::new();
            let streamed_result = bad
                .chunks(7)
                .try_for_each(|piece| decoder.push(piece, &mut streamed))
                .and_then(|()| decoder.finish());
            assert_eq!(ours.is_ok(), streamed_result.is_ok());
            match (&ours, reference(&bad)) {
                (Ok(a), Some(b)) => assert_eq!(*a, b),
                (Ok(_), None) => panic!("only switchy_zstd accepted a corrupt frame"),
                // libzstd 1.5.7 accepts some malformed tables its development branch
                // (and switchy_zstd) reject.
                (Err(_), Some(_)) => stricter += 1,
                (Err(_), None) => {}
            }
        }
    }
    eprintln!("{stricter} of {total} corruptions accepted only by libzstd");
    assert!(
        stricter * 100 <= total,
        "{stricter} of {total} accepted only by libzstd"
    );
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng(42);
    for len in [1, 4, 5, 9, 20, 100, 1000] {
        for _ in 0..3000 {
            let mut data: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
            if len >= 4 && rng.below(2) == 0 {
                data[..4].copy_from_slice(&[0x28, 0xb5, 0x2f, 0xfd]);
            }
            let _ = decompress(&data, 1 << 20);
        }
    }
}
