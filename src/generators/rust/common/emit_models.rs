//! Sigil-stitch emit for IR schemas (Rust models).
//!
//! Each supported `IrSchemaKind` maps to one `models/<name>.rs` file.
//!
//! Coverage:
//! - `Object` — struct with serde derives and `#[serde(rename)]` tags.
//! - `Enum` — Rust enum with serde rename per variant.
//! - `Alias` — `pub type X = Y;`
//! - `Union` — typed untagged enum with structural member selection, or raw JSON.
//! - `Intersection` — flattened members, or one record for overlapping nullable keys.
//! - `TaggedUnion` — serde-tagged enum (internal/adjacent/external).

use std::collections::HashSet;

use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::request_inputs::{
    RequestInputField, RequestInputFieldKind, RequestInputModel, RequestInputPlan,
};
use crate::generators::{ArtifactKind, GeneratorError};
use crate::ir::types::{
    IrEnum, IrEnumValueType, IrObject, IrPrimitive, IrSchema, IrSchemaKind, IrSpec, IrTaggedUnion,
    IrTypeExpr, TaggingStyle,
};
use heck::{ToPascalCase, ToSnakeCase};
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::{CodeBlock, CodeLang, sigil_quote};
use sigil_stitch::spec::annotation_spec::AnnotationSpec;
use sigil_stitch::spec::enum_variant_spec::EnumVariantSpec;
use sigil_stitch::spec::field_spec::FieldSpec;
use sigil_stitch::spec::file_spec::{FileSpec, FileSpecBuilder};
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::import_spec::ImportSpec;
use sigil_stitch::spec::modifiers::{DeclarationContext, TypeKind, Visibility};
use sigil_stitch::spec::type_spec::{TypeSpec, TypeSpecBuilder};
use sigil_stitch::type_name::TypeName;

use super::config::{ExtraDeriveConfig, RustGeneratorConfig, RustMapType};
use super::field_names::FieldNames;
use super::model_serde::{self, SerdeSupportUsage};
use super::record_shape::{
    PropertyKind, property_kind, references_nullable_alias, shared_nullable_record,
};
use super::tagged_wire::TaggedWirePlans;

/// Select the model files without changing how fields represent nullability.
pub(crate) enum ModelScope<'a> {
    /// Emit all schemas, including standalone types required by codecs.
    All {
        messagepack: Option<&'a crate::generators::messagepack::Plan<'a>>,
        channels: &'a [crate::generators::websocket::Channel<'a>],
        transport_uses_json: bool,
    },
    /// Emit only the models selected by the MessagePack schema plan (no `IrSpec` clone).
    Selected(&'a crate::generators::messagepack::Plan<'a>),
}

/// Generate every model file from the IR.
pub fn generate_model_files(
    ir: &IrSpec,
    header: &str,
    config: &RustGeneratorConfig,
    request_inputs: &RequestInputPlan,
) -> Result<Vec<FileInfo>, GeneratorError> {
    generate_model_files_with_messagepack(
        ir,
        header,
        config,
        request_inputs,
        ModelScope::All {
            messagepack: None,
            channels: &[],
            transport_uses_json: false,
        },
    )
    .map(|models| models.files)
}

pub(super) struct GeneratedModels {
    pub(super) files: Vec<FileInfo>,
    pub(super) serde: SerdeSupportUsage,
}

pub(super) fn generate_model_files_with_messagepack(
    ir: &IrSpec,
    header: &str,
    config: &RustGeneratorConfig,
    request_inputs: &RequestInputPlan,
    scope: ModelScope<'_>,
) -> Result<GeneratedModels, GeneratorError> {
    let mut files = Vec::new();
    let mut mod_entries = Vec::new();

    let (messagepack, selected_only, channels, transport_uses_json) = match scope {
        ModelScope::All {
            messagepack,
            channels,
            transport_uses_json,
        } => (messagepack, false, channels, transport_uses_json),
        ModelScope::Selected(plan) => (Some(plan), true, &[][..], false),
    };
    let utoipa_enabled = config.utoipa.as_ref().is_some_and(|u| u.enabled);
    let wire_plans = TaggedWirePlans::build(ir, config.tagged_union_strategy.into());
    let mut serde_usage = SerdeSupportUsage {
        // The standalone binary reader and writer use the same wrappers as JSON.
        nullable: messagepack.is_some(),
        ..Default::default()
    };
    if !selected_only && transport_uses_json {
        for op in &ir.operations {
            serde_usage.note_operation(op);
        }
    }

    // Schemas inlined into Internal/Adjacent tagged unions can be skipped as standalone files,
    // BUT only if no other schema references them by name (e.g. External/Untagged tuple variants).
    // When utoipa is enabled, all variant types must exist as standalone modules for PartialSchema.
    let inlined_schemas: HashSet<&str> = if utoipa_enabled {
        HashSet::new()
    } else {
        let inlined_candidates: HashSet<&str> = ir
            .schemas
            .values()
            .filter(|s| {
                !selected_only
                    || messagepack.is_some_and(|plan| plan.uses_schema(&s.name, utoipa_enabled))
            })
            .filter_map(|s| match &s.kind {
                IrSchemaKind::TaggedUnion(tu)
                    if matches!(
                        tu.tagging,
                        TaggingStyle::Internal | TaggingStyle::Adjacent { .. }
                    ) && wire_plans.get(&s.name).is_none() =>
                {
                    Some(tu.variants.iter().filter_map(|v| {
                        if let IrTypeExpr::Named(name) = &v.content_type
                            && ir
                                .schemas
                                .get(name)
                                .is_some_and(|s| matches!(s.kind, IrSchemaKind::Object(_)))
                        {
                            return Some(name.as_str());
                        }
                        None
                    }))
                }
                _ => None,
            })
            .flatten()
            .collect();

        let referenced_by_name: HashSet<&str> = ir
            .schemas
            .values()
            .filter(|s| {
                !selected_only
                    || messagepack.is_some_and(|plan| plan.uses_schema(&s.name, utoipa_enabled))
            })
            .flat_map(|s| collect_named_type_refs(s, &wire_plans))
            // Channel method signatures name the component even when its only
            // schema use is an inlined tagged-union case.
            .chain(
                channels
                    .iter()
                    .flat_map(|c| c.sends.into_iter().chain(c.receives)),
            )
            .collect();

        inlined_candidates
            .difference(&referenced_by_name)
            .copied()
            .collect()
    };

    for (_name, schema) in &ir.schemas {
        if selected_only
            && !messagepack
                .is_some_and(|plan| plan.uses_schema(schema.name.as_str(), utoipa_enabled))
        {
            continue;
        }
        let in_messagepack =
            messagepack.is_some_and(|plan| plan.shapes().contains_key(schema.name.as_str()));
        if !in_messagepack && inlined_schemas.contains(schema.name.as_str()) {
            continue;
        }
        let Some(file_spec) = emit_model_file(schema, config, ir, &wire_plans, &mut serde_usage)
            .map_err(|source| {
                GeneratorError::emission(ArtifactKind::Model, &schema.name, source)
            })?
        else {
            continue;
        };
        let mut stem = schema.name.to_snake_case();
        if stem == "mod" || !Rust::new().is_usable_field_name(&stem) {
            // `mod.rs` belongs to the barrel. `crate`, `self` and `super`
            // cannot be raw identifiers even when escaped by the renderer.
            stem.push('_');
        }
        let filename = format!("{stem}.rs");
        mod_entries.push(stem);

        let rendered = file_spec.render(100).map_err(|source| {
            GeneratorError::emission(ArtifactKind::Model, &schema.name, source)
        })?;

        let mut content = String::with_capacity(header.len() + rendered.len());
        content.push_str(header);
        content.push_str(&rendered);
        files.push(FileInfo::model(filename, content));
    }

    for model in request_inputs.models() {
        for field in &model.fields {
            if matches!(field.kind, RequestInputFieldKind::SchemaValue) {
                serde_usage.note_type(&field.type_expr);
            }
        }
        let stem = model.name.to_snake_case();
        let file = request_input_model_file(model, header, &stem, config.map_type, ir)
            .map_err(|source| GeneratorError::emission(ArtifactKind::Model, &model.name, source))?;
        mod_entries.push(stem);
        files.push(file);
    }

    // mod.rs that re-exports all model modules
    let mut mod_content = String::from(header);
    if let Some(runtime_file) = serde_usage.build_file(header, transport_uses_json, config.map_type)
    {
        files.push(runtime_file);
    }
    if !mod_entries.is_empty() {
        let exports = sigil_quote!(RustLang {
            $for(entry in &mod_entries) {
                mod $N(entry);
                pub use $N(entry)::*;
            }
        })
        .and_then(|block| block.render_standalone(&Rust::new(), 100))
        .map_err(|source| GeneratorError::emission(ArtifactKind::Model, "models/mod.rs", source))?;
        mod_content.push_str(&exports);
    }
    files.push(FileInfo::model("mod.rs".to_string(), mod_content));

    Ok(GeneratedModels {
        files,
        serde: serde_usage,
    })
}

