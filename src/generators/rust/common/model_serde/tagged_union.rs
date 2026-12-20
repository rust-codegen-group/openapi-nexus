//! Single-pass Serde emission for natively internally and adjacently tagged
//! enums (`TaggingStyle::Internal` and `TaggingStyle::Adjacent`).

use heck::ToSnakeCase;
use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::{TypeName, sigil_quote};
use sigil_stitch::spec::{
    enum_variant_spec::EnumVariantSpec,
    field_spec::FieldSpec,
    file_spec::FileSpec,
    modifiers::{TypeKind, Visibility},
};

use crate::generators::type_application;
use crate::ir::types::{IrSchema, IrTaggedUnion};

use super::flat_plan::{FlatRecordPlan, plan_property};
use super::record_codec::{
    AdditionalBinding, FieldBinding, FieldMode, emit_deserialize_map_body,
    emit_deserialize_seq_body, emit_serialize_map_body,
};
use super::support::SerdeSupportUsage;
use super::utoipa_schema::build_utoipa_tagged_union_impl;
use super::{
    ModelSerdeContext, TaggingForm, has_utoipa_derive, impl_deserialize, impl_serialize,
    manual_declaration, wrap_map_visitor, wrap_struct_visitor,
};
use crate::generators::rust::common::config::ExtraDeriveConfig;
use crate::generators::rust::common::emit_models::{
    NullablePresence, resolve_object, rust_model_type, tagged_union_variants,
};
use crate::generators::rust::common::field_names::FieldNames;

enum VariantShape {
    Unit,
    InlineStruct {
        fields: Vec<InlineFieldSpec>,
        additional: Option<TypeName>,
    },
    Tuple {
        payload_type: TypeName,
        flat_plan: Option<Box<FlatRecordPlan>>,
    },
}

struct InlineFieldSpec {
    wire: String,
    rust_name: String,
    field_type: TypeName,
    decode_type: TypeName,
    mode: FieldMode,
}

struct TaggedVariantInfo {
    rust_name: String,
    wire_value: String,
    tag_ident: String,
    shape: VariantShape,
}

pub(in super::super) fn emit_tagged_union(
    schema: &IrSchema,
    tu: &IrTaggedUnion,
    tagging: TaggingForm<'_>,
    extra: Option<&ExtraDeriveConfig>,
    ctx: &ModelSerdeContext<'_>,
    presence: NullablePresence,
    usage: &mut SerdeSupportUsage,
) -> Result<Option<FileSpec>, SigilStitchError> {
    if tu.variants.is_empty() {
        return Ok(None);
    }

    let utoipa_enabled = ctx.config.utoipa.as_ref().is_some_and(|u| u.enabled);
    let type_name = heck::ToPascalCase::to_pascal_case(schema.name.as_str());
    let tag_wire = tu.discriminator_field.as_str();
    let emit_utoipa = utoipa_enabled || has_utoipa_derive(extra);
    let mut declaration = manual_declaration(schema, TypeKind::Enum, extra, emit_utoipa);
    let mut variants = Vec::with_capacity(tu.variants.len());

    for (index, (variant, variant_name)) in tu
        .variants
        .iter()
        .zip(tagged_union_variants(tu))
        .enumerate()
    {
        let mut case = EnumVariantSpec::builder(&variant_name);
        let tag_ident = format!("V{index}");

        let shape = if let Some(obj) = resolve_object(&variant.content_type, ctx.ir) {
            let strip_tag = match tagging {
                TaggingForm::Internal => true,
                TaggingForm::Adjacent { content_field } => !ctx
                    .wire_plans
                    .authored(&schema.name)
                    .is_none_or(|plan| plan.branch_requires_property(index, content_field)),
            };
            let variant_presence = if strip_tag {
                presence
            } else {
                NullablePresence::Collapse
            };

            let mut names = FieldNames::for_record(obj.additional_properties.is_some());
            let mut inline_fields = Vec::new();
            for (wire, prop) in &obj.properties {
                let rust_name = names.allocate(wire);
                if strip_tag && wire == tag_wire {
                    continue;
                }
                usage.note_type(&prop.type_expr);
                let plan = plan_property(prop, variant_presence, ctx.ir, ctx.wire_plans);
                case = case.record_payload_field(
                    FieldSpec::builder(&rust_name, plan.field_type.clone())
                        .visibility(Visibility::Inherited)
                        .build()?,
                );
                inline_fields.push(InlineFieldSpec {
                    wire: wire.clone(),
                    rust_name,
                    field_type: plan.field_type,
                    decode_type: plan.decode_type,
                    mode: plan.mode,
                });
            }
            let additional = if let Some(add_expr) = &obj.additional_properties {
                usage.note_type(add_expr);
                let val_ty = rust_model_type(add_expr);
                let map_ty = type_application(
                    TypeName::importable("std::collections", "HashMap"),
                    vec![TypeName::primitive("String"), val_ty.clone()],
                );
                case = case.record_payload_field(
                    FieldSpec::builder("additional_properties", map_ty)
                        .visibility(Visibility::Inherited)
                        .build()?,
                );
                Some(val_ty)
            } else {
                None
            };

            if inline_fields.is_empty() && additional.is_none() {
                VariantShape::Unit
            } else {
                VariantShape::InlineStruct {
                    fields: inline_fields,
                    additional,
                }
            }
        } else {
            usage.note_type(&variant.content_type);
            let payload_type = rust_model_type(&variant.content_type);
            case = case.positional_payload(payload_type.clone());
            let flat_plan = match tagging {
                TaggingForm::Internal => FlatRecordPlan::for_expr(
                    &variant.content_type,
                    sigil_quote!(RustLang { __inner })?,
                    Some(tag_wire),
                    ctx,
                )?,
                TaggingForm::Adjacent { .. } => None,
            };
            VariantShape::Tuple {
                payload_type,
                flat_plan: flat_plan.map(Box::new),
            }
        };

        declaration = declaration.add_variant(case.build()?);
        variants.push(TaggedVariantInfo {
            rust_name: variant_name,
            wire_value: variant.discriminator_value.clone(),
            tag_ident,
            shape,
        });
    }

    let all_unit = variants
        .iter()
        .all(|v| matches!(v.shape, VariantShape::Unit));
    let (ser_body, de_body) = match tagging {
        TaggingForm::Internal => {
            if !all_unit {
                usage.need_internal_tag();
            }
            emit_internal_tagged_serde(&type_name, tag_wire, &variants, all_unit, usage)?
        }
        TaggingForm::Adjacent { content_field } => {
            if !all_unit {
                usage.need_buf_value();
            }
            emit_adjacent_tagged_serde(&type_name, tag_wire, content_field, &variants, all_unit)?
        }
    };

    let mut file = FileSpec::builder(&format!("{}.rs", schema.name.to_snake_case()))
        .add_type(declaration.build()?)
        .add_code(impl_serialize(&type_name, ser_body)?)
        .add_code(impl_deserialize(&type_name, de_body)?);

    if emit_utoipa {
        file = file.add_code(build_utoipa_tagged_union_impl(
            &schema.name,
            &type_name,
            tu,
            tagging,
            utoipa_enabled,
            ctx.ir,
            ctx.config,
        )?);
    }

    file.build().map(Some)
}

