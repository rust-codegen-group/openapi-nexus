//! API emission for IR operations (Go APIs).
//!
//! Groups operations by tag, emits one `apis/<tag>.go` in package `apis`. Each
//! file declares a `{Tag}API` struct carrying a `*runtime.Client` and exposes
//! one method per operation. Per-operation `{OperationID}Response` carries
//! `StatusCode`, `Raw *http.Response`, and typed payload fields for successful
//! responses.
//!
//! Non-2xx responses are surfaced as `*runtime.APIError` so callers can switch
//! on error via `errors.As`.
//!
//! File-level structure (package declaration, imports, struct/func declarations)
//! is assembled via sigil-stitch's `FileSpec`, `TypeSpec`, `FunSpec`, and
//! `CodeBlock` builders, giving us automatic import tracking through
//! `TypeName::importable`. Method bodies are emitted as `CodeBlock`s because
//! the imperative Go code (path templating, query building, JSON
//! marshal/unmarshal, status switch) does not fit the structural builders.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::multipart::{MultipartValueEncoding, multipart_parts_for_request_body};
use crate::generators::parameter_names::camel_stem;
use crate::generators::request_inputs::{RequestInputPlan, request_input_for_operation};
use crate::generators::response_headers::{
    ResponseHeaderPlan, ResponseHeaderValueKind, collect_response_headers,
    unique_response_header_accessor_names,
};
use crate::generators::response_names::response_entry_name as response_variant_name;
use crate::generators::{ArtifactKind, GeneratorError};
use crate::ir::types::{
    IrOperation, IrParameter, IrPrimitive, IrRequestBody, IrResponse, IrSpec, IrTypeExpr,
    ParameterLocation,
};
use heck::{ToPascalCase, ToSnakeCase};
use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::field_spec::FieldSpec;
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::import_spec::ImportSpec;
use sigil_stitch::spec::modifiers::TypeKind;
use sigil_stitch::spec::parameter_spec::ParameterSpec;
use sigil_stitch::spec::type_spec::TypeSpec;
use sigil_stitch::type_name::TypeName;

use super::sigil_emit::ModelTypes;

const APIS_PACKAGE: &str = "apis";
const RENDER_WIDTH: usize = 100;
type StitchResult<T> = Result<T, sigil_stitch::error::SigilStitchError>;

