//! Sigil-stitch emit for TypeScript API class files.
//!
//! Produces one `FileSpec` per tag containing:
//! - request interfaces (one per operation that has parameters)
//! - `{Tag}ApiInterface` — structural callable properties with named parameters
//! - `{Tag}Api` class extending `BaseAPI` with constructor + real Raw +
//!   convenience methods
//!
//! # Import tracking
//!
//! Every named reference (model types, runtime wrappers) is routed through a
//! structural [`TypeName`] (via `importable` for runtime-value symbols like
//! `BaseAPI` / `JSONApiResponse`, `importable_type` for pure TS types like
//! `Configuration`). Callable parameter and return types remain structural
//! through rendering. Object-literal fragments like `{ status: 200 }` still
//! use a bounded `TypeName::raw` escape hatch.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::multipart::{MultipartValueEncoding, multipart_parts_for_request_body};
use crate::generators::parameter_names::camel_stem;
use crate::generators::request_inputs::{RequestInputPlan, request_input_for_operation};
use crate::generators::response_headers::{
    ResponseHeaderPlan, ResponseHeaderValueKind, collect_response_headers,
    unique_response_header_accessor_names, unique_response_header_accessor_names_with_used,
};
use crate::generators::response_names::response_entry_kind as response_detail_kind;
use crate::generators::type_application;
use crate::generators::{ArtifactKind, GeneratorError};
use crate::ir::types::{
    IrOperation, IrParameter, IrRequestBody, IrResponse, IrSpec, IrTypeExpr,
    ParameterLocation as IrParameterLocation,
};
use heck::{ToLowerCamelCase as _, ToPascalCase as _};
use sigil_stitch::code_block::{Arg, CodeBlock};
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::RendererLang;
use sigil_stitch::lang::typescript::TypeScript;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::field_spec::FieldSpec;
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::modifiers::{TypeKind, Visibility};
use sigil_stitch::spec::parameter_spec::ParameterSpec;
use sigil_stitch::spec::type_spec::TypeSpec;
use sigil_stitch::spec::where_spec::{CallableParam, CallableParamPresence};
use sigil_stitch::type_name::TypeName;

use super::plan::{Direction, Scope, TypeScriptPlan};
use super::sigil_emit::EmitFlags;

const RUNTIME_MOD: &str = "../runtime/runtime";

/// Lower every tag in the IR spec into a sigil-rendered API class `FileInfo`.
pub fn generate_api_files(
    ir: &IrSpec,
    property_naming_camel_case: bool,
    request_inputs: &RequestInputPlan,
    ts: &TypeScript,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let plan = TypeScriptPlan::new(
        ir,
        EmitFlags {
            property_naming_camel_case,
            ..EmitFlags::default()
        },
    );
    generate_api_files_with_plan(ir, request_inputs, &plan, ts)
}

pub(super) fn generate_api_files_with_plan(
    ir: &IrSpec,
    request_inputs: &RequestInputPlan,
    plan: &TypeScriptPlan<'_>,
    ts: &TypeScript,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let header = super::project_files::render_file_header(&ir.info);
    let by_tag = group_by_tag(&ir.operations);
    let property_naming_camel_case = plan.flags().property_naming_camel_case;

    let mut files = Vec::with_capacity(by_tag.len());
    for (tag, ops) in &by_tag {
        let file_spec = emit_api_file(
            tag,
            ops,
            ir,
            property_naming_camel_case,
            request_inputs,
            plan,
            ts,
        )
        .map_err(|source| {
            GeneratorError::emission(ArtifactKind::Api, format!("{tag} API"), source)
        })?;
        let body = file_spec
            .with_lang(super::layout::TypeScript::from(ts.clone()))
            .render(100)
            .map_err(|source| {
                GeneratorError::emission(ArtifactKind::Api, format!("{tag} API"), source)
            })?;
        let filename = format!("{}Api.ts", tag.to_pascal_case());
        let content = format!("{header}{body}");
        files.push(FileInfo::api(filename, content));
    }

    Ok(files)
}

/// Exported symbols from a single `{Tag}Api.ts` file, split into type-only
/// and value entries so the `apis/index.ts` barrel can emit
/// `export type { ... }` and `export { ClassName }` separately.
#[derive(Debug, Clone)]
pub struct ApiFileExports {
    pub filename_base: String,
    pub type_names: Vec<String>,
    pub value_names: Vec<String>,
}

/// Enumerate, per tag, the symbols that [`generate_api_files`] emits so
/// callers can build a named-export barrel instead of `export *`.
///
/// The ordering mirrors emission: per-op request interface (when present),
/// per-op raw-response alias, then `{Tag}ApiInterface`; the class goes into
/// `value_names`.
pub fn collect_api_file_exports(ir: &IrSpec) -> Vec<ApiFileExports> {
    let by_tag = group_by_tag(&ir.operations);
    let mut out = Vec::with_capacity(by_tag.len());
    for (tag, ops) in &by_tag {
        let class_name = format!("{}Api", tag.to_pascal_case());
        let interface_name = format!("{}Interface", class_name);

        let mut type_names = Vec::new();
        let mut value_names = vec![class_name.clone()];
        for op in ops {
            if !op.parameters.is_empty() || op.request_body.is_some() {
                type_names.push(format!(
                    "Api{}Request",
                    op.operation_id.to_lower_camel_case().to_pascal_case()
                ));
            }
            type_names.push(raw_response_alias_name(op));
            type_names.push(error_detail_alias_name(op));
            value_names.push(error_class_name(op));
        }
        type_names.push(interface_name);

        out.push(ApiFileExports {
            filename_base: class_name.clone(),
            type_names,
            value_names,
        });
    }
    out
}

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

fn emit_api_file(
    tag: &str,
    ops: &[&IrOperation],
    ir: &IrSpec,
    property_naming_camel_case: bool,
    request_inputs: &RequestInputPlan,
    plan: &TypeScriptPlan<'_>,
    ts: &TypeScript,
) -> Result<FileSpec, SigilStitchError> {
    let class_name = format!("{}Api", tag.to_pascal_case());
    let interface_name = format!("{}Interface", class_name);

    let mut fb = FileSpec::builder_with(&format!("{}.ts", class_name), ts.clone());

    // The interface and every use of a request field share one allocation.
    let requests: Vec<_> = ops.iter().map(|op| RequestFields::new(op)).collect();
    for request in &requests {
        if let Some(req_iface) = build_request_interface(request, request_inputs, plan) {
            fb = fb.add_type(req_iface);
        }
    }

    // Per-operation raw response type aliases — emit each union member on its
    // own line so readers can scan each `Wrapper & { status: N }` pair without
    // the pretty printer splitting intersections across lines.
    fb = fb.add_code(build_response_aliases_block(ops, plan)?);
    for accessor in build_success_header_accessors(ops, ir)? {
        fb = fb.add_function(accessor);
    }
    for (detail_alias, error_class) in build_error_types(ops, ir, plan)? {
        fb = fb.add_code(detail_alias);
        fb = fb.add_type(error_class);
    }

    fb = fb.add_type(build_api_interface(&interface_name, ops, plan)?);

    // ApiClass stays structural so modifiers / docs / constructor delegation
    // use sigil's machinery.
    fb = fb.add_type(build_api_class(
        &class_name,
        &interface_name,
        &requests,
        ir,
        property_naming_camel_case,
        plan,
    )?);

    fb.build()
}

/// Name of the exported type alias holding the raw (wrapped) response union
/// for a given operation. E.g. `updatePet` → `UpdatePetRawResponse`.
fn raw_response_alias_name(op: &IrOperation) -> String {
    format!(
        "{}RawResponse",
        op.operation_id.to_lower_camel_case().to_pascal_case()
    )
}

fn error_class_name(op: &IrOperation) -> String {
    format!(
        "{}Error",
        op.operation_id.to_lower_camel_case().to_pascal_case()
    )
}

fn error_detail_alias_name(op: &IrOperation) -> String {
    format!("{}Detail", error_class_name(op))
}

/// Emit one `export type {OpId}RawResponse = | A | B | C;` block per op.
/// Each member is a `%T` slot so imports still flow through the collector,
/// and each sits on its own line so intersections (`Wrapper & { status: N }`)
/// stay intact.
fn build_response_aliases_block(
    ops: &[&IrOperation],
    plan: &TypeScriptPlan<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let mut cb = CodeBlock::builder();
    for op in ops {
        let alias = raw_response_alias_name(op);
        let members = raw_response_members(op, plan);
        let alias_block = if members.len() == 1 {
            let member = members.into_iter().next().unwrap();
            sigil_quote!(TypeScript {
                export type $N(alias.as_str()) = $T(member);
            })
        } else {
            sigil_quote!(TypeScript {
                export type $N(alias.as_str()) =
                $L("  | ")$for(member in &members; separator = "\n  | ") { ($T((*member).clone())) };
            })
        }?;
        cb.add_code(alias_block);
    }
    cb.build()
}

fn build_success_header_accessors(
    ops: &[&IrOperation],
    ir: &IrSpec,
) -> Result<Vec<FunSpec>, SigilStitchError> {
    let mut accessors = Vec::new();
    let mut used_accessor_names = HashSet::new();
    for op in ops {
        let alias = raw_response_alias_name(op);
        let headers = collect_response_headers(
            op.responses
                .iter()
                .filter(|response| is_success_status(&response.status)),
            ir,
        );
        let function_names = unique_response_header_accessor_names_with_used(
            &headers,
            |wire_name| {
                format!(
                    "get{}{}Header",
                    op.operation_id.to_lower_camel_case().to_pascal_case(),
                    wire_name.to_pascal_case()
                )
            },
            &mut used_accessor_names,
        );
        for (header, function_name) in headers.iter().zip(function_names) {
            accessors.push(build_ts_header_accessor(
                &function_name,
                Some(ParameterSpec::of("response", TypeName::primitive(&alias))),
                header,
                "response.headers",
                true,
            )?);
        }
    }
    Ok(accessors)
}

fn build_error_types(
    ops: &[&IrOperation],
    ir: &IrSpec,
    plan: &TypeScriptPlan<'_>,
) -> Result<Vec<(CodeBlock, TypeSpec)>, SigilStitchError> {
    let mut error_types = Vec::new();
    for op in ops {
        let detail_alias = error_detail_alias_name(op);
        let class_name = error_class_name(op);
        let error_responses: Vec<&IrResponse> = op
            .responses
            .iter()
            .filter(|resp| !is_success_status(&resp.status))
            .collect();
        let detail_alias_block =
            build_error_detail_alias_block(&detail_alias, &error_responses, plan)?;
        let error_class = build_error_class(&class_name, &detail_alias, op, ir)?;
        error_types.push((detail_alias_block, error_class));
    }
    Ok(error_types)
}

fn build_error_detail_alias_block(
    detail_alias: &str,
    error_responses: &[&IrResponse],
    plan: &TypeScriptPlan<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let mut cb = CodeBlock::builder();
    let mut used = HashSet::new();
    let mut members = Vec::new();
    for resp in error_responses {
        let kind = unique_ts_name(&response_detail_kind(&resp.status), &mut used);
        let status_ty = resp
            .status
            .parse::<u16>()
            .ok()
            .map(|n| n.to_string())
            .unwrap_or_else(|| "number".to_string());
        members.push((kind, status_ty, response_value_type(resp, plan)));
    }
    members.push((
        "unexpected".to_string(),
        "number".to_string(),
        TypeName::primitive("Blob"),
    ));
    cb.add("export type %L =", detail_alias);
    let union = members.len() > 1;
    if union {
        cb.add("\n%>", ());
    } else {
        cb.add(" ", ());
    }
    for (index, (kind, status, value)) in members.into_iter().enumerate() {
        if index > 0 {
            cb.add_line();
        }
        if union {
            cb.add("| ", ());
        }
        cb.add("{\n%>", ());
        // Union object members align two columns after the pipe.
        let pad = if union { "  " } else { "" };
        cb.add(
            "%Lkind: %S;\n%Lstatus: %L;\n%Lraw: Response;\n%Lvalue(): Promise<%T>;\n%<%L}",
            vec![
                Arg::Literal(pad.into()),
                Arg::StringLit(kind),
                Arg::Literal(pad.into()),
                Arg::Literal(status),
                Arg::Literal(pad.into()),
                Arg::Literal(pad.into()),
                Arg::TypeName(value),
                Arg::Literal(if union { "  " } else { "" }.into()),
            ],
        );
    }
    if union {
        cb.add("%<", ());
    }
    cb.add(";\n", ());
    cb.build()
}

