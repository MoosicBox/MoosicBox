//! Generates `src/dictionary.bin` and `src/tables.rs` from the text of RFC 7932
//! (`tests/data/rfc7932.txt`): the static dictionary (Appendix A), the word
//! transforms (Appendix B) and the literal context lookup tables (section 7.1),
//! each checked against the CRC-32 the RFC gives for it.
//!
//! `committed_tables_are_current` fails if the committed files differ from what the
//! RFC text produces; regenerate them with
//! `cargo test -p switchy_brotli --test generate -- --ignored`.

use std::fmt::Write as _;
use std::path::PathBuf;

const RFC: &str = include_str!("data/rfc7932.txt");

/// The RFC's text without page footers and headers.
fn lines() -> impl Iterator<Item = &'static str> {
    RFC.lines()
        .filter(|line| !line.starts_with("Alakuijala & Szabadka") && !line.starts_with("RFC 7932"))
}

/// Appendix C's CRC-32.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in bytes {
        let mut c = (crc ^ u32::from(byte)) & 0xff;
        for _ in 0..8 {
            c = if c & 1 == 1 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        crc = c ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

fn lut(name: &str) -> Vec<u8> {
    let header = format!("{name} :=");
    let mut values = Vec::new();
    let mut lines = lines().skip_while(|line| line.trim() != header).skip(1);
    while values.len() < 256 {
        let line = lines.next().expect("table ends early");
        values.extend(
            line.split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| v.parse::<u8>().expect("table value")),
        );
    }
    assert_eq!(values.len(), 256, "{name}");
    values
}

fn dictionary() -> Vec<u8> {
    let mut bytes = Vec::new();
    let start = lines()
        .position(|line| line.contains("0x5136cb04."))
        .expect("Appendix A");
    for line in lines().skip(start + 1) {
        let line = line.trim();
        if line.starts_with("The number of words") {
            break;
        }
        if line.is_empty() {
            continue;
        }
        assert!(line.len() % 2 == 0 && line.bytes().all(|b| b.is_ascii_hexdigit()));
        for pair in line.as_bytes().chunks(2) {
            let pair = std::str::from_utf8(pair).unwrap();
            bytes.push(u8::from_str_radix(pair, 16).unwrap());
        }
    }
    bytes
}

