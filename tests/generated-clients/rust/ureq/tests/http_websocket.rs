//! End-to-end synchronous MessagePack over WebSocket + HTTP + standalone export tests (`rust-ureq`).
#![allow(clippy::result_large_err)]

use std::error::Error as StdError;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

use http_websocket_fixture::HttpWebsocketFixtureError;
use http_websocket_fixture::apis::DefaultApi;
use http_websocket_fixture::messagepack::{decode_record, encode_record};
use http_websocket_fixture::models::{Kind, Problem, Record, Status};
use http_websocket_fixture::runtime::OptionalNullable;
use http_websocket_fixture::runtime::auth::BearerAuth;
use http_websocket_fixture::runtime::client::Client;
use http_websocket_fixture::websocket::{
    EventsChannel, HybridChannel, NotificationsChannel, RecordsChannel, WireFormat,
};
use test_server::msgpack_wire::fixmap;
use tungstenite::Message;
use tungstenite::accept_hdr;
use tungstenite::handshake::derive_accept_key;
use tungstenite::handshake::server::{Request, Response};

fn check_subprotocol_error(
    error: &HttpWebsocketFixtureError,
    expected: &str,
    received: &[Option<&str>],
) {
    let HttpWebsocketFixtureError::HandshakeSubprotocol { offered, selected } = error else {
        panic!("expected subprotocol mismatch, got {error:?}");
    };
    assert_eq!(offered.as_slice(), [expected]);
    assert_eq!(
        selected.iter().map(Option::as_deref).collect::<Vec<_>>(),
        received
    );
}

fn sample_record() -> Record {
    Record {
        id: 42,
        kind: Kind::First,
        payload: vec![0x00, 0xfe, 0xff],
        label: OptionalNullable::Null,
    }
}

fn read_websocket_key(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "client closed before completing HTTP request");
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buf);
    text.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("sec-websocket-key")
                .then(|| value.trim().to_owned())
        })
        .expect("upgrade request must contain Sec-WebSocket-Key")
}

fn server_ws_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push((if fin { 0x80 } else { 0x00 }) | (opcode & 0x0f));
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() <= usize::from(u16::MAX) {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

#[test]
fn same_schema_works_across_standalone_http_and_bidirectional_websocket()
-> Result<(), HttpWebsocketFixtureError> {
    let original = sample_record();

    // 1. Standalone MessagePack round-trip.
    let standalone_bytes = encode_record(&original)?;
    let standalone_decoded = decode_record(&standalone_bytes)?;
    assert_eq!(standalone_decoded.id, 42);
    assert_eq!(standalone_decoded.kind, Kind::First);
    assert_eq!(standalone_decoded.payload, [0x00, 0xfe, 0xff]);
    assert_eq!(standalone_decoded.label, OptionalNullable::Null);

    // 2. Real local WebSocket server verifying path, echoing binary MessagePack,
    //    and sending back a modified Record (with omitted label) before closing.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(req.uri().path(), "/ws/records");
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "nexus.records.msgpack.v1"
            );
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.records.msgpack.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();

        let incoming = ws.read().unwrap();
        let Message::Binary(bytes) = incoming else {
            panic!("expected binary message, got {incoming:?}");
        };
        let echoed = decode_record(&bytes).expect("server decodes client message");
        assert_eq!(echoed.id, 42);
        assert_eq!(echoed.payload, [0x00, 0xfe, 0xff]);
        assert_eq!(echoed.label, OptionalNullable::Null);

        // Send a Ping frame (client must answer and ignore transparently) then a Record with omitted label.
        ws.send(Message::Ping(vec![1, 2, 3].into())).unwrap();
        let reply = Record {
            id: 99,
            kind: Kind::Second,
            payload: vec![0xaa, 0xbb],
            label: OptionalNullable::Missing,
        };
        ws.send(Message::Binary(encode_record(&reply).unwrap().into()))
            .unwrap();

        let pong = ws.read();
        assert!(
            matches!(pong, Ok(Message::Pong(ref data)) if data.as_ref() == [1, 2, 3]),
            "expected pong reply, got {pong:?}"
        );
        assert!(matches!(ws.read(), Ok(Message::Close(_))));
        // A server reports ConnectionClosed after flushing the Close reply.
        assert!(matches!(
            ws.flush(),
            Err(tungstenite::Error::ConnectionClosed)
        ));
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut channel = RecordsChannel::connect(&client)?;
    assert_eq!(channel.subprotocol(), "nexus.records.msgpack.v1");
    assert!(format!("{channel:?}").contains("RecordsChannel"));
    channel.send(&original)?;
    let received = channel.receive().unwrap()?;
    assert_eq!(received.id, 99);
    assert_eq!(received.kind, Kind::Second);
    assert_eq!(received.payload, [0xaa, 0xbb]);
    assert_eq!(received.label, OptionalNullable::Missing);
    channel.close()?;
    assert!(channel.receive().is_none());
    server.join().unwrap();

    // 3. Same generated crate's HTTP client using the same Record schema.
    let http_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let reply_bytes = encode_record(&received)?;
    let http_server = thread::spawn(move || {
        let (mut stream, _) = http_listener.accept().unwrap();
        let mut buf = vec![0u8; 4096];
        let n = stream.read(&mut buf).unwrap();
        let req_text = String::from_utf8_lossy(&buf[..n]);
        assert!(req_text.starts_with("POST /records "));
        let response = [
            format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/msgpack\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reply_bytes.len()
            )
            .into_bytes(),
            reply_bytes,
        ]
        .concat();
        stream.write_all(&response).unwrap();
    });

    let http_client = Client::new(&format!("http://{http_addr}"));
    let resp = DefaultApi::new(&http_client).create_record_msgpack(&original)?;
    assert_eq!(resp.created.unwrap().id, 99);
    http_server.join().unwrap();
    Ok(())
}