fn build_error_class(
    class_name: &str,
    detail_alias: &str,
    op: &IrOperation,
    ir: &IrSpec,
) -> Result<TypeSpec, SigilStitchError> {
    let constructor_body = sigil_quote!(TypeScript {
        super(response, msg);
        this.detail = detail;
    })?;
    let default_message = sigil_quote!(TypeScript {
        $S("Response returned an error code")
    })?;
    let constructor = FunSpec::builder("constructor")
        .is_constructor()
        .add_param(ParameterSpec::of(
            "response",
            TypeName::primitive("Response"),
        ))
        .add_param(ParameterSpec::of(
            "detail",
            TypeName::primitive(detail_alias),
        ))
        .add_param(
            ParameterSpec::builder("msg", TypeName::primitive(""))
                .default_value(default_message)
                .build()?,
        )
        .body(constructor_body)
        .build()?;

    let mut class = TypeSpec::builder(class_name, TypeKind::Class)
        .visibility(Visibility::Public)
        .extends(rt_value("ResponseError"))
        .add_field(
            FieldSpec::builder("detail", TypeName::primitive(detail_alias))
                .is_readonly()
                .build()?,
        )
        .add_method(constructor);

    let headers = collect_response_headers(
        op.responses
            .iter()
            .filter(|response| !is_success_status(&response.status)),
        ir,
    );
    let method_names = unique_response_header_accessor_names(&headers, |wire_name| {
        format!("get{}Header", wire_name.to_pascal_case())
    });
    for (header, method_name) in headers.iter().zip(method_names) {
        class = class.add_method(build_ts_header_accessor(
            &method_name,
            None,
            header,
            "this.response.headers",
            false,
        )?);
    }

    class.build()
}

fn build_ts_header_accessor(
    name: &str,
    parameter: Option<ParameterSpec>,
    header: &ResponseHeaderPlan,
    headers_expr: &str,
    exported: bool,
) -> Result<FunSpec, SigilStitchError> {
    let mut accessor = FunSpec::builder(name)
        .returns(vec![TypeName::union(vec![
            ts_header_type(header.value_kind),
            TypeName::primitive("undefined"),
        ])])
        .body(ts_header_body(header, headers_expr)?);
    if let Some(parameter) = parameter {
        accessor = accessor.add_param(parameter);
    }
    if exported {
        accessor = accessor.visibility(Visibility::Public);
    }
    accessor.build()
}

fn ts_header_type(kind: ResponseHeaderValueKind) -> TypeName {
    match kind {
        ResponseHeaderValueKind::String => TypeName::primitive("string"),
        ResponseHeaderValueKind::Integer | ResponseHeaderValueKind::Number => {
            TypeName::primitive("number")
        }
        ResponseHeaderValueKind::Boolean => TypeName::primitive("boolean"),
    }
}

fn ts_header_body(
    header: &ResponseHeaderPlan,
    headers_expr: &str,
) -> Result<CodeBlock, SigilStitchError> {
    let wire_name = header.wire_name.as_str();
    let integer_regex = r"/^[+-]?\d+$/";
    let number_regex = r"/^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/";
    match header.value_kind {
        ResponseHeaderValueKind::String => sigil_quote!(TypeScript {
            return $L(headers_expr).get($S(wire_name)) ?? undefined;
        }),
        ResponseHeaderValueKind::Integer => sigil_quote!(TypeScript {
            const value = $L(headers_expr).get($S(wire_name));
            if (value === null || !$L(integer_regex).test(value)) {
                return undefined;
            }
            const parsed = Number(value);
            return Number.isSafeInteger(parsed) ? parsed : undefined;
        }),
        ResponseHeaderValueKind::Number => sigil_quote!(TypeScript {
            const value = $L(headers_expr).get($S(wire_name));
            if (value === null || !$L(number_regex).test(value)) {
                return undefined;
            }
            const parsed = Number(value);
            return Number.isFinite(parsed) ? parsed : undefined;
        }),
        ResponseHeaderValueKind::Boolean => sigil_quote!(TypeScript {
            const value = $L(headers_expr).get($S(wire_name));
            if (value === $S("true")) {
                return true;
            }
            if (value === $S("false")) {
                return false;
            }
            return undefined;
        }),
    }
}

/// Compute the deduplicated list of union members for an operation's raw
/// response type (wrapper intersected with status literal).
fn raw_response_members(op: &IrOperation, plan: &TypeScriptPlan<'_>) -> Vec<TypeName> {
    let mut members: Vec<TypeName> = Vec::new();
    let mut any_body = false;
    let mut has_default = false;

    for resp in op
        .responses
        .iter()
        .filter(|resp| is_success_status(&resp.status))
    {
        if resp.status.eq_ignore_ascii_case("default") {
            has_default = true;
        }
        let kind = classify_response(resp, plan);
        if !matches!(kind, ResponseKind::None) {
            any_body = true;
        }
        members.push(raw_response_member(resp, &kind));
    }
    if !has_default {
        let (_, member) = fallback_response(any_body);
        members.push(member);
    }

    if members.is_empty() {
        return vec![rt_value("VoidApiResponse")];
    }
    dedup_union_members(members)
}

// ============================================================================
// Request interfaces
// ============================================================================

fn build_request_interface(
    request: &RequestFields<'_>,
    request_inputs: &RequestInputPlan,
    plan: &TypeScriptPlan<'_>,
) -> Option<TypeSpec> {
    let op = request.op;
    let has_params = !op.parameters.is_empty() || op.request_body.is_some();
    if !has_params {
        return None;
    }

    let interface_name = request_interface_name(op);
    let mut tb =
        TypeSpec::builder(&interface_name, TypeKind::Interface).visibility(Visibility::Public);

    for (param, name) in &request.params {
        tb = tb.add_field(build_param_field(param, name, plan));
    }
    if let Some((rb, name)) = &request.body {
        tb = tb.add_field(build_body_field(op, rb, name, request_inputs, plan));
    }

    tb.build().ok()
}

fn build_param_field(param: &IrParameter, name: &str, plan: &TypeScriptPlan<'_>) -> FieldSpec {
    let ty = plan.value(&param.type_expr, Scope::api()).public_type();
    let mut fb = FieldSpec::builder(name, ty);
    if !param.required {
        fb = fb.is_optional();
    }
    if let Some(desc) = &param.description {
        fb = fb.doc(desc);
    }
    fb.build().expect("FieldSpec builds")
}

/// Choose the preferred media type from a request body, matching
/// `build_body_field`'s type-selection logic so the emitted `Content-Type`
/// agrees with the schema we typed the body as. Prefers `application/json`
/// if declared, otherwise the first media type in spec order.
fn preferred_request_media_type(rb: &IrRequestBody) -> Option<String> {
    pick_media_type(&rb.content, |media_type| {
        media_type_base(media_type) == "application/json"
    })
    .or_else(|| pick_media_type(&rb.content, is_json_media_type))
    .or_else(|| {
        pick_media_type(&rb.content, |media_type| {
            media_type_base(media_type) == "multipart/form-data"
        })
    })
    .or_else(|| {
        pick_media_type(&rb.content, |media_type| {
            media_type_base(media_type) == "application/x-www-form-urlencoded"
        })
    })
    .or_else(|| pick_media_type(&rb.content, is_xml_media_type))
    .or_else(|| {
        pick_media_type(&rb.content, |media_type| {
            media_type_base(media_type) == "text/plain"
        })
    })
    .or_else(|| {
        pick_media_type(&rb.content, |media_type| {
            media_type_base(media_type) == "application/octet-stream"
        })
    })
    .or_else(|| pick_first_media_type(&rb.content))
}

fn build_body_field(
    op: &IrOperation,
    rb: &IrRequestBody,
    name: &str,
    request_inputs: &RequestInputPlan,
    plan: &TypeScriptPlan<'_>,
) -> FieldSpec {
    let ty = preferred_request_media_type(rb)
        .and_then(|mt| {
            if media_type_base(&mt) == "multipart/form-data" {
                request_input_for_operation(request_inputs, op, &mt).map(|input| {
                    let ts_name = input.name.to_pascal_case();
                    TypeName::importable_type(&format!("../models/{ts_name}"), &ts_name)
                })
            } else {
                rb.content
                    .get(mt.as_str())
                    .map(|expr| plan.value(expr, Scope::api()).public_type())
            }
        })
        .unwrap_or_else(|| TypeName::primitive("unknown"));
    let mut fb = FieldSpec::builder(name, ty);
    if !rb.required {
        fb = fb.is_optional();
    }
    if let Some(desc) = &rb.description {
        fb = fb.doc(desc);
    }
    fb.build().expect("FieldSpec builds")
}

// ============================================================================
// ApiInterface
// ============================================================================

fn build_api_interface(
    interface_name: &str,
    ops: &[&IrOperation],
    plan: &TypeScriptPlan<'_>,
) -> Result<TypeSpec, SigilStitchError> {
    let mut interface =
        TypeSpec::builder(interface_name, TypeKind::Interface).visibility(Visibility::Public);

    for op in ops {
        let method_base = op.operation_id.to_lower_camel_case();
        let raw_name = format!("{}Raw", method_base);

        interface = interface.add_field(
            FieldSpec::builder(&raw_name, api_callable_type(op, raw_return_type(op))).build()?,
        );
        let return_type = type_application(
            TypeName::primitive("Promise"),
            vec![convenience_body_type(op, plan)],
        );
        interface = interface.add_field(
            FieldSpec::builder(&method_base, api_callable_type(op, return_type)).build()?,
        );
    }

    interface.build()
}

fn api_callable_type(op: &IrOperation, return_type: TypeName) -> TypeName {
    let mut parameters = Vec::new();
    if operation_has_params(op) {
        parameters.push(CallableParam::Single {
            name: Some("requestParameters".to_string()),
            type_name: TypeName::primitive(&request_interface_name(op)),
            presence: CallableParamPresence::Required,
        });
    }
    parameters.push(CallableParam::Single {
        name: Some("initOverrides".to_string()),
        type_name: init_overrides_type(),
        presence: CallableParamPresence::Optional,
    });
    TypeName::callable(parameters, vec![return_type])
}

// ============================================================================
// ApiClass
// ============================================================================

