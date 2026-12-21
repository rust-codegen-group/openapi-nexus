//! Shared HTTP JSON tests verifying single-pass model Serde codecs end to end
//! across `rust-reqwest`, `rust-ureq`, and `rust-aioduct`.

use super::{remove, submit};
use rust_model_fields::RustModelFieldsError;
use rust_model_fields::models::{Payload, RemoveItemMultipartRequestBody};

#[tokio::test]
async fn unsupported_optional_part_rejects_only_the_request_that_includes_it() {
    // Only the second request should reach this one-shot server.
    let (url, requests) = test_server::spawn_capturing_server("204 No Content", None, vec![]);
    let mut body = RemoveItemMultipartRequestBody {
        reason: "archived".to_owned(),
        audit_tags: Some(vec!["manual".to_owned()]),
    };
    let error = remove(&url, &body).await.unwrap_err();
    assert!(
        matches!(error, RustModelFieldsError::Operation { operation_id: "removeItem", source }
        if matches!(*source, RustModelFieldsError::UnsupportedMultipartPart { name: "audit-tags", media_type: "application/x-tags" }))
    );
    body.audit_tags = None;
    assert_eq!(remove(&url, &body).await.unwrap(), 204);
    let sent = requests.recv().unwrap();
    assert!(sent.head.starts_with("DELETE /items "));
    assert!(
        sent.header("content-type")
            .unwrap()
            .starts_with("multipart/form-data;")
    );
}

const TAG_FIRST: &str = r#"{"item":{"kind":"a","value":2.5,"label":"ok","items":["x"],"note":"n","box":"b1","try":"t1","self":"s1","self_":"s2"},"payload":{"kind":"a","value":2.5,"label":"ok","items":["x"],"note":"n","box":"b1","try":"t1","self":"s1","self_":"s2"}}"#;
const TAG_LAST: &str = r#"{"item":{"kind":"a","value":2.5,"label":"ok","items":["x"],"note":"n","box":"b1","try":"t1","self":"s1","self_":"s2"},"payload":{"value":2.5,"label":"ok","items":["x"],"note":"n","box":"b1","try":"t1","self":"s1","self_":"s2","kind":"a"}}"#;
const UNIT_BODY: &str = r#"{"item":{"kind":"a","value":2.5,"label":"ok","items":["x"],"note":"n","box":"b1","try":"t1","self":"s1","self_":"s2"},"payload":{"extra":1,"kind":"b","after":true}}"#;
const DUP_TAG: &str = r#"{"item":{"kind":"a","value":2.5,"label":"ok","items":["x"],"note":"n","box":"b1","try":"t1","self":"s1","self_":"s2"},"payload":{"kind":"b","kind":"b"}}"#;

#[tokio::test]
async fn http_json_decodes_internally_tagged_response_on_tag_first_and_tag_last_paths() {
    let expected: serde_json::Value = serde_json::from_str(TAG_FIRST).unwrap();
    for raw in [TAG_FIRST, TAG_LAST] {
        let response = submit("200 OK", raw).await.unwrap();
        let envelope = response.data.unwrap();
        assert!(matches!(envelope.payload, Payload::A { .. }));
        assert_eq!(serde_json::to_value(&envelope).unwrap(), expected);
    }
}

#[tokio::test]
async fn http_json_decodes_unit_variant_with_unknown_keys_and_rejects_duplicate_tag() {
    let response = submit("200 OK", UNIT_BODY).await.unwrap();
    let envelope = response.data.unwrap();
    assert!(matches!(envelope.payload, Payload::B));

    let err = submit("200 OK", DUP_TAG).await.unwrap_err();
    assert!(matches!(
        err,
        RustModelFieldsError::Operation { operation_id: "submitItem", source }
            if matches!(*source, RustModelFieldsError::Deserialize(_))
    ));
}
