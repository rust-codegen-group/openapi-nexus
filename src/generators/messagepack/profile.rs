//! Reconcile the original wire constraints with the model representation.

use std::borrow::Cow;

use crate::config::{TransportConfig, WireFormat};
use crate::ir::lower::SchemaNames;
use crate::ir::types::{
    IrEnum, IrJsonKind, IrSchema, IrSchemaKind, IrSpec, IrTypeExpr, IrWireShape,
};

use super::Rejection;

/// Follow exactly the nullable wrapper that lowering removes. Other
/// compositions still have to be checked by the planner in their entirety.
fn non_null_shape(mut shape: &IrWireShape) -> &IrWireShape {
    while let IrWireShape::AnyOf(branches) | IrWireShape::OneOf(branches) = shape {
        match branches.as_slice() {
            [IrWireShape::Kind(IrJsonKind::Null), value]
            | [value, IrWireShape::Kind(IrJsonKind::Null)] => shape = value,
            _ => break,
        }
    }
    shape
}

/// Lowering can strip a nullable wrapper even if it has siblings. Never
/// silently replace that intersection by the referenced schema's constraints.
pub(super) fn nullable_inner(shape: &IrWireShape) -> Result<&IrWireShape, Rejection> {
    let inner = non_null_shape(shape);
    if let IrWireShape::AllOf(parts) = inner
        && parts.iter().any(|part| {
            matches!(part, IrWireShape::AnyOf(branches) | IrWireShape::OneOf(branches)
                if branches.iter().any(|branch| matches!(branch, IrWireShape::Kind(IrJsonKind::Null))))
        })
    {
        return Err(Rejection::UnionConstraints);
    }
    Ok(inner)
}

/// In the authored shape each `const` and `enum` contributes a separate
/// conjunct. Only a model enum can enforce them outside a discriminator. The
/// ordinary case is the same ordered enum in both IR views, so keep it linear.
pub(super) fn permits_literals(shape: &IrWireShape, model: Option<&IrEnum>) -> bool {
    match shape {
        IrWireShape::Finite(values) => model.is_some_and(|en| {
            values.iter().eq(en.values.iter().map(|entry| &entry.value))
                || en.values.iter().all(|entry| values.contains(&entry.value))
        }),
        IrWireShape::AllOf(parts) => parts.iter().all(|part| permits_literals(part, model)),
        IrWireShape::Any
        | IrWireShape::Never
        | IrWireShape::Kind(_)
        | IrWireShape::Reference(_)
        | IrWireShape::Array(_)
        | IrWireShape::Object(_)
        | IrWireShape::OneOf(_)
        | IrWireShape::AnyOf(_) => true,
    }
}

/// An inline `const` can lower to a plain string even when the wire shape
/// still restricts it. Check every finite constraint, not just its type.
pub(super) fn permits_tag(shape: &IrWireShape, tag: &str) -> bool {
    match shape {
        IrWireShape::Finite(values) => values.iter().any(|v| v.as_str() == Some(tag)),
        IrWireShape::AllOf(parts) => parts.iter().all(|s| permits_tag(s, tag)),
        IrWireShape::AnyOf(parts) => parts.iter().any(|s| permits_tag(s, tag)),
        IrWireShape::OneOf(parts) => parts.iter().filter(|s| permits_tag(s, tag)).count() == 1,
        IrWireShape::Any | IrWireShape::Reference(_) | IrWireShape::Kind(IrJsonKind::String) => {
            true
        }
        IrWireShape::Never
        | IrWireShape::Kind(_)
        | IrWireShape::Object(_)
        | IrWireShape::Array(_) => false,
    }
}

/// Named nullable records need two different types: the record payload and
/// the nullable component. Inline records already own their nullable wrapper.
/// Reuse the existing alias path, including its optional-field and container
/// handling. Only this uncommon case needs an independent model graph; all
/// other specs, in particular JSON-only clients, keep the original borrow.
pub(crate) fn wire_models<'a>(ir: &'a IrSpec, transport: &TransportConfig) -> Cow<'a, IrSpec> {
    let enabled = transport.messagepack.enabled
        || transport.http.supports(WireFormat::MessagePack)
        || transport.websocket.enabled
            && transport
                .websocket
                .channels
                .values()
                .any(|channel| channel.formats.contains(&WireFormat::MessagePack));
    if !enabled {
        return Cow::Borrowed(ir);
    }
    let mut models = Cow::Borrowed(ir);
    let mut names = None;
    for (key, shape) in &ir.wire_schemas {
        if !matches!(shape, IrWireShape::AnyOf(_) | IrWireShape::OneOf(_))
            || !matches!(non_null_shape(shape), IrWireShape::Object(_))
            || !ir
                .schemas
                .get(key)
                .is_some_and(|s| matches!(s.kind, IrSchemaKind::Object(_)))
        {
            continue;
        }
        let names = names.get_or_insert_with(|| {
            SchemaNames::from_authored(ir.schemas.keys().map(String::as_str))
        });
        let payload = names.allocate(&format!("{key}Value"));
        let schemas = &mut models.to_mut().schemas;
        let alias = IrSchemaKind::Alias(IrTypeExpr::Nullable(Box::new(IrTypeExpr::Named(
            payload.clone(),
        ))));
        let kind = std::mem::replace(&mut schemas[key].kind, alias);
        schemas.insert(
            payload.clone(),
            IrSchema {
                name: payload,
                description: None,
                deprecated: false,
                is_component: false,
                kind,
            },
        );
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::lower::lower;
    use crate::parser::parse_content_yaml;

    #[test]
    fn nullable_record_payload_is_private_and_avoids_authored_names() {
        for (version, declaration) in [
            ("3.0.3", "type: object, nullable: true"),
            ("3.1.0", "type: [object, 'null']"),
            ("3.2.0", "type: ['null', object]"),
        ] {
            let source = format!(
                r#"openapi: {version}
info: {{title: Models, version: '1'}}
paths: {{}}
components:
  schemas:
    Child: {{{declaration}, properties: {{id: {{type: integer}}}}}}
    child_value: {{type: string}}
"#
            );
            let ir = lower(parse_content_yaml(&source).unwrap()).unwrap();
            let mut config = TransportConfig::default();
            assert!(matches!(wire_models(&ir, &config), Cow::Borrowed(_)));
            config.messagepack.enabled = true;
            let models = wire_models(&ir, &config);
            let IrSchemaKind::Alias(IrTypeExpr::Nullable(inner)) = &models.schemas["Child"].kind
            else {
                panic!("missing nullable root for {version}");
            };
            assert_eq!(**inner, IrTypeExpr::Named("ChildValue2".into()));
            assert!(!models.schemas["ChildValue2"].is_component);
            assert!(matches!(ir.schemas["Child"].kind, IrSchemaKind::Object(_)));
            assert_eq!(ir.schemas.len(), 2);
        }
    }
}
