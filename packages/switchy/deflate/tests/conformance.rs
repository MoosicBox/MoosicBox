//! RFC 1950/1951/1952 conformance: hand-assembled streams for each block type and each
//! way a stream can be malformed, and compression round trips.

use switchy_deflate::{Deflater, Format, InflateError, Level, compress, decompress};

/// Bits in DEFLATE order: values LSB first, Huffman codes MSB first.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    count: usize,
}

impl Bits {
    fn value(&mut self, value: u32, n: usize) -> &mut Self {
        for i in 0..n {
            if self.count.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (value >> i) & 1 == 1 {
                *self.bytes.last_mut().unwrap() |= 1 << (self.count % 8);
            }
            self.count += 1;
        }
        self
    }

    fn code(&mut self, code: u32, n: usize) -> &mut Self {
        for i in (0..n).rev() {
            self.value((code >> i) & 1, 1);
        }
        self
    }

    /// A symbol of the fixed literal/length code.
    fn fixed(&mut self, symbol: u32) -> &mut Self {
        match symbol {
            0..=143 => self.code(0x30 + symbol, 8),
            144..=255 => self.code(0x190 + symbol - 144, 9),
            256..=279 => self.code(symbol - 256, 7),
            _ => self.code(0xc0 + symbol - 280, 8),
        }
    }

    fn done(&self) -> Vec<u8> {
        self.bytes.clone()
    }
}

fn raw(stream: &[u8]) -> Result<Vec<u8>, InflateError> {
    decompress(Format::Raw, stream, 1 << 20)
}

#[test]
fn stored_blocks() {
    assert_eq!(raw(b"\x01\x05\x00\xfa\xffhello").unwrap(), b"hello");
    // Two blocks, the first empty and not final.
    assert_eq!(
        raw(b"\x00\x00\x00\xff\xff\x01\x02\x00\xfd\xffhi").unwrap(),
        b"hi"
    );
    assert_eq!(
        raw(b"\x01\x05\x00\xfa\xfehello"),
        Err(InflateError::StoredLength)
    );
    assert_eq!(
        raw(b"\x01\x05\x00\xfa\xffhell"),
        Err(InflateError::Truncated)
    );
}

#[test]
fn fixed_blocks() {
    // "abc" then a three-byte match two back: "abcbcb".
    let stream = Bits::default()
        .value(1, 1)
        .value(1, 2)
        .fixed(u32::from(b'a'))
        .fixed(u32::from(b'b'))
        .fixed(u32::from(b'c'))
        .fixed(257)
        .code(1, 5)
        .fixed(256)
        .done();
    assert_eq!(raw(&stream).unwrap(), b"abcbcb");
    let mut long = Bits::default();
    long.value(1, 1)
        .value(1, 2)
        .fixed(u32::from(b'z'))
        .fixed(285)
        .code(0, 5);
    long.fixed(256);
    assert_eq!(raw(&long.done()).unwrap(), vec![b'z'; 259]);
}

#[test]
fn reserved_symbols_and_bad_distances_are_rejected() {
    let header = || {
        let mut bits = Bits::default();
        bits.value(1, 1).value(1, 2);
        bits
    };
    assert_eq!(raw(&header().fixed(286).done()), Err(InflateError::Symbol));
    assert_eq!(
        raw(&header()
            .fixed(u32::from(b'a'))
            .fixed(257)
            .code(30, 5)
            .done()),
        Err(InflateError::Symbol)
    );
    assert_eq!(
        raw(&header()
            .fixed(u32::from(b'a'))
            .fixed(257)
            .code(1, 5)
            .fixed(256)
            .done()),
        Err(InflateError::Distance)
    );
    assert_eq!(raw(&[0x07]), Err(InflateError::BlockType));
    assert_eq!(raw(&[]), Err(InflateError::Truncated));
}

/// A dynamic block header for the given code length code lengths (in transmission order).
fn dynamic(hlit: u32, hdist: u32, code_lengths: &[u32]) -> Bits {
    let mut bits = Bits::default();
    bits.value(1, 1).value(2, 2).value(hlit, 5).value(hdist, 5);
    bits.value(code_lengths.len() as u32 - 4, 4);
    for &l in code_lengths {
        bits.value(l, 3);
    }
    bits
}

#[test]
fn malformed_dynamic_headers_are_rejected() {
    // Four one-bit codes: over-subscribed.
    assert_eq!(
        raw(&dynamic(0, 0, &[1, 1, 1, 1]).done()),
        Err(InflateError::Codes)
    );
    // One one-bit code length code (symbol 18): incomplete, which RFC 1951 forbids here.
    assert_eq!(
        raw(&dynamic(0, 0, &[0, 0, 1, 0]).done()),
        Err(InflateError::Codes)
    );
    // Code length code: 16 and 17 with one bit each. Starting with 16 repeats nothing.
    assert_eq!(
        raw(&dynamic(0, 0, &[1, 1, 0, 0]).code(0, 1).value(0, 2).done()),
        Err(InflateError::Codes)
    );
    // Only zeros (via 17 repeated): no end-of-block code.
    let mut zeros = dynamic(0, 0, &[1, 1, 0, 0]);
    for _ in 0..25 {
        zeros.code(1, 1).value(7, 3);
    }
    zeros.code(1, 1).value(5, 3);
    assert_eq!(raw(&zeros.done()), Err(InflateError::Codes));
}

