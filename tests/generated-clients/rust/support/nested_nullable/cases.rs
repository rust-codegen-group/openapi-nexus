//! Shared HTTP decoding tests against each backend's freshly generated client.

use super::request;

use nested_nullable_api::runtime::Nullable;
use nested_nullable_api::{ErrorBody, NestedNullableApiError};

fn check_metadata(error: &NestedNullableApiError, status: u16, body: &str) {
    assert_eq!(error.operation_id(), Some("getValues"));
    assert_eq!(error.status_code(), Some(status));
    assert_eq!(error.raw_body(), Some(body.as_bytes()));
    assert_eq!(
        error
            .headers()
            .unwrap()
            .get("x-trace-id")
            .unwrap()
            .to_str()
            .unwrap(),
        "typed-error-test"
    );
}

#[tokio::test]
async fn map_values_decode_both_arrays_and_null() {
    let body = r#"{"present":["detail"],"empty":null}"#;
    let error = request("400 Bad Request", body)
        .await
        .expect_err("400 is an operation error");
    check_metadata(&error, 400, body);
    let Some(Ok(ErrorBody::GetValuesBadRequest(decoded))) = error.body() else {
        panic!("wrong HTTP error variant")
    };
    assert_eq!(
        decoded["present"],
        Nullable::Value(vec!["detail".to_string()])
    );
    assert_eq!(decoded["empty"], Nullable::Null);
    assert_eq!(decoded.get("absent"), None);
}

#[tokio::test]
async fn array_items_decode_both_maps_and_null() {
    let body = r#"[null,{"detail":"message"}]"#;
    let error = request("401 Unauthorized", body)
        .await
        .expect_err("401 is an operation error");
    check_metadata(&error, 401, body);
    let Some(Ok(ErrorBody::GetValuesUnauthorized(decoded))) = error.body() else {
        panic!("wrong HTTP error variant")
    };
    assert_eq!(decoded[0], Nullable::Null);
    assert!(matches!(&decoded[1], Nullable::Value(map) if map["detail"] == "message"));
}

#[tokio::test]
async fn nullable_container_is_not_confused_with_nullable_items() {
    for (body, expected) in [
        ("null", Nullable::Null),
        (r#"["detail"]"#, Nullable::Value(vec!["detail".to_string()])),
    ] {
        let error = request("402 Payment Required", body)
            .await
            .expect_err("402 is an operation error");
        check_metadata(&error, 402, body);
        let Some(Ok(ErrorBody::GetValuesStatus402(decoded))) = error.body() else {
            panic!("wrong HTTP error variant")
        };
        assert_eq!(decoded, &expected);
    }
}

#[tokio::test]
async fn invalid_payloads_keep_the_http_error_headers_and_raw_bytes() {
    for (status, body, code) in [
        ("400 Bad Request", r#"{"detail":[42]}"#, 400),
        ("400 Bad Request", r#"{"detail":[null]}"#, 400),
        ("401 Unauthorized", r#"[{"detail":null}]"#, 401),
        ("402 Payment Required", "[null]", 402),
        ("403 Forbidden", r#"{"detail":null}"#, 403),
        ("404 Not Found", r#"{"message":42}"#, 404),
        ("410 Gone", r#"[{"message":null}]"#, 410),
    ] {
        let error = request(status, body)
            .await
            .expect_err("invalid body is still an HTTP error");
        assert!(matches!(
            error.body(),
            Some(Err(NestedNullableApiError::Deserialize(_)))
        ));
        check_metadata(&error, code, body);
    }
}

#[tokio::test]
async fn model_aliases_decode_alone_and_inside_arrays() {
    let error = request("404 Not Found", r#"{"message":"missing"}"#)
        .await
        .expect_err("404 is an operation error");
    let Some(Ok(ErrorBody::GetValuesNotFound(model))) = error.body() else {
        panic!("wrong HTTP error variant")
    };
    assert_eq!(model.message, "missing");

    let error = request("410 Gone", r#"[{"message":"expired"}]"#)
        .await
        .expect_err("410 is an operation error");
    let Some(Ok(ErrorBody::GetValuesStatus410(models))) = error.body() else {
        panic!("wrong HTTP error variant")
    };
    assert_eq!(models[0].message, "expired");
}

#[tokio::test]
async fn non_nullable_values_still_decode_without_optional_wrappers() {
    let body = r#"{"detail":["message"]}"#;
    let error = request("403 Forbidden", body)
        .await
        .expect_err("403 is an operation error");
    let Some(Ok(ErrorBody::GetValuesForbidden(values))) = error.body() else {
        panic!("wrong HTTP error variant")
    };
    assert_eq!(values["detail"], vec!["message"]);
}

#[tokio::test]
async fn success_models_keep_nested_nullability() {
    let body = r#"{"mapValues":{"detail":null},"arrayItems":[null,"detail"],"arrayMaps":[null,{"detail":"message"}],"nullableArray":null,"strictValues":{"detail":["message"]}}"#;
    let response = request("200 OK", body)
        .await
        .expect("success model decodes");
    let model = response.data.expect("success payload exists");
    assert_eq!(model.map_values["detail"], Nullable::Null);
    assert_eq!(
        model.array_items,
        vec![Nullable::Null, Nullable::Value("detail".to_string())]
    );
    assert_eq!(model.array_maps[0], Nullable::Null);
    assert!(matches!(&model.array_maps[1], Nullable::Value(map) if map["detail"] == "message"));
    assert_eq!(model.nullable_array, Nullable::Null);
    assert_eq!(model.strict_values["detail"], vec!["message"]);
    assert_eq!(
        serde_json::to_value(model).unwrap(),
        serde_json::from_str::<serde_json::Value>(body).unwrap()
    );
}
