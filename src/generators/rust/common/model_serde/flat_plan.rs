//! Recursive flat-record planning for disjoint `allOf` intersections and
//! internally tagged tuple payloads.

use std::collections::HashSet;

use heck::ToPascalCase;
use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::{TypeName, sigil_quote};

use crate::ir::types::{IrIntersection, IrObject, IrSchema, IrSchemaKind, IrTypeExpr};

use super::ModelSerdeContext;
use super::record_codec::{AdditionalBinding, FieldBinding};
use crate::generators::rust::common::emit_models::{AliasRepresentation, alias_representation};
use crate::generators::rust::common::field_names::FieldNames;
use crate::generators::rust::common::record_shape::{property_kind, shared_nullable_record};

enum MemberTree {
    Object {
        type_name: TypeName,
        fields: Vec<(String, String)>,
        additional_slot: Option<String>,
    },
    Intersection {
        type_name: TypeName,
        members: Vec<(String, MemberTree)>,
    },
    Newtype {
        type_name: TypeName,
        inner: Box<MemberTree>,
    },
}

impl MemberTree {
    fn to_construct_expr(&self) -> Result<CodeBlock, SigilStitchError> {
        match self {
            Self::Object {
                type_name,
                fields,
                additional_slot,
            } => {
                let has_add = additional_slot.is_some();
                let add_slot = additional_slot.as_deref().unwrap_or("");
                sigil_quote!(RustLang {
                    $T(type_name.clone()) {
                        $for((field_name, slot) in fields) {
                            $N(field_name): $N(slot),
                        }
                        $if(has_add) {
                            additional_properties: $N(add_slot),
                        }
                    }
                })
            }
            Self::Intersection { type_name, members } => {
                let member_inits: Vec<CodeBlock> = members
                    .iter()
                    .map(|(field_name, tree)| {
                        let expr = tree.to_construct_expr()?;
                        sigil_quote!(RustLang { $N(field_name): $C(expr), })
                    })
                    .collect::<Result<_, _>>()?;
                sigil_quote!(RustLang {
                    $T(type_name.clone()) {
                        $C_each(member_inits)
                    }
                })
            }
            Self::Newtype { type_name, inner } => {
                let inner_expr = inner.to_construct_expr()?;
                sigil_quote!(RustLang {
                    $T(type_name.clone())($C(inner_expr))
                })
            }
        }
    }
}

pub(super) struct FlatRecordPlan {
    pub(super) fields: Vec<FieldBinding>,
    pub(super) additional: Option<AdditionalBinding>,
    root: MemberTree,
}

impl FlatRecordPlan {
    pub(super) fn for_intersection(
        type_name: &str,
        inter: &IrIntersection,
        member_fields: &[(String, TypeName)],
        root_access: CodeBlock,
        ctx: &ModelSerdeContext<'_>,
    ) -> Result<Option<Self>, SigilStitchError> {
        let mut builder = FlatRecordBuilder::new(None, ctx);
        let mut members = Vec::with_capacity(inter.members.len());
        for (member_expr, (field_name, _)) in inter.members.iter().zip(member_fields) {
            let member_access = sigil_quote!(RustLang { $C(root_access.clone()).$N(field_name) })?;
            let Some(tree) = builder.resolve_expr(member_expr, member_access)? else {
                return Ok(None);
            };
            members.push((field_name.clone(), tree));
        }
        Ok(Some(Self {
            fields: builder.fields,
            additional: builder.additional,
            root: MemberTree::Intersection {
                type_name: TypeName::primitive(type_name),
                members,
            },
        }))
    }

    pub(super) fn for_expr(
        expr: &IrTypeExpr,
        root_access: CodeBlock,
        forbidden_tag: Option<&str>,
        ctx: &ModelSerdeContext<'_>,
    ) -> Result<Option<Self>, SigilStitchError> {
        let mut builder = FlatRecordBuilder::new(forbidden_tag, ctx);
        let Some(root) = builder.resolve_expr(expr, root_access)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            fields: builder.fields,
            additional: builder.additional,
            root,
        }))
    }

    pub(super) fn construct_root(&self) -> Result<CodeBlock, SigilStitchError> {
        self.root.to_construct_expr()
    }
}

struct FlatRecordBuilder<'a> {
    forbidden_tag: Option<&'a str>,
    ctx: &'a ModelSerdeContext<'a>,
    visiting: HashSet<&'a str>,
    seen_wires: HashSet<String>,
    fields: Vec<FieldBinding>,
    additional: Option<AdditionalBinding>,
}

impl<'a> FlatRecordBuilder<'a> {
    fn new(forbidden_tag: Option<&'a str>, ctx: &'a ModelSerdeContext<'a>) -> Self {
        Self {
            forbidden_tag,
            ctx,
            visiting: HashSet::new(),
            seen_wires: HashSet::new(),
            fields: Vec::new(),
            additional: None,
        }
    }

