//! Cycle-safe manual `utoipa::PartialSchema` and `utoipa::ToSchema` emitters
//! for custom-Serde structs (`additionalProperties`, `allOf`) and tagged unions.
//!
//! Standalone named schema references emit `$ref` via
//! `utoipa::openapi::Ref::from_schema_name` and register their targets in
//! `ToSchema::schemas` with duplicate/cycle guards so self-referential and
//! mutually recursive models never overflow the stack.

use std::collections::HashSet;

use heck::ToPascalCase;
use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::{TypeName, sigil_quote};
use sigil_stitch::spec::{
    fun_spec::FunSpec, modifiers::DeclarationContext, parameter_spec::ParameterSpec,
};

use crate::generators::type_application;
use crate::ir::types::{IrObject, IrSchemaKind, IrSpec, IrTaggedUnion, IrTypeExpr};

use super::TaggingForm;
use crate::generators::rust::common::config::RustGeneratorConfig;
use crate::generators::rust::common::emit_models::{
    AliasRepresentation, alias_representation, build_utoipa_schema_pair, resolve_object,
    rust_model_type,
};

/// Collects referenced standalone `ToSchema` types while building `PartialSchema`
/// expressions so `ToSchema::schemas` registers every `$ref` target safely.
struct SchemaRefCollector<'a> {
    self_schema_name: &'a str,
    ir: &'a IrSpec,
    config: &'a RustGeneratorConfig,
    visiting_aliases: HashSet<&'a str>,
    seen_refs: HashSet<String>,
    referenced: Vec<(String, TypeName)>,
}

impl<'a> SchemaRefCollector<'a> {
    fn new(self_schema_name: &'a str, ir: &'a IrSpec, config: &'a RustGeneratorConfig) -> Self {
        Self {
            self_schema_name,
            ir,
            config,
            visiting_aliases: HashSet::new(),
            seen_refs: HashSet::new(),
            referenced: Vec::new(),
        }
    }

