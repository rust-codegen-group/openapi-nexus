//! Decide which Rust record owns a required nullable wire key. This is local
//! to Serde's flatten semantics; the IR and reusable base models stay intact.

use std::collections::HashSet;

use crate::ir::types::{IrIntersection, IrObject, IrProperty, IrSchemaKind, IrSpec, IrTypeExpr};

fn follow_aliases<'a>(
    mut expr: &'a IrTypeExpr,
    ir: &'a IrSpec,
    seen: &mut HashSet<&'a str>,
) -> Option<&'a IrTypeExpr> {
    while let IrTypeExpr::Named(name) = expr {
        let IrSchemaKind::Alias(inner) = &ir.schemas.get(name)?.kind else {
            break;
        };
        if !seen.insert(name) {
            return None;
        }
        expr = inner;
    }
    Some(expr)
}

/// Follow only outer aliases. A nullable element does not make an array or map
/// nullable. Keep the authored type for emission, including transparent newtypes.
fn resolve_alias<'a>(expr: &'a IrTypeExpr, ir: &'a IrSpec) -> Option<&'a IrTypeExpr> {
    follow_aliases(expr, ir, &mut HashSet::new())
}

/// How a field wraps its payload. Required aliases keep their authored type,
/// which already owns any nullable wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PropertyKind {
    Required,
    RequiredNullable,
    Optional,
    OptionalNullable,
}

/// Only a field can be missing. Peel an optional alias's outer nullability so
/// that `OptionalNullable` has exactly one representation for an explicit null.
pub(super) fn property_kind<'a>(
    prop: &'a IrProperty,
    ir: &'a IrSpec,
) -> (PropertyKind, &'a IrTypeExpr) {
    let expr = &prop.type_expr;
    let mut seen = HashSet::new();
    if let Some(IrTypeExpr::Nullable(inner)) = follow_aliases(expr, ir, &mut seen) {
        if prop.required {
            return (PropertyKind::Required, expr);
        }
        let mut payload = inner.as_ref();
        while let Some(IrTypeExpr::Nullable(next)) = follow_aliases(payload, ir, &mut seen) {
            payload = next;
        }
        return (PropertyKind::OptionalNullable, payload);
    }
    let kind = match (prop.required, prop.nullable) {
        (true, false) => PropertyKind::Required,
        (true, true) => PropertyKind::RequiredNullable,
        (false, false) => PropertyKind::Optional,
        (false, true) => PropertyKind::OptionalNullable,
    };
    (kind, expr)
}

pub(super) fn references_nullable_alias(expr: &IrTypeExpr, ir: &IrSpec) -> bool {
    matches!(resolve_alias(expr, ir), Some(IrTypeExpr::Nullable(_)))
}

fn property_shape<'a>(prop: &'a IrProperty, ir: &'a IrSpec) -> Option<(&'a IrTypeExpr, bool)> {
    match resolve_alias(&prop.type_expr, ir)? {
        IrTypeExpr::Nullable(inner) => Some((resolve_alias(inner, ir)?, true)),
        ty => Some((ty, prop.nullable)),
    }
}

/// Return whether either declaration requires a nullable key. The combined
/// record must satisfy both constraints, so only keep null if both allow it.
fn merge_property(existing: &mut IrProperty, next: &IrProperty, ir: &IrSpec) -> Option<bool> {
    let (left, left_nullable) = property_shape(existing, ir)?;
    let (right, right_nullable) = property_shape(next, ir)?;
    if left != right {
        return None;
    }
    let needs_owner = existing.required && left_nullable || next.required && right_nullable;
    let required = existing.required || next.required;
    if left_nullable && !right_nullable || left_nullable == right_nullable && next.required {
        *existing = next.clone();
    }
    existing.required = required;
    Some(needs_owner)
}

/// The first flattened struct consumes a shared key, leaving a subsequent
/// required member with a spurious missing-field error. Emit a single local
/// record only for this overlap, not for disjoint or incompatible allOf shapes.
pub(super) fn shared_nullable_record(inter: &IrIntersection, ir: &IrSpec) -> Option<IrObject> {
    let mut record = IrObject {
        properties: Default::default(),
        additional_properties: None,
    };
    let mut needs_owner = false;
    for member in &inter.members {
        let mut seen = HashSet::new();
        let mut pending = vec![member];
        while let Some(expr) = pending.pop() {
            let IrTypeExpr::Named(name) = resolve_alias(expr, ir)? else {
                return None;
            };
            if !seen.insert(name) {
                continue;
            }
            let object = match &ir.schemas.get(name)?.kind {
                IrSchemaKind::Intersection(nested) => {
                    pending.extend(nested.members.iter().rev());
                    continue;
                }
                IrSchemaKind::Object(object) => object,
                _ => return None,
            };
            if let Some(additional) = &object.additional_properties {
                if record
                    .additional_properties
                    .as_ref()
                    .is_some_and(|ty| ty != additional)
                {
                    return None;
                }
                record.additional_properties = Some(additional.clone());
            }
            for (wire, prop) in &object.properties {
                if let Some(existing) = record.properties.get_mut(wire) {
                    needs_owner |= merge_property(existing, prop, ir)?;
                } else {
                    record.properties.insert(wire.clone(), prop.clone());
                }
            }
        }
    }
    needs_owner.then_some(record)
}
