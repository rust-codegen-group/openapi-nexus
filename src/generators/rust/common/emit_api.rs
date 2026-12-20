//! API emission for IR operations (Rust APIs).
//!
//! Groups operations by tag, emits one `apis/<tag>.rs` per tag group. Each file
//! declares a `{Tag}Api` struct holding a `&runtime::Client` and exposes one
//! method per operation.
//!
//! Backend-specific method bodies are injected via a closure, keeping this module
//! agnostic to the HTTP library (reqwest, ureq, aioduct, etc.).

use std::collections::{BTreeMap, HashSet};

use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::messagepack::{
    HttpOperation, is_bodyless_status, is_messagepack_media_type,
};
use crate::generators::multipart::multipart_parts_for_request_body;
pub use crate::generators::multipart::{MultipartPart, MultipartValueEncoding};
use crate::generators::request_inputs::{RequestInputPlan, request_input_for_operation};
use crate::generators::response_headers::{
    ResponseHeaderPlan, ResponseHeaderValueKind, collect_response_headers,
    unique_response_header_accessor_names,
};
use crate::generators::response_names::{
    response_entry_name as response_variant_name, response_match_rank,
};
use crate::ir::types::{
    IrOperation, IrParameter, IrRequestBody, IrResponse, IrSchemaKind, IrSpec, IrTypeExpr,
    ParameterLocation,
};
use heck::{ToPascalCase, ToSnakeCase};
use sigil_stitch::code_block::{CodeBlock, CodeBlockBuilder};
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::{CodeLang, sigil_quote};
use sigil_stitch::spec::annotation_spec::AnnotationSpec;
use sigil_stitch::spec::field_spec::FieldSpec;
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::import_spec::ImportSpec;
use sigil_stitch::spec::modifiers::{DeclarationContext, TypeKind, Visibility};
use sigil_stitch::spec::parameter_spec::ParameterSpec;
use sigil_stitch::spec::type_spec::TypeSpec;
use sigil_stitch::type_name::TypeName;

use super::config::ExtraDeriveConfig;
use super::emit_models::{rust_type_str, rust_type_str_qualified};
use super::field_names::FieldNames;
use super::messagepack;
use super::transport::TransportPlan;

// ---------------------------------------------------------------------------
// Backend configuration
// ---------------------------------------------------------------------------

/// Captures the differences between Rust HTTP backends.
pub struct RustBackendConfig {
    /// Whether methods are async (reqwest, aioduct) or sync (ureq).
    pub is_async: bool,
    /// Module containing the native header-map type retained on generated responses.
    pub response_headers_module: &'static str,
    /// Native header-map type retained on generated responses.
    pub response_headers_name: &'static str,
    /// Extra generic parameters on the Api struct, e.g., `"R: aioduct::RuntimePoll"`.
    /// `None` for reqwest and ureq.
    pub struct_generics: Option<String>,
    /// Extra generic args for the client field type, e.g., `"<R>"`.
    /// `None` for reqwest and ureq.
    pub client_type_args: Option<String>,
}

/// How HTTP operations select request and response representations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HttpFormatMode {
    /// Standard JSON-first request selection; no MessagePack sibling methods.
    JsonOnly,
    /// Keep the JSON default method and emit a `<method>_msgpack` sibling when
    /// an operation also declares MessagePack.
    JsonAndMessagePack,
    /// Use only MessagePack for the primary request and all response payloads.
    MessagePackOnly,
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Generate every API file from the IR.
pub fn generate_api_files(
    ir: &IrSpec,
    header: &str,
    config: &RustBackendConfig,
    response_extra_derives: Option<&ExtraDeriveConfig>,
    request_inputs: &RequestInputPlan,
    body_emitter: &dyn Fn(&OpPlan<'_>) -> CodeBlock,
) -> Result<Vec<FileInfo>, crate::generators::GeneratorError> {
    generate_api_files_fallible(
        ir,
        header,
        config,
        response_extra_derives,
        request_inputs,
        None,
        &|plan, _, _| Ok(body_emitter(plan)),
    )
}

pub(crate) type MethodBodyEmitter<'a> =
    dyn Fn(&OpPlan<'_>, Option<&BodyBinding>) -> Result<CodeBlock, SigilStitchError> + 'a;

/// The configured HTTP policy also applies to methods without codec roots.
#[derive(Clone, Copy)]
pub(in crate::generators::rust) struct HttpDispatch<'a> {
    pub mode: HttpFormatMode,
    pub messagepack: Option<&'a HttpOperation<'a>>,
}

impl HttpDispatch<'_> {
    pub const JSON: Self = Self {
        mode: HttpFormatMode::JsonOnly,
        messagepack: None,
    };
}

pub(in crate::generators::rust) fn generate_api_files_fallible(
    ir: &IrSpec,
    header: &str,
    config: &RustBackendConfig,
    response_extra_derives: Option<&ExtraDeriveConfig>,
    request_inputs: &RequestInputPlan,
    transport: Option<&TransportPlan<'_>>,
    body_emitter: &impl Fn(
        &OpPlan<'_>,
        Option<&BodyBinding>,
        HttpDispatch<'_>,
    ) -> Result<CodeBlock, SigilStitchError>,
) -> Result<Vec<FileInfo>, crate::generators::GeneratorError> {
    let format_mode = transport.map_or(HttpFormatMode::JsonOnly, TransportPlan::http_format_mode);
    let by_tag = group_by_tag(&ir.operations);
    let mut files = Vec::with_capacity(by_tag.len());
    let mut mod_entries = Vec::new();

    for (tag, ops) in &by_tag {
        let stem = tag.to_snake_case();
        let filename = format!("{stem}.rs");
        mod_entries.push(stem);
        let tag_has_response_format = ops.iter().any(|op| {
            transport
                .and_then(|t| t.http_operation(op))
                .is_some_and(HttpOperation::has_response_format_choice)
        });
        let body = emit_api_file(
            tag,
            ops,
            ir,
            config,
            response_extra_derives,
            request_inputs,
            format_mode,
            tag_has_response_format,
            &|plan, body| {
                body_emitter(
                    plan,
                    body,
                    HttpDispatch {
                        mode: format_mode,
                        messagepack: transport.and_then(|t| t.http_operation(plan.op)),
                    },
                )
            },
        )
        .map_err(|error| {
            crate::generators::GeneratorError::emission(
                crate::generators::ArtifactKind::Api,
                format!("{tag} API"),
                error,
            )
        })?;
        let content = format!("{header}{body}");
        files.push(FileInfo::api(filename, content));
    }

    // mod.rs
    let mut mod_content = String::from(header);
    for entry in &mod_entries {
        mod_content.push_str(&format!("mod {entry};\npub use {entry}::*;\n"));
    }
    files.push(FileInfo::api("mod.rs".to_string(), mod_content));

    Ok(files)
}

// ---------------------------------------------------------------------------
// Grouping
// ---------------------------------------------------------------------------

fn group_by_tag(operations: &[IrOperation]) -> BTreeMap<String, Vec<&IrOperation>> {
    let mut out: BTreeMap<String, Vec<&IrOperation>> = BTreeMap::new();
    for op in operations {
        let tags: Vec<String> = if op.tags.is_empty() {
            vec!["default".to_string()]
        } else {
            op.tags.clone()
        };
        for tag in tags {
            out.entry(tag).or_default().push(op);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// File assembly
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn emit_api_file(
    tag: &str,
    ops: &[&IrOperation],
    ir: &IrSpec,
    config: &RustBackendConfig,
    response_extra_derives: Option<&ExtraDeriveConfig>,
    request_inputs: &RequestInputPlan,
    format_mode: HttpFormatMode,
    has_response_format: bool,
    body_emitter: &MethodBodyEmitter<'_>,
) -> Result<String, SigilStitchError> {
    let struct_name = format!("{}Api", tag.to_pascal_case());
    let mut plans: Vec<OpPlan> = ops
        .iter()
        .map(|op| plan_operation_with_format(op, ir, request_inputs, format_mode))
        .collect();
    let mut used_method_names: HashSet<String> =
        plans.iter().map(|plan| plan.method_name.clone()).collect();
    if has_response_format {
        for plan in &mut plans {
            if plan.method_name == "with_response_format" {
                plan.method_name = unique_name(&plan.method_name, &mut used_method_names);
            }
        }
    }

    let stem = tag.to_snake_case();
    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));

    // Use imports
    fsb = fsb.add_import(ImportSpec::named("crate::runtime::client", "Client"));
    fsb = fsb.add_import(ImportSpec::named("crate::runtime::error", "ApiError"));
    fsb = fsb.add_import(ImportSpec::named("crate::runtime::error", "Error"));

    // Struct generics (e.g., `<'a, R: aioduct::RuntimePoll>`)
    let (struct_gen, impl_gen, type_args, client_field_args) = match &config.struct_generics {
        Some(g) => {
            let client_args = config.client_type_args.as_deref().unwrap_or("");
            let param_names = g
                .split(',')
                .map(|param| param.split(':').next().unwrap_or(param).trim())
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!("<'a, {g}>"),
                format!("<'a, {g}>"),
                format!("<'a, {param_names}>"),
                client_args.to_string(),
            )
        }
        None => (
            "<'a>".to_string(),
            "<'a>".to_string(),
            "<'a>".to_string(),
            String::new(),
        ),
    };

    // Build struct + impl as a CodeBlock (lifetimes/generics don't fit TypeSpec)
    let mut body = CodeBlock::builder();

    // Struct declaration via sigil_quote
    let doc_struct = format!("/// API operations under the \"{tag}\" tag.");
    let generics = struct_gen.as_str();
    let client_type_suffix = client_field_args.as_str();
    let client_field = format!("client: &'a Client{client_type_suffix},");
    body.add_code(sigil_quote!(Rust {
        $L(doc_struct)
        pub struct $N(struct_name.as_str())$L(generics) {
            $L(client_field)
            $if(has_response_format) {
                response_format: Option<crate::messagepack::ResponseFormat>,
            }
        }
    })?);
    body.add_line();

    // Impl block (kept open for method injection)
    let impl_header = format!("impl{impl_gen} {struct_name}{type_args}");
    body.add(&impl_header, ());
    body.begin_control_flow("", ());

    // Constructor via sigil_quote
    let doc_ctor = format!("/// Create a new `{struct_name}` bound to the given client.");
    body.add_code(sigil_quote!(Rust {
        $L(doc_ctor)
        pub fn $L("new(client: &'a Client@{client_type_suffix}) -> Self") {
            Self {
                client,
                $if(has_response_format) {
                    response_format: None,
                }
            }
        }
    })?);
    if has_response_format {
        body.add_line();
        let with_response_format = FunSpec::builder("with_response_format")
            .doc(
                "Request a preferred response format when an endpoint offers both JSON and MessagePack.",
            )
            .visibility(Visibility::Public)
            .add_param(ParameterSpec::of("mut self", TypeName::primitive("")))
            .add_param(ParameterSpec::of(
                "format",
                TypeName::qualified("crate::messagepack", "ResponseFormat"),
            ))
            .returns(vec![TypeName::primitive("Self")])
            .body(sigil_quote!(Rust {
                self.response_format = Some(format);
                self
            })?)
            .build()?;
        body.add_code(with_response_format.emit(&Rust::new(), DeclarationContext::Member)?);
    }

    // Methods
    for plan in &plans {
        body.add_line();
        let primary_override = if format_mode == HttpFormatMode::MessagePackOnly {
            messagepack_request_body_only(plan, ir)
        } else {
            None
        };
        body.add_code(emit_operation(
            plan,
            primary_override.as_ref(),
            config,
            ir,
            request_inputs,
            body_emitter,
        )?);
        if format_mode == HttpFormatMode::JsonAndMessagePack
            && let Some(alternative) =
                messagepack_request_alternative(plan, ir, &mut used_method_names)
        {
            body.add_line();
            body.add_code(emit_operation(
                plan,
                Some(&alternative),
                config,
                ir,
                request_inputs,
                body_emitter,
            )?);
        }
    }

    body.end_control_flow(); // close impl

    fsb = fsb.add_code(body.build()?);

    // Response structs -- add as TypeSpec members
    for plan in &plans {
        let response_headers_type =
            TypeName::qualified(config.response_headers_module, config.response_headers_name);
        let response_struct =
            emit_response_struct(plan, &response_headers_type, response_extra_derives).map_err(
                |error| {
                    with_rust_emission_context(
                        format!("Rust response struct {}", plan.response_type),
                        error,
                    )
                },
            )?;
        fsb = fsb.add_type(response_struct);
        let error_enum = emit_error_enum(plan, &response_headers_type).map_err(|error| {
            with_rust_emission_context(format!("Rust error enum {}", plan.error_type), error)
        })?;
        fsb = fsb.add_code(error_enum);
    }

    let file = fsb.build()?;
    file.render(100)
}