fn emit_unit_variant_ser(
    struct_name: &str,
    v_name: &str,
    tag_wire: &str,
    v_wire: &str,
) -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(RustLang {
        Self::$N(v_name) => {
            let mut __state =
                serde::Serializer::serialize_struct(serializer, $S(struct_name), 1usize)?;
            serde::ser::SerializeStruct::serialize_field(&mut __state, $S(tag_wire), $S(v_wire))?;
            serde::ser::SerializeStruct::end(__state)
        }
    })
}

fn emit_internal_decoder_and_arms(
    type_name: &str,
    decode_fn_name: &str,
    tag_ident: &str,
    de_body: CodeBlock,
) -> Result<(CodeBlock, CodeBlock, CodeBlock), SigilStitchError> {
    let decoder = sigil_quote!(RustLang {
        fn $N(decode_fn_name)<'de, A: serde::de::MapAccess<'de>>(
            mut __map: A,
        ) -> std::result::Result<$N(type_name), A::Error> {
            $C(de_body)
        }
    })?;
    let fast_arm = sigil_quote!(RustLang {
        __Tag::$N(tag_ident) => $N(decode_fn_name)(__map),
    })?;
    let cold_arm = sigil_quote!(RustLang {
        __Tag::$N(tag_ident) => $N(decode_fn_name)(
            crate::serde_runtime::ReplayMapAccess::new(__buffered, __map, __hr),
        ),
    })?;
    Ok((decoder, fast_arm, cold_arm))
}