#[test]
fn subprotocol_auth_headers_and_clean_close_work() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(req.uri().path(), "/ws/events");
            assert_eq!(
                req.headers().get("authorization").unwrap(),
                "Bearer secret-token"
            );
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "nexus.v1"
            );
            resp.headers_mut()
                .insert("sec-websocket-protocol", "nexus.v1".parse().unwrap());
            Ok(resp)
        })
        .unwrap();

        let problem = fixmap(&[("code", b"\x07"), ("detail", b"\xa5alert")]);
        ws.send(Message::Binary(problem.into())).unwrap();
        ws.close(None).unwrap();
        ws.flush().unwrap();
        // Client must echo the RFC 6455 Close frame before returning None from receive().
        let reply = ws.read();
        assert!(
            matches!(reply, Ok(Message::Close(_))),
            "expected RFC 6455 Close echo from client, got {reply:?}"
        );
    });

    let client =
        Client::new(&format!("ws://{addr}")).with_auth(Arc::new(BearerAuth::new("secret-token")));
    let mut events = EventsChannel::connect(&client).unwrap();
    let Problem { code, detail } = events.receive().unwrap().unwrap();
    assert_eq!((code, detail.as_str()), (7, "alert"));
    assert!(events.receive().is_none(), "server close yields None");
    assert!(
        events.receive().is_none(),
        "receive() stays fused after server close"
    );
    server.join().unwrap();
}

