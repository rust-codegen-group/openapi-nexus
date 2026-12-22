//! Fixed-length single-pass Serde emission for Rust models.
//!
//! Replaces `#[serde(flatten)]` (on `additionalProperties` objects and `allOf`
//! intersections) and Serde derive's `Content`-buffering `#[serde(tag = ...)]` /
//! `#[serde(tag = ..., content = ...)]` with direct, pure-`serde` single-pass
//! implementations that emit exact map/struct lengths and stream fields
//! without intermediate heap trees on the hot path.

mod flat_plan;
mod record_codec;
mod support;
mod tagged_union;
pub(super) mod union_map;
pub(super) mod union_object;
mod utoipa_schema;

use heck::{ToPascalCase, ToSnakeCase};
use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::{TypeName, sigil_quote};
use sigil_stitch::spec::{
    annotation_spec::AnnotationSpec,
    field_spec::FieldSpec,
    file_spec::FileSpec,
    modifiers::{TypeKind, Visibility},
    type_spec::{TypeSpec, TypeSpecBuilder},
};

use crate::ir::types::{IrIntersection, IrObject, IrSchema, IrSpec, IrTypeExpr};

use super::config::{ExtraDeriveConfig, RustGeneratorConfig};
use super::field_names::FieldNames;
use super::record_shape::property_kind;
use super::tagged_wire::TaggedWirePlans;

use flat_plan::FlatRecordPlan;
use record_codec::{
    AdditionalBinding, FieldBinding, emit_deserialize_map_body, emit_deserialize_seq_body,
    emit_serialize_map_body, serde_method,
};
use utoipa_schema::{build_utoipa_all_of_impl, build_utoipa_object_impl};

pub(crate) use support::SerdeSupportUsage;
pub(super) use tagged_union::emit_tagged_union;

/// Shared immutable context threaded through Rust model Serde emitters.
pub(super) struct ModelSerdeContext<'a> {
    pub(super) config: &'a RustGeneratorConfig,
    pub(super) ir: &'a IrSpec,
    pub(super) wire_plans: &'a TaggedWirePlans<'a>,
}

/// Tagging representation handled by [`emit_tagged_union`].
#[derive(Clone, Copy)]
pub(super) enum TaggingForm<'a> {
    Internal,
    Adjacent { content_field: &'a str },
}

// ---------------------------------------------------------------------------
// Object with additionalProperties
// ---------------------------------------------------------------------------

