//! Emits MessagePack HTTP request encoding, `Accept` negotiation, and
//! `Content-Type`-dispatched response decoding fragments for `rust-aioduct`.

use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;

use super::wire::{WireDirection, WireScope, adapt_fn};
use crate::generators::messagepack::{AcceptPreference, HttpOperation, Representation, Value};

/// Encode the request body `body_var` as MessagePack and send it.
pub(in crate::generators::rust::aioduct) fn http_request_body(
    value: &Value<'_>,
    body_var: &str,
    media_type: &str,
) -> Result<CodeBlock, SigilStitchError> {
    let encoder_fn = adapt_fn(value, WireDirection::Encode, WireScope::Qualified)?;
    sigil_quote!(Rust {
        let request_payload = crate::messagepack_runtime::encode($N(body_var), $C(encoder_fn)).map_err(Error::MessagePack)?;
        req = req.header_str("Content-Type", $S(media_type)).map_err(Error::from)?;
        req = req.body(request_payload);
    })
}

/// Emit the `Accept` header for a MessagePack-negotiated HTTP operation.
/// When success responses offer both JSON and MessagePack, callers may choose
/// the preferred response format via `with_response_format` independently of
/// the request body format.
pub(in crate::generators::rust::aioduct) fn http_accept_for_operation(
    http: &HttpOperation<'_>,
    default_preference: AcceptPreference,
) -> Result<Option<CodeBlock>, SigilStitchError> {
    let default_list = http.accept(default_preference);
    if default_list.is_empty() {
        return Ok(None);
    }
    if http.has_response_format_choice() {
        let json_first = http.accept(AcceptPreference::JsonFirst).join(", ");
        let msgpack_first = http.accept(AcceptPreference::MessagePackFirst).join(", ");
        let default_variant = match default_preference {
            AcceptPreference::MessagePackFirst => "MessagePack",
            AcceptPreference::JsonFirst => "Json",
        };
        return sigil_quote!(Rust {
            let __nexus_accept = match self.response_format.unwrap_or(crate::messagepack::ResponseFormat::$N(default_variant)) {
                crate::messagepack::ResponseFormat::MessagePack => $S(msgpack_first.as_str()),
                crate::messagepack::ResponseFormat::Json => $S(json_first.as_str()),
            };
            req = req.header_str("Accept", __nexus_accept).map_err(Error::from)?;
        })
        .map(Some);
    }
    let accept = default_list.join(", ");
    sigil_quote!(Rust {
        req = req.header_str("Accept", $S(accept)).map_err(Error::from)?;
    })
    .map(Some)
}

/// The response media type base, read before the body is consumed.
pub(in crate::generators::rust::aioduct) fn http_content_type()
-> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(Rust {
        let content_type = crate::messagepack_runtime::content_type_base(response_headers.get("content-type").map(AsRef::as_ref));
    })
}