/// Generate every API file from the IR.
pub(crate) fn generate_api_files(
    ir: &IrSpec,
    module_path: &str,
    header: &str,
    request_inputs: &RequestInputPlan,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let by_tag = group_by_tag(&ir.operations);
    let mut files = Vec::with_capacity(by_tag.len());
    for (tag, ops) in &by_tag {
        let stem = tag.to_snake_case();
        // Avoid the `_test.go` suffix (Go treats those as test files).
        let filename = if stem.ends_with("_test") {
            format!("{stem}_api.go")
        } else {
            format!("{stem}.go")
        };
        let body = emit_api_file(tag, ops, ir, module_path, request_inputs).map_err(|source| {
            GeneratorError::emission(ArtifactKind::Api, format!("{tag} API"), source)
        })?;
        let content = format!("{header}{body}");
        files.push(FileInfo::api(filename, content));
    }
    Ok(files)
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

// ---------------------------------------------------------------------------
// File assembly
// ---------------------------------------------------------------------------

fn emit_api_file(
    tag: &str,
    ops: &[&IrOperation],
    ir: &IrSpec,
    module_path: &str,
    request_inputs: &RequestInputPlan,
) -> Result<String, sigil_stitch::error::SigilStitchError> {
    let struct_name = format!("{}API", tag.to_pascal_case());

    // Pre-plan each operation so we can build specs from the plans.
    let models_path = format!("{module_path}/models");
    let plans: Vec<OpPlan> = ops
        .iter()
        .map(|op| plan_operation(op, ir, request_inputs, ModelTypes::Imported(&models_path)))
        .collect();

    let filename = format!("{}.go", tag.to_snake_case());
    let mut fb = FileSpec::builder(&filename)
        .header(package_header()?)
        // Go binds packages, not their exported symbols. These three packages
        // are always present. Bind them once so a schema named Client, Context
        // or Response never gives one of several models a different alias.
        .add_import(ImportSpec::named(
            &format!("{module_path}/runtime"),
            "runtime",
        ))
        .add_import(ImportSpec::named("context", "context"))
        .add_import(ImportSpec::named("net/http", "http"))
        .add_type(build_api_struct(&struct_name)?)
        .add_function(build_constructor(&struct_name)?);

    // Body-level imports: packages used inside CodeBlock method bodies that
    // sigil can't infer from structural TypeName references.
    for import in collect_body_imports(&plans) {
        fb = fb.add_import(import);
    }

    // For each operation: response struct + method
    for plan in plans {
        fb = fb.add_type(build_response_struct(&plan)?);
        for accessor in
            build_go_header_accessors(&plan.response_type, "r.Raw.Header", &plan.success_headers)?
        {
            fb = fb.add_function(accessor);
        }
        fb = fb.add_code(build_error_types_block(&plan)?);
        for accessor in
            build_go_header_accessors(&plan.error_type, "r.Header", &plan.error_headers)?
        {
            fb = fb.add_function(accessor);
        }
        fb = fb.add_function(build_operation_fun(&struct_name, plan)?);
    }

    let file = fb.build()?;
    file.render(RENDER_WIDTH)
}

// ---------------------------------------------------------------------------
// Body-level import collection
// ---------------------------------------------------------------------------

fn collect_body_imports(plans: &[OpPlan<'_>]) -> Vec<ImportSpec> {
    let mut pkgs: BTreeSet<String> = BTreeSet::new();

    for plan in plans {
        let has_path_params = !plan.path_params.is_empty();
        let has_query_params = !plan.query_params.is_empty();
        let has_body = plan.body.is_some();
        let has_typed_responses =
            !plan.typed_responses.is_empty() || !plan.error_responses.is_empty();

        if has_path_params {
            pkgs.insert("strings".to_string());
        }
        if has_query_params {
            pkgs.insert("net/url".to_string());
        }
        if has_body {
            pkgs.insert("io".to_string());
            if let Some(body) = &plan.body {
                match body.encoding {
                    BodyEncoding::Multipart => {
                        pkgs.insert("fmt".to_string());
                        if let Some(parts) = &body.multipart_parts {
                            pkgs.insert("bytes".to_string());
                            if parts.iter().any(|part| part.is_binary) {
                                pkgs.insert("mime".to_string());
                            }
                            pkgs.insert("mime/multipart".to_string());
                            pkgs.insert("net/textproto".to_string());
                            for part in parts {
                                collect_stringify_imports(&part.type_expr, &mut pkgs);
                            }
                            if parts
                                .iter()
                                .any(|part| part.value_encoding == MultipartValueEncoding::Json)
                            {
                                pkgs.insert("encoding/json".to_string());
                            }
                        }
                    }
                    BodyEncoding::Json => {
                        pkgs.insert("bytes".to_string());
                        pkgs.insert("encoding/json".to_string());
                        pkgs.insert("fmt".to_string());
                    }
                    BodyEncoding::TextPlain => {
                        pkgs.insert("strings".to_string());
                    }
                    BodyEncoding::OctetStream => {
                        pkgs.insert("bytes".to_string());
                    }
                    BodyEncoding::FormUrlEncoded | BodyEncoding::Xml | BodyEncoding::Other => {
                        pkgs.insert("fmt".to_string());
                    }
                }
            }
        }
        // io.ReadAll used in error handling (4xx branch)
        pkgs.insert("io".to_string());
        pkgs.insert("fmt".to_string());
        if has_typed_responses {
            pkgs.insert("fmt".to_string());
            if plan
                .typed_responses
                .iter()
                .chain(plan.error_responses.iter())
                .any(|tr| tr.decoding == ResponseDecoding::Json)
            {
                pkgs.insert("encoding/json".to_string());
            }
        }
        if plan
            .success_headers
            .iter()
            .chain(&plan.error_headers)
            .any(|header| {
                matches!(
                    header.value_kind,
                    ResponseHeaderValueKind::Integer | ResponseHeaderValueKind::Number
                )
            })
        {
            pkgs.insert("strconv".to_string());
        }
        if plan
            .success_headers
            .iter()
            .chain(&plan.error_headers)
            .any(|header| header.value_kind == ResponseHeaderValueKind::Number)
        {
            pkgs.insert("math".to_string());
            pkgs.insert("regexp".to_string());
        }

        // Check if any param stringification needs strconv or fmt
        for p in plan
            .path_params
            .iter()
            .chain(&plan.query_params)
            .chain(&plan.header_params)
        {
            collect_stringify_imports(&p.param.type_expr, &mut pkgs);
        }
    }

    pkgs.into_iter()
        .map(|pkg| {
            let name = pkg.rsplit('/').next().unwrap_or(&pkg);
            ImportSpec::named(&pkg, name)
        })
        .collect()
}

fn collect_stringify_imports(t: &IrTypeExpr, pkgs: &mut BTreeSet<String>) {
    match t.representation() {
        IrTypeExpr::Primitive(
            IrPrimitive::String
            | IrPrimitive::Date
            | IrPrimitive::DateTime
            | IrPrimitive::Uuid
            | IrPrimitive::StringWithFormat(_)
            | IrPrimitive::Binary,
        )
        | IrTypeExpr::StringLiteral(_)
        | IrTypeExpr::StringEnum(_)
        | IrTypeExpr::Named(_) => {}
        IrTypeExpr::Primitive(IrPrimitive::Boolean)
        | IrTypeExpr::Primitive(IrPrimitive::Integer)
        | IrTypeExpr::Primitive(IrPrimitive::IntegerWithFormat(_))
        | IrTypeExpr::Primitive(IrPrimitive::Number)
        | IrTypeExpr::Primitive(IrPrimitive::NumberWithFormat(_)) => {
            pkgs.insert("strconv".to_string());
        }
        IrTypeExpr::Nullable(inner) => collect_stringify_imports(inner, pkgs),
        IrTypeExpr::Array(inner) => {
            pkgs.insert("strings".to_string());
            if !is_stringish_primitive(inner) {
                pkgs.insert("fmt".to_string());
            }
            collect_stringify_imports(inner, pkgs);
        }
        _ => {
            pkgs.insert("fmt".to_string());
        }
    }
}

fn is_stringish_primitive(t: &IrTypeExpr) -> bool {
    matches!(
        t.representation(),
        IrTypeExpr::Primitive(
            IrPrimitive::String
                | IrPrimitive::Date
                | IrPrimitive::DateTime
                | IrPrimitive::Uuid
                | IrPrimitive::StringWithFormat(_)
        ) | IrTypeExpr::StringLiteral(_)
            | IrTypeExpr::StringEnum(_)
    )
}

// ---------------------------------------------------------------------------
// Structural builders
// ---------------------------------------------------------------------------

/// Build a `package apis` header block.
fn package_header() -> StitchResult<CodeBlock> {
    sigil_quote!(GoLang {
        package $L(APIS_PACKAGE)
    })
}

/// Build the API struct: `type {Name}API struct { client *runtime.Client }`
fn build_api_struct(struct_name: &str) -> StitchResult<TypeSpec> {
    let runtime_client_ty = TypeName::qualified("runtime", "Client");

    TypeSpec::builder(struct_name, TypeKind::Struct)
        .doc(&format!(
            "{struct_name} groups operations under the corresponding tag."
        ))
        .add_field(FieldSpec::builder("client", TypeName::pointer(runtime_client_ty)).build()?)
        .build()
}

/// Build the constructor: `func New{Name}(client *runtime.Client) *{Name} { ... }`
fn build_constructor(struct_name: &str) -> StitchResult<FunSpec> {
    let runtime_client_ty = TypeName::qualified("runtime", "Client");
    let func_name = format!("New{struct_name}");

    let body = sigil_quote!(GoLang {
        return &$N(struct_name){client: client};
    })?;

    FunSpec::builder(&func_name)
        .doc(&format!(
            "New{struct_name} constructs a {struct_name} bound to client."
        ))
        .add_param(ParameterSpec::new(
            "client",
            TypeName::pointer(runtime_client_ty),
        )?)
        .returns(vec![TypeName::pointer(TypeName::primitive(struct_name))])
        .body(body)
        .build()
}

/// Build the response struct for an operation.
fn build_response_struct(plan: &OpPlan<'_>) -> StitchResult<TypeSpec> {
    // Raw *http.Response
    let http_response_ty = TypeName::qualified("http", "Response");

    let mut tb = TypeSpec::builder(&plan.response_type, TypeKind::Struct)
        .doc(&format!(
            "{} carries the response from the corresponding operation.",
            plan.response_type
        ))
        // StatusCode int
        .add_field(FieldSpec::builder("StatusCode", TypeName::primitive("int")).build()?)
        // Raw *http.Response
        .add_field(FieldSpec::builder("Raw", TypeName::pointer(http_response_ty)).build()?);

    // Typed response payload fields
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for tr in &plan.typed_responses {
        if !seen.insert(tr.field_name.clone()) {
            continue;
        }
        tb = tb.add_field(FieldSpec::builder(&tr.field_name, tr.go_type.clone()).build()?);
    }

    tb.build()
}

fn build_go_header_accessors(
    receiver_type: &str,
    headers_expr: &str,
    headers: &[ResponseHeaderPlan],
) -> StitchResult<Vec<FunSpec>> {
    let method_names = unique_response_header_accessor_names(headers, |wire_name| {
        let mut base = wire_name.to_pascal_case();
        if base.is_empty() || base.starts_with(|character: char| character.is_ascii_digit()) {
            base = format!("Header{base}");
        }
        format!("{base}Header")
    });
    headers
        .iter()
        .zip(method_names)
        .map(|(header, method_name)| {
            FunSpec::builder(&method_name)
                .receiver(ParameterSpec::new(
                    "r",
                    TypeName::pointer(TypeName::primitive(receiver_type)),
                )?)
                .returns(vec![
                    TypeName::primitive(go_header_type(header.value_kind)),
                    TypeName::primitive("bool"),
                ])
                .body(go_header_accessor_body(
                    header.value_kind,
                    headers_expr,
                    &header.wire_name,
                )?)
                .build()
        })
        .collect()
}

fn go_header_accessor_body(
    kind: ResponseHeaderValueKind,
    headers_expr: &str,
    wire_name: &str,
) -> StitchResult<CodeBlock> {
    let number_pattern = r"^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$";
    match kind {
        ResponseHeaderValueKind::String => sigil_quote!(GoLang {
            values := $L(headers_expr).Values($S(wire_name))
            if len(values) == 0 {
                return $S(""), false
            }
            return values[0], true
        }),
        ResponseHeaderValueKind::Integer => sigil_quote!(GoLang {
            values := $L(headers_expr).Values($S(wire_name))
            if len(values) == 0 {
                return 0, false
            }
            value, err := strconv.ParseInt(values[0], 10, 64)
            return value, err == nil
        }),
        ResponseHeaderValueKind::Number => sigil_quote!(GoLang {
            values := $L(headers_expr).Values($S(wire_name))
            if len(values) == 0 {
                return 0, false
            }
            matched, err := regexp.MatchString($S(number_pattern), values[0])
            if err != nil || !matched {
                return 0, false
            }
            value, err := strconv.ParseFloat(values[0], 64)
            return value, err == nil && !math.IsNaN(value) && !math.IsInf(value, 0)
        }),
        ResponseHeaderValueKind::Boolean => sigil_quote!(GoLang {
            values := $L(headers_expr).Values($S(wire_name))
            if len(values) == 0 {
                return false, false
            }
            switch values[0] {
            case $S("true"):
                return true, true
            case $S("false"):
                return false, true
            default:
                return false, false
            }
        }),
    }
}

fn go_header_type(kind: ResponseHeaderValueKind) -> &'static str {
    match kind {
        ResponseHeaderValueKind::String => "string",
        ResponseHeaderValueKind::Integer => "int64",
        ResponseHeaderValueKind::Number => "float64",
        ResponseHeaderValueKind::Boolean => "bool",
    }
}

fn build_error_types_block(plan: &OpPlan<'_>) -> StitchResult<CodeBlock> {
    let mut cb = CodeBlock::builder();
    let detail_interface = format!("{}Detail", plan.error_type);
    cb.add(
        &format!(
            "type {} struct {{\n\tStatusCode int\n\tStatus string\n\tHeader http.Header\n\tRawBody []byte\n\tDetail {}\n}}\n\n",
            plan.error_type, detail_interface
        ),
        (),
    );
    cb.add(
        &format!(
            "func (e *{}) Error() string {{\n\treturn fmt.Sprintf(\"api error: %%s\", e.Status)\n}}\n\n",
            plan.error_type
        ),
        (),
    );
    cb.add(
        &format!(
            "type {} interface {{\n\tis{}()\n}}\n\n",
            detail_interface, detail_interface
        ),
        (),
    );

    let mut seen = HashSet::new();
    for tr in &plan.error_responses {
        if !seen.insert(tr.field_name.clone()) {
            continue;
        }
        let detail_name = format!("{}{}", plan.method_name, tr.field_name);
        cb.add(
            &format!(
                "type {} struct {{\n\tStatusCode int\n\tHeader http.Header\n\tRawBody []byte\n}}\n\n",
                detail_name
            ),
            (),
        );
        cb.add(
            &format!("func (*{}) is{}() {{}}\n\n", detail_name, detail_interface),
            (),
        );
        cb.add_code(go_error_body_helper(&detail_name, tr)?);
    }

    let unexpected_name = format!("{}Unexpected", plan.method_name);
    cb.add(
        &format!(
            "type {} struct {{\n\tStatusCode int\n\tHeader http.Header\n\tRawBody []byte\n}}\n\n",
            unexpected_name
        ),
        (),
    );
    cb.add(
        &format!(
            "func (*{}) is{}() {{}}\n\n",
            unexpected_name, detail_interface
        ),
        (),
    );
    cb.add(
        &format!(
            "func (d *{}) Body() []byte {{\n\treturn append([]byte(nil), d.RawBody...)\n}}\n",
            unexpected_name
        ),
        (),
    );

    cb.build()
}

/// Build a FunSpec for an operation method.
fn build_operation_fun(struct_name: &str, plan: OpPlan<'_>) -> StitchResult<FunSpec> {
    let body = emit_method_body(&plan)?;
    let op = plan.op;
    let method_name = &plan.method_name;
    let mut fb = FunSpec::builder(method_name);

    // Doc comment
    if let Some(summary) = &op.summary {
        fb = fb.doc(&format!("{method_name} \u{2014} {summary}"));
    } else {
        fb = fb.doc(&format!(
            "{method_name} calls {} {}.",
            op.method.to_uppercase(),
            op.path,
        ));
    }
    if let Some(desc) = &op.description {
        fb = fb.doc("");
        for line in desc.lines() {
            fb = fb.doc(line);
        }
    }

    // Receiver: (a *{StructName})
    fb = fb.receiver(ParameterSpec::new(
        "a",
        TypeName::pointer(TypeName::primitive(struct_name)),
    )?);

    // Parameters: ctx context.Context, then path/query/header params, then body
    let context_ty = TypeName::qualified("context", "Context");
    fb = fb.add_param(ParameterSpec::new("ctx", context_ty)?);

    for p in plan
        .path_params
        .into_iter()
        .chain(plan.query_params)
        .chain(plan.header_params)
    {
        fb = fb.add_param(ParameterSpec::new(&p.var_name, p.go_type)?);
    }
    if let Some(input) = plan.body {
        fb = fb.add_param(ParameterSpec::new(&input.var_name, input.go_type)?);
    }

    // Return slots stay structured so sigil-stitch can lower imports and aliases.
    fb = fb.returns(vec![
        TypeName::pointer(TypeName::primitive(&plan.response_type)),
        TypeName::primitive("error"),
    ]);

    fb.body(body).build()
}

// ---------------------------------------------------------------------------
// Planning: resolve parameter names / types so emission is deterministic
// ---------------------------------------------------------------------------

struct OpPlan<'a> {
    op: &'a IrOperation,
    method_name: String,
    response_type: String,
    error_type: String,
    path_params: Vec<ParamBinding<'a>>,
    query_params: Vec<ParamBinding<'a>>,
    header_params: Vec<ParamBinding<'a>>,
    body: Option<BodyBinding>,
    typed_responses: Vec<TypedResponse>,
    error_responses: Vec<TypedResponse>,
    success_headers: Vec<ResponseHeaderPlan>,
    error_headers: Vec<ResponseHeaderPlan>,
}

