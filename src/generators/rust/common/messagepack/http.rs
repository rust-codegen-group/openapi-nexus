//! Emits MessagePack HTTP request encoding, `Accept` negotiation, and
//! `Content-Type`-dispatched response decoding fragments shared across Rust
//! HTTP backends.

use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;

use super::wire::{WireDirection, WireScope, adapt_fn};
use crate::generators::messagepack::{
    AcceptPreference, HttpOperation, Representation, Value, is_messagepack_media_type,
};
use crate::generators::rust::common::emit_api::{BodyBinding, ParamBinding};
use crate::generators::rust::common::transport::AdapterNames;

/// How a Rust HTTP client sets a request header on `req`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::generators::rust) enum HttpHeaderStyle {
    /// `req = req.header_str(name, value)?;` (`rust-aioduct`)
    FallibleHeaderStr,
    /// `req = req.header(name, value);` (`rust-reqwest`, `rust-ureq`)
    InfallibleHeader,
}

fn set_header_literal(
    style: HttpHeaderStyle,
    name: &str,
    value: &str,
) -> Result<CodeBlock, SigilStitchError> {
    match style {
        HttpHeaderStyle::FallibleHeaderStr => sigil_quote!(Rust {
            req = req.header_str($S(name), $S(value))?;
        }),
        HttpHeaderStyle::InfallibleHeader => sigil_quote!(Rust {
            req = req.header($S(name), $S(value));
        }),
    }
}

fn set_header_var(
    style: HttpHeaderStyle,
    name: &str,
    var: &str,
) -> Result<CodeBlock, SigilStitchError> {
    match style {
        HttpHeaderStyle::FallibleHeaderStr => sigil_quote!(Rust {
            req = req.header_str($S(name), $N(var))?;
        }),
        HttpHeaderStyle::InfallibleHeader => sigil_quote!(Rust {
            req = req.header($S(name), $N(var));
        }),
    }
}

/// Encode the request body `body_var` as MessagePack and attach it to `req`
/// (for builder-body HTTP clients such as `aioduct` and `reqwest`).
pub(in crate::generators::rust) fn http_request_body(
    value: &Value<'_>,
    body_var: &str,
    media_type: &str,
    header_style: HttpHeaderStyle,
    adapters: &AdapterNames,
) -> Result<CodeBlock, SigilStitchError> {
    let payload = http_request_payload(value, body_var, media_type, header_style, adapters)?;
    sigil_quote!(Rust {
        $C(payload)
        req = req.body(request_payload);
    })
}

/// Encode the payload and select its declared media type before the transport sends it.
pub(in crate::generators::rust) fn http_request_payload(
    value: &Value<'_>,
    body_var: &str,
    media_type: &str,
    header_style: HttpHeaderStyle,
    adapters: &AdapterNames,
) -> Result<CodeBlock, SigilStitchError> {
    let encoder_fn = adapt_fn(value, WireDirection::Encode, WireScope::Qualified(adapters))?;
    let set_content_type = set_header_literal(header_style, "Content-Type", media_type)?;
    sigil_quote!(Rust {
        let request_payload = crate::messagepack_runtime::encode($N(body_var), $C(encoder_fn))?;
        $C(set_content_type)
    })
}

/// Never append a negotiated default when an explicit Accept parameter is set.
pub(in crate::generators::rust) fn http_accept_header(
    http: Option<&HttpOperation<'_>>,
    body: Option<&BodyBinding>,
    headers: &[ParamBinding<'_>],
    style: HttpHeaderStyle,
) -> Result<Option<CodeBlock>, SigilStitchError> {
    let Some(http) = http.filter(|http| !http.responses.is_empty()) else {
        return Ok(None);
    };
    let explicit = headers
        .iter()
        .find(|p| p.param.name.eq_ignore_ascii_case("accept"));
    if explicit.is_some_and(|p| !p.is_optional) {
        return Ok(None);
    }
    let preference = if body.is_some_and(|body| is_messagepack_media_type(&body.media_type)) {
        AcceptPreference::MessagePackFirst
    } else {
        AcceptPreference::JsonFirst
    };
    let Some(accept) = http_accept_for_operation(http, preference, style)? else {
        return Ok(None);
    };
    if let Some(parameter) = explicit {
        return sigil_quote!(Rust {
            if $N(parameter.var_name.as_str()).is_none() {
                $C(accept)
            }
        })
        .map(Some);
    }
    Ok(Some(accept))
}

/// Emit the `Accept` header for a MessagePack-negotiated HTTP operation.
/// When success responses offer both JSON and MessagePack, callers may choose
/// the preferred response format via `with_response_format` independently of
/// the request body format.
fn http_accept_for_operation(
    http: &HttpOperation<'_>,
    default_preference: AcceptPreference,
    header_style: HttpHeaderStyle,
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
        let set_accept = set_header_var(header_style, "Accept", "__nexus_accept")?;
        return sigil_quote!(Rust {
            let __nexus_accept = match self.response_format.unwrap_or(crate::messagepack::ResponseFormat::$N(default_variant)) {
                crate::messagepack::ResponseFormat::MessagePack => $S(msgpack_first.as_str()),
                crate::messagepack::ResponseFormat::Json => $S(json_first.as_str()),
            };
            $C(set_accept)
        })
        .map(Some);
    }
    let accept = default_list.join(", ");
    set_header_literal(header_style, "Accept", &accept).map(Some)
}