pub(super) fn emit_object_with_additional(
    schema: &IrSchema,
    obj: &IrObject,
    additional_expr: &IrTypeExpr,
    extra: Option<&ExtraDeriveConfig>,
    ctx: &ModelSerdeContext<'_>,
) -> Result<FileSpec, SigilStitchError> {
    let utoipa = has_utoipa_derive(extra);
    let type_name = schema.name.to_pascal_case();
    let map_type = ctx.config.map_type;
    let value_type = map_type.model_type(additional_expr, ctx.ir);

    let mut declaration = manual_declaration(schema, TypeKind::Struct, extra, utoipa);
    let mut names = FieldNames::for_record(true);
    let mut field_bindings = Vec::with_capacity(obj.properties.len());
    let mut struct_field_slots = Vec::with_capacity(obj.properties.len());

    for (wire, prop) in &obj.properties {
        let field_name = names.allocate(wire);
        let (kind, base) = property_kind(prop, ctx.ir);
        let field_type = map_type.property_type(kind, base, ctx.ir);
        let mut field =
            FieldSpec::builder(&field_name, field_type.clone()).visibility(Visibility::Public);
        if let Some(description) = &prop.description {
            for line in description.lines() {
                field = field.doc(line);
            }
        }
        declaration = declaration.add_field(field.build()?);

        let slot = format!("__f{}", field_bindings.len());
        let serialize_ref = sigil_quote!(RustLang { &self.$N(&field_name) })?;
        let access_expr = sigil_quote!(RustLang { self.$N(&field_name) })?;
        field_bindings.push(FieldBinding {
            wire: wire.clone(),
            field_type,
            kind,
            serialize_ref,
            access_expr,
            slot: slot.clone(),
        });
        struct_field_slots.push((field_name, slot));
    }

    declaration = declaration.add_field(
        FieldSpec::builder(
            "additional_properties",
            map_type.dictionary(value_type.clone()),
        )
        .visibility(Visibility::Public)
        .build()?,
    );

    let (ser_body, de_body) = if field_bindings.is_empty() {
        let ser = sigil_quote!(RustLang {
            serde::Serialize::serialize(&self.additional_properties, serializer)
        })?;
        let de = sigil_quote!(RustLang {
            <$T(map_type.dictionary(value_type)) as serde::Deserialize>::deserialize(
                deserializer,
            )
            .map(|additional_properties| Self { additional_properties })
        })?;
        (ser, de)
    } else {
        let additional = AdditionalBinding {
            map_type,
            value_type,
            serialize_ref: sigil_quote!(RustLang { &self.additional_properties })?,
            access_expr: sigil_quote!(RustLang { self.additional_properties })?,
            slot: "__additional".to_owned(),
        };
        let ser = emit_serialize_map_body(
            &type_name,
            &field_bindings,
            Some(&additional),
            None,
            "serializer",
        )?;
        let construct = sigil_quote!(RustLang {
            $N(&type_name) {
                $for((field_name, slot) in &struct_field_slots) {
                    $N(field_name): $N(slot),
                }
                additional_properties: __additional,
            }
        })?;
        let map_body =
            emit_deserialize_map_body(&field_bindings, Some(&additional), None, construct)?;
        let expecting = format!("struct {type_name}");
        let de = wrap_map_visitor(&type_name, &expecting, map_body)?;
        (ser, de)
    };

    let mut file = FileSpec::builder(&format!("{}.rs", schema.name.to_snake_case()))
        .add_type(declaration.build()?)
        .add_code(impl_serialize(&type_name, ser_body)?)
        .add_code(impl_deserialize(&type_name, de_body)?);

    if utoipa {
        file = file.add_code(build_utoipa_object_impl(
            &schema.name,
            &type_name,
            obj,
            ctx.ir,
            ctx.config,
        )?);
    }

    file.build()
}

// ---------------------------------------------------------------------------
// Intersection (allOf)
// ---------------------------------------------------------------------------

