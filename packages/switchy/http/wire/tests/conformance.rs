//! HTTP/1.1 conformance: RFC 9110 / 9112 message syntax, framing and request smuggling
//! defences, chunked coding, URLs (RFC 3986) and redirects.
#![allow(clippy::unwrap_used)]

use switchy_http_wire::{
    BodyDecoder, BodyKind, ChunkedDecoder, Error, HeadReader, Headers, Limits, Parsed, Request,
    Response, Url, Version, encode_chunk, encode_last_chunk, encode_trailers, keep_alive,
    parse_request, parse_response, redirect, request_body, response_body,
};

fn request(raw: &[u8]) -> Result<Request, Error> {
    match parse_request(raw, &Limits::DEFAULT)? {
        Parsed::Complete(request, used) => {
            assert_eq!(used, raw.len(), "the whole head is consumed");
            Ok(request)
        }
        Parsed::Partial => panic!("partial: {}", String::from_utf8_lossy(raw)),
    }
}

fn response(raw: &[u8]) -> Result<Response, Error> {
    match parse_response(raw, &Limits::DEFAULT)? {
        Parsed::Complete(response, _) => Ok(response),
        Parsed::Partial => panic!("partial"),
    }
}

fn framing(raw: &[u8]) -> Result<BodyKind, Error> {
    request_body(&request(raw)?)
}

// ---- request line (RFC 9112 section 3) ----

#[test]
fn parses_a_simple_request() {
    let parsed =
        request(b"GET /index.html?q=1 HTTP/1.1\r\nHost: example.com\r\nAccept: */*\r\n\r\n")
            .unwrap();
    assert_eq!(parsed.method, "GET");
    assert_eq!(parsed.target, "/index.html?q=1");
    assert_eq!(parsed.version, Version::Http11);
    assert_eq!(parsed.headers.get("host"), Some("example.com"));
    assert_eq!(parsed.headers.get("ACCEPT"), Some("*/*"));
}

#[test]
fn partial_heads_wait_for_more_bytes() {
    let full = b"GET / HTTP/1.1\r\nHost: a\r\n\r\n";
    for end in 0..full.len() {
        assert_eq!(
            parse_request(&full[..end], &Limits::DEFAULT),
            Ok(Parsed::Partial),
            "prefix of {end} bytes"
        );
    }
    assert!(matches!(
        parse_request(full, &Limits::DEFAULT),
        Ok(Parsed::Complete(_, 27))
    ));
}

/// What a reader finds when `raw` comes one byte at a time, and after how many bytes.
fn in_pieces<T>(
    raw: &[u8],
    limits: Limits,
    read: impl Fn(&mut HeadReader, &[u8]) -> Result<Parsed<T>, Error>,
) -> (Result<Parsed<T>, Error>, usize) {
    let mut reader = HeadReader::new(limits);
    for end in 0..=raw.len() {
        match read(&mut reader, &raw[..end]) {
            Ok(Parsed::Partial) => {}
            found => return (found, end),
        }
    }
    (Ok(Parsed::Partial), raw.len())
}

#[test]
fn heads_in_pieces_are_read_as_whole_ones() {
    let limits = Limits {
        max_head_bytes: 80,
        ..Limits::DEFAULT
    };
    for raw in [
        &b"GET / HTTP/1.1\r\nHost: a\r\n\r\n"[..],
        b"\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\nX: y\r\n\r\nbody\r\n\r\n",
        b"\r\n\nGET / HTTP/1.1\r\nHost: a\r\n\r\n",
        b"\r\n\r\r\nGET / HTTP/1.1\r\nHost: a\r\n\r\n",
        b"GET / HTTP/1.1\nHost: a\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost: a\rb\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost a\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost: a\r\nX: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        &b"\r\n".repeat(50),
        b"HTTP/1.1 200 OK\r\nA: b\r\n c\r\n\r\nbody",
        b"\r\nHTTP/1.1 200 OK\r\n\r\n",
    ] {
        let text = String::from_utf8_lossy(raw);
        let (found, at) = in_pieces(raw, limits, HeadReader::request);
        assert_eq!(found, parse_request(&raw[..at], &limits), "{text}");
        if at < raw.len() {
            assert_eq!(found, parse_request(raw, &limits), "{text}");
        }
        let (found, at) = in_pieces(raw, limits, HeadReader::response);
        assert_eq!(found, parse_response(&raw[..at], &limits), "{text}");
        if at < raw.len() {
            assert_eq!(found, parse_response(raw, &limits), "{text}");
        }
    }
}

#[test]
fn a_reader_reads_one_head_after_the_other() {
    let mut reader = HeadReader::new(Limits::DEFAULT);
    let mut buffer = Vec::new();
    let mut targets = Vec::new();
    for piece in b"GET /1 HTTP/1.1\r\nHost: a\r\n\r\n\r\nGET /22 HTTP/1.1\r\nHost: a\r\n\r\nGET /3 HTTP/1.0\r\n\r\n".chunks(7) {
        buffer.extend_from_slice(piece);
        while let Parsed::Complete(request, used) = reader.request(&buffer).unwrap() {
            targets.push(request.target);
            buffer.drain(..used);
        }
    }
    assert_eq!(targets, ["/1", "/22", "/3"]);
}