    fn expr_schema(
        &mut self,
        expr: &'a IrTypeExpr,
        nullable: bool,
    ) -> Result<CodeBlock, SigilStitchError> {
        match expr {
            IrTypeExpr::Nullable(inner) => self.expr_schema(inner, true),
            IrTypeExpr::ScalarEnum {
                representation,
                representation_nullable,
                ..
            } => self.expr_schema(representation, nullable || *representation_nullable),
            IrTypeExpr::Named(name) => self.named_schema(name, nullable),
            IrTypeExpr::Array(item) => {
                let item_schema = self.expr_schema(item, false)?;
                let array = sigil_quote!(RustLang {
                    utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::Array(
                        utoipa::openapi::schema::ArrayBuilder::new()
                            .items($C(item_schema))
                            .build()
                    ))
                })?;
                wrap_nullable_schema(array, nullable)
            }
            IrTypeExpr::Map(val) => {
                let val_schema = self.expr_schema(val, false)?;
                let map = sigil_quote!(RustLang {
                    utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::Object(
                        utoipa::openapi::schema::ObjectBuilder::new()
                            .additional_properties(std::option::Option::Some($C(val_schema)))
                            .build()
                    ))
                })?;
                wrap_nullable_schema(map, nullable)
            }
            IrTypeExpr::Union(members) => {
                let items: Vec<CodeBlock> = members
                    .iter()
                    .map(|m| self.expr_schema(m, false))
                    .collect::<Result<_, _>>()?;
                let union = sigil_quote!(RustLang {
                    utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::OneOf(
                        utoipa::openapi::schema::OneOfBuilder::new()
                            $for(item in &items) {
                                .item($C(item.clone()))
                            }
                            .build()
                    ))
                })?;
                wrap_nullable_schema(union, nullable)
            }
            IrTypeExpr::Primitive(_)
            | IrTypeExpr::StringLiteral(_)
            | IrTypeExpr::StringEnum(_)
            | IrTypeExpr::Any => {
                let base_ty = rust_model_type(expr);
                let target_ty = if nullable {
                    TypeName::optional(base_ty)
                } else {
                    base_ty
                };
                sigil_quote!(RustLang {
                    <$T(target_ty) as utoipa::PartialSchema>::schema()
                })
            }
        }
    }

    fn named_schema(
        &mut self,
        name: &'a str,
        nullable: bool,
    ) -> Result<CodeBlock, SigilStitchError> {
        let Some(schema) = self.ir.schemas.get(name) else {
            let base_ty = TypeName::qualified("super", &name.to_pascal_case());
            let target_ty = if nullable {
                TypeName::optional(base_ty)
            } else {
                base_ty
            };
            return sigil_quote!(RustLang {
                <$T(target_ty) as utoipa::PartialSchema>::schema()
            });
        };

        let is_standalone = match &schema.kind {
            IrSchemaKind::Alias(inner) => match alias_representation(schema, inner, self.config) {
                AliasRepresentation::Newtype => true,
                AliasRepresentation::TypeAlias | AliasRepresentation::Suppressed => {
                    if self.visiting_aliases.insert(name) {
                        let res = self.expr_schema(inner, nullable);
                        self.visiting_aliases.remove(name);
                        return res;
                    }
                    false
                }
            },
            IrSchemaKind::Object(_)
            | IrSchemaKind::Enum(_)
            | IrSchemaKind::TaggedUnion(_)
            | IrSchemaKind::Union(_)
            | IrSchemaKind::Intersection(_) => true,
        };

        let pascal = schema.name.to_pascal_case();
        if !is_standalone {
            let base_ty = TypeName::qualified("super", &pascal);
            let target_ty = if nullable {
                TypeName::optional(base_ty)
            } else {
                base_ty
            };
            return sigil_quote!(RustLang {
                <$T(target_ty) as utoipa::PartialSchema>::schema()
            });
        }

        if schema.name != self.self_schema_name && self.seen_refs.insert(pascal.clone()) {
            self.referenced
                .push((pascal.clone(), TypeName::qualified("super", &pascal)));
        }

        let ref_expr = sigil_quote!(RustLang {
            utoipa::openapi::RefOr::Ref(utoipa::openapi::Ref::from_schema_name($S(&pascal)))
        })?;
        wrap_nullable_schema(ref_expr, nullable)
    }

    fn build_object_schema(
        &mut self,
        obj: &'a IrObject,
        extra_tag_prop: Option<&str>,
    ) -> Result<CodeBlock, SigilStitchError> {
        let mut prop_clauses =
            Vec::with_capacity(usize::from(extra_tag_prop.is_some()) + obj.properties.len());
        if let Some(tag_wire) = extra_tag_prop {
            prop_clauses.push(sigil_quote!(RustLang {
                .property($S(tag_wire), <String as utoipa::PartialSchema>::schema())
                .required($S(tag_wire))
            })?);
        }
        for (wire, prop) in &obj.properties {
            if extra_tag_prop == Some(wire.as_str()) {
                continue;
            }
            let prop_schema = self.expr_schema(&prop.type_expr, prop.nullable)?;
            let required = prop.required;
            prop_clauses.push(sigil_quote!(RustLang {
                .property($S(wire), $C(prop_schema))
                $if(required) {
                    .required($S(wire))
                }
            })?);
        }
        let additional_clause = obj
            .additional_properties
            .as_ref()
            .map(|add_expr| {
                let add_schema = self.expr_schema(add_expr, false)?;
                sigil_quote!(RustLang {
                    .additional_properties(std::option::Option::Some($C(add_schema)))
                })
            })
            .transpose()?;

        sigil_quote!(RustLang {
            utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::Object(
                utoipa::openapi::schema::ObjectBuilder::new()
                    $for(clause in &prop_clauses) {
                        $C(clause.clone())
                    }
                    $if(additional_clause.is_some()) {
                        $C(additional_clause.unwrap())
                    }
                    .build()
            ))
        })
    }

    fn build_schemas_method(&self) -> Result<Option<CodeBlock>, SigilStitchError> {
        if self.referenced.is_empty() {
            return Ok(None);
        }
        let pushes: Vec<CodeBlock> = self
            .referenced
            .iter()
            .map(|(pascal, ty)| {
                let not_present = sigil_quote!(RustLang {
                    !schemas.iter().any(|(n, _)| n.as_str() == $S(pascal))
                })?;
                sigil_quote!(RustLang {
                    if $C(not_present) {
                        schemas.push((
                            std::string::String::from($S(pascal)),
                            <$T(ty.clone()) as utoipa::PartialSchema>::schema(),
                        ));
                        <$T(ty.clone()) as utoipa::ToSchema>::schemas(schemas);
                    }
                })
            })
            .collect::<Result<_, _>>()?;

        // sigil-stitch TypeName cannot express a mutable reference to a generic tuple Vec.
        let param_ty = TypeName::raw(
            "&mut std::vec::Vec<(std::string::String, utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>)>",
        );
        let method = FunSpec::builder("schemas")
            .add_param(ParameterSpec::of("schemas", param_ty))
            .body(sigil_quote!(RustLang {
                $C_each(pushes)
            })?)
            .build()?
            .emit(&Rust::new(), DeclarationContext::Member)?;
        Ok(Some(method))
    }
}

fn wrap_nullable_schema(inner: CodeBlock, nullable: bool) -> Result<CodeBlock, SigilStitchError> {
    if !nullable {
        return Ok(inner);
    }
    sigil_quote!(RustLang {
        utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::OneOf(
            utoipa::openapi::schema::OneOfBuilder::new()
                .item($C(inner))
                .item(
                    utoipa::openapi::schema::ObjectBuilder::new()
                        .schema_type(utoipa::openapi::schema::Type::Null)
                        .build()
                )
                .build()
        ))
    })
}

