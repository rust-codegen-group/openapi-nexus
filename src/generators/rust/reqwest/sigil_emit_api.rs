//! Reqwest-specific API method body emission.

use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;

use crate::generators::messagepack::HttpOperation;
use crate::generators::rust::common::emit_api::{
    BodyBinding, BodyEncoding, MultipartPart, MultipartValue, OpPlan, RequestBodyDisposition,
    ResponseBodyBytes, RustBackendConfig, emit_request_guard, emit_request_path, render_to_string,
    rust_string_literal, try_emit_multipart_parts,
};
use crate::generators::rust::common::messagepack::{self, HttpHeaderStyle};
use crate::generators::rust::common::transport::AdapterNames;

/// Backend configuration for reqwest (async, no extra generics).
pub fn reqwest_backend_config() -> RustBackendConfig {
    RustBackendConfig {
        is_async: true,
        response_headers_module: "reqwest::header",
        response_headers_name: "HeaderMap",
        struct_generics: None,
        client_type_args: None,
    }
}

/// Emit the reqwest-specific method body for an operation.
pub fn emit_method_body(plan: &OpPlan<'_>) -> CodeBlock {
    emit_method_body_with(plan, None, None, &AdapterNames::default())
        .expect("reqwest method body builds")
}

pub(super) fn emit_method_body_with(
    plan: &OpPlan<'_>,
    body_override: Option<&BodyBinding>,
    messagepack: Option<&HttpOperation<'_>>,
    adapters: &AdapterNames,
) -> Result<CodeBlock, SigilStitchError> {
    let OpPlan {
        op,
        path_params,
        query_params,
        header_params,
        ..
    } = plan;
    let body = body_override.or(plan.body.as_ref());

    let mut b = CodeBlock::builder();

    let RequestBodyDisposition::Send(body) = emit_request_guard(&mut b, plan, body, messagepack)?
    else {
        return b.build();
    };

    // The query string is appended to path below.
    b.add_code(emit_request_path(
        &op.path,
        path_params,
        !query_params.is_empty(),
    ));

    // Build query string
    if !query_params.is_empty() {
        b.add(
            "let mut query_parts: Vec<(&str, String)> = Vec::new();\n",
            (),
        );
        for p in query_params {
            let value_expr = if p.is_optional {
                render_to_string("v", &p.param.type_expr, false)
            } else {
                render_to_string(&p.var_name, &p.param.type_expr, false)
            };
            b.add_code(rust_query_part(
                p.is_optional,
                &p.var_name,
                &p.param.name,
                &value_expr,
            ));
        }
        b.begin_control_flow("if !query_parts.is_empty()", ());
        b.add(
            "let qs = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(query_parts.iter().map(|(k, v)| (*k, v.as_str()))).finish();\n",
            (),
        );
        b.add("path = format!(\"{}?{}\", path, qs);\n", ());
        b.end_control_flow();
    }

    // Build request
    let method = op.method.to_uppercase();
    let accept_block = messagepack::http_accept_header(
        messagepack,
        body,
        header_params,
        HttpHeaderStyle::InfallibleHeader,
    )?;
    let needs_mut_req = !header_params.is_empty() || body.is_some() || accept_block.is_some();
    b.add_code(sigil_quote!(Rust {
        let $if(needs_mut_req) { mut req } $else { req } = self.client.request(reqwest::Method::$N(method), &path).await?;
    })?);

    if let Some(accept) = accept_block {
        b.add_code(accept);
    }

    // Headers
    for p in header_params {
        let header_name = rust_string_literal(&p.param.name);
        let value_expr = if p.is_optional {
            render_to_string("v", &p.param.type_expr, false)
        } else {
            render_to_string(&p.var_name, &p.param.type_expr, false)
        };
        b.add_code(reqwest_header_guarded(
            p.is_optional,
            &p.var_name,
            &header_name,
            &value_expr,
        ));
    }

    // Body
    if let Some(body) = body {
        if body.required {
            emit_body(&mut b, body, messagepack, adapters)?;
        } else {
            let mut encoded = CodeBlock::builder();
            emit_body(&mut encoded, body, messagepack, adapters)?;
            let name = body.var_name.as_str();
            b.add_code(sigil_quote!(Rust {
                if let Some($N(name)) = $N(name) {
                    $C(encoded.build()?)
                }
            })?);
        }
    }

    // Send
    b.add_code(reqwest_send());
    let read_body = sigil_quote!(RustLang { resp.bytes().await.map_err(Error::Transport) })?;
    ResponseBodyBytes::Borrowed.emit_dispatch(&mut b, plan, messagepack, adapters, read_body)?;

    b.build()
}

fn rust_query_part(
    is_optional: bool,
    var_name: &str,
    param_name: &str,
    value_expr: &str,
) -> CodeBlock {
    let param_name = rust_string_literal(param_name);
    sigil_quote!(RustLang {
        $if(is_optional) {
            if let Some(v) = &$L(var_name) {
                query_parts.push(($L(param_name.as_str()), $L(value_expr)));
            }
        } $else {
            query_parts.push(($L(param_name.as_str()), $L(value_expr)));
        }
    })
    .expect("Rust query part builds")
}