pub(super) fn emit_intersection(
    schema: &IrSchema,
    inter: &IrIntersection,
    extra: Option<&ExtraDeriveConfig>,
    ctx: &ModelSerdeContext<'_>,
    usage: &mut SerdeSupportUsage,
) -> Result<FileSpec, SigilStitchError> {
    let utoipa = has_utoipa_derive(extra);
    let type_name = schema.name.to_pascal_case();

    let mut names = FieldNames::default();
    let mut declaration = manual_declaration(schema, TypeKind::Struct, extra, utoipa);
    let mut member_fields: Vec<(String, TypeName)> = Vec::with_capacity(inter.members.len());
    for (i, member) in inter.members.iter().enumerate() {
        let field_name = if let IrTypeExpr::Named(n) = member {
            names.allocate(n)
        } else {
            names.allocate(&format!("member_{i}"))
        };
        let member_ty = ctx.config.map_type.model_type(member, ctx.ir);
        declaration = declaration.add_field(
            FieldSpec::builder(&field_name, member_ty.clone())
                .visibility(Visibility::Public)
                .build()?,
        );
        member_fields.push((field_name, member_ty));
    }

    let (ser_body, de_body) = if let Some(plan) = FlatRecordPlan::for_intersection(
        &type_name,
        inter,
        &member_fields,
        sigil_quote!(RustLang { self })?,
        ctx,
    )? {
        let ser = emit_serialize_map_body(
            &type_name,
            &plan.fields,
            plan.additional.as_ref(),
            None,
            "serializer",
        )?;
        let construct = plan.construct_root()?;
        let map_body = emit_deserialize_map_body(
            &plan.fields,
            plan.additional.as_ref(),
            None,
            construct.clone(),
        )?;
        let expecting = format!("struct {type_name}");
        let de = if plan.additional.is_none() {
            let seq_body = emit_deserialize_seq_body(&plan.fields, construct)?;
            let field_wires: Vec<&str> = plan.fields.iter().map(|f| f.wire.as_str()).collect();
            wrap_struct_visitor(
                &type_name,
                &type_name,
                &field_wires,
                &expecting,
                seq_body,
                map_body,
            )?
        } else {
            wrap_map_visitor(&type_name, &expecting, map_body)?
        };
        (ser, de)
    } else {
        usage.need_buf_merge();
        let ser = sigil_quote!(RustLang {
            let mut __merger = crate::serde_runtime::BufMapMerger::new(
                serde::Serializer::is_human_readable(&serializer),
            );
            $for((field_name, _) in &member_fields) {
                __merger.merge_member::<_, S::Error>(&self.$N(field_name))?;
            }
            __merger.finish(serializer)
        })?;
        let last_idx = member_fields.len().saturating_sub(1);
        let member_decls: Vec<CodeBlock> = member_fields
            .iter()
            .enumerate()
            .map(|(i, (_, member_ty))| {
                let slot = format!("__m{i}");
                if i == last_idx {
                    sigil_quote!(RustLang {
                        let $N(&slot): $T(member_ty.clone()) = serde::Deserialize::deserialize(
                            crate::serde_runtime::BufDeserializer::<D::Error>::new(__raw, __hr),
                        )?;
                    })
                } else {
                    sigil_quote!(RustLang {
                        let $N(&slot): $T(member_ty.clone()) = serde::Deserialize::deserialize(
                            crate::serde_runtime::BufRefDeserializer::<D::Error>::new(&__raw, __hr),
                        )?;
                    })
                }
            })
            .collect::<Result<_, _>>()?;
        let member_inits: Vec<CodeBlock> = member_fields
            .iter()
            .enumerate()
            .map(|(i, (field_name, _))| {
                let slot = format!("__m{i}");
                sigil_quote!(RustLang { $N(field_name): $N(&slot), })
            })
            .collect::<Result<_, _>>()?;
        let not_map =
            sigil_quote!(RustLang { !matches!(__raw, crate::serde_runtime::BufValue::Map(_)) })?;
        let de = sigil_quote!(RustLang {
            let __hr = serde::Deserializer::is_human_readable(&deserializer);
            let __raw = <crate::serde_runtime::BufValue<'de> as serde::Deserialize<'de>>::deserialize(deserializer)?;
            $if(!member_fields.is_empty()) {
                if $C(not_map) {
                    return std::result::Result::Err(serde::de::Error::custom(
                        "expected an object for allOf intersection",
                    ));
                }
            }
            $C_each(member_decls)
            let __value = Self {
                $C_each(member_inits)
            };
            std::result::Result::Ok(__value)
        })?;
        (ser, de)
    };

    let mut file = FileSpec::builder(&format!("{}.rs", schema.name.to_snake_case()))
        .add_type(declaration.build()?)
        .add_code(impl_serialize(&type_name, ser_body)?)
        .add_code(impl_deserialize(&type_name, de_body)?);

    if utoipa {
        file = file.add_code(build_utoipa_all_of_impl(
            &schema.name,
            &type_name,
            &inter.members,
            ctx.ir,
            ctx.config,
        )?);
    }

    file.build()
}

// ---------------------------------------------------------------------------
// Shared declaration, trait impl & visitor helpers
// ---------------------------------------------------------------------------

pub(super) fn has_utoipa_derive(extra: Option<&ExtraDeriveConfig>) -> bool {
    extra.is_some_and(|cfg| {
        cfg.derives.iter().any(|derive| {
            let path = derive.strip_prefix("::").unwrap_or(derive);
            matches!(path, "utoipa::ToSchema" | "ToSchema")
        })
    })
}

pub(super) fn manual_declaration(
    schema: &IrSchema,
    kind: TypeKind,
    extra: Option<&ExtraDeriveConfig>,
    strip_utoipa: bool,
) -> TypeSpecBuilder {
    let mut declaration = TypeSpec::builder(&schema.name.to_pascal_case(), kind)
        .visibility(Visibility::Public)
        .annotate(manual_serde_derives(extra, strip_utoipa));
    if let Some(description) = &schema.description {
        for line in description.lines() {
            declaration = declaration.doc(line);
        }
    }
    declaration
}

