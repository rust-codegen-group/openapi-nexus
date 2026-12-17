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
    IrEnum, IrEnumValueType, IrIntersection, IrObject, IrPrimitive, IrSchema, IrSchemaKind, IrSpec,
    IrTaggedUnion, IrTypeExpr, TaggingStyle,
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

use super::config::{ExtraDeriveConfig, RustGeneratorConfig};
use super::field_names::FieldNames;
use super::record_shape::{references_nullable_alias, shared_nullable_record};
use super::tagged_wire::TaggedWirePlans;

/// Generate every model file from the IR.
pub fn generate_model_files(
    ir: &IrSpec,
    header: &str,
    config: &RustGeneratorConfig,
    request_inputs: &RequestInputPlan,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let mut files = Vec::new();
    let mut mod_entries = Vec::new();

    let utoipa_enabled = config.utoipa.as_ref().is_some_and(|u| u.enabled);
    let wire_plans = TaggedWirePlans::build(ir, config.tagged_union_strategy.into());

    // Schemas inlined into Internal/Adjacent tagged unions can be skipped as standalone files,
    // BUT only if no other schema references them by name (e.g. External/Untagged tuple variants).
    // When utoipa is enabled, all variant types must exist as standalone modules for PartialSchema.
    let inlined_schemas: HashSet<&str> = if utoipa_enabled {
        HashSet::new()
    } else {
        let inlined_candidates: HashSet<&str> = ir
            .schemas
            .values()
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
            .flat_map(|s| collect_named_type_refs(s, &wire_plans))
            .collect();

        inlined_candidates
            .difference(&referenced_by_name)
            .copied()
            .collect()
    };

    for (_name, schema) in &ir.schemas {
        if inlined_schemas.contains(schema.name.as_str()) {
            continue;
        }
        let Some(file_spec) =
            emit_model_file(schema, config, ir, &wire_plans).map_err(|source| {
                GeneratorError::emission(ArtifactKind::Model, &schema.name, source)
            })?
        else {
            continue;
        };
        let stem = schema.name.to_snake_case();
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
        let stem = model.name.to_snake_case();
        let file = request_input_model_file(model, header, &stem)
            .map_err(|source| GeneratorError::emission(ArtifactKind::Model, &model.name, source))?;
        mod_entries.push(stem);
        files.push(file);
    }

    // mod.rs that re-exports all model modules
    let mut mod_content = String::from(header);
    for entry in &mod_entries {
        mod_content.push_str(&format!("mod {entry};\npub use {entry}::*;\n"));
    }
    files.push(FileInfo::model("mod.rs".to_string(), mod_content));

    Ok(files)
}

