//! Typed untagged unions with enum-aware, policy-controlled deserialization.

use heck::{ToPascalCase, ToSnakeCase};
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::{TypeName, sigil_quote};
use sigil_stitch::spec::{
    annotation_spec::AnnotationSpec,
    closed_sum_case_spec::ClosedSumCaseSpec,
    closed_sum_spec::ClosedSumSpec,
    file_spec::FileSpec,
    fun_spec::FunSpec,
    import_spec::ImportSpec,
    modifiers::{DeclarationContext, Visibility},
    parameter_spec::ParameterSpec,
    where_spec::GenericParamSpec,
};

use crate::generators::type_application;
use crate::generators::union_match::{JsonShape, UnionMemberMatch, plan_members};
use crate::generators::union_wire::UnionWirePlan;
use crate::ir::types::{IrSchema, IrSpec, IrUnion};

use super::config::{ExtraDeriveConfig, RustGeneratorConfig, RustMapType, UntaggedUnionStrategy};
use super::emit_models::{build_utoipa_one_of_impl, union_variant_name};
use super::matching::MatchPlan;
use super::model_serde::{SerdeSupportUsage, union_map::IntegerMap, union_object};
use super::tagged_wire::TaggedWirePlans;

pub(super) fn emit_union(
    schema: &IrSchema,
    union: &IrUnion,
    extra: Option<&ExtraDeriveConfig>,
    config: &RustGeneratorConfig,
    ir: &IrSpec,
    wire_plans: &TaggedWirePlans<'_>,
    usage: &mut SerdeSupportUsage,
) -> Result<FileSpec, SigilStitchError> {
    let name = schema.name.to_pascal_case();
    let raw = config.untagged_union_strategy == UntaggedUnionStrategy::Raw;
    let utoipa = config.utoipa.as_ref().is_some_and(|utoipa| utoipa.enabled);
    let variants: Vec<_> = if raw {
        vec![(
            "Raw".to_string(),
            TypeName::qualified("serde_json", "Value"),
        )]
    } else {
        union
            .members
            .iter()
            .enumerate()
            .map(|(index, member)| {
                usage.note_type(member);
                (
                    union_variant_name(member, index),
                    config.map_type.model_type(member, ir),
                )
            })
            .collect()
    };

    let mut sum = ClosedSumSpec::builder(&name)
        .visibility(Visibility::Public)
        .annotate(derives(extra, raw, utoipa))
        .annotate(AnnotationSpec::new("serde").arg("untagged"));
    if let Some(description) = &schema.description {
        for line in description.lines() {
            sum = sum.doc(line);
        }
    }
    for (variant, payload) in &variants {
        sum = sum.add_case(ClosedSumCaseSpec::positional(
            variant,
            vec![payload.clone()],
        )?);
    }
    let mut file = FileSpec::builder(&format!("{}.rs", schema.name.to_snake_case()))
        .add_import(ImportSpec::named("serde", "Serialize"))
        .add_closed_sum(sum.build()?);

    if raw {
        file = file.add_import(ImportSpec::named("serde", "Deserialize"));
    }

    if !raw {
        let mut matching = MatchPlan::with_wire(wire_plans);
        let callback = |name: &str| matching.named_override(name);
        let mut members = plan_members(
            &union.members,
            ir,
            Some(&schema.name),
            MatchPlan::policy(&callback),
        );
        // Lowering can move null alternatives out of the model member list.
        // Only join by source index when authored and model indices align.
        if let Some(plan) = wire_plans.authored(&schema.name)
            && plan.branches().len() == union.members.len()
        {
            for member in &mut members {
                refine_required_string_literals(plan, member);
            }
        }
        let keys = union_object::Keys::for_members(&members, ir);
        let map = IntegerMap::plan(&members, variants.len(), ir, config.map_type);
        let strict = config.untagged_union_strategy == UntaggedUnionStrategy::Strict;
        let ambiguous = format!("ambiguous untagged union {name}: multiple concrete members match");
        let unmatched = format!("value does not match any member of untagged union {name}");
        let mut selection = Vec::new();
        for member in &members {
            let condition =
                if let (Some(keys), JsonShape::Object(properties)) = (&keys, &member.shape) {
                    for property in properties {
                        matching.register(&property.shape, ir);
                    }
                    keys.condition(member, &matching)?
                } else if let Some(map) = &map {
                    map.condition(member.source_index)?
                } else {
                    matching.register(&member.shape, ir);
                    matching.condition(&member.shape, sigil_quote!(RustLang { &candidate })?)?
                };
            let index = member.source_index;
            selection.push(if strict && !member.fallback {
                sigil_quote!(RustLang {
                    if $C(condition) {
                        if selected.is_some() { return Err(serde::de::Error::custom($S(&ambiguous))); }
                        selected = Some($L(index.to_string()));
                    }
                })?
            } else {
                sigil_quote!(RustLang {
                    if selected.is_none() && $C(condition) {
                        selected = Some($L(index.to_string()));
                    }
                })?
            });
        }
        let read = if let Some(keys) = &keys {
            usage.union_fields = true;
            keys.read(&unmatched, sigil_quote!(RustLang { None })?)?
        } else if let Some(map) = &map {
            usage.union_map = true;
            map.read(&unmatched)?
        } else if config.map_type != RustMapType::HashMap {
            usage.ordered_union_value = true;
            sigil_quote!(RustLang {
                let candidate = serde::de::DeserializeSeed::deserialize(crate::serde_runtime::UNION_VALUE, deserializer)?;
            })?
        } else {
            sigil_quote!(RustLang {
                let candidate = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
            })?
        };
        let body = sigil_quote!(RustLang {
            $C(read)
            $if(matching.is_recursive()) {
                let memo = &mut std::collections::HashMap::new();
            }
            let mut selected = None;
            $C_each(selection)
            match selected {
                $for((index, (variant, payload)) in variants.iter().enumerate()) {
                    $if(map.is_some()) {
                        Some($L(index.to_string())) => Ok(Self::$N(variant)($T(payload.clone()) { additional_properties })),
                    } $else {
                        Some($L(index.to_string())) => $if(keys.is_some()) {
                            crate::serde_runtime::decode_union_fields(names, fields)
                        } $else { serde_json::from_value::<$T(payload.clone())>(candidate) }
                            .map(Self::$N(variant))
                            .map_err(serde::de::Error::custom),
                    }
                }
                _ => Err(serde::de::Error::custom($S(unmatched))),
            }
        })?;
        // TypeArgument has no lifetime variant in sigil-stitch 0.7.5. Keep
        // only that atomic lifetime raw; the trait application stays semantic.
        let deserializer = type_application(
            TypeName::qualified("serde", "Deserializer"),
            vec![TypeName::raw("'de")],
        );
        let method = FunSpec::builder("deserialize")
            .add_generic_param(GenericParamSpec::single("D")?.with_bound(deserializer)?)
            .add_param(ParameterSpec::of("deserializer", TypeName::primitive("D")))
            .returns(vec![type_application(
                TypeName::primitive("Result"),
                vec![
                    TypeName::primitive("Self"),
                    TypeName::qualified("D", "Error"),
                ],
            )])
            .body(body)
            .build()?
            .emit(&Rust::new(), DeclarationContext::Member)?;
        // sigil-stitch has no trait-implementation spec. The method itself is
        // a FunSpec; the impl boundary is a structured quoted fragment.
        file = file.add_code(sigil_quote!(RustLang {
            impl<'de> serde::Deserialize<'de> for $N(&name) {
                $C(method)
            }
        })?);
        for function in matching.functions(ir)? {
            file = file.add_function(function);
        }
    }

    if utoipa {
        let payloads: Vec<_> = variants.into_iter().map(|(_, payload)| payload).collect();
        file = file.add_code(build_utoipa_one_of_impl(&name, &payloads)?);
    }
    file.build()
}