fn with_rust_emission_context(
    context: impl Into<String>,
    source: SigilStitchError,
) -> SigilStitchError {
    SigilStitchError::Render {
        context: context.into(),
        message: source.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Operation planning (public for backend use)
// ---------------------------------------------------------------------------

pub struct OpPlan<'a> {
    pub op: &'a IrOperation,
    pub method_name: String,
    pub response_type: String,
    pub error_type: String,
    pub path_params: Vec<ParamBinding<'a>>,
    pub query_params: Vec<ParamBinding<'a>>,
    pub header_params: Vec<ParamBinding<'a>>,
    pub body: Option<BodyBinding>,
    pub typed_responses: Vec<TypedResponse>,
    pub error_responses: Vec<ErrorResponse>,
    pub success_headers: Vec<ResponseHeaderPlan>,
    pub error_headers: Vec<ResponseHeaderPlan>,
}

/// Overrides for emitting a sibling method (e.g. `<method>_msgpack`) without
/// cloning the full `OpPlan`.
struct OpSibling {
    method_name: String,
    doc_note: String,
    body: BodyBinding,
}

pub struct ParamBinding<'a> {
    pub param: &'a IrParameter,
    pub var_name: String,
    pub rust_type: String,
    pub is_optional: bool,
}

pub struct BodyBinding {
    pub var_name: String,
    pub rust_type: String,
    pub media_type: String,
    pub required: bool,
    pub encoding: BodyEncoding,
    pub multipart_supported: bool,
    pub multipart_parts: Vec<MultipartPart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyEncoding {
    Json,
    FormUrlEncoded,
    Multipart,
    Xml,
    TextPlain,
    OctetStream,
    Other(String),
}

pub struct TypedResponse {
    pub status: String,
    pub field_name: String,
    pub rust_type: String,
    pub decoding: ResponseDecoding,
}

pub struct ErrorResponse {
    pub status: String,
    pub variant_name: String,
    pub rust_type: TypeName,
    pub decoding: Option<ResponseDecoding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseDecoding {
    Json,
    Xml,
    TextPlain,
    OctetStream,
    Other(String),
}

pub fn plan_operation<'a>(
    op: &'a IrOperation,
    ir: &'a IrSpec,
    request_inputs: &RequestInputPlan,
) -> OpPlan<'a> {
    plan_operation_with_format(op, ir, request_inputs, HttpFormatMode::JsonOnly)
}

fn plan_operation_with_format<'a>(
    op: &'a IrOperation,
    ir: &'a IrSpec,
    request_inputs: &RequestInputPlan,
    format_mode: HttpFormatMode,
) -> OpPlan<'a> {
    let op_id = sanitize_operation_id(&op.operation_id, &op.method, &op.path);
    let method_name = op_id.to_snake_case();
    let response_type = format!("{}Response", op_id.to_pascal_case());
    let error_type = format!("{}Error", op_id.to_pascal_case());

    let mut used_names: HashSet<String> = HashSet::new();
    used_names.insert("self".to_string());

    let mut path_params = Vec::new();
    let mut query_params = Vec::new();
    let mut header_params = Vec::new();
    for p in &op.parameters {
        let var_name = unique_name(&p.name.to_snake_case(), &mut used_names);
        let (rust_type, is_optional) = param_rust_type(p, ir);
        let binding = ParamBinding {
            param: p,
            var_name,
            rust_type,
            is_optional,
        };
        match p.location {
            ParameterLocation::Path => path_params.push(binding),
            ParameterLocation::Query => query_params.push(binding),
            ParameterLocation::Header => header_params.push(binding),
            ParameterLocation::Cookie => header_params.push(binding),
        }
    }

    let body = op
        .request_body
        .as_ref()
        .and_then(|b| plan_body(op, b, &mut used_names, ir, request_inputs));

    let mut typed_responses: Vec<TypedResponse> = op
        .responses
        .iter()
        .filter(|r| is_success_status(&r.status))
        .filter_map(|r| plan_response_with_format(r, ir, format_mode))
        .collect();
    typed_responses.sort_by_key(|r| response_match_rank(&r.status));
    let error_responses = op
        .responses
        .iter()
        .filter(|r| !is_success_status(&r.status))
        .map(|r| plan_error_response_with_format(r, ir, format_mode))
        .collect();
    let success_headers = collect_response_headers(
        op.responses
            .iter()
            .filter(|response| is_success_status(&response.status)),
        ir,
    );
    let error_headers = collect_response_headers(
        op.responses
            .iter()
            .filter(|response| !is_success_status(&response.status)),
        ir,
    );

    OpPlan {
        op,
        method_name,
        response_type,
        error_type,
        path_params,
        query_params,
        header_params,
        body,
        typed_responses,
        error_responses,
        success_headers,
        error_headers,
    }
}

pub fn plan_body(
    op: &IrOperation,
    b: &IrRequestBody,
    used_names: &mut HashSet<String>,
    ir: &IrSpec,
    request_inputs: &RequestInputPlan,
) -> Option<BodyBinding> {
    let (media_type, t) = pick_body_content(b)?;
    let encoding = body_encoding(&media_type);
    let rust_type = match encoding {
        BodyEncoding::OctetStream => "Vec<u8>".to_string(),
        BodyEncoding::TextPlain => "String".to_string(),
        BodyEncoding::Multipart => request_input_for_operation(request_inputs, op, &media_type)
            .map(|input| format!("crate::models::{}", input.name.to_pascal_case()))
            .unwrap_or_else(|| rust_type_str_qualified(&t, ir)),
        _ => rust_type_str_qualified(&t, ir),
    };
    let multipart_parts = if encoding == BodyEncoding::Multipart {
        multipart_parts_for_request_body(b, &media_type, ir).unwrap_or_default()
    } else {
        Vec::new()
    };
    let multipart_supported = encoding != BodyEncoding::Multipart
        || multipart_parts_for_request_body(b, &media_type, ir).is_some();
    let var_name = unique_name("body", used_names);
    Some(BodyBinding {
        var_name,
        rust_type,
        media_type,
        required: b.required,
        encoding,
        multipart_supported,
        multipart_parts,
    })
}

pub fn plan_response(r: &IrResponse, ir: &IrSpec) -> Option<TypedResponse> {
    plan_response_with_format(r, ir, HttpFormatMode::JsonOnly)
}

fn plan_response_with_format(
    r: &IrResponse,
    ir: &IrSpec,
    mode: HttpFormatMode,
) -> Option<TypedResponse> {
    let (media_type, t) = pick_response_content(r, mode)?;
    let decoding = response_decoding(media_type);
    let rust_type = match decoding {
        ResponseDecoding::OctetStream => "Vec<u8>".to_string(),
        ResponseDecoding::TextPlain => "String".to_string(),
        _ => rust_type_str_qualified(t, ir),
    };
    Some(TypedResponse {
        status: r.status.clone(),
        field_name: response_field_name(&r.status),
        rust_type,
        decoding,
    })
}