fn emit_internal_tagged_serde(
    type_name: &str,
    tag_wire: &str,
    variants: &[TaggedVariantInfo],
    all_unit: bool,
    usage: &mut SerdeSupportUsage,
) -> Result<(CodeBlock, CodeBlock), SigilStitchError> {
    if all_unit {
        let ser_arms: Vec<CodeBlock> = variants
            .iter()
            .map(|v| emit_unit_variant_ser(&v.rust_name, &v.rust_name, tag_wire, &v.wire_value))
            .collect::<Result<_, _>>()?;
        let ser_body = sigil_quote!(RustLang {
            match self {
                $C_each(ser_arms)
            }
        })?;
        let tag_enum_def = emit_tag_enum(variants)?;
        let unit_arms: Vec<CodeBlock> = variants
            .iter()
            .map(|v| {
                sigil_quote!(RustLang {
                    __Tag::$N(&v.tag_ident) => std::result::Result::Ok($N(type_name)::$N(&v.rust_name)),
                })
            })
            .collect::<Result<_, _>>()?;
        let expecting = format!("internally tagged enum {type_name}");
        let de_body = sigil_quote!(RustLang {
            $C(tag_enum_def)

            enum __Key {
                Tag,
                Ignore,
            }

            impl<'de> serde::Deserialize<'de> for __Key {
                #[inline]
                fn deserialize<D: serde::Deserializer<'de>>(
                    deserializer: D,
                ) -> std::result::Result<Self, D::Error> {
                    struct __KeyVisitor;

                    impl<'de> serde::de::Visitor<'de> for __KeyVisitor {
                        type Value = __Key;

                        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                            f.write_str("field identifier")
                        }

                        #[inline]
                        fn visit_str<E: serde::de::Error>(
                            self,
                            v: &str,
                        ) -> std::result::Result<Self::Value, E> {
                            if v == $S(tag_wire) {
                                std::result::Result::Ok(__Key::Tag)
                            } else {
                                std::result::Result::Ok(__Key::Ignore)
                            }
                        }

                        #[inline]
                        fn visit_bytes<E: serde::de::Error>(
                            self,
                            v: &[u8],
                        ) -> std::result::Result<Self::Value, E> {
                            if v == $S(tag_wire).as_bytes() {
                                std::result::Result::Ok(__Key::Tag)
                            } else {
                                std::result::Result::Ok(__Key::Ignore)
                            }
                        }
                    }

                    serde::Deserializer::deserialize_identifier(deserializer, __KeyVisitor)
                }
            }

            struct __Visitor;

            impl<'de> serde::de::Visitor<'de> for __Visitor {
                type Value = $N(type_name);

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str($S(&expecting))
                }

                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut __map: A,
                ) -> std::result::Result<Self::Value, A::Error> {
                    let mut __tag: std::option::Option<__Tag> = std::option::Option::None;
                    while let std::option::Option::Some(__key) =
                        serde::de::MapAccess::next_key::<__Key>(&mut __map)?
                    {
                        match __key {
                            __Key::Tag => {
                                if __tag.is_some() {
                                    return std::result::Result::Err(
                                        serde::de::Error::duplicate_field($S(tag_wire)),
                                    );
                                }
                                __tag = std::option::Option::Some(
                                    serde::de::MapAccess::next_value::<__Tag>(&mut __map)?,
                                );
                            }
                            __Key::Ignore => {
                                let _ = serde::de::MapAccess::next_value::<serde::de::IgnoredAny>(
                                    &mut __map,
                                )?;
                            }
                        }
                    }
                    match __tag.ok_or_else(|| serde::de::Error::missing_field($S(tag_wire)))? {
                        $C_each(unit_arms)
                    }
                }
            }

            serde::Deserializer::deserialize_map(deserializer, __Visitor)
        })?;
        return Ok((ser_body, de_body));
    }

    let mut ser_arms = Vec::with_capacity(variants.len());
    let mut decoder_fns = Vec::new();
    let mut fast_arms = Vec::with_capacity(variants.len());
    let mut cold_arms = Vec::with_capacity(variants.len());

    for (index, variant) in variants.iter().enumerate() {
        let v_name = variant.rust_name.as_str();
        let v_wire = variant.wire_value.as_str();
        let tag_ident = variant.tag_ident.as_str();
        let decode_fn_name = format!("__decode_v{index}");

        match &variant.shape {
            VariantShape::Unit => {
                ser_arms.push(emit_unit_variant_ser(v_name, v_name, tag_wire, v_wire)?);
                fast_arms.push(sigil_quote!(RustLang {
                    __Tag::$N(tag_ident) => {
                        crate::serde_runtime::drain_unit_map(&mut __map, $S(tag_wire))?;
                        std::result::Result::Ok($N(type_name)::$N(v_name))
                    }
                })?);
                cold_arms.push(sigil_quote!(RustLang {
                    __Tag::$N(tag_ident) => {
                        drop(__buffered);
                        crate::serde_runtime::drain_unit_map(&mut __map, $S(tag_wire))?;
                        std::result::Result::Ok($N(type_name)::$N(v_name))
                    }
                })?);
            }
            VariantShape::InlineStruct { fields, additional } => {
                let mut bindings = Vec::with_capacity(fields.len());
                let mut pat_fields = Vec::with_capacity(fields.len());
                let mut init_fields = Vec::with_capacity(fields.len());
                for (i, f) in fields.iter().enumerate() {
                    let slot = format!("__f{i}");
                    pat_fields.push(sigil_quote!(RustLang { $N(&f.rust_name): $N(&slot), })?);
                    init_fields.push(sigil_quote!(RustLang { $N(&f.rust_name): $N(&slot), })?);
                    bindings.push(FieldBinding {
                        wire: f.wire.clone(),
                        field_type: f.field_type.clone(),
                        decode_type: f.decode_type.clone(),
                        mode: f.mode,
                        serialize_ref: sigil_quote!(RustLang { $N(&slot) })?,
                        access_expr: sigil_quote!(RustLang { $N(&slot) })?,
                        slot,
                    });
                }
                let add_binding = additional
                    .as_ref()
                    .map(|val_ty| -> Result<AdditionalBinding, SigilStitchError> {
                        Ok(AdditionalBinding {
                            value_type: val_ty.clone(),
                            serialize_ref: sigil_quote!(RustLang { __additional })?,
                            access_expr: sigil_quote!(RustLang { __additional })?,
                            slot: "__additional".to_owned(),
                        })
                    })
                    .transpose()?;
                let ser_body = emit_serialize_map_body(
                    v_name,
                    &bindings,
                    add_binding.as_ref(),
                    Some((tag_wire, v_wire)),
                    "serializer",
                )?;
                let has_add = add_binding.is_some();
                ser_arms.push(sigil_quote!(RustLang {
                    Self::$N(v_name) {
                        $C_each(pat_fields)
                        $if(has_add) {
                            additional_properties: __additional,
                        }
                    } => {
                        $C(ser_body)
                    }
                })?);

                let construct = sigil_quote!(RustLang {
                    $N(type_name)::$N(v_name) {
                        $C_each(init_fields)
                        $if(has_add) {
                            additional_properties: __additional,
                        }
                    }
                })?;
                let de_body = emit_deserialize_map_body(
                    &bindings,
                    add_binding.as_ref(),
                    Some(tag_wire),
                    construct,
                )?;
                let (decoder, fast_arm, cold_arm) =
                    emit_internal_decoder_and_arms(type_name, &decode_fn_name, tag_ident, de_body)?;
                decoder_fns.push(decoder);
                fast_arms.push(fast_arm);
                cold_arms.push(cold_arm);
            }
            VariantShape::Tuple {
                payload_type,
                flat_plan,
            } => {
                if let Some(plan) = flat_plan {
                    let ser_body = emit_serialize_map_body(
                        v_name,
                        &plan.fields,
                        plan.additional.as_ref(),
                        Some((tag_wire, v_wire)),
                        "serializer",
                    )?;
                    ser_arms.push(sigil_quote!(RustLang {
                        Self::$N(v_name)(__inner) => {
                            $C(ser_body)
                        }
                    })?);

                    let inner_construct = plan.construct_root()?;
                    let construct = sigil_quote!(RustLang {
                        $N(type_name)::$N(v_name)($C(inner_construct))
                    })?;
                    let de_body = emit_deserialize_map_body(
                        &plan.fields,
                        plan.additional.as_ref(),
                        Some(tag_wire),
                        construct,
                    )?;
                    let (decoder, fast_arm, cold_arm) = emit_internal_decoder_and_arms(
                        type_name,
                        &decode_fn_name,
                        tag_ident,
                        de_body,
                    )?;
                    decoder_fns.push(decoder);
                    fast_arms.push(fast_arm);
                    cold_arms.push(cold_arm);
                } else {
                    usage.need_buf_merge();
                    usage.need_reject_tag();
                    ser_arms.push(sigil_quote!(RustLang {
                        Self::$N(v_name)(__inner) => {
                            let mut __merger = crate::serde_runtime::BufMapMerger::new(
                                serde::Serializer::is_human_readable(&serializer),
                            );
                            __merger.insert_tag($S(tag_wire), $S(v_wire));
                            __merger.merge_member::<_, S::Error>(__inner)?;
                            __merger.finish(serializer)
                        }
                    })?);
                    fast_arms.push(sigil_quote!(RustLang {
                        __Tag::$N(tag_ident) => {
                            <$T(payload_type.clone()) as serde::Deserialize>::deserialize(
                                crate::serde_runtime::RejectTagMapDeserializer::new(
                                    std::vec::Vec::new(),
                                    __map,
                                    $S(tag_wire),
                                    self.0,
                                ),
                            )
                            .map($N(type_name)::$N(v_name))
                        }
                    })?);
                    cold_arms.push(sigil_quote!(RustLang {
                        __Tag::$N(tag_ident) => {
                            <$T(payload_type.clone()) as serde::Deserialize>::deserialize(
                                crate::serde_runtime::RejectTagMapDeserializer::new(
                                    __buffered,
                                    __map,
                                    $S(tag_wire),
                                    __hr,
                                ),
                            )
                            .map($N(type_name)::$N(v_name))
                        }
                    })?);
                }
            }
        }
    }

    let ser_body = sigil_quote!(RustLang {
        match self {
            $C_each(ser_arms)
        }
    })?;

    let tag_enum_def = emit_tag_enum(variants)?;
    let expecting = format!("internally tagged enum {type_name}");

    let de_body = sigil_quote!(RustLang {
        $C(tag_enum_def)
        $C_each(decoder_fns)

        #[cold]
        #[inline(never)]
        fn __decode_cold<'de, A: serde::de::MapAccess<'de>>(
            mut __map: A,
            __first_key: crate::serde_runtime::BufKey<'de>,
            __hr: bool,
        ) -> std::result::Result<$N(type_name), A::Error> {
            let (__tag, __buffered) = crate::serde_runtime::read_until_tag::<_, __Tag>(
                &mut __map,
                $S(tag_wire),
                __first_key,
            )?;
            match __tag {
                $C_each(cold_arms)
            }
        }

        struct __Visitor(bool);

        impl<'de> serde::de::Visitor<'de> for __Visitor {
            type Value = $N(type_name);

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str($S(&expecting))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut __map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                match serde::de::MapAccess::next_key_seed(
                    &mut __map,
                    crate::serde_runtime::TagOrKeySeed($S(tag_wire)),
                )? {
                    std::option::Option::Some(crate::serde_runtime::TagOrKey::Tag) => {
                        match serde::de::MapAccess::next_value::<__Tag>(&mut __map)? {
                            $C_each(fast_arms)
                        }
                    }
                    std::option::Option::Some(crate::serde_runtime::TagOrKey::Other(__k)) => {
                        __decode_cold(__map, __k, self.0)
                    }
                    std::option::Option::None => {
                        std::result::Result::Err(serde::de::Error::missing_field($S(tag_wire)))
                    }
                }
            }
        }

        let __hr = serde::Deserializer::is_human_readable(&deserializer);
        serde::Deserializer::deserialize_map(deserializer, __Visitor(__hr))
    })?;

    Ok((ser_body, de_body))
}