/// Recover the authored value where the ordinary payload model keeps only a
/// required string. Other predicates, member order, and codecs stay unchanged.
fn refine_required_string_literals(plan: &UnionWirePlan<'_>, member: &mut UnionMemberMatch) {
    let (JsonShape::Object(properties) | JsonShape::ObjectWithAdditional { properties, .. }) =
        &mut member.shape
    else {
        return;
    };
    for property in properties {
        if property.required
            && property.shape == JsonShape::String
            && let Some(literal) =
                plan.required_string_literal(member.source_index, &property.wire_name)
        {
            property.shape = JsonShape::Literal(serde_json::Value::String(literal));
        }
    }
}

fn derives(extra: Option<&ExtraDeriveConfig>, raw: bool, utoipa: bool) -> AnnotationSpec {
    let mut names = vec!["Debug", "Clone", "Serialize"];
    if raw {
        names.push("Deserialize");
    }
    if let Some(extra) = extra {
        for derive in &extra.derives {
            // Serde traits are owned here, whether requested with their short
            // name or fully qualified. In typed mode Deserialize is manual.
            let path = derive.strip_prefix("::").unwrap_or(derive);
            let canonical = path.strip_prefix("serde::").unwrap_or(path);
            if canonical == "Deserialize" || names.contains(&canonical) {
                continue;
            }
            if utoipa && matches!(path, "utoipa::ToSchema" | "ToSchema") {
                // The integration owns a manual schema implementation for
                // typed unions and raw wrappers alike.
                continue;
            }
            names.push(derive);
        }
    }
    AnnotationSpec::new("derive").args(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generators::union_match::plan_union_members;
    use crate::ir::types::{IrPrimitive, IrSchemaKind, IrTypeExpr};
    use sigil_stitch::assert_rendered;

    fn fixture() -> IrSpec {
        crate::ir::lower::lower(
            crate::parser::parse_content_yaml(include_str!(
                "../../../../tests/fixtures/valid/union-selection.yaml"
            ))
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn serde_derives_do_not_conflict_with_the_manual_trait_implementation() {
        let extra = ExtraDeriveConfig {
            derives: vec![
                "Deserialize".into(),
                "serde::Deserialize".into(),
                "serde::Serialize".into(),
                "::serde::Deserialize".into(),
                "::serde::Serialize".into(),
                "utoipa::ToSchema".into(),
                "::utoipa::ToSchema".into(),
                "PartialEq".into(),
            ],
            ..Default::default()
        };
        assert_rendered!(
            Rust::new(),
            derives(Some(&extra), false, true)
                .emit(&Rust::new())
                .unwrap(),
            "#[derive(Debug, Clone, Serialize, PartialEq)]\n",
        );
        assert_rendered!(
            Rust::new(),
            derives(Some(&extra), true, true)
                .emit(&Rust::new())
                .unwrap(),
            "#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]\n",
        );
    }

    #[test]
    fn nested_finite_metadata_keeps_the_inner_null_exclusion() {
        let mut ir = fixture();
        let inner = IrTypeExpr::ScalarEnum {
            representation: Box::new(IrTypeExpr::Nullable(Box::new(IrTypeExpr::Primitive(
                IrPrimitive::Integer,
            )))),
            representation_is_constraint: true,
            representation_nullable: false,
            values: vec![1.into()],
        };
        let outer = IrTypeExpr::ScalarEnum {
            representation: Box::new(inner),
            representation_is_constraint: true,
            representation_nullable: false,
            values: vec![1.into(), serde_json::Value::Null],
        };
        let IrSchemaKind::Object(object) = &mut ir.schemas.get_mut("NumericOne").unwrap().kind
        else {
            panic!("numeric member");
        };
        object.properties.get_mut("revision").unwrap().type_expr = outer;
        let members = plan_union_members(
            "Choice",
            match &ir.schemas["Choice"].kind {
                IrSchemaKind::Union(union) => union,
                _ => panic!("untagged choice"),
            },
            &ir,
        );
        let crate::generators::union_match::JsonShape::Object(properties) = &members[0].shape
        else {
            panic!("object guard");
        };
        // The inner finite guard remains a conjunct, not merely the outer
        // primitive representation plus its broader [1, null] enum.
        let revision = &properties
            .iter()
            .find(|property| property.wire_name == "revision")
            .unwrap()
            .shape;
        let crate::generators::union_match::JsonShape::AllOf(shapes) = revision else {
            panic!("nested constraints remain intersected");
        };
        assert!(
            shapes.contains(&crate::generators::union_match::JsonShape::Literal(
                1.into()
            ))
        );
    }
}
