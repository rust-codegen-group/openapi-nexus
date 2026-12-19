//! Authentic `utoipa 6` contract + independent `rmp-serde` oracle tests.
//!
//! Server types derive `utoipa::ToSchema` and export `ServerApiDoc` directly.
//! The checked-in `tests/fixtures/valid/utoipa-messagepack.json` is asserted to
//! match `ServerApiDoc::openapi()`, and the generated `rust-aioduct` client is
//! exercised against `rmp-serde` (an independent MessagePack implementation)
//! across standalone encoding, HTTP negotiation, and WebSocket channels.

use std::collections::HashMap;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use test_server::spawn_capturing_server as serve_once;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use utoipa::{OpenApi, ToSchema};
use utoipa_messagepack_fixture::apis::{
    ConvertCommandError, CreateRecordError, DefaultApi, GetRecordError,
};
use utoipa_messagepack_fixture::messagepack::{
    decode_server_count, decode_server_event, decode_server_record, encode_server_count,
    encode_server_event, encode_server_record,
};
use utoipa_messagepack_fixture::models::{
    BinaryCommand as ClientBinaryCommand, JsonCommand as ClientJsonCommand,
    ServerCount as ClientCount, ServerEvent as ClientEvent, ServerKind as ClientKind,
    ServerRecord as ClientRecord,
};
use utoipa_messagepack_fixture::runtime::client::Client;
use utoipa_messagepack_fixture::runtime::error::Error as HttpError;
use utoipa_messagepack_fixture::websocket::{EventsChannel, SinkChannel};

type TestClient = Client<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>;

fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(transparent)]
struct ServerCount(i64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "kebab-case")]
enum ServerKind {
    Alpha,
    BetaMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
struct ServerRecord {
    id: ServerCount,
    #[serde(with = "serde_bytes")]
    #[schema(value_type = String, format = Binary)]
    payload: Vec<u8>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "deserialize_present"
    )]
    #[schema(value_type = Option<String>)]
    label: Option<Option<String>>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    revision: Option<i64>,
    kind: ServerKind,
    weights: HashMap<String, i64>,
    ratio: f64,
    #[serde(rename = "box")]
    r#box: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind")]
enum ServerEvent {
    #[serde(rename = "record-added")]
    RecordAdded { record: ServerRecord },
    #[serde(rename = "heartbeat")]
    Heartbeat { seq: i64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
struct ServerProblem {
    code: i32,
    detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
struct JsonCommand {
    text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
struct BinaryCommand {
    #[serde(with = "serde_bytes")]
    #[schema(value_type = String, format = Binary)]
    bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
struct ServerStatus {
    ready: bool,
}

#[allow(dead_code)]
#[utoipa::path(
    post,
    path = "/records",
    operation_id = "create_record",
    request_body(
        content(
            (ServerRecord = "application/json"),
            (ServerRecord = "application/msgpack"),
        )
    ),
    responses(
        (status = 201, description = "Created", content(
            (ServerRecord = "application/json"),
            (ServerRecord = "application/msgpack"),
        )),
        (status = 400, description = "Rejected", content(
            (ServerProblem = "application/json"),
            (ServerProblem = "application/msgpack"),
        )),
    )
)]
async fn create_record() {}

#[allow(dead_code)]
#[utoipa::path(
    get,
    path = "/records/{id}",
    operation_id = "get_record",
    params(("id" = i64, Path, description = "Record identifier")),
    responses(
        (status = 200, description = "Found", body = ServerRecord, content_type = "application/msgpack"),
        (status = 404, description = "Missing", body = ServerProblem, content_type = "application/msgpack"),
    )
)]
async fn get_record() {}

#[allow(dead_code)]
#[utoipa::path(
    post,
    path = "/convert",
    operation_id = "convert_command",
    params(("Accept" = Option<String>, Header, description = "Optional override")),
    request_body(
        content(
            (JsonCommand = "application/json"),
            (BinaryCommand = "application/vnd.example+msgpack"),
        )
    ),
    responses(
        (status = "2XX", description = "Converted", content(
            (BinaryCommand = "application/json"),
            (BinaryCommand = "application/vnd.msgpack"),
        )),
        (status = "default", description = "Failure", body = ServerProblem, content_type = "application/x-msgpack"),
    )
)]
async fn convert_command() {}

#[allow(dead_code)]
#[utoipa::path(
    post,
    path = "/draft",
    operation_id = "save_draft",
    request_body(content = Option<ServerRecord>, content_type = "application/msgpack"),
    responses(
        (status = 204, description = "Saved"),
    )
)]
async fn save_draft() {}

#[allow(dead_code)]
#[utoipa::path(
    get,
    path = "/status",
    operation_id = "get_status",
    responses(
        (status = 200, description = "Ready", body = ServerStatus),
    )
)]
async fn get_status() {}

