//! Differential checks against streams and outcomes frozen from zlib and flate2
//! (`tools/codec-reference`): every fixture stream, and deterministic corruptions of each.

use std::path::Path;

use switchy_deflate::{Format, InflateError, Inflater, Status, decompress, inflate::HISTORY};

fn fixtures() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
}

fn format(name: &str) -> Format {
    if name.ends_with(".gz") {
        Format::Gzip
    } else if name.ends_with(".deflate") {
        Format::Raw
    } else {
        Format::Zlib
    }
}

fn digest(data: &[u8]) -> String {
    switchy_digest::sha256_hex(data)
}

/// The reference tool's `mutate`, which produced `mutations.tsv`.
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
    let pos = (next() % out.len() as u64) as usize;
    match kind {
        0 => out[pos] ^= 1 << (next() % 8),
        1 => out.truncate(pos),
        _ => out[pos] = next() as u8,
    }
    out
}

fn outcome(name: &str, data: &[u8]) -> String {
    match decompress(format(name), data, usize::MAX) {
        Ok(out) => format!("ok\t{}\t{}", out.len(), digest(&out)),
        Err(_) => "error".to_owned(),
    }
}

/// Decompress through an output buffer of `step` bytes beyond the history it recycles.
fn inflate_in_steps(format: Format, input: &[u8], step: usize) -> Result<Vec<u8>, InflateError> {
    let mut inflater = Inflater::new(format);
    let mut window = vec![0; HISTORY + step];
    let mut filled = 0;
    let mut out = Vec::new();
    loop {
        let start = filled;
        let status = inflater.inflate(input, &mut window, &mut filled)?;
        out.extend_from_slice(&window[start..filled]);
        if status == Status::Done {
            return Ok(out);
        }
        if filled == window.len() {
            window.copy_within(filled - HISTORY..filled, 0);
            filled = HISTORY;
        }
    }
}

fn read(name: &str) -> String {
    std::fs::read_to_string(fixtures().join(name)).unwrap()
}

#[test]
fn fixture_streams_decode_to_the_reference_output() {
    let mut checked = 0;
    for line in read("expected.tsv").lines() {
        let (name, expected) = line.split_once('\t').unwrap();
        let data = std::fs::read(fixtures().join(name)).unwrap();
        assert_eq!(outcome(name, &data), expected, "{name}");
        let whole = decompress(format(name), &data, usize::MAX);
        for step in [1, 7, 300, 40_000] {
            assert_eq!(
                inflate_in_steps(format(name), &data, step),
                whole,
                "{name} in steps of {step}"
            );
        }
        checked += 1;
    }
    assert!(checked >= 60);
}

#[test]
fn corrupted_streams_are_accepted_or_rejected_like_the_reference() {
    let mut cache = std::collections::HashMap::new();
    let mut mismatches = Vec::new();
    for line in read("mutations.tsv").lines() {
        let mut fields = line.splitn(3, '\t');
        let (name, index, expected) = (
            fields.next().unwrap(),
            fields.next().unwrap().parse().unwrap(),
            fields.next().unwrap(),
        );
        let data = cache
            .entry(name.to_owned())
            .or_insert_with(|| std::fs::read(fixtures().join(name)).unwrap());
        let actual = outcome(name, &mutate(data, index));
        // flate2 reads bare DEFLATE leniently: it ends quietly where the input ends and
        // copies matches reaching back before the stream's start. Both are errors here (and
        // no BMUX reader takes bare DEFLATE); what is accepted must still agree.
        let lenient_reference = format(name) == Format::Raw && actual == "error";
        if actual != expected && !lenient_reference {
            mismatches.push(format!(
                "{name} #{index}: reference {expected}, ours {actual}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
