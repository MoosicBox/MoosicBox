//! Content decoding (`Content-Encoding`, RFC 9110 section 8.4) for [`crate::native`]
//! responses, with owned decoders: `switchy_deflate` for `gzip` and `deflate`,
//! `switchy_brotli` for `br` and `switchy_zstd` for `zstd`.

use switchy_http_wire::Headers;

/// The codings this build decodes, in the order `Accept-Encoding` offers them.
const CODINGS: [(&str, bool); 4] = [
    ("gzip", cfg!(feature = "gzip")),
    ("deflate", cfg!(feature = "deflate")),
    ("br", cfg!(feature = "brotli")),
    ("zstd", cfg!(feature = "zstd")),
];

/// The `Accept-Encoding` value offered for the enabled decoders.
pub fn accept_encoding() -> &'static str {
    static VALUE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        CODINGS
            .iter()
            .filter(|(_, enabled)| *enabled)
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(", ")
    });
    &VALUE
}

/// The largest zstd window accepted: RFC 9659 caps HTTP zstd windows at 8 MiB.
#[cfg(feature = "zstd")]
const ZSTD_MAX_WINDOW: u64 = 8 << 20;

/// Input is fed to a decoder in slices of this size, so one call's output stays
/// bounded for DEFLATE (at most about 1032:1); a zstd block or a brotli command can
/// expand further, up to the response's body limit.
const SLICE: usize = 4 * 1024;

/// A decoder for one content coding.
#[derive(Debug)]
pub enum ContentDecoder {
    /// `gzip`, `x-gzip`, or `deflate` (zlib or raw).
    #[cfg(any(feature = "gzip", feature = "deflate"))]
    Deflate(Box<switchy_deflate::Decoder>),
    /// `br`.
    #[cfg(feature = "brotli")]
    Brotli(Box<switchy_brotli::Decoder>),
    /// `zstd`.
    #[cfg(feature = "zstd")]
    Zstd(Box<switchy_zstd::Decoder>),
}

impl ContentDecoder {
    /// A decoder for the response's `Content-Encoding`, if it is one coding this build
    /// can decode. The `Content-Encoding` and `Content-Length` fields are removed then,
    /// since they describe the encoded body.
    pub fn for_headers(headers: &mut Headers) -> Option<Self> {
        let codings: Vec<String> = headers
            .get_all("content-encoding")
            .filter_map(|value| std::str::from_utf8(value).ok())
            .flat_map(|value| value.split(','))
            .map(|coding| coding.trim().to_ascii_lowercase())
            .filter(|coding| !coding.is_empty() && coding != "identity")
            .collect();
        let [coding] = codings.as_slice() else {
            return None;
        };
        let decoder = match coding.as_str() {
            #[cfg(feature = "gzip")]
            "gzip" | "x-gzip" => Self::Deflate(Box::new(switchy_deflate::Decoder::new(
                switchy_deflate::Format::Gzip,
                u64::MAX,
            ))),
            #[cfg(feature = "deflate")]
            "deflate" => Self::Deflate(Box::new(switchy_deflate::Decoder::new(
                switchy_deflate::Format::ZlibOrRaw,
                u64::MAX,
            ))),
            #[cfg(feature = "brotli")]
            "br" => Self::Brotli(Box::new(switchy_brotli::Decoder::new(u64::MAX))),
            #[cfg(feature = "zstd")]
            "zstd" => Self::Zstd(Box::new(switchy_zstd::Decoder::with_options(
                switchy_zstd::Options {
                    max_output: u64::MAX,
                    max_window: ZSTD_MAX_WINDOW,
                },
            ))),
            _ => return None,
        };
        headers.remove("content-encoding");
        headers.remove("content-length");
        Some(decoder)
    }

    /// Decode some of `input`, removing what was used, and return the output (possibly
    /// empty if more input is needed).
    pub fn push(&mut self, input: &mut Vec<u8>) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        while out.is_empty() && !input.is_empty() {
            let take = input.len().min(SLICE);
            match self {
                #[cfg(any(feature = "gzip", feature = "deflate"))]
                Self::Deflate(decoder) => decoder
                    .push(&input[..take], &mut out)
                    .map_err(|e| e.to_string())?,
                #[cfg(feature = "brotli")]
                Self::Brotli(decoder) => decoder
                    .push(&input[..take], &mut out)
                    .map_err(|e| e.to_string())?,
                #[cfg(feature = "zstd")]
                Self::Zstd(decoder) => decoder
                    .push(&input[..take], &mut out)
                    .map_err(|e| e.to_string())?,
            }
            input.drain(..take);
        }
        Ok(out)
    }

    /// The encoded body ended: fail if the decoder's stream did not.
    pub fn finish(&mut self) -> Result<Vec<u8>, String> {
        #[cfg_attr(not(any(feature = "gzip", feature = "deflate")), allow(unused_mut))]
        let mut out = Vec::new();
        match self {
            #[cfg(any(feature = "gzip", feature = "deflate"))]
            Self::Deflate(decoder) => decoder.finish(&mut out).map_err(|e| e.to_string())?,
            #[cfg(feature = "brotli")]
            Self::Brotli(decoder) => decoder.finish().map_err(|e| e.to_string())?,
            #[cfg(feature = "zstd")]
            Self::Zstd(decoder) => decoder.finish().map_err(|e| e.to_string())?,
        }
        Ok(out)
    }
}