#[derive(OpenApi)]
#[openapi(
    info(title = "Utoipa MessagePack Interop Fixture", version = "1.0.0"),
    paths(create_record, get_record, convert_command, save_draft, get_status),
    components(schemas(
        ServerCount,
        ServerKind,
        ServerRecord,
        ServerEvent,
        ServerProblem,
        JsonCommand,
        BinaryCommand,
        ServerStatus,
    ))
)]
struct ServerApiDoc;

fn sample_pair(label: Option<Option<&str>>, revision: Option<i64>) -> (ServerRecord, ClientRecord) {
    let weights = HashMap::from([("alpha".to_owned(), 1), ("zeta".to_owned(), -42)]);
    let server = ServerRecord {
        id: ServerCount(9_007_199_254_740_991),
        payload: vec![0x00, 0x01, 0x7f, 0x80, 0xc1, 0xff],
        label: label.map(|inner| inner.map(str::to_owned)),
        revision,
        kind: ServerKind::BetaMode,
        weights: weights.clone(),
        ratio: 12.5,
        r#box: -7,
    };
    let client = ClientRecord {
        id: ClientCount(9_007_199_254_740_991),
        payload: vec![0x00, 0x01, 0x7f, 0x80, 0xc1, 0xff],
        label: label.map(|inner| inner.map(str::to_owned)),
        revision,
        kind: ClientKind::BetaMode,
        weights,
        ratio: 12.5,
        r#box: -7,
    };
    (server, client)
}

#[test]
fn checked_in_fixture_matches_real_utoipa_output() {
    let generated = ServerApiDoc::openapi().to_pretty_json().unwrap();
    let checked_in = include_str!("../../../../fixtures/valid/utoipa-messagepack.json").trim();
    assert_eq!(generated.trim(), checked_in);

    // Generated client models also derive utoipa::ToSchema cleanly.
    assert_eq!(<ClientRecord as ToSchema>::name(), "ServerRecord");
    assert_eq!(<ClientEvent as ToSchema>::name(), "ServerEvent");
    assert_eq!(<ClientCount as ToSchema>::name(), "ServerCount");
}