fn request_input_model_file(
    model: &RequestInputModel,
    header: &str,
    stem: &str,
    map_type: RustMapType,
    ir: &IrSpec,
) -> Result<FileInfo, SigilStitchError> {
    let mut declaration = TypeSpec::builder(&model.name.to_pascal_case(), TypeKind::Struct)
        .visibility(Visibility::Public)
        .annotate(AnnotationSpec::new("derive").args(["Debug", "Clone"]));
    let mut names = FieldNames::default();
    for field in &model.fields {
        let field_name = names.allocate(&field.wire_name);
        declaration = declaration.add_field(
            FieldSpec::builder(&field_name, request_input_rust_type(field, map_type, ir))
                .visibility(Visibility::Public)
                .build()?,
        );
    }

    let filename = format!("{stem}.rs");
    let rendered = FileSpec::builder(&filename)
        .add_type(declaration.build()?)
        .build()?
        .render(100)?;
    let mut content = String::with_capacity(header.len() + rendered.len());
    content.push_str(header);
    content.push_str(&rendered);
    Ok(FileInfo::model(filename, content))
}

fn request_input_rust_type(
    field: &RequestInputField,
    map_type: RustMapType,
    ir: &IrSpec,
) -> TypeName {
    let ty = match field.kind {
        RequestInputFieldKind::UploadFile { .. } => {
            TypeName::importable("crate::runtime", "UploadFile")
        }
        RequestInputFieldKind::SchemaValue => map_type.model_type(&field.type_expr, ir),
    };
    if field.required {
        ty
    } else {
        TypeName::optional(ty)
    }
}

