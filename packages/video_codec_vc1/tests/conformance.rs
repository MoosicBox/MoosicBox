//! Decodes VC-1 conformance streams and compares every frame with the checksums `FFmpeg`'s
//! decoder gives. `test_fixtures/fetch.sh` fetches both; without them the tests skip.

use std::{fs, path::PathBuf};

use moosicbox_video_codec_vc1::{Packet, Vc1Decoder};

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

fn fixture(name: &str) -> Option<PathBuf> {
    let directory = std::env::var_os("MOOSICBOX_VC1_FIXTURES").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/fate"),
        PathBuf::from,
    );
    let path = directory.join(name);
    if path.exists() {
        return Some(path);
    }
    eprintln!("skipped: no {name}; run test_fixtures/fetch.sh");
    None
}

fn expected(reference: &str) -> Vec<u32> {
    reference
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split(',').nth(5))
        .map(|sum| u32::from_str_radix(sum.trim().trim_start_matches("0x"), 16).unwrap())
        .collect()
}

fn compare(name: &str) {
    if let Some(stream) = fixture(&format!("{name}.vc1")) {
        compare_packets(name, &[fs::read(stream).unwrap()]);
    }
}

/// Decodes `packets`, which may hold many pictures each, and compares every frame.
fn compare_packets(name: &str, packets: &[Vec<u8>]) {
    let Some(reference) = fixture(&format!("{name}.ref")) else {
        return;
    };
    let expected = expected(&fs::read_to_string(reference).unwrap());
    let mut decoder = Vc1Decoder::new(None).unwrap();
    let mut sums = vec![];
    for packet in packets {
        decoder.send(&Packet::new(packet)).unwrap();
        while let Some(picture) = decoder.receive().unwrap() {
            sums.push(checksum(&picture.to_planes()));
        }
    }
    decoder.flush();
    while let Some(picture) = decoder.receive().unwrap() {
        sums.push(checksum(&picture.to_planes()));
    }
    let wrong: Vec<usize> = (0..expected.len().max(sums.len()))
        .filter(|&index| sums.get(index) != expected.get(index))
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} frames differ ({} decoded): {:?}",
        wrong.len(),
        expected.len(),
        sums.len(),
        &wrong[..wrong.len().min(40)]
    );
}

/// The big-endian number of four bytes at `at`.
fn number(data: &[u8], at: usize) -> usize {
    u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize
}

/// The content of the first box `kind` in `data`.
fn child<'a>(data: &'a [u8], kind: &[u8]) -> &'a [u8] {
    boxes(data)
        .find_map(|(_, found, content)| (found == kind).then_some(content))
        .unwrap()
}

/// Position, kind and content of the boxes in `data`.
fn boxes(data: &[u8]) -> impl Iterator<Item = (usize, &[u8], &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let start = at;
        let size = (start + 8 <= data.len()).then(|| number(data, start))?;
        at += size;
        Some((start, &data[start + 4..start + 8], &data[start + 8..at]))
    })
}

/// The samples of the video track of `vc1-wmapro.ism`, a fragmented MP4 file, after a packet
/// with its headers. It says the size of every sample, and has the headers in its `dvc1` box.
fn samples(file: &[u8]) -> Vec<Vec<u8>> {
    const VIDEO: usize = 2;
    let config = file.windows(4).position(|kind| kind == b"dvc1").unwrap();
    let config = &file[config..config - 4 + number(file, config - 4)];
    let headers = config
        .windows(4)
        .position(|code| code == [0, 0, 1, 0x0f])
        .unwrap();
    let mut packets = vec![config[headers..].to_vec()];
    for (start, kind, fragment) in boxes(file) {
        if kind != b"moof" {
            continue;
        }
        let track = child(fragment, b"traf");
        if number(child(track, b"tfhd"), 4) != VIDEO {
            continue;
        }
        let run = child(track, b"trun");
        let (flags, count) = (number(run, 0), number(run, 4));
        let mut at = 8;
        let mut sample = start + fragment.len() + 16;
        if flags & 1 != 0 {
            sample = start + number(run, at);
            at += 4;
        }
        at += if flags & 4 != 0 { 4 } else { 0 };
        assert_ne!(flags & 0x200, 0, "no sizes");
        let before = if flags & 0x100 != 0 { 4 } else { 0 };
        let entry = 4 * (flags >> 8 & 15).count_ones() as usize;
        for index in 0..count {
            let size = number(run, at + index * entry + before);
            packets.push(file[sample..sample + size].to_vec());
            sample += size;
        }
    }
    packets
}

#[test]
fn progressive_b_pictures_of_an_mp4_file_are_bit_exact() {
    if let Some(file) = fixture("vc1-ism.ism") {
        compare_packets("vc1-ism", &samples(&fs::read(file).unwrap()));
    }
}

/// Damages the start of every stream at random; nothing may panic. More rounds than the usual
/// few can be asked for with `MOOSICBOX_VC1_DAMAGE_ROUNDS`.
#[test]
fn damaged_streams_do_not_panic() {
    let rounds = std::env::var("MOOSICBOX_VC1_DAMAGE_ROUNDS")
        .ok()
        .and_then(|rounds| rounds.parse().ok())
        .unwrap_or(2);
    let mut state = 7_u32;
    let mut random = |below: usize| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as usize % below
    };
    for name in ["SA00040", "SA10091", "SA10143", "SA20021", "ilaced_twomv"] {
        let Some(path) = fixture(&format!("{name}.vc1")) else {
            continue;
        };
        let stream = fs::read(path).unwrap();
        for _ in 0..rounds {
            let start = random(stream.len() / 2);
            // The headers, and pictures from anywhere on.
            let mut damaged = stream[..200].to_vec();
            damaged.extend(stream[start..].iter().take(60_000));
            for _ in 0..=random(20) {
                let at = random(damaged.len());
                damaged[at] = random(256) as u8;
            }
            let mut decoder = Vc1Decoder::new(None).unwrap();
            let _ = decoder.send(&Packet::new(&damaged));
            decoder.flush();
            while let Ok(Some(picture)) = decoder.receive() {
                picture.to_planes();
            }
        }
    }
}

#[test]
fn sa00040_is_bit_exact() {
    compare("SA00040");
}

#[test]
fn sa00050_is_bit_exact() {
    compare("SA00050");
}

#[test]
fn sa10091_is_bit_exact() {
    compare("SA10091");
}

#[test]
fn sa10143_is_bit_exact() {
    compare("SA10143");
}

#[test]
fn sa20021_is_bit_exact() {
    compare("SA20021");
}

#[test]
fn ilaced_twomv_is_bit_exact() {
    compare("ilaced_twomv");
}