#[test]
fn rejects_text_malformed_binary_trailing_bytes_and_bad_handshakes() {
    // 1. Text frame, truncated MessagePack, and trailing bytes are rejected.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |_req: &Request, mut resp: Response| {
            resp.headers_mut()
                .insert("sec-websocket-protocol", "nexus.v1".parse().unwrap());
            Ok(resp)
        })
        .unwrap();

        ws.send(Message::Text("{\"code\":1,\"detail\":\"no\"}".into()))
            .unwrap();
        ws.send(Message::Binary(vec![0x82].into())).unwrap();
        let mut with_trailing = fixmap(&[("code", b"\x01"), ("detail", b"\xa2ok")]);
        with_trailing.push(0x00);
        ws.send(Message::Binary(with_trailing.into())).unwrap();
        ws.close(None).unwrap();
        ws.flush().unwrap();
        let _ = ws.read();
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut events = EventsChannel::connect(&client).unwrap();
    let text_err = events.receive().unwrap().unwrap_err();
    assert!(matches!(
        text_err,
        HttpWebsocketFixtureError::UnexpectedText
    ));
    assert!(text_err.source().is_none());
    assert!(text_err.to_string().contains("unexpected text message"));

    let truncated_err = events.receive().unwrap().unwrap_err();
    assert!(matches!(
        truncated_err,
        HttpWebsocketFixtureError::Decode(_)
    ));
    assert!(truncated_err.source().unwrap().is::<std::io::Error>());
    assert!(truncated_err.to_string().contains("MessagePack"));

    let trailing_err = events.receive().unwrap().unwrap_err();
    assert!(matches!(
        trailing_err,
        HttpWebsocketFixtureError::TrailingBytes
    ));
    assert!(trailing_err.source().is_none());

    assert!(events.receive().is_none());
    server.join().unwrap();

    // 2. Mismatched subprotocol fails handshake with clear message & None source.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |_req: &Request, resp: Response| Ok(resp)).unwrap();
        let _ = ws.read();
    });

    let client = Client::new(&format!("http://{addr}"));
    let err = EventsChannel::connect(&client).expect_err("missing subprotocol must fail handshake");
    check_subprotocol_error(&err, "nexus.v1", &[]);
    assert!(err.source().is_none());
    server.join().unwrap();

    // 3. Non-101 HTTP response fails handshake.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });

    let client = Client::new(&format!("http://{addr}"));
    let err = RecordsChannel::connect(&client).expect_err("403 must fail handshake");
    assert!(
        matches!(
            err,
            HttpWebsocketFixtureError::HandshakeStatus { status: 403 }
        ),
        "{err}"
    );
    server.join().unwrap();
}

#[test]
fn reassembles_fragmented_binary_frames_and_handles_large_payloads() {
    // 1. RFC 6455 fragmented binary message (FIN=0 Binary + FIN=0 Continuation + FIN=1 Continuation).
    let expected = Record {
        id: 777,
        kind: Kind::Second,
        payload: vec![0x10, 0x20, 0x30, 0x40, 0x50, 0x60],
        label: OptionalNullable::Value("fragmented".into()),
    };
    let encoded = encode_record(&expected).unwrap();
    assert!(encoded.len() >= 12);
    let split1 = encoded.len() / 3;
    let split2 = (encoded.len() * 2) / 3;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let key = read_websocket_key(&mut stream);
        let accept = derive_accept_key(key.as_bytes());
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: WebSocket\r\n\
             Connection: keep-alive, Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\
             Sec-WebSocket-Protocol: nexus.records.msgpack.v1\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).unwrap();

        stream
            .write_all(&server_ws_frame(false, 0x2, &encoded[..split1]))
            .unwrap();
        stream
            .write_all(&server_ws_frame(false, 0x0, &encoded[split1..split2]))
            .unwrap();
        stream
            .write_all(&server_ws_frame(true, 0x0, &encoded[split2..]))
            .unwrap();
        stream.write_all(&server_ws_frame(true, 0x8, &[])).unwrap();
        stream.flush().unwrap();
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut channel = RecordsChannel::connect(&client).unwrap();
    let received = channel.receive().unwrap().unwrap();
    assert_eq!(received.id, expected.id);
    assert_eq!(received.kind, expected.kind);
    assert_eq!(received.payload, expected.payload);
    assert_eq!(received.label, expected.label);
    assert!(channel.receive().is_none());
    server.join().unwrap();

    // 2. Large binary message (> 64 KiB -> WebSocket 64-bit length + MessagePack bin32).
    let large_send = Record {
        id: 100,
        kind: Kind::First,
        payload: (0..70_000).map(|i| (i % 251) as u8).collect(),
        label: OptionalNullable::Value("large-send".into()),
    };
    let large_reply = Record {
        id: 200,
        kind: Kind::Second,
        payload: (0..70_000).map(|i| ((i * 7 + 3) % 251) as u8).collect(),
        label: OptionalNullable::Missing,
    };
    let expected_send_payload = large_send.payload.clone();
    let reply_clone = large_reply.clone();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |_req: &Request, mut resp: Response| {
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.records.msgpack.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();
        let Message::Binary(incoming) = ws.read().unwrap() else {
            panic!("expected large binary frame");
        };
        assert!(incoming.len() > 70_000);
        let decoded = decode_record(&incoming).unwrap();
        assert_eq!(decoded.id, 100);
        assert_eq!(decoded.payload, expected_send_payload);

        ws.send(Message::Binary(encode_record(&reply_clone).unwrap().into()))
            .unwrap();
        let _ = ws.read();
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut channel = RecordsChannel::connect(&client).unwrap();
    channel.send(&large_send).unwrap();
    let received = channel.receive().unwrap().unwrap();
    assert_eq!(received.id, 200);
    assert_eq!(received.kind, Kind::Second);
    assert_eq!(received.payload, large_reply.payload);
    assert_eq!(received.label, OptionalNullable::Missing);
    channel.close().unwrap();
    server.join().unwrap();
    // The server dropped its queued reply. Sending Close is not evidence of peer closure.
    assert!(matches!(
        channel.receive(),
        Some(Err(HttpWebsocketFixtureError::WebSocket(_)))
    ));
}

