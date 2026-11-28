//! Sigil-stitch emit for IR schemas (Rust models).
//!
//! Each supported `IrSchemaKind` maps to one `models/<name>.rs` file.
//!
//! Coverage:
//! - `Object` — struct with serde derives and `#[serde(rename)]` tags.
//! - `Enum` — Rust enum with serde rename per variant.
//! - `Alias` — `pub type X = Y;`
//! - `Union` — typed untagged enum with structural member selection, or raw JSON.
//! - `Intersection` — struct with `#[serde(flatten)]` fields.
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
use sigil_stitch::prelude::{CodeBlock, sigil_quote};
use sigil_stitch::spec::annotation_spec::AnnotationSpec;
use sigil_stitch::spec::field_spec::FieldSpec;
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::import_spec::ImportSpec;
use sigil_stitch::spec::modifiers::{DeclarationContext, TypeKind, Visibility};
use sigil_stitch::spec::type_spec::TypeSpec;
use sigil_stitch::spec::where_spec::TypeArgument;
use sigil_stitch::type_name::TypeName;

use super::config::{ExtraDeriveConfig, RustGeneratorConfig};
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
    for field in &model.fields {
        let field_name = field.wire_name.to_snake_case();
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
            emit_object(schema, obj, derives.as_ref(), ir, wire_plans)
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
            emit_intersection(schema, i, derives.as_ref())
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
            return emit_tagged_union(schema, tu, derives, ir, utoipa_enabled);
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
// Object -> struct
// ---------------------------------------------------------------------------

fn emit_object(
    schema: &IrSchema,
    obj: &IrObject,
    extra: Option<&ExtraDeriveConfig>,
    ir: &IrSpec,
    wire_plans: &TaggedWirePlans<'_>,
) -> Option<FileSpec> {
    let name = schema.name.to_pascal_case();
    let stem = schema.name.to_snake_case();

    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));
    fsb = fsb.add_import(ImportSpec::named("serde", "Deserialize"));
    fsb = fsb.add_import(ImportSpec::named("serde", "Serialize"));
    let raw_fields: HashSet<_> = obj
        .properties
        .iter()
        .filter_map(|(name, prop)| {
            ((!prop.required || prop.nullable) && wire_plans.uses_raw_value(&prop.type_expr, ir))
                .then_some(name)
        })
        .collect();

    let body = sigil_quote!(RustLang {
        $if(schema.description.is_some()) {
            $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
        }
        $attr(derive_attr("Debug, Clone, Serialize, Deserialize", extra))
        pub struct $N(name.as_str()) {
            $for((json_name, prop) in obj.properties.iter()) {
                $if(prop.description.is_some()) {
                    $L(doc_comment_block(prop.description.as_deref().unwrap()).trim_end())
                }
                $if(escape_rust_keyword(&json_name.to_snake_case()) != *json_name) {
                    #[serde(rename = $S(json_name))]
                }
                $if(!prop.required || prop.nullable) {
                    $if(raw_fields.contains(json_name)) {
                        $if(prop.required) {
                            #[serde(deserialize_with = "__nexus_deserialize_present_raw")]
                        } $else {
                            #[serde(skip_serializing_if = "Option::is_none", default, deserialize_with = "__nexus_deserialize_present_raw")]
                        }
                    } $else {
                        #[serde(skip_serializing_if = "Option::is_none", default)]
                    }
                    pub $L("@{escape_rust_keyword(&json_name.to_snake_case())}: Option<@{rust_type_str_model(&prop.type_expr)}>,")
                } $else {
                    pub $L("@{escape_rust_keyword(&json_name.to_snake_case())}: @{rust_type_str_model(&prop.type_expr)},")
                }
            }
            $if(obj.additional_properties.is_some()) {
                #[serde(flatten)]
                pub $L("additional_properties: std::collections::HashMap<String, @{rust_type_str_model(obj.additional_properties.as_ref().unwrap())}>,")
            }
        }
    })
    .ok()?;

    fsb = fsb.add_code(body);
    if !raw_fields.is_empty() {
        fsb = fsb.add_code(sigil_quote!(RustLang {
            fn __nexus_deserialize_present_raw<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
            where D: serde::Deserializer<'de>, T: serde::Deserialize<'de> {
                T::deserialize(deserializer).map(Some)
            }
        }).ok()?);
    }
    fsb.build().ok()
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
    utoipa_enabled: bool,
) -> Result<Option<FileSpec>, SigilStitchError> {
    if tu.variants.is_empty() {
        return Ok(None);
    }

    let name = schema.name.to_pascal_case();
    let stem = schema.name.to_snake_case();

    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));
    fsb = fsb.add_import(ImportSpec::named("serde", "Deserialize"));
    fsb = fsb.add_import(ImportSpec::named("serde", "Serialize"));

    let serde_tag_attr = match &tu.tagging {
        TaggingStyle::Internal => {
            format!("serde(tag = \"{}\")", escape_str(&tu.discriminator_field))
        }
        TaggingStyle::Adjacent { content_field } => {
            format!(
                "serde(tag = \"{}\", content = \"{}\")",
                escape_str(&tu.discriminator_field),
                escape_str(content_field)
            )
        }
        TaggingStyle::External => String::new(),
    };

    let inline_fields = matches!(
        tu.tagging,
        TaggingStyle::Internal | TaggingStyle::Adjacent { .. }
    );

    let mut variant_blocks: Vec<CodeBlock> = Vec::new();
    let mut used = HashSet::new();
    for (index, variant) in tu.variants.iter().enumerate() {
        let variant_name = super::tagged_wire::tagged_variant_identifier(
            &variant.discriminator_value,
            index,
            &mut used,
        );

        let rename_attr = if variant_name != variant.discriminator_value {
            format!(
                "serde(rename = \"{}\")",
                escape_str(&variant.discriminator_value)
            )
        } else {
            String::new()
        };

        let variant_block = if inline_fields {
            if let Some(obj) = resolve_object(&variant.content_type, ir) {
                let non_tag_fields: Vec<_> = obj
                    .properties
                    .iter()
                    .filter(|(json_name, _)| *json_name != &tu.discriminator_field)
                    .collect();
                let has_additional = obj.additional_properties.is_some();

                if non_tag_fields.is_empty() && !has_additional {
                    sigil_quote!(RustLang {
                        $if(!rename_attr.is_empty()) {
                            $attr(rename_attr.as_str())
                        }
                        $N(variant_name.as_str()),
                    })?
                } else {
                    let field_blocks: Vec<CodeBlock> = non_tag_fields
                        .iter()
                        .map(|(json_name, prop)| {
                            let field_name = escape_rust_keyword(&json_name.to_snake_case());
                            let ty = rust_type_str_model(&prop.type_expr);
                            let needs_rename = field_name != **json_name;
                            let optional = !prop.required || prop.nullable;
                            let field_type = if optional {
                                TypeName::optional(TypeName::raw(&ty))
                            } else {
                                TypeName::raw(&ty)
                            };
                            sigil_quote!(RustLang {
                                $if(needs_rename) {
                                    #[serde(rename = $S(json_name.as_str()))]
                                }
                                $if(optional) {
                                    #[serde(skip_serializing_if = "Option::is_none", default)]
                                }
                                $N(field_name.as_str()): $T(field_type),
                            })
                        })
                        .collect::<Result<_, _>>()?;

                    let additional_blocks: Vec<CodeBlock> =
                        if let Some(ap) = &obj.additional_properties {
                            let ty = rust_type_str_model(ap);
                            let additional_type = TypeName::application(
                                TypeName::importable("std::collections", "HashMap"),
                                vec![
                                    TypeArgument::Single(TypeName::primitive("String")),
                                    TypeArgument::Single(TypeName::raw(&ty)),
                                ],
                            );
                            vec![sigil_quote!(RustLang {
                                #[serde(flatten)]
                                additional_properties: $T(additional_type),
                            })?]
                        } else {
                            vec![]
                        };

                    let variant_body = sigil_quote!(RustLang {
                        $if(!rename_attr.is_empty()) {
                            $attr(rename_attr.as_str())
                        }
                        $N(variant_name.as_str()) {
                            $C_each(field_blocks)
                            $C_each(additional_blocks)
                        }
                    })?;
                    // The renderer's structured block emits a trailing newline;
                    // trim it so the static enum-item comma stays adjacent.
                    let mut variant_block = CodeBlock::builder();
                    variant_block.add_code(variant_body.__sigil_trim_trailing_newline());
                    variant_block.add(",", ());
                    variant_block.build()?
                }
            } else {
                let content_ty = rust_type_str_model(&variant.content_type);
                sigil_quote!(RustLang {
                    $if(!rename_attr.is_empty()) {
                        $attr(rename_attr.as_str())
                    }
                    $N(variant_name.as_str())($L(content_ty.as_str())),
                })?
            }
        } else {
            let content_ty = rust_type_str_model(&variant.content_type);
            sigil_quote!(RustLang {
                $if(!rename_attr.is_empty()) {
                    $attr(rename_attr.as_str())
                }
                $N(variant_name.as_str())($L(content_ty.as_str())),
            })?
        };

        variant_blocks.push(variant_block);
    }

    let body = sigil_quote!(RustLang {
        $if(schema.description.is_some()) {
            $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
        }
        $attr(derive_attr("Debug, Clone, Serialize, Deserialize", extra))
        $if(!serde_tag_attr.is_empty()) {
            $attr(serde_tag_attr.as_str())
        }
        pub enum $N(name.as_str()) {
            $C_each(variant_blocks);
        }
    })?;

    fsb = fsb.add_code(body);

    if utoipa_enabled {
        let variant_types: Vec<TypeName> = tu
            .variants
            .iter()
            .map(|v| rust_model_type(&v.content_type))
            .collect();
        let impl_block = build_utoipa_one_of_impl(&name, &variant_types)?;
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
) -> Option<FileSpec> {
    let name = schema.name.to_pascal_case();
    let stem = schema.name.to_snake_case();

    let mut fsb = FileSpec::builder(&format!("{stem}.rs"));
    fsb = fsb.add_import(ImportSpec::named("serde", "Deserialize"));
    fsb = fsb.add_import(ImportSpec::named("serde", "Serialize"));

    let fields: Vec<(String, String)> = inter
        .members
        .iter()
        .enumerate()
        .map(|(i, member)| {
            let raw_name = match member {
                IrTypeExpr::Named(n) => n.to_snake_case(),
                _ => format!("member_{i}"),
            };
            let field_name = escape_rust_keyword(&raw_name);
            let rust_type = rust_type_str_model(member);
            (field_name, rust_type)
        })
        .collect();

    let body = sigil_quote!(RustLang {
        $if(schema.description.is_some()) {
            $L(doc_comment_block(schema.description.as_deref().unwrap()).trim_end())
        }
        $attr(derive_attr("Debug, Clone, Serialize, Deserialize", extra))
        pub struct $N(name.as_str()) {
            $for((field_name, rust_type) in fields.iter()) {
                #[serde(flatten)]
                pub $N(field_name.as_str()): $L(rust_type.as_str()),
            }
        }
    })
    .ok()?;

    fsb = fsb.add_code(body);
    fsb.build().ok()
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

fn escape_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn escape_rust_keyword(name: &str) -> String {
    const KEYWORDS: &[&str] = &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait",
        "true", "type", "union", "unsafe", "use", "where", "while", "yield",
    ];
    if KEYWORDS.contains(&name) {
        format!("r#{name}")
    } else {
        name.to_string()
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
