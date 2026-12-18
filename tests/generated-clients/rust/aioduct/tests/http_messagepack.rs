//! JSON and MessagePack HTTP bodies negotiated by declared media types.

use std::error::Error as StdError;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

use http_message_pack_fixture::apis::{
    CreateRecordError, DefaultApi, GetRecordError, HeadRecordError, PutBlobsError,
};
use http_message_pack_fixture::messagepack::{Error as MessagePackError, ResponseFormat};
use http_message_pack_fixture::models::{Blob, Kind, Record};
use http_message_pack_fixture::runtime::client::Client;
use http_message_pack_fixture::runtime::error::{ApiCallError, Error};
use test_server::msgpack_wire::{contains, fixmap};
use test_server::spawn_capturing_server as serve;

type TestClient = Client<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>;

fn record_bytes() -> Vec<u8> {
    fixmap(&[
        ("id", b"\x07"),
        ("kind", b"\xa5first"),
        ("payload", b"\xc4\x02\x00\xff"),
        ("label", b"\xc0"),
    ])
}

fn problem_bytes() -> Vec<u8> {
    fixmap(&[("code", b"\x2a"), ("detail", b"\xa4gone")])
}

fn record() -> Record {
    Record {
        id: 7,
        kind: Kind::Second,
        payload: vec![0x00, 0xff],
        label: Some(None),
    }
}

#[tokio::test]
async fn json_requests_accept_and_decode_messagepack_responses() {
    let (url, request) = serve("201 Created", Some("application/msgpack"), record_bytes());
    let client = TestClient::new(&url);
    let response = DefaultApi::new(&client)
        .create_record(&record())
        .await
        .expect("MessagePack response decodes");
    let created = response.created.expect("201 body");
    assert_eq!(created.id, 7);
    assert_eq!(created.kind, Kind::First);
    assert_eq!(created.payload, [0x00, 0xff]);
    assert_eq!(created.label, Some(None), "explicit nil stays present");

    let request = request.recv().unwrap();
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        request.header("accept"),
        Some("application/json, application/msgpack")
    );
    let json: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(json["kind"], "second");
    assert!(json["label"].is_null());
}

#[tokio::test]
async fn the_msgpack_sibling_sends_native_binary_and_prefers_messagepack() {
    let json = br#"{"id":8,"kind":"second","payload":[1]}"#.to_vec();
    let (url, request) = serve("201 Created", Some("application/json; charset=utf-8"), json);
    let client = TestClient::new(&url);
    let response = DefaultApi::new(&client)
        .create_record_msgpack(&record())
        .await
        .expect("JSON response decodes");
    let created = response.created.unwrap();
    assert_eq!((created.id, created.label), (8, None));

    let request = request.recv().unwrap();
    assert_eq!(request.header("content-type"), Some("application/msgpack"));
    assert_eq!(
        request.header("accept"),
        Some("application/msgpack, application/json")
    );
    assert_eq!(request.body[0], 0x84, "four present fields");
    assert!(contains(&request.body, b"\xa7payload\xc4\x02\x00\xff"));
    assert!(contains(&request.body, b"\xa5label\xc0"));
    assert!(contains(&request.body, b"\xa4kind\xa6second"));
}

#[tokio::test]
async fn typed_error_bodies_follow_the_response_content_type() {
    for (content_type, body) in [
        ("application/msgpack", problem_bytes()),
        (
            "application/json",
            br#"{"code":42,"detail":"gone"}"#.to_vec(),
        ),
    ] {
        let (url, _) = serve("400 Bad Request", Some(content_type), body.clone());
        let client = TestClient::new(&url);
        let error = DefaultApi::new(&client)
            .create_record(&record())
            .await
            .expect_err("400 is an operation error");
        let CreateRecordError::BadRequest(error) = error else {
            panic!("wrong error variant for {content_type}");
        };
        assert_eq!(error.raw_body(), body);
        let problem = error.body().expect("typed problem decodes");
        assert_eq!((problem.code, problem.detail.as_str()), (42, "gone"));
    }
}

