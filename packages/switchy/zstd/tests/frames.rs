//! Frames written by the zstd 1.5.7 CLI (`tests/frames`) and the reference decoder's
//! golden files (`tests/golden`, BSD): every frame decodes to its original, whole and
//! split at many sizes, with checksums, content sizes, dictionaries and limits.

use std::path::{Path, PathBuf};

use switchy_zstd::{Decoder, Dictionary, Error, Options, decompress};

fn dir(sub: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(sub)
}

fn read(sub: &str, name: &str) -> Vec<u8> {
    std::fs::read(dir(sub).join(name)).unwrap()
}

fn stream(decoder: &mut Decoder, data: &[u8], chunk: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    for piece in data.chunks(chunk) {
        decoder.push(piece, &mut out)?;
    }
    decoder.finish()?;
    Ok(out)
}

/// The CLI-written frames and what they decode to.
fn frames() -> Vec<(String, Vec<u8>, Vec<u8>)> {
    let rfc = read("frames", "rfc8878.txt");
    let mixed = read("frames", "mixed.bin");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir("frames")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        let expected = if name.starts_with("rfc8878.") && name.ends_with(".zst") {
            rfc.clone()
        } else if name.starts_with("mixed.") && name.ends_with(".zst") {
            mixed.clone()
        } else if name == "concat.zst" {
            [rfc.clone(), mixed.clone()].concat()
        } else {
            continue;
        };
        out.push((name.clone(), read("frames", &name), expected));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn cli_frames_decode_whole_and_split() {
    let frames = frames();
    assert_eq!(frames.len(), 14);
    for (name, data, expected) in &frames {
        let out = decompress(data, usize::MAX).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(out == *expected, "{name}");
        for chunk in [1, 7, 1000, 65_536] {
            let out = stream(&mut Decoder::new(u64::MAX), data, chunk)
                .unwrap_or_else(|e| panic!("{name} by {chunk}: {e}"));
            assert!(out == *expected, "{name} by {chunk}");
        }
    }
}

#[test]
fn output_and_window_limits() {
    for (name, data, expected) in frames() {
        let len = expected.len();
        assert_eq!(decompress(&data, len).unwrap().len(), len, "{name}");
        assert_eq!(
            decompress(&data, len - 1),
            Err(Error::OutputLimit),
            "{name}"
        );
    }
    let data = read("frames", "rfc8878.l3.zst");
    let mut small = Decoder::with_options(Options {
        max_output: u64::MAX,
        max_window: 1024,
    });
    assert_eq!(stream(&mut small, &data, 4096), Err(Error::WindowTooLarge));
    // The window-log-10 frame fits a 1 KiB window.
    let data = read("frames", "rfc8878.wlog10.zst");
    let mut small = Decoder::with_options(Options {
        max_output: u64::MAX,
        max_window: 1024,
    });
    assert_eq!(
        stream(&mut small, &data, 4096).unwrap(),
        read("frames", "rfc8878.txt")
    );
}

#[test]
fn corruption_is_detected() {
    let data = read("frames", "rfc8878.l3.zst");
    // The content checksum covers every byte.
    let mut bad = data.clone();
    let last = bad.len() - 1;
    bad[last] ^= 1;
    assert_eq!(decompress(&bad, usize::MAX), Err(Error::ChecksumMismatch));
    // Every truncation fails.
    for cut in (0..data.len()).step_by(97) {
        assert!(
            decompress(&data[..cut], usize::MAX).is_err(),
            "cut at {cut}"
        );
    }
    assert_eq!(decompress(b"", usize::MAX), Err(Error::Truncated));
    assert_eq!(
        decompress(b"hello world", usize::MAX),
        Err(Error::UnknownFrame)
    );
}

#[test]
fn skippable_frames_are_skipped() {
    let rfc = read("frames", "rfc8878.txt");
    let frame = read("frames", "rfc8878.l1.zst");
    let mut data = vec![0x5a, 0x2a, 0x4d, 0x18, 5, 0, 0, 0, 1, 2, 3, 4, 5];
    data.extend_from_slice(&frame);
    data.extend_from_slice(&[0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0]);
    assert_eq!(decompress(&data, usize::MAX).unwrap(), rfc);
    assert_eq!(stream(&mut Decoder::new(u64::MAX), &data, 3).unwrap(), rfc);
    // A stream of only a skippable frame is empty.
    assert_eq!(
        decompress(&[0x50, 0x2a, 0x4d, 0x18, 1, 0, 0, 0, 9], 10).unwrap(),
        b""
    );
}

#[test]
fn dictionaries_by_id() {
    let sample = read("frames", "sample.txt");
    let dictionary = Dictionary::new(&read("frames", "rfc.dict")).unwrap();
    assert_ne!(dictionary.id(), 0);
    for name in ["sample.dict.zst", "sample.dict19.zst"] {
        let data = read("frames", name);
        assert!(matches!(
            decompress(&data, usize::MAX),
            Err(Error::MissingDictionary(_))
        ));
        let mut decoder = Decoder::new(u64::MAX);
        decoder.add_dictionary(dictionary.clone());
        assert_eq!(stream(&mut decoder, &data, 5).unwrap(), sample, "{name}");
    }
    // Raw content serves frames that name no dictionary.
    let mut decoder = Decoder::new(u64::MAX);
    decoder.add_dictionary(Dictionary::new(&read("frames", "raw.dict")).unwrap());
    let data = read("frames", "sample.rawdict.zst");
    assert_eq!(stream(&mut decoder, &data, 1).unwrap(), sample);
}

#[test]
fn golden_frames() {
    for (name, len) in [
        ("block-128k.zst", 131_068),
        ("empty-block.zst", 0),
        ("rle-first-block.zst", 1_048_576),
        ("zeroSeq_2B.zst", 13),
    ] {
        let data = read("golden/decompression", name);
        let out = decompress(&data, usize::MAX).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(out.len(), len, "{name}");
        assert_eq!(stream(&mut Decoder::new(u64::MAX), &data, 1).unwrap(), out);
    }
    // Malformed tables, offsets and sections the reference decoder rejects (current
    // development branch; 1.5.7 still accepts four of them).
    for entry in std::fs::read_dir(dir("golden/errors")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let data = std::fs::read(&path).unwrap();
        assert!(decompress(&data, usize::MAX).is_err(), "{name}");
    }
}