fn emit_model_file(
    schema: &IrSchema,
    config: &RustGeneratorConfig,
    ir: &IrSpec,
    wire_plans: &TaggedWirePlans<'_>,
    serde_usage: &mut SerdeSupportUsage,
) -> Result<Option<FileSpec>, SigilStitchError> {
    let extra = config.extra_derives.as_ref();
    let utoipa_enabled = config.utoipa.as_ref().is_some_and(|u| u.enabled);
    let serde_ctx = model_serde::ModelSerdeContext {
        config,
        ir,
        wire_plans,
    };
    let per_type_cfg = extra
        .and_then(|e| e.per_type.as_ref())
        .and_then(|m| m.get(&schema.name));
    Ok(match &schema.kind {
        IrSchemaKind::Object(obj) => {
            serde_usage.note_record(obj);
            let derives = merge_utoipa(
                per_type_cfg.or_else(|| extra.and_then(|e| e.structs.as_ref())),
                utoipa_enabled,
            );
            if let Some(additional_expr) = &obj.additional_properties {
                return model_serde::emit_object_with_additional(
                    schema,
                    obj,
                    additional_expr,
                    derives.as_ref(),
                    &serde_ctx,
                )
                .map(Some);
            }
            return emit_object(schema, obj, derives.as_ref(), &serde_ctx, serde_usage).map(Some);
        }
        IrSchemaKind::Enum(en) => {
            let derives = merge_utoipa(
                per_type_cfg.or_else(|| extra.and_then(|e| e.enums.as_ref())),
                utoipa_enabled,
            );
            emit_enum(schema, en, derives.as_ref(), serde_usage)
        }
        IrSchemaKind::Alias(expr) => {
            emit_alias(schema, expr, config, ir).inspect(|_| serde_usage.note_type(expr))
        }
        IrSchemaKind::Union(u) => {
            // Both the typed matcher and the raw fallback consume JSON values.
            serde_usage.needs_serde_json = true;
            return super::union::emit_union(
                schema,
                u,
                per_type_cfg.or_else(|| extra.and_then(|e| e.unions.as_ref())),
                config,
                ir,
                wire_plans,
                serde_usage,
            )
            .map(Some);
        }
        IrSchemaKind::Intersection(i) => {
            let derives = merge_utoipa(
                per_type_cfg.or_else(|| extra.and_then(|e| e.structs.as_ref())),
                utoipa_enabled,
            );
            if let Some(record) = shared_nullable_record(i, ir) {
                serde_usage.note_record(&record);
                if let Some(additional_expr) = &record.additional_properties {
                    return model_serde::emit_object_with_additional(
                        schema,
                        &record,
                        additional_expr,
                        derives.as_ref(),
                        &serde_ctx,
                    )
                    .map(Some);
                }
                return emit_object(schema, &record, derives.as_ref(), &serde_ctx, serde_usage)
                    .map(Some);
            }
            for member in &i.members {
                serde_usage.note_type(member);
            }
            return model_serde::emit_intersection(
                schema,
                i,
                derives.as_ref(),
                &serde_ctx,
                serde_usage,
            )
            .map(Some);
        }
        IrSchemaKind::TaggedUnion(tu) => {
            let derives = per_type_cfg.or_else(|| extra.and_then(|e| e.unions.as_ref()));
            if let Some(plan) = wire_plans.get(&schema.name) {
                serde_usage.needs_serde_json = true;
                return super::tagged_wire::emit(
                    schema,
                    tu,
                    plan,
                    derives,
                    &serde_ctx,
                    serde_usage,
                )
                .map(Some);
            }
            match &tu.tagging {
                TaggingStyle::Internal => {
                    return model_serde::emit_tagged_union(
                        schema,
                        tu,
                        model_serde::TaggingForm::Internal,
                        derives,
                        &serde_ctx,
                        serde_usage,
                    );
                }
                TaggingStyle::Adjacent { content_field } => {
                    return model_serde::emit_tagged_union(
                        schema,
                        tu,
                        model_serde::TaggingForm::Adjacent { content_field },
                        derives,
                        &serde_ctx,
                        serde_usage,
                    );
                }
                TaggingStyle::External => {
                    for variant in &tu.variants {
                        serde_usage.note_type(&variant.content_type);
                    }
                    return emit_external_tagged_union(
                        schema,
                        tu,
                        derives,
                        utoipa_enabled,
                        config.map_type,
                        ir,
                    );
                }
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Derive attribute helper
// ---------------------------------------------------------------------------

fn derive_attr(base: &str, extra: Option<&ExtraDeriveConfig>) -> String {
    match extra {
        Some(cfg) if !cfg.derives.is_empty() => {
            let base_set: Vec<&str> = base.split(", ").collect();
            let unique_extra: Vec<&str> = cfg
                .derives
                .iter()
                .map(|s| s.as_str())
                .filter(|d| !base_set.contains(d))
                .collect();
            if unique_extra.is_empty() {
                format!("derive({base})")
            } else {
                format!("derive({base}, {})", unique_extra.join(", "))
            }
        }
        _ => format!("derive({base})"),
    }
}

fn merge_utoipa(
    base: Option<&ExtraDeriveConfig>,
    utoipa_enabled: bool,
) -> Option<ExtraDeriveConfig> {
    if !utoipa_enabled {
        return base.cloned();
    }
    let mut cfg = base.cloned().unwrap_or_default();
    if !cfg.derives.iter().any(|d| d.contains("utoipa")) {
        cfg.derives.push("utoipa::ToSchema".to_string());
    }
    Some(cfg)
}

// ---------------------------------------------------------------------------
// Object and inline variant fields
// ---------------------------------------------------------------------------

fn model_declaration(
    schema: &IrSchema,
    kind: TypeKind,
    extra: Option<&ExtraDeriveConfig>,
) -> TypeSpecBuilder {
    let base = ["Debug", "Clone", "Serialize", "Deserialize"];
    let derives = extra
        .into_iter()
        .flat_map(|config| &config.derives)
        .map(String::as_str)
        .filter(|name| !base.contains(name));
    let mut declaration = TypeSpec::builder(&schema.name.to_pascal_case(), kind)
        .visibility(Visibility::Public)
        .annotate(AnnotationSpec::new("derive").args(base).args(derives));
    if let Some(description) = &schema.description {
        for line in description.lines() {
            declaration = declaration.doc(line);
        }
    }
    declaration
}

fn serde_rename(wire: &str) -> Result<CodeBlock, SigilStitchError> {
    Ok(sigil_quote!(RustLang { #[serde(rename = $S(wire))] })?.__sigil_trim_trailing_newline())
}

pub(super) fn nullable_type(inner: TypeName) -> TypeName {
    crate::generators::type_application(
        TypeName::qualified("crate::runtime", "Nullable"),
        vec![inner],
    )
}

pub(super) fn optional_nullable_type(inner: TypeName) -> TypeName {
    crate::generators::type_application(
        TypeName::qualified("crate::runtime", "OptionalNullable"),
        vec![inner],
    )
}

impl RustMapType {
    pub(super) fn property_type(
        self,
        kind: PropertyKind,
        base: &IrTypeExpr,
        ir: &IrSpec,
    ) -> TypeName {
        let ty = self.model_type(base, ir);
        match kind {
            PropertyKind::Required => ty,
            PropertyKind::RequiredNullable => nullable_type(ty),
            PropertyKind::Optional => TypeName::optional(ty),
            PropertyKind::OptionalNullable => optional_nullable_type(ty),
        }
    }
}

fn object_fields(
    obj: &IrObject,
    utoipa: bool,
    ir: &IrSpec,
    map_type: RustMapType,
    usage: &mut SerdeSupportUsage,
) -> Result<Vec<FieldSpec>, SigilStitchError> {
    let mut names = FieldNames::for_record(false);
    let mut fields = Vec::with_capacity(obj.properties.len());
    for (wire, prop) in &obj.properties {
        let name = names.allocate(wire);
        let (kind, base) = property_kind(prop, ir);
        let mut field = FieldSpec::builder(&name, map_type.property_type(kind, base, ir))
            .visibility(Visibility::Public);
        if let Some(description) = &prop.description {
            for line in description.lines() {
                field = field.doc(line);
            }
        }
        if Rust::new().escape_field_name(&name) != *wire {
            field = field.annotation(serde_rename(wire)?);
        }
        // Serde's missing-field deserializer accepts deserialize_option; a
        // required key must instead be checked before decoding the value.
        let serde = match kind {
            PropertyKind::Required if !references_nullable_alias(base, ir) => None,
            PropertyKind::Required | PropertyKind::RequiredNullable => Some(sigil_quote!(Rust {
                #[serde(deserialize_with = "Deserialize::deserialize")]
            })?),
            PropertyKind::Optional => {
                usage.deserialize_optional = true;
                Some(sigil_quote!(Rust {
                    #[serde(skip_serializing_if = "Option::is_none", default, deserialize_with = "crate::runtime::deserialize_optional")]
                })?)
            }
            PropertyKind::OptionalNullable => Some(sigil_quote!(Rust {
                #[serde(skip_serializing_if = "crate::runtime::OptionalNullable::is_missing", default)]
            })?),
        };
        if let Some(attr) = serde {
            field = field.annotation(attr.__sigil_trim_trailing_newline());
        }
        if utoipa {
            let schema = AnnotationSpec::new("schema");
            field = match kind {
                PropertyKind::Required => field,
                PropertyKind::RequiredNullable => {
                    field.annotate(schema.args(["inline", "required = true"]))
                }
                PropertyKind::Optional => field.annotate(schema.arg("nullable = false")),
                PropertyKind::OptionalNullable => {
                    field.annotate(schema.args(["inline", "required = false"]))
                }
            };
        }
        fields.push(field.build()?);
    }
    Ok(fields)
}

fn model_file(schema: &IrSchema, declaration: TypeSpec) -> FileSpecBuilder {
    FileSpec::builder(&format!("{}.rs", schema.name.to_snake_case()))
        .add_import(ImportSpec::named("serde", "Deserialize"))
        .add_import(ImportSpec::named("serde", "Serialize"))
        .add_type(declaration)
}

fn emit_object(
    schema: &IrSchema,
    obj: &IrObject,
    extra: Option<&ExtraDeriveConfig>,
    ctx: &model_serde::ModelSerdeContext<'_>,
    usage: &mut SerdeSupportUsage,
) -> Result<FileSpec, SigilStitchError> {
    let utoipa = extra.is_some_and(|cfg| {
        cfg.derives
            .iter()
            .any(|path| path.trim_start_matches("::") == "utoipa::ToSchema")
    });
    let fields = object_fields(obj, utoipa, ctx.ir, ctx.config.map_type, usage)?;
    let mut declaration = model_declaration(schema, TypeKind::Struct, extra);
    for field in fields {
        declaration = declaration.add_field(field);
    }
    model_file(schema, declaration.build()?).build()
}

// ---------------------------------------------------------------------------
// Enum
// ---------------------------------------------------------------------------

fn emit_enum(
    schema: &IrSchema,
    en: &IrEnum,
    extra: Option<&ExtraDeriveConfig>,
    serde_usage: &mut SerdeSupportUsage,
) -> Option<FileSpec> {
    let name = schema.name.to_pascal_case();

    match en.value_type {
        IrEnumValueType::Mixed | IrEnumValueType::Number => {
            serde_usage.needs_serde_json = true;
            return emit_type_alias_file(schema, "serde_json::Value");
        }
        IrEnumValueType::Integer => {
            return emit_integer_enum(schema, en, extra);
        }
        IrEnumValueType::String => {}
    }

    let stem = schema.name.to_snake_case();
    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));
    fsb = fsb.add_import(ImportSpec::named("serde", "Deserialize"));
    fsb = fsb.add_import(ImportSpec::named("serde", "Serialize"));

    let values = en
        .values
        .iter()
        .map(|v| v.value.as_str())
        .collect::<Option<Vec<_>>>()?;
    let variants = string_enum_variants(&values);

    let body = sigil_quote!(RustLang {
        $if(schema.description.is_some()) {
            $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
        }
        $attr(derive_attr("Debug, Clone, PartialEq, Eq, Serialize, Deserialize", extra))
        pub enum $N(name.as_str()) {
            $for((variant, wire) in variants.iter()) {
                #[serde(rename = $S(*wire))]
                $N(variant.as_str()),
            }
        }
    })
    .ok()?;

    fsb = fsb.add_code(body);

    // Display impl via sigil_quote!
    if let Some(display_block) = build_string_enum_display(&name, &variants) {
        fsb = fsb.add_code(display_block);
    }

    fsb.build().ok()
}

fn emit_integer_enum(
    schema: &IrSchema,
    en: &IrEnum,
    extra: Option<&ExtraDeriveConfig>,
) -> Option<FileSpec> {
    let name = schema.name.to_pascal_case();
    let stem = schema.name.to_snake_case();

    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));
    fsb = fsb.add_import(ImportSpec::named("serde_repr", "Deserialize_repr"));
    fsb = fsb.add_import(ImportSpec::named("serde_repr", "Serialize_repr"));

    let int_variants: Vec<(String, i64)> = en
        .values
        .iter()
        .map(|v| {
            let n = v.value.as_i64()?;
            Some((integer_enum_variant(n), n))
        })
        .collect::<Option<Vec<_>>>()?;

    let body = sigil_quote!(RustLang {
        $if(schema.description.is_some()) {
            $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
        }
        $attr(derive_attr("Debug, Clone, Copy, PartialEq, Eq, Serialize_repr, Deserialize_repr", extra))
        #[repr(i64)]
        pub enum $N(name.as_str()) {
            $for((variant_name, n) in int_variants.iter()) {
                $N(variant_name.as_str()) = $L(n.to_string()),
            }
        }
    })
    .ok()?;

    fsb = fsb.add_code(body);

    // Display impl via sigil_quote!
    if let Some(display_block) = build_integer_enum_display(&name) {
        fsb = fsb.add_code(display_block);
    }

    fsb.build().ok()
}

// ---------------------------------------------------------------------------
// Alias -> pub type
// ---------------------------------------------------------------------------

fn alias_derives(schema: &IrSchema, config: &RustGeneratorConfig) -> Option<ExtraDeriveConfig> {
    let extra = config.extra_derives.as_ref();
    let utoipa_enabled = config.utoipa.as_ref().is_some_and(|u| u.enabled);
    let per_type_cfg = extra
        .and_then(|e| e.per_type.as_ref())
        .and_then(|m| m.get(&schema.name));
    merge_utoipa(
        per_type_cfg.or_else(|| extra.and_then(|e| e.structs.as_ref())),
        utoipa_enabled,
    )
}

fn has_alias_derives(schema: &IrSchema, config: &RustGeneratorConfig) -> bool {
    if config.utoipa.as_ref().is_some_and(|u| u.enabled) {
        return true;
    }
    let extra = config.extra_derives.as_ref();
    let base = extra
        .and_then(|e| e.per_type.as_ref())
        .and_then(|m| m.get(&schema.name))
        .or_else(|| extra.and_then(|e| e.structs.as_ref()));
    base.is_some_and(|cfg| !cfg.derives.is_empty())
}

fn emit_alias(
    schema: &IrSchema,
    expr: &IrTypeExpr,
    config: &RustGeneratorConfig,
    ir: &IrSpec,
) -> Option<FileSpec> {
    let representation = alias_representation(schema, expr, config);
    if representation == AliasRepresentation::Suppressed {
        return None;
    }

    let name = schema.name.to_pascal_case();
    let stem = schema.name.to_snake_case();
    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));
    let rhs_type = config.map_type.model_type(expr, ir);

    if representation == AliasRepresentation::Newtype {
        let derives = alias_derives(schema, config);
        fsb = fsb.add_import(ImportSpec::named("serde", "Deserialize"));
        fsb = fsb.add_import(ImportSpec::named("serde", "Serialize"));
        let block = sigil_quote!(Rust {
            $if(schema.description.is_some()) {
                $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
            }
            $attr(derive_attr("Debug, Clone, Serialize, Deserialize", derives.as_ref()))
            #[serde(transparent)]
            pub struct $N(name.as_str())(pub $T(rhs_type));
        })
        .ok()?;
        fsb = fsb.add_code(block);
    } else {
        let block = sigil_quote!(Rust {
            $if(schema.description.is_some()) {
                $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
            }
            pub type $N(name.as_str()) = $T(rhs_type);
        })
        .ok()?;
        fsb = fsb.add_code(block);
    }

    fsb.build().ok()
}

fn emit_type_alias_file(schema: &IrSchema, rhs_str: &str) -> Option<FileSpec> {
    let name = schema.name.to_pascal_case();
    let stem = schema.name.to_snake_case();

    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));

    let rhs_type = TypeName::raw(rhs_str);
    let block = sigil_quote!(RustLang {
        $if(schema.description.is_some()) {
            $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
        }
        pub type $N(name.as_str()) = $T(rhs_type);
    })
    .ok()?;
    fsb = fsb.add_code(block);

    fsb.build().ok()
}