    fn resolve_expr(
        &mut self,
        expr: &'a IrTypeExpr,
        access: CodeBlock,
    ) -> Result<Option<MemberTree>, SigilStitchError> {
        let IrTypeExpr::Named(name) = expr.representation() else {
            return Ok(None);
        };
        let Some(schema) = self.ctx.ir.schemas.get(name) else {
            return Ok(None);
        };
        if !self.visiting.insert(name.as_str()) {
            return Ok(None);
        }
        let result = self.resolve_schema(schema, access);
        self.visiting.remove(name.as_str());
        result
    }

    fn resolve_schema(
        &mut self,
        schema: &'a IrSchema,
        access: CodeBlock,
    ) -> Result<Option<MemberTree>, SigilStitchError> {
        let schema_type = TypeName::qualified("super", &schema.name.to_pascal_case());
        match &schema.kind {
            IrSchemaKind::Alias(inner) => {
                match alias_representation(schema, inner, self.ctx.config) {
                    AliasRepresentation::Newtype => {
                        let inner_access = sigil_quote!(RustLang { ($C(access)).0 })?;
                        let Some(inner_tree) = self.resolve_expr(inner, inner_access)? else {
                            return Ok(None);
                        };
                        Ok(Some(MemberTree::Newtype {
                            type_name: schema_type,
                            inner: Box::new(inner_tree),
                        }))
                    }
                    AliasRepresentation::TypeAlias | AliasRepresentation::Suppressed => {
                        self.resolve_expr(inner, access)
                    }
                }
            }
            IrSchemaKind::Object(obj) => self.resolve_object(schema_type, obj, access),
            IrSchemaKind::Intersection(inter) => {
                if let Some(record) = shared_nullable_record(inter, self.ctx.ir) {
                    return self.resolve_object(schema_type, &record, access);
                }
                let mut names = FieldNames::default();
                let mut members = Vec::with_capacity(inter.members.len());
                for (i, member) in inter.members.iter().enumerate() {
                    let field_name = if let IrTypeExpr::Named(n) = member {
                        names.allocate(n)
                    } else {
                        names.allocate(&format!("member_{i}"))
                    };
                    let member_access =
                        sigil_quote!(RustLang { $C(access.clone()).$N(&field_name) })?;
                    let Some(tree) = self.resolve_expr(member, member_access)? else {
                        return Ok(None);
                    };
                    members.push((field_name, tree));
                }
                Ok(Some(MemberTree::Intersection {
                    type_name: schema_type,
                    members,
                }))
            }
            IrSchemaKind::Enum(_) | IrSchemaKind::Union(_) | IrSchemaKind::TaggedUnion(_) => {
                Ok(None)
            }
        }
    }

    fn resolve_object(
        &mut self,
        type_name: TypeName,
        obj: &IrObject,
        access: CodeBlock,
    ) -> Result<Option<MemberTree>, SigilStitchError> {
        let mut names = FieldNames::for_record(obj.additional_properties.is_some());
        let mut obj_fields = Vec::with_capacity(obj.properties.len());

        for (wire, prop) in &obj.properties {
            if self.forbidden_tag == Some(wire.as_str()) || !self.seen_wires.insert(wire.clone()) {
                return Ok(None);
            }
            let field_name = names.allocate(wire);
            let (kind, base) = property_kind(prop, self.ctx.ir);
            let slot = format!("__f{}", self.fields.len());
            let serialize_ref = sigil_quote!(RustLang { &$C(access.clone()).$N(&field_name) })?;
            let access_expr = sigil_quote!(RustLang { $C(access.clone()).$N(&field_name) })?;
            self.fields.push(FieldBinding {
                wire: wire.clone(),
                field_type: self
                    .ctx
                    .config
                    .map_type
                    .property_type(kind, base, self.ctx.ir),
                kind,
                serialize_ref,
                access_expr,
                slot: slot.clone(),
            });
            obj_fields.push((field_name, slot));
        }

        let additional_slot = if let Some(add_expr) = &obj.additional_properties {
            if self.additional.is_some() {
                return Ok(None);
            }
            let slot = "__additional".to_owned();
            let serialize_ref =
                sigil_quote!(RustLang { &$C(access.clone()).additional_properties })?;
            let access_expr = sigil_quote!(RustLang { $C(access).additional_properties })?;
            let map_type = self.ctx.config.map_type;
            self.additional = Some(AdditionalBinding {
                map_type,
                value_type: map_type.model_type(add_expr, self.ctx.ir),
                serialize_ref,
                access_expr,
                slot: slot.clone(),
            });
            Some(slot)
        } else {
            None
        };

        Ok(Some(MemberTree::Object {
            type_name,
            fields: obj_fields,
            additional_slot,
        }))
    }
}