#[test]
fn rmp_serde_independent_oracle_interoperates_in_both_directions() {
    // Newtype alias under utoipa + extra_derives.
    let count_bytes = rmp_serde::to_vec_named(&ServerCount(-123_456)).unwrap();
    assert_eq!(
        decode_server_count(&count_bytes).unwrap(),
        ClientCount(-123_456)
    );
    let client_count_bytes = encode_server_count(&ClientCount(-123_456)).unwrap();
    assert_eq!(
        rmp_serde::from_slice::<ServerCount>(&client_count_bytes).unwrap(),
        ServerCount(-123_456)
    );

    // Exercise all three presence states of `label` and both states of required-nullable `revision`.
    for (label, revision) in [
        (None, None),
        (Some(None), None),
        (Some(Some("hello 🌍")), Some(42)),
    ] {
        let (server, client) = sample_pair(label, revision);

        // Server rmp-serde -> generated client MessagePack decoder.
        let server_bytes = rmp_serde::to_vec_named(&server).unwrap();
        let decoded_by_client = decode_server_record(&server_bytes).unwrap();
        assert_eq!(decoded_by_client, client);

        // Generated client MessagePack encoder -> server rmp-serde decoder.
        let client_bytes = encode_server_record(&client).unwrap();
        let decoded_by_server: ServerRecord = rmp_serde::from_slice(&client_bytes).unwrap();
        assert_eq!(decoded_by_server, server);

        // Same model works identically over JSON in both directions (including required-null revision).
        let client_json = serde_json::to_vec(&client).unwrap();
        let json_val: serde_json::Value = serde_json::from_slice(&client_json).unwrap();
        assert!(
            json_val.as_object().unwrap().contains_key("revision"),
            "required nullable key must stay present in JSON: {json_val}"
        );
        let server_from_json: ServerRecord = serde_json::from_slice(&client_json).unwrap();
        assert_eq!(server_from_json, server);
        let server_json = serde_json::to_vec(&server).unwrap();
        let client_from_json: ClientRecord = serde_json::from_slice(&server_json).unwrap();
        assert_eq!(client_from_json, client);
    }

    // Internally tagged union in both directions via rmp-serde.
    let (server_record, client_record) = sample_pair(Some(None), Some(7));
    for (server_event, client_event) in [
        (
            ServerEvent::RecordAdded {
                record: server_record,
            },
            ClientEvent::RecordAdded {
                record: client_record,
            },
        ),
        (
            ServerEvent::Heartbeat { seq: 55 },
            ClientEvent::Heartbeat { seq: 55 },
        ),
    ] {
        let server_bytes = rmp_serde::to_vec_named(&server_event).unwrap();
        assert_eq!(decode_server_event(&server_bytes).unwrap(), client_event);

        let client_bytes = encode_server_event(&client_event).unwrap();
        let decoded: ServerEvent = rmp_serde::from_slice(&client_bytes).unwrap();
        assert_eq!(decoded, server_event);

        // Generated Serde impl on ClientEvent also round-trips over rmp-serde and JSON,
        // including out-of-order (tag-last) maps with binary `serde_bytes` payloads.
        let serde_mp = rmp_serde::to_vec_named(&client_event).unwrap();
        assert_eq!(
            rmp_serde::from_slice::<ClientEvent>(&serde_mp).unwrap(),
            client_event
        );
        assert_eq!(
            rmp_serde::from_slice::<ServerEvent>(&serde_mp).unwrap(),
            server_event
        );
        let serde_json_bytes = serde_json::to_vec(&client_event).unwrap();
        assert_eq!(
            serde_json::from_slice::<ClientEvent>(&serde_json_bytes).unwrap(),
            client_event
        );
    }

    // Explicitly verify cold-path (tag last) MessagePack deserialization preserves binary bytes
    // and Option<Option<String>> presence inside nested ServerRecord.
    for (label, revision) in [
        (None, None),
        (Some(None), None),
        (Some(Some("cold-path")), Some(11)),
    ] {
        let (server_rec, client_rec) = sample_pair(label, revision);
        #[derive(Serialize)]
        struct TagLastEvent<'a> {
            record: &'a ServerRecord,
            kind: &'static str,
        }
        let cold_mp = rmp_serde::to_vec_named(&TagLastEvent {
            record: &server_rec,
            kind: "record-added",
        })
        .unwrap();
        assert_eq!(
            rmp_serde::from_slice::<ClientEvent>(&cold_mp).unwrap(),
            ClientEvent::RecordAdded { record: client_rec }
        );
    }
}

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
    let client = TestClient::new(&url);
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
    let client = TestClient::new(&url);
    let CreateRecordError::BadRequest(err) = DefaultApi::new(&client)
        .create_record(&client_record)
        .await
        .unwrap_err()
    else {
        panic!("expected 400 BadRequest");
    };
    let body = err.body().unwrap();
    assert_eq!((body.code, body.detail.as_str()), (4001, "bad record"));

    // 3. MessagePack-only GET /records/{id} MUST reject application/octet-stream (never guess).
    let (url, _) = serve_once(
        "200 OK",
        Some("application/octet-stream"),
        rmp_serde::to_vec_named(&server_record).unwrap(),
    );
    let client = TestClient::new(&url);
    let err = DefaultApi::new(&client).get_record(1).await.unwrap_err();
    assert!(matches!(
        err,
        GetRecordError::Transport(HttpError::UnexpectedContentType(Some(ref media)))
            if media == "application/octet-stream"
    ));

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
    let client = TestClient::new(&url);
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
    let client = TestClient::new(&url);
    let ConvertCommandError::Default(err) = DefaultApi::new(&client)
        .convert_command_msgpack(
            &None,
            &ClientBinaryCommand {
                bytes: vec![0x01, 0x02, 0x03],
            },
        )
        .await
        .unwrap_err()
    else {
        panic!("expected default error variant");
    };
    assert_eq!(err.status_code(), 503);
    assert_eq!(err.body().unwrap().code, 4001);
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
        let client = TestClient::new(&url);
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
    let client = TestClient::new(&url);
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
        matches!(err, ConvertCommandError::Unexpected(ref api_err) if api_err.status_code() == 304 && api_err.raw_body().is_empty()),
        "304 on default-body op must bypass decoding into Unexpected, got {err:?}"
    );

    // 5. Optional nullable MessagePack request body + 204 bodyless response
    //    (even when server sets Content-Type: application/msgpack on 204).
    let (url, captured) = serve_once("204 No Content", Some("application/msgpack"), Vec::new());
    let client = TestClient::new(&url);
    let resp = DefaultApi::new(&client).save_draft(None).await.unwrap();
    assert_eq!(resp.status_code, 204);
    let req = captured.recv().unwrap();
    assert_eq!(req.header("content-type"), None);
    assert!(req.body.is_empty());

    let (url, captured) = serve_once("204 No Content", None, Vec::new());
    let client = TestClient::new(&url);
    let explicit_nil: Option<ClientRecord> = None;
    DefaultApi::new(&client)
        .save_draft(Some(&explicit_nil))
        .await
        .unwrap();
    let req = captured.recv().unwrap();
    assert_eq!(req.header("content-type"), Some("application/msgpack"));
    assert_eq!(req.body, [0xc0], "explicit None encodes as MessagePack nil");

    let (url, captured) = serve_once("204 No Content", None, Vec::new());
    let client = TestClient::new(&url);
    let some_record = Some(client_record.clone());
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
    let client = TestClient::new(&url);
    assert!(
        DefaultApi::new(&client)
            .get_status()
            .await
            .unwrap()
            .data
            .unwrap()
            .ready
    );
    assert_eq!(captured.recv().unwrap().header("accept"), None);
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

    let client = TestClient::new(&format!("http://{addr}"));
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

    let client = TestClient::new(&format!("http://{addr}"));
    let mut sink = SinkChannel::connect(&client).await.unwrap();
    sink.send(&client_record).await.unwrap();
    sink.close().await.unwrap();
    server.await.unwrap();
}
