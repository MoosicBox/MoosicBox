//! RFC 6455 conformance: handshake and framing.
#![allow(clippy::unwrap_used)]

use switchy_http_wire::{
    Headers, Limits, Parsed, Url, parse_request, parse_response,
    ws::{
        CloseFrame, Decoder, HandshakeError, Message, Role, Upgrade, WsError, accept_key,
        check_client_response, client_key, client_request, encode,
    },
};

#[test]
fn accept_key_matches_the_rfc_example() {
    // RFC 6455 section 1.3.
    assert_eq!(
        accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
    assert_eq!(client_key(*b"the sample nonce"), "dGhlIHNhbXBsZSBub25jZQ==");
}

#[test]
fn client_and_server_handshake_agree() {
    let url = Url::parse("wss://relay.example/v1/publisher/ws?x=1").unwrap();
    let key = client_key([7; 16]);
    let mut extra = Headers::new();
    extra.append("Authorization", "Bearer k").unwrap();
    extra.append("Host", "evil").unwrap();
    let request = client_request(&url, &key, &["bmux-observe-v1", "other"], &extra).unwrap();
    assert_eq!(request.target, "/v1/publisher/ws?x=1");
    assert_eq!(request.headers.get("host"), Some("relay.example"));
    assert_eq!(request.headers.get("authorization"), Some("Bearer k"));

    // Round-trip through the wire so the server sees exactly what is sent.
    let mut bytes = Vec::new();
    request.encode(&mut bytes);
    let Ok(Parsed::Complete(received, _)) = parse_request(&bytes, &Limits::DEFAULT) else {
        panic!()
    };
    assert!(Upgrade::requested(&received));
    let upgrade = Upgrade::from_request(&received).unwrap();
    assert_eq!(upgrade.protocols, ["bmux-observe-v1", "other"]);
    let protocol = upgrade.select(&["other", "bmux-observe-v1"]);
    assert_eq!(protocol.as_deref(), Some("bmux-observe-v1"));
    let response = upgrade.accept(protocol.as_deref());
    let mut bytes = Vec::new();
    response.encode(&mut bytes);
    let Ok(Parsed::Complete(received, _)) = parse_response(&bytes, &Limits::DEFAULT) else {
        panic!()
    };
    assert_eq!(
        check_client_response(&received, &key, &["bmux-observe-v1", "other"]),
        Ok(Some("bmux-observe-v1".to_owned()))
    );
}

#[test]
fn client_rejects_bad_server_answers() {
    let key = client_key([1; 16]);
    let upgrade = Upgrade {
        key: key.clone(),
        protocols: vec!["a".to_owned()],
    };
    let good = upgrade.accept(None);
    assert_eq!(check_client_response(&good, &key, &[]), Ok(None));

    let mut wrong_status = good.clone();
    wrong_status.status = 401;
    assert_eq!(
        check_client_response(&wrong_status, &key, &[]),
        Err(HandshakeError::Status(401))
    );
    assert_eq!(
        check_client_response(&good, &client_key([2; 16]), &[]),
        Err(HandshakeError::Field("Sec-WebSocket-Accept"))
    );
    let mut unrequested = good.clone();
    unrequested
        .headers
        .append("Sec-WebSocket-Protocol", "b")
        .unwrap();
    assert_eq!(
        check_client_response(&unrequested, &key, &["a"]),
        Err(HandshakeError::Field("Sec-WebSocket-Protocol"))
    );
    let mut extension = good.clone();
    extension
        .headers
        .append("Sec-WebSocket-Extensions", "permessage-deflate")
        .unwrap();
    assert_eq!(
        check_client_response(&extension, &key, &[]),
        Err(HandshakeError::Field("Sec-WebSocket-Extensions"))
    );
    let mut no_upgrade = good;
    no_upgrade.headers.remove("upgrade");
    assert_eq!(
        check_client_response(&no_upgrade, &key, &[]),
        Err(HandshakeError::Field("Upgrade"))
    );
}

fn server_sees(raw: &str) -> Result<Upgrade, HandshakeError> {
    let Ok(Parsed::Complete(request, _)) = parse_request(raw.as_bytes(), &Limits::DEFAULT) else {
        panic!("{raw}")
    };
    Upgrade::from_request(&request)
}

#[test]
fn server_validates_opening_requests() {
    let valid = "GET /ws HTTP/1.1\r\nHost: a\r\nUpgrade: WebSocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
    assert!(server_sees(valid).is_ok());
    assert_eq!(
        server_sees(&valid.replace("GET", "POST")),
        Err(HandshakeError::Field("method"))
    );
    assert_eq!(
        server_sees(&valid.replace("Version: 13", "Version: 8")),
        Err(HandshakeError::Version)
    );
    assert_eq!(
        server_sees(&valid.replace("Upgrade: WebSocket\r\n", "")),
        Err(HandshakeError::Field("Upgrade"))
    );
    assert_eq!(
        server_sees(&valid.replace("keep-alive, Upgrade", "keep-alive")),
        Err(HandshakeError::Field("Connection"))
    );
    // The key must be base64 of exactly 16 bytes.
    assert_eq!(
        server_sees(&valid.replace("dGhlIHNhbXBsZSBub25jZQ==", "c2hvcnQ=")),
        Err(HandshakeError::Field("Sec-WebSocket-Key"))
    );
    assert_eq!(
        server_sees(&valid.replace(
            "Sec-WebSocket-Version",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version"
        )),
        Err(HandshakeError::Field("Sec-WebSocket-Key"))
    );
}

fn round_trip(message: &Message, from: Role) -> Message {
    let mut bytes = Vec::new();
    let mask = (from == Role::Client).then_some([0x37, 0xfa, 0x21, 0x3d]);
    encode(message, mask, &mut bytes);
    let to = if from == Role::Client {
        Role::Server
    } else {
        Role::Client
    };
    let mut decoder = Decoder::new(to, 1 << 20, 1 << 20);
    let (decoded, taken) = decoder.decode(&bytes).unwrap();
    assert_eq!(taken, bytes.len());
    decoded.unwrap()
}

#[test]
fn messages_round_trip_in_both_directions() {
    let messages = [
        Message::Text("Hello".to_owned()),
        Message::Text(String::new()),
        Message::Binary(vec![0xAB; 125]),
        Message::Binary(vec![1; 126]),
        Message::Binary(vec![2; 65_535]),
        Message::Binary(vec![3; 65_536]),
        Message::Ping(b"p".to_vec()),
        Message::Pong(Vec::new()),
        Message::Close(None),
        Message::Close(Some(CloseFrame {
            code: 1000,
            reason: "bye".to_owned(),
        })),
    ];
    for message in &messages {
        assert_eq!(&round_trip(message, Role::Client), message);
        assert_eq!(&round_trip(message, Role::Server), message);
    }
}

#[test]
fn rfc_examples_decode() {
    // RFC 6455 section 5.7.
    let mut client = Decoder::new(Role::Client, 1024, 1024);
    assert_eq!(
        client.decode(&[0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f]),
        Ok((Some(Message::Text("Hello".to_owned())), 7))
    );
    let mut server = Decoder::new(Role::Server, 1024, 1024);
    assert_eq!(
        server.decode(&[
            0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58
        ]),
        Ok((Some(Message::Text("Hello".to_owned())), 11))
    );
    // Fragmented: "Hel" then "lo".
    let mut client = Decoder::new(Role::Client, 1024, 1024);
    let bytes = [0x01, 0x03, 0x48, 0x65, 0x6c, 0x80, 0x02, 0x6c, 0x6f];
    assert_eq!(
        client.decode(&bytes),
        Ok((Some(Message::Text("Hello".to_owned())), 9))
    );
    // Encoding the unmasked example gives the same bytes.
    let mut out = Vec::new();
    encode(&Message::Text("Hello".to_owned()), None, &mut out);
    assert_eq!(out, [0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f]);
}

#[test]
fn partial_frames_wait_and_control_frames_interleave() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&[0x01, 0x03, b'H', b'e', b'l']);
    bytes.extend_from_slice(&[0x89, 0x01, b'!']); // ping between fragments
    bytes.extend_from_slice(&[0x80, 0x02, b'l', b'o']);
    let mut decoder = Decoder::new(Role::Client, 1024, 1024);
    for end in 0..5 {
        assert_eq!(decoder.decode(&bytes[..end]), Ok((None, 0)), "{end}");
    }
    // A fragment is taken without a message.
    assert_eq!(decoder.clone().decode(&bytes[..7]), Ok((None, 5)));
    let ping = Message::Ping(b"!".to_vec());
    assert_eq!(decoder.decode(&bytes), Ok((Some(ping), 8)));
    let hello = Message::Text("Hello".to_owned());
    assert_eq!(decoder.decode(&bytes[8..]), Ok((Some(hello), 4)));
    assert_eq!(decoder.decode(&[]), Ok((None, 0)));
}