#[tokio::test]
async fn messagepack_only_responses_reject_undeclared_media_types() {
    let (url, request) = serve("200 OK", Some("application/msgpack"), record_bytes());
    let client = TestClient::new(&url);
    let found = DefaultApi::new(&client).get_record(7).await.unwrap();
    assert_eq!(found.data.unwrap().id, 7);
    assert_eq!(
        request.recv().unwrap().header("accept"),
        Some("application/msgpack")
    );

    // The only declared representation decodes a body without Content-Type.
    let (url, _) = serve("200 OK", None, record_bytes());
    let client = TestClient::new(&url);
    let untyped_record = DefaultApi::new(&client)
        .get_record(7)
        .await
        .unwrap()
        .data
        .unwrap();
    assert_eq!(untyped_record.id, 7);
    assert_eq!(untyped_record.kind, Kind::First);
    assert_eq!(untyped_record.payload, [0x00, 0xff]);
    assert_eq!(untyped_record.label, Some(None));

    let (url, _) = serve("200 OK", Some("application/json"), b"{}".to_vec());
    let client = TestClient::new(&url);
    let error = DefaultApi::new(&client).get_record(7).await.unwrap_err();
    assert!(matches!(
        error,
        GetRecordError::Transport(Error::UnexpectedContentType(Some(ref media))) if media == "application/json"
    ));
    assert!(error.to_string().contains("application/json"));
    let runtime_err = error.source().expect("Transport exposes runtime::Error");
    assert!(runtime_err.source().is_none());

    let (url, _) = serve("200 OK", Some("application/msgpack"), b"\x81".to_vec());
    let client = TestClient::new(&url);
    let error = DefaultApi::new(&client).get_record(7).await.unwrap_err();
    assert!(matches!(
        error,
        GetRecordError::Transport(Error::MessagePack(MessagePackError::Decode(_)))
    ));
    let runtime_err = error.source().expect("Transport exposes runtime::Error");
    let mp_err = runtime_err
        .source()
        .expect("Error::MessagePack exposes crate::messagepack::Error");
    assert!(mp_err.source().is_some());

    // Valid JSON labeled application/msgpack must fail with Error::MessagePack (never fall back to JSON).
    let json_bytes = br#"{"id":7,"kind":"first","payload":[0,255],"label":null}"#.to_vec();
    let (url, _) = serve("201 Created", Some("application/msgpack"), json_bytes);
    let client = TestClient::new(&url);
    let err = DefaultApi::new(&client)
        .create_record(&record())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CreateRecordError::Transport(Error::MessagePack(
                MessagePackError::ExpectedMap
                    | MessagePackError::Decode(_)
                    | MessagePackError::TrailingBytes
            ))
        ),
        "must not fall back to JSON when Content-Type is application/msgpack: {err:?}"
    );

    // Declared error status with malformed MessagePack body keeps raw_body and ApiCallError::source().
    let (url, _) = serve(
        "404 Not Found",
        Some("application/msgpack"),
        b"\x81".to_vec(),
    );
    let client = TestClient::new(&url);
    let err = DefaultApi::new(&client).get_record(7).await.unwrap_err();
    let GetRecordError::NotFound(api_err) = &err else {
        panic!("expected 404 NotFound, got {err:?}");
    };
    assert_eq!(api_err.raw_body(), b"\x81");
    assert!(matches!(
        api_err.body(),
        Err(Error::MessagePack(MessagePackError::Decode(_)))
    ));
    let call_err = ApiCallError::from(err);
    assert_eq!(call_err.status_code(), Some(404));
    assert!(
        call_err.source().is_some(),
        "ApiCallError must preserve error-body decode failure via source()"
    );

    // Declared error status with undeclared Content-Type records UnexpectedContentType.
    let (url, _) = serve("404 Not Found", Some("text/plain"), b"nope".to_vec());
    let client = TestClient::new(&url);
    let GetRecordError::NotFound(api_err) =
        DefaultApi::new(&client).get_record(7).await.unwrap_err()
    else {
        panic!("expected 404 NotFound");
    };
    assert_eq!(api_err.raw_body(), b"nope");
    assert!(matches!(
        api_err.body(),
        Err(Error::UnexpectedContentType(Some(media))) if media == "text/plain"
    ));

    // Request-body MessagePack encode failure surfaces before sending.
    let mut bad_record = record();
    bad_record.id = 1 << 53;
    let client = TestClient::new("http://127.0.0.1:1");
    let err = DefaultApi::new(&client)
        .create_record_msgpack(&bad_record)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        CreateRecordError::Transport(Error::MessagePack(MessagePackError::Field {
            name: "id",
            ..
        }))
    ));

    let (url, _) = serve(
        "404 Not Found",
        Some("application/msgpack"),
        problem_bytes(),
    );
    let client = TestClient::new(&url);
    let GetRecordError::NotFound(error) = DefaultApi::new(&client).get_record(7).await.unwrap_err()
    else {
        panic!("404 is the declared problem");
    };
    assert_eq!(error.body().unwrap().code, 42);
}

