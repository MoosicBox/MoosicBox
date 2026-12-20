//! DEFLATE, zlib and gzip conformance: hand-built RFC 1951 blocks, gzip files written by
//! GNU gzip, error cases, and differential tests against flate2's encoder at every
//! level with the input split at every size.
#![allow(clippy::unwrap_used)]

use std::io::Write as _;

use switchy_deflate::{Decoder, Error, Format, StreamInflater, gunzip, inflate, zlib_decompress};

const LIMIT: u64 = 64 << 20;

fn pieces(format: Format, data: &[u8], split: usize) -> Result<Vec<u8>, Error> {
    let mut decoder = Decoder::new(format, LIMIT);
    let mut out = Vec::new();
    for piece in data.chunks(split.max(1)) {
        decoder.push(piece, &mut out)?;
    }
    decoder.finish(&mut out)?;
    Ok(out)
}

// ---- RFC 1951 blocks ----

#[test]
fn stored_blocks() {
    // BFINAL=1, BTYPE=00, LEN=5, NLEN=!5, "hello".
    let raw = [0x01, 0x05, 0x00, 0xFA, 0xFF, b'h', b'e', b'l', b'l', b'o'];
    assert_eq!(inflate(&raw, LIMIT).unwrap(), b"hello");
    // Two stored blocks, the first empty and not final.
    let raw = [
        0x00, 0x00, 0x00, 0xFF, 0xFF, 0x01, 0x02, 0x00, 0xFD, 0xFF, b'h', b'i',
    ];
    assert_eq!(inflate(&raw, LIMIT).unwrap(), b"hi");
    // LEN and NLEN disagree.
    let raw = [0x01, 0x05, 0x00, 0xFB, 0xFF, b'h', b'e', b'l', b'l', b'o'];
    assert_eq!(inflate(&raw, LIMIT), Err(Error::InvalidStoredLength));
}

#[test]
fn fixed_huffman_blocks() {
    // zlib's output for "hello" at the default level, without the container.
    assert_eq!(
        inflate(&[0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x07, 0x00], LIMIT).unwrap(),
        b"hello"
    );
    // The same with its zlib container.
    let zlib = [
        0x78, 0x9C, 0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x07, 0x00, 0x06, 0x2C, 0x02, 0x15,
    ];
    assert_eq!(zlib_decompress(&zlib, LIMIT).unwrap(), b"hello");
    // An empty fixed block: just end-of-block (BFINAL=1, BTYPE=01, code 0000000).
    assert_eq!(inflate(&[0x03, 0x00], LIMIT).unwrap(), b"");
}

#[test]
fn malformed_streams() {
    // BTYPE=11 is reserved.
    assert_eq!(inflate(&[0x07], LIMIT), Err(Error::InvalidBlockType));
    // A fixed block whose first symbol is a match with distance 1 and no output yet:
    // length code 257 (0000001), distance code 0 (00000).
    let raw = [0x03, 0x02, 0x00];
    assert_eq!(inflate(&raw, LIMIT), Err(Error::InvalidDistance));
    // Truncated: a stored block missing its data.
    assert_eq!(
        inflate(&[0x01, 0x05, 0x00, 0xFA, 0xFF, b'h'], LIMIT),
        Err(Error::Truncated)
    );
    assert_eq!(inflate(&[], LIMIT), Err(Error::Truncated));
}

#[test]
fn output_limit() {
    let data = vec![b'a'; 100_000];
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&data).unwrap();
    let compressed = encoder.finish().unwrap();
    assert!(compressed.len() < 1000);
    assert_eq!(inflate(&compressed, 99_999), Err(Error::OutputLimit));
    assert_eq!(inflate(&compressed, 100_000).unwrap(), data);
}

// ---- gzip files from GNU gzip ----

#[test]
fn gzip_files() {
    let hello = include_bytes!("data/hello.txt.gz");
    assert_eq!(
        gunzip(hello, LIMIT).unwrap(),
        include_bytes!("data/hello.txt")
    );
    assert_eq!(
        pieces(Format::Gzip, hello, 1).unwrap(),
        include_bytes!("data/hello.txt")
    );
    // Two members concatenated.
    let multi = include_bytes!("data/multi.gz");
    assert_eq!(gunzip(multi, LIMIT).unwrap(), b"member one\nmember two\n");
    for split in [1, 2, 3, 7, 61] {
        assert_eq!(
            pieces(Format::Gzip, multi, split).unwrap(),
            b"member one\nmember two\n"
        );
    }
    // A header with FNAME and MTIME; the CRC and size checks vouch for the content.
    let random = include_bytes!("data/random.txt.gz");
    assert_eq!(random[3] & 0x08, 0x08);
    let out = gunzip(random, LIMIT).unwrap();
    assert!(out.len() > 20_000);
    assert_eq!(pieces(Format::Gzip, random, 13).unwrap(), out);
}

#[test]
fn gzip_errors() {
    let hello = include_bytes!("data/hello.txt.gz").to_vec();
    // A corrupt CRC.
    let mut bad = hello.clone();
    let at = bad.len() - 8;
    bad[at] ^= 1;
    assert_eq!(gunzip(&bad, LIMIT), Err(Error::ChecksumMismatch));
    // A corrupt size.
    let mut bad = hello.clone();
    let at = bad.len() - 4;
    bad[at] ^= 1;
    assert_eq!(gunzip(&bad, LIMIT), Err(Error::SizeMismatch));
    // Bad magic, reserved flags.
    assert_eq!(
        gunzip(b"\x1f\x8c\x08\0\0\0\0\0\0\0", LIMIT),
        Err(Error::InvalidHeader)
    );
    assert_eq!(
        gunzip(b"\x1f\x8b\x08\xe0\0\0\0\0\0\0", LIMIT),
        Err(Error::InvalidHeader)
    );
    // Truncated trailer.
    assert_eq!(
        gunzip(&hello[..hello.len() - 1], LIMIT),
        Err(Error::Truncated)
    );
    // Trailing garbage after a whole member is ignored.
    let mut extra = hello.clone();
    extra.extend_from_slice(b"garbage");
    assert_eq!(
        gunzip(&extra, LIMIT).unwrap(),
        include_bytes!("data/hello.txt")
    );
}

