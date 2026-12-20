//! Loading the vendored (gzip-compressed, comment-stripped) Unicode data files.
#![allow(dead_code)]

use std::path::Path;

/// The decompressed text of `tests/data/<name>.gz`.
pub fn data(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(format!("{name}.gz"));
    let packed = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let bytes = switchy_deflate::gunzip(&packed, 64 << 20).expect("gunzip");
    String::from_utf8(bytes).expect("UTF-8")
}

/// The Unicode version in a UCD file's first line (`# Name-18.0.0.txt`).
pub fn version(text: &str) -> &str {
    let first = text.lines().next().unwrap_or("");
    first
        .rsplit('-')
        .next()
        .unwrap_or("")
        .trim_end_matches(".txt")
}

pub fn hex_string(field: &str) -> String {
    field
        .split_whitespace()
        .map(|h| char::from_u32(u32::from_str_radix(h, 16).unwrap()).unwrap())
        .collect()
}

/// Yields `(first, last, fields)` for each data line of a UCD-style file.
pub fn ucd_lines(text: &str) -> impl Iterator<Item = (u32, u32, Vec<&str>)> {
    text.lines().filter_map(|line| {
        let data = line.split('#').next().unwrap_or("").trim();
        if data.is_empty() {
            return None;
        }
        let mut fields = data.split(';').map(str::trim);
        let range = fields.next()?;
        let hex = |s: &str| u32::from_str_radix(s, 16).unwrap();
        let (first, last) = range
            .split_once("..")
            .map_or_else(|| (hex(range), hex(range)), |(a, b)| (hex(a), hex(b)));
        Some((first, last, fields.collect()))
    })
}

/// Every Unicode scalar value.
pub fn scalars() -> impl Iterator<Item = char> {
    (0..=0x10_FFFF).filter_map(char::from_u32)
}