/// The response media type base, read before the body is consumed.
pub(in crate::generators::rust) fn http_content_type() -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(Rust {
        let content_type = crate::messagepack_runtime::content_type_base(response_headers.get_all("content-type").iter().map(AsRef::as_ref));
    })
}

/// A `Result`-valued expression decoding `body_bytes` by the response's
/// `Content-Type`, among the representations declared for one status.
pub(in crate::generators::rust) fn http_response_body(
    representations: &[(String, Representation<'_>)],
    primary: CodeBlock,
    adapters: &AdapterNames,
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
                Representation::Primary => primary.clone(),
                Representation::Json => sigil_quote!(Rust {
                    serde_json::from_slice(&body_bytes).map_err(Error::Deserialize)
                })?,
                Representation::MessagePack(value) => {
                    let decoder_fn =
                        adapt_fn(value, WireDirection::Decode, WireScope::Qualified(adapters))?;
                    sigil_quote!(Rust {
                        crate::messagepack_runtime::decode(&body_bytes, $C(decoder_fn))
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
        let block = http_response_body(
            &[
                ("application/json".into(), Representation::Json),
                (
                    "application/msgpack".into(),
                    Representation::MessagePack(Value::Named("Record")),
                ),
            ],
            sigil_quote!(Rust { primary() }).unwrap(),
            &AdapterNames::default(),
        )
        .expect("http response body builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            block,
            r#"match content_type.as_deref() {
    Some("application/json") | None => serde_json::from_slice(&body_bytes).map_err(Error::Deserialize),
    Some("application/msgpack") => crate::messagepack_runtime::decode(&body_bytes, crate::messagepack::decode_record_from),
    other => Err(Error::UnexpectedContentType(other.map(str::to_owned))),
}
"#
        );
    }

    #[test]
    fn http_request_body_renders_streaming_encoder_for_fallible_and_infallible_headers() {
        let aioduct_block = http_request_body(
            &Value::Named("Record"),
            "body",
            "application/msgpack",
            HttpHeaderStyle::FallibleHeaderStr,
            &AdapterNames::default(),
        )
        .expect("aioduct http request body builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            aioduct_block,
            r#"let request_payload = crate::messagepack_runtime::encode(body, crate::messagepack::encode_record_into)?;
req = req.header_str("Content-Type", "application/msgpack")?;
req = req.body(request_payload);
"#
        );

        let reqwest_block = http_request_body(
            &Value::Named("Record"),
            "body",
            "application/msgpack",
            HttpHeaderStyle::InfallibleHeader,
            &AdapterNames::default(),
        )
        .expect("reqwest http request body builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            reqwest_block,
            r#"let request_payload = crate::messagepack_runtime::encode(body, crate::messagepack::encode_record_into)?;
req = req.header("Content-Type", "application/msgpack");
req = req.body(request_payload);
"#
        );

        let ureq_block = http_request_payload(
            &Value::Named("Record"),
            "body",
            "application/msgpack",
            HttpHeaderStyle::InfallibleHeader,
            &AdapterNames::default(),
        )
        .expect("ureq http request payload builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            ureq_block,
            r#"let request_payload = crate::messagepack_runtime::encode(body, crate::messagepack::encode_record_into)?;
req = req.header("Content-Type", "application/msgpack");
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
        let block = http_accept_for_operation(
            http,
            AcceptPreference::JsonFirst,
            HttpHeaderStyle::FallibleHeaderStr,
        )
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
req = req.header_str("Accept", __nexus_accept)?;
"#
        );

        let reqwest_block = http_accept_for_operation(
            http,
            AcceptPreference::JsonFirst,
            HttpHeaderStyle::InfallibleHeader,
        )
        .expect("infallible accept block builds")
        .expect("accept block present");
        assert_rendered!(
            Rust::new(),
            width = 140,
            reqwest_block,
            r#"let __nexus_accept = match self.response_format.unwrap_or(crate::messagepack::ResponseFormat::Json) {
    crate::messagepack::ResponseFormat::MessagePack => "application/msgpack, application/json",
    crate::messagepack::ResponseFormat::Json => "application/json, application/msgpack",
};
req = req.header("Accept", __nexus_accept);
"#
        );
    }
}
