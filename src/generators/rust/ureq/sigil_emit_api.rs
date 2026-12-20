//! Ureq-specific API method body emission (synchronous, ureq 3.x).

use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;

use crate::generators::messagepack::HttpOperation;
use crate::generators::rust::common::emit_api::{
    BodyBinding, BodyEncoding, HttpDispatch, HttpFormatMode, MultipartPart, MultipartValue, OpPlan,
    ResponseBodyBytes, RustBackendConfig, emit_multipart_parts, emit_request_path,
    render_to_string,
};
use crate::generators::rust::common::messagepack::{self, HttpHeaderStyle};
use crate::ir::types::IrTypeExpr;

/// Backend configuration for ureq (synchronous, no extra generics).
pub fn ureq_backend_config() -> RustBackendConfig {
    RustBackendConfig {
        is_async: false,
        response_headers_module: "ureq::http",
        response_headers_name: "HeaderMap",
        struct_generics: None,
        client_type_args: None,
    }
}

/// Emit the ureq-specific method body for an operation.
pub fn emit_method_body(plan: &OpPlan<'_>) -> CodeBlock {
    emit_method_body_with(plan, None, HttpDispatch::JSON).expect("ureq method body builds")
}

pub(super) fn emit_method_body_with(
    plan: &OpPlan<'_>,
    body_override: Option<&BodyBinding>,
    dispatch: HttpDispatch<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let messagepack = dispatch.messagepack;
    let OpPlan {
        op,
        path_params,
        query_params,
        header_params,
        ..
    } = plan;
    let body = body_override.or(plan.body.as_ref());

    let method = op.method.to_lowercase();
    let is_body_method = matches!(method.as_str(), "post" | "put" | "patch");
    // A JSON request can negotiate a MessagePack response. The builder's
    // body state must follow the request binding, not the response codec.
    let force_body = !is_body_method && body.is_some() && dispatch.mode != HttpFormatMode::JsonOnly;

    let mut b = CodeBlock::builder();

    if let Some(body) = body
        && matches!(&body.encoding, BodyEncoding::Multipart)
        && !body.multipart_supported
    {
        if body.required {
            b.add_code(unsupported_multipart_body(&body.var_name));
            return b.build();
        }
        b.begin_control_flow(&format!("if {}.is_some()", body.var_name), ());
        b.add_code(unsupported_multipart_body(&body.var_name));
        b.end_control_flow();
    }

    // Ureq applies query parameters to the request builder rather than the path.
    b.add_code(emit_request_path(&op.path, path_params, false));

    let accept_block = messagepack::http_accept_header(
        messagepack,
        body,
        header_params,
        HttpHeaderStyle::InfallibleHeader,
    )?;

    // Create request via typed client method
    let body_requires_mut_req = body.is_some_and(|body| {
        matches!(
            &body.encoding,
            BodyEncoding::Xml
                | BodyEncoding::TextPlain
                | BodyEncoding::OctetStream
                | BodyEncoding::Multipart
        ) || matches!(
            (&body.encoding, messagepack.and_then(|http| http.request.as_ref())),
            (BodyEncoding::Other(media_type), Some((declared, _))) if declared == media_type
        )
    });
    let needs_mut_req = !query_params.is_empty()
        || !header_params.is_empty()
        || body_requires_mut_req
        || accept_block.is_some();
    b.add_code(sigil_quote!(Rust {
        let $if(needs_mut_req) { mut req } $else { req } = self.client.$N(method.as_str())(&path)$if(force_body) { .force_send_body() };
    })?);

    // Query params via ureq's built-in .query()
    for p in query_params {
        let is_array = matches!(&p.param.type_expr, IrTypeExpr::Array(_));
        if p.is_optional {
            if is_array {
                b.begin_control_flow(&format!("if let Some(vals) = &{}", p.var_name), ());
                b.begin_control_flow("for v in vals", ());
                b.add(
                    &format!("req = req.query(\"{}\", &v.to_string());\n", p.param.name),
                    (),
                );
                b.end_control_flow();
                b.end_control_flow();
            } else {
                let value_expr = render_to_string("v", &p.param.type_expr, false);
                b.begin_control_flow(&format!("if let Some(v) = &{}", p.var_name), ());
                b.add(
                    &format!("req = req.query(\"{}\", &{value_expr});\n", p.param.name),
                    (),
                );
                b.end_control_flow();
            }
        } else if is_array {
            b.begin_control_flow(&format!("for v in {}", p.var_name), ());
            b.add(
                &format!("req = req.query(\"{}\", &v.to_string());\n", p.param.name),
                (),
            );
            b.end_control_flow();
        } else {
            let value_expr = render_to_string(&p.var_name, &p.param.type_expr, false);
            b.add(
                &format!("req = req.query(\"{}\", &{value_expr});\n", p.param.name),
                (),
            );
        }
    }

    if let Some(accept) = accept_block {
        b.add_code(accept);
    }

    // Headers
    for p in header_params {
        if p.is_optional {
            let value_expr = render_to_string("v", &p.param.type_expr, false);
            b.begin_control_flow(&format!("if let Some(v) = &{}", p.var_name), ());
            b.add(
                &format!("req = req.header(\"{}\", &{value_expr});\n", p.param.name),
                (),
            );
            b.end_control_flow();
        } else {
            let value_expr = render_to_string(&p.var_name, &p.param.type_expr, false);
            b.add(
                &format!("req = req.header(\"{}\", &{value_expr});\n", p.param.name),
                (),
            );
        }
    }

    // Send
    if is_body_method || force_body {
        if let Some(body) = body {
            let can_emit_body =
                !matches!(&body.encoding, BodyEncoding::Multipart) || body.multipart_supported;
            if can_emit_body {
                if body.required {
                    emit_body_send(&mut b, body, messagepack)?;
                } else {
                    b.add_code(resp_decl());
                    b.begin_control_flow(
                        &format!("if let Some({}) = {}", body.var_name, body.var_name),
                        (),
                    );
                    emit_body_send(&mut b, body, messagepack)?;
                    b.end_control_flow();
                    b.begin_control_flow("else", ());
                    b.add_code(assign_send_empty());
                    b.end_control_flow();
                }
            } else {
                b.add_code(let_send_empty());
            }
        } else {
            b.add_code(let_send_empty());
        }
    } else {
        b.add_code(let_call());
    }
    ResponseBodyBytes::Slice.emit_dispatch(&mut b, plan, dispatch, body_bytes_init())?;

    b.build()
}