/// A `Result`-valued expression decoding `body_bytes` by the response's
/// `Content-Type`, among the representations declared for one status.
pub(in crate::generators::rust::aioduct) fn http_response_body(
    representations: &[(String, Representation<'_>)],
) -> Result<CodeBlock, SigilStitchError> {
    // A missing Content-Type keeps the earlier JSON behavior when JSON is
    // declared, or uses the only declared representation.
    let untyped = representations
        .iter()
        .position(|(_, representation)| matches!(representation, Representation::Json))
        .or((representations.len() == 1).then_some(0));
    let arms = representations
        .iter()
        .enumerate()
        .map(|(index, (media_type, representation))| {
            let untyped = untyped == Some(index);
            let decode = match representation {
                Representation::Json => sigil_quote!(Rust {
                    serde_json::from_slice(&body_bytes).map_err(Error::Deserialize)
                })?,
                Representation::MessagePack(value) => {
                    let decoder_fn = adapt_fn(value, WireDirection::Decode, WireScope::Qualified)?;
                    sigil_quote!(Rust {
                        crate::messagepack_runtime::decode(&body_bytes, $C(decoder_fn)).map_err(Error::MessagePack)
                    })?
                }
            };
            sigil_quote!(Rust {
                $if(untyped) {
                    Some($S(media_type.as_str())) | None => $C(decode),
                } $else {
                    Some($S(media_type.as_str())) => $C(decode),
                }
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    sigil_quote!(Rust {
        match content_type.as_deref() {
            $C_each(arms)
            other => Err(Error::UnexpectedContentType(other.map(str::to_owned))),
        }
    })
}

#[cfg(test)]
mod tests {
    use sigil_stitch::assert_rendered;
    use sigil_stitch::lang::rust::Rust;

    use super::*;

    #[test]
    fn http_response_body_uses_direct_function_path_without_wrapper_closure() {
        let block = http_response_body(&[
            ("application/json".into(), Representation::Json),
            (
                "application/msgpack".into(),
                Representation::MessagePack(Value::Named("Record")),
            ),
        ])
        .expect("http response body builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            block,
            r#"match content_type.as_deref() {
    Some("application/json") | None => serde_json::from_slice(&body_bytes).map_err(Error::Deserialize),
    Some("application/msgpack") => crate::messagepack_runtime::decode(&body_bytes, crate::messagepack::decode_record_from).map_err(Error::MessagePack),
    other => Err(Error::UnexpectedContentType(other.map(str::to_owned))),
}
"#
        );
    }

    #[test]
    fn http_request_body_renders_streaming_encoder() {
        let block = http_request_body(&Value::Named("Record"), "body", "application/msgpack")
            .expect("http request body builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            block,
            r#"let request_payload = crate::messagepack_runtime::encode(body, crate::messagepack::encode_record_into).map_err(Error::MessagePack)?;
req = req.header_str("Content-Type", "application/msgpack").map_err(Error::from)?;
req = req.body(request_payload);
"#
        );
    }

    #[test]
    fn http_accept_negotiation_pins_match_semicolon_and_non_shadowing_local() {
        use crate::ir::types::{
            IrInfo, IrObject, IrOperation, IrResponse, IrSchema, IrSchemaKind, IrSpec, IrTypeExpr,
        };
        let mut schemas = indexmap::IndexMap::new();
        schemas.insert(
            "Record".to_owned(),
            IrSchema {
                name: "Record".to_owned(),
                description: None,
                deprecated: false,
                is_component: true,
                kind: IrSchemaKind::Object(IrObject {
                    properties: indexmap::IndexMap::new(),
                    additional_properties: None,
                }),
            },
        );
        let mut content = indexmap::IndexMap::new();
        content.insert(
            "application/msgpack".to_owned(),
            IrTypeExpr::Named("Record".to_owned()),
        );
        content.insert(
            "application/json".to_owned(),
            IrTypeExpr::Named("Record".to_owned()),
        );
        let ir = IrSpec {
            info: IrInfo {
                title: "Test".to_owned(),
                version: "1.0.0".to_owned(),
                description: None,
                terms_of_service: None,
                contact: None,
                license: None,
            },
            servers: Vec::new(),
            schemas,
            wire_schemas: Default::default(),
            operations: vec![IrOperation {
                operation_id: "getRecord".to_owned(),
                tags: vec!["records".to_owned()],
                method: "get".to_owned(),
                path: "/records".to_owned(),
                summary: None,
                description: None,
                deprecated: false,
                parameters: Vec::new(),
                request_body: None,
                responses: vec![IrResponse {
                    status: "200".to_owned(),
                    description: "ok".to_owned(),
                    content,
                    item_content: indexmap::IndexMap::new(),
                    headers: indexmap::IndexMap::new(),
                }],
                security: Vec::new(),
            }],
            security_schemes: indexmap::IndexMap::new(),
            security: Vec::new(),
        };
        let mut plan = crate::generators::messagepack::Plan::new(&ir);
        let http_ops = crate::generators::messagepack::plan_http(&mut plan, &ir.operations)
            .expect("http operations plan");
        let http = http_ops
            .get(&("get", "/records"))
            .expect("http operation planned");
        let block = http_accept_for_operation(http, AcceptPreference::JsonFirst)
            .expect("accept block builds")
            .expect("accept block present");
        assert_rendered!(
            Rust::new(),
            width = 140,
            block,
            r#"let __nexus_accept = match self.response_format.unwrap_or(crate::messagepack::ResponseFormat::Json) {
    crate::messagepack::ResponseFormat::MessagePack => "application/msgpack, application/json",
    crate::messagepack::ResponseFormat::Json => "application/json, application/msgpack",
};
req = req.header_str("Accept", __nexus_accept).map_err(Error::from)?;
"#
        );
    }
}