fn build_schema_method(body: CodeBlock) -> Result<CodeBlock, SigilStitchError> {
    FunSpec::builder("schema")
        .returns(vec![type_application(
            TypeName::qualified("utoipa::openapi", "RefOr"),
            vec![TypeName::qualified("utoipa::openapi::schema", "Schema")],
        )])
        .body(body)
        .build()?
        .emit(&Rust::new(), DeclarationContext::Member)
}

pub(super) fn build_utoipa_object_impl(
    schema_name: &str,
    type_name: &str,
    obj: &IrObject,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
) -> Result<CodeBlock, SigilStitchError> {
    let mut collector = SchemaRefCollector::new(schema_name, ir, config);
    let body = collector.build_object_schema(obj, None)?;
    let schema_method = build_schema_method(body)?;
    let schemas_method = collector.build_schemas_method()?;
    build_utoipa_schema_pair(type_name, schema_method, schemas_method)
}

pub(super) fn build_utoipa_all_of_impl(
    schema_name: &str,
    type_name: &str,
    members: &[IrTypeExpr],
    ir: &IrSpec,
    config: &RustGeneratorConfig,
) -> Result<CodeBlock, SigilStitchError> {
    let mut collector = SchemaRefCollector::new(schema_name, ir, config);
    let items: Vec<CodeBlock> = members
        .iter()
        .map(|member| collector.expr_schema(member, false))
        .collect::<Result<_, _>>()?;
    let body = sigil_quote!(RustLang {
        utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::AllOf(
            utoipa::openapi::schema::AllOfBuilder::new()
                $for(item in &items) {
                    .item($C(item.clone()))
                }
                .build()
        ))
    })?;
    let schema_method = build_schema_method(body)?;
    let schemas_method = collector.build_schemas_method()?;
    build_utoipa_schema_pair(type_name, schema_method, schemas_method)
}

pub(super) fn build_utoipa_tagged_union_impl(
    schema_name: &str,
    type_name: &str,
    tu: &IrTaggedUnion,
    tagging: TaggingForm<'_>,
    utoipa_enabled: bool,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
) -> Result<CodeBlock, SigilStitchError> {
    let mut collector = SchemaRefCollector::new(schema_name, ir, config);
    let items: Vec<CodeBlock> = tu
        .variants
        .iter()
        .map(|variant| {
            if utoipa_enabled {
                collector.expr_schema(&variant.content_type, false)
            } else if let Some(obj) = resolve_object(&variant.content_type, ir) {
                match tagging {
                    TaggingForm::Internal => {
                        collector.build_object_schema(obj, Some(&tu.discriminator_field))
                    }
                    TaggingForm::Adjacent { content_field } => {
                        if obj.properties.is_empty() && obj.additional_properties.is_none() {
                            sigil_quote!(RustLang {
                                utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::Object(
                                    utoipa::openapi::schema::ObjectBuilder::new()
                                        .property($S(&tu.discriminator_field), <String as utoipa::PartialSchema>::schema())
                                        .required($S(&tu.discriminator_field))
                                        .build()
                                ))
                            })
                        } else {
                            let inner = collector.build_object_schema(obj, None)?;
                            sigil_quote!(RustLang {
                                utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::Object(
                                    utoipa::openapi::schema::ObjectBuilder::new()
                                        .property($S(&tu.discriminator_field), <String as utoipa::PartialSchema>::schema())
                                        .required($S(&tu.discriminator_field))
                                        .property($S(content_field), $C(inner))
                                        .required($S(content_field))
                                        .build()
                                ))
                            })
                        }
                    }
                }
            } else {
                match tagging {
                    TaggingForm::Internal => collector.expr_schema(&variant.content_type, false),
                    TaggingForm::Adjacent { content_field } => {
                        let inner = collector.expr_schema(&variant.content_type, false)?;
                        sigil_quote!(RustLang {
                            utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::Object(
                                utoipa::openapi::schema::ObjectBuilder::new()
                                    .property($S(&tu.discriminator_field), <String as utoipa::PartialSchema>::schema())
                                    .required($S(&tu.discriminator_field))
                                    .property($S(content_field), $C(inner))
                                    .required($S(content_field))
                                    .build()
                            ))
                        })
                    }
                }
            }
        })
        .collect::<Result<_, _>>()?;

    let body = sigil_quote!(RustLang {
        utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::OneOf(
            utoipa::openapi::schema::OneOfBuilder::new()
                $for(item in &items) {
                    .item($C(item.clone()))
                }
                .build()
        ))
    })?;
    let schema_method = build_schema_method(body)?;
    let schemas_method = collector.build_schemas_method()?;
    build_utoipa_schema_pair(type_name, schema_method, schemas_method)
}