fn emit_body_send(
    b: &mut sigil_stitch::code_block::CodeBlockBuilder,
    body: &BodyBinding,
    messagepack: Option<&HttpOperation<'_>>,
) -> Result<(), SigilStitchError> {
    let name = body.var_name.as_str();
    let media = body.media_type.as_str();
    let send = match &body.encoding {
        BodyEncoding::Json => sigil_quote!(Rust { req.send_json(&$N(name)) })?,
        BodyEncoding::FormUrlEncoded => {
            emit_form_body(b, name);
            // The Rust renderer adds a space between the opening pipe and tuple pattern.
            sigil_quote!(Rust { req.send_form(form_pairs.iter().map($L("|(key, value)| ")(key.as_str(), value.as_str()))) })?
        }
        BodyEncoding::Xml => {
            b.add_code(sigil_quote!(Rust {
                let body_xml = serde_xml_rs::to_string($N(name)).map_err(Error::Xml)?;
                req = req.header("Content-Type", $S(media));
            })?);
            sigil_quote!(Rust { req.send(body_xml) })?
        }
        BodyEncoding::TextPlain => {
            b.add_code(sigil_quote!(Rust { req = req.header("Content-Type", $S(media)); })?);
            sigil_quote!(Rust { req.send($N(name).as_str()) })?
        }
        BodyEncoding::OctetStream => {
            b.add_code(sigil_quote!(Rust { req = req.header("Content-Type", $S(media)); })?);
            sigil_quote!(Rust { req.send($N(name).clone()) })?
        }
        BodyEncoding::Multipart => {
            emit_multipart_body(b, name, &body.multipart_parts);
            sigil_quote!(Rust { req.send(multipart_body) })?
        }
        BodyEncoding::Other(media_type) => {
            match messagepack.and_then(|http| http.request.as_ref()) {
                Some((declared, value)) if declared == media_type => {
                    b.add_code(messagepack::http_request_payload(
                        value,
                        name,
                        media_type,
                        HttpHeaderStyle::InfallibleHeader,
                    )?);
                    sigil_quote!(Rust { req.send(request_payload) })?
                }
                _ => {
                    b.add_code(unsupported_media_type_body(media_type));
                    return Ok(());
                }
            }
        }
    };
    b.add_code(sigil_quote!(Rust {
        $if(body.required) {
            let resp = $C(send).map_err(Error::Http)?;
        } $else {
            resp = $C(send).map_err(Error::Http)?;
        }
    })?);
    Ok(())
}

fn unsupported_multipart_body(body_var: &str) -> CodeBlock {
    sigil_quote!(RustLang {
        let _ = self.client;
        let _ = $L(body_var);
        return Err(Error::Unsupported($S("multipart/form-data request bodies must be object schemas")).into());
    })
    .expect("unsupported multipart body builds")
}