// ---------------------------------------------------------------------------
// Model representations shared with MessagePack wire emitters
// ---------------------------------------------------------------------------

/// How `emit_alias` represents a schema alias in Rust.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AliasRepresentation {
    /// Trivial or self-shadowing alias omitted from `models`.
    Suppressed,
    /// `pub type Name = Inner;`
    TypeAlias,
    /// `#[serde(transparent)] pub struct Name(pub Inner);`
    Newtype,
}

pub(crate) fn alias_representation(
    schema: &IrSchema,
    expr: &IrTypeExpr,
    config: &RustGeneratorConfig,
) -> AliasRepresentation {
    if let IrTypeExpr::Named(n) = expr
        && n.to_pascal_case() == schema.name.to_pascal_case()
    {
        return AliasRepresentation::Suppressed;
    }
    if shadows_primitive(&schema.name, expr) {
        return AliasRepresentation::Suppressed;
    }
    if has_alias_derives(schema, config) {
        AliasRepresentation::Newtype
    } else {
        AliasRepresentation::TypeAlias
    }
}

/// Allocate the same valid, distinct Rust names in model and wire order.
pub(crate) fn string_enum_variants<'a>(values: &[&'a str]) -> Vec<(String, &'a str)> {
    let mut used = HashSet::new();
    values
        .iter()
        .enumerate()
        .map(|(index, &value)| {
            let variant = super::tagged_wire::tagged_variant_identifier(value, index, &mut used);
            (variant, value)
        })
        .collect()
}

