//! Recursive flat-record planning for disjoint `allOf` intersections and
//! internally tagged tuple payloads.

use std::collections::HashSet;

use heck::ToPascalCase;
use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::{TypeName, sigil_quote};

use crate::ir::types::{
    IrIntersection, IrObject, IrProperty, IrSchema, IrSchemaKind, IrSpec, IrTypeExpr,
};

use super::ModelSerdeContext;
use super::record_codec::{AdditionalBinding, FieldBinding, FieldMode};
use crate::generators::rust::common::emit_models::{
    AliasRepresentation, NullablePresence, alias_representation, rust_model_type,
};
use crate::generators::rust::common::field_names::FieldNames;
use crate::generators::rust::common::record_shape::{
    references_nullable_alias, shared_nullable_record,
};
use crate::generators::rust::common::tagged_wire::TaggedWirePlans;

pub(super) struct PropertyPlan {
    pub(super) field_type: TypeName,
    pub(super) decode_type: TypeName,
    pub(super) mode: FieldMode,
}

pub(super) fn plan_property(
    prop: &IrProperty,
    presence: NullablePresence,
    ir: &IrSpec,
    wire_plans: &TaggedWirePlans<'_>,
) -> PropertyPlan {
    let base_ty = rust_model_type(&prop.type_expr);
    let preserve = presence == NullablePresence::Preserve;
    let double_option = preserve && !prop.required && prop.nullable;
    let present_nullable_alias = preserve
        && !prop.required
        && !prop.nullable
        && references_nullable_alias(&prop.type_expr, ir);
    let wrap_option = !prop.required || prop.nullable;
    let raw = wrap_option && wire_plans.uses_raw_value(&prop.type_expr, ir);

    let (field_type, decode_type, mode) = if double_option {
        let inner = TypeName::optional(base_ty);
        (
            TypeName::optional(inner.clone()),
            inner,
            FieldMode::OptionalPresence,
        )
    } else if present_nullable_alias {
        (
            TypeName::optional(base_ty.clone()),
            base_ty,
            FieldMode::OptionalPresence,
        )
    } else if raw && prop.required {
        (
            TypeName::optional(base_ty.clone()),
            base_ty,
            FieldMode::RequiredWrapped,
        )
    } else if raw {
        (
            TypeName::optional(base_ty.clone()),
            base_ty,
            FieldMode::OptionalPresence,
        )
    } else if prop.required {
        let ty = if wrap_option {
            TypeName::optional(base_ty)
        } else {
            base_ty
        };
        (ty.clone(), ty, FieldMode::Required)
    } else {
        let opt = TypeName::optional(base_ty);
        (opt.clone(), opt, FieldMode::OptionalCollapse)
    };

    PropertyPlan {
        field_type,
        decode_type,
        mode,
    }
}

pub(super) fn presence_for_schema(
    name: &str,
    messagepack: Option<&crate::generators::messagepack::Plan<'_>>,
) -> NullablePresence {
    if messagepack.is_some_and(|plan| plan.shapes().contains_key(name)) {
        NullablePresence::Preserve
    } else {
        NullablePresence::Collapse
    }
}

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
            IrSchemaKind::Object(obj) => {
                let presence = presence_for_schema(&schema.name, self.ctx.messagepack);
                self.resolve_object(schema_type, obj, presence, access)
            }
            IrSchemaKind::Intersection(inter) => {
                if let Some(record) = shared_nullable_record(inter, self.ctx.ir) {
                    let presence = presence_for_schema(&schema.name, self.ctx.messagepack);
                    return self.resolve_object(schema_type, &record, presence, access);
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
        presence: NullablePresence,
        access: CodeBlock,
    ) -> Result<Option<MemberTree>, SigilStitchError> {
        let mut names = FieldNames::for_record(obj.additional_properties.is_some());
        let mut obj_fields = Vec::with_capacity(obj.properties.len());

        for (wire, prop) in &obj.properties {
            if self.forbidden_tag == Some(wire.as_str()) || !self.seen_wires.insert(wire.clone()) {
                return Ok(None);
            }
            let field_name = names.allocate(wire);
            let plan = plan_property(prop, presence, self.ctx.ir, self.ctx.wire_plans);
            let slot = format!("__f{}", self.fields.len());
            let serialize_ref = sigil_quote!(RustLang { &$C(access.clone()).$N(&field_name) })?;
            let access_expr = sigil_quote!(RustLang { $C(access.clone()).$N(&field_name) })?;
            self.fields.push(FieldBinding {
                wire: wire.clone(),
                field_type: plan.field_type,
                decode_type: plan.decode_type,
                mode: plan.mode,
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
            self.additional = Some(AdditionalBinding {
                value_type: rust_model_type(add_expr),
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