#[test]
fn rejects_every_malformed_handshake_and_handles_abrupt_eof() {
    type HandshakeCase = (&'static str, fn(&str) -> String);
    let bad_handshakes: &[HandshakeCase] = &[
        ("Handshake", |_| String::new()),
        ("Sec-WebSocket-Extensions", |accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: nexus.records.msgpack.v1\r\nSec-WebSocket-Extensions: permessage-deflate\r\n\r\n"
            )
        }),
        ("Upgrade", |accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\r\n"
            )
        }),
        ("Connection", |accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\r\n"
            )
        }),
        ("Sec-WebSocket-Accept", |_accept| {
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: invalid-accept-key==\r\n\r\n"
                .to_owned()
        }),
        ("Sec-WebSocket-Accept", |accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\r\n"
            )
        }),
        ("subprotocol", |accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Protocol: unsolicited.v1\r\n\r\n"
            )
        }),
    ];

    for &(expected_fragment, build_response) in bad_handshakes {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let key = read_websocket_key(&mut stream);
            let accept = derive_accept_key(key.as_bytes());
            stream
                .write_all(build_response(&accept).as_bytes())
                .unwrap();
        });

        let client = Client::new(&format!("http://{addr}"));
        let err = RecordsChannel::connect(&client)
            .err()
            .unwrap_or_else(|| panic!("handshake missing {expected_fragment} must fail"));
        match expected_fragment {
            "Handshake" => {
                assert!(matches!(err, HttpWebsocketFixtureError::WebSocket(_)));
                assert!(err.source().unwrap().is::<tungstenite::Error>());
            }
            "subprotocol" => {
                check_subprotocol_error(&err, "nexus.records.msgpack.v1", &[Some("unsolicited.v1")])
            }
            expected => assert!(
                matches!(err, HttpWebsocketFixtureError::HandshakeHeader { name } if name == expected),
                "{err:?}"
            ),
        }
        server.join().unwrap();
    }

    // Abrupt TCP EOF without a WebSocket Close frame must not hang or panic.
    let first_record = sample_record();
    let first_bytes = encode_record(&first_record).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let key = read_websocket_key(&mut stream);
        let accept = derive_accept_key(key.as_bytes());
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\
             Sec-WebSocket-Protocol: nexus.records.msgpack.v1\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream
            .write_all(&server_ws_frame(true, 0x2, &first_bytes))
            .unwrap();
        stream.flush().unwrap();
        drop(stream);
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut channel = RecordsChannel::connect(&client).unwrap();
    let first = channel.receive().unwrap().unwrap();
    assert_eq!(first.id, first_record.id);
    let after_eof = channel.receive();
    assert!(
        matches!(
            after_eof,
            None | Some(Err(HttpWebsocketFixtureError::WebSocket(_)))
        ),
        "abrupt EOF must end stream or surface WebSocket error, got {after_eof:?}"
    );
    if let Some(Err(ref err)) = after_eof {
        assert!(err.source().is_some());
        assert!(err.to_string().contains("WebSocket"));
    }
    server.join().unwrap();
}