pub fn plan_error_response(r: &IrResponse, ir: &IrSpec) -> ErrorResponse {
    plan_error_response_with_format(r, ir, HttpFormatMode::JsonOnly)
}

fn plan_error_response_with_format(
    r: &IrResponse,
    ir: &IrSpec,
    mode: HttpFormatMode,
) -> ErrorResponse {
    let (rust_type, decoding) = match pick_response_content(r, mode) {
        Some((media_type, t)) => {
            let decoding = response_decoding(media_type);
            let rust_type = match decoding {
                ResponseDecoding::OctetStream => TypeName::array(TypeName::primitive("u8")),
                ResponseDecoding::TextPlain => TypeName::primitive("String"),
                _ => rust_type_name_qualified(t, ir),
            };
            (rust_type, Some(decoding))
        }
        None => (TypeName::primitive("()"), None),
    };
    ErrorResponse {
        status: r.status.clone(),
        variant_name: response_variant_name(&r.status),
        rust_type,
        decoding,
    }
}

/// Replace the primary request body with its MessagePack representation when
/// `[http].formats` selects MessagePack without JSON.
fn messagepack_request_body_only(plan: &OpPlan<'_>, ir: &IrSpec) -> Option<OpSibling> {
    let default = plan.body.as_ref()?;
    if is_messagepack_media_type(&default.media_type) {
        return None;
    }
    let request = plan.op.request_body.as_ref()?;
    let (media_type, ty) = request
        .content
        .iter()
        .find(|(media_type, _)| is_messagepack_media_type(media_type))?;
    let body = BodyBinding {
        var_name: default.var_name.clone(),
        rust_type: rust_type_str_qualified(ty, ir),
        media_type: media_type.clone(),
        required: request.required,
        encoding: BodyEncoding::Other(media_type.clone()),
        multipart_supported: true,
        multipart_parts: Vec::new(),
    };
    Some(OpSibling {
        method_name: plan.method_name.clone(),
        doc_note: String::new(),
        body,
    })
}

/// A sibling of `plan` that sends the operation's MessagePack request
/// representation, when the default request body uses another one.
fn messagepack_request_alternative(
    plan: &OpPlan<'_>,
    ir: &IrSpec,
    used_method_names: &mut HashSet<String>,
) -> Option<OpSibling> {
    let default = plan.body.as_ref()?;
    let body = messagepack_request_body_only(plan, ir)?.body;
    let method_name = unique_name(&format!("{}_msgpack", plan.method_name), used_method_names);
    let doc_note = format!(
        "Sends the request body as `{}`; `{}` sends `{}`.",
        body.media_type, plan.method_name, default.media_type
    );
    Some(OpSibling {
        method_name,
        doc_note,
        body,
    })
}

fn rust_type_name_qualified(expr: &IrTypeExpr, ir: &IrSpec) -> TypeName {
    rust_type_name(expr, ir, true)
}

fn rust_type_name(expr: &IrTypeExpr, ir: &IrSpec, qualify_named: bool) -> TypeName {
    match expr.representation() {
        IrTypeExpr::Named(name) => {
            if qualify_named
                && let Some(schema) = ir.schemas.get(name)
                && let IrSchemaKind::Alias(inner) = &schema.kind
                && !matches!(inner, IrTypeExpr::Named(_))
                && name.to_pascal_case() == rust_type_str(inner)
            {
                return rust_type_name(inner, ir, false);
            }
            if qualify_named {
                TypeName::qualified("crate::models", &name.to_pascal_case())
            } else {
                TypeName::primitive(&name.to_pascal_case())
            }
        }
        IrTypeExpr::Array(inner) => TypeName::array(rust_type_name(inner, ir, qualify_named)),
        IrTypeExpr::Map(_) => {
            // sigil-stitch 0.7.3 may soft-wrap long generic applications; this
            // fully-qualified raw fragment preserves the existing Rust output.
            TypeName::raw(&rust_type_str_qualified(expr, ir))
        }
        IrTypeExpr::Nullable(inner) => TypeName::optional(rust_type_name(inner, ir, qualify_named)),
        other => TypeName::primitive(&rust_type_str(other)),
    }
}

pub fn is_success_status(status: &str) -> bool {
    status
        .parse::<u16>()
        .is_ok_and(|code| (200..300).contains(&code))
        || status.eq_ignore_ascii_case("2XX")
}

pub fn param_rust_type(p: &IrParameter, ir: &IrSpec) -> (String, bool) {
    let base = rust_type_str_qualified(&p.type_expr, ir);
    if p.required {
        (base, false)
    } else if matches!(p.type_expr.representation(), IrTypeExpr::Nullable(_)) {
        // Already wrapped in Option by rust_type_str_qualified → avoid double-wrapping
        (base, true)
    } else {
        (format!("Option<{base}>"), true)
    }
}

