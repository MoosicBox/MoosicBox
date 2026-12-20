//! The google/brotli test corpus (`tests/testdata`, MIT): every compressed file decodes
//! to its original, whole and split at many sizes.

use std::path::{Path, PathBuf};

use switchy_brotli::{Decoder, Error, decompress};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/testdata")
}

/// Every compressed file with its original (`None` where the original is not vendored).
fn corpus() -> Vec<(String, Vec<u8>, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Some(index) = name.find(".compressed") else {
            continue;
        };
        let original = &name[..index];
        let expected = if original == "zeros" {
            Some(vec![0; 262_144])
        } else {
            std::fs::read(dir().join(original)).ok()
        };
        out.push((name, std::fs::read(&path).unwrap(), expected));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn stream(data: &[u8], chunk: usize, limit: u64) -> Result<Vec<u8>, Error> {
    let mut decoder = Decoder::new(limit);
    let mut out = Vec::new();
    for piece in data.chunks(chunk) {
        decoder.push(piece, &mut out)?;
    }
    decoder.finish()?;
    Ok(out)
}

#[test]
fn every_corpus_file_decodes_to_its_original() {
    let corpus = corpus();
    assert!(corpus.len() >= 35, "{}", corpus.len());
    for (name, data, expected) in &corpus {
        let out = decompress(data, usize::MAX).unwrap_or_else(|e| panic!("{name}: {e}"));
        if let Some(expected) = expected {
            assert!(out == *expected, "{name}");
        }
    }
}

#[test]
fn every_corpus_file_decodes_identically_at_any_split() {
    for (name, data, _) in corpus() {
        let whole = decompress(&data, usize::MAX).unwrap();
        let chunks: &[usize] = if data.len() > 20_000 {
            &[7, 1000, 4096]
        } else {
            &[1, 2, 3, 5, 64, 4096]
        };
        for &chunk in chunks {
            let out = stream(&data, chunk, u64::MAX).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(out == whole, "{name} at chunks of {chunk}");
        }
    }
}

#[test]
fn output_limits_are_exact() {
    for (name, data, _) in corpus() {
        let len = decompress(&data, usize::MAX).unwrap().len();
        assert_eq!(decompress(&data, len).unwrap().len(), len, "{name}");
        if len > 0 {
            assert_eq!(
                decompress(&data, len - 1),
                Err(Error::OutputLimit),
                "{name}"
            );
            assert_eq!(
                stream(&data, 100, len as u64 - 1),
                Err(Error::OutputLimit),
                "{name}"
            );
        }
    }
}

#[test]
fn truncation_and_trailing_data_are_errors() {
    for (name, data, _) in corpus() {
        if data.len() > 20_000 {
            continue;
        }
        for cut in 0..data.len() {
            assert!(
                decompress(&data[..cut], usize::MAX).is_err(),
                "{name} cut at {cut}"
            );
        }
        let mut extra = data.clone();
        extra.push(0);
        assert_eq!(
            decompress(&extra, usize::MAX),
            Err(Error::TrailingData),
            "{name}"
        );
        let mut decoder = Decoder::new(u64::MAX);
        let mut out = Vec::new();
        decoder.push(&data, &mut out).unwrap();
        assert!(decoder.is_done());
        assert_eq!(decoder.push(b"x", &mut out), Err(Error::TrailingData));
    }
}