#[test]
fn single_and_empty_distance_codes_are_valid() {
    for distance_code in [false, true] {
        // Code length code: 18 one bit (0), 0 and 1 two bits (10, 11). Symbol 1 is the 18th
        // in transmission order.
        let mut code_lengths = vec![0; 18];
        code_lengths[2] = 1;
        code_lengths[3] = 2;
        code_lengths[17] = 2;
        let mut bits = dynamic(0, 0, &code_lengths);
        let zeros = |bits: &mut Bits, n: u32| {
            bits.code(0, 1).value(n - 11, 7);
        };
        zeros(&mut bits, 97);
        bits.code(3, 2); // 'a'
        zeros(&mut bits, 138);
        zeros(&mut bits, 20);
        bits.code(3, 2); // end of block
        bits.code(if distance_code { 3 } else { 2 }, 2);
        // 'a' is 0 and end-of-block 1, one bit each.
        bits.code(0, 1).code(0, 1).code(1, 1);
        assert_eq!(
            raw(&bits.done()).unwrap(),
            b"aa",
            "distance code {distance_code}"
        );
    }
}

#[test]
fn zlib_and_gzip_framing() {
    let data = b"framed data, framed data, framed data";
    let zlib = compress(Format::Zlib, Level::Balanced, data);
    assert_eq!(decompress(Format::Zlib, &zlib, 100).unwrap(), data);
    // 0x7820 passes the header check but asks for a preset dictionary.
    let mut dictionary = zlib.clone();
    dictionary[..2].copy_from_slice(&[0x78, 0x20]);
    assert_eq!(
        decompress(Format::Zlib, &dictionary, 100),
        Err(InflateError::Header)
    );
    let mut check = zlib.clone();
    check[1] ^= 1;
    assert_eq!(
        decompress(Format::Zlib, &check, 100),
        Err(InflateError::Header)
    );
    let mut adler = zlib.clone();
    *adler.last_mut().unwrap() ^= 1;
    assert_eq!(
        decompress(Format::Zlib, &adler, 100),
        Err(InflateError::Checksum)
    );

    let gzip = compress(Format::Gzip, Level::Fast, data);
    assert_eq!(decompress(Format::Gzip, &gzip, 100).unwrap(), data);
    for (offset, error) in [
        (0, InflateError::Header),
        (8, InflateError::Checksum),
        (4, InflateError::Checksum),
    ] {
        let mut bad = gzip.clone();
        let at = if offset == 0 { 0 } else { bad.len() - offset };
        bad[at] ^= 1;
        assert_eq!(
            decompress(Format::Gzip, &bad, 100),
            Err(error),
            "offset {offset}"
        );
    }
    // Optional header fields: extra, name, comment and header CRC.
    let mut fields = vec![0x1f, 0x8b, 8, 0x1e, 0, 0, 0, 0, 0, 3, 2, 0, b'x', b'y'];
    fields.extend_from_slice(b"name\0comment\0\x12\x34");
    fields.extend_from_slice(&gzip[10..]);
    assert_eq!(decompress(Format::Gzip, &fields, 100).unwrap(), data);
}

#[test]
fn every_truncation_is_an_error_and_limits_are_exact() {
    let data: Vec<u8> = (0..5000_u32).map(|i| (i * i / 7) as u8).collect();
    for level in [Level::RunLength, Level::Fast, Level::Balanced] {
        let stream = compress(Format::Zlib, level, &data);
        for len in 0..stream.len() {
            assert!(
                decompress(Format::Zlib, &stream[..len], 1 << 20).is_err(),
                "{level:?} {len}"
            );
        }
        assert_eq!(decompress(Format::Zlib, &stream, data.len()).unwrap(), data);
        assert_eq!(
            decompress(Format::Zlib, &stream, data.len() - 1),
            Err(InflateError::Limit)
        );
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let mut seed = 7_u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let text: Vec<u8> = (0..60_000)
        .map(|_| {
            let words = b"the quick brown fox jumps over a lazy dog\n";
            words[next() as usize % words.len()]
        })
        .collect();
    let noise: Vec<u8> = (0..70_000).map(|_| next() as u8).collect();
    let mut far = noise[..20_000].to_vec();
    far.extend(std::iter::repeat_n(9, 40_000));
    far.extend_from_slice(&noise[..20_000]);
    let rows: Vec<u8> = (0..150_000_u32)
        .map(|i| {
            if (i / 997) % 4 == 0 {
                0
            } else {
                (next() % 5) as u8
            }
        })
        .collect();
    vec![
        Vec::new(),
        vec![42],
        vec![0; 100_000],
        text,
        noise,
        far,
        rows,
    ]
}

#[test]
fn compression_round_trips_at_every_level_and_write_size() {
    for data in corpus() {
        for level in [Level::RunLength, Level::Fast, Level::Balanced] {
            for format in [Format::Raw, Format::Zlib, Format::Gzip] {
                let whole = compress(format, level, &data);
                let decoded = decompress(format, &whole, data.len())
                    .unwrap_or_else(|e| panic!("{level:?} {format:?} {} bytes: {e}", data.len()));
                assert_eq!(decoded, data);
                // Never much worse than storing.
                assert!(
                    whole.len() <= data.len() + data.len() / 1000 + 32,
                    "{level:?}"
                );
                for piece in [1, 999, 65_536] {
                    if data.len() / piece > 20_000 {
                        continue;
                    }
                    let mut deflater = Deflater::new(format, level);
                    let mut out = Vec::new();
                    for chunk in data.chunks(piece) {
                        deflater.write(chunk, &mut out);
                    }
                    deflater.finish(&mut out);
                    assert_eq!(
                        decompress(format, &out, data.len()).unwrap(),
                        data,
                        "{level:?} {piece}"
                    );
                }
            }
        }
    }
}