pub fn unique_name(desired: &str, used: &mut HashSet<String>) -> String {
    if used.insert(desired.to_string()) {
        return desired.to_string();
    }
    for i in 2..=u32::MAX {
        let candidate = format!("{desired}_{i}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("name collision space exhausted")
}

// ---------------------------------------------------------------------------
// Per-operation emission
// ---------------------------------------------------------------------------

fn emit_operation(
    plan: &OpPlan<'_>,
    sibling: Option<&OpSibling>,
    config: &RustBackendConfig,
    ir: &IrSpec,
    request_inputs: &RequestInputPlan,
    body_emitter: &MethodBodyEmitter<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    use crate::generators::type_application;

    let OpPlan {
        op,
        response_type,
        error_type,
        ..
    } = plan;
    let method_name = sibling.map_or(plan.method_name.as_str(), |alt| alt.method_name.as_str());
    let active_body = sibling.map(|alt| &alt.body).or(plan.body.as_ref());

    let mut b = CodeBlock::builder();

    // Doc comment
    if let Some(summary) = &op.summary {
        for line in summary.lines() {
            if line.is_empty() {
                b.add("///\n", ());
            } else {
                b.add(&format!("/// {line}\n"), ());
            }
        }
    } else {
        b.add(
            &format!("/// {} {}\n", op.method.to_uppercase(), op.path),
            (),
        );
    }
    if let Some(desc) = &op.description {
        b.add("///\n", ());
        for line in desc.lines() {
            if line.is_empty() {
                b.add("///\n", ());
            } else {
                b.add(&format!("/// {line}\n"), ());
            }
        }
    }
    if let Some(alt) = sibling
        && !alt.doc_note.is_empty()
    {
        // sigil_quote! has no `$doc` directive for Rust `///` lines outside FunSpec;
        // delegate rendering to sigil-stitch's `Rust::render_doc_comment`.
        let doc = Rust::new().render_doc_comment(&["", alt.doc_note.as_str()]);
        b.add_code(CodeBlock::of(&doc, ())?);
        b.add_line();
    }

    let mut params = Vec::new();
    for binding in plan
        .path_params
        .iter()
        .chain(&plan.query_params)
        .chain(&plan.header_params)
    {
        params.push(ParameterSpec::of(
            &binding.var_name,
            operation_parameter_type(binding, ir),
        ));
    }
    if let Some(body) = active_body {
        let ty = TypeName::reference(operation_body_type(op, body, ir, request_inputs));
        let ty = if body.required {
            ty
        } else {
            TypeName::optional(ty)
        };
        params.push(ParameterSpec::of(&body.var_name, ty));
    }
    let returns = type_application(
        TypeName::primitive("Result"),
        vec![
            TypeName::primitive(response_type),
            TypeName::primitive(error_type),
        ],
    );
    let method_body = body_emitter(plan, sibling.map(|alt| &alt.body))?;

    // Rust FunSpec lays out a tupled parameter list and cannot force one parameter
    // per line with a trailing comma. Quote the method with explicit delimiter
    // tokens so sigil_quote leaves the existing parameter line layout intact.
    b.add_code(
        sigil_quote!(Rust {
            pub $if(config.is_async) { async fn } $else { fn } $N(method_name)$L("(")
            $>
            &self,
            $for(param in params) { $N(param.name()): $T(param.param_type().clone()), }
            $<
            $L(")") -> $T(returns) {
                $C(method_body)
            }
        })
        .map_err(|error| {
            with_rust_emission_context(format!("Rust operation {method_name}"), error)
        })?,
    );
    b.build()
}

fn operation_parameter_type(binding: &ParamBinding<'_>, ir: &IrSpec) -> TypeName {
    let mut ty = operation_input_type(&binding.param.type_expr, ir);
    if binding.is_optional && !matches!(ty, TypeName::Optional(_)) {
        ty = TypeName::optional(ty);
    }
    if is_copy_type(&binding.rust_type) {
        // This includes optional scalar values such as Option<i64>.
        return ty;
    }
    match ty {
        TypeName::Primitive(ref name) if name == "String" => {
            TypeName::reference(TypeName::primitive("str"))
        }
        TypeName::Array(inner) => TypeName::slice(*inner),
        ty => TypeName::reference(ty),
    }
}

fn operation_body_type(
    op: &IrOperation,
    body: &BodyBinding,
    ir: &IrSpec,
    request_inputs: &RequestInputPlan,
) -> TypeName {
    match body.encoding {
        BodyEncoding::OctetStream => TypeName::array(TypeName::primitive("u8")),
        BodyEncoding::TextPlain => TypeName::primitive("String"),
        _ => {
            if body.encoding == BodyEncoding::Multipart
                && let Some(input) =
                    request_input_for_operation(request_inputs, op, &body.media_type)
            {
                return TypeName::qualified("crate::models", &input.name.to_pascal_case());
            }
            let expr = &op
                .request_body
                .as_ref()
                .expect("planned request body")
                .content[&body.media_type];
            operation_input_type(expr, ir)
        }
    }
}

fn operation_input_type(expr: &IrTypeExpr, ir: &IrSpec) -> TypeName {
    use crate::generators::type_application;
    use crate::ir::types::IrPrimitive;

    match expr.representation() {
        IrTypeExpr::Named(name) => {
            // Keep aliases named like their primitive representation (e.g. String)
            // referring to the primitive, since the model module omits those aliases.
            let name_pascal = name.to_pascal_case();
            if rust_type_str_qualified(expr, ir) == name_pascal {
                TypeName::primitive(&name_pascal)
            } else {
                TypeName::qualified("crate::models", &name_pascal)
            }
        }
        IrTypeExpr::Array(inner) => TypeName::array(operation_input_type(inner, ir)),
        IrTypeExpr::Map(inner) => type_application(
            TypeName::qualified("std::collections", "HashMap"),
            vec![
                TypeName::primitive("String"),
                operation_input_type(inner, ir),
            ],
        ),
        IrTypeExpr::Nullable(inner) => TypeName::optional(operation_input_type(inner, ir)),
        IrTypeExpr::Primitive(IrPrimitive::Binary) => TypeName::array(TypeName::primitive("u8")),
        IrTypeExpr::Any | IrTypeExpr::Union(_) => TypeName::qualified("serde_json", "Value"),
        other => TypeName::primitive(&rust_type_str(other)),
    }
}

pub fn emit_response_struct(
    plan: &OpPlan<'_>,
    response_headers_type: &TypeName,
    extra: Option<&ExtraDeriveConfig>,
) -> Result<TypeSpec, SigilStitchError> {
    let mut tb = TypeSpec::builder(&plan.response_type, TypeKind::Struct);
    tb = tb.visibility(Visibility::Public);
    tb = tb.doc(&format!("Response from `{}`.", plan.method_name));

    let mut ann = AnnotationSpec::new("derive").args(["Debug"]);
    if let Some(cfg) = extra {
        ann = ann.args(cfg.derives.iter().map(|s| s.as_str()));
    }
    tb = tb.annotate(ann);

    // status_code field
    {
        let fb = FieldSpec::builder("status_code", TypeName::primitive("u16"));
        let fb = fb.visibility(Visibility::Public);
        tb = tb.add_field(fb.build()?);
    }

    // native response headers
    {
        let fb = FieldSpec::builder("headers", response_headers_type.clone());
        let fb = fb.visibility(Visibility::Public);
        tb = tb.add_field(fb.build()?);
    }

    // typed response fields
    let mut seen: HashSet<String> = HashSet::new();
    for tr in &plan.typed_responses {
        if !seen.insert(tr.field_name.clone()) {
            continue;
        }
        let fb = FieldSpec::builder(
            &tr.field_name,
            TypeName::raw(&format!("Option<{}>", tr.rust_type)),
        );
        let fb = fb.visibility(Visibility::Public);
        tb = tb.add_field(fb.build()?);
    }

    let method_names = rust_header_accessor_names(&plan.success_headers);
    for (header, method_name) in plan.success_headers.iter().zip(method_names) {
        tb = tb.add_method(build_rust_header_accessor(
            header,
            &method_name,
            "self.headers",
        )?);
    }

    tb.build()
}

pub fn emit_error_enum(
    plan: &OpPlan<'_>,
    response_headers_type: &TypeName,
) -> Result<CodeBlock, SigilStitchError> {
    let mut variants: Vec<(String, TypeName)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for er in &plan.error_responses {
        let variant = unique_variant_name(&er.variant_name, &mut seen);
        variants.push((variant, er.rust_type.clone()));
    }
    let unexpected_variant = unique_variant_name("Unexpected", &mut seen);
    let transport_variant = unique_variant_name("Transport", &mut seen);

    let mut cb = CodeBlock::builder();
    // sigil-stitch has no doc-comment interpolation; keep the delimiters bounded and splice only the identifier.
    cb.add_code(sigil_quote!(RustLang {
        $L("/// Error from `")$N(plan.method_name.as_str())$L("`.")
        $attr("derive(Debug)")
        pub enum $N(plan.error_type.as_str()) {
            $for((variant, rust_type) in &variants) {
                $N(variant.as_str())($T(rust_api_error_type(rust_type))),
            }
            $N(unexpected_variant.as_str())($T(rust_api_error_type(
                &TypeName::array(TypeName::primitive("u8"))
            ))),
            $N(transport_variant.as_str())($T(rust_runtime_error_type())),
        }
    })?);
    cb.add_line();
    cb.add_code(sigil_quote!(RustLang {
        impl From<$T(rust_runtime_error_type())> for $N(plan.error_type.as_str()) {
            fn from(error: $T(rust_runtime_error_type())) -> Self {
                Self::$N(transport_variant.as_str())(error)
            }
        }
    })?);
    cb.add_line();

    let operation_id = if plan.op.operation_id.is_empty() {
        plan.method_name.as_str()
    } else {
        plan.op.operation_id.as_str()
    };
    cb.add_code(emit_api_call_error_conversion(
        &plan.error_type,
        operation_id,
        &variants,
        &unexpected_variant,
        &transport_variant,
    )?);
    cb.add_line();

    cb.add_code(emit_rust_error_header_impl(
        plan,
        response_headers_type,
        &variants,
        &unexpected_variant,
        &transport_variant,
    )?);

    cb.add_code(sigil_quote!(RustLang {
        impl std::fmt::Display for $N(plan.error_type.as_str()) {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    $for((variant, _) in &variants) {
                        Self::$N(variant.as_str())(err) => write!(f, "HTTP error {}", err.status_code()),
                    }
                    Self::$N(unexpected_variant.as_str())(err) => write!(f, "unexpected HTTP error {}", err.status_code()),
                    Self::$N(transport_variant.as_str())(err) => std::fmt::Display::fmt(err, f),
                }
            }
        }
    })?);
    cb.add_line();
    cb.add_code(sigil_quote!(RustLang {
        impl std::error::Error for $N(plan.error_type.as_str()) {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                match self {
                    Self::$N(transport_variant.as_str())(err) => Some(err),
                    _ => None,
                }
            }
        }
    })?);

    cb.build()
}

fn rust_runtime_error_type() -> TypeName {
    TypeName::importable("crate::runtime::error", "Error")
}

fn rust_api_error_type(rust_type: &TypeName) -> TypeName {
    crate::generators::type_application(
        TypeName::importable("crate::runtime::error", "ApiError"),
        vec![rust_type.clone()],
    )
}

fn emit_api_call_error_conversion(
    operation_error_type: &str,
    operation_id: &str,
    variants: &[(String, TypeName)],
    unexpected_variant: &str,
    transport_variant: &str,
) -> Result<CodeBlock, SigilStitchError> {
    let operation_error_type = TypeName::primitive(operation_error_type);
    let api_call_error_type = TypeName::importable("crate::runtime::error", "ApiCallError");

    sigil_quote!(RustLang {
        impl From<$T(operation_error_type.clone())> for $T(api_call_error_type) {
            fn from(error: $T(operation_error_type.clone())) -> Self {
                match error {
                    $for((variant, _) in variants) {
                        $T(operation_error_type.clone())::$N(variant.as_str())(error) => Self::from_api_error($S(operation_id), error),
                    }
                    $T(operation_error_type.clone())::$N(unexpected_variant)(error) => Self::from_api_error($S(operation_id), error),
                    $T(operation_error_type)::$N(transport_variant)(error) => Self::from_runtime_error($S(operation_id), error),
                }
            }
        }
    })
}

fn emit_rust_error_header_impl(
    plan: &OpPlan<'_>,
    response_headers_type: &TypeName,
    variants: &[(String, TypeName)],
    unexpected_variant: &str,
    transport_variant: &str,
) -> Result<CodeBlock, SigilStitchError> {
    if plan.error_headers.is_empty() {
        return sigil_quote!(RustLang {});
    }

    let response_headers_body = sigil_quote!(RustLang {
        match self {
            $for((variant, _) in variants) {
                Self::$N(variant.as_str())(err) => Some(err.headers()),
            }
            Self::$N(unexpected_variant)(err) => Some(err.headers()),
            Self::$N(transport_variant)(_) => None,
        }
    })?;
    let response_headers = FunSpec::builder("response_headers")
        .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
        .returns(vec![TypeName::optional(TypeName::reference(
            response_headers_type.clone(),
        ))])
        .body(response_headers_body)
        .build()?;

    let lang = Rust::new();
    let response_headers = response_headers.emit(&lang, DeclarationContext::Member)?;
    let method_names = rust_header_accessor_names(&plan.error_headers);
    let header_accessors = plan
        .error_headers
        .iter()
        .zip(method_names)
        .map(|(header, method_name)| {
            build_rust_header_accessor(header, &method_name, "self.response_headers()?")?
                .emit(&lang, DeclarationContext::Member)
        })
        .collect::<Result<Vec<_>, _>>()?;
    sigil_quote!(RustLang {
        impl $N(plan.error_type.as_str()) {
            $L(response_headers)
            $for(accessor in &header_accessors) {
                $L((*accessor).clone())
            }
        }
    })
}

fn build_rust_header_accessor(
    header: &ResponseHeaderPlan,
    method_name: &str,
    headers_expr: &str,
) -> Result<FunSpec, SigilStitchError> {
    FunSpec::builder(method_name)
        .visibility(Visibility::Public)
        .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
        .returns(vec![rust_header_return_type(header.value_kind)])
        .body(rust_header_accessor_body(header, headers_expr)?)
        .build()
}

fn rust_header_accessor_body(
    header: &ResponseHeaderPlan,
    headers_expr: &str,
) -> Result<CodeBlock, SigilStitchError> {
    let wire_name = header.wire_name.as_str();
    match header.value_kind {
        ResponseHeaderValueKind::String => sigil_quote!(RustLang {
            $L(headers_expr).get($S(wire_name))?.to_str().ok()
        }),
        ResponseHeaderValueKind::Integer | ResponseHeaderValueKind::Boolean => {
            sigil_quote!(RustLang {
                $L(headers_expr).get($S(wire_name))?.to_str().ok()?.parse().ok()
            })
        }
        ResponseHeaderValueKind::Number => sigil_quote!(RustLang {
            $L(headers_expr).get($S(wire_name))?.to_str().ok()?.parse().ok().filter(|value: &f64| value.is_finite())
        }),
    }
}

