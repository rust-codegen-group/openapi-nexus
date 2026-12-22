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
use crate::generators::parameter_names::snake_stem;
use crate::generators::request_inputs::{RequestInputPlan, request_input_for_operation};
use crate::generators::response_headers::{
    ResponseHeaderPlan, ResponseHeaderValueKind, collect_response_headers,
    unique_response_header_accessor_names,
};
use crate::generators::response_names::{
    response_entry_name as response_variant_name, response_match_rank,
};
use crate::ir::types::{
    IrOperation, IrParameter, IrRequestBody, IrResponse, IrSpec, IrTypeExpr, ParameterLocation,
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

use super::config::{ExtraDeriveConfig, RustMapType};
use super::emit_models::nullable_type;
use super::field_names::FieldNames;
use super::messagepack;
use super::transport::{AdapterNames, TransportPlan};

pub(in crate::generators::rust) mod parameters;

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
    HttpApi::new(ir, request_inputs, None).files(
        header,
        config,
        response_extra_derives,
        &|plan, _, _, _| Ok(body_emitter(plan)),
    )
}

pub(crate) type MethodBodyEmitter<'a> =
    dyn Fn(&OpPlan<'_>, Option<&BodyBinding>) -> Result<CodeBlock, SigilStitchError> + 'a;

/// Resolve the same dictionary representation when planning bindings and
/// emitting method signatures. Standalone public planning helpers retain the
/// default representation used by custom backends.
#[derive(Clone, Copy)]
struct HttpTypes<'a> {
    ir: &'a IrSpec,
    map_type: RustMapType,
}

impl<'a> HttpTypes<'a> {
    fn default_for(ir: &'a IrSpec) -> Self {
        Self {
            ir,
            map_type: RustMapType::default(),
        }
    }

    fn qualified(self, expr: &IrTypeExpr) -> String {
        self.map_type.rust_type_str_qualified(expr, self.ir)
    }
}

/// Allocate operation and response names once, before splitting by tag. The
/// SDK-wide error declaration borrows the very same plans as the dispatchers.
pub(in crate::generators::rust) struct HttpApi<'a> {
    types: HttpTypes<'a>,
    inputs: &'a RequestInputPlan,
    transport: Option<&'a TransportPlan<'a>>,
    mode: HttpFormatMode,
    operations: Vec<OpPlan<'a>>,
}

impl<'a> HttpApi<'a> {
    pub(in crate::generators::rust) fn new(
        ir: &'a IrSpec,
        inputs: &'a RequestInputPlan,
        transport: Option<&'a TransportPlan<'a>>,
    ) -> Self {
        let mode = transport.map_or(HttpFormatMode::JsonOnly, TransportPlan::http_format_mode);
        let types = HttpTypes {
            ir,
            map_type: transport.map(TransportPlan::map_type).unwrap_or_default(),
        };
        Self {
            types,
            inputs,
            transport,
            mode,
            operations: plan_operations(types, inputs, mode),
        }
    }

    pub(super) fn has_operations(&self) -> bool {
        !self.operations.is_empty()
    }

    pub(super) fn error_body(&self) -> Result<CodeBlock, SigilStitchError> {
        error_body(self.types.ir, &self.operations)
    }