/// A frame to `to`, whose payload is masked if that is a server.
fn frame(to: Role, first: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    let bit = if to == Role::Server { 0x80 } else { 0 };
    match payload.len() {
        length @ 0..126 => out.push(bit | u8::try_from(length).unwrap()),
        length @ 126..65_536 => {
            out.push(bit | 126);
            out.extend(u16::try_from(length).unwrap().to_be_bytes());
        }
        length => {
            out.push(bit | 127);
            out.extend((length as u64).to_be_bytes());
        }
    }
    let mask = if to == Role::Server {
        [0x37, 0xfa, 0x21, first]
    } else {
        [0; 4]
    };
    if to == Role::Server {
        out.extend(mask);
    }
    out.extend(payload.iter().zip(mask.iter().cycle()).map(|(a, b)| a ^ b));
    out
}

/// The messages of a stream that arrives in `pieces`, read as a connection reads them.
fn read(role: Role, pieces: &[&[u8]]) -> Result<Vec<Message>, WsError> {
    let mut decoder = Decoder::new(role, 1000, 1000);
    let mut buffer = Vec::new();
    let mut messages = Vec::new();
    for piece in pieces {
        buffer.extend_from_slice(piece);
        loop {
            let (message, taken) = decoder.decode(&buffer)?;
            buffer.drain(..taken);
            let Some(message) = message else {
                break;
            };
            messages.push(message);
        }
    }
    assert!(buffer.is_empty(), "{buffer:?} was not taken");
    Ok(messages)
}