fn reqwest_header_guarded(
    is_optional: bool,
    var_name: &str,
    header_name: &str,
    value_expr: &str,
) -> CodeBlock {
    sigil_quote!(RustLang {
        $if(is_optional) {
            if let Some(v) = &$L(var_name) {
                req = req.header($L(header_name), $L(value_expr));
            }
        } $else {
            req = req.header($L(header_name), $L(value_expr));
        }
    })
    .expect("guarded reqwest header builds")
}

fn reqwest_send() -> CodeBlock {
    let send_stmt = "let resp = self.client.send(req).await?;";
    sigil_quote!(RustLang {
        $L(send_stmt)
    })
    .expect("reqwest send builds")
}

fn emit_body(
    b: &mut sigil_stitch::code_block::CodeBlockBuilder,
    body: &BodyBinding,
    messagepack: Option<&HttpOperation<'_>>,
    adapters: &AdapterNames,
) -> Result<(), SigilStitchError> {
    match &body.encoding {
        BodyEncoding::Json => {
            b.add_code(json_body(&body.var_name));
        }
        BodyEncoding::FormUrlEncoded => {
            b.add_code(form_body(&body.var_name));
        }
        BodyEncoding::Xml => {
            b.add_code(xml_body(&body.var_name, &body.media_type));
        }
        BodyEncoding::TextPlain => {
            b.add_code(text_body(&body.var_name, &body.media_type));
        }
        BodyEncoding::OctetStream => {
            b.add_code(octet_stream_body(&body.var_name, &body.media_type));
        }
        BodyEncoding::Multipart => {
            emit_multipart_body(b, &body.var_name, &body.multipart_parts)?;
        }
        BodyEncoding::Other(media_type) => {
            b.add_code(messagepack::http_request_body(
                body.messagepack_value(messagepack),
                &body.var_name,
                media_type,
                HttpHeaderStyle::InfallibleHeader,
                adapters,
            )?);
        }
    }
    Ok(())
}

fn json_body(body_var: &str) -> CodeBlock {
    sigil_quote!(RustLang {
        req = req.json(&$L(body_var));
    })
    .expect("json body builds")
}

fn form_body(body_var: &str) -> CodeBlock {
    sigil_quote!(RustLang {
        req = req.form(&$L(body_var));
    })
    .expect("form body builds")
}

fn xml_body(body_var: &str, media_type: &str) -> CodeBlock {
    sigil_quote!(RustLang {
        let body_xml = serde_xml_rs::to_string($L(body_var)).map_err(Error::Xml)?;
        req = req.header("Content-Type", $L(rust_string_literal(media_type))).body(body_xml);
    })
    .expect("xml body builds")
}

fn text_body(body_var: &str, media_type: &str) -> CodeBlock {
    sigil_quote!(RustLang {
        req = req.header("Content-Type", $L(rust_string_literal(media_type)));
        req = req.body($L(body_var).clone());
    })
    .expect("text body builds")
}

fn octet_stream_body(body_var: &str, media_type: &str) -> CodeBlock {
    sigil_quote!(RustLang {
        req = req.header("Content-Type", $L(rust_string_literal(media_type)));
        req = req.body($L(body_var).clone());
    })
    .expect("octet-stream body builds")
}

fn emit_multipart_body(
    b: &mut sigil_stitch::code_block::CodeBlockBuilder,
    body_var: &str,
    parts: &[MultipartPart],
) -> Result<(), SigilStitchError> {
    b.add_code(multipart_init());
    try_emit_multipart_parts(b, body_var, parts, reqwest_multipart_part)?;
    b.add_code(multipart_finish());
    Ok(())
}

fn multipart_init() -> CodeBlock {
    sigil_quote!(RustLang {
        let mut multipart = reqwest::multipart::Form::new();
    })
    .expect("multipart init builds")
}

fn reqwest_multipart_part(part: &MultipartPart, value: MultipartValue) -> CodeBlock {
    let wire = &part.wire_name;
    let mime = &part.content_type;
    match value {
        MultipartValue::File { filename, data } => sigil_quote!(RustLang {
            multipart = multipart.part($S(wire), reqwest::multipart::Part::bytes($C(data)).file_name($C(filename)).mime_str($S(mime)).map_err(Error::Transport)?);
        }),
        MultipartValue::Text(text) => sigil_quote!(RustLang {
            multipart = multipart.part($S(wire), reqwest::multipart::Part::text($C(text)).mime_str($S(mime)).map_err(Error::Transport)?);
        }),
    }.expect("reqwest multipart part builds")
}

fn multipart_finish() -> CodeBlock {
    sigil_quote!(RustLang {
        req = req.multipart(multipart);
    })
    .expect("multipart finish builds")
}