/// The Rust variant for an integer enum value.
pub(crate) fn integer_enum_variant(value: i64) -> String {
    if value < 0 {
        format!("Neg{}", value.unsigned_abs())
    } else {
        format!("N{value}")
    }
}

/// The Rust variants of a natively emitted tagged union, in IR order.
pub(crate) fn tagged_union_variants(tu: &IrTaggedUnion) -> Vec<String> {
    let mut used = HashSet::new();
    tu.variants
        .iter()
        .enumerate()
        .map(|(index, variant)| {
            super::tagged_wire::tagged_variant_identifier(
                &variant.discriminator_value,
                index,
                &mut used,
            )
        })
        .collect()
}

/// Tagged unions emitted through the tagged wire adapter rather than as plain
/// serde-tagged enums, computed once per crate.
pub(crate) fn non_native_tagged_unions<'a>(
    ir: &'a IrSpec,
    config: &RustGeneratorConfig,
) -> HashSet<&'a str> {
    let wire_plans = TaggedWirePlans::build(ir, config.tagged_union_strategy.into());
    ir.schemas
        .keys()
        .filter(|name| wire_plans.get(name).is_some())
        .map(String::as_str)
        .collect()
}

/// Allocated Rust field names for a tagged union case's inlined properties,
/// matching `object_fields` by reserving the internal tag name first.
pub(crate) fn tagged_case_field_names(obj: &IrObject, tag_field: &str) -> Vec<String> {
    let mut names = FieldNames::for_record(obj.additional_properties.is_some());
    obj.properties
        .keys()
        .filter_map(|wire| {
            let name = names.allocate(wire);
            (wire != tag_field).then_some(name)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Union variant naming (the typed public API is independent of dispatch policy)
// ---------------------------------------------------------------------------

pub(super) fn union_variant_name(expr: &IrTypeExpr, index: usize) -> String {
    match expr.representation() {
        IrTypeExpr::Named(n) => n.to_pascal_case(),
        IrTypeExpr::Primitive(p) => primitive_variant_name(p),
        IrTypeExpr::Array(_) => format!("Array{index}"),
        IrTypeExpr::Map(_) => format!("Map{index}"),
        _ => format!("Variant{index}"),
    }
}

fn primitive_variant_name(p: &IrPrimitive) -> String {
    match p {
        IrPrimitive::String | IrPrimitive::StringWithFormat(_) => "String".to_string(),
        IrPrimitive::Integer | IrPrimitive::IntegerWithFormat(_) => "Integer".to_string(),
        IrPrimitive::Number | IrPrimitive::NumberWithFormat(_) => "Number".to_string(),
        IrPrimitive::Boolean => "Boolean".to_string(),
        IrPrimitive::Binary => "Binary".to_string(),
        IrPrimitive::Date => "Date".to_string(),
        IrPrimitive::DateTime => "DateTime".to_string(),
        IrPrimitive::Uuid => "Uuid".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Externally tagged union -> derived serde enum (already single-pass streaming)
// ---------------------------------------------------------------------------

fn emit_external_tagged_union(
    schema: &IrSchema,
    tu: &IrTaggedUnion,
    extra: Option<&ExtraDeriveConfig>,
    utoipa_enabled: bool,
    map_type: RustMapType,
    ir: &IrSpec,
) -> Result<Option<FileSpec>, SigilStitchError> {
    if tu.variants.is_empty() {
        return Ok(None);
    }

    let mut declaration = model_declaration(schema, TypeKind::Enum, extra);
    for (variant, variant_name) in tu.variants.iter().zip(tagged_union_variants(tu)) {
        let mut case = EnumVariantSpec::builder(&variant_name);
        if variant_name != variant.discriminator_value {
            case = case.annotation(serde_rename(&variant.discriminator_value)?);
        }
        case = case.positional_payload(map_type.model_type(&variant.content_type, ir));
        declaration = declaration.add_variant(case.build()?);
    }

    let mut fsb = model_file(schema, declaration.build()?);
    if utoipa_enabled {
        let variant_types: Vec<TypeName> = tu
            .variants
            .iter()
            .map(|v| map_type.model_type(&v.content_type, ir))
            .collect();
        let impl_block = build_utoipa_one_of_impl(&schema.name.to_pascal_case(), &variant_types)?;
        fsb = fsb.add_code(impl_block);
    }

    fsb.build().map(Some)
}

// ---------------------------------------------------------------------------
// Utoipa impl helpers
// ---------------------------------------------------------------------------

pub(super) fn build_utoipa_one_of_impl(
    name: &str,
    variant_types: &[TypeName],
) -> Result<CodeBlock, SigilStitchError> {
    let schema = FunSpec::builder("schema")
        .returns(vec![crate::generators::type_application(
            TypeName::qualified("utoipa::openapi", "RefOr"),
            vec![TypeName::qualified("utoipa::openapi::schema", "Schema")],
        )])
        .body(sigil_quote!(RustLang {
            utoipa::openapi::schema::Schema::OneOf(
                utoipa::openapi::schema::OneOfBuilder::new()
                    $for(variant in variant_types) {
                        .item(<$T(variant.clone()) as utoipa::PartialSchema>::schema())
                    }
                    .build()
            ).into()
        })?)
        .build()?
        .emit(&Rust::new(), DeclarationContext::Member)?;
    build_utoipa_schema_pair(name, schema, None)
}

pub(super) fn build_utoipa_schema_pair(
    name: &str,
    schema_method: CodeBlock,
    schemas_method: Option<CodeBlock>,
) -> Result<CodeBlock, SigilStitchError> {
    let schema_name = FunSpec::builder("name")
        // TypeArgument cannot represent lifetimes in sigil-stitch 0.7.5.
        .returns(vec![crate::generators::type_application(
            TypeName::qualified("std::borrow", "Cow"),
            vec![TypeName::raw("'static"), TypeName::primitive("str")],
        )])
        .body(sigil_quote!(RustLang { std::borrow::Cow::Borrowed($S(name)) })?)
        .build()?
        .emit(&Rust::new(), DeclarationContext::Member)?;
    // No trait-implementation spec exists; keep the methods structured and
    // quote only the surrounding implementation blocks.
    if let Some(schemas_method) = schemas_method {
        sigil_quote!(RustLang {
            impl utoipa::PartialSchema for $N(name) {
                $C(schema_method)
            }
            impl utoipa::ToSchema for $N(name) {
                $C(schema_name)
                $C(schemas_method)
            }
        })
    } else {
        sigil_quote!(RustLang {
            impl utoipa::PartialSchema for $N(name) {
                $C(schema_method)
            }
            impl utoipa::ToSchema for $N(name) {
                $C(schema_name)
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Display impl helpers
// ---------------------------------------------------------------------------

fn build_integer_enum_display(name: &str) -> Option<CodeBlock> {
    sigil_quote!(RustLang {
        impl std::fmt::Display for $N(name) {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}", *self as i64)
            }
        }
    })
    .ok()
}

// Preserve existing `write!` semantics for doubled braces. An unmatched brace
// would instead be parsed as a formatting directive or fail compilation.
fn needs_literal_display(value: &str) -> bool {
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        if matches!(byte, b'{' | b'}') && bytes.next() != Some(byte) {
            return true;
        }
    }
    false
}

fn build_string_enum_display(name: &str, variants: &[(String, &str)]) -> Option<CodeBlock> {
    sigil_quote!(RustLang {
        impl std::fmt::Display for $N(name) {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    $for((variant, wire_value) in variants.iter()) {
                        $if(needs_literal_display(wire_value)) {
                            $N(name)::$N(variant.as_str()) => f.write_str($S(*wire_value)),
                        } $else {
                            $N(name)::$N(variant.as_str()) => write!(f, $S(*wire_value)),
                        }
                    }
                }
            }
        }
    })
    .ok()
}

// ---------------------------------------------------------------------------
// Doc comment helpers
// ---------------------------------------------------------------------------

/// Build a doc-comment string for use with $L interpolation.
fn doc_comment_block(doc: &str) -> String {
    let mut out = String::new();
    for line in doc.lines() {
        if line.is_empty() {
            out.push_str("///\n");
        } else {
            out.push_str(&format!("/// {line}\n"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Schema resolution helper
// ---------------------------------------------------------------------------

pub(super) fn resolve_object<'a>(expr: &IrTypeExpr, ir: &'a IrSpec) -> Option<&'a IrObject> {
    if let IrTypeExpr::Named(name) = expr
        && let Some(schema) = ir.schemas.get(name)
        && let IrSchemaKind::Object(obj) = &schema.kind
    {
        return Some(obj);
    }
    None
}

// ---------------------------------------------------------------------------
// Type mapping helpers
// ---------------------------------------------------------------------------

fn shadows_primitive(name: &str, expr: &IrTypeExpr) -> bool {
    // Qualified names and generic applications cannot collide with a bare identifier.
    let atom = match expr.representation() {
        IrTypeExpr::Primitive(p) => rust_primitive(p),
        IrTypeExpr::StringLiteral(_) | IrTypeExpr::StringEnum(_) => "String",
        IrTypeExpr::Named(_)
        | IrTypeExpr::ScalarEnum { .. }
        | IrTypeExpr::Array(_)
        | IrTypeExpr::Map(_)
        | IrTypeExpr::Nullable(_)
        | IrTypeExpr::Union(_)
        | IrTypeExpr::Any => return false,
    };
    name.to_pascal_case() == atom
}

/// Unqualified type spelling for callers using the default Rust configuration.
pub fn rust_type_str(expr: &IrTypeExpr) -> String {
    RustMapType::default().type_str(expr, None)
}

/// Primitive aliases named after their own representation have no model file.
pub(super) fn omitted_primitive_alias(ir: &IrSpec, name: &str) -> bool {
    ir.schemas.get(name).is_some_and(|schema| {
        matches!(&schema.kind, IrSchemaKind::Alias(inner) if shadows_primitive(name, inner))
    })
}

/// Map an IR type to a Rust type string, qualified for use from API modules.
/// Named references to suppressed primitive aliases are resolved to the primitive type.
pub fn rust_type_str_qualified(expr: &IrTypeExpr, ir: &IrSpec) -> String {
    RustMapType::default().rust_type_str_qualified(expr, ir)
}

impl RustMapType {
    fn path(self) -> (&'static str, &'static str) {
        match self {
            Self::HashMap => ("std::collections", "HashMap"),
            Self::IndexMap => ("indexmap", "IndexMap"),
            Self::BTreeMap => ("std::collections", "BTreeMap"),
        }
    }

    pub(super) fn constructor(self) -> TypeName {
        let (module, name) = self.path();
        TypeName::qualified(module, name)
    }

    pub(super) fn dictionary(self, value: TypeName) -> TypeName {
        crate::generators::type_application(
            self.constructor(),
            vec![TypeName::primitive("String"), value],
        )
    }

    pub(super) fn rust_type_str_qualified(self, expr: &IrTypeExpr, ir: &IrSpec) -> String {
        self.type_str(expr, Some(ir))
    }

    fn type_str(self, expr: &IrTypeExpr, ir: Option<&IrSpec>) -> String {
        match expr.representation() {
            IrTypeExpr::Named(name) => {
                let Some(ir) = ir else {
                    return name.to_pascal_case();
                };
                if omitted_primitive_alias(ir, name) {
                    return name.to_pascal_case();
                }
                format!("crate::models::{}", name.to_pascal_case())
            }
            IrTypeExpr::Primitive(p) => rust_primitive(p).to_string(),
            IrTypeExpr::Array(inner) => format!("Vec<{}>", self.type_str(inner, ir)),
            IrTypeExpr::Map(inner) => {
                let (module, name) = self.path();
                format!("{module}::{name}<String, {}>", self.type_str(inner, ir))
            }
            IrTypeExpr::Nullable(inner) => {
                format!("crate::runtime::Nullable<{}>", self.type_str(inner, ir))
            }
            IrTypeExpr::StringLiteral(_) | IrTypeExpr::StringEnum(_) => "String".to_string(),
            IrTypeExpr::Union(_) | IrTypeExpr::Any => "serde_json::Value".to_string(),
            IrTypeExpr::ScalarEnum { .. } => unreachable!("representation unwraps scalar enums"),
        }
    }

    pub(super) fn model_type(self, expr: &IrTypeExpr, ir: &IrSpec) -> TypeName {
        self.rust_type_name_in(expr, "super", ir)
    }

    pub(super) fn qualified_type(self, expr: &IrTypeExpr, ir: &IrSpec) -> TypeName {
        self.rust_type_name_in(expr, "crate::models", ir)
    }

    fn rust_type_name_in(self, expr: &IrTypeExpr, model_module: &str, ir: &IrSpec) -> TypeName {
        use crate::generators::type_application;

        match expr.representation() {
            IrTypeExpr::Named(name) if omitted_primitive_alias(ir, name) => {
                TypeName::primitive(&name.to_pascal_case())
            }
            IrTypeExpr::Named(name) => TypeName::qualified(model_module, &name.to_pascal_case()),
            IrTypeExpr::Array(inner) => type_application(
                TypeName::primitive("Vec"),
                vec![self.rust_type_name_in(inner, model_module, ir)],
            ),
            IrTypeExpr::Map(inner) => {
                self.dictionary(self.rust_type_name_in(inner, model_module, ir))
            }
            IrTypeExpr::Nullable(inner) => {
                nullable_type(self.rust_type_name_in(inner, model_module, ir))
            }
            IrTypeExpr::Primitive(IrPrimitive::Binary) => {
                type_application(TypeName::primitive("Vec"), vec![TypeName::primitive("u8")])
            }
            IrTypeExpr::Primitive(primitive) => TypeName::primitive(rust_primitive(primitive)),
            IrTypeExpr::StringLiteral(_) | IrTypeExpr::StringEnum(_) => {
                TypeName::primitive("String")
            }
            IrTypeExpr::Union(_) | IrTypeExpr::Any => TypeName::qualified("serde_json", "Value"),
            IrTypeExpr::ScalarEnum { .. } => unreachable!("representation unwraps scalar enums"),
        }
    }
}

fn rust_primitive(p: &IrPrimitive) -> &'static str {
    match p {
        IrPrimitive::String
        | IrPrimitive::Date
        | IrPrimitive::DateTime
        | IrPrimitive::Uuid
        | IrPrimitive::StringWithFormat(_) => "String",
        IrPrimitive::Binary => "Vec<u8>",
        IrPrimitive::Integer => "i64",
        IrPrimitive::IntegerWithFormat(format) => match format.as_str() {
            "int32" => "i32",
            "int64" => "i64",
            "uint32" => "u32",
            "uint64" => "u64",
            _ => "i64",
        },
        IrPrimitive::Number => "f64",
        IrPrimitive::NumberWithFormat(format) => match format.as_str() {
            "float" => "f32",
            _ => "f64",
        },
        IrPrimitive::Boolean => "bool",
    }
}

/// Collect schema names referenced by `IrTypeExpr::Named` in positions that require
/// a standalone struct to exist (object fields, tuple variants, union members, etc.).
fn collect_named_type_refs<'a>(
    schema: &'a IrSchema,
    wire_plans: &TaggedWirePlans<'_>,
) -> Vec<&'a str> {
    let mut refs = Vec::new();
    match &schema.kind {
        IrSchemaKind::Object(obj) => {
            for prop in obj.properties.values() {
                collect_named_from_expr(&prop.type_expr, &mut refs);
            }
            if let Some(ap) = &obj.additional_properties {
                collect_named_from_expr(ap, &mut refs);
            }
        }
        IrSchemaKind::TaggedUnion(tu) => {
            let requires_payload_models = matches!(tu.tagging, TaggingStyle::External)
                || wire_plans.get(&schema.name).is_some();
            if requires_payload_models {
                for v in &tu.variants {
                    collect_named_from_expr(&v.content_type, &mut refs);
                }
            }
        }
        IrSchemaKind::Union(u) => {
            for member in &u.members {
                collect_named_from_expr(member, &mut refs);
            }
        }
        IrSchemaKind::Alias(expr) => {
            collect_named_from_expr(expr, &mut refs);
        }
        IrSchemaKind::Intersection(inter) => {
            for member in &inter.members {
                collect_named_from_expr(member, &mut refs);
            }
        }
        IrSchemaKind::Enum(_) => {}
    }
    refs
}

fn collect_named_from_expr<'a>(expr: &'a IrTypeExpr, refs: &mut Vec<&'a str>) {
    match expr.representation() {
        IrTypeExpr::Named(name) => refs.push(name.as_str()),
        IrTypeExpr::Array(inner) | IrTypeExpr::Map(inner) | IrTypeExpr::Nullable(inner) => {
            collect_named_from_expr(inner, refs);
        }
        IrTypeExpr::Union(members) => {
            for m in members {
                collect_named_from_expr(m, refs);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generators::multipart::MultipartValueEncoding;
    use sigil_stitch::assert_rendered;

    #[test]
    fn required_nullable_keyword_keeps_both_attributes_on_struct_fields() {
        let spec = crate::parser::parse_content_yaml_v31(
            r#"openapi: 3.1.0
info: {title: Fields, version: '1'}
paths: {}
components:
  schemas:
    Item:
      type: object
      required: [box, self, self_]
      properties:
        box: {type: [string, 'null']}
        self: {type: string}
        self_: {type: string}
"#,
        )
        .unwrap();
        let ir = crate::ir::lower::v31::lower_v31(&spec).unwrap();
        let IrSchemaKind::Object(obj) = &ir.schemas["Item"].kind else {
            panic!("expected an object")
        };
        let fields = object_fields(
            obj,
            false,
            &ir,
            RustMapType::default(),
            &mut SerdeSupportUsage::default(),
        )
        .unwrap();
        let mut declaration = TypeSpec::builder("Item", TypeKind::Struct);
        for field in fields {
            declaration = declaration.add_field(field);
        }
        assert_rendered!(
            Rust::new(),
            width = 100,
            declaration
                .build()
                .unwrap()
                .emit(&Rust::new())
                .unwrap()
                .pop()
                .unwrap(),
            r#"struct Item {
    #[serde(rename = "box")]
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#box: crate::runtime::Nullable<String>,
    #[serde(rename = "self")]
    pub self_: String,
    #[serde(rename = "self_")]
    pub self_2: String,
}
"#
        );
    }

    #[test]
    fn multipart_input_preserves_nullable_and_qualified_field_types() {
        let field = |wire_name: &str, type_expr, required, kind| RequestInputField {
            wire_name: wire_name.into(),
            type_expr,
            required,
            content_type: "application/octet-stream".into(),
            value_encoding: MultipartValueEncoding::Text,
            kind,
        };
        let nullable = |ty| IrTypeExpr::Nullable(Box::new(ty));
        let upload = RequestInputFieldKind::UploadFile {
            default_filename: "file".into(),
        };
        let binary = IrTypeExpr::Primitive(IrPrimitive::Binary);
        let model = RequestInputModel {
            name: "MultipartInput".into(),
            operation_id: "upload".into(),
            media_type: "multipart/form-data".into(),
            body_required: true,
            fields: vec![
                field("file", binary.clone(), true, upload.clone()),
                field("extraFile", binary, false, upload),
                field(
                    "type",
                    nullable(IrTypeExpr::Map(Box::new(IrTypeExpr::Named("Item".into())))),
                    false,
                    RequestInputFieldKind::SchemaValue,
                ),
                field(
                    "requiredNote",
                    nullable(IrTypeExpr::Primitive(IrPrimitive::String)),
                    true,
                    RequestInputFieldKind::SchemaValue,
                ),
            ],
        };
        let ir = crate::ir::lower::lower(
            crate::parser::parse_content_yaml(
                "openapi: 3.1.0\ninfo: {title: Upload, version: '1'}\npaths: {}",
            )
            .unwrap(),
        )
        .unwrap();
        let file = request_input_model_file(
            &model,
            "// Tests\n\n",
            "multipart_input",
            RustMapType::default(),
            &ir,
        )
        .unwrap();
        assert_eq!(file.filename, "multipart_input.rs");
        assert_eq!(
            file.content,
            r#"// Tests

use crate::runtime::UploadFile;

#[derive(Debug, Clone)]
pub struct MultipartInput {
    pub file: UploadFile,
    pub extra_file: Option<UploadFile>,
    pub r#type: Option<crate::runtime::Nullable<std::collections::HashMap<String, super::Item>>>,
    pub required_note: crate::runtime::Nullable<String>,
}
"#
        );
    }
}