fn emit_adjacent_outer_field(
    tag_wire: &str,
    content_wire: &str,
) -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(RustLang {
        enum __OuterField {
            Tag,
            Content,
        }

        impl<'de> serde::Deserialize<'de> for __OuterField {
            #[inline]
            fn deserialize<D: serde::Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                struct __OuterFieldVisitor;

                impl<'de> serde::de::Visitor<'de> for __OuterFieldVisitor {
                    type Value = __OuterField;

                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("field identifier")
                    }

                    #[inline]
                    fn visit_str<E: serde::de::Error>(
                        self,
                        v: &str,
                    ) -> std::result::Result<Self::Value, E> {
                        match v {
                            $S(tag_wire) => std::result::Result::Ok(__OuterField::Tag),
                            $S(content_wire) => std::result::Result::Ok(__OuterField::Content),
                            _ => std::result::Result::Err(serde::de::Error::unknown_field(
                                v,
                                &[$S(tag_wire), $S(content_wire)],
                            )),
                        }
                    }

                    #[inline]
                    fn visit_bytes<E: serde::de::Error>(
                        self,
                        v: &[u8],
                    ) -> std::result::Result<Self::Value, E> {
                        match std::str::from_utf8(v) {
                            std::result::Result::Ok(s) => self.visit_str(s),
                            std::result::Result::Err(_) => std::result::Result::Err(
                                serde::de::Error::invalid_value(
                                    serde::de::Unexpected::Bytes(v),
                                    &self,
                                ),
                            ),
                        }
                    }
                }

                serde::Deserializer::deserialize_identifier(deserializer, __OuterFieldVisitor)
            }
        }
    })
}