fn build_api_class(
    class_name: &str,
    interface_name: &str,
    requests: &[RequestFields<'_>],
    ir: &IrSpec,
    property_naming_camel_case: bool,
    plan: &TypeScriptPlan<'_>,
) -> Result<TypeSpec, SigilStitchError> {
    let mut tb = TypeSpec::builder(class_name, TypeKind::Class)
        .visibility(Visibility::Public)
        .extends(rt_value("BaseAPI"))
        .implements(TypeName::primitive(interface_name))
        .add_method(build_constructor());

    for request in requests {
        tb = tb.add_method(build_raw_method(
            request,
            ir,
            property_naming_camel_case,
            plan,
        )?);
        tb = tb.add_method(build_convenience_method(request.op, plan)?);
    }

    tb.build()
}

fn build_constructor() -> FunSpec {
    let body = sigil_quote!(TypeScript {
        super(configuration ?? $T(rt_value("DefaultConfig")));
    })
    .expect("CodeBlock builds");

    FunSpec::builder("constructor")
        .is_constructor()
        .doc("Initialize the API client")
        .add_param(
            ParameterSpec::builder("configuration?", rt_type("Configuration"))
                .build()
                .expect("ParameterSpec builds"),
        )
        .body(body)
        .build()
        .expect("Constructor FunSpec builds")
}

// ============================================================================
// Raw method — full request body with parameter handling and response dispatch
// ============================================================================

fn build_raw_method(
    request: &RequestFields<'_>,
    ir: &IrSpec,
    property_naming_camel_case: bool,
    plan: &TypeScriptPlan<'_>,
) -> Result<FunSpec, SigilStitchError> {
    let op = request.op;
    let method_base = op.operation_id.to_lower_camel_case();
    let method_name = format!("{}Raw", method_base);

    let mut fb = FunSpec::builder(&method_name).is_async();

    for param in method_param_specs(op) {
        fb = fb.add_param(param);
    }
    fb = fb.returns(vec![raw_return_type(op)]);

    let mut body = CodeBlock::builder();
    emit_required_param_checks(&mut body, request, &method_name, plan)?;
    emit_url_path(&mut body, request)?;
    emit_query_params(&mut body, request)?;
    emit_headers(&mut body, request)?;
    emit_request_body(&mut body, request, ir, property_naming_camel_case, plan)?;
    emit_make_request(&mut body, op)?;
    emit_response_handler(&mut body, op, property_naming_camel_case, plan)?;

    fb = fb.body(body.build()?);

    fb.build()
}

fn request_parameters_access(key: &str) -> Result<CodeBlock, SigilStitchError> {
    // `$N` escapes declaration keywords. A property such as `class` must
    // retain its spelling, so use indexed access for those names.
    if super::codegen::is_js_identifier(key) && !TypeScript::new().reserved_words().contains(&key) {
        sigil_quote!(TypeScript { requestParameters.$N(key) })
    } else {
        sigil_quote!(TypeScript { requestParameters[$S(key)] })
    }
}

/// Group the missing-key checks within `if (...)` at the statement's indentation.
fn missing_request_value(
    access: CodeBlock,
    nullable: bool,
    indent: usize,
) -> Result<CodeBlock, SigilStitchError> {
    use sigil_stitch::code_node::CodeNode;

    let undefined = sigil_quote!(TypeScript { $C(access.clone()) === undefined })?;
    let condition = if nullable {
        undefined.clone()
    } else {
        sigil_quote!(TypeScript { $C(undefined.clone()) || $C(access.clone()) === null })?
    };
    if indent + "if () {".len() + super::layout::fragment_width(&condition)? <= super::layout::WIDTH
    {
        return Ok(condition);
    }

    // Quotes discard boundary newlines inside parentheses. Keep the predicates
    // structured and supply only the continuation indentation here.
    let mut group = sigil_quote!(TypeScript {})?;
    let nodes = group.nodes_mut();
    nodes.extend([CodeNode::Newline, CodeNode::Indent]);
    if nullable {
        nodes.push(CodeNode::Nested(undefined));
    } else {
        nodes.extend([
            CodeNode::Nested(sigil_quote!(TypeScript { $C(undefined) || })?),
            CodeNode::Nested(sigil_quote!(TypeScript { $C(access) === null })?),
        ]);
    }
    nodes.push(CodeNode::Dedent);
    Ok(group)
}

fn emit_required_param_checks(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    request: &RequestFields<'_>,
    method_name: &str,
    plan: &TypeScriptPlan<'_>,
) -> Result<(), SigilStitchError> {
    let mut all_required = request
        .params
        .iter()
        .filter(|(p, _)| p.required)
        .map(|(_, name)| (name.as_str(), false))
        .collect::<Vec<_>>();
    if let Some((rb, name)) = &request.body
        && rb.required
    {
        let nullable = preferred_request_media_type(rb)
            .filter(|media| is_json_media_type(media))
            .and_then(|media| rb.content.get(media.as_str()))
            .is_some_and(|expr| plan.value(expr, Scope::api()).accepts_null());
        all_required.push((name, nullable));
    }

    for (pname, nullable) in all_required {
        let access = sigil_quote!(TypeScript { requestParameters[$S(pname)] })?;
        let condition = missing_request_value(access, nullable, 4)?;
        let missing = if nullable {
            "undefined"
        } else {
            "null or undefined"
        };
        let message =
            format!("Required parameter \"{pname}\" was {missing} when calling {method_name}().");
        let error = super::layout::call(
            sigil_quote!(TypeScript { new $T(rt_value("RequiredError")) })?,
            &[
                sigil_quote!(TypeScript { $S(pname) })?,
                sigil_quote!(TypeScript { $S(message) })?,
            ],
            12,
        )?;
        cb.add_code(sigil_quote!(TypeScript {
            if ($C(condition)) {
                throw $C(error);
            }
        })?);
    }
    Ok(())
}

fn emit_url_path(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    request: &RequestFields<'_>,
) -> Result<(), SigilStitchError> {
    let mut paths = request
        .params
        .iter()
        .filter(|(p, _)| matches!(p.location, IrParameterLocation::Path))
        .peekable();
    let has_path_params = paths.peek().is_some();
    let path = request.op.path.as_str();
    cb.add_code(sigil_quote!(TypeScript {
        $comment("Build path with path parameters")
        $if(has_path_params) {
            let urlPath = $V(path);
        } $else {
            const urlPath = $V(path);
        }
    })?);

    for (p, name) in paths {
        let access = request_parameters_access(name)?;
        let placeholder = format!("{{{}}}", p.name);
        let replacement = super::layout::call(
            sigil_quote!(TypeScript { urlPath.replace })?,
            &[
                sigil_quote!(TypeScript { $V(placeholder) })?,
                sigil_quote!(TypeScript { encodeURIComponent(String($C(access))) })?,
            ],
            4 + "urlPath = ".len() + 1,
        )?;
        cb.add_code(sigil_quote!(TypeScript { urlPath = $C(replacement); })?);
    }
    Ok(())
}

fn emit_query_params(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    request: &RequestFields<'_>,
) -> Result<(), SigilStitchError> {
    cb.add_code(sigil_quote!(TypeScript {
        $comment("Build query parameters")
        const queryParameters: $T(rt_type("HTTPQuery")) = {};
    })?);
    for (p, name) in request
        .params
        .iter()
        .filter(|(p, _)| matches!(p.location, IrParameterLocation::Query))
    {
        let access = request_parameters_access(name)?;
        let key = p.name.as_str();
        cb.add_code(sigil_quote!(TypeScript {
            if ($C(access.clone()) !== undefined) {
                queryParameters[$S(key)] = $C(access);
            }
        })?);
    }
    Ok(())
}

fn emit_headers(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    request: &RequestFields<'_>,
) -> Result<(), SigilStitchError> {
    let headers = if let Some((rb, _)) = &request.body
        && let Some(media_type) = preferred_request_media_type(rb)
        && media_type_base(&media_type) != "multipart/form-data"
    {
        super::layout::block_object(&[
            sigil_quote!(TypeScript { $S("Content-Type"): $S(media_type) })?,
        ])?
    } else {
        sigil_quote!(TypeScript { {} })?
    };
    cb.add_code(sigil_quote!(TypeScript {
        $comment("Build headers")
        const headerParameters: Record<string, string> = $C(headers);
    })?);
    cb.add_line();
    for (p, name) in request
        .params
        .iter()
        .filter(|(p, _)| matches!(p.location, IrParameterLocation::Header))
    {
        let access = request_parameters_access(name)?;
        let key = p.name.as_str();
        cb.add_code(sigil_quote!(TypeScript {
            if ($C(access.clone()) !== undefined) {
                headerParameters[$S(key)] = String($C(access));
            }
        })?);
    }
    Ok(())
}

fn emit_request_body(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    request: &RequestFields<'_>,
    ir: &IrSpec,
    property_naming_camel_case: bool,
    plan: &TypeScriptPlan<'_>,
) -> Result<(), SigilStitchError> {
    if let Some((body, body_name)) = &request.body {
        cb.add_code(sigil_quote!(TypeScript { $comment("Prepare request body") })?);

        let preferred = preferred_request_media_type(body);
        if let Some(media_type) = preferred.as_deref()
            && media_type_base(media_type) == "multipart/form-data"
        {
            if let Some(parts) =
                multipart_parts_for(body, media_type, ir, property_naming_camel_case)
            {
                cb.add_code(sigil_quote!(TypeScript { const multipartBody = requestParameters[$S(body_name.as_str())]; })?);
                let mut multipart = CodeBlock::builder();
                emit_multipart_blob_setup(&mut multipart)?;
                for (index, part) in parts.into_iter().enumerate() {
                    let part_name = format!("multipartValue${index}");
                    multipart.add_code(sigil_quote!(TypeScript { const $N(part_name.clone()) = multipartBody[$S(part.field_name.as_str())]; })?);
                    let mut part_body = CodeBlock::builder();
                    let column =
                        if body.required { 4 } else { 6 } + if part.required { 0 } else { 2 };
                    emit_multipart_blob_part(
                        &mut part_body,
                        &part,
                        sigil_quote!(TypeScript { $N(part_name.clone()) })?,
                        plan,
                        index,
                        column,
                    )?;
                    let part_body = part_body.build()?;
                    if part.required {
                        multipart.add_code(part_body);
                    } else {
                        multipart.add_code(sigil_quote!(TypeScript {
                            if ($N(part_name.clone()) !== undefined && $N(part_name) !== null) { $C(part_body) }
                        })?);
                    }
                }
                emit_multipart_blob_finish(&mut multipart, body.required)?;
                let multipart = multipart.build()?;
                if !body.required {
                    cb.add_code(sigil_quote!(TypeScript {
                        let requestBody: Blob | undefined = undefined;
                        if (multipartBody !== undefined && multipartBody !== null) { $C(multipart) }
                    })?);
                } else {
                    cb.add_code(multipart);
                }
            } else {
                emit_unsupported_ts_body(
                    cb,
                    request_parameters_access(body_name)?,
                    body.required,
                    "unsupported multipart request body: schema must be object-shaped",
                )?;
            }
        } else if let Some(media_type) = preferred.as_deref()
            && is_unsupported_ts_request_media_type(media_type)
        {
            emit_unsupported_ts_body(
                cb,
                request_parameters_access(body_name)?,
                body.required,
                &format!("unsupported request body media type: {media_type}"),
            )?;
        } else if property_naming_camel_case
            && let Some(media_type) = preferred.as_deref()
            && is_json_media_type(media_type)
            && let Some(ty) = body.content.get(media_type)
        {
            let access = sigil_quote!(TypeScript { requestParameters[$S(body_name.as_str())] })?;
            let value_plan = plan.value(ty, Scope::api());
            let value = if body.required {
                value_plan.convert_at(access, Direction::ToWire, 23)?
            } else {
                let converted = value_plan.convert_at(
                    sigil_quote!(TypeScript { bodyValue })?,
                    Direction::ToWire,
                    13,
                )?;
                let body = sigil_quote!(TypeScript {
                    const bodyValue = $C(access);
                    if (bodyValue === undefined) {
                        return undefined;
                    }
                    return $C(converted);
                })?;
                let arrow = super::layout::block_arrow(sigil_quote!(TypeScript { () })?, body);
                sigil_quote!(TypeScript { ($C(arrow))() })?
            };
            cb.add_code(sigil_quote!(TypeScript {
                const requestBody = $C(value);
            })?);
        } else {
            let access = request_parameters_access(body_name)?;
            cb.add_code(sigil_quote!(TypeScript {
                const requestBody = $C(access);
            })?);
        }
    }
    Ok(())
}

fn emit_unsupported_ts_body(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    access: CodeBlock,
    required: bool,
    message: &str,
) -> Result<(), SigilStitchError> {
    let mut body = CodeBlock::builder();
    if !required {
        let missing = missing_request_value(access, false, 6)?;
        body.add_code(sigil_quote!(TypeScript {
            if ($C(missing)) {
                return undefined;
            }
        })?);
    }
    let error = super::layout::call(
        sigil_quote!(TypeScript { new Error })?,
        &[sigil_quote!(TypeScript { $S(message) })?],
        6 + "throw ".len() + 1,
    )?;
    body.add_code(sigil_quote!(TypeScript { throw $C(error); })?);
    let arrow = super::layout::block_arrow(sigil_quote!(TypeScript { () })?, body.build()?);
    cb.add_code(sigil_quote!(TypeScript { const requestBody = ($C(arrow))(); })?);
    Ok(())
}

fn is_unsupported_ts_request_media_type(media_type: &str) -> bool {
    let base = media_type_base(media_type);
    is_xml_media_type(media_type) || base == "application/x-www-form-urlencoded"
}

fn emit_multipart_blob_setup(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
) -> Result<(), SigilStitchError> {
    cb.add_code(
        sigil_quote!(TypeScript {
            const multipartBoundary = $S("----openapi-nexus-") + Math.random().toString(16).slice(2);
            const multipartChunks: Array<string | Blob> = [];
            headerParameters[$S("Content-Type")] = $S("multipart/form-data; boundary=") + multipartBoundary;
        })
        ?,
    );
    Ok(())
}

fn emit_multipart_blob_finish(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    required: bool,
) -> Result<(), SigilStitchError> {
    let closing_boundary_tail = ts_string_literal("--\r\n");
    cb.add_code(sigil_quote!(TypeScript {
        multipartChunks.push($S("--") + multipartBoundary + $L(closing_boundary_tail));
        $if(required) {
            const requestBody = new Blob(multipartChunks);
        } $else {
            requestBody = new Blob(multipartChunks);
        }
    })?);
    Ok(())
}

fn emit_multipart_blob_part(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    part: &MultipartPart,
    part_expr: CodeBlock,
    plan: &TypeScriptPlan<'_>,
    index: usize,
    column: usize,
) -> Result<(), SigilStitchError> {
    if part.value_encoding == MultipartValueEncoding::Unsupported {
        cb.add_code(sigil_quote!(TypeScript {
            throw new Error($S("unsupported multipart part content type"));
        })?);
        return Ok(());
    }
    if part.is_binary {
        let header_prefix = format!(
            "\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"",
            multipart_header_quoted(&part.wire_name)
        );
        let header_suffix = format!(
            "\"\r\nContent-Type: {}\r\n\r\n",
            multipart_header_value(&part.content_type)
        );
        let filename_name = format!("multipartFilename${index}");
        let filename = super::layout::call(
            sigil_quote!(TypeScript { $T(rt_value("uploadFileFilename")) })?,
            &[
                part_expr.clone(),
                sigil_quote!(TypeScript { $S(part.wire_name.clone()) })?,
            ],
            column + filename_name.len() + 9,
        )?;
        cb.add_code(super::layout::const_value(
            &filename_name,
            filename,
            column,
        )?);
        let header = super::layout::call(
            sigil_quote!(TypeScript { multipartChunks.push })?,
            &[
                sigil_quote!(TypeScript { $S("--") })?,
                sigil_quote!(TypeScript { multipartBoundary })?,
                sigil_quote!(TypeScript { $S(header_prefix) })?,
                sigil_quote!(TypeScript { $T(rt_value("multipartHeaderValue"))($N(filename_name)) })?,
                sigil_quote!(TypeScript { $S(header_suffix) })?,
            ],
            column,
        )?;
        cb.add_code(sigil_quote!(TypeScript { $C(header); })?);
    } else {
        let disposition = format!(
            "form-data; name=\"{}\"",
            multipart_header_quoted(&part.wire_name)
        );
        let header_tail = format!(
            "\r\nContent-Disposition: {}\r\nContent-Type: {}\r\n\r\n",
            disposition,
            multipart_header_value(&part.content_type)
        );
        let header = super::layout::call(
            sigil_quote!(TypeScript { multipartChunks.push })?,
            &[
                sigil_quote!(TypeScript { $S("--") })?,
                sigil_quote!(TypeScript { multipartBoundary })?,
                sigil_quote!(TypeScript { $S(header_tail) })?,
            ],
            column,
        )?;
        cb.add_code(sigil_quote!(TypeScript { $C(header); })?);
    }
    if part.is_binary {
        let data = sigil_quote!(TypeScript { $T(rt_value("uploadFileData"))($C(part_expr)) })?;
        let pushed = super::layout::call(
            sigil_quote!(TypeScript { multipartChunks.push })?,
            &[data],
            column,
        )?;
        cb.add_code(sigil_quote!(TypeScript { $C(pushed); })?);
    } else {
        let value_expr = if part.value_encoding == MultipartValueEncoding::Json {
            let json_value = plan
                .value(&part.type_expr, Scope::api())
                .convert(part_expr, Direction::ToWire)?;
            sigil_quote!(TypeScript { JSON.stringify($C(json_value)) })?
        } else {
            sigil_quote!(TypeScript { String($C(part_expr)) })?
        };
        let pushed = super::layout::call(
            sigil_quote!(TypeScript { multipartChunks.push })?,
            &[value_expr],
            column,
        )?;
        cb.add_code(sigil_quote!(TypeScript { $C(pushed); })?);
    }
    let crlf_literal = ts_string_literal("\r\n");
    cb.add_code(sigil_quote!(TypeScript {
        multipartChunks.push($L(crlf_literal));
    })?);
    Ok(())
}

fn emit_make_request(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    op: &IrOperation,
) -> Result<(), SigilStitchError> {
    let method = op.method.to_uppercase();
    let options = super::layout::block_object(&[
        sigil_quote!(TypeScript { path: urlPath })?,
        sigil_quote!(TypeScript { method: $S(method) })?,
        sigil_quote!(TypeScript {
            headers: headerParameters
        })?,
        sigil_quote!(TypeScript {
            query: queryParameters
        })?,
        if op.request_body.is_some() {
            sigil_quote!(TypeScript { body: requestBody })?
        } else {
            sigil_quote!(TypeScript { body: undefined })?
        },
    ])?;
    let call = super::layout::call(
        sigil_quote!(TypeScript { this.request })?,
        &[options, sigil_quote!(TypeScript { initOverrides })?],
        4 + "const response = await ".len() + 1,
    )?;
    cb.add_code(sigil_quote!(TypeScript {
        $comment("Make request")
        const response = await $C(call);
    })?);
    cb.add_line();
    Ok(())
}

fn emit_response_handler(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    op: &IrOperation,
    property_naming_camel_case: bool,
    plan: &TypeScriptPlan<'_>,
) -> Result<(), SigilStitchError> {
    cb.add_code(sigil_quote!(TypeScript {
        $comment("Handle responses")
    })?);
    cb.add_code(build_error_dispatch(op, property_naming_camel_case, plan)?);

    let mut numeric: Vec<(u16, &IrResponse)> = Vec::new();
    let mut wildcards: Vec<(&str, &IrResponse)> = Vec::new();
    let mut default: Option<&IrResponse> = None;
    for resp in op
        .responses
        .iter()
        .filter(|resp| is_success_status(&resp.status))
    {
        if resp.status.eq_ignore_ascii_case("default") {
            default = Some(resp);
        } else if let Ok(code) = resp.status.parse::<u16>() {
            numeric.push((code, resp));
        } else {
            wildcards.push((&resp.status, resp));
        }
    }
    numeric.sort_by_key(|(code, _)| *code);

    let fallback_has_body = op
        .responses
        .iter()
        .filter(|resp| is_success_status(&resp.status))
        .any(|r| !r.content.is_empty());

    let fallback = if let Some(response) = default {
        build_response_return(response, property_naming_camel_case, plan)?
    } else {
        build_fallback_return(fallback_has_body)?
    };
    if numeric.is_empty() && wildcards.is_empty() {
        cb.add_code(fallback);
        return Ok(());
    }

    let mut branches = Vec::new();
    for response in numeric
        .iter()
        .map(|(_, response)| *response)
        .chain(wildcards.iter().map(|(_, response)| *response))
    {
        branches.push((
            response_status_condition(&response.status)?,
            build_response_return(response, property_naming_camel_case, plan)?,
        ));
    }
    cb.add_code(build_status_dispatch(branches, fallback)?);
    Ok(())
}

fn response_status_condition(status: &str) -> Result<CodeBlock, SigilStitchError> {
    if let Ok(code) = status.parse::<u16>() {
        sigil_quote!(TypeScript { response.status === $L(code.to_string()) })
    } else {
        let (low, high) = wildcard_status_range(status);
        sigil_quote!(TypeScript { response.status >= $L(low.to_string()) && response.status < $L(high.to_string()) })
    }
}

fn build_status_dispatch(
    branches: Vec<(CodeBlock, CodeBlock)>,
    fallback: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    let mut cb = CodeBlock::builder();
    let has_branches = !branches.is_empty();
    for (index, (condition, body)) in branches.into_iter().enumerate() {
        if index == 0 {
            cb.begin_control_flow("if (%L)", super::layout::inline(condition));
        } else {
            cb.next_control_flow("else if (%L)", super::layout::inline(condition));
        }
        cb.add_code(body);
    }
    if has_branches {
        cb.next_control_flow("else", ());
    } else {
        cb.add("{\n%>", ());
    }
    cb.add_code(fallback);
    if has_branches {
        cb.end_control_flow();
    } else {
        cb.add("%<}\n", ());
    }
    cb.build()
}

fn wildcard_status_range(status: &str) -> (u16, u16) {
    match status.to_uppercase().as_str() {
        "1XX" => (100, 200),
        "2XX" => (200, 300),
        "3XX" => (300, 400),
        "4XX" => (400, 500),
        "5XX" => (500, 600),
        _ => (0, 1000),
    }
}

fn is_success_status(status: &str) -> bool {
    status
        .parse::<u16>()
        .is_ok_and(|code| (200..300).contains(&code))
        || status.eq_ignore_ascii_case("2XX")
}

fn build_error_dispatch(
    op: &IrOperation,
    property_naming_camel_case: bool,
    plan: &TypeScriptPlan<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let mut numeric = Vec::new();
    let mut wildcards = Vec::new();
    let mut default = None;
    for resp in op
        .responses
        .iter()
        .filter(|resp| !is_success_status(&resp.status))
    {
        if resp.status.eq_ignore_ascii_case("default") {
            default = Some(resp);
        } else if let Ok(code) = resp.status.parse::<u16>() {
            numeric.push((code, resp));
        } else {
            wildcards.push((&resp.status, resp));
        }
    }
    numeric.sort_by_key(|(code, _)| *code);

    let mut used = HashSet::new();
    let mut branches = Vec::new();
    for resp in numeric
        .iter()
        .map(|(_, response)| *response)
        .chain(wildcards.iter().map(|(_, response)| *response))
    {
        let kind = unique_ts_name(&response_detail_kind(&resp.status), &mut used);
        branches.push((
            response_status_condition(&resp.status)?,
            build_error_throw_for_response(op, resp, &kind, property_naming_camel_case, plan)?,
        ));
    }

    let fallback = if let Some(resp) = default {
        let kind = unique_ts_name(&response_detail_kind(&resp.status), &mut used);
        build_error_throw_for_response(op, resp, &kind, property_naming_camel_case, plan)?
    } else {
        build_error_throw(
            op,
            "unexpected",
            sigil_quote!(TypeScript { response.status })?,
            TypeName::primitive("Blob"),
            sigil_quote!(TypeScript { errorRaw.clone().blob() })?,
        )?
    };
    let dispatch = build_status_dispatch(branches, fallback)?;
    sigil_quote!(TypeScript {
        if (!(response.status >= 200 && response.status < 300)) {
            const errorRaw = response.clone();
            $C(dispatch)
        }
    })
}

fn build_error_throw_for_response(
    op: &IrOperation,
    resp: &IrResponse,
    kind: &str,
    property_naming_camel_case: bool,
    plan: &TypeScriptPlan<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let status = if let Ok(code) = resp.status.parse::<u16>() {
        sigil_quote!(TypeScript { response.status as $L(code.to_string()) })
    } else {
        sigil_quote!(TypeScript { response.status })
    }?;
    build_error_throw(
        op,
        kind,
        status,
        response_value_type(resp, plan),
        error_value_expr(resp, property_naming_camel_case, plan)?,
    )
}

fn build_error_throw(
    op: &IrOperation,
    kind: &str,
    status: CodeBlock,
    value_type: TypeName,
    value: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    let class_name = error_class_name(op);
    let cached_type = TypeName::union(vec![
        type_application(TypeName::primitive("Promise"), vec![value_type]),
        TypeName::primitive("undefined"),
    ]);
    CodeBlock::of(
        "let errorValue: %T;\nthrow new %N(response, {\n%>kind: %S,\nstatus: %L,\nraw: response,\nvalue: () => {\n%>errorValue ??= %L;\nreturn errorValue;\n%<},\n%<});\n",
        vec![
            Arg::TypeName(cached_type),
            Arg::Name(class_name),
            Arg::StringLit(kind.into()),
            Arg::Code(super::layout::inline(status)),
            Arg::Code(super::layout::inline(value)),
        ],
    )
}

fn error_value_expr(
    resp: &IrResponse,
    property_naming_camel_case: bool,
    plan: &TypeScriptPlan<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let kind = classify_response(resp, plan);
    if property_naming_camel_case
        && let ResponseKind::Json(Some(_)) = &kind
        && let Some(from_json) = response_from_json_transformer(resp, plan)?
    {
        let wrapper_type = type_application(
            rt_value("JSONApiResponse"),
            vec![response_value_type(resp, plan)],
        );
        return sigil_quote!(TypeScript {
            new $T(wrapper_type)(errorRaw.clone(), $C(from_json)).value()
        });
    }
    let wrapper_type = match kind {
        ResponseKind::Json(body_ty) => type_application(
            rt_value("JSONApiResponse"),
            vec![body_ty.unwrap_or_else(|| TypeName::primitive("unknown"))],
        ),
        ResponseKind::Text => rt_value("TextApiResponse"),
        ResponseKind::Blob => rt_value("BlobApiResponse"),
        ResponseKind::None => rt_value("VoidApiResponse"),
    };
    // The decoder is nested in the error dispatch and lazy value closure.
    // Reserve room for the assignment and chained `.value()`.
    let wrapped = super::layout::call(
        sigil_quote!(TypeScript { new $T(wrapper_type) })?,
        &[sigil_quote!(TypeScript { errorRaw.clone() })?],
        12 + "errorValue ??= ".len() + ".value();".len(),
    )?;
    sigil_quote!(TypeScript { $C(wrapped).value() })
}

/// `return new Wrapper(response) as Wrapper<Body> & { status: X };`
fn build_response_return(
    resp: &IrResponse,
    property_naming_camel_case: bool,
    plan: &TypeScriptPlan<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let kind = classify_response(resp, plan);
    let status_ty = match resp.status.parse::<u16>() {
        Ok(n) => n.to_string(),
        Err(_) => "number".to_string(),
    };

    // When camelCase is enabled and the response is JSON with a Named type,
    // inject a fromJSON transformer: `new JSONApiResponse<Pet>(response, (json) => petFromJSON(json as Pet$Wire))`
    if property_naming_camel_case
        && let ResponseKind::Json(Some(_)) = &kind
        && let Some(from_json) = response_from_json_transformer(resp, plan)?
    {
        let wrapper_type = match kind {
            ResponseKind::Json(Some(body_ty)) => {
                type_application(rt_value("JSONApiResponse"), vec![body_ty])
            }
            _ => unreachable!(),
        };
        let status_type = response_status_type(&status_ty);
        return sigil_quote!(TypeScript {
            return new $T(rt_value("JSONApiResponse"))(response, $C(from_json)) as $T(wrapper_type)$L(" & ")$T(status_type);
        });
    }

    let wrapper_value = match kind {
        ResponseKind::Json(_) => rt_value("JSONApiResponse"),
        ResponseKind::Text => rt_value("TextApiResponse"),
        ResponseKind::Blob => rt_value("BlobApiResponse"),
        ResponseKind::None => rt_value("VoidApiResponse"),
    };
    let wrapper_type = match kind.clone() {
        ResponseKind::Json(body_ty) => {
            let body = body_ty.unwrap_or_else(|| TypeName::primitive("unknown"));
            type_application(rt_value("JSONApiResponse"), vec![body])
        }
        ResponseKind::Text => rt_value("TextApiResponse"),
        ResponseKind::Blob => rt_value("BlobApiResponse"),
        ResponseKind::None => rt_value("VoidApiResponse"),
    };
    let status_type = response_status_type(&status_ty);

    let flat = sigil_quote!(TypeScript {
        return new $T(wrapper_value.clone())(response) as $T(wrapper_type.clone())$L(" & ")$T(status_type.clone());
    })?;
    if super::layout::fragment_width(&flat)? + 6 > super::layout::WIDTH {
        let status_type = TypeName::raw(&format!("{{\n  status: {status_ty};\n}}"));
        let cast = sigil_quote!(TypeScript { as $T(wrapper_type)$L(" & ")$T(status_type) })?;
        // Breaking the status member may not shorten the first line enough.
        // Include the first line of the cast when laying out the constructor.
        let wrapped = super::layout::call(
            sigil_quote!(TypeScript { new $T(wrapper_value) })?,
            &[sigil_quote!(TypeScript { response })?],
            6 + "return ".len() + 1 + super::layout::fragment_width(&cast)?,
        )?;
        sigil_quote!(TypeScript { return $C(wrapped) $C(cast); })
    } else {
        Ok(flat)
    }
}

fn response_status_type(status_ty: &str) -> TypeName {
    // TypeName has no inline object-type variant yet. Keep this raw member
    // narrow so the response wrapper remains a semantic imported type.
    TypeName::raw(&format!("{{ status: {status_ty} }}"))
}

/// `return new JSONApiResponse(response) as JSONApiResponse<unknown> & HttpSuccessResponse;`
/// (or VoidApiResponse equivalent when no body appears anywhere).
fn build_fallback_return(any_body: bool) -> Result<CodeBlock, SigilStitchError> {
    let (wrapper, member) = fallback_response(any_body);
    sigil_quote!(TypeScript {
        return new $T(wrapper)(response) as $T(member);
    })
}

// ============================================================================
// Convenience method
// ============================================================================

fn build_convenience_method(
    op: &IrOperation,
    plan: &TypeScriptPlan<'_>,
) -> Result<FunSpec, SigilStitchError> {
    let method_base = op.operation_id.to_lower_camel_case();
    let raw_name = format!("{}Raw", method_base);

    let mut fb = FunSpec::builder(&method_base).is_async();

    for param in method_param_specs(op) {
        fb = fb.add_param(param);
    }
    let body_ty = convenience_body_type(op, plan);
    fb = fb.returns(vec![type_application(
        TypeName::primitive("Promise"),
        vec![body_ty.clone()],
    )]);

    let is_void = is_void_type(&body_ty);
    let mut arguments = Vec::new();
    if operation_has_params(op) {
        arguments.push(sigil_quote!(TypeScript { requestParameters })?);
    }
    arguments.push(sigil_quote!(TypeScript { initOverrides })?);
    let call = super::layout::call(
        sigil_quote!(TypeScript { this.$N(raw_name) })?,
        &arguments,
        4 + "const response = await ".len() + 1,
    )?;
    let body = sigil_quote!(TypeScript {
        const response = await $C(call);
        $if(is_void) {
            return await response.value();
        } $else {
            return (await response.value()) as $T(body_ty);
        }
    })?;
    fb = fb.body(body);

    fb.build()
}

fn is_void_type(ty: &TypeName) -> bool {
    is_primitive_type(ty, "void")
}

fn is_unknown_type(ty: &TypeName) -> bool {
    is_primitive_type(ty, "unknown")
}

fn is_primitive_type(ty: &TypeName, primitive: &str) -> bool {
    let Ok(val) = serde_json::to_value(ty) else {
        return false;
    };
    let Ok(primitive_val) = serde_json::to_value(TypeName::primitive(primitive)) else {
        return false;
    };
    val == primitive_val
}

// ============================================================================
// Parameter helpers
// ============================================================================

fn method_param_specs(op: &IrOperation) -> Vec<ParameterSpec> {
    let mut out = Vec::new();
    if operation_has_params(op) {
        let iface_name = request_interface_name(op);
        out.push(
            ParameterSpec::builder("requestParameters", TypeName::primitive(&iface_name))
                .build()
                .expect("ParameterSpec builds"),
        );
    }
    out.push(init_overrides_param());
    out
}

fn request_interface_name(op: &IrOperation) -> String {
    format!(
        "Api{}Request",
        op.operation_id.to_lower_camel_case().to_pascal_case()
    )
}

fn init_overrides_param() -> ParameterSpec {
    ParameterSpec::builder("initOverrides?", init_overrides_type())
        .build()
        .expect("ParameterSpec builds")
}

fn init_overrides_type() -> TypeName {
    TypeName::union(vec![
        TypeName::primitive("RequestInit"),
        rt_type("InitOverrideFunction"),
    ])
}

fn operation_has_params(op: &IrOperation) -> bool {
    let has_non_cookie = op
        .parameters
        .iter()
        .any(|p| !matches!(p.location, IrParameterLocation::Cookie));
    has_non_cookie || op.request_body.is_some()
}

// ============================================================================
// Return types (structural — imports flow through %T)
// ============================================================================

fn raw_return_type(op: &IrOperation) -> TypeName {
    // Returns `Promise<{OpId}RawResponse>` — the alias itself lives in the
    // same file (see `build_response_aliases_block`) so no import is needed.
    type_application(
        TypeName::primitive("Promise"),
        vec![TypeName::primitive(&raw_response_alias_name(op))],
    )
}

fn raw_response_member(resp: &IrResponse, kind: &ResponseKind) -> TypeName {
    let status_literal = resp
        .status
        .parse::<u16>()
        .ok()
        .map(|n| format!("{{ status: {n} }}"))
        .unwrap_or_else(|| "{ status: number }".to_string());
    let wrapper_type = match kind.clone() {
        ResponseKind::Json(body_ty) => {
            let body = body_ty.unwrap_or_else(|| TypeName::primitive("unknown"));
            type_application(rt_value("JSONApiResponse"), vec![body])
        }
        ResponseKind::Text => rt_value("TextApiResponse"),
        ResponseKind::Blob => rt_value("BlobApiResponse"),
        ResponseKind::None => rt_value("VoidApiResponse"),
    };
    TypeName::intersection(vec![wrapper_type, TypeName::raw(&status_literal)])
}

/// Constructor value and the corresponding success-response intersection.
fn fallback_response(any_body: bool) -> (TypeName, TypeName) {
    let (constructor, wrapper) = if any_body {
        let json = rt_value("JSONApiResponse");
        let typed = type_application(json.clone(), vec![TypeName::primitive("unknown")]);
        (json, typed)
    } else {
        let void = rt_value("VoidApiResponse");
        (void.clone(), void)
    };
    (
        constructor,
        TypeName::intersection(vec![wrapper, rt_type("HttpSuccessResponse")]),
    )
}

fn convenience_body_type(op: &IrOperation, plan: &TypeScriptPlan<'_>) -> TypeName {
    let mut members: Vec<TypeName> = Vec::new();
    let mut any_body = false;
    for resp in op
        .responses
        .iter()
        .filter(|resp| is_success_status(&resp.status))
    {
        match classify_response(resp, plan) {
            ResponseKind::Json(Some(body)) => {
                any_body = true;
                members.push(body);
            }
            ResponseKind::Json(None) => {
                any_body = true;
                members.push(TypeName::primitive("unknown"));
            }
            ResponseKind::Text => {
                any_body = true;
                members.push(TypeName::primitive("string"));
            }
            ResponseKind::Blob => {
                any_body = true;
                members.push(TypeName::primitive("Blob"));
            }
            ResponseKind::None => {}
        }
    }
    if !any_body {
        TypeName::primitive("void")
    } else if members.len() == 1 {
        members.pop().unwrap()
    } else {
        dedup_union(members)
    }
}

fn response_value_type(resp: &IrResponse, plan: &TypeScriptPlan<'_>) -> TypeName {
    match classify_response(resp, plan) {
        ResponseKind::Json(Some(body)) => body,
        ResponseKind::Json(None) => TypeName::primitive("unknown"),
        ResponseKind::Text => TypeName::primitive("string"),
        ResponseKind::Blob => TypeName::primitive("Blob"),
        ResponseKind::None => TypeName::primitive("void"),
    }
}

/// Stable de-dup of union members by `Debug` representation (cheap, correct
/// for sigil's `TypeName` variants).
fn dedup_union_members(members: Vec<TypeName>) -> Vec<TypeName> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<TypeName> = Vec::new();
    for m in members {
        let key = format!("{:?}", m);
        if seen.insert(key) {
            out.push(m);
        }
    }
    out
}

