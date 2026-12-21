use std::error::Error as StdError;

use test_server::{spawn_incomplete_success_body_server, spawn_one_response_server};

use typed_error_responses_api::apis::ResourcesApi;
use typed_error_responses_api::models::CreateResourceRequest;
use typed_error_responses_api::runtime::auth::{ApiKeyAuth, Authenticator, BearerAuth};
use typed_error_responses_api::runtime::client::Client;
use typed_error_responses_api::{ErrorBody, TypedErrorResponsesApiError};

#[test]
fn sdk_error_keeps_http_payloads_off_the_stack() {
    assert!(std::mem::size_of::<TypedErrorResponsesApiError>() <= 128);
}

#[tokio::test]
async fn invalid_auth_headers_preserve_the_cause_without_inventing_http_metadata() {
    let mut headers = reqwest::header::HeaderMap::new();
    let bad_name: TypedErrorResponsesApiError = ApiKeyAuth::new("not a header", "test")
        .authenticate(&mut headers)
        .unwrap_err();
    assert!(matches!(
        bad_name,
        TypedErrorResponsesApiError::InvalidHeaderName(_)
    ));
    assert!(
        bad_name
            .source()
            .unwrap()
            .is::<reqwest::header::InvalidHeaderName>()
    );
    assert!(bad_name.operation_id().is_none());
    assert!(bad_name.status_code().is_none());
    assert!(bad_name.headers().is_none());

    let bad_value = ApiKeyAuth::new("x-api-key", "invalid\nvalue")
        .authenticate(&mut headers)
        .unwrap_err();
    assert!(matches!(
        bad_value,
        TypedErrorResponsesApiError::InvalidHeaderValue(_)
    ));
    assert!(
        bad_value
            .source()
            .unwrap()
            .is::<reqwest::header::InvalidHeaderValue>()
    );
    assert!(bad_value.response().is_none());
    assert!(headers.is_empty());

    let client = Client::new("http://127.0.0.1:1").with_auth(BearerAuth::new("invalid\ntoken"));
    let error = ResourcesApi::new(&client)
        .check_no_success_body()
        .await
        .unwrap_err();
    assert_eq!(error.operation_id(), Some("checkNoSuccessBody"));
    assert_eq!(error.status_code(), None);
    assert!(!error.is_transport());
    assert!(!error.is_timeout());
    assert!(
        matches!(&error, TypedErrorResponsesApiError::Operation { source, .. }
        if matches!(source.as_ref(), TypedErrorResponsesApiError::InvalidHeaderValue(_)))
    );
    assert!(
        error
            .source()
            .unwrap()
            .source()
            .unwrap()
            .is::<reqwest::header::InvalidHeaderValue>()
    );
}

#[allow(dead_code)]
async fn propagate_uniformly(
    api: &ResourcesApi<'_>,
    request: &CreateResourceRequest,
) -> Result<(), TypedErrorResponsesApiError> {
    api.create_resource(request).await?;
    api.check_no_success_body().await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("SDK request failed: {source}")]
struct ThisErrorAppError {
    #[from]
    source: TypedErrorResponsesApiError,
}

#[allow(dead_code)]
async fn propagate_with_thiserror(
    api: &ResourcesApi<'_>,
    request: &CreateResourceRequest,
) -> Result<(), ThisErrorAppError> {
    api.create_resource(request).await?;
    api.check_no_success_body().await?;
    Ok(())
}

#[derive(Debug, snafu::Snafu)]
#[snafu(context(false))]
struct SnafuAppError {
    source: TypedErrorResponsesApiError,
}

#[allow(dead_code)]
async fn propagate_with_snafu(
    api: &ResourcesApi<'_>,
    request: &CreateResourceRequest,
) -> Result<(), SnafuAppError> {
    api.create_resource(request).await?;
    api.check_no_success_body().await?;
    Ok(())
}

#[tokio::test]
async fn http_503_returns_operation_error_with_typed_body() {
    let body = r#"{"message":"temporarily unavailable","retryable":true}"#;
    let base_url = spawn_one_response_server("503 Service Unavailable", body);
    let client = Client::new(&base_url);
    let api = ResourcesApi::new(&client);
    let request = CreateResourceRequest {
        name: "resource".to_string(),
    };

    let err = api
        .create_resource(&request)
        .await
        .expect_err("HTTP 503 must not be returned as success");
    assert_eq!(err.retry_after_header(), Some("120"));

    match err {
        TypedErrorResponsesApiError::Http(api_error) => {
            assert_eq!(api_error.status_code(), 503);
            assert_eq!(api_error.raw_body(), Some(body.as_bytes()));
            assert_eq!(
                api_error
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok()),
                Some("120")
            );
            assert_eq!(
                api_error
                    .headers()
                    .get("x-trace-id")
                    .and_then(|value| value.to_str().ok()),
                Some("typed-error-test")
            );
            let ErrorBody::CreateResourceServerError(typed_body) = api_error
                .body()
                .expect("documented 5XX error body should decode")
            else {
                panic!("wrong typed error body")
            };
            assert_eq!(typed_body.message, "temporarily unavailable");
            assert!(typed_body.retryable);
        }
        other => panic!("expected ServerError variant, got {other:?}"),
    }
}