#[tokio::test]
async fn messagepack_only_requests_encode_inline_arrays() {
    let (url, request) = serve("204 No Content", None, Vec::new());
    let client = TestClient::new(&url);
    let blobs = [Blob { data: vec![1] }, Blob { data: Vec::new() }];
    let response = DefaultApi::new(&client)
        .put_blobs(&blobs.to_vec())
        .await
        .unwrap();
    assert_eq!(response.status_code, 204);

    let request = request.recv().unwrap();
    assert_eq!(request.header("content-type"), Some("application/msgpack"));
    assert_eq!(
        request.header("accept"),
        None,
        "no response body is declared"
    );
    let expected = [
        &[0x92][..],
        &fixmap(&[("data", b"\xc4\x01\x01")]),
        &fixmap(&[("data", b"\xc4\x00")]),
    ]
    .concat();
    assert_eq!(request.body, expected);

    let (url, _) = serve("500 Internal Server Error", None, b"down".to_vec());
    let client = TestClient::new(&url);
    let error = DefaultApi::new(&client)
        .put_blobs(&blobs.to_vec())
        .await
        .unwrap_err();
    assert!(matches!(error, PutBlobsError::Unexpected(error) if error.raw_body() == b"down"));
}

#[tokio::test]
async fn json_only_operations_keep_their_behavior() {
    let (url, request) = serve("200 OK", Some("text/plain"), br#"{"ready":true}"#.to_vec());
    let client = TestClient::new(&url);
    let status = DefaultApi::new(&client).get_status().await.unwrap();
    assert!(status.data.unwrap().ready);
    assert_eq!(request.recv().unwrap().header("accept"), None);
}

#[tokio::test]
async fn response_format_is_decoupled_from_request_format_and_rejects_non_utf8_content_type() {
    // JSON request body paired with MessagePack-preferred Accept header.
    let (url, request) = serve("201 Created", Some("application/msgpack"), record_bytes());
    let client = TestClient::new(&url);
    let resp = DefaultApi::new(&client)
        .with_response_format(ResponseFormat::MessagePack)
        .create_record(&record())
        .await
        .unwrap();
    assert_eq!(resp.created.unwrap().id, 7);
    let req = request.recv().unwrap();
    assert_eq!(req.header("content-type"), Some("application/json"));
    assert_eq!(
        req.header("accept"),
        Some("application/msgpack, application/json")
    );

    // MessagePack request body paired with JSON-preferred Accept header.
    let json = br#"{"id":11,"kind":"first","payload":[9]}"#.to_vec();
    let (url, request) = serve("201 Created", Some("application/json"), json);
    let client = TestClient::new(&url);
    let resp = DefaultApi::new(&client)
        .with_response_format(ResponseFormat::Json)
        .create_record_msgpack(&record())
        .await
        .unwrap();
    assert_eq!(resp.created.unwrap().id, 11);
    let req = request.recv().unwrap();
    assert_eq!(req.header("content-type"), Some("application/msgpack"));
    assert_eq!(
        req.header("accept"),
        Some("application/json, application/msgpack")
    );

    // Present non-UTF-8 Content-Type header must NOT fall back to missing (None).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let body = record_bytes();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }
        let mut stream = reader.into_inner();
        let mut raw = Vec::new();
        raw.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Type: \xff\xfe\r\n");
        raw.extend_from_slice(
            format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        );
        raw.extend_from_slice(&body);
        stream.write_all(&raw).unwrap();
    });
    let client = TestClient::new(&url);
    let err = DefaultApi::new(&client).get_record(7).await.unwrap_err();
    assert!(
        matches!(
            err,
            GetRecordError::Transport(Error::UnexpectedContentType(Some(_)))
        ),
        "expected UnexpectedContentType for non-UTF-8 header, got {err:?}"
    );
}

#[tokio::test]
async fn head_operation_skips_body_decoding_for_success_and_preserves_bodyless_errors() {
    // 200 OK with Content-Type: application/msgpack and empty HEAD body succeeds.
    let (url, request) = serve("200 OK", Some("application/msgpack"), Vec::new());
    let client = TestClient::new(&url);
    let resp = DefaultApi::new(&client).head_record(7).await.unwrap();
    assert_eq!(resp.status_code, 200);
    assert!(resp.data.is_none());
    let captured = request.recv().unwrap();
    assert!(
        captured.head.starts_with("HEAD /records/7 "),
        "{}",
        captured.head
    );
    assert_eq!(captured.header("accept"), Some("application/msgpack"));

    // 404 bodyless error maps to the declared HeadRecordError::NotFound variant.
    let (url, _) = serve("404 Not Found", Some("application/msgpack"), Vec::new());
    let client = TestClient::new(&url);
    let err = DefaultApi::new(&client).head_record(7).await.unwrap_err();
    assert!(
        matches!(err, HeadRecordError::NotFound(ref api_err) if api_err.status_code() == 404 && api_err.body().is_ok()),
        "expected HeadRecordError::NotFound, got {err:?}"
    );
}
