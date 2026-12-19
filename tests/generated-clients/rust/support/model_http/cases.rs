//! Shared HTTP JSON tests verifying single-pass model Serde codecs end to end
//! across `rust-reqwest`, `rust-ureq`, and `rust-aioduct`.

use super::submit;
use rust_model_fields::apis::SubmitItemError;
use rust_model_fields::models::Payload;
use rust_model_fields::runtime::error::Error;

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
        SubmitItemError::Transport(Error::Deserialize(_))
    ));
}