#[test]
fn a_long_head_in_small_pieces_takes_no_long_time() {
    // (From the start each time, these would be 500 000 000 000 bytes to look at.)
    let mut raw = b"GET / HTTP/1.1\r\nHost: a\r\nX: ".to_vec();
    raw.resize(1024 * 1024, b'x');
    raw.extend_from_slice(b"\r\n\r\n");
    let limits = Limits {
        max_head_bytes: raw.len(),
        ..Limits::DEFAULT
    };
    let (found, at) = in_pieces(&raw, limits, HeadReader::request);
    assert!(matches!(found, Ok(Parsed::Complete(..))));
    assert_eq!(at, raw.len());
}

#[test]
fn bytes_after_the_head_are_left_for_the_body() {
    let raw = b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\n\r\nabc";
    let Ok(Parsed::Complete(_, used)) = parse_request(raw, &Limits::DEFAULT) else {
        panic!()
    };
    assert_eq!(&raw[used..], b"abc");
}

#[test]
fn leading_empty_lines_before_the_request_line_are_ignored() {
    let raw = b"\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\n\r\n";
    let Ok(Parsed::Complete(parsed, used)) = parse_request(raw, &Limits::DEFAULT) else {
        panic!()
    };
    assert_eq!(parsed.method, "GET");
    assert_eq!(used, raw.len());
}

#[test]
fn malformed_request_lines_are_rejected() {
    for raw in [
        &b"GET  / HTTP/1.1\r\nHost: a\r\n\r\n"[..],
        b"GET / HTTP/1.1 extra\r\nHost: a\r\n\r\n",
        b"GET /\r\nHost: a\r\n\r\n",
        b" GET / HTTP/1.1\r\nHost: a\r\n\r\n",
        b"GET / http/1.1\r\nHost: a\r\n\r\n",
        b"GET / HTTP/1.1 \r\nHost: a\r\n\r\n",
        b"GET\t/ HTTP/1.1\r\nHost: a\r\n\r\n",
    ] {
        assert!(request(raw).is_err(), "{}", String::from_utf8_lossy(raw));
    }
    assert_eq!(
        request(b"G(T / HTTP/1.1\r\nHost: a\r\n\r\n"),
        Err(Error::InvalidMethod)
    );
    assert_eq!(
        request(b"GET /\x7f HTTP/1.1\r\nHost: a\r\n\r\n"),
        Err(Error::InvalidTarget)
    );
    assert_eq!(
        request(b"GET /\xff HTTP/1.1\r\nHost: a\r\n\r\n"),
        Err(Error::InvalidTarget)
    );
}

#[test]
fn unsupported_versions_get_505() {
    let error = request(b"GET / HTTP/2.0\r\nHost: a\r\n\r\n").unwrap_err();
    assert_eq!(error, Error::UnsupportedVersion);
    assert_eq!(error.status(), 505);
    assert_eq!(
        request(b"GET / HTTP/1.2\r\nHost: a\r\n\r\n"),
        Err(Error::UnsupportedVersion)
    );
}

