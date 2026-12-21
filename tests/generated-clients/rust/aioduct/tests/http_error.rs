use std::error::Error as StdError;

use test_server::spawn_one_response_server;
use typed_error_responses_api::apis::ResourcesApi;
use typed_error_responses_api::models::CreateResourceRequest;
use typed_error_responses_api::runtime::client::Client;
use typed_error_responses_api::{ErrorBody, TypedErrorResponsesApiError};

#[test]
fn sdk_error_keeps_http_payloads_off_the_stack() {
    assert!(std::mem::size_of::<TypedErrorResponsesApiError>() <= 128);
}

async fn create_then_check(url: &str) -> Result<(), TypedErrorResponsesApiError> {
    let client =
        Client::<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>::new(
            url,
        );
    let api = ResourcesApi::new(&client);
    api.create_resource(&CreateResourceRequest {
        name: "resource".into(),
    })
    .await?;
    api.check_no_success_body().await?;
    Ok(())
}

#[tokio::test]
async fn shared_payloads_keep_their_distinct_statuses_and_operation() {
    let body = r#"{"message":"conflict","resourceId":"resource"}"#;
    for (status, code) in [("409 Conflict", 409), ("423 Locked", 423)] {
        let url = spawn_one_response_server(status, body);
        let error = create_then_check(&url).await.unwrap_err();
        assert_eq!(error.operation_id(), Some("createResource"));
        assert_eq!(error.status_code(), Some(code));
        assert_eq!(error.raw_body(), Some(body.as_bytes()));
        let payload = match (code, error.body()) {
            (409, Some(Ok(ErrorBody::CreateResourceConflict(payload))))
            | (423, Some(Ok(ErrorBody::CreateResourceStatus423(payload)))) => payload,
            _ => panic!("wrong status dispatch: {error:?}"),
        };
        assert_eq!(payload.resource_id, "resource");
        assert_eq!(payload.message, "conflict");
        assert!(error.source().is_none());
    }
}

#[tokio::test]
async fn malformed_error_body_keeps_http_metadata_and_json_source() {
    let body = r#"{"message":42,"retryable":true}"#;
    let url = spawn_one_response_server("503 Service Unavailable", body);
    let error = create_then_check(&url).await.unwrap_err();
    assert_eq!(error.retry_after_header(), Some("120"));
    let TypedErrorResponsesApiError::Http(response) = &error else {
        panic!("expected HTTP failure: {error:?}")
    };
    assert_eq!(response.status_code(), 503);
    assert_eq!(response.raw_body(), Some(body.as_bytes()));
    let cause = response.body().unwrap_err();
    assert!(matches!(cause, TypedErrorResponsesApiError::Deserialize(_)));
    assert!(std::ptr::eq(cause, error.body().unwrap().unwrap_err()));
    let source = error.source().expect("decode error");
    assert!(source.is::<TypedErrorResponsesApiError>());
    assert!(source.source().unwrap().is::<serde_json::Error>());
}

#[tokio::test]
async fn truncated_error_response_keeps_status_headers_and_transport_cause() {
    let url = test_server::spawn_incomplete_body_server("503 Service Unavailable");
    let error = create_then_check(&url).await.unwrap_err();
    assert_eq!(error.operation_id(), Some("createResource"));
    assert_eq!(error.status_code(), Some(503));
    assert_eq!(error.retry_after_header(), Some("120"));
    assert!(error.raw_body().is_none());
    assert!(error.is_transport());
    assert!(matches!(
        error.body(),
        Some(Err(TypedErrorResponsesApiError::Transport(_)))
    ));
    assert!(
        error
            .source()
            .unwrap()
            .source()
            .unwrap()
            .is::<aioduct::Error>()
    );
}

#[tokio::test]
async fn send_failure_retains_the_native_request_context() {
    let addr = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let error = create_then_check(&format!("http://{addr}"))
        .await
        .unwrap_err();
    assert!(error.is_transport());
    assert!(error.status_code().is_none());
    let send = error
        .source()
        .unwrap()
        .source()
        .unwrap()
        .downcast_ref::<aioduct::SendError>()
        .unwrap();
    assert_eq!(send.url().path(), "/resources");
    assert!(send.source().unwrap().is::<aioduct::Error>());
}