#[tokio::test]
async fn invalid_error_body_keeps_http_error_and_raw_body() {
    let body = r#"{"message":42,"retryable":true}"#;
    let base_url = spawn_one_response_server("503 Service Unavailable", body);
    let client = Client::new(&base_url);
    let api = ResourcesApi::new(&client);
    let request = CreateResourceRequest {
        name: "resource".to_string(),
    };

    let err = api
        .create_resource(&request)
        .await
        .expect_err("HTTP 503 must remain an operation error even when its body is invalid");

    assert_eq!(err.operation_id(), Some("createResource"));
    assert_eq!(err.status_code(), Some(503));
    assert_eq!(err.raw_body(), Some(body.as_bytes()));
    let cause = err.body().unwrap().unwrap_err();
    assert!(matches!(cause, TypedErrorResponsesApiError::Deserialize(_)));
    let source = std::error::Error::source(&err)
        .unwrap()
        .downcast_ref::<TypedErrorResponsesApiError>()
        .unwrap();
    assert!(std::ptr::eq(source, cause));
    assert!(
        std::error::Error::source(source)
            .unwrap()
            .is::<serde_json::Error>()
    );
}

#[tokio::test]
async fn sdk_error_exposes_operation_metadata() {
    let body = r#"{"message":"temporarily unavailable","retryable":true}"#;
    let base_url = spawn_one_response_server("503 Service Unavailable", body);
    let client = Client::new(&base_url);
    let api = ResourcesApi::new(&client);
    let request = CreateResourceRequest {
        name: "resource".to_string(),
    };

    let error: TypedErrorResponsesApiError = api
        .create_resource(&request)
        .await
        .expect_err("HTTP 503 must be returned as an operation error");

    assert_eq!(error.operation_id(), Some("createResource"));
    assert_eq!(error.status_code(), Some(503));
    assert_eq!(error.raw_body(), Some(body.as_bytes()));
    assert_eq!(
        error
            .headers()
            .and_then(|headers| headers.get("retry-after"))
            .and_then(|value| value.to_str().ok()),
        Some("120")
    );
    assert_eq!(
        error.to_string(),
        "operation createResource failed with HTTP status 503"
    );
    assert!(std::error::Error::source(&error).is_none());
}

#[test]
fn operation_failure_wraps_the_underlying_sdk_error() {
    let error = TypedErrorResponsesApiError::Operation {
        operation_id: "createResource",
        source: Box::new(TypedErrorResponsesApiError::UnsupportedRequestMediaType(
            "application/x-custom",
        )),
    };

    assert_eq!(error.operation_id(), Some("createResource"));
    assert!(error.body().is_none());
    assert_eq!(error.status_code(), None);
    assert!(error.headers().is_none());
    assert!(error.raw_body().is_none());
    assert!(matches!(
        std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<TypedErrorResponsesApiError>()),
        Some(TypedErrorResponsesApiError::UnsupportedRequestMediaType(
            "application/x-custom"
        ))
    ));
    assert_eq!(
        error.to_string(),
        "operation createResource failed: unsupported request body media type: application/x-custom"
    );
}

#[tokio::test]
async fn exact_success_status_wins_over_2xx_wildcard() {
    let body = r#"{"id":"exact-created"}"#;
    let base_url = spawn_one_response_server("201 Created", body);
    let client = Client::new(&base_url);
    let api = ResourcesApi::new(&client);
    let request = CreateResourceRequest {
        name: "resource".to_string(),
    };

    let response = api
        .create_resource_with_wildcard_success(&request)
        .await
        .expect("HTTP 201 should be a successful exact response");

    let created = response
        .created
        .expect("201 must match the exact branch before 2XX wildcard");
    assert_eq!(created.id, "exact-created");
    assert!(response.status_2xx.is_none());
    assert_eq!(
        response
            .headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok()),
        Some("typed-response-test")
    );
}

#[tokio::test]
async fn unexpected_non_success_status_uses_unexpected_detail() {
    let body = r#"{"message":"teapot"}"#;
    let base_url = spawn_one_response_server("418 I'm a teapot", body);
    let client = Client::new(&base_url);
    let api = ResourcesApi::new(&client);
    let request = CreateResourceRequest {
        name: "resource".to_string(),
    };

    let err = api
        .create_resource_with_wildcard_success(&request)
        .await
        .expect_err("undocumented HTTP 418 must not be returned as success");

    match err {
        TypedErrorResponsesApiError::Http(api_error) => {
            assert_eq!(api_error.status_code(), 418);
            assert_eq!(api_error.raw_body(), Some(body.as_bytes()));
            assert!(matches!(api_error.body(), Ok(ErrorBody::Unexpected)));
        }
        other => panic!("expected Unexpected variant, got {other:?}"),
    }
}

#[tokio::test]
async fn truncated_error_response_keeps_metadata_even_without_a_success_body() {
    let url = test_server::spawn_incomplete_body_server("503 Service Unavailable");
    let client = Client::new(&url);
    let error = ResourcesApi::new(&client)
        .check_no_success_body()
        .await
        .unwrap_err();
    assert_eq!(error.status_code(), Some(503));
    assert_eq!(error.retry_after_header(), Some("120"));
    assert!(error.raw_body().is_none());
    assert!(error.is_transport());
    assert!(
        error
            .source()
            .unwrap()
            .source()
            .unwrap()
            .is::<reqwest::Error>()
    );
}

#[tokio::test]
async fn success_without_documented_body_does_not_drain_body() {
    let base_url = spawn_incomplete_success_body_server();
    let client = Client::new(&base_url);
    let api = ResourcesApi::new(&client);

    let response = api
        .check_no_success_body()
        .await
        .expect("success without a documented body must not read an incomplete body");

    assert_eq!(response.status_code, 200);
    assert_eq!(response.x_request_id_header(), Some("typed-response-test"));
    assert_eq!(
        response
            .headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok()),
        Some("typed-response-test")
    );
}