#[test]
fn messages_are_the_same_however_they_arrive() {
    let long = vec![7; 300];
    let close = [&1000_u16.to_be_bytes()[..], b"bye"].concat();
    let sequence: &[(u8, &[u8])] = &[
        (0x81, b"whole"),
        // Fragments, of which some are empty and one ends inside a character.
        (0x01, b"\xc3"),
        (0x00, b""),
        (0x00, b"\xa9 a"),
        (0x80, b"b"),
        // Control frames between fragments.
        (0x89, b"alone"),
        (0x02, b""),
        (0x89, b"one"),
        (0x8a, b""),
        (0x00, &long),
        (0x89, b"two"),
        (0x00, b"xy"),
        (0x80, b""),
        (0x82, &long),
        (0x01, b""),
        (0x80, b""),
        (0x01, b"never whole"),
        (0x88, &close),
    ];
    let expected = [
        Message::Text("whole".to_owned()),
        Message::Text("\u{e9} ab".to_owned()),
        Message::Ping(b"alone".to_vec()),
        Message::Ping(b"one".to_vec()),
        Message::Pong(Vec::new()),
        Message::Ping(b"two".to_vec()),
        Message::Binary([&long[..], b"xy"].concat()),
        Message::Binary(long.clone()),
        Message::Text(String::new()),
        Message::Close(Some(CloseFrame {
            code: 1000,
            reason: "bye".to_owned(),
        })),
    ];
    for role in [Role::Client, Role::Server] {
        let bytes: Vec<u8> = (sequence.iter())
            .flat_map(|(first, payload)| frame(role, *first, payload))
            .collect();
        assert_eq!(read(role, &[&bytes]).unwrap(), expected);
        for at in 0..=bytes.len() {
            let pieces = [&bytes[..at], &bytes[at..]];
            assert_eq!(read(role, &pieces).unwrap(), expected, "{role:?} {at}");
        }
        for size in 1..20 {
            let pieces: Vec<&[u8]> = bytes.chunks(size).collect();
            assert_eq!(read(role, &pieces).unwrap(), expected, "{role:?} {size}");
        }
    }
}

#[test]
fn a_message_is_refused_by_what_its_frames_announce() {
    for role in [Role::Client, Role::Server] {
        let mut decoder = Decoder::new(role, 64, 100);
        // Many small fragments are fine up to the limit, which their payloads share.
        let mut bytes = frame(role, 0x02, &[1; 50]);
        bytes.extend(frame(role, 0x00, &[2; 49]));
        assert_eq!(decoder.decode(&bytes), Ok((None, bytes.len())));
        assert_eq!(decoder.clone().decode(&frame(role, 0x80, &[3])), {
            let taken = frame(role, 0x80, &[3]).len();
            let data = [&[1; 50][..], &[2; 49], &[3]].concat();
            Ok((Some(Message::Binary(data)), taken))
        });
        // One byte more, and none of its payload came. A ping does not count.
        assert!(decoder.decode(&frame(role, 0x89, &[0; 60])).is_ok());
        let next = frame(role, 0x00, &[3; 2]);
        assert_eq!(decoder.decode(&next[..2]), Err(WsError::TooLarge));
        // A single frame over the limit for messages.
        let mut decoder = Decoder::new(role, 100, 20);
        let next = frame(role, 0x82, &[3; 21]);
        assert_eq!(decoder.decode(&next[..2]), Err(WsError::TooLarge));
    }
}

fn decode_error(role: Role, bytes: &[u8]) -> WsError {
    Decoder::new(role, 64, 100).decode(bytes).unwrap_err()
}

