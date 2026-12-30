//! Decodes the H.264 conformance streams and compares every frame with the checksums `FFmpeg`'s
//! decoder gives. `test_fixtures/fetch.sh` fetches both; without them the tests skip.

use std::{fs, path::PathBuf};

use moosicbox_video_decoder_h264_soft::{DecoderOptions, H264Decoder, Packet};

const SHARDS: usize = 4;

/// The checksum of `FFmpeg`'s `framecrc` muxer: Adler-32 that starts at 0.
fn checksum(planes: &[Vec<u8>]) -> u32 {
    let (mut a, mut b) = (0_u32, 0_u32);
    for chunk in planes.iter().flat_map(|plane| plane.chunks(5_552)) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    b << 16 | a
}

fn fixtures() -> Vec<(PathBuf, PathBuf)> {
    let directory = std::env::var_os("MOOSICBOX_H264_FIXTURES").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/fate"),
        PathBuf::from,
    );
    let mut found = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "264"))
        .map(|stream| (stream.with_extension("ref"), stream))
        .filter(|(reference, _)| reference.exists())
        .map(|(reference, stream)| (stream, reference))
        .collect::<Vec<_>>();
    found.sort();
    found
}

fn expected(reference: &str) -> Vec<u32> {
    reference
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split(',').nth(5))
        .map(|sum| u32::from_str_radix(sum.trim().trim_start_matches("0x"), 16).unwrap())
        .collect()
}

fn decode(stream: &[u8], threads: usize) -> Result<Vec<u32>, String> {
    let mut decoder = H264Decoder::new(None, DecoderOptions { threads }).unwrap();
    decoder
        .send(&Packet::new(stream))
        .map_err(|e| e.to_string())?;
    decoder.flush().map_err(|e| e.to_string())?;
    let mut sums = vec![];
    while let Some(picture) = decoder.receive().map_err(|e| e.to_string())? {
        sums.push(checksum(&picture.to_planes()));
    }
    Ok(sums)
}

fn run_shard(shard: usize) {
    let fixtures = fixtures();
    if fixtures.is_empty() {
        eprintln!("skipped: no fixtures; run test_fixtures/fetch.sh");
        return;
    }
    let mut failures = vec![];
    for (stream, reference) in fixtures.iter().skip(shard).step_by(SHARDS) {
        let name = stream.file_stem().unwrap().to_string_lossy();
        let expected = expected(&fs::read_to_string(reference).unwrap());
        // Threads must not change anything; the shards alternate between none and two.
        match decode(&fs::read(stream).unwrap(), shard % 2 * 2) {
            Ok(sums) if sums == expected => {}
            Ok(sums) => failures.push(format!(
                "{name}: {} of {} frames equal, {} decoded",
                sums.iter().zip(&expected).filter(|(a, b)| a == b).count(),
                expected.len(),
                sums.len()
            )),
            Err(error) => failures.push(format!("{name}: {error}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn conformance_streams_are_bit_exact_1_of_4() {
    run_shard(0);
}

#[test]
fn conformance_streams_are_bit_exact_2_of_4() {
    run_shard(1);
}

#[test]
fn conformance_streams_are_bit_exact_3_of_4() {
    run_shard(2);
}

#[test]
fn conformance_streams_are_bit_exact_4_of_4() {
    run_shard(3);
}

/// Damaged streams must end in errors or odd pictures, never in a panic or a hang.
#[test]
fn damaged_streams_do_not_panic() {
    let mut random = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move || {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        usize::try_from(random >> 33).unwrap()
    };
    for (stream, _) in fixtures().iter().step_by(9) {
        let mut data = fs::read(stream).unwrap();
        data.truncate(60_000);
        for _ in 0..data.len() / 800 + 1 {
            let at = next() % data.len();
            data[at] = next().to_le_bytes()[0];
        }
        let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
        for part in data.chunks(7_000) {
            let result = decoder.send(&Packet::new(part));
            let panicked = result.is_err_and(|e| e.to_string().contains("panicked"));
            assert!(!panicked, "{}", stream.display());
            while let Ok(Some(picture)) = decoder.receive() {
                assert!(!picture.to_planes().is_empty());
            }
        }
        let _ = decoder.flush();
        while let Ok(Some(_)) = decoder.receive() {}
    }
}