#[test]
fn http11_requires_exactly_one_host() {
    assert_eq!(request(b"GET / HTTP/1.1\r\n\r\n"), Err(Error::HostField));
    assert_eq!(
        request(b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n"),
        Err(Error::HostField)
    );
    // HTTP/1.0 predates Host.
    assert!(request(b"GET / HTTP/1.0\r\n\r\n").is_ok());
}

// ---- line endings and field syntax (RFC 9112 sections 2.2, 5) ----

#[test]
fn hosts_can_be_optional() {
    let read = |raw: &[u8]| {
        let mut reader = HeadReader::new(Limits::DEFAULT).host_optional();
        reader.request(raw).map(|_| ())
    };
    assert_eq!(read(b"GET / HTTP/1.1\r\n\r\n"), Ok(()));
    let two = b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n";
    assert_eq!(read(two), Err(Error::HostField));
}

#[test]
fn bare_lf_and_bare_cr_are_rejected() {
    for raw in [
        &b"GET / HTTP/1.1\nHost: a\r\n\r\n"[..],
        b"GET / HTTP/1.1\r\nHost: a\n\r\n",
        b"GET / HTTP/1.1\r\nHost: a\r\n\n",
        b"GET / HTTP/1.1\r\nHost: a\rX: b\r\n\r\n",
        b"\nGET / HTTP/1.1\r\nHost: a\r\n\r\n",
    ] {
        assert_eq!(
            parse_request(raw, &Limits::DEFAULT),
            Err(Error::BareLineEnding),
            "{raw:?}"
        );
    }
    assert_eq!(
        parse_response(b"HTTP/1.1 200 OK\nA: b\r\n\r\n", &Limits::DEFAULT),
        Err(Error::BareLineEnding)
    );
}

#[test]
fn whitespace_before_the_colon_is_rejected() {
    // RFC 9112 section 5.1: must be rejected with 400 (a classic smuggling vector).
    for raw in [
        &b"GET / HTTP/1.1\r\nHost : a\r\n\r\n"[..],
        b"GET / HTTP/1.1\r\nHost: a\r\nContent-Length\t: 5\r\n\r\n",
    ] {
        let error = request(raw).unwrap_err();
        assert_eq!(error, Error::InvalidHeaderName);
        assert_eq!(error.status(), 400);
    }
}

#[test]
fn obs_fold_is_rejected_in_requests_and_joined_in_responses() {
    assert_eq!(
        request(b"GET / HTTP/1.1\r\nHost: a\r\nX-A: one\r\n two\r\n\r\n"),
        Err(Error::ObsoleteLineFolding)
    );
    assert_eq!(
        request(b"GET / HTTP/1.1\r\n Host: a\r\n\r\n"),
        Err(Error::ObsoleteLineFolding)
    );
    let parsed = response(b"HTTP/1.1 200 OK\r\nX-A: one\r\n\t two\r\nB: c\r\n\r\n").unwrap();
    assert_eq!(parsed.headers.get("x-a"), Some("one two"));
    assert_eq!(parsed.headers.get("b"), Some("c"));
    // Whitespace before the first field is not folding; it must be rejected.
    assert_eq!(
        response(b"HTTP/1.1 200 OK\r\n X: a\r\n\r\n"),
        Err(Error::ObsoleteLineFolding)
    );
}

#[test]
fn field_values_are_trimmed_and_control_characters_rejected() {
    let parsed = request(b"GET / HTTP/1.1\r\nHost:   a  \t\r\nX-Empty:\r\n\r\n").unwrap();
    assert_eq!(parsed.headers.get("host"), Some("a"));
    assert_eq!(parsed.headers.get("x-empty"), Some(""));
    assert_eq!(
        request(b"GET / HTTP/1.1\r\nHost: a\r\nX: a\x00b\r\n\r\n"),
        Err(Error::InvalidHeaderValue)
    );
    assert_eq!(
        request(b"GET / HTTP/1.1\r\nHost: a\r\nX: a\x7fb\r\n\r\n"),
        Err(Error::InvalidHeaderValue)
    );
    // obs-text is allowed but not readable as &str unless UTF-8.
    let parsed = request(b"GET / HTTP/1.1\r\nHost: a\r\nX: caf\xe9\r\n\r\n").unwrap();
    assert_eq!(parsed.headers.get("x"), None);
    assert_eq!(parsed.headers.get_bytes("x"), Some(&b"caf\xe9"[..]));
}

#[test]
fn malformed_field_lines_are_rejected() {
    assert_eq!(
        request(b"GET / HTTP/1.1\r\nHost: a\r\nNoColon\r\n\r\n"),
        Err(Error::MissingColon)
    );
    assert_eq!(
        request(b"GET / HTTP/1.1\r\nHost: a\r\n: empty\r\n\r\n"),
        Err(Error::InvalidHeaderName)
    );
    assert_eq!(
        request(b"GET / HTTP/1.1\r\nHost: a\r\nX(Y): z\r\n\r\n"),
        Err(Error::InvalidHeaderName)
    );
}

#[test]
fn head_size_and_field_count_are_bounded() {
    let limits = Limits {
        max_head_bytes: 64,
        max_headers: 2,
        ..Limits::DEFAULT
    };
    let mut big = b"GET / HTTP/1.1\r\nHost: a\r\nX: ".to_vec();
    big.extend(std::iter::repeat_n(b'a', 100));
    let error = parse_request(&big, &limits).unwrap_err();
    assert_eq!(error, Error::HeadTooLarge);
    assert_eq!(error.status(), 431);
    // An unterminated head is rejected once it reaches the limit, not buffered forever.
    assert_eq!(
        parse_request(&[b'G'; 64], &limits),
        Err(Error::HeadTooLarge)
    );
    assert_eq!(
        parse_request(
            b"GET / HTTP/1.1\r\nHost: a\r\nA: 1\r\nB: 2\r\n\r\n",
            &limits
        ),
        Err(Error::TooManyHeaders)
    );
    // Endless empty lines before the request line are bounded too.
    assert_eq!(
        parse_request(&b"\r\n".repeat(40), &limits),
        Err(Error::HeadTooLarge)
    );
}

// ---- status line ----

#[test]
fn parses_status_lines() {
    let parsed = response(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").unwrap();
    assert_eq!(parsed.status, 404);
    assert_eq!(parsed.reason, "Not Found");
    let parsed = response(b"HTTP/1.0 200 \r\n\r\n").unwrap();
    assert_eq!(
        (parsed.version, parsed.status, parsed.reason.as_str()),
        (Version::Http10, 200, "")
    );
    // A missing reason phrase (and its space) is tolerated.
    assert_eq!(response(b"HTTP/1.1 204\r\n\r\n").unwrap().status, 204);
    for raw in [
        &b"HTTP/1.1 20 OK\r\n\r\n"[..],
        b"HTTP/1.1 2000 OK\r\n\r\n",
        b"HTTP/1.1 abc OK\r\n\r\n",
        b"HTTP/1.1 099 OK\r\n\r\n",
    ] {
        assert_eq!(response(raw), Err(Error::InvalidStatus), "{raw:?}");
    }
    assert_eq!(response(b"\r\n"), Err(Error::InvalidStartLine));
    assert_eq!(
        response(b"ICY 200 OK\r\n\r\n"),
        Err(Error::InvalidStartLine)
    );
}

// ---- request framing and smuggling defences (RFC 9112 section 6) ----

#[test]
fn request_framing() {
    assert_eq!(
        framing(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n"),
        Ok(BodyKind::Empty)
    );
    assert_eq!(
        framing(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 10\r\n\r\n"),
        Ok(BodyKind::Length(10))
    );
    assert_eq!(
        framing(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 0\r\n\r\n"),
        Ok(BodyKind::Empty)
    );
    assert_eq!(
        framing(b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n"),
        Ok(BodyKind::Chunked)
    );
    assert_eq!(
        framing(b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: Chunked\r\n\r\n"),
        Ok(BodyKind::Chunked)
    );
}

#[test]
fn content_length_with_transfer_encoding_is_rejected() {
    // CL.TE / TE.CL smuggling.
    for raw in [
        &b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n"[..],
        b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\nContent-Length: 4\r\n\r\n",
    ] {
        assert_eq!(framing(raw), Err(Error::ConflictingFraming));
    }
}

#[test]
fn conflicting_or_malformed_content_length_is_rejected() {
    for raw in [
        &b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\nContent-Length: 5\r\n\r\n"[..],
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4, 5\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: -1\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: +4\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 0x10\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4 4\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: \r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 99999999999999999999999\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4,\r\n\r\n",
    ] {
        assert_eq!(
            framing(raw),
            Err(Error::InvalidContentLength),
            "{}",
            String::from_utf8_lossy(raw)
        );
    }
    // Identical repeats are one length (RFC 9110 section 8.6).
    assert_eq!(
        framing(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\nContent-Length: 4\r\n\r\n"),
        Ok(BodyKind::Length(4))
    );
    assert_eq!(
        framing(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4, 4\r\n\r\n"),
        Ok(BodyKind::Length(4))
    );
}

#[test]
fn transfer_encoding_must_end_in_chunked() {
    let cases: [(&[u8], Error); 6] = [
        (
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked, gzip\r\n\r\n",
            Error::InvalidTransferEncoding,
        ),
        (
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: gzip\r\n\r\n",
            Error::InvalidTransferEncoding,
        ),
        (
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked, chunked\r\n\r\n",
            Error::InvalidTransferEncoding,
        ),
        (
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
            Error::UnsupportedTransferCoding,
        ),
        (
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: \"chunked\"\r\n\r\n",
            Error::InvalidTransferEncoding,
        ),
        (
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: ,\r\n\r\n",
            Error::InvalidTransferEncoding,
        ),
    ];
    for (raw, expected) in cases {
        assert_eq!(
            framing(raw),
            Err(expected),
            "{}",
            String::from_utf8_lossy(raw)
        );
    }
    // Split across fields, still chunked last.
    assert_eq!(
        framing(b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: x\r\n\r\n"),
        Err(Error::InvalidTransferEncoding)
    );
    assert_eq!(Error::UnsupportedTransferCoding.status(), 501);
}

#[test]
fn transfer_encoding_in_http10_is_rejected() {
    assert_eq!(
        framing(b"POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n"),
        Err(Error::TransferEncodingInHttp10)
    );
}

// ---- response framing ----

fn response_framing(method: &str, raw: &[u8]) -> Result<BodyKind, Error> {
    response_body(method, &response(raw)?)
}

#[test]
fn response_framing_rules() {
    let with_length = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n";
    assert_eq!(
        response_framing("GET", with_length),
        Ok(BodyKind::Length(5))
    );
    assert_eq!(response_framing("HEAD", with_length), Ok(BodyKind::Empty));
    for status in ["101", "204", "304", "100"] {
        let raw = format!("HTTP/1.1 {status} X\r\nContent-Length: 5\r\n\r\n");
        assert_eq!(
            response_framing("GET", raw.as_bytes()),
            Ok(BodyKind::Empty),
            "{status}"
        );
    }
    assert_eq!(
        response_framing("CONNECT", b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n"),
        Ok(BodyKind::Empty)
    );
    assert_eq!(
        response_framing("GET", b"HTTP/1.1 200 OK\r\n\r\n"),
        Ok(BodyKind::CloseDelimited)
    );
    // Transfer-Encoding overrides Content-Length in responses.
    assert_eq!(
        response_framing(
            "GET",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n"
        ),
        Ok(BodyKind::Chunked)
    );
    // A final coding other than chunked runs until close.
    assert_eq!(
        response_framing("GET", b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n"),
        Ok(BodyKind::CloseDelimited)
    );
    assert_eq!(
        response_framing(
            "GET",
            b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"
        ),
        Ok(BodyKind::CloseDelimited)
    );
    assert_eq!(
        response_framing("GET", b"HTTP/1.1 200 OK\r\nContent-Length: 1, 2\r\n\r\n"),
        Err(Error::InvalidContentLength)
    );
}

#[test]
fn connection_reuse() {
    let mut headers = Headers::new();
    assert!(keep_alive(Version::Http11, &headers));
    assert!(!keep_alive(Version::Http10, &headers));
    headers.append("Connection", "Keep-Alive").unwrap();
    assert!(keep_alive(Version::Http10, &headers));
    headers.append("Connection", "foo, CLOSE").unwrap();
    assert!(!keep_alive(Version::Http11, &headers));
}

// ---- bodies ----

fn decode_all(kind: BodyKind, input: &[u8], max: Option<u64>) -> Result<(Vec<u8>, usize), Error> {
    let mut decoder = BodyDecoder::new(kind, Limits::DEFAULT, max)?;
    let mut out = Vec::new();
    let used = decoder.decode(input, &mut out)?;
    if !decoder.is_done() {
        decoder.finish()?;
    }
    Ok((out, used))
}

#[test]
fn length_bodies_stop_at_the_length() {
    let (body, used) = decode_all(BodyKind::Length(3), b"abcdef", None).unwrap();
    assert_eq!((body.as_slice(), used), (&b"abc"[..], 3));
    assert_eq!(
        decode_all(BodyKind::Length(5), b"abc", None),
        Err(Error::IncompleteBody)
    );
    assert_eq!(
        BodyDecoder::new(BodyKind::Length(6), Limits::DEFAULT, Some(5)).err(),
        Some(Error::BodyTooLarge)
    );
}

#[test]
fn close_delimited_bodies_end_at_eof_and_are_bounded() {
    let (body, _) = decode_all(BodyKind::CloseDelimited, b"anything", None).unwrap();
    assert_eq!(body, b"anything");
    assert_eq!(
        decode_all(BodyKind::CloseDelimited, b"123456", Some(5)),
        Err(Error::BodyTooLarge)
    );
    let decoder = BodyDecoder::new(BodyKind::CloseDelimited, Limits::DEFAULT, None).unwrap();
    assert!(!decoder.reusable());
}

#[test]
fn chunked_bodies_decode_with_extensions_and_trailers() {
    let input = b"4\r\nWiki\r\n5;name=value\r\npedia\r\nE ; a ; b=\"c\"\r\n in\r\n\r\nchunks.\r\n0\r\nExpires: never\r\n\r\nNEXT";
    let (body, used) = decode_all(BodyKind::Chunked, input, None).unwrap();
    assert_eq!(body, b"Wikipedia in\r\n\r\nchunks.");
    assert_eq!(&input[used..], b"NEXT");
    // Upper-case hex and leading zeros.
    let (body, _) = decode_all(BodyKind::Chunked, b"00A\r\n0123456789\r\n0\r\n\r\n", None).unwrap();
    assert_eq!(body, b"0123456789");
}

#[test]
fn chunked_decoding_is_incremental() {
    let input = b"4\r\nWiki\r\n5;x=y\r\npedia\r\n0\r\nT: v\r\n\r\n";
    // Feed one byte at a time.
    let mut decoder = ChunkedDecoder::new(Limits::DEFAULT);
    let mut out = Vec::new();
    for byte in input {
        assert_eq!(decoder.decode(std::slice::from_ref(byte), &mut out), Ok(1));
    }
    assert!(decoder.is_done());
    assert_eq!(out, b"Wikipedia");
}

#[test]
fn trailers_are_there_if_they_are_kept() {
    let decode = |input: &[u8], limits| {
        let decoder = BodyDecoder::new(BodyKind::Chunked, limits, None)?;
        let mut decoder = decoder.keep_trailers();
        let mut out = Vec::new();
        for byte in input {
            decoder.decode(std::slice::from_ref(byte), &mut out)?;
        }
        assert!(decoder.is_done());
        Ok(decoder.trailers().cloned().unwrap())
    };
    let mut sent = Headers::new();
    sent.append("Checksum", "abc").unwrap();
    sent.append("X", "").unwrap();
    let mut input = Vec::new();
    encode_chunk(b"abc", &mut input);
    encode_trailers(&sent, &mut input);
    assert_eq!(decode(&input, Limits::DEFAULT), Ok(sent));
    assert_eq!(decode(b"0\r\n\r\n", Limits::DEFAULT), Ok(Headers::new()));

    // Kept, they must be fields, and not too many.
    for input in [&b"0\r\nno colon\r\n\r\n"[..], b"0\r\nT : v\r\n\r\n"] {
        assert_eq!(decode(input, Limits::DEFAULT), Err(Error::InvalidTrailer));
    }
    let limits = Limits {
        max_headers: 1,
        ..Limits::DEFAULT
    };
    let two = b"0\r\nA: 1\r\nB: 2\r\n\r\n";
    assert_eq!(decode(two, limits), Err(Error::InvalidTrailer));

    let mut decoder = BodyDecoder::new(BodyKind::Chunked, limits, None).unwrap();
    decoder.decode(two, &mut Vec::new()).unwrap();
    assert!(decoder.is_done());
    assert_eq!(decoder.trailers(), Some(&Headers::new()));
}

#[test]
fn malformed_chunks_are_rejected() {
    for input in [
        &b"\r\n"[..],                    // empty size
        b"x\r\nabc\r\n0\r\n\r\n",        // not hex
        b"0x4\r\nabcd\r\n0\r\n\r\n",     // 0x prefix
        b"-4\r\n",                       // sign
        b"+4\r\n",                       // sign
        b"4\nabcd\r\n0\r\n\r\n",         // bare LF after size
        b"4\r\nabcdX\r\n",               // data longer than size
        b"4\r\nabcd\n0\r\n\r\n",         // bare LF after data
        b"4 x\r\nabcd\r\n0\r\n\r\n",     // junk after whitespace, no `;`
        b"4;a\nb\r\nabcd\r\n0\r\n\r\n",  // bare LF in an extension
        b"4;a\x00\r\nabcd\r\n0\r\n\r\n", // control in an extension
        b"10000000000000000\r\n",        // overflows u64
        b"; x\r\n",                      // extension without size
    ] {
        assert_eq!(
            decode_all(BodyKind::Chunked, input, None).map(|_| ()),
            Err(Error::InvalidChunk),
            "{}",
            String::from_utf8_lossy(input)
        );
    }
    for input in [
        &b"0\r\nT: v\n\r\n"[..],   // bare LF in a trailer
        b"0\r\n folded\r\n\r\n",   // folded trailer
        b"0\r\nT: a\x01b\r\n\r\n", // control in a trailer
    ] {
        assert_eq!(
            decode_all(BodyKind::Chunked, input, None).map(|_| ()),
            Err(Error::InvalidTrailer),
            "{}",
            String::from_utf8_lossy(input)
        );
    }
    assert_eq!(
        decode_all(BodyKind::Chunked, b"4\r\nab", None),
        Err(Error::IncompleteBody)
    );
}

#[test]
fn chunk_lines_trailers_and_bodies_are_bounded() {
    let limits = Limits {
        max_chunk_line_bytes: 8,
        max_trailer_bytes: 8,
        ..Limits::DEFAULT
    };
    let mut decoder = ChunkedDecoder::new(limits);
    assert_eq!(
        decoder.decode(b"1;aaaaaaaaaaaa\r\n", &mut Vec::new()),
        Err(Error::InvalidChunk)
    );
    // Endless leading zeros are bounded by the line limit.
    let mut decoder = ChunkedDecoder::new(limits);
    assert_eq!(
        decoder.decode(&[b'0'; 16], &mut Vec::new()),
        Err(Error::InvalidChunk)
    );
    let mut decoder = ChunkedDecoder::new(limits);
    assert_eq!(
        decoder.decode(b"0\r\nX: aaaaaaaaaaa\r\n\r\n", &mut Vec::new()),
        Err(Error::InvalidTrailer)
    );
    assert_eq!(
        decode_all(
            BodyKind::Chunked,
            b"4\r\nabcd\r\n4\r\nefgh\r\n0\r\n\r\n",
            Some(6)
        ),
        Err(Error::BodyTooLarge)
    );
}

#[test]
fn chunked_encoding_round_trips() {
    let mut out = Vec::new();
    encode_chunk(b"hello", &mut out);
    encode_chunk(b"", &mut out);
    encode_chunk(&[b'x'; 300], &mut out);
    encode_last_chunk(&mut out);
    assert!(out.starts_with(b"5\r\nhello\r\n12c\r\n"));
    let (body, used) = decode_all(BodyKind::Chunked, &out, None).unwrap();
    assert_eq!(used, out.len());
    assert_eq!(body.len(), 305);
}

// ---- writing heads ----

#[test]
fn heads_round_trip() {
    let mut head = Request::new("POST", "/upload?x=1").unwrap();
    head.headers.append("Host", "example.com").unwrap();
    head.headers.append("Content-Length", "3").unwrap();
    let mut out = Vec::new();
    head.encode(&mut out);
    assert_eq!(
        out,
        b"POST /upload?x=1 HTTP/1.1\r\nHost: example.com\r\nContent-Length: 3\r\n\r\n"
    );
    assert_eq!(request(&out).unwrap(), head);

    let mut head = Response::new(404);
    head.headers.append("Content-Length", "0").unwrap();
    let mut out = Vec::new();
    head.encode(&mut out);
    assert_eq!(out, b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(response(&out).unwrap(), head);
}

#[test]
fn fields_that_could_inject_lines_are_refused() {
    let mut headers = Headers::new();
    assert_eq!(
        headers.append("X", "a\r\nInjected: yes"),
        Err(Error::InvalidHeaderValue)
    );
    assert_eq!(headers.append("X", "a\nb"), Err(Error::InvalidHeaderValue));
    assert_eq!(headers.append("X Y", "a"), Err(Error::InvalidHeaderName));
    assert_eq!(headers.append("X:", "a"), Err(Error::InvalidHeaderName));
    assert_eq!(
        headers.append("X", " padded"),
        Err(Error::InvalidHeaderValue)
    );
    assert_eq!(
        Request::new("GET", "/a b").err(),
        Some(Error::InvalidTarget)
    );
    assert_eq!(
        Request::new("GET", "/a\r\nb").err(),
        Some(Error::InvalidTarget)
    );
    assert_eq!(Request::new("G T", "/").err(), Some(Error::InvalidMethod));
    // A reason phrase cannot end the status line early.
    let mut head = Response::new(200);
    head.reason = "OK\r\nInjected: yes".to_owned();
    let mut out = Vec::new();
    head.encode(&mut out);
    assert_eq!(out, b"HTTP/1.1 200 OKInjected: yes\r\n\r\n");
}

#[test]
fn header_list_operations() {
    let mut headers = Headers::new();
    headers.append("Set-Cookie", "a=1").unwrap();
    headers.append("set-cookie", "b=2").unwrap();
    headers.append("X", "y").unwrap();
    assert_eq!(headers.get_all("SET-COOKIE").count(), 2);
    headers.insert("Set-Cookie", "c=3").unwrap();
    assert_eq!(
        headers.get_all("set-cookie").collect::<Vec<_>>(),
        vec![&b"c=3"[..]]
    );
    headers.remove("x");
    assert!(!headers.contains("X"));
    assert_eq!(headers.len(), 1);
}

// ---- URLs (RFC 3986) ----

#[test]
fn parses_and_normalises_urls() {
    let url = Url::parse("HTTPS://User:Pw@Example.COM:443/a/./b/../c?x=1#frag").unwrap();
    assert_eq!(url.scheme().as_str(), "https");
    assert_eq!(url.host_str(), "example.com");
    assert_eq!(url.port(), None);
    assert_eq!(url.port_or_default(), 443);
    assert_eq!(url.username(), "User");
    assert_eq!(url.password(), Some("Pw"));
    assert_eq!(url.path(), "/a/c");
    assert_eq!(url.query(), Some("x=1"));
    assert_eq!(url.fragment(), Some("frag"));
    assert_eq!(url.request_target(), "/a/c?x=1");
    assert_eq!(url.authority(), "example.com");
    assert_eq!(url.to_string(), "https://User:Pw@example.com/a/c?x=1#frag");

    let url = Url::parse("http://127.0.0.1:8080").unwrap();
    assert_eq!(url.path(), "/");
    assert_eq!(url.authority(), "127.0.0.1:8080");
    assert!(url.is_loopback());

    let url = Url::parse("http://[::1]:9000/x").unwrap();
    assert_eq!(url.host_str(), "::1");
    assert_eq!(url.authority(), "[::1]:9000");
    assert!(url.is_loopback());

    let url = Url::parse("http://example.com/a b").unwrap_err();
    assert_eq!(url, Error::InvalidUrl);
    let url = Url::parse("http://example.com/caf\u{e9}?q=\u{e9}").unwrap();
    assert_eq!(url.request_target(), "/caf%C3%A9?q=%C3%A9");
    let url = Url::parse("http://example.com/%7e/100%").unwrap();
    assert_eq!(url.path(), "/%7e/100%25");
}

#[test]
fn rejects_bad_urls() {
    for (input, error) in [
        ("example.com", Error::InvalidUrl),
        ("ftp://example.com/", Error::UnsupportedScheme),
        ("http:/example.com", Error::InvalidUrl),
        ("http://", Error::InvalidHost),
        ("http://:80/", Error::InvalidHost),
        ("http://exa mple.com/", Error::InvalidHost),
        ("http://ex\u{e4}mple.com/", Error::InvalidHost),
        ("http://example.com:99999/", Error::InvalidPort),
        ("http://example.com:8a/", Error::InvalidPort),
        ("http://[::1/", Error::InvalidHost),
        ("http://[::1]x/", Error::InvalidHost),
        ("http://256.1.1.1/", Error::InvalidHost),
        ("http://1.2.3/", Error::InvalidHost),
    ] {
        assert_eq!(Url::parse(input), Err(error), "{input}");
    }
}

#[test]
fn resolves_references() {
    // RFC 3986 section 5.4.1 normal examples (fragments and the http-only subset).
    let base = Url::parse("http://a/b/c/d;p?q").unwrap();
    for (reference, expected) in [
        ("g", "http://a/b/c/g"),
        ("./g", "http://a/b/c/g"),
        ("g/", "http://a/b/c/g/"),
        ("/g", "http://a/g"),
        ("//g", "http://g/"),
        ("?y", "http://a/b/c/d;p?y"),
        ("g?y", "http://a/b/c/g?y"),
        ("#s", "http://a/b/c/d;p?q#s"),
        ("g#s", "http://a/b/c/g#s"),
        (";x", "http://a/b/c/;x"),
        ("", "http://a/b/c/d;p?q"),
        (".", "http://a/b/c/"),
        ("./", "http://a/b/c/"),
        ("..", "http://a/b/"),
        ("../", "http://a/b/"),
        ("../g", "http://a/b/g"),
        ("../..", "http://a/"),
        ("../../", "http://a/"),
        ("../../g", "http://a/g"),
        // Abnormal examples (section 5.4.2).
        ("../../../g", "http://a/g"),
        ("/./g", "http://a/g"),
        ("/../g", "http://a/g"),
        ("g.", "http://a/b/c/g."),
        (".g", "http://a/b/c/.g"),
        ("./../g", "http://a/b/g"),
        ("g/./h", "http://a/b/c/g/h"),
        ("g/../h", "http://a/b/c/h"),
        ("https://other.example/x", "https://other.example/x"),
    ] {
        assert_eq!(
            base.join(reference).unwrap().to_string(),
            expected,
            "{reference}"
        );
    }
    let api = Url::parse("https://relay.example/v1/publisher/").unwrap();
    assert_eq!(
        api.join("start").unwrap().to_string(),
        "https://relay.example/v1/publisher/start"
    );
}

#[test]
fn query_pairs_are_form_encoded() {
    let mut url = Url::parse("http://example.com/search").unwrap();
    url.append_query_pair("q", "a b&c=d");
    url.append_query_pair("lang", "caf\u{e9}");
    assert_eq!(url.query(), Some("q=a+b%26c%3Dd&lang=caf%C3%A9"));
    let mut url = Url::parse("http://example.com/").unwrap();
    url.set_path("/v1/publisher/").unwrap();
    assert_eq!(url.to_string(), "http://example.com/v1/publisher/");
}

// ---- redirects (RFC 9110 section 15.4) ----

#[test]
fn redirect_methods_and_bodies() {
    let current = Url::parse("https://a.example/one").unwrap();
    let hop = |status, method| {
        redirect::next_hop(&current, method, status, Some("/two"), 0, 5, false)
            .unwrap()
            .unwrap()
    };
    let cases = [
        (301, "POST", "GET", false),
        (302, "POST", "GET", false),
        (301, "PUT", "PUT", false),
        (303, "POST", "GET", false),
        (303, "PUT", "GET", false),
        (303, "HEAD", "HEAD", false),
        (307, "POST", "POST", true),
        (308, "PUT", "PUT", true),
    ];
    for (status, method, next_method, keep_body) in cases {
        let next = hop(status, method);
        assert_eq!(next.method, next_method, "{status} {method}");
        assert_eq!(next.keep_body, keep_body, "{status} {method}");
        assert_eq!(next.url.to_string(), "https://a.example/two");
        assert!(!next.cross_origin);
    }
}

#[test]
fn redirect_limits_and_policies() {
    let current = Url::parse("https://a.example/").unwrap();
    assert_eq!(
        redirect::next_hop(&current, "GET", 200, Some("/x"), 0, 5, false),
        Ok(None)
    );
    // A redirect without Location is returned as the final response.
    assert_eq!(
        redirect::next_hop(&current, "GET", 302, None, 0, 5, false),
        Ok(None)
    );
    assert_eq!(
        redirect::next_hop(&current, "GET", 302, Some("/x"), 5, 5, false),
        Err(redirect::Refusal::TooManyRedirects)
    );
    assert_eq!(
        redirect::next_hop(&current, "GET", 302, Some("http://a.example/"), 0, 5, true),
        Err(redirect::Refusal::InsecureRedirect)
    );
    assert!(matches!(
        redirect::next_hop(&current, "GET", 302, Some("ftp://x/"), 0, 5, false),
        Err(redirect::Refusal::InvalidLocation(_))
    ));
}

#[test]
fn cross_origin_redirects_drop_credentials() {
    let current = Url::parse("https://a.example/").unwrap();
    let hop = redirect::next_hop(
        &current,
        "POST",
        302,
        Some("https://b.example/"),
        0,
        5,
        false,
    )
    .unwrap()
    .unwrap();
    assert!(hop.cross_origin);
    let mut headers = Headers::new();
    for (name, value) in [
        ("Authorization", "Bearer secret"),
        ("Cookie", "a=1"),
        ("Content-Type", "application/json"),
        ("Content-Length", "2"),
        ("Accept", "*/*"),
        ("Host", "a.example"),
    ] {
        headers.append(name, value).unwrap();
    }
    redirect::prepare_headers(&mut headers, &hop);
    assert_eq!(
        headers.iter().map(|(name, _)| name).collect::<Vec<_>>(),
        vec!["Accept"]
    );
    // A different port is a different origin too.
    let hop = redirect::next_hop(
        &current,
        "GET",
        307,
        Some("https://a.example:8443/"),
        0,
        5,
        false,
    )
    .unwrap()
    .unwrap();
    assert!(hop.cross_origin);
}