fn emit_adjacent_tagged_serde(
    type_name: &str,
    tag_wire: &str,
    content_wire: &str,
    variants: &[TaggedVariantInfo],
    all_unit: bool,
) -> Result<(CodeBlock, CodeBlock), SigilStitchError> {
    let outer_field_def = emit_adjacent_outer_field(tag_wire, content_wire)?;
    let expecting = format!("adjacently tagged enum {type_name}");

    if all_unit {
        let ser_arms: Vec<CodeBlock> = variants
            .iter()
            .map(|v| emit_unit_variant_ser(type_name, &v.rust_name, tag_wire, &v.wire_value))
            .collect::<Result<_, _>>()?;
        let ser_body = sigil_quote!(RustLang {
            match self {
                $C_each(ser_arms)
            }
        })?;
        let tag_enum_def = emit_tag_enum(variants)?;
        let unit_arms: Vec<CodeBlock> = variants
            .iter()
            .map(|v| {
                sigil_quote!(RustLang {
                    __Tag::$N(&v.tag_ident) => std::result::Result::Ok($N(type_name)::$N(&v.rust_name)),
                })
            })
            .collect::<Result<_, _>>()?;
        let de_body = sigil_quote!(RustLang {
            $C(tag_enum_def)
            $C(outer_field_def)

            struct __Visitor;

            impl<'de> serde::de::Visitor<'de> for __Visitor {
                type Value = $N(type_name);

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str($S(&expecting))
                }

                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut __seq: A,
                ) -> std::result::Result<Self::Value, A::Error> {
                    let __tag = serde::de::SeqAccess::next_element::<__Tag>(&mut __seq)?
                        .ok_or_else(|| serde::de::Error::invalid_length(0usize, &self))?;
                    match __tag {
                        $C_each(unit_arms.clone())
                    }
                }

                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut __map: A,
                ) -> std::result::Result<Self::Value, A::Error> {
                    let mut __tag: std::option::Option<__Tag> = std::option::Option::None;
                    let mut __seen_content = false;
                    while let std::option::Option::Some(__field) =
                        serde::de::MapAccess::next_key::<__OuterField>(&mut __map)?
                    {
                        match __field {
                            __OuterField::Tag => {
                                if __tag.is_some() {
                                    return std::result::Result::Err(
                                        serde::de::Error::duplicate_field($S(tag_wire)),
                                    );
                                }
                                __tag = std::option::Option::Some(
                                    serde::de::MapAccess::next_value::<__Tag>(&mut __map)?,
                                );
                            }
                            __OuterField::Content => {
                                if __seen_content {
                                    return std::result::Result::Err(
                                        serde::de::Error::duplicate_field($S(content_wire)),
                                    );
                                }
                                __seen_content = true;
                                serde::de::MapAccess::next_value::<()>(&mut __map)?;
                            }
                        }
                    }
                    match __tag.ok_or_else(|| serde::de::Error::missing_field($S(tag_wire)))? {
                        $C_each(unit_arms)
                    }
                }
            }

            serde::Deserializer::deserialize_struct(
                deserializer,
                $S(type_name),
                &[$S(tag_wire), $S(content_wire)],
                __Visitor,
            )
        })?;
        return Ok((ser_body, de_body));
    }

    let mut ser_arms = Vec::with_capacity(variants.len());
    let mut seed_arms = Vec::with_capacity(variants.len());
    let mut unit_tag_arms = Vec::new();
    let mut has_non_unit = false;

    for variant in variants {
        let v_name = variant.rust_name.as_str();
        let v_wire = variant.wire_value.as_str();
        let tag_ident = variant.tag_ident.as_str();

        match &variant.shape {
            VariantShape::Unit => {
                ser_arms.push(emit_unit_variant_ser(type_name, v_name, tag_wire, v_wire)?);
                seed_arms.push(sigil_quote!(RustLang {
                    __Tag::$N(tag_ident) => {
                        <() as serde::Deserialize>::deserialize(deserializer)?;
                        std::result::Result::Ok($N(type_name)::$N(v_name))
                    }
                })?);
                unit_tag_arms.push(sigil_quote!(RustLang {
                    __Tag::$N(tag_ident) => std::result::Result::Ok($N(type_name)::$N(v_name)),
                })?);
            }
            VariantShape::InlineStruct { fields, additional } => {
                has_non_unit = true;
                let mut pat_fields = Vec::with_capacity(fields.len());
                let mut payload_struct_fields = Vec::with_capacity(fields.len());
                let mut payload_init_fields = Vec::with_capacity(fields.len());
                let mut init_fields = Vec::with_capacity(fields.len());
                let mut bindings = Vec::with_capacity(fields.len());

                for (i, f) in fields.iter().enumerate() {
                    let slot = format!("__f{i}");
                    pat_fields.push(sigil_quote!(RustLang { $N(&f.rust_name): $N(&slot), })?);
                    payload_struct_fields
                        .push(sigil_quote!(RustLang { $N(&slot): &'a $T(f.field_type.clone()), })?);
                    payload_init_fields.push(sigil_quote!(RustLang { $N(&slot), })?);
                    init_fields.push(sigil_quote!(RustLang { $N(&f.rust_name): $N(&slot), })?);
                    bindings.push(FieldBinding {
                        wire: f.wire.clone(),
                        field_type: f.field_type.clone(),
                        decode_type: f.decode_type.clone(),
                        mode: f.mode,
                        serialize_ref: sigil_quote!(RustLang { self.$N(&slot) })?,
                        access_expr: sigil_quote!(RustLang { self.$N(&slot) })?,
                        slot,
                    });
                }

                let add_binding = additional
                    .as_ref()
                    .map(|val_ty| -> Result<AdditionalBinding, SigilStitchError> {
                        Ok(AdditionalBinding {
                            value_type: val_ty.clone(),
                            serialize_ref: sigil_quote!(RustLang { self.__additional })?,
                            access_expr: sigil_quote!(RustLang { self.__additional })?,
                            slot: "__additional".to_owned(),
                        })
                    })
                    .transpose()?;
                let has_add = add_binding.is_some();
                if let Some(val_ty) = additional {
                    let add_map_ty = type_application(
                        TypeName::qualified("std::collections", "HashMap"),
                        vec![TypeName::primitive("String"), val_ty.clone()],
                    );
                    payload_struct_fields
                        .push(sigil_quote!(RustLang { __additional: &'a $T(add_map_ty), })?);
                    payload_init_fields.push(sigil_quote!(RustLang { __additional })?);
                }
                let inner_ser = emit_serialize_map_body(
                    v_name,
                    &bindings,
                    add_binding.as_ref(),
                    None,
                    "__ser",
                )?;
                ser_arms.push(sigil_quote!(RustLang {
                    Self::$N(v_name) {
                        $C_each(pat_fields)
                        $if(has_add) {
                            additional_properties: __additional,
                        }
                    } => {
                        struct __Payload<'a> {
                            $C_each(payload_struct_fields)
                        }

                        impl serde::Serialize for __Payload<'_> {
                            fn serialize<__S: serde::Serializer>(
                                &self,
                                __ser: __S,
                            ) -> std::result::Result<__S::Ok, __S::Error> {
                                $C(inner_ser)
                            }
                        }

                        let __payload = __Payload {
                            $C_each(payload_init_fields)
                        };
                        let mut __state =
                            serde::Serializer::serialize_struct(serializer, $S(type_name), 2usize)?;
                        serde::ser::SerializeStruct::serialize_field(&mut __state, $S(tag_wire), $S(v_wire))?;
                        serde::ser::SerializeStruct::serialize_field(
                            &mut __state,
                            $S(content_wire),
                            &__payload,
                        )?;
                        serde::ser::SerializeStruct::end(__state)
                    }
                })?);

                let construct = sigil_quote!(RustLang {
                    $N(type_name)::$N(v_name) {
                        $C_each(init_fields)
                        $if(has_add) {
                            additional_properties: __additional,
                        }
                    }
                })?;
                let inner_map = emit_deserialize_map_body(
                    &bindings,
                    add_binding.as_ref(),
                    None,
                    construct.clone(),
                )?;
                let variant_expecting = format!("struct variant {type_name}::{v_name}");
                let inner_de = if add_binding.is_none() {
                    let inner_seq = emit_deserialize_seq_body(&bindings, construct)?;
                    let field_wires: Vec<&str> = bindings.iter().map(|b| b.wire.as_str()).collect();
                    wrap_struct_visitor(
                        type_name,
                        v_name,
                        &field_wires,
                        &variant_expecting,
                        inner_seq,
                        inner_map,
                    )?
                } else {
                    wrap_map_visitor(type_name, &variant_expecting, inner_map)?
                };
                seed_arms.push(sigil_quote!(RustLang {
                    __Tag::$N(tag_ident) => {
                        $C(inner_de)
                    }
                })?);
            }
            VariantShape::Tuple { payload_type, .. } => {
                has_non_unit = true;
                ser_arms.push(sigil_quote!(RustLang {
                    Self::$N(v_name)(__inner) => {
                        let mut __state =
                            serde::Serializer::serialize_struct(serializer, $S(type_name), 2usize)?;
                        serde::ser::SerializeStruct::serialize_field(&mut __state, $S(tag_wire), $S(v_wire))?;
                        serde::ser::SerializeStruct::serialize_field(&mut __state, $S(content_wire), __inner)?;
                        serde::ser::SerializeStruct::end(__state)
                    }
                })?);
                seed_arms.push(sigil_quote!(RustLang {
                    __Tag::$N(tag_ident) => {
                        <$T(payload_type.clone()) as serde::Deserialize>::deserialize(deserializer)
                            .map($N(type_name)::$N(v_name))
                    }
                })?);
            }
        }
    }

    let ser_body = sigil_quote!(RustLang {
        match self {
            $C_each(ser_arms)
        }
    })?;

    let tag_enum_def = emit_tag_enum(variants)?;
    let missing_content_branch = if unit_tag_arms.is_empty() {
        sigil_quote!(RustLang {
            std::result::Result::Err(serde::de::Error::missing_field($S(content_wire)))
        })?
    } else if !has_non_unit {
        sigil_quote!(RustLang {
            match __tag {
                $C_each(unit_tag_arms.clone())
            }
        })?
    } else {
        sigil_quote!(RustLang {
            match __tag {
                $C_each(unit_tag_arms.clone())
                _ => std::result::Result::Err(serde::de::Error::missing_field($S(content_wire))),
            }
        })?
    };

    let visit_seq_body = if unit_tag_arms.is_empty() {
        sigil_quote!(RustLang {
            let __tag = serde::de::SeqAccess::next_element::<__Tag>(&mut __seq)?
                .ok_or_else(|| serde::de::Error::invalid_length(0usize, &self))?;
            serde::de::SeqAccess::next_element_seed(&mut __seq, __PayloadSeed(__tag))?
                .ok_or_else(|| serde::de::Error::invalid_length(1usize, &self))
        })?
    } else {
        sigil_quote!(RustLang {
            let __tag = serde::de::SeqAccess::next_element::<__Tag>(&mut __seq)?
                .ok_or_else(|| serde::de::Error::invalid_length(0usize, &self))?;
            match __tag {
                $C_each(unit_tag_arms)
                _ => serde::de::SeqAccess::next_element_seed(&mut __seq, __PayloadSeed(__tag))?
                    .ok_or_else(|| serde::de::Error::invalid_length(1usize, &self)),
            }
        })?
    };

    let de_body = sigil_quote!(RustLang {
        $C(tag_enum_def)
        $C(outer_field_def)

        struct __PayloadSeed(__Tag);

        impl<'de> serde::de::DeserializeSeed<'de> for __PayloadSeed {
            type Value = $N(type_name);

            fn deserialize<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> std::result::Result<Self::Value, D::Error> {
                match self.0 {
                    $C_each(seed_arms)
                }
            }
        }

        #[cold]
        #[inline(never)]
        fn __decode_cold<'de, A: serde::de::MapAccess<'de>>(
            mut __map: A,
            __hr: bool,
        ) -> std::result::Result<$N(type_name), A::Error> {
            let __buffered = serde::de::MapAccess::next_value::<crate::serde_runtime::BufValue<'de>>(
                &mut __map,
            )?;
            let mut __tag: std::option::Option<__Tag> = std::option::Option::None;
            while let std::option::Option::Some(__field) =
                serde::de::MapAccess::next_key::<__OuterField>(&mut __map)?
            {
                match __field {
                    __OuterField::Tag => {
                        if __tag.is_some() {
                            return std::result::Result::Err(serde::de::Error::duplicate_field(
                                $S(tag_wire),
                            ));
                        }
                        __tag = std::option::Option::Some(serde::de::MapAccess::next_value::<__Tag>(
                            &mut __map,
                        )?);
                    }
                    __OuterField::Content => {
                        return std::result::Result::Err(serde::de::Error::duplicate_field(
                            $S(content_wire),
                        ));
                    }
                }
            }
            let __tag = __tag.ok_or_else(|| serde::de::Error::missing_field($S(tag_wire)))?;
            serde::de::DeserializeSeed::deserialize(
                __PayloadSeed(__tag),
                crate::serde_runtime::BufDeserializer::<A::Error>::new(__buffered, __hr),
            )
        }

        struct __Visitor(bool);

        impl<'de> serde::de::Visitor<'de> for __Visitor {
            type Value = $N(type_name);

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str($S(&expecting))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut __seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                $C(visit_seq_body)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut __map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                match serde::de::MapAccess::next_key::<__OuterField>(&mut __map)? {
                    std::option::Option::Some(__OuterField::Tag) => {
                        let __tag = serde::de::MapAccess::next_value::<__Tag>(&mut __map)?;
                        let mut __value: std::option::Option<Self::Value> = std::option::Option::None;
                        while let std::option::Option::Some(__field) =
                            serde::de::MapAccess::next_key::<__OuterField>(&mut __map)?
                        {
                            match __field {
                                __OuterField::Tag => {
                                    return std::result::Result::Err(
                                        serde::de::Error::duplicate_field($S(tag_wire)),
                                    );
                                }
                                __OuterField::Content => {
                                    if __value.is_some() {
                                        return std::result::Result::Err(
                                            serde::de::Error::duplicate_field($S(content_wire)),
                                        );
                                    }
                                    __value = std::option::Option::Some(
                                        serde::de::MapAccess::next_value_seed(
                                            &mut __map,
                                            __PayloadSeed(__tag),
                                        )?,
                                    );
                                }
                            }
                        }
                        match __value {
                            std::option::Option::Some(__v) => std::result::Result::Ok(__v),
                            std::option::Option::None => $C(missing_content_branch),
                        }
                    }
                    std::option::Option::Some(__OuterField::Content) => {
                        __decode_cold(__map, self.0)
                    }
                    std::option::Option::None => {
                        std::result::Result::Err(serde::de::Error::missing_field($S(tag_wire)))
                    }
                }
            }
        }

        let __hr = serde::Deserializer::is_human_readable(&deserializer);
        serde::Deserializer::deserialize_struct(
            deserializer,
            $S(type_name),
            &[$S(tag_wire), $S(content_wire)],
            __Visitor(__hr),
        )
    })?;

    Ok((ser_body, de_body))
}

fn emit_tag_enum(variants: &[TaggedVariantInfo]) -> Result<CodeBlock, SigilStitchError> {
    let wire_arms: Vec<CodeBlock> = variants
        .iter()
        .map(|v| {
            sigil_quote!(RustLang {
                $S(&v.wire_value) => std::result::Result::Ok(__Tag::$N(&v.tag_ident)),
            })
        })
        .collect::<Result<_, _>>()?;
    let expected_values: Vec<&str> = variants.iter().map(|v| v.wire_value.as_str()).collect();

    sigil_quote!(RustLang {
        #[derive(Clone, Copy)]
        enum __Tag {
            $for(v in variants) {
                $N(&v.tag_ident),
            }
        }

        impl<'de> serde::Deserialize<'de> for __Tag {
            #[inline]
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                struct __TagVisitor;

                impl<'de> serde::de::Visitor<'de> for __TagVisitor {
                    type Value = __Tag;

                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("variant identifier")
                    }

                    #[inline]
                    fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                        match v {
                            $C_each(wire_arms)
                            _ => std::result::Result::Err(serde::de::Error::unknown_variant(
                                v,
                                &[$for(w in &expected_values; separator = ", ") { $S(*w) }],
                            )),
                        }
                    }

                    #[inline]
                    fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> std::result::Result<Self::Value, E> {
                        match std::str::from_utf8(v) {
                            std::result::Result::Ok(s) => self.visit_str(s),
                            std::result::Result::Err(_) => std::result::Result::Err(serde::de::Error::invalid_value(
                                serde::de::Unexpected::Bytes(v),
                                &self,
                            )),
                        }
                    }
                }

                serde::Deserializer::deserialize_identifier(deserializer, __TagVisitor)
            }
        }
    })
}