fn dedup_union(members: Vec<TypeName>) -> TypeName {
    let mut out = dedup_union_members(members);
    if out.iter().any(is_unknown_type) {
        return TypeName::primitive("unknown");
    }
    if out.len() == 1 {
        out.pop().unwrap()
    } else {
        TypeName::union(out)
    }
}

// ============================================================================
// Response classification
// ============================================================================

#[derive(Clone)]
enum ResponseKind {
    Json(Option<TypeName>),
    Text,
    Blob,
    None,
}

fn classify_response(resp: &IrResponse, plan: &TypeScriptPlan<'_>) -> ResponseKind {
    let Some((media_type, ty)) = pick_response_content(resp) else {
        return ResponseKind::None;
    };
    if is_json_media_type(&media_type) {
        return ResponseKind::Json(Some(plan.value(ty, Scope::api()).public_type()));
    }
    match media_type_base(&media_type).as_str() {
        "text/plain"
        | "text/html"
        | "application/xml"
        | "text/xml"
        | "application/x-www-form-urlencoded"
        | "text/event-stream" => ResponseKind::Text,
        _ => ResponseKind::Blob,
    }
}

fn unique_ts_name(desired: &str, used: &mut HashSet<String>) -> String {
    if used.insert(desired.to_string()) {
        return desired.to_string();
    }
    for i in 2..=u32::MAX {
        let candidate = format!("{desired}{i}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("name collision space exhausted")
}

// ============================================================================
// Parameter-name resolution (collision disambiguation)
// ============================================================================

/// Allocated interface keys in declaration order, alongside their wire inputs.
struct RequestFields<'a> {
    op: &'a IrOperation,
    params: Vec<(&'a IrParameter, String)>,
    body: Option<(&'a IrRequestBody, String)>,
}

impl<'a> RequestFields<'a> {
    fn new(op: &'a IrOperation) -> Self {
        let mut params: Vec<_> = op
            .parameters
            .iter()
            .filter(|p| !matches!(p.location, IrParameterLocation::Cookie))
            .map(|p| (p, camel_stem(&p.name)))
            .collect();
        let mut body = op.request_body.as_ref().map(|rb| (rb, "body".to_owned()));

        // Count the original camel-case stems before applying fallbacks. In
        // particular, path/query `2fa` already gave valid `path2fa`/`query2fa`
        // properties and should not displace an authored `arg2fa`.
        let fields: Vec<_> = params
            .iter_mut()
            .map(|(p, name)| {
                (
                    location_tag(&p.location),
                    p.name.to_lower_camel_case(),
                    name,
                )
            })
            .chain(
                body.iter_mut()
                    .map(|(_, name)| ("body", "body".to_owned(), name)),
            )
            .collect();
        let mut counts = BTreeMap::<String, usize>::new();
        for (_, stem, _) in &fields {
            *counts.entry(stem.clone()).or_default() += 1;
        }

        // Reserve unambiguous user-facing keys before location prefixes or
        // suffixes can claim them, even when they occur later in the spec.
        let mut occupied = HashSet::new();
        let mut pending = Vec::new();
        for (location, stem, name) in fields {
            if counts[&stem] > 1 {
                // A location fixes a leading digit but not an invalid interior
                // character; keep the safe fallback for the latter.
                let suffix = if stem.chars().all(unicode_ident::is_xid_continue) {
                    &stem
                } else {
                    &*name
                };
                *name = format!("{location}{}", suffix.to_pascal_case());
            } else if stem == *name {
                occupied.insert(stem);
                continue;
            }
            pending.push(name);
        }
        // A later location-prefixed key can itself end in a number. Keep it
        // available before assigning numeric suffixes to earlier duplicates.
        pending.retain(|name| !occupied.insert(name.to_string()));
        for name in pending {
            *name = unique_ts_name(name, &mut occupied);
        }
        Self { op, params, body }
    }
}

fn location_tag(loc: &IrParameterLocation) -> &'static str {
    match loc {
        IrParameterLocation::Path => "path",
        IrParameterLocation::Query => "query",
        IrParameterLocation::Header => "header",
        IrParameterLocation::Cookie => "cookie",
    }
}

// ============================================================================
// Runtime-symbol TypeName constructors
// ============================================================================

/// Runtime symbol imported as a value (class, function, const): emits
/// `import { Name } from '../runtime/runtime'`.
fn rt_value(name: &str) -> TypeName {
    TypeName::importable(RUNTIME_MOD, name)
}

/// Runtime symbol imported type-only: emits `import type { Name } from '../runtime/runtime'`.
fn rt_type(name: &str) -> TypeName {
    TypeName::importable_type(RUNTIME_MOD, name)
}

// ============================================================================
// IrTypeExpr → TypeName
// ============================================================================

// ============================================================================
// Property naming (camelCase) helpers for API layer
// ============================================================================

/// For a JSON response with a Named body type, produce the transformer lambda:
/// `(json) => petFromJSON(json as Pet$Wire)`
/// For Array(Named), produce: `(json) => (json as Pet$Wire[]).map(petFromJSON)`
/// Returns None for non-Named types (no conversion needed).
fn response_from_json_transformer(
    resp: &IrResponse,
    plan: &TypeScriptPlan<'_>,
) -> Result<Option<CodeBlock>, SigilStitchError> {
    let Some((media_type, type_expr)) = pick_response_content(resp) else {
        return Ok(None);
    };
    if !is_json_media_type(&media_type) {
        return Ok(None);
    }
    if !plan.has_effect(type_expr) {
        return Ok(None);
    }
    let value = plan.value(type_expr, Scope::api());
    let wire = value.wire_type();
    let converted = value.convert(
        sigil_quote!(TypeScript { json as $T(wire) })?,
        Direction::FromWire,
    )?;
    let transformer = sigil_quote!(TypeScript { (json) => { return $C(converted); } })?;
    Ok(Some(transformer))
}

struct MultipartPart {
    wire_name: String,
    field_name: String,
    type_expr: IrTypeExpr,
    is_binary: bool,
    required: bool,
    content_type: String,
    value_encoding: MultipartValueEncoding,
}

fn multipart_parts_for(
    body: &IrRequestBody,
    media_type: &str,
    ir: &IrSpec,
    property_naming_camel_case: bool,
) -> Option<Vec<MultipartPart>> {
    multipart_parts_for_request_body(body, media_type, ir).map(|parts| {
        parts
            .into_iter()
            .map(|part| MultipartPart {
                field_name: if property_naming_camel_case {
                    part.wire_name.to_lower_camel_case()
                } else {
                    part.wire_name.clone()
                },
                wire_name: part.wire_name,
                type_expr: part.type_expr,
                is_binary: part.is_binary,
                required: part.required,
                content_type: part.content_type,
                value_encoding: part.value_encoding,
            })
            .collect()
    })
}

fn ts_string_literal(value: &str) -> String {
    format!(
        "'{}'",
        value
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
            .replace('\r', "\\r")
            .replace('\n', "\\n")
    )
}

fn multipart_header_quoted(value: &str) -> String {
    multipart_header_value(value)
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn multipart_header_value(value: &str) -> String {
    value.replace(['\r', '\n'], "")
}

fn pick_response_content(resp: &IrResponse) -> Option<(String, &IrTypeExpr)> {
    pick_media_type_ref(&resp.content, |media_type| {
        media_type_base(media_type) == "application/json"
    })
    .or_else(|| pick_media_type_ref(&resp.content, is_json_media_type))
    .or_else(|| {
        pick_media_type_ref(&resp.content, |media_type| {
            media_type_base(media_type) == "application/octet-stream"
        })
    })
    .or_else(|| {
        pick_media_type_ref(&resp.content, |media_type| {
            media_type_base(media_type) == "text/plain"
        })
    })
    .or_else(|| pick_media_type_ref(&resp.content, is_xml_media_type))
    .or_else(|| pick_first_media_type_ref(&resp.content))
}

fn pick_media_type(
    content: &indexmap::IndexMap<String, IrTypeExpr>,
    predicate: impl Fn(&str) -> bool,
) -> Option<String> {
    content
        .keys()
        .find(|media_type| predicate(media_type))
        .cloned()
}

fn pick_first_media_type(content: &indexmap::IndexMap<String, IrTypeExpr>) -> Option<String> {
    content.keys().next().cloned()
}

fn pick_media_type_ref(
    content: &indexmap::IndexMap<String, IrTypeExpr>,
    predicate: impl Fn(&str) -> bool,
) -> Option<(String, &IrTypeExpr)> {
    content
        .iter()
        .find(|(media_type, _)| predicate(media_type))
        .map(|(media_type, t)| (media_type.clone(), t))
}

fn pick_first_media_type_ref(
    content: &indexmap::IndexMap<String, IrTypeExpr>,
) -> Option<(String, &IrTypeExpr)> {
    content
        .iter()
        .next()
        .map(|(media_type, t)| (media_type.clone(), t))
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

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_stitch::assert_rendered;

    fn render_header_accessor(kind: ResponseHeaderValueKind) -> String {
        let header = ResponseHeaderPlan {
            wire_name: "X-Value".to_string(),
            value_kind: kind,
        };
        let accessor =
            build_ts_header_accessor("getXValueHeader", None, &header, "response.headers", false)
                .expect("TypeScript header accessor builds");
        FileSpec::builder_with("header.ts", TypeScript::new())
            .add_function(accessor)
            .build()
            .expect("TypeScript header accessor file builds")
            .render(100)
            .expect("TypeScript header accessor renders")
    }

    fn type_json(ty: &TypeName) -> serde_json::Value {
        serde_json::to_value(ty).expect("TypeName serializes")
    }

    #[test]
    fn request_access_preserves_keywords_and_quoted_keys() -> Result<(), SigilStitchError> {
        for (key, expected) in [
            ("itemId", "requestParameters.itemId\n"),
            ("type", "requestParameters['type']\n"),
            ("class", "requestParameters['class']\n"),
            ("a'b", "requestParameters['a\\'b']\n"),
        ] {
            assert_rendered!(TypeScript::new(), request_parameters_access(key)?, expected);
        }
        Ok(())
    }

    #[test]
    fn required_guard_accounts_for_the_enclosing_if_and_method_indent()
    -> Result<(), SigilStitchError> {
        for (key, expected) in [
            (
                "abcdefghij",
                "if (requestParameters['abcdefghij'] === undefined || requestParameters['abcdefghij'] === null) {\n  throw error;\n}\n",
            ),
            (
                "abcdefghijk",
                "if (\n  requestParameters['abcdefghijk'] === undefined ||\n  requestParameters['abcdefghijk'] === null\n) {\n  throw error;\n}\n",
            ),
        ] {
            let access = sigil_quote!(TypeScript { requestParameters[$S(key)] })?;
            let condition = missing_request_value(access, false, 4)?;
            let guard = sigil_quote!(TypeScript { if ($C(condition)) { throw error; } })?;
            assert_rendered!(TypeScript::new(), width = 100, guard, expected);
        }
        Ok(())
    }

    #[test]
    fn unsupported_body_guards_absence_only_for_optional_requests() -> Result<(), SigilStitchError>
    {
        let mut body = CodeBlock::builder();
        for required in [true, false] {
            emit_unsupported_ts_body(
                &mut body,
                request_parameters_access("body")?,
                required,
                "unsupported media type",
            )?;
        }
        assert_rendered!(
            TypeScript::new(),
            width = 100,
            body.build()?,
            r#"const requestBody = (() => {
  throw new Error('unsupported media type');
})();
const requestBody = (() => {
  if (requestParameters.body === undefined || requestParameters.body === null) {
    return undefined;
  }
  throw new Error('unsupported media type');
})();
"#
        );
        Ok(())
    }

    #[test]
    fn api_calls_include_return_cast_assignment_and_chained_value_in_their_width() {
        let source = r#"openapi: 3.0.3
info: {title: API layout, version: '1'}
paths:
  /requests:
    get:
      operationId: getRequestsWithExtendedLookupDetails
      parameters:
        - {in: query, name: filter, schema: {type: string}}
      responses:
        '200':
          description: Success
          content:
            application/json:
              schema: {$ref: '#/components/schemas/ExtendedRequestLookupResponseDetails'}
        '400':
          description: Failure
          content:
            application/json:
              schema:
                type: object
                additionalProperties: {type: array, nullable: true, items: {type: string}}
components:
  schemas:
    ExtendedRequestLookupResponseDetails:
      type: object
      properties:
        name: {type: string}
"#;
        let ir =
            crate::ir::lower::lower(crate::parser::parse_content_yaml(source).unwrap()).unwrap();
        let files =
            generate_api_files(&ir, false, &RequestInputPlan::empty(), &TypeScript::new()).unwrap();
        let api = &files[0].content;
        for fragment in [
            "    const response = await this.getRequestsWithExtendedLookupDetailsRaw(\n      requestParameters,\n      initOverrides,\n    );",
            "      return new JSONApiResponse(\n        response,\n      ) as JSONApiResponse<ExtendedRequestLookupResponseDetails> & {\n        status: 200;\n      };",
            "            errorValue ??= new JSONApiResponse<Record<string, string[] | null>>(\n              errorRaw.clone(),\n            ).value();",
        ] {
            assert!(api.contains(fragment), "missing {fragment} in {api}");
        }
    }

    #[test]
    fn request_suffixes_skip_later_natural_and_location_prefixed_names() {
        let source = r#"openapi: 3.1.0
info: {title: Field suffixes, version: '1'}
paths:
  /search:
    get:
      operationId: search
      parameters:
        - {in: query, name: 2fa, schema: {type: string}}
        - {in: query, name: arg2fa, schema: {type: string}}
        - {in: query, name: arg2fa2, schema: {type: string}}
        - {in: cookie, name: arg2fa3, schema: {type: string}}
        - {in: query, name: x-item, schema: {type: string}}
        - {in: query, name: x_item, schema: {type: string}}
        - {in: query, name: x-item2, schema: {type: string}}
        - {in: header, name: x-item2, schema: {type: string}}
      responses:
        '204': {description: OK}
"#;
        let ir =
            crate::ir::lower::lower(crate::parser::parse_content_yaml(source).unwrap()).unwrap();
        let request = RequestFields::new(&ir.operations[0]);
        assert_eq!(
            request
                .params
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>(),
            [
                "arg2fa3",
                "arg2fa",
                "arg2fa2",
                "queryXItem",
                "queryXItem3",
                "queryXItem2",
                "headerXItem2"
            ]
        );
    }

    #[test]
    fn request_fields_reserve_authored_keys_before_prefixes_and_suffixes() {
        let source = r#"openapi: 3.1.0
info: {title: Request fields, version: '1'}
paths:
  /lookup/{2fa}:
    post:
      operationId: lookup
      parameters:
        - {in: path, name: 2fa, required: true, schema: {type: string}}
        - {in: query, name: 2fa, schema: {type: string}}
        - {in: query, name: arg2fa, schema: {type: string}}
        - {in: query, name: x-item, schema: {type: string}}
        - {in: query, name: x_item, schema: {type: string}}
        - {in: query, name: queryXItem, schema: {type: string}}
        - {in: query, name: queryXItem2, schema: {type: string}}
        - {in: query, name: query2fa, schema: {type: string}}
        - {in: query, name: '!!!', schema: {type: string}}
        - {in: query, name: arg, schema: {type: string}}
        - {in: query, name: type, schema: {type: string}}
        - {in: header, name: x-item, schema: {type: string}}
        - {in: header, name: class, schema: {type: string}}
        - {in: query, name: body, schema: {type: string}}
        - {in: query, name: bodyBody, schema: {type: string}}
      requestBody:
        required: true
        content:
          application/json: {schema: {type: string}}
      responses:
        '204': {description: OK}
"#;
        let ir =
            crate::ir::lower::lower(crate::parser::parse_content_yaml(source).unwrap()).unwrap();
        let files =
            generate_api_files(&ir, false, &RequestInputPlan::empty(), &TypeScript::new()).unwrap();
        let api = &files[0].content;
        assert!(
            api.contains(
                r#"export interface ApiLookupRequest {
  path2fa: string;
  query2fa2?: string;
  arg2fa?: string;
  queryXItem3?: string;
  queryXItem4?: string;
  queryXItem?: string;
  queryXItem2?: string;
  query2fa?: string;
  arg2?: string;
  arg?: string;
  type?: string;
  headerXItem?: string;
  class?: string;
  queryBody?: string;
  bodyBody?: string;
  bodyBody2: string;
}"#
            ),
            "{api}"
        );
        for line in [
            "urlPath = urlPath.replace(`{2fa}`, encodeURIComponent(String(requestParameters.path2fa)));",
            "queryParameters['2fa'] = requestParameters.query2fa2;",
            "queryParameters['x-item'] = requestParameters.queryXItem3;",
            "queryParameters['x_item'] = requestParameters.queryXItem4;",
            "queryParameters['!!!'] = requestParameters.arg2;",
            "queryParameters['type'] = requestParameters['type'];",
            "headerParameters['x-item'] = String(requestParameters.headerXItem);",
            "headerParameters['class'] = String(requestParameters['class']);",
            "if (requestParameters['bodyBody2'] === undefined || requestParameters['bodyBody2'] === null) {",
            "const requestBody = requestParameters.bodyBody2;",
            "const response = await this.lookupRaw(requestParameters, initOverrides);",
        ] {
            assert!(
                api.lines().any(|actual| actual.trim() == line),
                "missing {line} in {api}"
            );
        }
    }

    #[test]
    fn dedup_union_collapses_unknown_members() {
        let ty = dedup_union(vec![
            TypeName::primitive("unknown"),
            TypeName::importable_type("../models/ErrorResponse", "ErrorResponse"),
        ]);

        assert_eq!(type_json(&ty), type_json(&TypeName::primitive("unknown")));
    }

    #[test]
    fn numeric_response_header_accessors_reject_empty_values() {
        for kind in [
            ResponseHeaderValueKind::Integer,
            ResponseHeaderValueKind::Number,
        ] {
            let accessor = render_header_accessor(kind);
            assert!(accessor.contains(".test(value)"));
        }

        let integer = render_header_accessor(ResponseHeaderValueKind::Integer);
        assert!(integer.contains("Number.isSafeInteger(parsed)"));
    }

    #[test]
    fn string_singletons_use_structured_string_literal_type_names() {
        let ir = response_dispatch_ir();
        let plan = TypeScriptPlan::new(&ir, EmitFlags::default());
        assert_eq!(
            plan.value(
                &IrTypeExpr::StringLiteral("quoted'".to_string()),
                Scope::api()
            )
            .public_type(),
            TypeName::string_literal("quoted'")
        );
        assert_eq!(
            plan.value(
                &IrTypeExpr::StringEnum(vec!["a".to_string(), "b".to_string()]),
                Scope::api()
            )
            .public_type(),
            TypeName::union(vec![
                TypeName::string_literal("a"),
                TypeName::string_literal("b"),
            ])
        );
    }

    #[test]
    fn response_status_type_keeps_inline_object_spacing() -> Result<(), SigilStitchError> {
        let wrapper = TypeName::primitive("JSONApiResponse<Foo>");
        let status_type = response_status_type("200");
        let block = sigil_quote!(TypeScript {
            return new $T(wrapper.clone())(response) as $T(wrapper)$L(" & ")$T(status_type);
        })?;

        assert_rendered!(
            TypeScript::new(),
            width = 100,
            block,
            "return new JSONApiResponse<Foo>(response) as JSONApiResponse<Foo> & { status: 200 };\n"
        );
        Ok(())
    }

    fn response_dispatch_ir() -> IrSpec {
        let parsed = crate::parser::parse_content_yaml(include_str!(
            "../../../../tests/fixtures/valid/typescript-response-dispatch.yaml"
        ))
        .expect("response dispatch fixture parses");
        crate::ir::lower::lower(parsed).expect("response dispatch fixture lowers")
    }

    fn api_interface_ir() -> IrSpec {
        let parsed = crate::parser::parse_content_yaml(include_str!(
            "../../../../tests/fixtures/valid/typescript-api-interface.yaml"
        ))
        .expect("API interface fixture parses");
        crate::ir::lower::lower(parsed).expect("API interface fixture lowers")
    }

    fn typed_error_ir() -> IrSpec {
        let parsed = crate::parser::parse_content_yaml(include_str!(
            "../../../../tests/fixtures/valid/typed-error-responses.yaml"
        ))
        .expect("typed error fixture parses");
        crate::ir::lower::lower(parsed).expect("typed error fixture lowers")
    }

    #[test]
    fn optional_json_request_delegates_supplied_null_with_stable_layout()
    -> Result<(), SigilStitchError> {
        let parsed = crate::parser::parse_content_yaml(include_str!(
            "../../../../tests/fixtures/valid/typescript-untagged-union.yaml"
        ))
        .unwrap();
        let ir = crate::ir::lower::lower(parsed).unwrap();
        let plan = TypeScriptPlan::new(
            &ir,
            EmitFlags {
                property_naming_camel_case: true,
                untagged_union_strategy: super::super::config::UntaggedUnionStrategy::Strict,
                ..Default::default()
            },
        );
        let op = ir
            .operations
            .iter()
            .find(|op| op.operation_id == "sendOptionalScalar")
            .unwrap();
        let mut body = CodeBlock::builder();
        emit_request_body(&mut body, &RequestFields::new(op), &ir, true, &plan)?;
        let block = body.build()?;
        assert_rendered!(
            super::super::layout::TypeScript::from(TypeScript::new()),
            width = 100,
            block,
            "import { nullableScalarInnerToJSON } from '../models/NullableScalarInner';\n\n// Prepare request body\nconst requestBody = (() => {\n  const bodyValue = requestParameters['body'];\n  if (bodyValue === undefined) {\n    return undefined;\n  }\n  return nullableScalarInnerToJSON(bodyValue);\n})();\n"
        );
        Ok(())
    }

    #[test]
    fn api_callable_parameters_preserve_request_and_override_presence() {
        let ir = api_interface_ir();
        for op in &ir.operations {
            let return_type = raw_return_type(op);
            let TypeName::Callable {
                parameters,
                returns,
            } = api_callable_type(op, return_type.clone())
            else {
                panic!("API properties must retain structural callable types");
            };
            assert_eq!(returns, vec![return_type]);
            assert_eq!(
                parameters.last(),
                Some(&CallableParam::Single {
                    name: Some("initOverrides".to_string()),
                    type_name: init_overrides_type(),
                    presence: CallableParamPresence::Optional,
                })
            );
            match op.operation_id.as_str() {
                "noInput" | "cookieInput" => assert_eq!(parameters.len(), 1),
                "optionalInput" | "submit" | "getEntries" => {
                    assert_eq!(parameters.len(), 2);
                    assert_eq!(
                        parameters[0],
                        CallableParam::Single {
                            name: Some("requestParameters".to_string()),
                            type_name: TypeName::primitive(&request_interface_name(op)),
                            presence: CallableParamPresence::Required,
                        }
                    );
                }
                other => panic!("uncovered fixture operation: {other}"),
            }
        }
    }

    #[test]
    fn api_interface_renders_callable_properties_and_type_only_imports()
    -> Result<(), SigilStitchError> {
        let ir = api_interface_ir();
        let ops = ["noInput", "cookieInput", "optionalInput", "submit"]
            .iter()
            .map(|id| {
                ir.operations
                    .iter()
                    .find(|op| op.operation_id == *id)
                    .expect("interface operation exists")
            })
            .collect::<Vec<_>>();
        let plan = TypeScriptPlan::new(&ir, EmitFlags::default());
        let interface = build_api_interface("EntriesApiInterface", &ops, &plan)?;
        let fragments = interface.emit(&TypeScript::new())?;
        let block = sigil_quote!(TypeScript { $C_each(fragments) })?;
        assert_rendered!(
            TypeScript::new(),
            width = 180,
            block,
            r#"import type { Entry } from '../models/Entry';
import type { InitOverrideFunction } from '../runtime/runtime';

export interface EntriesApiInterface {
  noInputRaw: (initOverrides?: RequestInit | InitOverrideFunction) => Promise<NoInputRawResponse>;
  noInput: (initOverrides?: RequestInit | InitOverrideFunction) => Promise<void>;
  cookieInputRaw: (initOverrides?: RequestInit | InitOverrideFunction) => Promise<CookieInputRawResponse>;
  cookieInput: (initOverrides?: RequestInit | InitOverrideFunction) => Promise<void>;
  optionalInputRaw: (requestParameters: ApiOptionalInputRequest, initOverrides?: RequestInit | InitOverrideFunction) => Promise<OptionalInputRawResponse>;
  optionalInput: (requestParameters: ApiOptionalInputRequest, initOverrides?: RequestInit | InitOverrideFunction) => Promise<Entry>;
  submitRaw: (requestParameters: ApiSubmitRequest, initOverrides?: RequestInit | InitOverrideFunction) => Promise<SubmitRawResponse>;
  submit: (requestParameters: ApiSubmitRequest, initOverrides?: RequestInit | InitOverrideFunction) => Promise<Entry>;
}
"#
        );
        Ok(())
    }

    #[test]
    fn api_interface_keeps_nested_return_types_structural_at_render_width()
    -> Result<(), SigilStitchError> {
        let ir = api_interface_ir();
        let op = ir
            .operations
            .iter()
            .find(|op| op.operation_id == "getEntries")
            .expect("composite response operation exists");
        let plan = TypeScriptPlan::new(&ir, EmitFlags::default());
        let interface = build_api_interface("EntriesApiInterface", &[op], &plan)?;
        let fragments = interface.emit(&TypeScript::new())?;
        let block = sigil_quote!(TypeScript { $C_each(fragments) })?;
        assert_rendered!(
            TypeScript::new(),
            width = 100,
            block,
            r#"import type { Entry } from '../models/Entry';
import type { InitOverrideFunction } from '../runtime/runtime';

export interface EntriesApiInterface {
  getEntriesRaw: (requestParameters: ApiGetEntriesRequest,
  initOverrides?: RequestInit | InitOverrideFunction) => Promise<GetEntriesRawResponse>;
  getEntries: (requestParameters: ApiGetEntriesRequest,
  initOverrides?: RequestInit | InitOverrideFunction) => Promise<Entry[]
  | string
  | (string | null)[]>;
}
"#
        );
        Ok(())
    }

    #[test]
    fn error_class_uses_structured_declaration_and_header_methods() -> Result<(), SigilStitchError>
    {
        let ir = typed_error_ir();
        let op = ir
            .operations
            .iter()
            .find(|op| op.operation_id == "createResource")
            .expect("typed error operation exists");
        let class = build_error_class("CreateResourceError", "CreateResourceErrorDetail", op, &ir)?;
        let fragments = class.emit(&TypeScript::new())?;
        let block = sigil_quote!(TypeScript { $C_each(fragments) })?;
        assert_rendered!(
            TypeScript::new(),
            width = 100,
            block,
            r#"import { ResponseError } from '../runtime/runtime';

export class CreateResourceError extends ResponseError {
  readonly detail: CreateResourceErrorDetail;

  constructor(response: Response, detail: CreateResourceErrorDetail,
    msg = 'Response returned an error code') {
    super(response, msg);
    this.detail = detail;
  }

  get1RetryAfterHeader(): string | undefined {
    return this.response.headers.get('1-Retry-After') ?? undefined;
  }

  getRetryAfterHeader(): string | undefined {
    return this.response.headers.get('Retry-After') ?? undefined;
  }

  getRetryAfterHeader2(): string | undefined {
    return this.response.headers.get('Retry_After') ?? undefined;
  }

  getXRateLimitEnabledHeader(): boolean | undefined {
    const value = this.response.headers.get('X-Rate-Limit-Enabled');
    if (value === 'true') {
      return true;
    }
    if (value === 'false') {
      return false;
    }
    return undefined;
  }

  getXRateLimitRatioHeader(): number | undefined {
    const value = this.response.headers.get('X-Rate-Limit-Ratio');
    if (value === null || !/^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/.test(value)) {
      return undefined;
    }
    const parsed = Number(value);
    return Number.isFinite(parsed) ? parsed : undefined;
  }

  getXRateLimitRemainingHeader(): number | undefined {
    const value = this.response.headers.get('X-Rate-Limit-Remaining');
    if (value === null || !/^[+-]?\d+$/.test(value)) {
      return undefined;
    }
    const parsed = Number(value);
    return Number.isSafeInteger(parsed) ? parsed : undefined;
  }
}
"#
        );
        Ok(())
    }

    #[test]
    fn error_throw_composes_lazy_array_conversion_and_imports() -> Result<(), SigilStitchError> {
        let ir = response_dispatch_ir();
        let op = ir
            .operations
            .iter()
            .find(|op| op.operation_id == "readMixed")
            .expect("mixed response operation exists");
        let response = op
            .responses
            .iter()
            .find(|response| response.status == "401")
            .expect("array error exists");
        let plan = TypeScriptPlan::new(
            &ir,
            EmitFlags {
                property_naming_camel_case: true,
                ..Default::default()
            },
        );
        let block = build_error_throw_for_response(op, response, "unauthorized", true, &plan)?;

        assert_rendered!(
            TypeScript::new(),
            width = 100,
            block,
            r#"import type { Detail, Detail$Wire } from '../models/Detail';
import { JSONApiResponse } from '../runtime/runtime';
import { convert$0FromJSON } from '../runtime/valueConversion$0';

let errorValue: Promise<Detail[]> | undefined;
throw new ReadMixedError(response, {
  kind: 'unauthorized',
  status: response.status as 401,
  raw: response,
  value: () => {
    errorValue ??= new JSONApiResponse<Detail[]>(errorRaw.clone(), (json) => {
      return convert$0FromJSON(json as Detail$Wire[]);
    }).value();
    return errorValue;
  },
});
"#
        );
        Ok(())
    }

    #[test]
    fn status_dispatch_composes_conditions_and_returns_without_extra_newlines()
    -> Result<(), SigilStitchError> {
        let ir = response_dispatch_ir();
        let plan = TypeScriptPlan::new(&ir, EmitFlags::default());
        let op = ir
            .operations
            .iter()
            .find(|op| op.operation_id == "readMixed")
            .expect("mixed response operation exists");
        let mut branches = Vec::new();
        for status in ["201", "2XX"] {
            let response = op
                .responses
                .iter()
                .find(|response| response.status == status)
                .expect("success response exists");
            branches.push((
                response_status_condition(status)?,
                build_response_return(response, false, &plan)?,
            ));
        }
        let block = build_status_dispatch(branches, build_fallback_return(true)?)?;
        assert_rendered!(
            TypeScript::new(),
            width = 100,
            block,
            r#"import type { Detail } from '../models/Detail';
import type { HttpSuccessResponse } from '../runtime/runtime';
import { JSONApiResponse } from '../runtime/runtime';

if (response.status === 201) {
  return new JSONApiResponse(response) as JSONApiResponse<Detail> & { status: 201 };
} else if (response.status >= 200 && response.status < 300) {
  return new JSONApiResponse(response) as JSONApiResponse<Detail[]> & { status: number };
} else {
  return new JSONApiResponse(response) as JSONApiResponse<unknown> & HttpSuccessResponse;
}
"#
        );
        Ok(())
    }

    #[test]
    fn default_only_error_keeps_its_scope_and_lazy_named_conversion() -> Result<(), SigilStitchError>
    {
        let ir = response_dispatch_ir();
        let op = ir
            .operations
            .iter()
            .find(|op| op.operation_id == "readDefault")
            .expect("default-only operation exists");
        let plan = TypeScriptPlan::new(
            &ir,
            EmitFlags {
                property_naming_camel_case: true,
                ..Default::default()
            },
        );
        let block = build_error_dispatch(op, true, &plan)?;
        assert_rendered!(
            TypeScript::new(),
            width = 100,
            block,
            r#"import type { Detail, Detail$Wire } from '../models/Detail';
import { detailFromJSON } from '../models/Detail';
import { JSONApiResponse } from '../runtime/runtime';

if (!(response.status >= 200 && response.status < 300)) {
  const errorRaw = response.clone();
  {
    let errorValue: Promise<Detail> | undefined;
    throw new ReadDefaultError(response, {
      kind: 'default',
      status: response.status,
      raw: response,
      value: () => {
        errorValue ??= new JSONApiResponse<Detail>(errorRaw.clone(), (json) => {
          return detailFromJSON(json as Detail$Wire);
        }).value();
        return errorValue;
      },
    });
  }
}
"#
        );
        Ok(())
    }
}