struct ParamBinding<'a> {
    param: &'a IrParameter,
    var_name: String,
    go_type: TypeName,
}

impl ParamBinding<'_> {
    fn is_pointer(&self) -> bool {
        matches!(self.go_type, TypeName::Pointer(_))
    }
}

struct BodyBinding {
    var_name: String,
    go_type: TypeName,
    media_type: String,
    encoding: BodyEncoding,
    multipart_parts: Option<Vec<MultipartPart>>,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyEncoding {
    Json,
    Multipart,
    FormUrlEncoded,
    Xml,
    TextPlain,
    OctetStream,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResponseDecoding {
    Json,
    Text,
    Bytes,
}

struct TypedResponse {
    status: String,
    field_name: String,
    go_type: TypeName,
    decoding: ResponseDecoding,
}

impl TypedResponse {
    /// A pointer field receives the address of the decoded value. Map and
    /// slice fields receive the value directly, including a nil payload.
    fn payload_type(&self) -> (&TypeName, bool) {
        match &self.go_type {
            TypeName::Pointer(inner) => (inner, true),
            ty => (ty, false),
        }
    }
}

fn plan_operation<'a>(
    op: &'a IrOperation,
    ir: &IrSpec,
    request_inputs: &RequestInputPlan,
    models: ModelTypes<'_>,
) -> OpPlan<'a> {
    let op_id = sanitize_operation_id(&op.operation_id, &op.method, &op.path);
    let method_name = op_id.to_pascal_case();
    let response_type = format!("{method_name}Response");
    let error_type = format!("{method_name}Error");

    let mut used_names = HashSet::new();