fn rust_header_return_type(kind: ResponseHeaderValueKind) -> TypeName {
    let inner = match kind {
        ResponseHeaderValueKind::String => TypeName::reference(TypeName::primitive("str")),
        ResponseHeaderValueKind::Integer => TypeName::primitive("i64"),
        ResponseHeaderValueKind::Number => TypeName::primitive("f64"),
        ResponseHeaderValueKind::Boolean => TypeName::primitive("bool"),
    };
    TypeName::optional(inner)
}

fn rust_header_accessor_names(headers: &[ResponseHeaderPlan]) -> Vec<String> {
    unique_response_header_accessor_names(headers, |wire_name| {
        let mut base = wire_name.to_snake_case();
        if base.is_empty() || base.starts_with(|character: char| character.is_ascii_digit()) {
            base = format!("header_{base}");
        }
        format!("{base}_header")
    })
}

fn unique_variant_name(desired: &str, used: &mut HashSet<String>) -> String {
    if used.insert(desired.to_string()) {
        return desired.to_string();
    }
    for i in 2..=u32::MAX {
        let candidate = format!("{desired}{i}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("variant collision space exhausted")
}

// ---------------------------------------------------------------------------
// Helpers (public for backend use)
// ---------------------------------------------------------------------------

pub fn sanitize_operation_id(id: &str, method: &str, path: &str) -> String {
    if !id.is_empty() {
        return id.to_string();
    }
    format!(
        "{}_{}",
        method,
        path.replace('/', "_").replace(['{', '}'], "")
    )
}

pub fn response_field_name(status: &str) -> String {
    match status {
        "200" => "data".to_string(),
        "201" => "created".to_string(),
        "204" => "no_content".to_string(),
        "default" => "error_body".to_string(),
        s if s.ends_with("XX") => {
            let prefix = &s[..s.len() - 2];
            format!("status_{prefix}xx")
        }
        s => format!("status_{s}"),
    }
}

pub fn pick_body_type(b: &IrRequestBody) -> Option<IrTypeExpr> {
    pick_body_content(b).map(|(_, t)| t)
}

pub fn pick_response_type(r: &IrResponse) -> Option<IrTypeExpr> {
    pick_response_content(r, HttpFormatMode::JsonOnly).map(|(_, t)| t.clone())
}

fn pick_body_content(b: &IrRequestBody) -> Option<(String, IrTypeExpr)> {
    pick_media_type(&b.content, |media_type| {
        media_type_base(media_type) == "application/json"
    })
    .or_else(|| pick_media_type(&b.content, is_json_media_type))
    .or_else(|| {
        pick_media_type(&b.content, |media_type| {
            media_type_base(media_type) == "multipart/form-data"
        })
    })
    .or_else(|| {
        pick_media_type(&b.content, |media_type| {
            media_type_base(media_type) == "application/x-www-form-urlencoded"
        })
    })
    .or_else(|| pick_media_type(&b.content, is_xml_media_type))
    .or_else(|| {
        pick_media_type(&b.content, |media_type| {
            media_type_base(media_type) == "text/plain"
        })
    })
    .or_else(|| {
        pick_media_type(&b.content, |media_type| {
            media_type_base(media_type) == "application/octet-stream"
        })
    })
    .or_else(|| pick_first_content(&b.content))
}

fn pick_response_content(r: &IrResponse, mode: HttpFormatMode) -> Option<(&str, &IrTypeExpr)> {
    if mode != HttpFormatMode::JsonOnly && is_bodyless_status(&r.status) {
        return None;
    }
    let pick = |predicate: fn(&str) -> bool| r.content.iter().find(|(media, _)| predicate(media));
    if mode == HttpFormatMode::MessagePackOnly {
        return pick(is_messagepack_media_type).map(|(media, ty)| (media.as_str(), ty));
    }
    pick(|media_type| media_type_base(media_type) == "application/json")
        .or_else(|| pick(is_json_media_type))
        .or_else(|| pick(|media_type| media_type_base(media_type) == "application/octet-stream"))
        .or_else(|| pick(|media_type| media_type_base(media_type) == "text/plain"))
        .or_else(|| pick(is_xml_media_type))
        .or_else(|| r.content.first())
        .map(|(media, ty)| (media.as_str(), ty))
}

fn pick_media_type(
    content: &indexmap::IndexMap<String, IrTypeExpr>,
    predicate: impl Fn(&str) -> bool,
) -> Option<(String, IrTypeExpr)> {
    content
        .iter()
        .find(|(media_type, _)| predicate(media_type))
        .map(|(media_type, t)| (media_type.clone(), t.clone()))
}

fn pick_first_content(
    content: &indexmap::IndexMap<String, IrTypeExpr>,
) -> Option<(String, IrTypeExpr)> {
    content
        .iter()
        .next()
        .map(|(media_type, t)| (media_type.clone(), t.clone()))
}

fn body_encoding(media_type: &str) -> BodyEncoding {
    let base = media_type_base(media_type);
    match base.as_str() {
        "application/json" => BodyEncoding::Json,
        "application/x-www-form-urlencoded" => BodyEncoding::FormUrlEncoded,
        "multipart/form-data" => BodyEncoding::Multipart,
        "application/xml" | "text/xml" => BodyEncoding::Xml,
        "text/plain" => BodyEncoding::TextPlain,
        "application/octet-stream" => BodyEncoding::OctetStream,
        _ if is_json_media_type(media_type) => BodyEncoding::Json,
        _ if is_xml_media_type(media_type) => BodyEncoding::Xml,
        _ => BodyEncoding::Other(media_type.to_string()),
    }
}

fn response_decoding(media_type: &str) -> ResponseDecoding {
    let base = media_type_base(media_type);
    match base.as_str() {
        "application/json" => ResponseDecoding::Json,
        "application/xml" | "text/xml" => ResponseDecoding::Xml,
        "text/plain" => ResponseDecoding::TextPlain,
        "application/octet-stream" => ResponseDecoding::OctetStream,
        _ if is_json_media_type(media_type) => ResponseDecoding::Json,
        _ if is_xml_media_type(media_type) => ResponseDecoding::Xml,
        _ => ResponseDecoding::Other(media_type.to_string()),
    }
}

fn media_type_base(media_type: &str) -> String {
    media_type
        .split(';')
        .next()
        .unwrap_or(media_type)
        .trim()
        .to_ascii_lowercase()
}

fn is_json_media_type(media_type: &str) -> bool {
    let base = media_type_base(media_type);
    base == "application/json" || base.ends_with("+json")
}

fn is_xml_media_type(media_type: &str) -> bool {
    let base = media_type_base(media_type);
    base == "application/xml" || base == "text/xml" || base.ends_with("+xml")
}

/// Render an isolated field for callers of the single-part helpers. For records
/// with name collisions, use [`emit_multipart_parts`] with the complete part list.
pub fn rust_field_name(wire_name: &str) -> String {
    Rust::new().escape_field_name(&FieldNames::default().allocate(wire_name))
}

pub fn rust_string_literal(value: &str) -> String {
    format!("{value:?}")
}

// Keep the existing string helpers available to third-party backends. Built-in
// transports use emit_multipart_parts so field names are scoped to the record.
pub fn text_field_expr(base: &str, part: &MultipartPart) -> String {
    let field_name = rust_field_name(&part.wire_name);
    match part.value_encoding {
        MultipartValueEncoding::Text => format!("{base}.{field_name}.to_string()"),
        MultipartValueEncoding::Json => {
            format!("serde_json::to_string(&{base}.{field_name}).map_err(Error::Deserialize)?")
        }
        MultipartValueEncoding::Unsupported => {
            unreachable!("unsupported multipart parts are emitted before value expressions")
        }
    }
}

pub fn binary_field_expr(base: &str, part: &MultipartPart) -> String {
    format!("{base}.{}.data.clone()", rust_field_name(&part.wire_name))
}

pub fn optional_text_field_expr(value: &str, part: &MultipartPart) -> String {
    match part.value_encoding {
        MultipartValueEncoding::Text => format!("{value}.to_string()"),
        MultipartValueEncoding::Json => {
            format!("serde_json::to_string({value}).map_err(Error::Deserialize)?")
        }
        MultipartValueEncoding::Unsupported => {
            unreachable!("unsupported multipart parts are emitted before value expressions")
        }
    }
}

pub fn optional_binary_field_expr(value: &str) -> String {
    format!("{value}.data.clone()")
}

pub fn binary_filename_expr(base: &str, part: &MultipartPart) -> String {
    format!(
        "{base}.{}.filename_or_default({}).to_string()",
        rust_field_name(&part.wire_name),
        rust_string_literal(&part.default_filename)
    )
}

pub fn optional_binary_filename_expr(value: &str, part: &MultipartPart) -> String {
    format!(
        "{value}.filename_or_default({}).to_string()",
        rust_string_literal(&part.default_filename)
    )
}

/// Encoded expressions passed to a Rust backend's multipart renderer.
pub enum MultipartValue {
    Text(CodeBlock),
    File {
        data: CodeBlock,
        filename: CodeBlock,
    },
}

/// Emit the complete list in request-input declaration order. `body` is the
/// Rust binding name. The callback adds an already encoded part to the request;
/// optional guards and unsupported parts are handled here.
pub fn emit_multipart_parts(
    b: &mut CodeBlockBuilder,
    body: &str,
    parts: &[MultipartPart],
    render: impl Fn(&MultipartPart, MultipartValue) -> CodeBlock,
) {
    let mut names = FieldNames::default();
    for part in parts {
        let field = names.allocate(&part.wire_name);
        if part.value_encoding == MultipartValueEncoding::Unsupported {
            let error = sigil_quote!(RustLang {
                return Err(Error::Unsupported("unsupported multipart part content type").into());
            })
            .expect("unsupported multipart error builds");
            b.add_code(if part.required {
                error
            } else {
                sigil_quote!(RustLang {
                    if $N(body).$N(field).is_some() {
                        $C(error)
                    }
                })
                .expect("optional unsupported multipart guard builds")
            });
            continue;
        }
        let input = if part.required {
            sigil_quote!(RustLang { $N(body).$N(&field) })
        } else {
            sigil_quote!(RustLang { value })
        }
        .expect("multipart field reference builds");
        let value = if part.is_binary {
            MultipartValue::File {
                data: sigil_quote!(RustLang { $C(input.clone()).data.clone() }).expect("multipart file data builds"),
                filename: sigil_quote!(RustLang { $C(input).filename_or_default($S(&part.default_filename)).to_string() }).expect("multipart filename builds"),
            }
        } else if part.value_encoding == MultipartValueEncoding::Json {
            let reference = if part.required {
                sigil_quote!(RustLang { &$C(input) }).expect("multipart JSON reference builds")
            } else {
                input
            };
            MultipartValue::Text(
                sigil_quote!(RustLang {
                    serde_json::to_string($C(reference)).map_err(Error::Deserialize)?
                })
                .expect("multipart JSON encoding builds"),
            )
        } else {
            MultipartValue::Text(
                sigil_quote!(RustLang { $C(input).to_string() }).expect("multipart text builds"),
            )
        };
        let push = render(part, value);
        b.add_code(if part.required {
            push
        } else {
            sigil_quote!(RustLang {
                if let Some(value) = &$N(body).$N(field) {
                    $C(push)
                }
            })
            .expect("optional multipart field builds")
        });
    }
}

pub fn response_needs_bytes(typed_responses: &[TypedResponse]) -> bool {
    typed_responses
        .iter()
        .any(|tr| matches!(tr.decoding, ResponseDecoding::OctetStream))
}

pub fn render_to_string(var: &str, type_expr: &IrTypeExpr, _is_optional: bool) -> String {
    match type_expr {
        IrTypeExpr::Array(_) => {
            format!("{var}.iter().map(ToString::to_string).collect::<Vec<_>>().join(\",\")")
        }
        _ => format!("{var}.to_string()"),
    }
}

pub fn is_copy_type(ty: &str) -> bool {
    matches!(
        ty,
        "bool" | "i32" | "i64" | "f32" | "f64" | "u8" | "u16" | "u32" | "u64"
    ) || ty.starts_with("Option<")
        && is_copy_type(
            ty.strip_prefix("Option<")
                .unwrap()
                .strip_suffix('>')
                .unwrap_or(""),
        )
}

// ---------------------------------------------------------------------------
// Shared body-emission helpers (used by all Rust backends)
// ---------------------------------------------------------------------------

/// Initialize the request path and substitute its parameters in declaration order.
/// `appends_query` keeps the path writable for backends that add a query string to it.
pub(in crate::generators::rust) fn emit_request_path(
    wire_path: &str,
    path_params: &[ParamBinding<'_>],
    appends_query: bool,
) -> CodeBlock {
    sigil_quote!(RustLang {
        $if(appends_query || !path_params.is_empty()) {
            let mut path = $S(wire_path).to_string();
        } $else {
            let path = $S(wire_path).to_string();
        }
        $for(binding in path_params) {
            $let(placeholder = format!("{{{}}}", binding.param.name));
            $let(value = path_parameter_value(binding));
            path = path.replace($S(placeholder), &$C(value));
        }
    })
    .expect("request path initializer and replacements build")
}

fn path_parameter_value(binding: &ParamBinding<'_>) -> CodeBlock {
    let name = binding.var_name.as_str();
    if matches!(&binding.param.type_expr, IrTypeExpr::Array(_)) {
        sigil_quote!(RustLang {
            $N(name).iter().map(ToString::to_string).collect::<Vec<_>>().join(",")
        })
    } else {
        sigil_quote!(RustLang { $N(name).to_string() })
    }
    .expect("request path parameter value builds")
}

/// Whether the generated `result` binding in an API method needs `mut`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::generators::rust) enum ResultBinding {
    Mutable,
    Immutable,
}

/// Emit `let mut result = FooResponse { status_code, field1: None, ... };`
pub fn emit_result_init(
    b: &mut CodeBlockBuilder,
    response_type: &str,
    typed_responses: &[TypedResponse],
) {
    emit_result_init_with_binding(b, response_type, typed_responses, ResultBinding::Mutable);
}

pub(in crate::generators::rust) fn emit_result_init_with_binding(
    b: &mut CodeBlockBuilder,
    response_type: &str,
    typed_responses: &[TypedResponse],
    binding: ResultBinding,
) {
    let mut field_names = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for tr in typed_responses {
        if seen.insert(tr.field_name.as_str()) {
            field_names.push(tr.field_name.as_str());
        }
    }
    let mutable = binding == ResultBinding::Mutable;
    b.add_code(
        sigil_quote!(Rust {
            let $if(mutable) { mut result } $else { result } = $N(response_type)$L(" { status_code, headers: response_headers.clone()")$for(field_name in &field_names) { $L(", ")$N(*field_name)$L(": None") }$L(" }");
        })
        .expect("response result initializer builds"),
    );
}

pub fn emit_empty_result_init(b: &mut CodeBlockBuilder, response_type: &str) {
    b.add_code(
        sigil_quote!(RustLang {
            let result = $N(response_type)$L(" { status_code, headers: response_headers.clone() }");
        })
        .expect("empty response result initializer builds"),
    );
}

/// Clone the native response header map before the response body is consumed.
pub fn response_headers_init() -> CodeBlock {
    sigil_quote!(RustLang {
        let response_headers = resp.headers().clone();
    })
    .expect("response headers init builds")
}

/// Each adapter chooses how to borrow its already buffered response body.
#[derive(Clone, Copy)]
pub(in crate::generators::rust) enum ResponseBodyBytes {
    Borrowed,
    Slice,
}

impl ResponseBodyBytes {
    /// Keep status precedence, bodyless handling, and media dispatch identical
    /// across clients; only the transport's body read and byte type differ.
    pub(in crate::generators::rust) fn emit_dispatch(
        self,
        b: &mut CodeBlockBuilder,
        plan: &OpPlan<'_>,
        dispatch: HttpDispatch<'_>,
        read_body: CodeBlock,
    ) -> Result<(), SigilStitchError> {
        b.add_code(sigil_quote!(Rust { let status_code = resp.status().as_u16(); })?);
        b.add_code(response_headers_init());
        let negotiated = dispatch
            .messagepack
            .filter(|http| !http.responses.is_empty());
        let bodyless = if dispatch.mode == HttpFormatMode::JsonOnly {
            BodylessPolicy::KeepExisting
        } else if plan.op.method.eq_ignore_ascii_case("head") {
            BodylessPolicy::HeadMethod
        } else {
            if negotiated.is_some() {
                b.add_code(messagepack::http_content_type()?);
            }
            BodylessPolicy::SkipBodylessStatuses
        };
        let decode = |status: &str, default: CodeBlock| match negotiated
            .and_then(|http| http.responses.get(status))
        {
            Some(representations) => messagepack::http_response_body(representations),
            None => Ok(default),
        };

        let responses = &plan.typed_responses;
        if responses.is_empty() {
            emit_empty_result_init(b, &plan.response_type);
            b.begin_control_flow("if !(200..300).contains(&status_code)", ());
            b.add_code(read_body);
        } else {
            b.add_code(read_body);
            let binding = if bodyless == BodylessPolicy::HeadMethod {
                ResultBinding::Immutable
            } else {
                ResultBinding::Mutable
            };
            emit_result_init_with_binding(b, &plan.response_type, responses, binding);
            b.add_code(self.success_match_with(
                responses,
                &plan.op.responses,
                bodyless,
                &decode,
            )?);
        }
        b.add_code(self.error_match_with(
            &plan.error_type,
            &plan.error_responses,
            bodyless,
            &decode,
        )?);
        if responses.is_empty() {
            b.end_control_flow();
        }
        b.add_code(sigil_quote!(Rust { Ok(result) })?);
        Ok(())
    }

    fn decode(self, decoding: Option<&ResponseDecoding>) -> CodeBlock {
        let borrowed = match self {
            Self::Borrowed => sigil_quote!(RustLang { &body_bytes }),
            Self::Slice => sigil_quote!(RustLang { body_bytes.as_slice() }),
        }
        .expect("response byte slice expression builds");
        let for_vec = match self {
            Self::Borrowed => sigil_quote!(RustLang { body_bytes }).expect("response bytes build"),
            Self::Slice => borrowed.clone(),
        };
        decode_response_value(decoding, borrowed, for_vec)
    }

    /// Emit success status dispatch, with `decode(status, default)` choosing
    /// each status's `Result`-valued decoding expression.
    pub(in crate::generators::rust) fn success_match_with(
        self,
        responses: &[TypedResponse],
        declared: &[IrResponse],
        bodyless: BodylessPolicy,
        decode: &dyn Fn(&str, CodeBlock) -> Result<CodeBlock, SigilStitchError>,
    ) -> Result<CodeBlock, SigilStitchError> {
        if bodyless == BodylessPolicy::HeadMethod {
            return sigil_quote!(Rust {
                let _ = &body_bytes;
            });
        }
        let mut seen = HashSet::new();
        let responses: Vec<&TypedResponse> = responses
            .iter()
            .filter(|tr| seen.insert((tr.status.as_str(), tr.field_name.as_str())))
            .collect();
        let has_2xx = responses
            .iter()
            .any(|tr| tr.status.eq_ignore_ascii_case("2XX"));
        let mut arms = Vec::with_capacity(responses.len() + 1);
        // Exact bodyless statuses have no typed payload in the operation plan.
        // They must not fall through to a wildcard decoder either.
        if bodyless == BodylessPolicy::SkipBodylessStatuses && has_2xx {
            arms.push(sigil_quote!(Rust { 204 | 205 => $L("{}") })?);
            // An exact success with no content takes precedence over 2XX.
            for response in declared {
                if response.content.is_empty()
                    && let Ok(code @ 200..=299) = response.status.parse::<u16>()
                    && !is_bodyless_status(&response.status)
                {
                    let pattern = exact_status_pattern(code);
                    arms.push(sigil_quote!(Rust { $C(pattern) => $L("{}") })?);
                }
            }
        }
        for tr in responses {
            let pattern = success_status_pattern(&tr.status);
            let value = decode(&tr.status, self.decode(Some(&tr.decoding)))?;
            // An interpolated block followed by `?` gains a space.
            arms.push(sigil_quote!(Rust {
                $C(pattern) => {
                    result.$N(tr.field_name.as_str()) = Some($C(value)$L("?"));
                }
            })?);
        }
        // Quoted empty braces expand to two lines; keep only that static token inline.
        sigil_quote!(Rust {
            match status_code {
                $C_each(arms)
                _ => $L("{}")
            }
        })
    }

    /// Emit error status dispatch, with `decode(status, default)` choosing
    /// each declared status's `Result`-valued body expression.
    pub(in crate::generators::rust) fn error_match_with(
        self,
        error_type: &str,
        responses: &[ErrorResponse],
        bodyless: BodylessPolicy,
        decode: &dyn Fn(&str, CodeBlock) -> Result<CodeBlock, SigilStitchError>,
    ) -> Result<CodeBlock, SigilStitchError> {
        let mut seen = HashSet::new();
        let mut exact = Vec::new();
        let mut ranges = Vec::new();
        let mut default = None;
        let mut has_304 = false;
        let mut has_3xx_with_body = false;
        for er in responses {
            let status = er.status.as_str();
            if status.eq_ignore_ascii_case("default") {
                default.get_or_insert(er);
            } else if seen.insert((status, er.variant_name.as_str())) {
                if let Ok(code) = status.parse::<u16>() {
                    if code == 304 {
                        has_304 = true;
                    }
                    exact.push((exact_status_pattern(code), er));
                } else if let [first, rest @ ..] = status.as_bytes()
                    && first.is_ascii_digit()
                    && rest.eq_ignore_ascii_case(b"XX")
                {
                    let prefix = &status[..1];
                    if prefix == "3" && er.decoding.is_some() {
                        has_3xx_with_body = true;
                    }
                    ranges.push((range_status_pattern(prefix), er));
                }
            }
        }
        let is_head = bodyless == BodylessPolicy::HeadMethod;
        let default_has_body = default.is_some_and(|er| er.decoding.is_some());
        let skip_304 = bodyless == BodylessPolicy::SkipBodylessStatuses
            && !has_304
            && (has_3xx_with_body || default_has_body);
        let decode_error_body = |er: &ErrorResponse| -> Result<CodeBlock, SigilStitchError> {
            let default_value = self.decode(er.decoding.as_ref());
            if er.decoding.is_some() {
                decode(&er.status, default_value)
            } else {
                Ok(default_value)
            }
        };
        let mut arms = Vec::new();
        if skip_304 {
            let raw_bytes = sigil_quote!(Rust { Ok::<Vec<u8>, Error>(body_bytes.to_vec()) })?;
            arms.push(error_match_arm(
                exact_status_pattern(304),
                error_type,
                "Unexpected",
                raw_bytes,
            ));
        }
        for (pattern, er) in exact.into_iter().chain(ranges) {
            if is_head && er.decoding.is_some() {
                continue;
            }
            let value = decode_error_body(er)?;
            arms.push(error_match_arm(
                pattern,
                error_type,
                &er.variant_name,
                value,
            ));
        }
        let fallback_arm = {
            let (variant, value) = match default {
                Some(er) if !is_head || er.decoding.is_none() => {
                    (er.variant_name.as_str(), decode_error_body(er)?)
                }
                _ => (
                    "Unexpected",
                    sigil_quote!(Rust { Ok::<Vec<u8>, Error>(body_bytes.to_vec()) })?,
                ),
            };
            error_match_arm(wildcard_status_pattern(), error_type, variant, value)
        };
        // Quoting `if !(` as a single fragment joins `if` and `!` like a macro call.
        let non_success = sigil_quote!(Rust { !(200..300).contains(&status_code) })?;
        sigil_quote!(Rust {
            if $C(non_success) {
                match status_code {
                    $C_each(arms)
                    $C(fallback_arm)
                }
            }
        })
    }
}

/// Whether `2XX`/`default` response decoding skips RFC 9110 bodyless responses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::generators::rust) enum BodylessPolicy {
    KeepExisting,
    SkipBodylessStatuses,
    HeadMethod,
}

fn error_match_arm(
    pattern: CodeBlock,
    error_type: &str,
    variant: &str,
    value: CodeBlock,
) -> CodeBlock {
    sigil_quote!(RustLang {
        $C(pattern) => {
            let body = $C(value);
            return Err($N(error_type)::$N(variant)(ApiError::new(status_code, response_headers.clone(), body_bytes.to_vec(), body)));
        }
    })
    .expect("error response status arm builds")
}

fn success_status_pattern(status: &str) -> CodeBlock {
    // The operation planner only admits exact 2xx statuses and the 2XX range.
    if status.eq_ignore_ascii_case("2XX") {
        range_status_pattern("2")
    } else {
        exact_status_pattern(status.parse().expect("planned success status is numeric"))
    }
}

fn exact_status_pattern(code: u16) -> CodeBlock {
    sigil_quote!(RustLang { $L(code.to_string()) }).expect("exact response status pattern builds")
}

fn range_status_pattern(prefix: &str) -> CodeBlock {
    let low = prefix.parse::<u16>().unwrap_or(0) * 100;
    let high = low + 99;
    sigil_quote!(RustLang { $L(low.to_string())..=$L(high.to_string()) })
        .expect("range response status pattern builds")
}

fn wildcard_status_pattern() -> CodeBlock {
    sigil_quote!(RustLang { _ }).expect("wildcard response status pattern builds")
}

fn decode_response_value(
    decoding: Option<&ResponseDecoding>,
    bytes: CodeBlock,
    for_vec: CodeBlock,
) -> CodeBlock {
    match decoding {
        Some(ResponseDecoding::Json | ResponseDecoding::Other(_)) => sigil_quote!(RustLang {
            serde_json::from_slice($C(bytes)).map_err(Error::Deserialize)
        }),
        Some(ResponseDecoding::Xml) => sigil_quote!(RustLang {
            serde_xml_rs::from_reader(std::io::Cursor::new($C(bytes))).map_err(Error::Xml)
        }),
        Some(ResponseDecoding::TextPlain) => sigil_quote!(RustLang {
            Ok::<String, Error>(String::from_utf8_lossy($C(bytes)).into_owned())
        }),
        Some(ResponseDecoding::OctetStream) => sigil_quote!(RustLang {
            Ok::<Vec<u8>, Error>($C(for_vec).to_vec())
        }),
        None => sigil_quote!(RustLang { Ok::<(), Error>(()) }),
    }
    .expect("response body decoding expression builds")
}

#[cfg(test)]
mod tests {
    use sigil_stitch::assert_rendered;

    use super::*;

    #[test]
    fn api_call_error_conversion_renders_structured_rust() {
        let variants = vec![
            (
                "BadRequest".to_string(),
                TypeName::primitive("BadRequestError"),
            ),
            ("Conflict".to_string(), TypeName::primitive("ConflictError")),
        ];
        let conversion = emit_api_call_error_conversion(
            "CreateResourceError",
            "createResource",
            &variants,
            "Unexpected",
            "Transport",
        )
        .expect("API call error conversion test builds");

        assert_rendered!(
            Rust::new(),
            width = 100,
            conversion,
            r#"use crate::runtime::error::ApiCallError;

impl From<CreateResourceError> for ApiCallError {
    fn from(error: CreateResourceError) -> Self {
        match error {
            CreateResourceError::BadRequest(error) => Self::from_api_error("createResource", error),
            CreateResourceError::Conflict(error) => Self::from_api_error("createResource", error),
            CreateResourceError::Unexpected(error) => Self::from_api_error("createResource", error),
            CreateResourceError::Transport(error) => Self::from_runtime_error("createResource", error),
        }
    }
}
"#,
        );
    }

    #[test]
    fn error_enum_renders_structured_rust() {
        let operation = IrOperation {
            operation_id: "getWidget".to_string(),
            tags: vec!["widget".to_string()],
            method: "get".to_string(),
            path: "/widgets/{id}".to_string(),
            summary: None,
            description: None,
            deprecated: false,
            parameters: Vec::new(),
            request_body: None,
            responses: Vec::new(),
            security: Vec::new(),
        };
        let plan = OpPlan {
            op: &operation,
            method_name: "get_widget".to_string(),
            response_type: "GetWidgetResponse".to_string(),
            error_type: "GetWidgetError".to_string(),
            path_params: Vec::new(),
            query_params: Vec::new(),
            header_params: Vec::new(),
            body: None,
            typed_responses: Vec::new(),
            error_responses: vec![ErrorResponse {
                status: "default".to_string(),
                variant_name: "Default".to_string(),
                rust_type: TypeName::qualified("crate::models", "ErrorResponse"),
                decoding: Some(ResponseDecoding::Json),
            }],
            success_headers: Vec::new(),
            error_headers: Vec::new(),
        };
        let error_enum =
            emit_error_enum(&plan, &TypeName::qualified("reqwest::header", "HeaderMap"))
                .expect("error enum test builds");

        assert_rendered!(
            Rust::new(),
            width = 100,
            error_enum,
            r#"use crate::runtime::error::{ApiCallError, ApiError, Error};

/// Error from `get_widget`.
#[derive(Debug)]
pub enum GetWidgetError {
    Default(ApiError<crate::models::ErrorResponse>),
    Unexpected(ApiError<Vec<u8>>),
    Transport(Error),
}

impl From<Error> for GetWidgetError {
    fn from(error: Error) -> Self {
        Self::Transport(error)
    }
}

impl From<GetWidgetError> for ApiCallError {
    fn from(error: GetWidgetError) -> Self {
        match error {
            GetWidgetError::Default(error) => Self::from_api_error("getWidget", error),
            GetWidgetError::Unexpected(error) => Self::from_api_error("getWidget", error),
            GetWidgetError::Transport(error) => Self::from_runtime_error("getWidget", error),
        }
    }
}

impl std::fmt::Display for GetWidgetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Default(err) => write!(f, "HTTP error {}", err.status_code()),
            Self::Unexpected(err) => write!(f, "unexpected HTTP error {}", err.status_code()),
            Self::Transport(err) => std::fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for GetWidgetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(err) => Some(err),
            _ => None,
        }
    }
}
"#,
        );
    }

    #[test]
    fn standalone_field_names_are_escaped_for_custom_backends() {
        assert_eq!(rust_field_name("box"), "r#box");
        assert_eq!(rust_field_name("self"), "self_");
        assert_eq!(rust_field_name("fileName"), "file_name");
    }

    #[test]
    fn multipart_uses_allocated_names_even_in_optional_guards() {
        let part = |wire: &str, required, value_encoding| MultipartPart {
            wire_name: wire.into(),
            default_filename: wire.into(),
            type_expr: IrTypeExpr::Any,
            is_binary: false,
            required,
            content_type: "application/json".into(),
            value_encoding,
        };
        let parts = [
            part("box", true, MultipartValueEncoding::Json),
            part("self", true, MultipartValueEncoding::Text),
            part("self_", false, MultipartValueEncoding::Unsupported),
            part("try", false, MultipartValueEncoding::Json),
        ];
        let mut b = CodeBlock::builder();
        emit_multipart_parts(&mut b, "body", &parts, |part, value| {
            let MultipartValue::Text(text) = value else {
                panic!("expected a text part");
            };
            sigil_quote!(RustLang { push($S(&part.wire_name), $C(text)); }).unwrap()
        });
        assert_rendered!(
            Rust::new(),
            width = 100,
            b.build().unwrap(),
            r#"push("box", serde_json::to_string(&body.r#box).map_err(Error::Deserialize)?);
push("self", body.self_.to_string());
if body.self_2.is_some() {
    return Err(Error::Unsupported("unsupported multipart part content type").into());
}
if let Some(value) = &body.r#try {
    push("try", serde_json::to_string(value).map_err(Error::Deserialize)?);
}
"#,
        );
    }

    #[test]
    fn long_map_error_payload_preserves_flat_rendering() {
        let ir = IrSpec {
            info: crate::ir::types::IrInfo {
                title: "test".to_string(),
                description: None,
                version: "1".to_string(),
                terms_of_service: None,
                contact: None,
                license: None,
            },
            servers: Vec::new(),
            schemas: indexmap::IndexMap::new(),
            wire_schemas: Default::default(),
            operations: Vec::new(),
            security_schemes: indexmap::IndexMap::new(),
            security: Vec::new(),
        };
        let payload = rust_type_name_qualified(
            &IrTypeExpr::Map(Box::new(IrTypeExpr::Named(
                "VeryLongErrorPayloadModelNameThatFillsTheRenderWidth".to_string(),
            ))),
            &ir,
        );
        let block = sigil_quote!(RustLang {
            $T(rust_api_error_type(&payload))
        })
        .expect("semantic map payload test builds");

        assert_rendered!(
            Rust::new(),
            width = 100,
            block,
            "use crate::runtime::error::ApiError;\n\nApiError<std::collections::HashMap<String, crate::models::VeryLongErrorPayloadModelNameThatFillsTheRenderWidth>>\n",
        );
    }

    #[test]
    fn result_init_renders_mutable_and_immutable_bindings() {
        let responses = vec![TypedResponse {
            status: "200".to_string(),
            field_name: "data".to_string(),
            rust_type: "String".to_string(),
            decoding: ResponseDecoding::Json,
        }];
        let mut mutable_b = CodeBlock::builder();
        emit_result_init_with_binding(
            &mut mutable_b,
            "ItemResponse",
            &responses,
            ResultBinding::Mutable,
        );
        assert_rendered!(
            Rust::new(),
            width = 120,
            mutable_b.build().unwrap(),
            "let mut result = ItemResponse { status_code, headers: response_headers.clone(), data: None };\n",
        );

        let mut immutable_b = CodeBlock::builder();
        emit_result_init_with_binding(
            &mut immutable_b,
            "ItemResponse",
            &responses,
            ResultBinding::Immutable,
        );
        assert_rendered!(
            Rust::new(),
            width = 120,
            immutable_b.build().unwrap(),
            "let result = ItemResponse { status_code, headers: response_headers.clone(), data: None };\n",
        );
    }

    #[test]
    fn bodyless_policy_skip_bodyless_handles_head_and_wildcard_ranges() {
        let success_responses = vec![TypedResponse {
            status: "2XX".to_string(),
            field_name: "ok".to_string(),
            rust_type: "String".to_string(),
            decoding: ResponseDecoding::Json,
        }];
        let success = ResponseBodyBytes::Borrowed
            .success_match_with(
                &success_responses,
                &[],
                BodylessPolicy::SkipBodylessStatuses,
                &|_, _| Ok(sigil_quote!(Rust { decode() }).unwrap()),
            )
            .expect("success match builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            success,
            r#"match status_code {
    204 | 205 => {}
    200..=299 => {
        result.ok = Some(decode()?);
    }
    _ => {}
}
"#,
        );

        let head_success = ResponseBodyBytes::Borrowed
            .success_match_with(
                &success_responses,
                &[],
                BodylessPolicy::HeadMethod,
                &|_, _| Ok(sigil_quote!(Rust { decode() }).unwrap()),
            )
            .expect("head success builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            head_success,
            "let _ = &body_bytes;\n",
        );

        let bytes_ty = TypeName::array(TypeName::primitive("u8"));
        let error_responses = vec![
            ErrorResponse {
                status: "3XX".to_string(),
                variant_name: "Redirect".to_string(),
                rust_type: TypeName::primitive("String"),
                decoding: Some(ResponseDecoding::Json),
            },
            ErrorResponse {
                status: "4xx".to_string(),
                variant_name: "ClientError".to_string(),
                rust_type: bytes_ty.clone(),
                decoding: None,
            },
            ErrorResponse {
                status: "404".to_string(),
                variant_name: "NotFound".to_string(),
                rust_type: bytes_ty.clone(),
                decoding: None,
            },
            // Non-ASCII 3-byte status and non-digit range status must be ignored without panicking.
            ErrorResponse {
                status: "éX".to_string(),
                variant_name: "IgnoredUtf8".to_string(),
                rust_type: bytes_ty.clone(),
                decoding: None,
            },
            ErrorResponse {
                status: "aXX".to_string(),
                variant_name: "IgnoredAlpha".to_string(),
                rust_type: bytes_ty,
                decoding: None,
            },
        ];
        let err_get = ResponseBodyBytes::Borrowed
            .error_match_with(
                "CheckError",
                &error_responses,
                BodylessPolicy::SkipBodylessStatuses,
                &|_, _| Ok(sigil_quote!(Rust { decode() }).unwrap()),
            )
            .expect("error match builds");
        assert_rendered!(
            Rust::new(),
            width = 140,
            err_get,
            r#"if !(200..300).contains(&status_code) {
    match status_code {
        304 => {
            let body = Ok::<Vec<u8>, Error>(body_bytes.to_vec());
            return Err(CheckError::Unexpected(ApiError::new(status_code, response_headers.clone(), body_bytes.to_vec(), body)));
        }
        404 => {
            let body = Ok::<(), Error>(());
            return Err(CheckError::NotFound(ApiError::new(status_code, response_headers.clone(), body_bytes.to_vec(), body)));
        }
        300..=399 => {
            let body = decode();
            return Err(CheckError::Redirect(ApiError::new(status_code, response_headers.clone(), body_bytes.to_vec(), body)));
        }
        400..=499 => {
            let body = Ok::<(), Error>(());
            return Err(CheckError::ClientError(ApiError::new(status_code, response_headers.clone(), body_bytes.to_vec(), body)));
        }
        _ => {
            let body = Ok::<Vec<u8>, Error>(body_bytes.to_vec());
            return Err(CheckError::Unexpected(ApiError::new(status_code, response_headers.clone(), body_bytes.to_vec(), body)));
        }
    }
}
"#,
        );

        let err_head = ResponseBodyBytes::Borrowed
            .error_match_with(
                "CheckError",
                &error_responses,
                BodylessPolicy::HeadMethod,
                &|_, _| Ok(sigil_quote!(Rust { decode() }).unwrap()),
            )
            .expect("head error match builds");
        assert_rendered!(
            Rust::new(),
            width = 140,
            err_head,
            r#"if !(200..300).contains(&status_code) {
    match status_code {
        404 => {
            let body = Ok::<(), Error>(());
            return Err(CheckError::NotFound(ApiError::new(status_code, response_headers.clone(), body_bytes.to_vec(), body)));
        }
        400..=499 => {
            let body = Ok::<(), Error>(());
            return Err(CheckError::ClientError(ApiError::new(status_code, response_headers.clone(), body_bytes.to_vec(), body)));
        }
        _ => {
            let body = Ok::<Vec<u8>, Error>(body_bytes.to_vec());
            return Err(CheckError::Unexpected(ApiError::new(status_code, response_headers.clone(), body_bytes.to_vec(), body)));
        }
    }
}
"#,
        );
    }
}
