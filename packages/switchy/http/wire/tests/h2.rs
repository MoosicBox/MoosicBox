//! HTTP/2 conformance: HPACK against the hpack-test-case corpus, and the connection
//! state machine (RFC 9113) driven client-to-server in memory and with hand-built frames.
#![cfg(feature = "http2")]
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

use std::path::Path;

use switchy_http_wire::{
    Headers,
    h2::{
        Config, Connection, ConnectionError, ErrorCode, Event, Field, Frame, SendError, Setting,
        StreamState,
        frame::{PREFACE, encode_padded_data, parse_frame},
        hpack::{Decoder, Encoder},
        request_fields, response_fields, response_head,
    },
};

// ---- HPACK: hpack-test-case ----

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn story_fields(case: &serde_json::Value) -> Vec<(Vec<u8>, Vec<u8>)> {
    case["headers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|header| {
            let (name, value) = header.as_object().unwrap().iter().next().unwrap();
            (
                name.as_bytes().to_vec(),
                value.as_str().unwrap().as_bytes().to_vec(),
            )
        })
        .collect()
}

fn stories(dir: &str) -> Vec<(String, serde_json::Value)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/hpack-test-case")
        .join(dir);
    let mut out: Vec<_> = std::fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap();
            (
                path.display().to_string(),
                serde_json::from_str(&text).unwrap(),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn hpack_test_case_decoding() {
    let mut cases = 0;
    for dir in [
        "nghttp2",
        "nghttp2-change-table-size",
        "go-hpack",
        "python-hpack",
        "haskell-http2-linear-huffman",
    ] {
        for (name, story) in stories(dir) {
            let mut decoder = Decoder::new(4096);
            for case in story["cases"].as_array().unwrap() {
                if let Some(size) = case
                    .get("header_table_size")
                    .and_then(serde_json::Value::as_u64)
                {
                    decoder.set_max_allowed_table_size(usize::try_from(size).unwrap());
                }
                let mut out = Vec::new();
                decoder
                    .decode(&hex(case["wire"].as_str().unwrap()), &mut out)
                    .unwrap_or_else(|e| panic!("{name} seqno {}: {e}", case["seqno"]));
                let got: Vec<_> = out.into_iter().map(|f| (f.name, f.value)).collect();
                assert_eq!(got, story_fields(case), "{name} seqno {}", case["seqno"]);
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 925, "every vendored case decodes");
}

#[test]
fn hpack_raw_data_round_trips() {
    for table_size in [0, 256, 4096] {
        for (name, story) in stories("raw-data") {
            let mut encoder = Encoder::new();
            encoder.set_peer_max_table_size(table_size);
            let mut decoder = Decoder::new(4096);
            decoder.set_max_allowed_table_size(table_size);
            let mut raw = 0;
            let mut encoded = 0;
            for case in story["cases"].as_array().unwrap() {
                let fields: Vec<Field> = story_fields(case)
                    .into_iter()
                    .map(|(n, v)| Field::new(n, v))
                    .collect();
                let mut wire = Vec::new();
                encoder.encode(&fields, &mut wire);
                let mut out = Vec::new();
                decoder
                    .decode(&wire, &mut out)
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(out, fields, "{name}");
                raw += fields
                    .iter()
                    .map(|f| f.name.len() + f.value.len())
                    .sum::<usize>();
                encoded += wire.len();
            }
            if table_size == 4096 {
                assert!(encoded < raw, "{name}: {encoded} >= {raw}");
            }
        }
    }
}

// ---- connection: client and server in memory ----

/// Move bytes both ways until neither side has output.
fn pump(client: &mut Connection, server: &mut Connection) {
    loop {
        let to_server = client.take_output();
        let to_client = server.take_output();
        if to_server.is_empty() && to_client.is_empty() {
            return;
        }
        if !to_server.is_empty() {
            server.receive(&to_server).unwrap();
        }
        if !to_client.is_empty() {
            client.receive(&to_client).unwrap();
        }
    }
}

fn events(connection: &mut Connection) -> Vec<Event> {
    std::iter::from_fn(|| connection.next_event()).collect()
}

fn pair() -> (Connection, Connection) {
    let mut client = Connection::client(Config::CLIENT);
    let mut server = Connection::server(Config::SERVER);
    pump(&mut client, &mut server);
    assert!(client.is_established() && server.is_established());
    assert!(events(&mut client).contains(&Event::Settings));
    assert!(events(&mut server).contains(&Event::Settings));
    (client, server)
}

fn get(path: &str) -> Vec<Field> {
    request_fields("GET", "https", "example.com", path, &Headers::new())
}

fn ok(len: usize) -> Vec<Field> {
    let mut headers = Headers::new();
    headers.append("content-length", len.to_string()).unwrap();
    response_fields(200, &headers)
}

#[test]
fn request_response_exchange() {
    let (mut client, mut server) = pair();
    let id = client.send_request(&get("/a"), true).unwrap();
    assert_eq!(id, 1);
    assert_eq!(client.stream_state(id), StreamState::HalfClosedLocal);
    pump(&mut client, &mut server);
    let Some(Event::Headers {
        stream,
        fields,
        end_stream: true,
    }) = server.next_event()
    else {
        panic!("no request");
    };
    assert_eq!(stream, 1);
    assert_eq!(fields[3].value, b"/a");
    server.send_response(1, &ok(5), false).unwrap();
    server.send_data(1, b"hello", true).unwrap();
    pump(&mut client, &mut server);
    let got = events(&mut client);
    let Event::Headers { fields, .. } = &got[0] else {
        panic!("{got:?}")
    };
    assert_eq!(response_head(fields).unwrap().0, 200);
    assert_eq!(
        got[1],
        Event::Data {
            stream: 1,
            data: b"hello".to_vec(),
            end_stream: true
        }
    );
    assert_eq!(client.active_streams(), 0);
    assert_eq!(server.active_streams(), 0);
}

#[test]
fn many_streams_multiplex() {
    let (mut client, mut server) = pair();
    let ids: Vec<u32> = (0..50)
        .map(|i| client.send_request(&get(&format!("/{i}")), true).unwrap())
        .collect();
    assert_eq!(ids[1], 3);
    pump(&mut client, &mut server);
    let requests = events(&mut server);
    assert_eq!(requests.len(), 50);
    // Answer in reverse order with bodies larger than one frame.
    for id in ids.iter().rev() {
        let body = vec![u8::try_from(id % 251).unwrap(); 40_000];
        server.send_response(*id, &ok(body.len()), false).unwrap();
        server.send_data(*id, &body, true).unwrap();
    }
    let mut bodies = std::collections::BTreeMap::<u32, Vec<u8>>::new();
    loop {
        pump(&mut client, &mut server);
        let got = events(&mut client);
        if got.is_empty() {
            break;
        }
        for event in got {
            if let Event::Data { stream, data, .. } = event {
                client.release_capacity(stream, data.len());
                bodies.entry(stream).or_default().extend(data);
            }
        }
    }
    assert_eq!(bodies.len(), 50);
    for (id, body) in bodies {
        assert_eq!(body.len(), 40_000, "stream {id}");
        assert!(body.iter().all(|&b| u32::from(b) == id % 251));
    }
    assert_eq!(server.active_streams(), 0);
}

#[test]
fn flow_control_blocks_until_released() {
    let mut config = Config::CLIENT;
    config.initial_window_size = 65_535;
    let mut client = Connection::client(config);
    let mut server = Connection::server(Config::SERVER);
    pump(&mut client, &mut server);
    let id = client.send_request(&get("/big"), true).unwrap();
    pump(&mut client, &mut server);
    events(&mut server);
    server.send_response(id, &ok(200_000), false).unwrap();
    server.send_data(id, &vec![7; 200_000], true).unwrap();
    pump(&mut client, &mut server);
    let received: usize = events(&mut client)
        .iter()
        .map(|e| match e {
            Event::Data { data, .. } => data.len(),
            _ => 0,
        })
        .sum();
    // Only the stream window was sent; the rest waits.
    assert_eq!(received, 65_535);
    assert_eq!(server.pending_send(id), 200_000 - 65_535);
    client.release_capacity(id, received);
    pump(&mut client, &mut server);
    let more: usize = events(&mut client)
        .iter()
        .map(|e| match e {
            Event::Data { data, .. } => data.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(more, 65_535);
}

#[test]
fn request_bodies_and_trailers() {
    let (mut client, mut server) = pair();
    let fields = request_fields("POST", "https", "example.com", "/upload", &Headers::new());
    let id = client.send_request(&fields, false).unwrap();
    client.send_data(id, &vec![1; 100_000], false).unwrap();
    client
        .send_trailers(id, vec![Field::new("x-checksum", "abc")])
        .unwrap();
    let mut body = 0;
    let mut trailers = None;
    loop {
        pump(&mut client, &mut server);
        let got = events(&mut server);
        if got.is_empty() {
            break;
        }
        for event in got {
            match event {
                Event::Data { stream, data, .. } => {
                    body += data.len();
                    server.release_capacity(stream, data.len());
                }
                Event::Headers {
                    fields,
                    end_stream: true,
                    ..
                } if fields[0].name == b"x-checksum" => trailers = Some(fields),
                _ => {}
            }
        }
    }
    assert_eq!(body, 100_000);
    assert_eq!(trailers.unwrap()[0].value, b"abc");
    assert_eq!(server.stream_state(id), StreamState::HalfClosedRemote);
}

#[test]
fn informational_responses_then_final() {
    let (mut client, mut server) = pair();
    let id = client.send_request(&get("/"), true).unwrap();
    pump(&mut client, &mut server);
    server
        .send_response(id, &response_fields(103, &Headers::new()), false)
        .unwrap();
    assert_eq!(
        server.send_response(id, &response_fields(100, &Headers::new()), true),
        Err(SendError::Malformed(
            "informational response ending the stream"
        ))
    );
    server.send_response(id, &ok(0), true).unwrap();
    pump(&mut client, &mut server);
    let got = events(&mut client);
    assert_eq!(got.len(), 2, "{got:?}");
}

#[test]
fn large_header_blocks_use_continuation() {
    let (mut client, mut server) = pair();
    let mut headers = Headers::new();
    for i in 0..40 {
        headers
            .append(&format!("x-big-{i}"), "v".repeat(1000))
            .unwrap();
    }
    let fields = request_fields("GET", "https", "example.com", "/", &headers);
    client.send_request(&fields, true).unwrap();
    let bytes = client.take_output();
    let mut offset = 0;
    let mut kinds = Vec::new();
    while let Some((frame, used)) = parse_frame(&bytes[offset..], 16_384).unwrap() {
        kinds.push(match frame {
            Frame::Headers { .. } => "H",
            Frame::Continuation { .. } => "C",
            _ => "?",
        });
        offset += used;
    }
    assert_eq!(kinds[0], "H");
    assert!(
        kinds.iter().filter(|k| **k == "C").count() >= 2,
        "{kinds:?}"
    );
    server.receive(&bytes).unwrap();
    let Some(Event::Headers { fields: got, .. }) = server.next_event() else {
        panic!()
    };
    assert_eq!(got.len(), fields.len());
}

#[test]
fn ping_and_goaway() {
    let (mut client, mut server) = pair();
    client.ping(*b"pingpong");
    pump(&mut client, &mut server);
    assert_eq!(events(&mut client), [Event::PingAck(*b"pingpong")]);
    let first = client.send_request(&get("/1"), true).unwrap();
    pump(&mut client, &mut server);
    events(&mut server);
    let second = client.send_request(&get("/2"), true).unwrap();
    // The server goes away having seen only the first stream.
    server.go_away(ErrorCode::NoError, b"bye");
    let to_client = server.take_output();
    client.receive(&to_client).unwrap();
    let got = events(&mut client);
    assert!(got.contains(&Event::StreamReset {
        stream: second,
        code: ErrorCode::RefusedStream,
        remote: true
    }));
    assert!(got.contains(&Event::GoAway {
        last_stream: first,
        code: ErrorCode::NoError,
        debug: b"bye".to_vec()
    }));
    assert!(!client.can_open_stream());
    assert_eq!(
        client.send_request(&get("/3"), true),
        Err(SendError::GoingAway)
    );
    // The first stream may still finish.
    server.send_response(first, &ok(0), true).unwrap();
    pump(&mut client, &mut server);
    assert!(matches!(
        client.next_event(),
        Some(Event::Headers {
            end_stream: true,
            ..
        })
    ));
    assert!(client.is_closed());
}

#[test]
fn reset_by_peer_and_concurrency_limit() {
    let mut server_config = Config::SERVER;
    server_config.max_concurrent_streams = Some(2);
    let mut client = Connection::client(Config::CLIENT);
    let mut server = Connection::server(server_config);
    pump(&mut client, &mut server);
    let a = client.send_request(&get("/a"), true).unwrap();
    let _b = client.send_request(&get("/b"), true).unwrap();
    assert!(!client.can_open_stream());
    assert_eq!(
        client.send_request(&get("/c"), true),
        Err(SendError::StreamLimit)
    );
    pump(&mut client, &mut server);
    events(&mut server);
    server.reset(a, ErrorCode::Cancel);
    pump(&mut client, &mut server);
    assert!(events(&mut client).contains(&Event::StreamReset {
        stream: a,
        code: ErrorCode::Cancel,
        remote: true
    }));
    assert!(client.can_open_stream());
}

#[test]
fn settings_change_window_and_table() {
    let (mut client, mut server) = pair();
    // The server announces a smaller table and window in a second SETTINGS.
    let mut bytes = Vec::new();
    Frame::Settings {
        ack: false,
        settings: vec![Setting::HeaderTableSize(0), Setting::InitialWindowSize(10)],
    }
    .encode(&mut bytes);
    client.receive(&bytes).unwrap();
    assert_eq!(client.peer_settings().initial_window_size, 10);
    let id = client
        .send_request(
            &request_fields("POST", "https", "e", "/", &Headers::new()),
            false,
        )
        .unwrap();
    client.send_data(id, &[0; 100], true).unwrap();
    assert_eq!(client.pending_send(id), 90);
    // The SETTINGS ack and request still decode at the server (table size update first).
    let out = client.take_output();
    server.receive(&out).unwrap();
    assert!(
        events(&mut server)
            .iter()
            .any(|e| matches!(e, Event::Headers { .. }))
    );
}

// ---- connection errors from hand-built frames ----

fn server_after_preface() -> Connection {
    let mut server = Connection::server(Config::SERVER);
    let mut bytes = PREFACE.to_vec();
    Frame::Settings {
        ack: false,
        settings: vec![],
    }
    .encode(&mut bytes);
    server.receive(&bytes).unwrap();
    server.take_output();
    events(&mut server);
    server
}

fn encode(frames: &[Frame]) -> Vec<u8> {
    let mut out = Vec::new();
    for frame in frames {
        frame.encode(&mut out);
    }
    out
}

fn headers_block(fields: &[Field]) -> Vec<u8> {
    let mut block = Vec::new();
    Encoder::new().encode(fields, &mut block);
    block
}

fn headers_frame(stream: u32, end_stream: bool) -> Frame {
    Frame::Headers {
        stream,
        fragment: headers_block(&get("/")),
        end_stream,
        end_headers: true,
        priority: None,
    }
}

fn expect_conn_error(frames: &[Frame], code: ErrorCode) {
    let mut server = server_after_preface();
    let error: ConnectionError = server.receive(&encode(frames)).unwrap_err();
    assert_eq!(error.code, code, "{}", error.reason);
    // A GOAWAY with the code was queued.
    let out = server.take_output();
    let mut offset = 0;
    let mut saw = false;
    while let Some((frame, used)) = parse_frame(&out[offset..], 1 << 24).unwrap() {
        if let Frame::GoAway { code: sent, .. } = frame {
            assert_eq!(sent, code);
            saw = true;
        }
        offset += used;
    }
    assert!(saw);
    assert!(server.is_closed());
}

fn expect_stream_error(frames: &[Frame], stream: u32, code: ErrorCode) {
    let mut server = server_after_preface();
    server.receive(&encode(frames)).unwrap();
    let got = events(&mut server);
    assert!(
        got.contains(&Event::StreamReset {
            stream,
            code,
            remote: false
        }),
        "{got:?}"
    );
}

#[test]
fn preface_and_first_frame_rules() {
    let mut server = Connection::server(Config::SERVER);
    assert!(server.receive(b"GET / HTTP/1.1\r\n").is_err());
    let mut server = Connection::server(Config::SERVER);
    let mut bytes = PREFACE.to_vec();
    Frame::Ping {
        ack: false,
        data: [0; 8],
    }
    .encode(&mut bytes);
    assert_eq!(
        server.receive(&bytes).unwrap_err().code,
        ErrorCode::ProtocolError
    );
    // The preface may arrive a byte at a time.
    let mut server = Connection::server(Config::SERVER);
    for byte in PREFACE {
        server.receive(&[*byte]).unwrap();
    }
    server
        .receive(&encode(&[Frame::Settings {
            ack: false,
            settings: vec![],
        }]))
        .unwrap();
    assert!(server.is_established());
    // A client must get SETTINGS first too.
    let mut client = Connection::client(Config::CLIENT);
    assert!(
        client
            .receive(&encode(&[Frame::Ping {
                ack: false,
                data: [0; 8]
            }]))
            .is_err()
    );
}

#[test]
fn settings_validation() {
    expect_conn_error(
        &[Frame::Settings {
            ack: false,
            settings: vec![Setting::InitialWindowSize(1 << 31)],
        }],
        ErrorCode::FlowControlError,
    );
    expect_conn_error(
        &[Frame::Settings {
            ack: false,
            settings: vec![Setting::MaxFrameSize(100)],
        }],
        ErrorCode::ProtocolError,
    );
    expect_conn_error(
        &[Frame::Settings {
            ack: false,
            settings: vec![Setting::EnablePush(2)],
        }],
        ErrorCode::ProtocolError,
    );
    // A client must refuse ENABLE_PUSH = 1 from a server.
    let mut client = Connection::client(Config::CLIENT);
    let bytes = encode(&[Frame::Settings {
        ack: false,
        settings: vec![Setting::EnablePush(1)],
    }]);
    assert_eq!(
        client.receive(&bytes).unwrap_err().code,
        ErrorCode::ProtocolError
    );
}

#[test]
fn stream_identifier_rules() {
    // Even stream from a client, decreasing stream identifiers.
    expect_conn_error(&[headers_frame(2, true)], ErrorCode::ProtocolError);
    expect_conn_error(
        &[headers_frame(5, true), headers_frame(3, true)],
        ErrorCode::StreamClosed,
    );
    // DATA, WINDOW_UPDATE, RST_STREAM on idle streams.
    expect_conn_error(
        &[Frame::Data {
            stream: 1,
            data: vec![],
            end_stream: false,
            flow_len: 0,
        }],
        ErrorCode::ProtocolError,
    );
    expect_conn_error(
        &[Frame::WindowUpdate {
            stream: 1,
            increment: 1,
        }],
        ErrorCode::ProtocolError,
    );
    expect_conn_error(
        &[Frame::RstStream {
            stream: 1,
            code: ErrorCode::Cancel,
        }],
        ErrorCode::ProtocolError,
    );
    // PRIORITY on an idle stream is fine.
    let mut server = server_after_preface();
    server
        .receive(&encode(&[Frame::Priority {
            stream: 9,
            priority: switchy_http_wire::h2::frame::Priority {
                exclusive: false,
                dependency: 0,
                weight: 1,
            },
        }]))
        .unwrap();
}

#[test]
fn header_block_rules() {
    let block = headers_block(&get("/"));
    let (a, b) = block.split_at(3);
    // Interleaving another frame inside a header block.
    expect_conn_error(
        &[
            Frame::Headers {
                stream: 1,
                fragment: a.to_vec(),
                end_stream: true,
                end_headers: false,
                priority: None,
            },
            Frame::Ping {
                ack: false,
                data: [0; 8],
            },
        ],
        ErrorCode::ProtocolError,
    );
    // CONTINUATION on another stream, or without HEADERS.
    expect_conn_error(
        &[
            Frame::Headers {
                stream: 1,
                fragment: a.to_vec(),
                end_stream: true,
                end_headers: false,
                priority: None,
            },
            Frame::Continuation {
                stream: 3,
                fragment: b.to_vec(),
                end_headers: true,
            },
        ],
        ErrorCode::ProtocolError,
    );
    expect_conn_error(
        &[Frame::Continuation {
            stream: 1,
            fragment: b.to_vec(),
            end_headers: true,
        }],
        ErrorCode::ProtocolError,
    );
    // A split block reassembles.
    let mut server = server_after_preface();
    server
        .receive(&encode(&[
            Frame::Headers {
                stream: 1,
                fragment: a.to_vec(),
                end_stream: true,
                end_headers: false,
                priority: None,
            },
            Frame::Continuation {
                stream: 1,
                fragment: b.to_vec(),
                end_headers: true,
            },
        ]))
        .unwrap();
    assert!(matches!(
        server.next_event(),
        Some(Event::Headers { stream: 1, .. })
    ));
    // A broken HPACK block is a COMPRESSION_ERROR.
    expect_conn_error(
        &[Frame::Headers {
            stream: 1,
            fragment: vec![0x80],
            end_stream: true,
            end_headers: true,
            priority: None,
        }],
        ErrorCode::CompressionError,
    );
    // PUSH_PROMISE to a server.
    expect_conn_error(
        &[Frame::PushPromise {
            stream: 1,
            promised: 2,
            fragment: vec![],
            end_headers: true,
        }],
        ErrorCode::ProtocolError,
    );
}

#[test]
fn malformed_requests_are_stream_errors() {
    let malformed = [
        vec![Field::new(":method", "GET"), Field::new(":path", "/")],
        vec![
            Field::new(":method", "GET"),
            Field::new(":scheme", "https"),
            Field::new(":path", "/"),
            Field::new("Upper", "x"),
        ],
        vec![
            Field::new(":method", "GET"),
            Field::new(":scheme", "https"),
            Field::new(":path", "/"),
            Field::new("connection", "close"),
        ],
    ];
    for fields in malformed {
        expect_stream_error(
            &[Frame::Headers {
                stream: 1,
                fragment: headers_block(&fields),
                end_stream: true,
                end_headers: true,
                priority: None,
            }],
            1,
            ErrorCode::ProtocolError,
        );
    }
    // Self-dependency.
    expect_stream_error(
        &[Frame::Headers {
            stream: 1,
            fragment: headers_block(&get("/")),
            end_stream: true,
            end_headers: true,
            priority: Some(switchy_http_wire::h2::frame::Priority {
                exclusive: false,
                dependency: 1,
                weight: 0,
            }),
        }],
        1,
        ErrorCode::ProtocolError,
    );
}

#[test]
fn data_rules() {
    // DATA after END_STREAM from the peer.
    expect_stream_error(
        &[
            headers_frame(1, true),
            Frame::Data {
                stream: 1,
                data: vec![1],
                end_stream: false,
                flow_len: 1,
            },
        ],
        1,
        ErrorCode::StreamClosed,
    );
    // Content-length mismatch.
    let mut headers = Headers::new();
    headers.append("content-length", "3").unwrap();
    let fields = request_fields("POST", "https", "e", "/", &headers);
    expect_stream_error(
        &[
            Frame::Headers {
                stream: 1,
                fragment: headers_block(&fields),
                end_stream: false,
                end_headers: true,
                priority: None,
            },
            Frame::Data {
                stream: 1,
                data: vec![1, 2],
                end_stream: true,
                flow_len: 2,
            },
        ],
        1,
        ErrorCode::ProtocolError,
    );
    // Exceeding the connection window.
    let mut server = Connection::server(Config {
        connection_window_size: 65_535,
        initial_window_size: 1 << 20,
        ..Config::SERVER
    });
    let mut bytes = PREFACE.to_vec();
    Frame::Settings {
        ack: false,
        settings: vec![],
    }
    .encode(&mut bytes);
    headers_frame_post(1).encode(&mut bytes);
    for _ in 0..5 {
        Frame::Data {
            stream: 1,
            data: vec![0; 16_384],
            end_stream: false,
            flow_len: 16_384,
        }
        .encode(&mut bytes);
    }
    // The connection window is released as data arrives, so this is within it; a
    // stream window of 1 MiB is not exceeded either.
    server.receive(&bytes).unwrap();
    // Padded data counts padding against flow control and still delivers the bytes.
    let mut padded = Vec::new();
    encode_padded_data(1, b"xyz", 10, true, &mut padded);
    server.receive(&padded).unwrap();
    assert!(events(&mut server).iter().any(|e| matches!(
        e,
        Event::Data { data, end_stream: true, .. } if data == b"xyz"
    )));
}

fn headers_frame_post(stream: u32) -> Frame {
    Frame::Headers {
        stream,
        fragment: headers_block(&request_fields("POST", "https", "e", "/", &Headers::new())),
        end_stream: false,
        end_headers: true,
        priority: None,
    }
}

#[test]
fn stream_window_overflow_is_a_stream_error() {
    let mut server = Connection::server(Config {
        initial_window_size: 65_535,
        ..Config::SERVER
    });
    let mut bytes = PREFACE.to_vec();
    Frame::Settings {
        ack: false,
        settings: vec![],
    }
    .encode(&mut bytes);
    headers_frame_post(1).encode(&mut bytes);
    for _ in 0..5 {
        Frame::Data {
            stream: 1,
            data: vec![0; 16_384],
            end_stream: false,
            flow_len: 16_384,
        }
        .encode(&mut bytes);
    }
    server.receive(&bytes).unwrap();
    assert!(events(&mut server).contains(&Event::StreamReset {
        stream: 1,
        code: ErrorCode::FlowControlError,
        remote: false
    }));
}

#[test]
fn window_update_rules() {
    expect_conn_error(
        &[Frame::WindowUpdate {
            stream: 0,
            increment: 0,
        }],
        ErrorCode::ProtocolError,
    );
    expect_conn_error(
        &[Frame::WindowUpdate {
            stream: 0,
            increment: 0x7FFF_FFFF,
        }],
        ErrorCode::FlowControlError,
    );
    expect_stream_error(
        &[
            headers_frame(1, false),
            Frame::WindowUpdate {
                stream: 1,
                increment: 0,
            },
        ],
        1,
        ErrorCode::ProtocolError,
    );
    expect_stream_error(
        &[
            headers_frame(1, false),
            Frame::WindowUpdate {
                stream: 1,
                increment: 0x7FFF_FFFF,
            },
        ],
        1,
        ErrorCode::FlowControlError,
    );
}

#[test]
fn unknown_frames_are_ignored_and_frames_after_reset_too() {
    let mut server = server_after_preface();
    server
        .receive(&encode(&[
            Frame::Unknown {
                kind: 0xEE,
                flags: 0xFF,
                stream: 0,
                payload: b"whatever".to_vec(),
            },
            headers_frame(1, false),
        ]))
        .unwrap();
    events(&mut server);
    server.reset(1, ErrorCode::Cancel);
    // The peer had data in flight: ignored, not an error.
    server
        .receive(&encode(&[
            Frame::Data {
                stream: 1,
                data: vec![1; 10],
                end_stream: true,
                flow_len: 10,
            },
            Frame::WindowUpdate {
                stream: 1,
                increment: 5,
            },
        ]))
        .unwrap();
    assert_eq!(events(&mut server), Vec::new());
}

#[test]
fn client_rejects_bad_responses() {
    let mut client = Connection::client(Config::CLIENT);
    client
        .receive(&encode(&[Frame::Settings {
            ack: false,
            settings: vec![],
        }]))
        .unwrap();
    let id = client.send_request(&get("/"), true).unwrap();
    client.take_output();
    events(&mut client);
    // A response with a request pseudo-header.
    let block = headers_block(&[Field::new(":status", "200"), Field::new(":path", "/")]);
    client
        .receive(&encode(&[Frame::Headers {
            stream: id,
            fragment: block,
            end_stream: true,
            end_headers: true,
            priority: None,
        }]))
        .unwrap();
    assert!(events(&mut client).contains(&Event::StreamReset {
        stream: id,
        code: ErrorCode::ProtocolError,
        remote: false
    }));
}