    pub(in crate::generators::rust) fn files(
        &self,
        header: &str,
        config: &RustBackendConfig,
        response_extra_derives: Option<&ExtraDeriveConfig>,
        body_emitter: &impl Fn(
            &OpPlan<'_>,
            Option<&BodyBinding>,
            Option<&HttpOperation<'_>>,
            &AdapterNames,
        ) -> Result<CodeBlock, SigilStitchError>,
    ) -> Result<Vec<FileInfo>, crate::generators::GeneratorError> {
        let transport = self.transport;
        let defaults = AdapterNames::default();
        let adapters = transport.map_or(&defaults, |plan| &plan.adapters);
        let by_tag = group_by_tag(&self.operations);
        let mut files = Vec::with_capacity(by_tag.len());
        let mut mod_entries = Vec::new();

        for (tag, ops) in &by_tag {
            let stem = tag.to_snake_case();
            let filename = format!("{stem}.rs");
            mod_entries.push(stem);
            let tag_has_response_format = ops.iter().any(|plan| {
                transport
                    .and_then(|t| t.http_operation(plan.op))
                    .is_some_and(HttpOperation::has_response_format_choice)
            });
            let body = emit_api_file(
                tag,
                ops,
                self.types,
                config,
                response_extra_derives,
                self.inputs,
                self.mode,
                tag_has_response_format,
                &|plan, body| {
                    body_emitter(
                        plan,
                        body,
                        transport.and_then(|t| t.http_operation(plan.op)),
                        adapters,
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

        let mod_content =
            super::project_files::module_index(header, &mod_entries).map_err(|source| {
                crate::generators::GeneratorError::emission(
                    crate::generators::ArtifactKind::Api,
                    "apis/mod.rs",
                    source,
                )
            })?;
        files.push(FileInfo::api("mod.rs".to_string(), mod_content));

        Ok(files)
    }
}

// ---------------------------------------------------------------------------
// Grouping
// ---------------------------------------------------------------------------

fn group_by_tag<'p, 'ir>(plans: &'p [OpPlan<'ir>]) -> BTreeMap<&'ir str, Vec<&'p OpPlan<'ir>>> {
    let mut out = BTreeMap::<&str, Vec<_>>::new();
    for plan in plans {
        if plan.op.tags.is_empty() {
            out.entry("default").or_default().push(plan);
        }
        for tag in &plan.op.tags {
            out.entry(tag).or_default().push(plan);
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
    plans: &[&OpPlan<'_>],
    types: HttpTypes<'_>,
    config: &RustBackendConfig,
    response_extra_derives: Option<&ExtraDeriveConfig>,
    request_inputs: &RequestInputPlan,
    format_mode: HttpFormatMode,
    has_response_format: bool,
    body_emitter: &MethodBodyEmitter<'_>,
) -> Result<String, SigilStitchError> {
    let struct_name = format!("{}Api", tag.to_pascal_case());
    let mut used_method_names = HashSet::from(["new".to_string()]);
    if has_response_format {
        used_method_names.insert("with_response_format".to_string());
    }
    let method_names: Vec<_> = plans
        .iter()
        .map(|plan| unique_name(&plan.method_name, &mut used_method_names))
        .collect();

    let stem = tag.to_snake_case();
    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));

    // Use imports
    fsb = fsb.add_import(ImportSpec::named("crate::runtime::client", "Client"));
    fsb = fsb.add_import(ImportSpec::named("crate::error", "Error"));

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
    for (plan, method_name) in plans.iter().zip(&method_names) {
        body.add_line();
        let primary_override = if format_mode == HttpFormatMode::MessagePackOnly {
            messagepack_request_body_only(plan, types)
        } else {
            None
        };
        body.add_code(emit_operation(
            plan,
            method_name,
            primary_override.as_ref(),
            config,
            types,
            request_inputs,
            body_emitter,
        )?);
        if format_mode == HttpFormatMode::JsonAndMessagePack
            && let Some(alternative) =
                messagepack_request_alternative(plan, method_name, types, &mut used_method_names)
        {
            body.add_line();
            body.add_code(emit_operation(
                plan,
                &alternative.method_name,
                Some(&alternative),
                config,
                types,
                request_inputs,
                body_emitter,
            )?);
        }
    }

    body.end_control_flow(); // close impl

    fsb = fsb.add_code(body.build()?);

    // Response structs -- add as TypeSpec members
    for plan in plans {
        let response_headers_type =
            TypeName::qualified(config.response_headers_module, config.response_headers_name);
        let response_struct =
            emit_response_struct(plan, &response_headers_type, response_extra_derives)?;
        fsb = fsb.add_type(response_struct);
    }

    let file = fsb.build()?;
    file.render(100)
}

// ---------------------------------------------------------------------------
// Operation planning (public for backend use)
// ---------------------------------------------------------------------------

pub struct OpPlan<'a> {
    pub op: &'a IrOperation,
    pub method_name: String,
    pub response_type: String,
    pub path_params: Vec<ParamBinding<'a>>,
    pub query_params: Vec<ParamBinding<'a>>,
    pub header_params: Vec<ParamBinding<'a>>,
    pub body: Option<BodyBinding>,
    pub typed_responses: Vec<TypedResponse>,
    pub error_responses: Vec<ErrorResponse>,
    pub success_headers: Vec<ResponseHeaderPlan>,
}

impl OpPlan<'_> {
    fn operation_id(&self) -> &str {
        if self.op.operation_id.is_empty() {
            &self.method_name
        } else {
            &self.op.operation_id
        }
    }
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
    plan_operation_with_format(
        op,
        HttpTypes::default_for(ir),
        request_inputs,
        HttpFormatMode::JsonOnly,
        &mut HashSet::new(),
    )
}

// Both the shared ErrorBody declaration and every tag's response dispatch use
// this allocation order. An operation exposed under two tags owns one variant.
fn plan_operations<'a>(
    types: HttpTypes<'a>,
    request_inputs: &RequestInputPlan,
    format_mode: HttpFormatMode,
) -> Vec<OpPlan<'a>> {
    let mut variants = HashSet::from(["Unexpected".to_string()]);
    let mut response_types = HashSet::new();
    types
        .ir
        .operations
        .iter()
        .map(|op| {
            let mut plan =
                plan_operation_with_format(op, types, request_inputs, format_mode, &mut variants);
            plan.response_type = unique_variant_name(&plan.response_type, &mut response_types);
            plan
        })
        .collect()
}