fn unsupported_media_type_body(media_type: &str) -> CodeBlock {
    let message = format!("unsupported request body media type: {media_type}");
    sigil_quote!(RustLang {
        return Err(Error::Unsupported($S(&message)).into());
    })
    .expect("unsupported media type body builds")
}

fn emit_multipart_body(
    b: &mut sigil_stitch::code_block::CodeBlockBuilder,
    body_var: &str,
    parts: &[MultipartPart],
) {
    b.add_code(multipart_boundary_init());
    b.add_code(multipart_body_init());
    emit_multipart_parts(b, body_var, parts, ureq_multipart_part);
    b.add_code(multipart_epilogue());
}

fn emit_form_body(b: &mut sigil_stitch::code_block::CodeBlockBuilder, body_var: &str) {
    b.add_code(form_pairs_init(body_var));
    b.begin_control_flow("if let serde_json::Value::Object(fields) = form_value", ());
    b.begin_control_flow("for (key, value) in fields", ());
    b.begin_control_flow("if !value.is_null()", ());
    b.add_code(form_value_to_string());
    b.add_code(form_pairs_push());
    b.end_control_flow();
    b.end_control_flow();
    b.end_control_flow();
}

fn resp_decl() -> CodeBlock {
    sigil_quote!(RustLang {
        let resp;
    })
    .expect("response declaration builds")
}

fn assign_send_empty() -> CodeBlock {
    sigil_quote!(RustLang {
        resp = req.send_empty().map_err(Error::Http)?;
    })
    .expect("assign send_empty builds")
}

fn let_send_empty() -> CodeBlock {
    sigil_quote!(RustLang {
        let resp = req.send_empty().map_err(Error::Http)?;
    })
    .expect("let send_empty builds")
}

fn let_call() -> CodeBlock {
    sigil_quote!(RustLang {
        let resp = req.call().map_err(Error::Http)?;
    })
    .expect("let call builds")
}

fn body_bytes_init() -> CodeBlock {
    sigil_quote!(RustLang {
        let body_bytes = resp.into_body().read_to_vec().map_err(Error::Http)?;
    })
    .expect("body bytes init builds")
}

fn form_value_to_string() -> CodeBlock {
    let value_expr = "let value = match value { serde_json::Value::String(s) => s, other => other.to_string() };";
    sigil_quote!(RustLang {
        $L(value_expr)
    })
    .expect("form value conversion builds")
}

fn form_pairs_push() -> CodeBlock {
    sigil_quote!(RustLang {
        form_pairs.push((key, value));
    })
    .expect("form pairs push builds")
}

fn multipart_boundary_init() -> CodeBlock {
    let timestamp_expr = "std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|duration| duration.as_nanos()).unwrap_or(0)";
    sigil_quote!(RustLang {
        let boundary = format!("openapi-nexus-{}", $L(timestamp_expr));
    })
    .expect("multipart boundary init builds")
}

fn multipart_body_init() -> CodeBlock {
    sigil_quote!(RustLang {
        let mut multipart_body: Vec<u8> = Vec::new();
    })
    .expect("multipart body init builds")
}

fn multipart_epilogue() -> CodeBlock {
    sigil_quote!(RustLang {
        multipart_body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());
        req = req.header("Content-Type", &format!("multipart/form-data; boundary={}", boundary));
    })
    .expect("multipart epilogue builds")
}

fn form_pairs_init(body_var: &str) -> CodeBlock {
    sigil_quote!(RustLang {
        let form_value = serde_json::to_value($L(body_var)).map_err(Error::Deserialize)?;
        let mut form_pairs: Vec<(String, String)> = Vec::new();
    })
    .expect("form pairs init builds")
}

fn ureq_multipart_part(part: &MultipartPart, value: MultipartValue) -> CodeBlock {
    let wire = &part.wire_name;
    let mime = &part.content_type;
    let content = match value {
        MultipartValue::File { filename, data } => sigil_quote!(RustLang {
            multipart_body.extend_from_slice(format!("Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n", crate::runtime::multipart_header_value($S(wire)), crate::runtime::multipart_header_value(&$C(filename)), $S(mime)).as_bytes());
            multipart_body.extend_from_slice(&$C(data));
        }),
        MultipartValue::Text(text) => sigil_quote!(RustLang {
            multipart_body.extend_from_slice(format!("Content-Disposition: form-data; name=\"{}\"\r\nContent-Type: {}\r\n\r\n", crate::runtime::multipart_header_value($S(wire)), $S(mime)).as_bytes());
            multipart_body.extend_from_slice($C(text).as_bytes());
        }),
    }.expect("ureq multipart content builds");
    sigil_quote!(RustLang {
        multipart_body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        $C(content)
        multipart_body.extend_from_slice(b"\r\n");
    })
    .expect("ureq multipart part builds")
}