/// A C string literal starting at the front of `text`: its bytes and the rest of `text`.
fn c_string(text: &str) -> (Vec<u8>, &str) {
    let text = text.trim_start();
    let body = text.strip_prefix('"').expect("string literal");
    let mut out = Vec::new();
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return (out, &body[i + 1..]),
            '\\' => match chars.next().expect("escape").1 {
                'n' => out.push(b'\n'),
                't' => out.push(b'\t'),
                'x' => {
                    let hex: String = (0..2).map(|_| chars.next().unwrap().1).collect();
                    out.push(u8::from_str_radix(&hex, 16).unwrap());
                }
                other => out.push(u8::try_from(other).unwrap()),
            },
            other => {
                let mut buf = [0; 4];
                out.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    panic!("unterminated string literal");
}

/// The elementary transform's number as Appendix B defines it for the check value.
fn kind(name: &str) -> u8 {
    match name {
        "Identity" => 0,
        "FermentFirst" => 1,
        "FermentAll" => 2,
        _ => {
            let (base, k) = if let Some(k) = name.strip_prefix("OmitFirst") {
                (2, k)
            } else {
                (11, name.strip_prefix("OmitLast").expect("transform name"))
            };
            base + k.parse::<u8>().unwrap()
        }
    }
}

fn transforms() -> Vec<(Vec<u8>, u8, Vec<u8>)> {
    let mut out = Vec::new();
    for line in lines()
        .skip_while(|line| !line.starts_with("Appendix B."))
        .take_while(|line| !line.starts_with("Appendix C."))
    {
        let trimmed = line.trim_start();
        let Some((id, rest)) = trimmed.split_once(' ') else {
            continue;
        };
        let Ok(id) = id.parse::<usize>() else {
            continue;
        };
        if !rest.trim_start().starts_with('"') {
            continue;
        }
        assert_eq!(id, out.len());
        let (prefix, rest) = c_string(rest);
        let rest = rest.trim_start();
        let (name, rest) = rest.split_once(' ').unwrap();
        let (suffix, rest) = c_string(rest);
        assert!(rest.trim().is_empty());
        out.push((prefix, kind(name), suffix));
    }
    out
}

fn byte_string(bytes: &[u8]) -> String {
    format!("b\"{}\"", bytes.escape_ascii())
}

fn tables_source() -> String {
    let mut src = String::from(
        "//! Generated by `tests/generate.rs` from the text of RFC 7932; do not edit.\n\n",
    );
    for (name, doc) in [
        ("Lut0", "UTF8 context: the contribution of the last byte."),
        (
            "Lut1",
            "UTF8 context: the contribution of the second-to-last byte.",
        ),
        ("Lut2", "Signed context: the class of a byte."),
    ] {
        let values = lut(name);
        writeln!(src, "/// {doc}").unwrap();
        writeln!(src, "#[rustfmt::skip]").unwrap();
        writeln!(src, "pub const {}: [u8; 256] = [", name.to_uppercase()).unwrap();
        for row in values.chunks(16) {
            let row: Vec<String> = row.iter().map(u8::to_string).collect();
            writeln!(src, "    {},", row.join(", ")).unwrap();
        }
        src.push_str("];\n\n");
    }
    let transforms = transforms();
    src.push_str(
        "/// The word transforms: prefix, elementary transform (0 identity, 1 ferment first,\n\
         /// 2 ferment all, 3..=11 omit first 1..=9, 12..=20 omit last 1..=9) and suffix.\n",
    );
    src.push_str("#[rustfmt::skip]\n");
    writeln!(
        src,
        "pub const TRANSFORMS: [(&[u8], u8, &[u8]); {}] = [",
        transforms.len()
    )
    .unwrap();
    for (prefix, kind, suffix) in &transforms {
        writeln!(
            src,
            "    ({}, {kind}, {}),",
            byte_string(prefix),
            byte_string(suffix)
        )
        .unwrap();
    }
    src.push_str("];\n");
    src
}

fn src_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

#[test]
fn rfc_tables_match_their_check_values() {
    for (name, crc) in [
        ("Lut0", 0x8e91_efb7),
        ("Lut1", 0xd01a_32f4),
        ("Lut2", 0x0dd7_a0d6),
    ] {
        assert_eq!(crc32(&lut(name)), crc, "{name}");
    }
    let dictionary = dictionary();
    assert_eq!(dictionary.len(), 122_784);
    assert_eq!(crc32(&dictionary), 0x5136_cb04);
    let transforms = transforms();
    assert_eq!(transforms.len(), 121);
    let mut sequence = Vec::new();
    for (prefix, kind, suffix) in &transforms {
        sequence.extend_from_slice(prefix);
        sequence.push(0);
        sequence.push(*kind);
        sequence.extend_from_slice(suffix);
        sequence.push(0);
    }
    assert_eq!(sequence.len(), 648);
    assert_eq!(crc32(&sequence), 0x3d96_5f81);
}

#[test]
fn committed_tables_are_current() {
    let dictionary = std::fs::read(src_dir().join("dictionary.bin")).unwrap();
    assert!(
        dictionary == self::dictionary(),
        "src/dictionary.bin is stale"
    );
    let tables = std::fs::read_to_string(src_dir().join("tables.rs")).unwrap();
    assert!(tables == tables_source(), "src/tables.rs is stale");
}

#[test]
#[ignore = "writes src/dictionary.bin and src/tables.rs"]
fn regenerate() {
    std::fs::write(src_dir().join("dictionary.bin"), dictionary()).unwrap();
    std::fs::write(src_dir().join("tables.rs"), tables_source()).unwrap();
}