    let mut path_params = Vec::new();
    let mut query_params = Vec::new();
    let mut header_params = Vec::new();
    for p in &op.parameters {
        let var_name = unique_name(&go_ident(&p.name), &mut used_names);
        let ty = models.resolve(&p.type_expr);
        let binding = ParamBinding {
            param: p,
            var_name,
            go_type: if p.required { ty } else { nilable(ty) },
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
        .and_then(|b| plan_body(op, b, ir, request_inputs, &mut used_names, models));

    let typed_responses = op
        .responses
        .iter()
        .filter(|r| is_success_status(&r.status))
        .filter_map(|r| plan_response(r, models))
        .collect();
    let error_responses = op
        .responses
        .iter()
        .filter(|r| !is_success_status(&r.status))
        .map(|r| plan_error_response(r, models))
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

fn plan_body(
    op: &IrOperation,
    b: &IrRequestBody,
    ir: &IrSpec,
    request_inputs: &RequestInputPlan,
    used_names: &mut HashSet<String>,
    models: ModelTypes<'_>,
) -> Option<BodyBinding> {
    let (media_type, t) = pick_body_content(b)?;
    let encoding = body_encoding(&media_type);
    let base_ty = match encoding {
        BodyEncoding::TextPlain => TypeName::primitive("string"),
        BodyEncoding::OctetStream => TypeName::slice(TypeName::primitive("byte")),
        BodyEncoding::Multipart => request_input_for_operation(request_inputs, op, &media_type)
            .map(|input| models.named(&input.name))
            .unwrap_or_else(|| models.resolve(&t)),
        BodyEncoding::Json
        | BodyEncoding::FormUrlEncoded
        | BodyEncoding::Xml
        | BodyEncoding::Other => models.resolve(&t),
    };
    let var_name = unique_name("body", used_names);
    let multipart_parts = if media_type_base(&media_type) == "multipart/form-data" {
        multipart_parts_for(b, &media_type, ir)
    } else {
        None
    };
    Some(BodyBinding {
        var_name,
        go_type: nilable(base_ty),
        media_type,
        encoding,
        multipart_parts,
    })
}

fn plan_response(r: &IrResponse, models: ModelTypes<'_>) -> Option<TypedResponse> {
    let (media_type, t) = pick_response_content(r)?;
    let decoding = response_decoding(&media_type);
    Some(TypedResponse {
        status: r.status.clone(),
        field_name: response_field_name(&r.status),
        go_type: response_type(decoding, &t, models),
        decoding,
    })
}

fn plan_error_response(r: &IrResponse, models: ModelTypes<'_>) -> TypedResponse {
    match pick_response_content(r) {
        Some((media_type, t)) => {
            let decoding = response_decoding(&media_type);
            TypedResponse {
                status: r.status.clone(),
                field_name: response_variant_name(&r.status),
                go_type: response_type(decoding, &t, models),
                decoding,
            }
        }
        None => TypedResponse {
            status: r.status.clone(),
            field_name: response_variant_name(&r.status),
            go_type: TypeName::slice(TypeName::primitive("byte")),
            decoding: ResponseDecoding::Bytes,
        },
    }
}

fn is_success_status(status: &str) -> bool {
    status
        .parse::<u16>()
        .is_ok_and(|code| (200..300).contains(&code))
        || status.eq_ignore_ascii_case("2XX")
}

fn response_type(decoding: ResponseDecoding, t: &IrTypeExpr, models: ModelTypes<'_>) -> TypeName {
    match decoding {
        ResponseDecoding::Json => nilable(models.resolve(t)),
        ResponseDecoding::Text => TypeName::pointer(TypeName::primitive("string")),
        ResponseDecoding::Bytes => TypeName::slice(TypeName::primitive("byte")),
    }
}

/// Slices, maps and explicit pointers already represent absence in Go.
fn nilable(ty: TypeName) -> TypeName {
    match ty {
        TypeName::Slice(_) | TypeName::Map { .. } | TypeName::Pointer(_) => ty,
        _ => TypeName::pointer(ty),
    }
}

fn unique_name(desired: &str, used: &mut HashSet<String>) -> String {
    // Go parameters share a scope with the receiver and bindings introduced by :=.
    // The array conversion closure also reads its input after declaring parts.
    let local = matches!(
        desired,
        "a" | "ctx"
            | "path"
            | "query"
            | "req"
            | "err"
            | "bodyReader"
            | "multipartContentType"
            | "httpResp"
            | "resp"
            | "responseBody"
            | "parts"
    );
    if !local && used.insert(desired.to_string()) {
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

// ---------------------------------------------------------------------------
// Method body emission (CodeBlock)
// ---------------------------------------------------------------------------

fn emit_method_body(plan: &OpPlan<'_>) -> StitchResult<CodeBlock> {
    let OpPlan {
        op,
        response_type,
        path_params,
        query_params,
        header_params,
        body,
        ..
    } = plan;

    let mut cb = CodeBlock::builder();

    // Path.
    cb.add_code(path_init(&op.path)?);
    for p in path_params {
        let placeholder = format!("{{{}}}", p.param.name);
        let value_expr = deref_if_pointer(&p.var_name, p.is_pointer());
        let stringified = render_value_as_string(&value_expr, &p.param.type_expr);
        cb.add_code(path_replace(&placeholder, &stringified)?);
    }

    // Query.
    let has_query = !query_params.is_empty();
    if has_query {
        cb.add_code(query_init()?);
        for p in query_params {
            let value_expr = deref_if_pointer(&p.var_name, p.is_pointer());
            let stringified = render_value_as_string(&value_expr, &p.param.type_expr);
            cb.add_code(query_set_guarded(
                p.param.required || !p.is_pointer(),
                &p.var_name,
                &p.param.name,
                &stringified,
            )?);
        }
    }

    // Body.
    if let Some(body) = body {
        cb.add_code(body_reader_decl()?);
        match body.encoding {
            BodyEncoding::Multipart => {
                cb.add_code(multipart_content_type_decl()?);
                if let Some(parts) = &body.multipart_parts {
                    emit_multipart_body(&mut cb, body, parts);
                } else {
                    cb.add_code(return_unsupported_multipart_request_body()?);
                }
            }
            BodyEncoding::Json => {
                cb.begin_control_flow(&format!("if {} != nil", body.var_name), ());
                cb.add_code(json_marshal_body(&body.var_name)?);
                cb.begin_control_flow("if err != nil", ());
                cb.add_code(return_marshal_body_error()?);
                cb.end_control_flow();
                cb.add_code(body_reader_bytes_buffer()?);
                cb.end_control_flow();
            }
            BodyEncoding::TextPlain => {
                cb.begin_control_flow(&format!("if {} != nil", body.var_name), ());
                cb.add_code(body_reader_string_pointer(&body.var_name)?);
                cb.end_control_flow();
            }
            BodyEncoding::OctetStream => {
                cb.begin_control_flow(&format!("if {} != nil", body.var_name), ());
                cb.add_code(body_reader_bytes(&body.var_name)?);
                cb.end_control_flow();
            }
            BodyEncoding::FormUrlEncoded | BodyEncoding::Xml | BodyEncoding::Other => {
                cb.add_code(return_unsupported_request_body_media_type(
                    &body.media_type,
                )?);
            }
        }
    }

    // Build request.
    cb.add_code(new_request_stmt(
        &op.method.to_uppercase(),
        has_query,
        body.is_some(),
    )?);
    cb.begin_control_flow("if err != nil", ());
    cb.add_code(return_nil_err()?);
    cb.end_control_flow();
    for p in header_params {
        let value_expr = deref_if_pointer(&p.var_name, p.is_pointer());
        let stringified = render_value_as_string(&value_expr, &p.param.type_expr);
        cb.add_code(set_header_guarded(
            p.param.required || !p.is_pointer(),
            &p.var_name,
            &go_string_literal(&p.param.name),
            &stringified,
        ));
    }

    if let Some(body) = body {
        if body.encoding == BodyEncoding::Multipart {
            cb.begin_control_flow("if multipartContentType != \"\"", ());
            cb.add_code(set_header(
                &go_string_literal("Content-Type"),
                "multipartContentType",
            )?);
            cb.end_control_flow();
        } else {
            cb.add_code(set_header(
                &go_string_literal("Content-Type"),
                &go_string_literal(&body.media_type),
            )?);
        }
    }
    cb.add_code(set_header(
        &go_string_literal("Accept"),
        &go_string_literal("application/json"),
    )?);

    // Dispatch.
    cb.add_code(do_request());
    cb.begin_control_flow("if err != nil", ());
    cb.add_code(return_nil_err()?);
    cb.end_control_flow();
    cb.add_code(defer_body_close());

    cb.add_code(response_init(response_type));
    cb.add_code(return_operation_error(plan)?);

    if !plan.typed_responses.is_empty() {
        cb.add_code(response_body_read());
        cb.begin_control_flow("if err != nil", ());
        cb.add_code(return_read_response_error());
        cb.end_control_flow();
        cb.add_line();

        let mut numeric_responses: Vec<&TypedResponse> = Vec::new();
        let mut wildcard_responses: Vec<&TypedResponse> = Vec::new();
        for tr in &plan.typed_responses {
            if tr.status.parse::<u16>().is_ok() {
                numeric_responses.push(tr);
            } else {
                wildcard_responses.push(tr);
            }
        }

        cb.begin_control_flow("switch httpResp.StatusCode", ());
        for tr in &numeric_responses {
            let code = tr.status.parse::<u16>().map_err(|_| {
                sigil_stitch::error::SigilStitchError::Render {
                    context: format!("Go response status {}", tr.status),
                    message: "expected a numeric status after planning".into(),
                }
            })?;
            cb.add(&format!("case {code}:"), ());
            cb.add_line();
            cb.add_code(emit_decode_into_from_bytes(tr)?);
        }
        cb.add("default:", ());
        cb.add_line();
        cb.add("%>", ());
        for tr in &wildcard_responses {
            let (low, high) = wildcard_range(&tr.status);
            cb.begin_control_flow(
                &format!(
                    "if httpResp.StatusCode >= {} && httpResp.StatusCode < {}",
                    low, high
                ),
                (),
            );
            cb.add_code(emit_decode_into_from_bytes(tr)?);
            cb.end_control_flow();
        }
        cb.add("%<", ());
        cb.end_control_flow();
    }

    cb.add_code(return_resp_nil());
    cb.build()
}

fn path_init(path: &str) -> StitchResult<CodeBlock> {
    let stmt = format!("path := {}", go_string_literal(path));
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
}

fn path_replace(placeholder: &str, value_expr: &str) -> StitchResult<CodeBlock> {
    let stmt = format!(
        "path = strings.Replace(path, {}, {value_expr}, 1)",
        go_string_literal(placeholder)
    );
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
}

fn query_init() -> StitchResult<CodeBlock> {
    let stmt = "query := url.Values{}";
    sigil_quote!(GoLang {
        $L(stmt)
    })
}

fn query_set_guarded(
    always_set: bool,
    var_name: &str,
    name: &str,
    value_expr: &str,
) -> StitchResult<CodeBlock> {
    let stmt = format!("query.Set({}, {value_expr})", go_string_literal(name));
    let guard = format!("{var_name} != nil");
    sigil_quote!(GoLang {
        $if(always_set) {
            $L(stmt.as_str())
        } $else {
            if $L(guard.as_str()) {
                $L(stmt.as_str())
            }
        }
    })
}

fn body_reader_decl() -> StitchResult<CodeBlock> {
    sigil_quote!(GoLang {
        var bodyReader io.Reader
    })
}

fn multipart_content_type_decl() -> StitchResult<CodeBlock> {
    sigil_quote!(GoLang {
        var multipartContentType string
    })
}

fn return_unsupported_multipart_request_body() -> StitchResult<CodeBlock> {
    sigil_quote!(GoLang {
        return nil, fmt.Errorf("unsupported multipart request body: schema must be object-shaped")
    })
}

fn json_marshal_body(body_var: &str) -> StitchResult<CodeBlock> {
    let stmt = format!("buf, err := json.Marshal({body_var})");
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
}

fn return_marshal_body_error() -> StitchResult<CodeBlock> {
    sigil_quote!(GoLang {
        return nil, fmt.Errorf("marshal body: %w", err)
    })
}

fn body_reader_bytes_buffer() -> StitchResult<CodeBlock> {
    sigil_quote!(GoLang {
        bodyReader = bytes.NewReader(buf)
    })
}

fn body_reader_string_pointer(body_var: &str) -> StitchResult<CodeBlock> {
    let stmt = format!("bodyReader = strings.NewReader(*{body_var})");
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
}

fn body_reader_bytes(body_var: &str) -> StitchResult<CodeBlock> {
    let stmt = format!("bodyReader = bytes.NewReader({body_var})");
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
}

fn return_unsupported_request_body_media_type(media_type: &str) -> StitchResult<CodeBlock> {
    let message = format!("unsupported request body media type: {media_type}");
    sigil_quote!(GoLang {
        return nil, fmt.Errorf($S(message.as_str()))
    })
}

fn new_request_stmt(method: &str, has_query: bool, has_body: bool) -> StitchResult<CodeBlock> {
    let query_body_stmt =
        format!("req, err := a.client.NewRequest(ctx, {method:?}, path, query, bodyReader)");
    let query_no_body_stmt =
        format!("req, err := a.client.NewRequest(ctx, {method:?}, path, query, nil)");
    let no_query_body_stmt =
        format!("req, err := a.client.NewRequest(ctx, {method:?}, path, nil, bodyReader)");
    let no_query_no_body_stmt =
        format!("req, err := a.client.NewRequest(ctx, {method:?}, path, nil, nil)");
    sigil_quote!(GoLang {
        $if(has_query && has_body) {
            $L(query_body_stmt.as_str())
        } $else_if(has_query) {
            $L(query_no_body_stmt.as_str())
        } $else_if(has_body) {
            $L(no_query_body_stmt.as_str())
        } $else {
            $L(no_query_no_body_stmt.as_str())
        }
    })
}

fn return_nil_err() -> StitchResult<CodeBlock> {
    sigil_quote!(GoLang {
        return nil, err
    })
}

fn set_header(name_expr: &str, value_expr: &str) -> StitchResult<CodeBlock> {
    let stmt = format!("req.Header.Set({name_expr}, {value_expr})");
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
}
fn set_header_guarded(
    always_set: bool,
    var_name: &str,
    name_expr: &str,
    value_expr: &str,
) -> CodeBlock {
    let stmt = format!("req.Header.Set({name_expr}, {value_expr})");
    let guard = format!("{var_name} != nil");
    sigil_quote!(GoLang {
        $if(always_set) {
            $L(stmt.as_str())
        } $else {
            if $L(guard.as_str()) {
                $L(stmt.as_str())
            }
        }
    })
    .expect("guarded header set builds")
}

fn do_request() -> CodeBlock {
    sigil_quote!(GoLang {
        httpResp, err := a.client.Do(req)
    })
    .expect("do request builds")
}

fn defer_body_close() -> CodeBlock {
    sigil_quote!(GoLang {
        defer httpResp.Body.Close()
    })
    .expect("defer body close builds")
}

fn response_init(response_type: &str) -> CodeBlock {
    let stmt =
        format!("resp := &{response_type}{{StatusCode: httpResp.StatusCode, Raw: httpResp}}");
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
    .expect("response init builds")
}

fn response_body_read() -> CodeBlock {
    sigil_quote!(GoLang {
        responseBody, err := io.ReadAll(httpResp.Body)
    })
    .expect("response body read builds")
}

fn return_read_response_error() -> CodeBlock {
    sigil_quote!(GoLang {
        return nil, fmt.Errorf("read response: %w", err)
    })
    .expect("read response error builds")
}

fn return_operation_error(plan: &OpPlan<'_>) -> StitchResult<CodeBlock> {
    let mut cb = CodeBlock::builder();
    cb.begin_control_flow(
        "if httpResp.StatusCode < 200 || httpResp.StatusCode >= 300",
        (),
    );
    cb.add_code(response_body_read());
    cb.begin_control_flow("if err != nil", ());
    cb.add_code(return_read_response_error());
    cb.end_control_flow();
    cb.begin_control_flow("switch httpResp.StatusCode", ());

    let mut seen = HashSet::new();
    for tr in plan
        .error_responses
        .iter()
        .filter(|tr| tr.status.parse::<u16>().is_ok())
    {
        if !seen.insert(tr.field_name.clone()) {
            continue;
        }
        let code = tr.status.parse::<u16>().map_err(|_| {
            sigil_stitch::error::SigilStitchError::Render {
                context: format!("Go error response status {}", tr.status),
                message: "expected a numeric status after planning".into(),
            }
        })?;
        cb.add(&format!("case {code}:"), ());
        cb.add_line();
        cb.add("%>", ());
        cb.add_code(return_operation_error_detail(plan, tr)?);
        cb.add("%<", ());
    }

    cb.add("default:", ());
    cb.add_line();
    cb.add("%>", ());
    for tr in plan
        .error_responses
        .iter()
        .filter(|tr| tr.status.ends_with("XX"))
    {
        let (low, high) = wildcard_range(&tr.status);
        cb.begin_control_flow(
            &format!("if httpResp.StatusCode >= {low} && httpResp.StatusCode < {high}"),
            (),
        );
        cb.add_code(return_operation_error_detail(plan, tr)?);
        cb.end_control_flow();
    }
    if let Some(default) = plan
        .error_responses
        .iter()
        .find(|tr| tr.status.eq_ignore_ascii_case("default"))
    {
        cb.add_code(return_operation_error_detail(plan, default)?);
    } else {
        let detail_name = format!("{}Unexpected", plan.method_name);
        cb.add_code(return_operation_error_expr(
            plan,
            &detail_name,
            "Unexpected",
        )?);
    }
    cb.add("%<", ());

    cb.end_control_flow();
    cb.end_control_flow();
    cb.build()
}

fn return_operation_error_detail(plan: &OpPlan<'_>, tr: &TypedResponse) -> StitchResult<CodeBlock> {
    let detail_name = format!("{}{}", plan.method_name, tr.field_name);
    return_operation_error_expr(plan, &detail_name, &tr.field_name)
}

fn return_operation_error_expr(
    plan: &OpPlan<'_>,
    detail_name: &str,
    _variant_name: &str,
) -> StitchResult<CodeBlock> {
    let stmt = format!(
        "detail := &{detail_name}{{StatusCode: httpResp.StatusCode, Header: httpResp.Header.Clone(), RawBody: append([]byte(nil), responseBody...)}}"
    );
    let ret = format!(
        "return nil, &{}{{StatusCode: httpResp.StatusCode, Status: httpResp.Status, Header: httpResp.Header.Clone(), RawBody: append([]byte(nil), responseBody...), Detail: detail}}",
        plan.error_type
    );
    sigil_quote!(GoLang {
        $L(stmt.as_str())
        $L(ret.as_str())
    })
}

fn return_resp_nil() -> CodeBlock {
    sigil_quote!(GoLang {
        return resp, nil
    })
    .expect("return response builds")
}

fn emit_multipart_body(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    body: &BodyBinding,
    parts: &[MultipartPart],
) {
    cb.begin_control_flow(&format!("if {} != nil", body.var_name), ());
    cb.add_code(multipart_buffer_init());
    cb.add_code(multipart_writer_init());
    for part in parts {
        let value_expr = format!("{}.{}", body.var_name, part.field_name);
        if part.required {
            emit_required_multipart_part(cb, part, &value_expr);
        } else {
            cb.begin_control_flow(&format!("if {value_expr} != nil"), ());
            cb.add_code(optional_multipart_value(&value_expr));
            emit_required_multipart_part(cb, part, "value");
            cb.end_control_flow();
        }
    }
    cb.begin_control_flow("if err := writer.Close(); err != nil", ());
    cb.add_code(return_close_multipart_writer_error());
    cb.end_control_flow();
    cb.add_code(multipart_body_reader_assign());
    cb.add_code(multipart_content_type_assign());
    cb.end_control_flow();
}

fn multipart_buffer_init() -> CodeBlock {
    let stmt = "buf := &bytes.Buffer{}";
    sigil_quote!(GoLang {
        $L(stmt)
    })
    .expect("multipart buffer init builds")
}

fn multipart_writer_init() -> CodeBlock {
    sigil_quote!(GoLang {
        writer := multipart.NewWriter(buf)
    })
    .expect("multipart writer init builds")
}

fn optional_multipart_value(value_expr: &str) -> CodeBlock {
    let stmt = format!("value := *{value_expr}");
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
    .expect("optional multipart value builds")
}

fn return_close_multipart_writer_error() -> CodeBlock {
    let stmt = "return nil, fmt.Errorf(\"close multipart writer: %w\", err)";
    sigil_quote!(GoLang {
        $L(stmt)
    })
    .expect("close multipart writer error builds")
}

fn multipart_body_reader_assign() -> CodeBlock {
    sigil_quote!(GoLang {
        bodyReader = buf
    })
    .expect("multipart body reader assign builds")
}

fn multipart_content_type_assign() -> CodeBlock {
    sigil_quote!(GoLang {
        multipartContentType = writer.FormDataContentType()
    })
    .expect("multipart content type assign builds")
}

fn emit_required_multipart_part(
    cb: &mut sigil_stitch::code_block::CodeBlockBuilder,
    part: &MultipartPart,
    value_expr: &str,
) {
    cb.add("{", ());
    cb.add_line();
    cb.add_code(multipart_part_header_init());
    if part.is_binary {
        cb.add_code(multipart_binary_disposition(
            value_expr,
            &go_string_literal(&part.wire_name),
        ));
        cb.add_code(multipart_part_header_set(
            &go_string_literal("Content-Disposition"),
            "disposition",
        ));
    } else {
        let disposition = format!("form-data; name={}", go_string_literal(&part.wire_name));
        cb.add_code(multipart_part_header_set(
            &go_string_literal("Content-Disposition"),
            &go_string_literal(&disposition),
        ));
    }
    cb.add_code(multipart_part_header_set(
        &go_string_literal("Content-Type"),
        &go_string_literal(&part.content_type),
    ));
    cb.add_code(multipart_part_writer_create());
    cb.begin_control_flow("if err != nil", ());
    cb.add_code(return_create_multipart_part_error());
    cb.end_control_flow();
    if part.is_binary {
        cb.begin_control_flow(
            &format!("if _, err := partWriter.Write({value_expr}.Data); err != nil"),
            (),
        );
        cb.add_code(return_write_multipart_file_error());
        cb.end_control_flow();
    } else if part.value_encoding == MultipartValueEncoding::Json {
        cb.add_code(multipart_json_value(value_expr));
        cb.begin_control_flow("if err != nil", ());
        cb.add_code(return_marshal_multipart_field_error());
        cb.end_control_flow();
        cb.begin_control_flow("if _, err := partWriter.Write(partValue); err != nil", ());
        cb.add_code(return_write_multipart_field_error());
        cb.end_control_flow();
    } else if part.value_encoding == MultipartValueEncoding::Unsupported {
        cb.add_code(return_unsupported_multipart_part_error());
    } else {
        cb.begin_control_flow(
            &format!(
                "if _, err := io.WriteString(partWriter, {}); err != nil",
                render_value_as_string(value_expr, &part.type_expr)
            ),
            (),
        );
        cb.add_code(return_write_multipart_field_error());
        cb.end_control_flow();
    }
    cb.add("}", ());
    cb.add_line();
}

fn multipart_part_header_init() -> CodeBlock {
    let stmt = "partHeader := textproto.MIMEHeader{}";
    sigil_quote!(GoLang {
        $L(stmt)
    })
    .expect("multipart part header init builds")
}

fn multipart_binary_disposition(value_expr: &str, wire_name: &str) -> CodeBlock {
    let stmt = format!(
        "disposition := mime.FormatMediaType(\"form-data\", map[string]string{{\"name\": {wire_name}, \"filename\": {value_expr}.FilenameOrDefault({wire_name})}})"
    );
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
    .expect("multipart binary disposition builds")
}

fn multipart_part_header_set(name_expr: &str, value_expr: &str) -> CodeBlock {
    let stmt = format!("partHeader.Set({name_expr}, {value_expr})");
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
    .expect("multipart part header set builds")
}

fn multipart_part_writer_create() -> CodeBlock {
    sigil_quote!(GoLang {
        partWriter, err := writer.CreatePart(partHeader)
    })
    .expect("multipart part writer create builds")
}

fn return_create_multipart_part_error() -> CodeBlock {
    sigil_quote!(GoLang {
        return nil, fmt.Errorf("create multipart part: %w", err)
    })
    .expect("create multipart part error builds")
}

fn return_write_multipart_file_error() -> CodeBlock {
    sigil_quote!(GoLang {
        return nil, fmt.Errorf("write multipart file: %w", err)
    })
    .expect("write multipart file error builds")
}

fn multipart_json_value(value_expr: &str) -> CodeBlock {
    let stmt = format!("partValue, err := json.Marshal({value_expr})");
    sigil_quote!(GoLang {
        $L(stmt.as_str())
    })
    .expect("multipart JSON value builds")
}

fn return_marshal_multipart_field_error() -> CodeBlock {
    sigil_quote!(GoLang {
        return nil, fmt.Errorf("marshal multipart field: %w", err)
    })
    .expect("marshal multipart field error builds")
}

fn return_write_multipart_field_error() -> CodeBlock {
    sigil_quote!(GoLang {
        return nil, fmt.Errorf("write multipart field: %w", err)
    })
    .expect("write multipart field error builds")
}

fn return_unsupported_multipart_part_error() -> CodeBlock {
    sigil_quote!(GoLang {
        return nil, fmt.Errorf("unsupported multipart part content type")
    })
    .expect("unsupported multipart part error builds")
}

fn emit_decode_into_from_bytes(
    tr: &TypedResponse,
) -> Result<CodeBlock, sigil_stitch::error::SigilStitchError> {
    let field = tr.field_name.as_str();
    let (elem_ty, by_address) = tr.payload_type();
    match tr.decoding {
        ResponseDecoding::Json => sigil_quote!(GoLang {
            $>
            var payload $T(elem_ty.clone())
            if err := json.Unmarshal(responseBody, &payload); err != nil {
                return nil, fmt.Errorf("decode response: %w", err)
            }
            $if(by_address) {
                resp.$N(field) = &payload
            } $else {
                resp.$N(field) = payload
            }
            $<
        }),
        ResponseDecoding::Text => sigil_quote!(GoLang {
            $>
            payload := string(responseBody)
            resp.$N(field) = &payload
            $<
        }),
        ResponseDecoding::Bytes => sigil_quote!(GoLang {
            $>
            payload := append([]byte(nil), responseBody...)
            resp.$N(field) = payload
            $<
        }),
    }
}

fn go_error_body_helper(
    detail_name: &str,
    tr: &TypedResponse,
) -> Result<CodeBlock, sigil_stitch::error::SigilStitchError> {
    match tr.decoding {
        ResponseDecoding::Json => {
            let (elem_ty, by_address) = tr.payload_type();
            sigil_quote!(GoLang {
                func (d *$N(detail_name)) Body() ($T(tr.go_type.clone()), error) {
                    var value $T(elem_ty.clone())
                    if err := json.Unmarshal(d.RawBody, &value); err != nil {
                        return nil, err
                    }
                    $if(by_address) {
                        return &value, nil
                    } $else {
                        return value, nil
                    }
                }
            })
        }
        ResponseDecoding::Text => sigil_quote!(GoLang {
            func (d *$N(detail_name)) Body() string {
                return string(d.RawBody)
            }
        }),
        ResponseDecoding::Bytes => sigil_quote!(GoLang {
            func (d *$N(detail_name)) Body() []byte {
                return append([]byte(nil), d.RawBody...)
            }
        }),
    }
}

fn deref_if_pointer(var: &str, is_pointer: bool) -> String {
    if is_pointer {
        format!("*{var}")
    } else {
        var.to_string()
    }
}

// ---------------------------------------------------------------------------
// Response payload fields
// ---------------------------------------------------------------------------

fn response_field_name(status: &str) -> String {
    if status == "default" {
        "Default".to_string()
    } else if let Ok(code) = status.parse::<u16>() {
        format!("Status{code}")
    } else {
        format!("Status{}", status.to_uppercase())
    }
}

fn wildcard_range(status: &str) -> (u16, u16) {
    match status.to_uppercase().as_str() {
        "1XX" => (100, 200),
        "2XX" => (200, 300),
        "3XX" => (300, 400),
        "4XX" => (400, 500),
        "5XX" => (500, 600),
        _ => (0, 1000),
    }
}

fn body_encoding(media_type: &str) -> BodyEncoding {
    let base = media_type_base(media_type);
    if base == "multipart/form-data" {
        BodyEncoding::Multipart
    } else if is_json_media_type(media_type) {
        BodyEncoding::Json
    } else if base == "application/x-www-form-urlencoded" {
        BodyEncoding::FormUrlEncoded
    } else if is_xml_media_type(media_type) {
        BodyEncoding::Xml
    } else if base == "text/plain" {
        BodyEncoding::TextPlain
    } else if base == "application/octet-stream" {
        BodyEncoding::OctetStream
    } else {
        BodyEncoding::Other
    }
}

fn response_decoding(media_type: &str) -> ResponseDecoding {
    let base = media_type_base(media_type);
    if is_json_media_type(media_type) {
        ResponseDecoding::Json
    } else if base == "text/plain" || is_xml_media_type(media_type) {
        ResponseDecoding::Text
    } else {
        ResponseDecoding::Bytes
    }
}

fn pick_body_content(body: &IrRequestBody) -> Option<(String, IrTypeExpr)> {
    pick_media_type(&body.content, |media_type| {
        media_type_base(media_type) == "application/json"
    })
    .or_else(|| pick_media_type(&body.content, is_json_media_type))
    .or_else(|| {
        pick_media_type(&body.content, |media_type| {
            media_type_base(media_type) == "multipart/form-data"
        })
    })
    .or_else(|| {
        pick_media_type(&body.content, |media_type| {
            media_type_base(media_type) == "application/x-www-form-urlencoded"
        })
    })
    .or_else(|| pick_media_type(&body.content, is_xml_media_type))
    .or_else(|| {
        pick_media_type(&body.content, |media_type| {
            media_type_base(media_type) == "text/plain"
        })
    })
    .or_else(|| {
        pick_media_type(&body.content, |media_type| {
            media_type_base(media_type) == "application/octet-stream"
        })
    })
    .or_else(|| pick_first_content(&body.content))
}

fn pick_response_content(r: &IrResponse) -> Option<(String, IrTypeExpr)> {
    pick_media_type(&r.content, |media_type| {
        media_type_base(media_type) == "application/json"
    })
    .or_else(|| pick_media_type(&r.content, is_json_media_type))
    .or_else(|| {
        pick_media_type(&r.content, |media_type| {
            media_type_base(media_type) == "application/octet-stream"
        })
    })
    .or_else(|| {
        pick_media_type(&r.content, |media_type| {
            media_type_base(media_type) == "text/plain"
        })
    })
    .or_else(|| pick_media_type(&r.content, is_xml_media_type))
    .or_else(|| pick_first_content(&r.content))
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

fn multipart_parts_for(
    body: &IrRequestBody,
    media_type: &str,
    ir: &IrSpec,
) -> Option<Vec<MultipartPart>> {
    multipart_parts_for_request_body(body, media_type, ir).map(|parts| {
        parts
            .into_iter()
            .map(|part| MultipartPart {
                field_name: go_field_name(&part.wire_name),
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

fn go_string_literal(value: &str) -> String {
    format!("{value:?}")
}

// ---------------------------------------------------------------------------
// Param -> Go identifier, value -> Go string expression
// ---------------------------------------------------------------------------

fn go_ident(name: &str) -> String {
    let camel = camel_stem(name);
    // A parameter must not hide a package or predeclared name used in the method body.
    match camel.as_str() {
        "type" | "func" | "var" | "const" | "map" | "range" | "select" | "case" | "default"
        | "chan" | "go" | "if" | "else" | "for" | "return" | "break" | "continue" | "switch"
        | "interface" | "struct" | "package" | "import" | "fallthrough" | "goto" | "defer"
        | "io" | "fmt" | "json" | "models" | "url" | "strconv" | "mime" | "multipart"
        | "textproto" | "bytes" | "strings" | "nil" | "append" | "make" | "len" | "string"
        | "byte" | "int" | "int32" | "int64" | "bool" | "float32" | "float64" | "any" => {
            format!("{camel}_")
        }
        _ => camel,
    }
}

fn go_field_name(name: &str) -> String {
    name.to_pascal_case()
}

fn render_value_as_string(value_expr: &str, t: &IrTypeExpr) -> String {
    match t.representation() {
        IrTypeExpr::Primitive(
            IrPrimitive::String
            | IrPrimitive::Date
            | IrPrimitive::DateTime
            | IrPrimitive::Uuid
            | IrPrimitive::StringWithFormat(_),
        )
        | IrTypeExpr::StringLiteral(_)
        | IrTypeExpr::StringEnum(_) => value_expr.to_string(),
        IrTypeExpr::Primitive(IrPrimitive::Boolean) => {
            format!("strconv.FormatBool({value_expr})")
        }
        IrTypeExpr::Primitive(IrPrimitive::Integer)
        | IrTypeExpr::Primitive(IrPrimitive::IntegerWithFormat(_)) => {
            format!("strconv.FormatInt(int64({value_expr}), 10)")
        }
        IrTypeExpr::Primitive(IrPrimitive::Number)
        | IrTypeExpr::Primitive(IrPrimitive::NumberWithFormat(_)) => {
            format!("strconv.FormatFloat(float64({value_expr}), 'f', -1, 64)")
        }
        IrTypeExpr::Nullable(inner) => render_value_as_string(value_expr, inner),
        IrTypeExpr::Named(_) => {
            format!("string({value_expr})")
        }
        IrTypeExpr::Array(inner) => {
            if is_stringish_primitive(inner) {
                format!("strings.Join({value_expr}, \",\")")
            } else {
                let (item_expr, item_type) =
                    if let IrTypeExpr::Nullable(real_inner) = inner.representation() {
                        ("*v", real_inner.as_ref())
                    } else {
                        ("v", inner.as_ref())
                    };
                let item_fmt = render_value_as_string(item_expr, item_type);
                format!(
                    "strings.Join(func() []string {{ parts := make([]string, len({value_expr})); for i, v := range {value_expr} {{ parts[i] = {item_fmt} }}; return parts }}(), \",\")"
                )
            }
        }
        _ => format!("fmt.Sprintf(\"%%v\", {value_expr})"),
    }
}

// ---------------------------------------------------------------------------
// Misc
// ---------------------------------------------------------------------------

fn sanitize_operation_id(op_id: &str, method: &str, path: &str) -> String {
    if !op_id.is_empty() {
        return op_id.to_string();
    }
    let path_part: String = path
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    format!("{method}_{path_part}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_inputs_preserve_nested_model_and_binary_types() {
        let models = ModelTypes::Imported("sdk.example/v2/models");
        let named = IrTypeExpr::Named("item_key".into());
        let nullable = IrTypeExpr::Nullable(Box::new(named));
        let item = TypeName::pointer(TypeName::importable("sdk.example/v2/models", "ItemKey"));
        assert_eq!(nilable(models.resolve(&nullable)), item);

        let groups = IrTypeExpr::Map(Box::new(IrTypeExpr::Array(Box::new(nullable))));
        assert_eq!(
            nilable(models.resolve(&groups)),
            TypeName::map(TypeName::primitive("string"), TypeName::slice(item))
        );
        assert_eq!(
            nilable(models.resolve(&IrTypeExpr::Primitive(IrPrimitive::Binary))),
            TypeName::slice(TypeName::primitive("byte"))
        );
    }

    #[test]
    fn parameter_only_model_import_is_collected_from_the_signature() {
        let source = r#"openapi: 3.1.0
info: {title: Filters, version: '1'}
paths:
  /items:
    get:
      operationId: list
      parameters:
        - {in: query, name: mode, schema: {$ref: '#/components/schemas/Mode'}}
      responses: {'204': {description: OK}}
components:
  schemas:
    Mode: {type: string, enum: [recent, all]}
"#;
        let ir =
            crate::ir::lower::lower(crate::parser::parse_content_yaml(source).unwrap()).unwrap();
        let files =
            generate_api_files(&ir, "sdk.example/v2", "", &RequestInputPlan::empty()).unwrap();
        let api = &files[0].content;
        for expected in [
            r#""sdk.example/v2/models""#,
            "func (a *DefaultAPI) List(ctx context.Context, mode *models.Mode) (*ListResponse, error) {",
            "if mode != nil {",
            r#"query.Set("mode", string(*mode))"#,
        ] {
            assert!(
                api.lines().any(|line| line.trim() == expected),
                "{expected}\n{api}"
            );
        }
    }

    #[test]
    fn go_package_qualifiers_disambiguate_matching_exported_names() {
        let source = r#"openapi: 3.1.0
info: {title: Names, version: '1'}
paths:
  /items:
    post:
      operationId: send
      requestBody:
        content:
          application/json:
            schema: {type: array, items: {$ref: '#/components/schemas/Client'}}
      responses:
        '200':
          description: OK
          content:
            application/json:
              schema: {type: object, additionalProperties: {$ref: '#/components/schemas/Response'}}
        '400':
          description: Invalid
          content:
            application/json:
              schema: {$ref: '#/components/schemas/Context'}
components:
  schemas:
    Client: {type: string}
    Response: {type: string}
    Context: {type: string}
"#;
        let ir =
            crate::ir::lower::lower(crate::parser::parse_content_yaml(source).unwrap()).unwrap();
        let files =
            generate_api_files(&ir, "sdk.example/v2", "", &RequestInputPlan::empty()).unwrap();
        let api = &files[0].content;
        assert_eq!(api.matches("\"sdk.example/v2/models\"").count(), 1, "{api}");
        for expected in [
            r#""sdk.example/v2/models""#,
            r#""sdk.example/v2/runtime""#,
            "client *runtime.Client",
            "Raw *http.Response",
            "func (a *DefaultAPI) Send(ctx context.Context, body []models.Client) (*SendResponse, error) {",
            "Status200 map[string]models.Response",
            "var payload map[string]models.Response",
            "resp.Status200 = payload",
            "func (d *SendBadRequest) Body() (*models.Context, error) {",
            "var value models.Context",
        ] {
            assert!(
                api.lines().any(|line| line.trim() == expected),
                "{expected}\n{api}"
            );
        }
    }

    #[test]
    fn operation_parameters_keep_wire_keys_and_avoid_request_bindings() {
        let source = r#"openapi: 3.1.0
info: {title: Parameters, version: '1'}
paths:
  /lookup/{2fa}:
    post:
      operationId: lookup
      parameters:
        - {in: path, name: 2fa, required: true, schema: {type: string}}
        - {in: query, name: arg2fa, schema: {type: string}}
        - {in: query, name: query, schema: {type: string}}
        - {in: query, name: url, schema: {type: string}}
        - {in: query, name: type, schema: {type: string}}
        - {in: query, name: body, schema: {type: string}}
        - {in: header, name: req, schema: {type: string}}
      requestBody:
        content: {application/json: {schema: {type: string}}}
      responses: {'204': {description: OK}}
"#;
        let ir =
            crate::ir::lower::lower(crate::parser::parse_content_yaml(source).unwrap()).unwrap();
        let files =
            generate_api_files(&ir, "example.com/sdk", "", &RequestInputPlan::empty()).unwrap();
        let api = &files[0].content;
        for expected in [
            r#"path = strings.Replace(path, "{2fa}", arg2fa, 1)"#,
            r#"query.Set("arg2fa", *arg2fa2)"#,
            r#"query.Set("query", *query2)"#,
            r#"query.Set("url", *url_)"#,
            r#"query.Set("type", *type_)"#,
            r#"query.Set("body", *body)"#,
            r#"req.Header.Set("req", *req2)"#,
            "buf, err := json.Marshal(body2)",
        ] {
            assert!(
                api.lines().any(|line| line.trim() == expected),
                "{expected}\n{api}"
            );
        }
    }
}