#[test]
fn uppercase_ws_prefix_wrong_and_duplicate_subprotocols_transport_error_and_tls_client_hello() {
    // 1. Uppercase WS:// with a base URL path prefix normalizes to ws:// and preserves prefix.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(req.uri().path(), "/api/v1/ws/records");
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.records.msgpack.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();
        let _ = ws.close(None);
        let _ = ws.flush();
    });
    let client = Client::new(&format!("WS://{addr}/api/v1/"));
    let mut channel = RecordsChannel::connect(&client).unwrap();
    let mut invalid = sample_record();
    invalid.id = 1 << 53;
    let send_err = channel.send(&invalid).unwrap_err();
    assert!(matches!(
        send_err,
        HttpWebsocketFixtureError::Field { name: "id", ref source } if matches!(source.as_ref(), HttpWebsocketFixtureError::IntegerOutOfRange)
    ));
    assert!(send_err.source().is_some());
    assert!(channel.receive().is_none());
    server.join().unwrap();

    // 2. Wrong subprotocol and duplicate Sec-WebSocket-Protocol headers are rejected.
    for (extra_headers, expected) in [
        (
            "Sec-WebSocket-Protocol: other.v1\r\n",
            vec![Some("other.v1")],
        ),
        (
            "Sec-WebSocket-Protocol: nexus.v1\r\nSec-WebSocket-Protocol: nexus.v1\r\n",
            vec![Some("nexus.v1"), Some("nexus.v1")],
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let key = read_websocket_key(&mut stream);
            let accept = derive_accept_key(key.as_bytes());
            let response = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 {extra_headers}\r\n"
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let client = Client::new(&format!("http://{addr}"));
        let err = EventsChannel::connect(&client)
            .expect_err("invalid subprotocol response must fail handshake");
        check_subprotocol_error(&err, "nexus.v1", &expected);
        server.join().unwrap();
    }

    // 3. Connection refused surfaces HttpWebsocketFixtureError::WebSocket with Error::source() intact.
    let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let client = Client::new(&format!("http://{closed_addr}"));
    let err = RecordsChannel::connect(&client).expect_err("connection to closed port must fail");
    assert!(
        matches!(err, HttpWebsocketFixtureError::WebSocket(_)),
        "expected HttpWebsocketFixtureError::WebSocket, got {err:?}"
    );
    assert!(err.source().is_some());

    // 4. `wss://` and `https://` initiate TLS (ClientHello 0x16), never downgrading to plaintext.
    for scheme in ["wss", "https"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut first = [0u8; 1];
            let _ = stream.read(&mut first);
            assert_eq!(
                first[0], 0x16,
                "{scheme}:// must initiate TLS handshake, not plaintext GET"
            );
            drop(stream);
        });
        let tls_client = Client::new(&format!("{scheme}://{addr}"));
        let tls_err = RecordsChannel::connect(&tls_client)
            .expect_err("plaintext drop after TLS ClientHello must fail");
        assert!(
            matches!(tls_err, HttpWebsocketFixtureError::WebSocket(_)),
            "{tls_err:?}"
        );
        server.join().unwrap();
    }
}