#[test]
fn framing_violations_are_rejected() {
    let protocol = |error: WsError| matches!(error, WsError::Protocol(_));
    // Masking direction.
    assert!(protocol(decode_error(Role::Server, &[0x81, 0x01, b'a'])));
    assert!(protocol(decode_error(
        Role::Client,
        &[0x81, 0x81, 0, 0, 0, 0, b'a']
    )));
    // Reserved bits without an extension.
    assert!(protocol(decode_error(Role::Client, &[0xC1, 0x01, b'a'])));
    // Unknown opcodes.
    assert!(protocol(decode_error(Role::Client, &[0x83, 0x00])));
    assert!(protocol(decode_error(Role::Client, &[0x8B, 0x00])));
    // Fragmented and oversized control frames.
    assert!(protocol(decode_error(Role::Client, &[0x09, 0x00])));
    assert!(protocol(decode_error(
        Role::Client,
        &[0x89, 0x7E, 0x00, 0x7E]
    )));
    // Continuation without a start, and a new message inside a fragmented one.
    assert!(protocol(decode_error(Role::Client, &[0x80, 0x00])));
    assert!(protocol(decode_error(
        Role::Client,
        &[0x01, 0x01, b'a', 0x81, 0x01, b'b']
    )));
    // Non-minimal lengths and the 64-bit high bit.
    assert!(protocol(decode_error(
        Role::Client,
        &[0x82, 0x7E, 0x00, 0x05]
    )));
    assert!(protocol(decode_error(
        Role::Client,
        &[0x82, 0x7F, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF]
    )));
    assert!(protocol(decode_error(
        Role::Client,
        &[0x82, 0x7F, 0x80, 0, 0, 0, 0, 0, 0, 0]
    )));
    // Close payloads.
    assert!(protocol(decode_error(Role::Client, &[0x88, 0x01, 0x03])));
    for code in [0_u16, 999, 1004, 1005, 1006, 1015, 2999, 5000] {
        let [high, low] = code.to_be_bytes();
        assert!(
            protocol(decode_error(Role::Client, &[0x88, 0x02, high, low])),
            "{code}"
        );
    }
    assert_eq!(
        decode_error(Role::Client, &[0x88, 0x03, 0x03, 0xE8, 0xFF]),
        WsError::InvalidUtf8
    );
    assert_eq!(
        decode_error(Role::Client, &[0x81, 0x02, 0xC3, 0x28]),
        WsError::InvalidUtf8
    );
}

#[test]
fn frame_and_message_sizes_are_bounded() {
    // Frame over 64 bytes.
    let mut bytes = vec![0x82, 65];
    bytes.extend_from_slice(&[0; 65]);
    let error = decode_error(Role::Client, &bytes);
    assert_eq!(error, WsError::TooLarge);
    assert_eq!(error.close_code(), 1009);
    // A frame declaring a huge length fails before its payload arrives.
    assert_eq!(
        decode_error(Role::Client, &[0x82, 0x7F, 0, 0, 0, 1, 0, 0, 0, 0]),
        WsError::TooLarge
    );
    // A message of two 60-byte fragments passes the 100-byte message limit.
    let mut bytes = vec![0x02, 60];
    bytes.extend_from_slice(&[0; 60]);
    bytes.extend_from_slice(&[0x80, 60]);
    bytes.extend_from_slice(&[0; 60]);
    assert_eq!(decode_error(Role::Client, &bytes), WsError::TooLarge);
}

#[test]
fn text_split_inside_a_character_is_valid_once_complete() {
    // "é" is C3 A9; split across fragments.
    let bytes = [0x01, 0x01, 0xC3, 0x80, 0x01, 0xA9];
    let mut decoder = Decoder::new(Role::Client, 64, 64);
    assert_eq!(
        decoder.decode(&bytes),
        Ok((Some(Message::Text("\u{e9}".to_owned())), 6))
    );
}

#[test]
fn close_codes_are_those_registered() {
    let sent = |code: u16| {
        read(
            Role::Server,
            &[&frame(Role::Server, 0x88, &code.to_be_bytes())],
        )
    };
    for code in [1000, 1003, 1007, 1012, 1013, 1014, 3000, 4999] {
        let close = CloseFrame {
            code,
            reason: String::new(),
        };
        assert_eq!(sent(code), Ok(vec![Message::Close(Some(close))]), "{code}");
    }
    for code in [0, 999, 1004, 1005, 1006, 1015, 1016, 2999, 5000] {
        assert!(sent(code).is_err(), "{code}");
    }
}

#[test]
fn masks_cover_payloads_of_every_length() {
    let mask = [0x11, 0x22, 0x33, 0x44];
    for length in 0..40_u8 {
        let payload: Vec<u8> = (0..length).collect();
        let mut out = Vec::new();
        encode(&Message::Binary(payload.clone()), Some(mask), &mut out);
        let masked: Vec<u8> = (payload.iter().enumerate())
            .map(|(index, byte)| byte ^ mask[index % 4])
            .collect();
        assert_eq!(out[6..], masked, "{length}");
    }
}