fn plan_operation_with_format<'a>(
    op: &'a IrOperation,
    types: HttpTypes<'_>,
    request_inputs: &RequestInputPlan,
    format_mode: HttpFormatMode,
    variants: &mut HashSet<String>,
) -> OpPlan<'a> {
    let op_id = sanitize_operation_id(&op.operation_id, &op.method, &op.path);
    let method_name = op_id.to_snake_case();
    let prefix = op_id.to_pascal_case();
    let response_type = format!("{prefix}Response");

    // The first three names cannot be raw identifiers. The remaining bindings
    // are live while request arguments are still read in at least one backend.
    let mut used_names = ["self", "super", "crate", "path", "query_parts", "req"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    let mut path_params = Vec::new();
    let mut query_params = Vec::new();
    let mut header_params = Vec::new();
    for p in &op.parameters {
        let var_name = unique_name(&snake_stem(&p.name), &mut used_names);
        let (rust_type, is_optional) = plan_parameter(p, types);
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
        .and_then(|b| plan_body_with_types(op, b, &mut used_names, types, request_inputs));

    let mut typed_responses: Vec<TypedResponse> = op
        .responses
        .iter()
        .filter(|r| is_success_status(&r.status))
        .filter_map(|r| plan_response_with_format(r, types, format_mode))
        .collect();
    typed_responses.sort_by_key(|r| response_match_rank(&r.status));
    let mut error_statuses = HashSet::new();
    let error_responses = op
        .responses
        .iter()
        .filter(|r| {
            !is_success_status(&r.status) && error_statuses.insert(r.status.to_ascii_uppercase())
        })
        .map(|r| {
            // A HEAD response may describe the corresponding GET payload, but
            // its own status still needs a distinct, bodyless error variant.
            let content = if op.method.eq_ignore_ascii_case("head") {
                None
            } else {
                pick_response_content(r, format_mode)
            };
            let mut response = plan_error_response_with_content(r, types, content);
            response.variant_name =
                unique_variant_name(&format!("{prefix}{}", response.variant_name), variants);
            response
        })
        .collect();
    let success_headers = collect_response_headers(
        op.responses
            .iter()
            .filter(|response| is_success_status(&response.status)),
        types.ir,
    );
    OpPlan {
        op,
        method_name,
        response_type,
        path_params,
        query_params,
        header_params,
        body,
        typed_responses,
        error_responses,
        success_headers,
    }
}

pub fn plan_body(
    op: &IrOperation,
    b: &IrRequestBody,
    used_names: &mut HashSet<String>,
    ir: &IrSpec,
    request_inputs: &RequestInputPlan,
) -> Option<BodyBinding> {
    plan_body_with_types(
        op,
        b,
        used_names,
        HttpTypes::default_for(ir),
        request_inputs,
    )
}

fn plan_body_with_types(
    op: &IrOperation,
    b: &IrRequestBody,
    used_names: &mut HashSet<String>,
    types: HttpTypes<'_>,
    request_inputs: &RequestInputPlan,
) -> Option<BodyBinding> {
    let (media_type, t) = pick_body_content(b)?;
    let encoding = body_encoding(&media_type);
    let rust_type = match encoding {
        BodyEncoding::OctetStream => "Vec<u8>".to_string(),
        BodyEncoding::TextPlain => "String".to_string(),
        BodyEncoding::Multipart => request_input_for_operation(request_inputs, op, &media_type)
            .map(|input| format!("crate::models::{}", input.name.to_pascal_case()))
            .unwrap_or_else(|| types.qualified(&t)),
        BodyEncoding::Json
        | BodyEncoding::FormUrlEncoded
        | BodyEncoding::Xml
        | BodyEncoding::Other(_) => types.qualified(&t),
    };
    let multipart_parts = if encoding == BodyEncoding::Multipart {
        multipart_parts_for_request_body(b, &media_type, types.ir).unwrap_or_default()
    } else {
        Vec::new()
    };
    let multipart_supported = encoding != BodyEncoding::Multipart
        || multipart_parts_for_request_body(b, &media_type, types.ir).is_some();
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
    plan_response_with_format(r, HttpTypes::default_for(ir), HttpFormatMode::JsonOnly)
}

fn plan_response_with_format(
    r: &IrResponse,
    types: HttpTypes<'_>,
    mode: HttpFormatMode,
) -> Option<TypedResponse> {
    let (media_type, t) = pick_response_content(r, mode)?;
    let decoding = response_decoding(media_type);
    let rust_type = match decoding {
        ResponseDecoding::OctetStream => "Vec<u8>".to_string(),
        ResponseDecoding::TextPlain => "String".to_string(),
        ResponseDecoding::Json | ResponseDecoding::Xml | ResponseDecoding::Other(_) => {
            types.qualified(t)
        }
    };
    Some(TypedResponse {
        status: r.status.clone(),
        field_name: response_field_name(&r.status),
        rust_type,
        decoding,
    })
}

pub fn plan_error_response(r: &IrResponse, ir: &IrSpec) -> ErrorResponse {
    plan_error_response_with_content(
        r,
        HttpTypes::default_for(ir),
        pick_response_content(r, HttpFormatMode::JsonOnly),
    )
}

fn plan_error_response_with_content(
    r: &IrResponse,
    types: HttpTypes<'_>,
    content: Option<(&str, &IrTypeExpr)>,
) -> ErrorResponse {
    let (rust_type, decoding) = match content.filter(|_| !is_bodyless_status(&r.status)) {
        Some((media_type, t)) => {
            let decoding = response_decoding(media_type);
            let rust_type = match decoding {
                ResponseDecoding::OctetStream => TypeName::array(TypeName::primitive("u8")),
                ResponseDecoding::TextPlain => TypeName::primitive("String"),
                ResponseDecoding::Json | ResponseDecoding::Xml | ResponseDecoding::Other(_) => {
                    types.value_type(t, HttpTypeSite::ErrorBody)
                }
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
fn messagepack_request_body_only(plan: &OpPlan<'_>, types: HttpTypes<'_>) -> Option<OpSibling> {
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
        rust_type: types.qualified(ty),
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
    primary_name: &str,
    types: HttpTypes<'_>,
    used_method_names: &mut HashSet<String>,
) -> Option<OpSibling> {
    let default = plan.body.as_ref()?;
    let body = messagepack_request_body_only(plan, types)?.body;
    let method_name = unique_name(&format!("{primary_name}_msgpack"), used_method_names);
    let doc_note = format!(
        "Sends the request body as `{}`; `{}` sends `{}`.",
        body.media_type, primary_name, default.media_type
    );
    Some(OpSibling {
        method_name,
        doc_note,
        body,
    })
}

pub fn is_success_status(status: &str) -> bool {
    status
        .parse::<u16>()
        .is_ok_and(|code| (200..300).contains(&code))
        || status.eq_ignore_ascii_case("2XX")
}

// An optional query or header parameter has no JSON null token. Preserve
// omission rather than turning it into the literal string "null".
fn parameter_value(p: &IrParameter) -> &IrTypeExpr {
    if !p.required
        && let IrTypeExpr::Nullable(inner) = p.type_expr.representation()
    {
        inner
    } else {
        &p.type_expr
    }
}

pub fn param_rust_type(p: &IrParameter, ir: &IrSpec) -> (String, bool) {
    plan_parameter(p, HttpTypes::default_for(ir))
}

fn plan_parameter(p: &IrParameter, types: HttpTypes<'_>) -> (String, bool) {
    let base = types.qualified(parameter_value(p));
    if p.required {
        (base, false)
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
    method_name: &str,
    sibling: Option<&OpSibling>,
    config: &RustBackendConfig,
    types: HttpTypes<'_>,
    request_inputs: &RequestInputPlan,
    body_emitter: &MethodBodyEmitter<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    use crate::generators::type_application;

    let OpPlan {
        op, response_type, ..
    } = plan;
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
            operation_parameter_type(binding, types),
        ));
    }
    if let Some(body) = active_body {
        let ty = TypeName::reference(operation_body_type(op, body, types, request_inputs));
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
            TypeName::primitive("Error"),
        ],
    );
    let method_body = body_emitter(plan, sibling.map(|alt| &alt.body))?;
    // One boundary captures every early return and `?`, including errors from
    // request construction and response reads. HTTP failures already carry it.
    let call = if config.is_async {
        sigil_quote!(Rust { async { $C(method_body) }.await })?
    } else {
        // An inline closure in a quote renders its body as a single expression.
        // Keep statement indentation and the immediate call on the closing brace.
        let mut call = CodeBlock::builder();
        call.begin_control_flow("(||", ())
            .add_code(method_body)
            .add_line()
            .end_control_flow_no_newline()
            .add(")()", ());
        call.build()?
    };

    // Rust FunSpec lays out a tupled parameter list and cannot force one parameter
    // per line with a trailing comma. Quote the method with explicit delimiter
    // tokens so sigil_quote leaves the existing parameter line layout intact.
    b.add_code(sigil_quote!(Rust {
        pub $if(config.is_async) { async fn } $else { fn } $N(method_name)$L("(")
        $>
        &self,
        $for(param in params) { $N(param.name()): $T(param.param_type().clone()), }
        $<
        $L(")") -> $T(returns) {
            $C(call).map_err(|error: Error| error.with_operation($S(plan.operation_id())))
        }
    })?);
    b.build()
}

fn operation_parameter_type(binding: &ParamBinding<'_>, types: HttpTypes<'_>) -> TypeName {
    let mut ty = types.value_type(parameter_value(binding.param), HttpTypeSite::Input);
    if binding.is_optional {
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
    types: HttpTypes<'_>,
    request_inputs: &RequestInputPlan,
) -> TypeName {
    match body.encoding {
        BodyEncoding::OctetStream => TypeName::array(TypeName::primitive("u8")),
        BodyEncoding::TextPlain => TypeName::primitive("String"),
        BodyEncoding::Json
        | BodyEncoding::FormUrlEncoded
        | BodyEncoding::Xml
        | BodyEncoding::Multipart
        | BodyEncoding::Other(_) => {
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
            types.value_type(expr, HttpTypeSite::Input)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HttpTypeSite {
    Input,
    ErrorBody,
}

impl HttpTypes<'_> {
    fn value_type(self, expr: &IrTypeExpr, site: HttpTypeSite) -> TypeName {
        use crate::ir::types::IrPrimitive;

        match expr.representation() {
            IrTypeExpr::Array(inner) => TypeName::array(self.value_type(inner, site)),
            IrTypeExpr::Map(_)
                if site == HttpTypeSite::ErrorBody && self.map_type == RustMapType::HashMap =>
            {
                // sigil-stitch can soft-wrap long generic applications. Preserve
                // the established flat layout of default error payloads.
                TypeName::raw(&self.qualified(expr))
            }
            IrTypeExpr::Map(inner) => self.map_type.dictionary(self.value_type(inner, site)),
            IrTypeExpr::Nullable(inner) => nullable_type(self.value_type(inner, site)),
            IrTypeExpr::Primitive(IrPrimitive::Binary) => {
                TypeName::array(TypeName::primitive("u8"))
            }
            IrTypeExpr::Named(_)
            | IrTypeExpr::Any
            | IrTypeExpr::Union(_)
            | IrTypeExpr::Primitive(_)
            | IrTypeExpr::StringLiteral(_)
            | IrTypeExpr::StringEnum(_) => self.map_type.qualified_type(expr, self.ir),
            IrTypeExpr::ScalarEnum { .. } => unreachable!("representation unwraps scalar enums"),
        }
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

/// Emit HTTP response data, not another error type. All error header helpers
/// share one namespace and the same case-insensitive schema merging policy as
/// success responses.
fn error_body(ir: &IrSpec, operations: &[OpPlan<'_>]) -> Result<CodeBlock, SigilStitchError> {
    let variants = operations.iter().flat_map(|plan| &plan.error_responses);
    let headers = collect_response_headers(
        ir.operations
            .iter()
            .flat_map(|op| &op.responses)
            .filter(|response| !is_success_status(&response.status)),
        ir,
    );
    let accessors = headers
        .iter()
        .zip(rust_header_accessor_names(&headers))
        .map(|(header, name)| {
            build_rust_header_accessor(header, &name, "self.headers()?")?
                .emit(&Rust::new(), DeclarationContext::Member)
        })
        .collect::<Result<Vec<_>, _>>()?;
    sigil_quote!(RustLang {
        $attr("derive(Debug)")
        $attr("non_exhaustive")
        pub enum ErrorBody {
            $for(response in variants) {
                $N(response.variant_name.as_str())($T(response.rust_type.clone())),
            }
            $C(super::runtime::doc("No declared payload applies. The original bytes remain on the HTTP response.")?)
            Unexpected,
        }
        $if(!accessors.is_empty()) {
            impl Error {
                $C_each(accessors)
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

/// A rejected required body replaces the whole operation. A rejected optional
/// body still permits the ordinary, body-free request when its argument is None.
pub(in crate::generators::rust) enum RequestBodyDisposition<'a> {
    Reject,
    Send(Option<&'a BodyBinding>),
}

impl BodyBinding {
    fn messagepack_binding<'a>(
        &self,
        http: Option<&'a HttpOperation<'a>>,
    ) -> Option<&'a crate::generators::messagepack::Value<'a>> {
        let (media, value) = http?.request.as_ref()?;
        (*media == self.media_type).then_some(value)
    }

    /// Only a matching MessagePack binding passes the guard for `Other`.
    pub(in crate::generators::rust) fn messagepack_value<'a>(
        &self,
        http: Option<&'a HttpOperation<'a>>,
    ) -> &'a crate::generators::messagepack::Value<'a> {
        self.messagepack_binding(http)
            .expect("unrecognized request media rejected by emit_request_guard")
    }
}

fn unsupported_part(part: &MultipartPart) -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(Rust {
        Error::UnsupportedMultipartPart { name: $S(&part.wire_name), media_type: $S(&part.content_type) }
    })
}

pub(in crate::generators::rust) fn emit_request_guard<'a>(
    b: &mut CodeBlockBuilder,
    plan: &OpPlan<'_>,
    body: Option<&'a BodyBinding>,
    messagepack: Option<&HttpOperation<'_>>,
) -> Result<RequestBodyDisposition<'a>, SigilStitchError> {
    let Some(binding) = body else {
        return Ok(RequestBodyDisposition::Send(None));
    };
    let error = match &binding.encoding {
        BodyEncoding::Multipart if !binding.multipart_supported => {
            sigil_quote!(Rust { Error::UnsupportedMultipartBody })?
        }
        BodyEncoding::Multipart => {
            let Some(part) = binding.multipart_parts.iter().find(|part| {
                part.required && part.value_encoding == MultipartValueEncoding::Unsupported
            }) else {
                return Ok(RequestBodyDisposition::Send(body));
            };
            unsupported_part(part)?
        }
        BodyEncoding::Other(media) => {
            if binding.messagepack_binding(messagepack).is_some() {
                return Ok(RequestBodyDisposition::Send(body));
            }
            sigil_quote!(Rust { Error::UnsupportedRequestMediaType($S(media)) })?
        }
        BodyEncoding::Json
        | BodyEncoding::FormUrlEncoded
        | BodyEncoding::Xml
        | BodyEncoding::TextPlain
        | BodyEncoding::OctetStream => return Ok(RequestBodyDisposition::Send(body)),
    };
    let name = binding.var_name.as_str();
    if binding.required {
        let params = plan
            .path_params
            .iter()
            .chain(&plan.query_params)
            .chain(&plan.header_params);
        b.add_code(sigil_quote!(Rust {
            let _ = self.client;
            $for(param in params) { let _ = $N(param.var_name.as_str()); }
            let _ = $N(name);
            Err($C(error))
        })?);
        Ok(RequestBodyDisposition::Reject)
    } else {
        b.add_code(sigil_quote!(Rust {
            if $N(name).is_some() {
                return Err($C(error));
            }
        })?);
        Ok(RequestBodyDisposition::Send(None))
    }
}

// Only the legacy single-field API renders early. Built-in transports compose
// the same expressions into their request before rendering the file.
fn render_multipart_expr(expr: Result<CodeBlock, SigilStitchError>) -> String {
    // Standalone rendering adds a final newline; this public API returns an
    // expression, not a complete line. The built-in emitters keep CodeBlock.
    expr.and_then(|expr| expr.render_standalone(&Rust::new(), 100))
        .expect("standalone multipart expression renders")
        .trim_end()
        .to_owned()
}

fn multipart_text_expr(
    input: CodeBlock,
    encoding: MultipartValueEncoding,
    required: bool,
) -> Result<CodeBlock, SigilStitchError> {
    match encoding {
        MultipartValueEncoding::Text => sigil_quote!(RustLang { $C(input).to_string() }),
        MultipartValueEncoding::Json => {
            // An optional field is already borrowed in its `if let` guard.
            let reference = if required {
                sigil_quote!(RustLang { &$C(input) })?
            } else {
                input
            };
            sigil_quote!(RustLang { serde_json::to_string($C(reference)).map_err(Error::Serialize)? })
        }
        MultipartValueEncoding::Unsupported => {
            unreachable!("unsupported multipart parts are emitted before value expressions")
        }
    }
}

pub fn text_field_expr(base: &str, part: &MultipartPart) -> String {
    let field = FieldNames::default().allocate(&part.wire_name);
    let input = sigil_quote!(RustLang { $N(base).$N(field) }).expect("multipart field builds");
    render_multipart_expr(multipart_text_expr(input, part.value_encoding, true))
}

pub fn binary_field_expr(base: &str, part: &MultipartPart) -> String {
    format!("{base}.{}.data.clone()", rust_field_name(&part.wire_name))
}

pub fn optional_text_field_expr(value: &str, part: &MultipartPart) -> String {
    let input = sigil_quote!(RustLang { $N(value) }).expect("optional multipart value builds");
    render_multipart_expr(multipart_text_expr(input, part.value_encoding, false))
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
    // Compatibility entry point for external infallible renderers.
    try_emit_multipart_parts(b, body, parts, render).expect("multipart parts build")
}

pub(in crate::generators::rust) fn try_emit_multipart_parts(
    b: &mut CodeBlockBuilder,
    body: &str,
    parts: &[MultipartPart],
    render: impl Fn(&MultipartPart, MultipartValue) -> CodeBlock,
) -> Result<(), SigilStitchError> {
    let mut names = FieldNames::default();
    for part in parts {
        let field = names.allocate(&part.wire_name);
        if part.value_encoding == MultipartValueEncoding::Unsupported {
            let error = unsupported_part(part)?;
            b.add_code(if part.required {
                sigil_quote!(RustLang { return Err($C(error)); })?
            } else {
                sigil_quote!(RustLang {
                    if $N(body).$N(field).is_some() {
                        return Err($C(error));
                    }
                })?
            });
            continue;
        }
        let input = if part.required {
            sigil_quote!(RustLang { $N(body).$N(&field) })
        } else {
            sigil_quote!(RustLang { value })
        }?;
        let value = if part.is_binary {
            MultipartValue::File {
                data: sigil_quote!(RustLang { $C(input.clone()).data.clone() })?,
                filename: sigil_quote!(RustLang { $C(input).filename_or_default($S(&part.default_filename)).to_string() })?,
            }
        } else {
            MultipartValue::Text(multipart_text_expr(
                input,
                part.value_encoding,
                part.required,
            )?)
        };
        let push = render(part, value);
        b.add_code(if part.required {
            push
        } else {
            sigil_quote!(RustLang {
                if let Some(value) = &$N(body).$N(field) {
                    $C(push)
                }
            })?
        });
    }
    Ok(())
}

pub fn response_needs_bytes(typed_responses: &[TypedResponse]) -> bool {
    typed_responses
        .iter()
        .any(|tr| matches!(tr.decoding, ResponseDecoding::OctetStream))
}

/// Compatibility helper for custom backends that supply their own Rust expression.
/// Built-in clients keep identifiers structured through parameter emission.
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
) -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(RustLang {
        $if(appends_query || !path_params.is_empty()) {
            let mut path = $S(wire_path).to_string();
        } $else {
            let path = $S(wire_path).to_string();
        }
        $for(binding in path_params) {
            $let(placeholder = format!("{{{}}}", binding.param.name));
            $let(value = binding.text(&binding.var_name)?);
            path = path.replace($S(placeholder), &$C(value));
        }
    })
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
            let $if(mutable) { mut result } $else { result } = $N(response_type)$L(" { status_code, headers: response_headers")$for(field_name in &field_names) { $L(", ")$N(*field_name)$L(": None") }$L(" }");
        })
        .expect("response result initializer builds"),
    );
}

pub fn emit_empty_result_init(b: &mut CodeBlockBuilder, response_type: &str) {
    b.add_code(
        sigil_quote!(RustLang {
            let result = $N(response_type)$L(" { status_code, headers: response_headers }");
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
        messagepack: Option<&HttpOperation<'_>>,
        adapters: &AdapterNames,
        read_body: CodeBlock,
    ) -> Result<(), SigilStitchError> {
        b.add_code(sigil_quote!(Rust { let status_code = resp.status().as_u16(); })?);
        b.add_code(response_headers_init());
        let negotiated = messagepack.filter(|http| !http.responses.is_empty());
        let head = plan.op.method.eq_ignore_ascii_case("head");
        if !head && negotiated.is_some() {
            b.add_code(messagepack::http_content_type()?);
        }
        let decode = |status: &str, default: CodeBlock| match negotiated
            .and_then(|http| http.responses.get(status))
        {
            Some(representations) => {
                messagepack::http_response_body(representations, default, adapters)
            }
            None => Ok(default),
        };

        let responses = &plan.typed_responses;
        // HEAD can advertise the same representations as GET. Keep the
        // public success fields, but do not read or decode a body for them.
        let decode_success = !head && responses.iter().any(|r| !is_bodyless_status(&r.status));
        // A failed read is still an HTTP failure once the status and headers
        // are known. Never substitute an empty payload for missing bytes.
        let body = self.error_match_with(&plan.error_responses, &decode)?;
        let raw_body = match self {
            Self::Borrowed => sigil_quote!(Rust { body_bytes.to_vec() })?,
            Self::Slice => sigil_quote!(Rust { body_bytes })?,
        };
        let failure_bytes = if decode_success {
            b.add_code(sigil_quote!(Rust { let bytes = $C(read_body); })?);
            sigil_quote!(Rust { bytes })?
        } else {
            read_body
        };
        // Quoting this guard directly renders the negation as `if!`.
        b.begin_control_flow("if !(200..300).contains(&status_code)", ());
        b.add_code(sigil_quote!(Rust {
            let (raw_body, body) = match $C(failure_bytes) {
                Ok(body_bytes) => {
                    let body = $C(body);
                    (Some($C(raw_body)), body)
                }
                Err(error) => (None, Err(error)),
            };
        })?);
        // A quoted struct literal in a let statement drops the semicolon.
        b.begin_control_flow("let response = crate::error::HttpFailure", ())
            .add_code(sigil_quote!(Rust {
                operation_id: $S(plan.operation_id()),
                status_code,
                headers: response_headers,
                raw_body,
                body,
            })?)
            .end_control_flow_with_semicolon();
        b.add_code(sigil_quote!(Rust { return Err(Error::Http(Box::new(response))); })?);
        b.end_control_flow();
        if decode_success {
            b.add_code(sigil_quote!(Rust { let body_bytes = bytes?; })?);
            emit_result_init_with_binding(
                b,
                &plan.response_type,
                responses,
                ResultBinding::Mutable,
            );
            b.add_code(self.success_match_with(responses, &plan.op.responses, &decode)?);
        } else if responses.is_empty() {
            emit_empty_result_init(b, &plan.response_type);
        } else {
            emit_result_init_with_binding(
                b,
                &plan.response_type,
                responses,
                ResultBinding::Immutable,
            );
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
        decode: &dyn Fn(&str, CodeBlock) -> Result<CodeBlock, SigilStitchError>,
    ) -> Result<CodeBlock, SigilStitchError> {
        let mut seen = HashSet::new();
        let responses: Vec<&TypedResponse> = responses
            .iter()
            .filter(|tr| !is_bodyless_status(&tr.status))
            .filter(|tr| seen.insert((tr.status.as_str(), tr.field_name.as_str())))
            .collect();
        let has_2xx = responses
            .iter()
            .any(|tr| tr.status.eq_ignore_ascii_case("2XX"));
        let mut arms = Vec::with_capacity(responses.len() + 1);
        // Never let a wildcard decoder override a bodyless response.
        if has_2xx {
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
        responses: &[ErrorResponse],
        decode: &dyn Fn(&str, CodeBlock) -> Result<CodeBlock, SigilStitchError>,
    ) -> Result<CodeBlock, SigilStitchError> {
        let mut exact = Vec::new();
        let mut ranges = Vec::new();
        let mut default = None;
        let mut has_304 = false;
        let mut range_3xx = None;
        for er in responses {
            let status = er.status.as_str();
            if status.eq_ignore_ascii_case("default") {
                default.get_or_insert(er);
            } else if let Ok(code) = status.parse::<u16>() {
                if code == 304 {
                    has_304 = true;
                }
                exact.push((exact_status_pattern(code), er));
            } else if let [first, rest @ ..] = status.as_bytes()
                && first.is_ascii_digit()
                && rest.eq_ignore_ascii_case(b"XX")
            {
                let prefix = &status[..1];
                if prefix == "3" {
                    range_3xx = Some(er);
                }
                ranges.push((range_status_pattern(prefix), er));
            }
        }
        // Only guard a wildcard that would actually decode 304. A bodyless
        // 3XX owns it even when the less specific default declares content.
        let skip_304 = !has_304
            && range_3xx
                .or(default)
                .is_some_and(|er| er.decoding.is_some());
        let decode_error_body = |er: &ErrorResponse| -> Result<CodeBlock, SigilStitchError> {
            let default_value = self.decode(er.decoding.as_ref());
            let value = if er.decoding.is_some() {
                decode(&er.status, default_value)?
            } else {
                default_value
            };
            sigil_quote!(Rust { $C(value).map(crate::error::ErrorBody::$N(er.variant_name.as_str())) })
        };
        let mut arms = Vec::new();
        if skip_304 {
            arms.push(sigil_quote!(Rust { 304 => Ok(crate::error::ErrorBody::Unexpected), })?);
        }
        for (pattern, er) in exact.into_iter().chain(ranges) {
            let value = decode_error_body(er)?;
            arms.push(sigil_quote!(Rust { $C(pattern) => $C(value), })?);
        }
        let fallback = match default {
            Some(er) => decode_error_body(er)?,
            None => sigil_quote!(Rust { Ok(crate::error::ErrorBody::Unexpected) })?,
        };
        if arms.is_empty() {
            return Ok(fallback);
        }
        sigil_quote!(Rust {
            match status_code {
                $C_each(arms)
                _ => $C(fallback),
            }
        })
    }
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
    fn error_payload_names_are_global_and_reused_by_each_tag() {
        let input = r#"openapi: 3.1.0
info: {title: Catalog, version: '1'}
paths:
  /a-products:
    get:
      operationId: getItem
      tags: [products, catalog]
      responses:
        '404': {description: Missing}
  /b-catalog:
    get:
      operationId: get_item
      tags: [catalog]
      responses:
        '404': {description: Missing}
"#;
        let ir =
            crate::ir::lower::lower(crate::parser::parse_content_yaml(input).unwrap()).unwrap();
        let inputs = RequestInputPlan::empty();
        let plans = plan_operations(
            HttpTypes::default_for(&ir),
            &inputs,
            HttpFormatMode::JsonOnly,
        );
        let tags = group_by_tag(&plans);
        assert_eq!(
            tags["products"][0].error_responses[0].variant_name,
            "GetItemNotFound"
        );
        assert_eq!(
            tags["catalog"][0].error_responses[0].variant_name,
            "GetItemNotFound"
        );
        assert_eq!(
            tags["catalog"][1].error_responses[0].variant_name,
            "GetItemNotFound2"
        );
        assert_eq!(tags["catalog"][1].operation_id(), "get_item");
        let body = error_body(&ir, &plans).unwrap();
        assert_rendered!(
            Rust::new(),
            width = 100,
            body,
            r#"#[derive(Debug)]
#[non_exhaustive]
pub enum ErrorBody {
    GetItemNotFound(()),
    GetItemNotFound2(()),
    /// No declared payload applies. The original bytes remain on the HTTP response.
    Unexpected,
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
            MultipartPart {
                content_type: "application/x-custom".into(),
                ..part("self_", false, MultipartValueEncoding::Unsupported)
            },
            part("try", false, MultipartValueEncoding::Json),
        ];
        assert_eq!(
            text_field_expr("body", &parts[0]),
            "serde_json::to_string(&body.r#box).map_err(Error::Serialize)?"
        );
        assert_eq!(
            optional_text_field_expr("value", &parts[3]),
            "serde_json::to_string(value).map_err(Error::Serialize)?"
        );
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
            r#"push("box", serde_json::to_string(&body.r#box).map_err(Error::Serialize)?);
push("self", body.self_.to_string());
if body.self_2.is_some() {
    return Err(Error::UnsupportedMultipartPart {
        name: "self_", media_type: "application/x-custom"
    });
}
if let Some(value) = &body.r#try {
    push("try", serde_json::to_string(value).map_err(Error::Serialize)?);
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
        let payload = HttpTypes::default_for(&ir).value_type(
            &IrTypeExpr::Map(Box::new(IrTypeExpr::Named(
                "VeryLongErrorPayloadModelNameThatFillsTheRenderWidth".to_string(),
            ))),
            HttpTypeSite::ErrorBody,
        );
        let block = sigil_quote!(RustLang {
            $T(payload)
        })
        .expect("semantic map payload test builds");

        assert_rendered!(
            Rust::new(),
            width = 100,
            block,
            "std::collections::HashMap<String, crate::models::VeryLongErrorPayloadModelNameThatFillsTheRenderWidth>\n",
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
            "let mut result = ItemResponse { status_code, headers: response_headers, data: None };\n",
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
            "let result = ItemResponse { status_code, headers: response_headers, data: None };\n",
        );
    }

    #[test]
    fn wildcard_decoders_skip_bodyless_statuses() {
        let success_responses = vec![TypedResponse {
            status: "2XX".to_string(),
            field_name: "ok".to_string(),
            rust_type: "String".to_string(),
            decoding: ResponseDecoding::Json,
        }];
        let success = ResponseBodyBytes::Borrowed
            .success_match_with(&success_responses, &[], &|_, _| {
                Ok(sigil_quote!(Rust { decode() }).unwrap())
            })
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
            .error_match_with(&error_responses, &|_, _| {
                Ok(sigil_quote!(Rust { decode() }).unwrap())
            })
            .expect("error match builds");
        assert_rendered!(
            Rust::new(),
            width = 140,
            err_get,
            r#"match status_code {
    304 => Ok(crate::error::ErrorBody::Unexpected),
    404 => Ok::<(), Error>(()).map(crate::error::ErrorBody::NotFound),
    300..=399 => decode().map(crate::error::ErrorBody::Redirect),
    400..=499 => Ok::<(), Error>(()).map(crate::error::ErrorBody::ClientError),
    _ => Ok(crate::error::ErrorBody::Unexpected),
}
"#,
        );

        let responses = [
            ErrorResponse {
                status: "default".to_string(),
                variant_name: "Default".to_string(),
                rust_type: TypeName::primitive("String"),
                decoding: Some(ResponseDecoding::Json),
            },
            ErrorResponse {
                status: "3XX".to_string(),
                variant_name: "Redirect".to_string(),
                rust_type: TypeName::primitive("()"),
                decoding: None,
            },
        ];
        let bodyless_range = ResponseBodyBytes::Borrowed
            .error_match_with(&responses, &|_, _| {
                Ok(sigil_quote!(Rust { decode() }).unwrap())
            })
            .expect("bodyless redirect range builds");
        assert_rendered!(
            Rust::new(),
            width = 140,
            bodyless_range,
            r#"match status_code {
    300..=399 => Ok::<(), Error>(()).map(crate::error::ErrorBody::Redirect),
    _ => decode().map(crate::error::ErrorBody::Default),
}
"#,
        );
    }
}