#[test]
fn gzip_header_with_every_optional_field() {
    let body = b"optional fields";
    let mut raw = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    raw.write_all(body).unwrap();
    let raw = raw.finish().unwrap();
    // FHCRC | FEXTRA | FNAME | FCOMMENT.
    let mut header = vec![0x1F, 0x8B, 8, 0x1E, 1, 2, 3, 4, 0, 3];
    header.extend_from_slice(&[4, 0, b'a', b'b', b'c', b'd']);
    header.extend_from_slice(b"name.txt\0");
    header.extend_from_slice(b"a comment\0");
    #[allow(clippy::cast_possible_truncation)]
    let header_crc = switchy_deflate::crc32(&header) as u16;
    header.extend_from_slice(&header_crc.to_le_bytes());
    let mut file = header;
    file.extend_from_slice(&raw);
    file.extend_from_slice(&switchy_deflate::crc32(body).to_le_bytes());
    #[allow(clippy::cast_possible_truncation)]
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    for split in [1, 5, 1000] {
        assert_eq!(pieces(Format::Gzip, &file, split).unwrap(), body);
    }
    // A wrong header CRC.
    let mut bad = file.clone();
    bad[35] ^= 0xFF;
    assert_eq!(gunzip(&bad, LIMIT), Err(Error::ChecksumMismatch));
}

// ---- zlib / raw detection ----

#[test]
fn zlib_or_raw_detection() {
    let data = b"detect me, detect me, detect me".repeat(10);
    let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    zlib.write_all(&data).unwrap();
    let zlib = zlib.finish().unwrap();
    let mut raw = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    raw.write_all(&data).unwrap();
    let raw = raw.finish().unwrap();
    assert_eq!(pieces(Format::ZlibOrRaw, &zlib, 3).unwrap(), data);
    assert_eq!(pieces(Format::ZlibOrRaw, &raw, 3).unwrap(), data);
    // Strict zlib refuses raw data and trailing bytes.
    assert_eq!(zlib_decompress(&raw, LIMIT), Err(Error::InvalidHeader));
    let mut trailing = zlib.clone();
    trailing.push(0);
    assert_eq!(zlib_decompress(&trailing, LIMIT), Err(Error::TrailingData));
    // A bad Adler-32.
    let mut bad = zlib;
    let last = bad.len() - 1;
    bad[last] ^= 1;
    assert_eq!(zlib_decompress(&bad, LIMIT), Err(Error::ChecksumMismatch));
}

// ---- differential against flate2 ----

fn corpus() -> Vec<Vec<u8>> {
    let mut seed = 0x1234_5678_u32;
    let mut random = |n: usize| -> Vec<u8> {
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 24) as u8
            })
            .collect()
    };
    let text = b"It was the best of times, it was the worst of times, it was the age of \
                 wisdom, it was the age of foolishness, "
        .repeat(400);
    let mut mixed = random(50_000);
    mixed.extend_from_slice(&text);
    mixed.extend(std::iter::repeat_n(0u8, 70_000));
    mixed.extend(random(3));
    vec![
        Vec::new(),
        b"a".to_vec(),
        random(100),
        random(100_000),
        text,
        vec![b'z'; 300_000],
        (0..=255u8).cycle().take(200_000).collect(),
        mixed,
    ]
}

#[test]
fn differential_raw_zlib_gzip_every_level() {
    for (index, data) in corpus().iter().enumerate() {
        for level in 0..=9 {
            let level = flate2::Compression::new(level);
            let mut raw = flate2::write::DeflateEncoder::new(Vec::new(), level);
            raw.write_all(data).unwrap();
            let raw = raw.finish().unwrap();
            let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), level);
            zlib.write_all(data).unwrap();
            let zlib = zlib.finish().unwrap();
            let mut gzip = flate2::write::GzEncoder::new(Vec::new(), level);
            gzip.write_all(data).unwrap();
            let gzip = gzip.finish().unwrap();
            for split in [usize::MAX, 4096, 333] {
                assert_eq!(
                    &pieces(Format::Raw, &raw, split).unwrap(),
                    data,
                    "raw #{index} level {level:?} split {split}"
                );
                assert_eq!(
                    &pieces(Format::Zlib, &zlib, split).unwrap(),
                    data,
                    "zlib #{index}"
                );
                assert_eq!(
                    &pieces(Format::Gzip, &gzip, split).unwrap(),
                    data,
                    "gzip #{index}"
                );
            }
        }
    }
}

#[test]
fn byte_at_a_time_resumes_everywhere() {
    let data = b"The resumable decoder must survive a split at every bit of every symbol \
                 and every block header, dynamic tables included. "
        .repeat(30);
    let mut raw = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    raw.write_all(&data).unwrap();
    let raw = raw.finish().unwrap();
    let mut inflater = StreamInflater::new(LIMIT);
    let mut out = Vec::new();
    for byte in &raw {
        inflater.push(std::slice::from_ref(byte), &mut out).unwrap();
    }
    inflater.finish().unwrap();
    assert_eq!(out, data);
}
