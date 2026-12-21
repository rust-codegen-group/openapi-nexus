//! Async HTTP and WebSocket drivers for the shared utoipa contract.

use super::contract::{
    BinaryCommand, JsonCommand, ServerEvent, ServerProblem, ServerRecord, ServerStatus, sample_pair,
};
use super::make_client;
use futures_util::{SinkExt, StreamExt};
use test_server::spawn_capturing_server as serve_once;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use utoipa_messagepack_fixture::apis::DefaultApi;
use utoipa_messagepack_fixture::models::{
    BinaryCommand as ClientBinaryCommand, JsonCommand as ClientJsonCommand,
    ServerEvent as ClientEvent, ServerRecord as ClientRecord,
};
use utoipa_messagepack_fixture::runtime::Nullable;
use utoipa_messagepack_fixture::websocket::{EventsChannel, SinkChannel};
use utoipa_messagepack_fixture::{ErrorBody, UtoipaMessagepackFixtureError};

#[tokio::test]
async fn utoipa_http_matrix_with_independent_rmp_serde_server() {
    let (server_record, client_record) = sample_pair(Some(None), Some(9));

    // 1. Mixed POST /records: client sends MessagePack, server decodes with rmp-serde, replies via rmp-serde.
    let reply_bytes = rmp_serde::to_vec_named(&server_record).unwrap();
    let (url, captured) = serve_once(
        "201 Created",
        Some("APPLICATION/MSGPACK; charset=binary"),
        reply_bytes,
    );
    let client = make_client(&url);
    let resp = DefaultApi::new(&client)
        .create_record_msgpack(&client_record)
        .await
        .unwrap();
    assert_eq!(resp.created.unwrap(), client_record);
    let req = captured.recv().unwrap();
    assert_eq!(req.header("content-type"), Some("application/msgpack"));
    assert_eq!(
        rmp_serde::from_slice::<ServerRecord>(&req.body).unwrap(),
        server_record
    );

    // 2. Mixed 400 error body encoded by rmp-serde.
    let problem = ServerProblem {
        code: 4001,
        detail: "bad record".into(),
    };
    let (url, _) = serve_once(
        "400 Bad Request",
        Some("application/msgpack"),
        rmp_serde::to_vec_named(&problem).unwrap(),
    );
    let client = make_client(&url);
    let err = DefaultApi::new(&client)
        .create_record(&client_record)
        .await
        .unwrap_err();
    let Some(Ok(ErrorBody::CreateRecordBadRequest(body))) = err.body() else {
        panic!("expected 400 BadRequest, got {err:?}");
    };
    assert_eq!((body.code, body.detail.as_str()), (4001, "bad record"));

    // 3. MessagePack-only GET /records/{id} MUST reject application/octet-stream (never guess).
    let (url, _) = serve_once(
        "200 OK",
        Some("application/octet-stream"),
        rmp_serde::to_vec_named(&server_record).unwrap(),
    );
    let client = make_client(&url);
    let err = DefaultApi::new(&client).get_record(1).await.unwrap_err();
    let UtoipaMessagepackFixtureError::Operation { source, .. } = err else {
        panic!("expected an operation failure, got {err:?}")
    };
    assert!(
        matches!(source.as_ref(), UtoipaMessagepackFixtureError::UnexpectedContentType(Some(media)) if media == "application/octet-stream")
    );

    // 4. POST /convert with DIFFERENT schemas (JsonCommand vs BinaryCommand),
    //    vendor +msgpack / vnd.msgpack / x-msgpack media types, 2XX and default statuses,
    //    and caller-supplied Accept header override.
    let binary_reply = BinaryCommand {
        bytes: vec![0xde, 0xad, 0xbe, 0xef],
    };
    let (url, captured) = serve_once(
        "202 Accepted",
        Some("application/vnd.msgpack"),
        rmp_serde::to_vec_named(&binary_reply).unwrap(),
    );
    let client = make_client(&url);
    let accept_override = Some("application/vnd.msgpack".to_owned());
    let resp = DefaultApi::new(&client)
        .convert_command(
            &accept_override,
            &ClientJsonCommand {
                text: "hello".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(resp.status_code, 202);
    assert_eq!(resp.status_2xx.unwrap().bytes, [0xde, 0xad, 0xbe, 0xef]);
    let req = captured.recv().unwrap();
    assert_eq!(req.header("content-type"), Some("application/json"));
    assert_eq!(req.header("accept"), Some("application/vnd.msgpack"));
    assert_eq!(
        serde_json::from_slice::<JsonCommand>(&req.body).unwrap(),
        JsonCommand {
            text: "hello".into()
        }
    );

    // Sibling `_msgpack` sends BinaryCommand as `application/vnd.example+msgpack`,
    // and receives a `default` 503 error decoded from `application/x-msgpack`.
    let (url, captured) = serve_once(
        "503 Service Unavailable",
        Some("application/x-msgpack"),
        rmp_serde::to_vec_named(&problem).unwrap(),
    );
    let client = make_client(&url);
    let err = DefaultApi::new(&client)
        .convert_command_msgpack(
            &None,
            &ClientBinaryCommand {
                bytes: vec![0x01, 0x02, 0x03],
            },
        )
        .await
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

    // Wildcard 2XX skips bodyless 204 and 205; wildcard `default` skips bodyless 304.
    for (status_line, expected_code) in
        [("204 No Content", 204_u16), ("205 Reset Content", 205_u16)]
    {
        let (url, _) = serve_once(status_line, Some("application/vnd.msgpack"), Vec::new());
        let client = make_client(&url);
        let resp = DefaultApi::new(&client)
            .convert_command(
                &None,
                &ClientJsonCommand {
                    text: "empty".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(resp.status_code, expected_code);
        assert!(resp.status_2xx.is_none());
    }
    let (url, _) = serve_once(
        "304 Not Modified",
        Some("application/x-msgpack"),
        Vec::new(),
    );
    let client = make_client(&url);
    let err = DefaultApi::new(&client)
        .convert_command(
            &None,
            &ClientJsonCommand {
                text: "not-modified".into(),
            },
        )
        .await
        .unwrap_err();
    assert!(
        err.status_code() == Some(304)
            && err.raw_body() == Some([].as_slice())
            && matches!(err.body(), Some(Ok(ErrorBody::Unexpected))),
        "304 on default-body op must bypass decoding into Unexpected, got {err:?}"
    );

    // 5. Optional nullable MessagePack request body + 204 bodyless response
    //    (even when server sets Content-Type: application/msgpack on 204).
    let (url, captured) = serve_once("204 No Content", Some("application/msgpack"), Vec::new());
    let client = make_client(&url);
    let resp = DefaultApi::new(&client).save_draft(None).await.unwrap();
    assert_eq!(resp.status_code, 204);
    let req = captured.recv().unwrap();
    assert_eq!(req.header("content-type"), None);
    assert!(req.body.is_empty());

    let (url, captured) = serve_once("204 No Content", None, Vec::new());
    let client = make_client(&url);
    let explicit_nil: Nullable<ClientRecord> = Nullable::Null;
    DefaultApi::new(&client)
        .save_draft(Some(&explicit_nil))
        .await
        .unwrap();
    let req = captured.recv().unwrap();
    assert_eq!(req.header("content-type"), Some("application/msgpack"));
    assert_eq!(req.body, [0xc0], "explicit null encodes as MessagePack nil");

    let (url, captured) = serve_once("204 No Content", None, Vec::new());
    let client = make_client(&url);
    let some_record = Nullable::Value(client_record);
    DefaultApi::new(&client)
        .save_draft(Some(&some_record))
        .await
        .unwrap();
    let req = captured.recv().unwrap();
    assert_eq!(
        rmp_serde::from_slice::<Option<ServerRecord>>(&req.body).unwrap(),
        Some(server_record)
    );

    // 6. JSON-only endpoint stays unchanged.
    let (url, captured) = serve_once(
        "200 OK",
        Some("application/json"),
        serde_json::to_vec(&ServerStatus { ready: true }).unwrap(),
    );
    let client = make_client(&url);
    assert!(
        DefaultApi::new(&client)
            .get_status()
            .await
            .unwrap()
            .data
            .unwrap()
            .ready
    );
    assert_eq!(
        captured.recv().unwrap().header("accept"),
        super::DEFAULT_ACCEPT
    );
}

#[tokio::test]
#[allow(clippy::result_large_err)]
async fn utoipa_websocket_events_and_send_only_sink_with_rmp_serde_server() {
    let (server_record, client_record) = sample_pair(Some(Some("ws-note")), None);
    let server_event = ServerEvent::RecordAdded {
        record: server_record.clone(),
    };
    let client_event = ClientEvent::RecordAdded {
        record: client_record.clone(),
    };

    // Bidirectional tagged-union channel decoded/encoded on the server with rmp-serde.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let expected_event = server_event.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_hdr_async(stream, |req: &Request, mut resp: Response| {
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
        .await
        .unwrap();

        let Message::Binary(incoming) = ws.next().await.unwrap().unwrap() else {
            panic!("expected binary frame");
        };
        let decoded: ServerEvent = rmp_serde::from_slice(&incoming).unwrap();
        assert_eq!(decoded, expected_event);

        let reply = ServerEvent::Heartbeat { seq: 1001 };
        ws.send(Message::Binary(
            rmp_serde::to_vec_named(&reply).unwrap().into(),
        ))
        .await
        .unwrap();
        ws.close(None).await.unwrap();
    });

    let client = make_client(&format!("http://{addr}"));
    let mut events = EventsChannel::connect(&client).await.unwrap();
    events.send(&client_event).await.unwrap();
    assert_eq!(
        events.receive().await.unwrap().unwrap(),
        ClientEvent::Heartbeat { seq: 1001 }
    );
    assert!(events.receive().await.is_none());
    server.await.unwrap();

    // Send-only channel (`SinkChannel`) delivers ServerRecord to an rmp-serde server.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_hdr_async(stream, |req: &Request, mut resp: Response| {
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
        .await
        .unwrap();

        let Message::Binary(incoming) = ws.next().await.unwrap().unwrap() else {
            panic!("expected binary frame");
        };
        assert_eq!(
            rmp_serde::from_slice::<ServerRecord>(&incoming).unwrap(),
            server_record
        );
        let close = ws.next().await;
        assert!(matches!(close, Some(Ok(Message::Close(_))) | None));
    });

    let client = make_client(&format!("http://{addr}"));
    let mut sink = SinkChannel::connect(&client).await.unwrap();
    sink.send(&client_record).await.unwrap();
    sink.close().await.unwrap();
    server.await.unwrap();
}