#[test]
fn json_default_websocket_channel_uses_text_frames_and_rejects_binary() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(req.uri().path(), "/ws/notifications");
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "nexus.status.json.v1"
            );
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.status.json.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();

        let Message::Text(incoming) = ws.read().unwrap() else {
            panic!("expected JSON text frame on NotificationsChannel");
        };
        let parsed: Status = serde_json::from_str(&incoming).unwrap();
        assert!(parsed.ready);

        ws.send(Message::Text(r#"{"ready":false}"#.into())).unwrap();
        ws.send(Message::Binary(vec![0x81, 0xa5].into())).unwrap();
        ws.send(Message::Text("{bad-json".into())).unwrap();
        ws.close(None).unwrap();
        ws.flush().unwrap();
        let _ = ws.read();
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut channel = NotificationsChannel::connect(&client).unwrap();
    assert_eq!(channel.subprotocol(), "nexus.status.json.v1");
    channel.send(&Status { ready: true }).unwrap();

    let reply = channel.receive().unwrap().unwrap();
    assert!(!reply.ready);

    let bin_err = channel.receive().unwrap().unwrap_err();
    assert!(matches!(
        bin_err,
        HttpWebsocketFixtureError::UnexpectedBinary
    ));
    assert!(bin_err.source().is_none());
    assert!(bin_err.to_string().contains("unexpected binary message"));

    let json_err = channel.receive().unwrap().unwrap_err();
    assert!(matches!(
        json_err,
        HttpWebsocketFixtureError::Deserialize(_)
    ));
    assert!(json_err.source().unwrap().is::<serde_json::Error>());
    assert!(json_err.to_string().contains("JSON"));

    assert!(channel.receive().is_none());
    server.join().unwrap();
}

#[test]
fn dual_format_websocket_channel_negotiates_subprotocol_and_enforces_frame_kind() {
    let original = sample_record();

    // 1. Server picks MessagePack from the dual offer.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(req.uri().path(), "/ws/hybrid");
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "nexus.hybrid.msgpack.v1, nexus.hybrid.json.v1"
            );
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.hybrid.msgpack.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();

        let Message::Binary(bytes) = ws.read().unwrap() else {
            panic!("expected binary frame after selecting MessagePack subprotocol");
        };
        let echoed = decode_record(&bytes).unwrap();
        assert_eq!(echoed.id, 42);
        ws.send(Message::Binary(bytes)).unwrap();
        ws.send(Message::Text(r#"{"id":1}"#.into())).unwrap();
        ws.close(None).unwrap();
        ws.flush().unwrap();
        let _ = ws.read();
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut mp_channel = HybridChannel::connect(&client).unwrap();
    assert_eq!(mp_channel.format(), WireFormat::MessagePack);
    assert_eq!(mp_channel.subprotocol(), "nexus.hybrid.msgpack.v1");
    mp_channel.send(&original).unwrap();
    let received = mp_channel.receive().unwrap().unwrap();
    assert_eq!(received.id, 42);
    assert_eq!(received.label, OptionalNullable::Null);
    assert!(matches!(
        mp_channel.receive().unwrap(),
        Err(HttpWebsocketFixtureError::UnexpectedText)
    ));
    assert!(mp_channel.receive().is_none());
    server.join().unwrap();

    // 2. Server picks JSON from the dual offer.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "nexus.hybrid.msgpack.v1, nexus.hybrid.json.v1"
            );
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.hybrid.json.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();

        let Message::Text(text) = ws.read().unwrap() else {
            panic!("expected text frame after selecting JSON subprotocol");
        };
        let parsed: Record = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.id, 42);
        assert_eq!(parsed.label, OptionalNullable::Null);
        ws.send(Message::Text(text)).unwrap();
        ws.send(Message::Binary(vec![0x80].into())).unwrap();
        ws.close(None).unwrap();
        ws.flush().unwrap();
        let _ = ws.read();
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut json_channel = HybridChannel::connect(&client).unwrap();
    assert_eq!(json_channel.format(), WireFormat::Json);
    assert_eq!(json_channel.subprotocol(), "nexus.hybrid.json.v1");
    json_channel.send(&original).unwrap();
    let received = json_channel.receive().unwrap().unwrap();
    assert_eq!(received.id, 42);
    assert_eq!(received.label, OptionalNullable::Null);
    assert!(matches!(
        json_channel.receive().unwrap(),
        Err(HttpWebsocketFixtureError::UnexpectedBinary)
    ));
    assert!(json_channel.receive().is_none());
    server.join().unwrap();

    // 3. `connect_with_format(WireFormat::Json)` offers ONLY the JSON subprotocol
    //    and rejects a server that responds with the MessagePack subprotocol.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "nexus.hybrid.json.v1"
            );
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.hybrid.json.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();
        let _ = ws.close(None);
        let _ = ws.flush();
        let _ = ws.read();
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut pinned = HybridChannel::connect_with_format(&client, WireFormat::Json).unwrap();
    assert_eq!(pinned.format(), WireFormat::Json);
    assert_eq!(pinned.subprotocol(), "nexus.hybrid.json.v1");
    assert!(pinned.receive().is_none());
    server.join().unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "nexus.hybrid.json.v1"
            );
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.hybrid.msgpack.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();
        let _ = ws.read();
    });

    let client = Client::new(&format!("http://{addr}"));
    let err = HybridChannel::connect_with_format(&client, WireFormat::Json)
        .expect_err("pinned JSON connect must reject MessagePack subprotocol");
    check_subprotocol_error(
        &err,
        "nexus.hybrid.json.v1",
        &[Some("nexus.hybrid.msgpack.v1")],
    );
    server.join().unwrap();
}