fn manual_serde_derives(extra: Option<&ExtraDeriveConfig>, strip_utoipa: bool) -> AnnotationSpec {
    let mut names = vec!["Debug", "Clone"];
    if let Some(extra) = extra {
        for derive in &extra.derives {
            let path = derive.strip_prefix("::").unwrap_or(derive);
            let canonical = path.strip_prefix("serde::").unwrap_or(path);
            if matches!(canonical, "Serialize" | "Deserialize")
                || names.contains(&canonical)
                || (strip_utoipa && matches!(path, "utoipa::ToSchema" | "ToSchema"))
            {
                continue;
            }
            names.push(derive.as_str());
        }
    }
    AnnotationSpec::new("derive").args(names)
}

pub(super) fn impl_serialize(
    type_name: &str,
    body: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    let method = serde_method(
        "serialize",
        "S",
        "Serializer",
        "serializer",
        Some(TypeName::qualified("S", "Ok")),
        body,
    )?;
    sigil_quote!(RustLang {
        impl serde::Serialize for $N(type_name) {
            $C(method)
        }
    })
}

pub(super) fn impl_deserialize(
    type_name: &str,
    body: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    let method = serde_method(
        "deserialize",
        "D",
        "Deserializer",
        "deserializer",
        None,
        body,
    )?;
    sigil_quote!(RustLang {
        impl<'de> serde::Deserialize<'de> for $N(type_name) {
            $C(method)
        }
    })
}

pub(super) fn wrap_map_visitor(
    type_name: &str,
    expecting: &str,
    map_body: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(RustLang {
        struct __Visitor;

        impl<'de> serde::de::Visitor<'de> for __Visitor {
            type Value = $N(type_name);

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str($S(expecting))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut __map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                $C(map_body)
            }
        }

        serde::Deserializer::deserialize_map(deserializer, __Visitor)
    })
}

