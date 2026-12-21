//! Synchronous HTTP and WebSocket drivers for the shared utoipa contract.

mod contract;

use contract::{
    BinaryCommand, JsonCommand, ServerEvent, ServerProblem, ServerRecord, ServerStatus, sample_pair,
};
use std::net::TcpListener;
use std::thread;

use test_server::spawn_capturing_server as serve_once;
use tungstenite::Message;
use tungstenite::accept_hdr;
use tungstenite::handshake::server::{Request, Response};
use utoipa_messagepack_fixture::apis::DefaultApi;
use utoipa_messagepack_fixture::models::{
    BinaryCommand as ClientBinaryCommand, JsonCommand as ClientJsonCommand,
    ServerEvent as ClientEvent, ServerRecord as ClientRecord,
};
use utoipa_messagepack_fixture::runtime::Nullable;
use utoipa_messagepack_fixture::runtime::client::Client;
use utoipa_messagepack_fixture::websocket::{EventsChannel, SinkChannel};
use utoipa_messagepack_fixture::{ErrorBody, UtoipaMessagepackFixtureError};

#[test]
fn utoipa_http_matrix_with_independent_rmp_serde_server() {
    let (server_record, client_record) = sample_pair(Some(None), Some(9));

    let reply_bytes = rmp_serde::to_vec_named(&server_record).unwrap();
    let (url, captured) = serve_once(
        "201 Created",
        Some("APPLICATION/MSGPACK; charset=binary"),
        reply_bytes,
    );
    let client = Client::new(&url);
    let resp = DefaultApi::new(&client)
        .create_record_msgpack(&client_record)
        .unwrap();
    assert_eq!(resp.created.unwrap(), client_record);
    let req = captured.recv().unwrap();
    assert_eq!(req.header("content-type"), Some("application/msgpack"));
    assert_eq!(
        rmp_serde::from_slice::<ServerRecord>(&req.body).unwrap(),
        server_record
    );

    let problem = ServerProblem {
        code: 4001,
        detail: "bad record".into(),
    };
    let (url, _) = serve_once(
        "400 Bad Request",
        Some("application/msgpack"),
        rmp_serde::to_vec_named(&problem).unwrap(),
    );
    let client = Client::new(&url);
    let err = DefaultApi::new(&client)
        .create_record(&client_record)
        .unwrap_err();
    let Some(Ok(ErrorBody::CreateRecordBadRequest(body))) = err.body() else {
        panic!("expected 400 BadRequest, got {err:?}");
    };
    assert_eq!((body.code, body.detail.as_str()), (4001, "bad record"));

    let (url, _) = serve_once(
        "200 OK",
        Some("application/octet-stream"),
        rmp_serde::to_vec_named(&server_record).unwrap(),
    );
    let client = Client::new(&url);
    let err = DefaultApi::new(&client).get_record(1).unwrap_err();
    let UtoipaMessagepackFixtureError::Operation { source, .. } = err else {
        panic!("expected an operation failure, got {err:?}")
    };
    assert!(
        matches!(source.as_ref(), UtoipaMessagepackFixtureError::UnexpectedContentType(Some(media)) if media == "application/octet-stream")
    );

    let binary_reply = BinaryCommand {
        bytes: vec![0xde, 0xad, 0xbe, 0xef],
    };
    let (url, captured) = serve_once(
        "202 Accepted",
        Some("application/vnd.msgpack"),
        rmp_serde::to_vec_named(&binary_reply).unwrap(),
    );
    let client = Client::new(&url);
    let accept_override = Some("application/vnd.msgpack".to_owned());
    let resp = DefaultApi::new(&client)
        .convert_command(
            &accept_override,
            &ClientJsonCommand {
                text: "hello".into(),
            },
        )
        .unwrap();
    assert_eq!(resp.status_code, 202);
    assert_eq!(resp.status_2xx.unwrap().bytes, [0xde, 0xad, 0xbe, 0xef]);
    let req = captured.recv().unwrap();
    assert_eq!(
        req.header("content-type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(req.header("accept"), Some("application/vnd.msgpack"));
    assert_eq!(
        serde_json::from_slice::<JsonCommand>(&req.body).unwrap(),
        JsonCommand {
            text: "hello".into()
        }
    );

    let (url, captured) = serve_once(
        "503 Service Unavailable",
        Some("application/x-msgpack"),
        rmp_serde::to_vec_named(&problem).unwrap(),
    );
    let client = Client::new(&url);
    let err = DefaultApi::new(&client)
        .convert_command_msgpack(
            &None,
            &ClientBinaryCommand {
                bytes: vec![0x01, 0x02, 0x03],
            },
        )
        .unwrap_err();
    assert_eq!(err.status_code(), Some(503));
    let Some(Ok(ErrorBody::ConvertCommandDefault(problem))) = err.body() else {
        panic!("expected default error variant, got {err:?}");
    };
    assert_eq!(problem.code, 4001);
    let req = captured.recv().unwrap();
    assert_eq!(
        req.header("content-type"),
        Some("application/vnd.example+msgpack")
    );
    assert_eq!(
        rmp_serde::from_slice::<BinaryCommand>(&req.body).unwrap(),
        BinaryCommand {
            bytes: vec![0x01, 0x02, 0x03]
        }
    );

    for (status_line, expected_code) in
        [("204 No Content", 204_u16), ("205 Reset Content", 205_u16)]
    {
        let (url, _) = serve_once(status_line, Some("application/vnd.msgpack"), Vec::new());
        let client = Client::new(&url);
        let resp = DefaultApi::new(&client)
            .convert_command(
                &None,
                &ClientJsonCommand {
                    text: "empty".into(),
                },
            )
            .unwrap();
        assert_eq!(resp.status_code, expected_code);
        assert!(resp.status_2xx.is_none());
    }
    let (url, _) = serve_once(
        "304 Not Modified",
        Some("application/x-msgpack"),
        Vec::new(),
    );
    let client = Client::new(&url);
    let err = DefaultApi::new(&client)
        .convert_command(
            &None,
            &ClientJsonCommand {
                text: "not-modified".into(),
            },
        )
        .unwrap_err();
    assert!(
        err.status_code() == Some(304)
            && err.raw_body() == Some([].as_slice())
            && matches!(err.body(), Some(Ok(ErrorBody::Unexpected))),
        "304 on default-body op must bypass decoding into Unexpected, got {err:?}"
    );

    let (url, captured) = serve_once("204 No Content", Some("application/msgpack"), Vec::new());
    let client = Client::new(&url);
    let resp = DefaultApi::new(&client).save_draft(None).unwrap();
    assert_eq!(resp.status_code, 204);
    let req = captured.recv().unwrap();
    assert_eq!(req.header("content-type"), None);
    assert!(req.body.is_empty());

    let (url, captured) = serve_once("204 No Content", None, Vec::new());
    let client = Client::new(&url);
    let explicit_nil: Nullable<ClientRecord> = Nullable::Null;
    DefaultApi::new(&client)
        .save_draft(Some(&explicit_nil))
        .unwrap();
    let req = captured.recv().unwrap();
    assert_eq!(req.header("content-type"), Some("application/msgpack"));
    assert_eq!(req.body, [0xc0], "explicit null encodes as MessagePack nil");

    let (url, captured) = serve_once("204 No Content", None, Vec::new());
    let client = Client::new(&url);
    let some_record = Nullable::Value(client_record);
    DefaultApi::new(&client)
        .save_draft(Some(&some_record))
        .unwrap();
    let req = captured.recv().unwrap();
    assert_eq!(
        rmp_serde::from_slice::<Option<ServerRecord>>(&req.body).unwrap(),
        Some(server_record)
    );

    let (url, captured) = serve_once(
        "200 OK",
        Some("application/json"),
        serde_json::to_vec(&ServerStatus { ready: true }).unwrap(),
    );
    let client = Client::new(&url);
    assert!(
        DefaultApi::new(&client)
            .get_status()
            .unwrap()
            .data
            .unwrap()
            .ready
    );
    assert_eq!(captured.recv().unwrap().header("accept"), Some("*/*"));
}

#[test]
#[allow(clippy::result_large_err)]
fn utoipa_websocket_events_and_send_only_sink_with_rmp_serde_server() {
    let (server_record, client_record) = sample_pair(Some(Some("ws-note")), None);
    let server_event = ServerEvent::RecordAdded {
        record: server_record.clone(),
    };
    let client_event = ClientEvent::RecordAdded {
        record: client_record.clone(),
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let expected_event = server_event.clone();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(req.uri().path(), "/ws/events");
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "nexus.events.msgpack.v1"
            );
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.events.msgpack.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();

        let Message::Binary(incoming) = ws.read().unwrap() else {
            panic!("expected binary frame");
        };
        let decoded: ServerEvent = rmp_serde::from_slice(&incoming).unwrap();
        assert_eq!(decoded, expected_event);

        let reply = ServerEvent::Heartbeat { seq: 1001 };
        ws.send(Message::Binary(
            rmp_serde::to_vec_named(&reply).unwrap().into(),
        ))
        .unwrap();
        ws.close(None).unwrap();
        ws.flush().unwrap();
        let _ = ws.read();
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut events = EventsChannel::connect(&client).unwrap();
    events.send(&client_event).unwrap();
    assert_eq!(
        events.receive().unwrap().unwrap(),
        ClientEvent::Heartbeat { seq: 1001 }
    );
    assert!(events.receive().is_none());
    server.join().unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, mut resp: Response| {
            assert_eq!(req.uri().path(), "/ws/sink");
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "nexus.sink.msgpack.v1"
            );
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.sink.msgpack.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .unwrap();

        let Message::Binary(incoming) = ws.read().unwrap() else {
            panic!("expected binary frame");
        };
        assert_eq!(
            rmp_serde::from_slice::<ServerRecord>(&incoming).unwrap(),
            server_record
        );
        let close = ws.read();
        assert!(matches!(
            close,
            Ok(Message::Close(_)) | Err(tungstenite::Error::ConnectionClosed)
        ));
    });

    let client = Client::new(&format!("http://{addr}"));
    let mut sink = SinkChannel::connect(&client).unwrap();
    sink.send(&client_record).unwrap();
    sink.close().unwrap();
    server.join().unwrap();
}