fn request_input_model_file(
    model: &RequestInputModel,
    header: &str,
    stem: &str,
) -> Result<FileInfo, SigilStitchError> {
    let mut declaration = TypeSpec::builder(&model.name.to_pascal_case(), TypeKind::Struct)
        .visibility(Visibility::Public)
        .annotate(AnnotationSpec::new("derive").args(["Debug", "Clone"]));
    let mut names = FieldNames::default();
    for field in &model.fields {
        let field_name = names.allocate(&field.wire_name);
        declaration = declaration.add_field(
            FieldSpec::builder(&field_name, request_input_rust_type(field))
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

fn request_input_rust_type(field: &RequestInputField) -> TypeName {
    let ty = match field.kind {
        RequestInputFieldKind::UploadFile { .. } => {
            TypeName::importable("crate::runtime", "UploadFile")
        }
        RequestInputFieldKind::SchemaValue => rust_model_type(&field.type_expr),
    };
    if field.required || matches!(&ty, TypeName::Optional(_)) {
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
) -> Result<Option<FileSpec>, SigilStitchError> {
    let extra = config.extra_derives.as_ref();
    let utoipa_enabled = config.utoipa.as_ref().is_some_and(|u| u.enabled);
    let per_type_cfg = extra
        .and_then(|e| e.per_type.as_ref())
        .and_then(|m| m.get(&schema.name));
    Ok(match &schema.kind {
        IrSchemaKind::Object(obj) => {
            let derives = merge_utoipa(
                per_type_cfg.or_else(|| extra.and_then(|e| e.structs.as_ref())),
                utoipa_enabled,
            );
            return emit_object(schema, obj, derives.as_ref(), ir, wire_plans).map(Some);
        }
        IrSchemaKind::Enum(en) => {
            let derives = merge_utoipa(
                per_type_cfg.or_else(|| extra.and_then(|e| e.enums.as_ref())),
                utoipa_enabled,
            );
            emit_enum(schema, en, derives.as_ref())
        }
        IrSchemaKind::Alias(expr) => {
            let derives = merge_utoipa(
                per_type_cfg.or_else(|| extra.and_then(|e| e.structs.as_ref())),
                utoipa_enabled,
            );
            emit_alias(schema, expr, derives.as_ref())
        }
        IrSchemaKind::Union(u) => {
            return super::union::emit_union(
                schema,
                u,
                per_type_cfg.or_else(|| extra.and_then(|e| e.unions.as_ref())),
                config,
                ir,
                wire_plans,
            )
            .map(Some);
        }
        IrSchemaKind::Intersection(i) => {
            let derives = merge_utoipa(
                per_type_cfg.or_else(|| extra.and_then(|e| e.structs.as_ref())),
                utoipa_enabled,
            );
            if let Some(record) = shared_nullable_record(i, ir) {
                return emit_object(schema, &record, derives.as_ref(), ir, wire_plans).map(Some);
            }
            return emit_intersection(schema, i, derives.as_ref()).map(Some);
        }
        IrSchemaKind::TaggedUnion(tu) => {
            let derives = per_type_cfg.or_else(|| extra.and_then(|e| e.unions.as_ref()));
            if let Some(plan) = wire_plans.get(&schema.name) {
                return super::tagged_wire::emit(
                    schema,
                    tu,
                    plan,
                    wire_plans,
                    derives,
                    ir,
                    utoipa_enabled,
                )
                .map(Some);
            }
            return emit_tagged_union(schema, tu, derives, ir, wire_plans, utoipa_enabled);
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

enum RecordContext<'a> {
    Struct { utoipa: bool },
    Internal(&'a str),
    Adjacent,
}

/// The raw decoder, when needed, is shared by all fields in one model file.
fn object_fields<'ir>(
    obj: &'ir IrObject,
    context: RecordContext<'_>,
    ir: &'ir IrSpec,
    wire_plans: &TaggedWirePlans<'ir>,
) -> Result<(Vec<FieldSpec>, bool), SigilStitchError> {
    let mut names = FieldNames::for_record(obj.additional_properties.is_some());
    let mut fields = Vec::new();
    let mut needs_raw = false;
    let (visibility, map_type): (Visibility, fn(&str, &str) -> TypeName) = match context {
        RecordContext::Struct { .. } => (Visibility::Public, TypeName::qualified),
        RecordContext::Internal(_) | RecordContext::Adjacent => {
            (Visibility::Inherited, TypeName::importable)
        }
    };
    for (wire, prop) in &obj.properties {
        // Allocate even the internal tag so colliding names match the standalone
        // struct. An adjacent discriminator belongs to the envelope, not its payload.
        let name = names.allocate(wire);
        if matches!(context, RecordContext::Internal(tag) if wire == tag) {
            continue;
        }
        let mut ty = rust_model_type(&prop.type_expr);
        let wrap_option = !prop.required || prop.nullable;
        let raw = wrap_option && wire_plans.uses_raw_value(&prop.type_expr, ir);
        needs_raw |= raw;
        if wrap_option {
            ty = TypeName::optional(ty);
        }
        let mut field = FieldSpec::builder(&name, ty).visibility(visibility);
        if matches!(context, RecordContext::Struct { .. })
            && let Some(description) = &prop.description
        {
            for line in description.lines() {
                field = field.doc(line);
            }
        }
        if Rust::new().escape_field_name(&name) != *wire {
            field = field.annotation(serde_rename(wire)?);
        }
        // A bare Option<T> also accepts a missing key. Explicit deserialization
        // requires the key while still allowing its value to be null.
        if wrap_option || references_nullable_alias(&prop.type_expr, ir) {
            // With extra derives a nullable alias is a transparent newtype, so
            // let Serde infer its type rather than requiring Option explicitly.
            let serde = sigil_quote!(RustLang {
                $if(raw && prop.required) {
                    #[serde(deserialize_with = "__nexus_deserialize_present_raw")]
                } $else_if(raw) {
                    #[serde(skip_serializing_if = "Option::is_none", default, deserialize_with = "__nexus_deserialize_present_raw")]
                } $else_if(!wrap_option) {
                    #[serde(deserialize_with = "Deserialize::deserialize")]
                } $else_if(prop.required) {
                    #[serde(deserialize_with = "Option::deserialize")]
                } $else {
                    #[serde(skip_serializing_if = "Option::is_none", default)]
                }
            })?;
            field = field.annotation(serde.__sigil_trim_trailing_newline());
            if prop.required && matches!(context, RecordContext::Struct { utoipa: true }) {
                field = field.annotate(AnnotationSpec::new("schema").arg("required = true"));
            }
        }
        fields.push(field.build()?);
    }
    if let Some(additional) = &obj.additional_properties {
        let ty = crate::generators::type_application(
            map_type("std::collections", "HashMap"),
            vec![TypeName::primitive("String"), rust_model_type(additional)],
        );
        fields.push(
            FieldSpec::builder("additional_properties", ty)
                .visibility(visibility)
                .annotate(AnnotationSpec::new("serde").arg("flatten"))
                .build()?,
        );
    }
    Ok((fields, needs_raw))
}

fn model_file(
    schema: &IrSchema,
    declaration: TypeSpec,
    needs_raw: bool,
) -> Result<FileSpecBuilder, SigilStitchError> {
    let mut file = FileSpec::builder(&format!("{}.rs", schema.name.to_snake_case()))
        .add_import(ImportSpec::named("serde", "Deserialize"))
        .add_import(ImportSpec::named("serde", "Serialize"))
        .add_type(declaration);
    if needs_raw {
        file = file.add_code(sigil_quote!(RustLang {
            fn __nexus_deserialize_present_raw<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
            where D: serde::Deserializer<'de>, T: serde::Deserialize<'de> {
                T::deserialize(deserializer).map(Some)
            }
        })?);
    }
    Ok(file)
}

fn emit_object(
    schema: &IrSchema,
    obj: &IrObject,
    extra: Option<&ExtraDeriveConfig>,
    ir: &IrSpec,
    wire_plans: &TaggedWirePlans<'_>,
) -> Result<FileSpec, SigilStitchError> {
    let utoipa = extra.is_some_and(|cfg| {
        cfg.derives
            .iter()
            .any(|path| path.trim_start_matches("::") == "utoipa::ToSchema")
    });
    let (fields, needs_raw) = object_fields(obj, RecordContext::Struct { utoipa }, ir, wire_plans)?;
    let mut declaration = model_declaration(schema, TypeKind::Struct, extra);
    for field in fields {
        declaration = declaration.add_field(field);
    }
    model_file(schema, declaration.build()?, needs_raw)?.build()
}

// ---------------------------------------------------------------------------
// Enum
// ---------------------------------------------------------------------------

fn emit_enum(
    schema: &IrSchema,
    en: &IrEnum,
    extra: Option<&ExtraDeriveConfig>,
) -> Option<FileSpec> {
    let name = schema.name.to_pascal_case();

    match en.value_type {
        IrEnumValueType::Mixed | IrEnumValueType::Number => {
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

    let mut variants: Vec<(String, String)> = Vec::new();
    for v in &en.values {
        let s = v.value.as_str()?;
        variants.push((s.to_pascal_case(), s.to_string()));
    }

    let body = sigil_quote!(RustLang {
        $if(schema.description.is_some()) {
            $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
        }
        $attr(derive_attr("Debug, Clone, PartialEq, Eq, Serialize, Deserialize", extra))
        pub enum $N(name.as_str()) {
            $for((variant, wire) in variants.iter()) {
                #[serde(rename = $S(wire))]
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
            let variant_name = if n < 0 {
                format!("Neg{}", n.unsigned_abs())
            } else {
                format!("N{n}")
            };
            Some((variant_name, n))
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

fn emit_alias(
    schema: &IrSchema,
    expr: &IrTypeExpr,
    extra: Option<&ExtraDeriveConfig>,
) -> Option<FileSpec> {
    if let IrTypeExpr::Named(n) = expr
        && n.to_pascal_case() == schema.name.to_pascal_case()
    {
        return None;
    }
    // Skip trivial primitive aliases that shadow Rust builtins (e.g. schema "string" → pub type String = String)
    if schema.name.to_pascal_case() == rust_type_str_model(expr) {
        return None;
    }

    let name = schema.name.to_pascal_case();
    let stem = schema.name.to_snake_case();
    let rhs = rust_type_str_model(expr);

    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));

    let has_extra = extra.is_some_and(|cfg| !cfg.derives.is_empty());

    if has_extra {
        fsb = fsb.add_import(ImportSpec::named("serde", "Deserialize"));
        fsb = fsb.add_import(ImportSpec::named("serde", "Serialize"));

        let rhs_type = TypeName::raw(&rhs);
        let block = sigil_quote!(RustLang {
            $if(schema.description.is_some()) {
                $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
            }
            $attr(derive_attr("Debug, Clone, Serialize, Deserialize", extra))
            #[serde(transparent)]
            pub struct $N(name.as_str())(pub $T(rhs_type));
        })
        .ok()?;
        fsb = fsb.add_code(block);
    } else {
        let rhs_type = TypeName::raw(&rhs);
        let block = sigil_quote!(RustLang {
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
// TaggedUnion -> serde-tagged enum
// ---------------------------------------------------------------------------

fn emit_tagged_union(
    schema: &IrSchema,
    tu: &IrTaggedUnion,
    extra: Option<&ExtraDeriveConfig>,
    ir: &IrSpec,
    wire_plans: &TaggedWirePlans<'_>,
    utoipa_enabled: bool,
) -> Result<Option<FileSpec>, SigilStitchError> {
    if tu.variants.is_empty() {
        return Ok(None);
    }

    let mut declaration = model_declaration(schema, TypeKind::Enum, extra);
    let tag = tu.discriminator_field.as_str();
    let tagging = match &tu.tagging {
        TaggingStyle::Internal => Some(sigil_quote!(RustLang { #[serde(tag = $S(tag))] })?),
        TaggingStyle::Adjacent { content_field } => Some(sigil_quote!(RustLang {
            #[serde(tag = $S(tag), content = $S(content_field))]
        })?),
        TaggingStyle::External => None,
    };
    if let Some(attr) = tagging {
        declaration = declaration.annotation(attr.__sigil_trim_trailing_newline());
    }
    let mut needs_raw = false;
    let mut used = HashSet::new();
    for (index, variant) in tu.variants.iter().enumerate() {
        let variant_name = super::tagged_wire::tagged_variant_identifier(
            &variant.discriminator_value,
            index,
            &mut used,
        );
        let mut case = EnumVariantSpec::builder(&variant_name);
        if variant_name != variant.discriminator_value {
            case = case.annotation(serde_rename(&variant.discriminator_value)?);
        }
        if !matches!(tu.tagging, TaggingStyle::External)
            && let Some(obj) = resolve_object(&variant.content_type, ir)
        {
            // An adjacent union can mix projected content with tag-only cases.
            // A tag-only case retains its envelope in the IR and must stay a unit.
            let context = if let TaggingStyle::Adjacent { content_field } = &tu.tagging
                && wire_plans
                    .authored(&schema.name)
                    .is_none_or(|plan| plan.branch_requires_property(index, content_field))
            {
                RecordContext::Adjacent
            } else {
                RecordContext::Internal(tag)
            };
            let (fields, raw) = object_fields(obj, context, ir, wire_plans)?;
            needs_raw |= raw;
            for field in fields {
                case = case.record_payload_field(field);
            }
        } else {
            case = case.positional_payload(rust_model_type(&variant.content_type));
        }
        declaration = declaration.add_variant(case.build()?);
    }

    let mut fsb = model_file(schema, declaration.build()?, needs_raw)?;
    if utoipa_enabled {
        let variant_types: Vec<TypeName> = tu
            .variants
            .iter()
            .map(|v| rust_model_type(&v.content_type))
            .collect();
        let impl_block = build_utoipa_one_of_impl(&schema.name.to_pascal_case(), &variant_types)?;
        fsb = fsb.add_code(impl_block);
    }

    fsb.build().map(Some)
}

// ---------------------------------------------------------------------------
// Intersection -> flattened struct
// ---------------------------------------------------------------------------

fn emit_intersection(
    schema: &IrSchema,
    inter: &IrIntersection,
    extra: Option<&ExtraDeriveConfig>,
) -> Result<FileSpec, SigilStitchError> {
    let mut names = FieldNames::default();
    let mut declaration = model_declaration(schema, TypeKind::Struct, extra);
    for (i, member) in inter.members.iter().enumerate() {
        let name = match member {
            IrTypeExpr::Named(n) => names.allocate(n),
            _ => names.allocate(&format!("member_{i}")),
        };
        declaration = declaration.add_field(
            FieldSpec::builder(&name, rust_model_type(member))
                .visibility(Visibility::Public)
                .annotate(AnnotationSpec::new("serde").arg("flatten"))
                .build()?,
        );
    }
    model_file(schema, declaration.build()?, false)?.build()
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
    sigil_quote!(RustLang {
        impl utoipa::PartialSchema for $N(name) {
            $C(schema)
        }
        impl utoipa::ToSchema for $N(name) {
            $C(schema_name)
        }
    })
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

fn build_string_enum_display(name: &str, variants: &[(String, String)]) -> Option<CodeBlock> {
    sigil_quote!(RustLang {
        impl std::fmt::Display for $N(name) {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    $for((variant, wire_value) in variants.iter()) {
                        $N(name)::$N(variant.as_str()) => write!(f, $S(wire_value)),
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

pub fn rust_type_str(expr: &IrTypeExpr) -> String {
    match expr {
        IrTypeExpr::ScalarEnum { representation, .. } => rust_type_str(representation),
        IrTypeExpr::Named(name) => name.to_pascal_case(),
        IrTypeExpr::Primitive(p) => rust_primitive(p).to_string(),
        IrTypeExpr::Array(inner) => format!("Vec<{}>", rust_type_str(inner)),
        IrTypeExpr::Map(inner) => format!(
            "std::collections::HashMap<String, {}>",
            rust_type_str(inner)
        ),
        IrTypeExpr::Nullable(inner) => format!("Option<{}>", rust_type_str(inner)),
        IrTypeExpr::StringLiteral(_) | IrTypeExpr::StringEnum(_) => "String".to_string(),
        IrTypeExpr::Union(_) | IrTypeExpr::Any => "serde_json::Value".to_string(),
    }
}

/// Map an IR type to a Rust type string, qualified for use from API modules.
/// Named references to suppressed primitive aliases are resolved to the primitive type.
pub fn rust_type_str_qualified(expr: &IrTypeExpr, ir: &IrSpec) -> String {
    match expr.representation() {
        IrTypeExpr::Named(name) => {
            if let Some(schema) = ir.schemas.get(name)
                && let IrSchemaKind::Alias(inner) = &schema.kind
                && name.to_pascal_case() == rust_type_str_model(inner)
            {
                return rust_type_str(inner);
            }
            format!("crate::models::{}", name.to_pascal_case())
        }
        IrTypeExpr::Array(inner) => format!("Vec<{}>", rust_type_str_qualified(inner, ir)),
        IrTypeExpr::Map(inner) => format!(
            "std::collections::HashMap<String, {}>",
            rust_type_str_qualified(inner, ir)
        ),
        IrTypeExpr::Nullable(inner) => format!("Option<{}>", rust_type_str_qualified(inner, ir)),
        other => rust_type_str(other),
    }
}

/// Map an IR type for use within model files (sibling references use `super::`).
pub(super) fn rust_model_type(expr: &IrTypeExpr) -> TypeName {
    use crate::generators::type_application;

    match expr.representation() {
        IrTypeExpr::Named(name) => TypeName::qualified("super", &name.to_pascal_case()),
        IrTypeExpr::Array(inner) => {
            type_application(TypeName::primitive("Vec"), vec![rust_model_type(inner)])
        }
        IrTypeExpr::Map(inner) => type_application(
            TypeName::qualified("std::collections", "HashMap"),
            vec![TypeName::primitive("String"), rust_model_type(inner)],
        ),
        IrTypeExpr::Nullable(inner) => TypeName::optional(rust_model_type(inner)),
        IrTypeExpr::Primitive(IrPrimitive::Binary) => {
            type_application(TypeName::primitive("Vec"), vec![TypeName::primitive("u8")])
        }
        IrTypeExpr::Primitive(primitive) => TypeName::primitive(rust_primitive(primitive)),
        IrTypeExpr::StringLiteral(_) | IrTypeExpr::StringEnum(_) => TypeName::primitive("String"),
        IrTypeExpr::Union(_) | IrTypeExpr::Any => TypeName::qualified("serde_json", "Value"),
        IrTypeExpr::ScalarEnum { .. } => unreachable!("representation unwraps scalar enums"),
    }
}

fn rust_type_str_model(expr: &IrTypeExpr) -> String {
    match expr.representation() {
        IrTypeExpr::Named(name) => format!("super::{}", name.to_pascal_case()),
        IrTypeExpr::Array(inner) => format!("Vec<{}>", rust_type_str_model(inner)),
        IrTypeExpr::Map(inner) => format!(
            "std::collections::HashMap<String, {}>",
            rust_type_str_model(inner)
        ),
        IrTypeExpr::Nullable(inner) => format!("Option<{}>", rust_type_str_model(inner)),
        other => rust_type_str(other),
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
    fn required_nullable_keyword_keeps_both_attributes_on_inline_fields() {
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
        let plans = TaggedWirePlans::build(
            &ir,
            RustGeneratorConfig::default().tagged_union_strategy.into(),
        );
        let IrSchemaKind::Object(obj) = &ir.schemas["Item"].kind else {
            panic!("expected an object")
        };
        let (fields, _) = object_fields(obj, RecordContext::Internal("self"), &ir, &plans).unwrap();
        let mut case = EnumVariantSpec::builder("Item");
        for field in fields {
            case = case.record_payload_field(field);
        }
        let declaration = TypeSpec::builder("Choice", TypeKind::Enum)
            .add_variant(case.build().unwrap())
            .build()
            .unwrap();
        assert_rendered!(
            Rust::new(),
            width = 100,
            declaration.emit(&Rust::new()).unwrap().pop().unwrap(),
            r#"enum Choice {
    Item {
        #[serde(rename = "box")]
        #[serde(deserialize_with = "Option::deserialize")]
        r#box: Option<String>,
        #[serde(rename = "self_")]
        self_2: String,
    },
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
        let file = request_input_model_file(&model, "// Tests\n\n", "multipart_input").unwrap();
        assert_eq!(file.filename, "multipart_input.rs");
        assert_eq!(
            file.content,
            r#"// Tests

use crate::runtime::UploadFile;

#[derive(Debug, Clone)]
pub struct MultipartInput {
    pub file: UploadFile,
    pub extra_file: Option<UploadFile>,
    pub r#type: Option<std::collections::HashMap<String, super::Item>>,
    pub required_note: Option<String>,
}
"#
        );
    }
}