pub(super) fn wrap_struct_visitor(
    value_type: &str,
    struct_name: &str,
    field_wires: &[&str],
    expecting: &str,
    seq_body: CodeBlock,
    map_body: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(RustLang {
        struct __Visitor;

        impl<'de> serde::de::Visitor<'de> for __Visitor {
            type Value = $N(value_type);

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str($S(expecting))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut __seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                $C(seq_body)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut __map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                $C(map_body)
            }
        }

        serde::Deserializer::deserialize_struct(
            deserializer,
            $S(struct_name),
            &[$for(w in field_wires; separator = ", ") { $S(*w) }],
            __Visitor,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::support::SERDE_RUNTIME_PATH;
    use super::*;
    use crate::generators::request_inputs::RequestInputPlan;
    use crate::generators::rust::common::emit_models::generate_model_files;
    use sigil_stitch::lang::rust::Rust;

    fn lower_v31(yaml: &str) -> IrSpec {
        let spec = crate::parser::parse_content_yaml(yaml).unwrap();
        crate::ir::lower::lower(spec).unwrap()
    }

    #[test]
    fn manual_serde_derives_strips_serde_and_utoipa_without_dropping_user_derives() {
        let cfg = ExtraDeriveConfig {
            derives: vec![
                "PartialEq".into(),
                "Serialize".into(),
                "::serde::Deserialize".into(),
                "utoipa::ToSchema".into(),
                "::utoipa::ToSchema".into(),
                "Eq".into(),
            ],
            dependencies: Default::default(),
        };
        let block = manual_serde_derives(Some(&cfg), true)
            .emit(&Rust::new())
            .unwrap();
        sigil_stitch::assert_rendered!(
            Rust::new(),
            block,
            "#[derive(Debug, Clone, PartialEq, Eq)]\n"
        );
    }

    #[test]
    fn additional_properties_struct_emits_fixed_length_serde_and_utoipa_without_flatten() {
        let ir = lower_v31(
            r#"
openapi: 3.1.0
info: { title: Test, version: 1.0.0 }
paths: {}
components:
  schemas:
    OpenObj:
      type: object
      required: [id, caption]
      properties:
        id: { type: string }
        note: { type: string }
        caption: { type: [string, 'null'] }
        subtitle: { type: [string, 'null'] }
      additionalProperties: { type: [integer, 'null'] }
    PureMap:
      type: object
      additionalProperties: { type: string }
"#,
        );
        let config = RustGeneratorConfig {
            utoipa: Some(crate::generators::rust::common::config::UtoipaConfig {
                enabled: true,
                dependency: None,
            }),
            ..Default::default()
        };
        let files = generate_model_files(&ir, "", &config, &RequestInputPlan::empty()).unwrap();

        let open_obj = &files
            .iter()
            .find(|f| f.filename == "open_obj.rs")
            .unwrap()
            .content;
        assert!(!open_obj.contains("#[serde(flatten)]"), "{open_obj}");
        assert!(open_obj.contains("fn visit_string<"), "{open_obj}");
        assert!(!open_obj.contains("\n\n\n"), "{open_obj}");
        assert!(
            open_obj.contains("serialize_map(serializer, std::option::Option::Some(__len))"),
            "{open_obj}"
        );
        assert!(
            open_obj.contains("impl utoipa::PartialSchema for OpenObj"),
            "{open_obj}"
        );
        assert!(
            open_obj.contains(".additional_properties(std::option::Option::Some("),
            "{open_obj}"
        );
        // Optional non-nullable property `note` must use String, not Option<String>,
        // so utoipa does not mark it nullable.
        assert!(
            open_obj.contains(".property(\"note\", <String as utoipa::PartialSchema >::schema())"),
            "{open_obj}"
        );
        // Both length calculation and map emission must skip only Missing.
        assert_eq!(
            open_obj.matches("self.subtitle.is_missing()").count(),
            2,
            "{open_obj}"
        );
        assert!(open_obj.contains(".required(\"caption\")"), "{open_obj}");
        assert!(!open_obj.contains(".required(\"subtitle\")"), "{open_obj}");
        // Two nullable fields and nullable dictionary values, not the optional note.
        assert_eq!(
            open_obj.matches("AnyOfBuilder::new()").count(),
            3,
            "{open_obj}"
        );
        assert!(!open_obj.contains("Option<Option<"), "{open_obj}");

        let pure_map = &files
            .iter()
            .find(|f| f.filename == "pure_map.rs")
            .unwrap()
            .content;
        assert!(!pure_map.contains("#[serde(flatten)]"), "{pure_map}");
        assert!(
            pure_map
                .contains("serde::Serialize::serialize(&self.additional_properties, serializer)"),
            "{pure_map}"
        );
        assert!(
            pure_map.contains("impl utoipa::PartialSchema for PureMap"),
            "{pure_map}"
        );
    }

    #[test]
    fn recursive_additional_properties_utoipa_uses_ref_and_does_not_recurse() {
        let ir = lower_v31(
            r#"
openapi: 3.1.0
info: { title: Test, version: 1.0.0 }
paths: {}
components:
  schemas:
    SelfMap:
      type: object
      additionalProperties:
        $ref: '#/components/schemas/SelfMap'
"#,
        );
        let config = RustGeneratorConfig {
            utoipa: Some(crate::generators::rust::common::config::UtoipaConfig {
                enabled: true,
                dependency: None,
            }),
            ..Default::default()
        };
        let files = generate_model_files(&ir, "", &config, &RequestInputPlan::empty()).unwrap();
        let self_map = &files
            .iter()
            .find(|f| f.filename == "self_map.rs")
            .unwrap()
            .content;
        assert!(
            self_map.contains("utoipa::openapi::Ref::from_schema_name(\"SelfMap\")"),
            "{self_map}"
        );
        assert!(
            !self_map.contains("<super::SelfMap as utoipa::PartialSchema>::schema()"),
            "{self_map}"
        );
    }

    #[test]
    fn tagged_union_with_extra_derive_utoipa_without_global_utoipa_strips_derive() {
        let ir = lower_v31(
            r#"
openapi: 3.1.0
info: { title: Test, version: 1.0.0 }
paths: {}
components:
  schemas:
    Event:
      oneOf:
        - $ref: '#/components/schemas/Ping'
      discriminator:
        propertyName: kind
        mapping:
          ping: '#/components/schemas/Ping'
    Ping:
      type: object
      required: [kind, seq]
      properties:
        kind: { type: string, const: ping }
        seq: { type: integer }
"#,
        );
        let config = RustGeneratorConfig {
            extra_derives: Some(
                crate::generators::rust::common::config::ExtraDerivesConfig {
                    unions: Some(ExtraDeriveConfig {
                        derives: vec!["utoipa::ToSchema".into()],
                        dependencies: Default::default(),
                    }),
                    ..Default::default()
                },
            ),
            ..Default::default()
        };
        let files = generate_model_files(&ir, "", &config, &RequestInputPlan::empty()).unwrap();
        let event = &files
            .iter()
            .find(|f| f.filename == "event.rs")
            .unwrap()
            .content;
        assert!(
            !event.contains("#[derive(Debug, Clone, utoipa::ToSchema)]"),
            "{event}"
        );
        assert!(
            event.contains("impl utoipa::PartialSchema for Event"),
            "{event}"
        );
    }

    #[test]
    fn disjoint_all_of_emits_single_pass_struct_codec_without_buffer_support() {
        let ir = lower_v31(
            r#"
openapi: 3.1.0
info: { title: Test, version: 1.0.0 }
paths: {}
components:
  schemas:
    Left:
      type: object
      required: [a]
      properties:
        a: { type: string }
    Right:
      type: object
      properties:
        b: { type: integer }
        c: { type: [string, 'null'] }
    Combined:
      allOf:
        - $ref: '#/components/schemas/Left'
        - $ref: '#/components/schemas/Right'
"#,
        );
        let files = generate_model_files(
            &ir,
            "",
            &RustGeneratorConfig::default(),
            &RequestInputPlan::empty(),
        )
        .unwrap();
        assert!(
            files.iter().all(|f| f.filename != SERDE_RUNTIME_PATH),
            "disjoint allOf should not require src/serde_runtime.rs"
        );
        let combined = &files
            .iter()
            .find(|f| f.filename == "combined.rs")
            .unwrap()
            .content;
        assert!(!combined.contains("#[serde(flatten)]"), "{combined}");
        assert!(
            combined.contains("serialize_struct(serializer, \"Combined\", __len)"),
            "{combined}"
        );
        assert!(
            combined.contains("serde::Deserializer::deserialize_struct("),
            "{combined}"
        );
        assert!(combined.contains("fn visit_seq"), "{combined}");
        assert!(!combined.contains("fn visit_string<"), "{combined}");
        assert!(!combined.contains("\n\n\n"), "{combined}");
        assert!(combined.contains("self.right.c.is_missing()"), "{combined}");
        assert!(!combined.contains(".flatten()"), "{combined}");
        // The map and sequence visitors both default an absent c to Missing.
        assert_eq!(
            combined.matches(".unwrap_or_default()").count(),
            2,
            "{combined}"
        );
    }

    #[test]
    fn overlapping_all_of_falls_back_to_buf_merge_and_emits_support_module() {
        let ir = lower_v31(
            r#"
openapi: 3.1.0
info: { title: Test, version: 1.0.0 }
paths: {}
components:
  schemas:
    A:
      type: object
      required: [shared]
      properties:
        shared: { type: string }
    B:
      type: object
      required: [shared, extra]
      properties:
        shared: { type: string }
        extra: { type: integer }
    Merged:
      allOf:
        - $ref: '#/components/schemas/A'
        - $ref: '#/components/schemas/B'
"#,
        );
        let files = generate_model_files(
            &ir,
            "",
            &RustGeneratorConfig::default(),
            &RequestInputPlan::empty(),
        )
        .unwrap();
        let merged = &files
            .iter()
            .find(|f| f.filename == "merged.rs")
            .unwrap()
            .content;
        assert!(!merged.contains("#[serde(flatten)]"), "{merged}");
        assert!(merged.contains("BufMapMerger::new("), "{merged}");
        assert!(merged.contains("BufRefDeserializer::"), "{merged}");
        assert!(
            files.iter().any(|f| f.filename == SERDE_RUNTIME_PATH),
            "overlapping allOf must emit src/serde_runtime.rs"
        );
    }
}
